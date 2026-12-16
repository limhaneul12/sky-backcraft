use super::{NewOAuthRefreshGrantRecord, Store};
use rusqlite::params;
use std::fs;
use std::path::PathBuf;

struct HardeningTempRoot(PathBuf);

impl HardeningTempRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-storage-hardening-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock")
                .as_nanos()
        ));
        fs::create_dir_all(&path).expect("create storage hardening root");
        Self(path)
    }
}

impl Drop for HardeningTempRoot {
    fn drop(&mut self) {
        let _ignored = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn sqlite_enforces_full_synchronous_and_5s_busy_timeout() {
    let root = HardeningTempRoot::new("pragmas");
    let store = Store::open(&root.0).expect("open store");
    let synchronous: i64 = store
        .connection
        .pragma_query_value(None, "synchronous", |row| row.get(0))
        .expect("query synchronous pragma");
    let busy_timeout: i64 = store
        .connection
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .expect("query busy_timeout pragma");
    assert_eq!(synchronous, 2, "PRAGMA synchronous must be FULL (2)");
    assert_eq!(busy_timeout, 5_000, "busy_timeout must be 5000 ms");
    store.close().expect("close store");
}

#[test]
fn oauth_startup_downgrade_list_and_revoke_operate_atomically() {
    let root = HardeningTempRoot::new("oauth-grants");
    let mut store = Store::open(&root.0).expect("open store");
    let issuer = "https://skybackcraft.store";
    let now = 1_000_i64;
    let future = 10_000_i64;
    for (sha, client_id, scope, exp) in [
        (
            "sha-control",
            "client-a",
            "mcp trading:read trading:control",
            future,
        ),
        ("sha-read", "client-b", "mcp trading:read", future),
        ("sha-research", "client-c", "mcp", future),
        (
            "sha-expired",
            "client-d",
            "mcp trading:read trading:control",
            now - 1,
        ),
    ] {
        store
            .store_oauth_refresh_grant(
                &NewOAuthRefreshGrantRecord {
                    issuer: issuer.into(),
                    token_sha256: sha.into(),
                    client_id: client_id.into(),
                    resource: "https://skybackcraft.store/mcp".into(),
                    scope: scope.into(),
                    expires_at_epoch_secs: exp,
                },
                now,
                64,
            )
            .expect("seed refresh grant");
    }
    // Re-insert an expired row directly to verify startup downgrade prunes expired rows too.
    store
        .connection
        .execute(
            "INSERT INTO oauth_refresh_grants(issuer, token_sha256, client_id, resource, scope, expires_at_epoch_secs) \
             VALUES (?1, 'sha-expired-2', 'client-d', 'https://skybackcraft.store/mcp', 'mcp trading:read trading:control', ?2)",
            params![issuer, now - 5],
        )
        .expect("insert expired row");

    let downgraded = store
        .downgrade_oauth_control_grants_on_startup(issuer, now)
        .expect("downgrade control grants");
    assert_eq!(downgraded, 1);

    let summaries = store
        .list_oauth_refresh_grant_summaries(issuer, now)
        .expect("list summaries");
    assert_eq!(summaries.len(), 3);
    assert_eq!(summaries[0].client_id, "client-a");
    assert_eq!(summaries[0].scopes, vec!["mcp trading:read".to_owned()]);
    assert_eq!(summaries[1].client_id, "client-b");
    assert_eq!(summaries[1].scopes, vec!["mcp trading:read".to_owned()]);
    assert_eq!(summaries[2].client_id, "client-c");
    assert_eq!(summaries[2].scopes, vec!["mcp".to_owned()]);

    let revoked_one = store
        .revoke_oauth_refresh_grants(issuer, Some("client-a"))
        .expect("revoke one client");
    assert_eq!(revoked_one, 1);
    assert_eq!(
        store
            .list_oauth_refresh_grant_summaries(issuer, now)
            .expect("list after single revoke")
            .len(),
        2
    );

    let revoked_all = store
        .revoke_oauth_refresh_grants(issuer, None)
        .expect("revoke all clients");
    assert_eq!(revoked_all, 2);
    assert!(
        store
            .list_oauth_refresh_grant_summaries(issuer, now)
            .expect("list after full revoke")
            .is_empty()
    );
    store.close().expect("close store");
}

/// Pins the post-split chart-bundle and CSV section readers to the pre-split
/// results: plan reuse for dataset closes, the blocked-signal predicate on the
/// detail and sealed paths, and `decode_records` on the sealed section path.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one published fixture run is read before and after sealing"
)]
fn run_chart_bundle_and_section_records_match_fixture_on_detail_and_sealed_paths() {
    use super::test_support::{materialize_storage_fixture_inputs, seed_fixture_dataset};
    use super::{AttemptPublication, ModelFactBatch, ModelSectionRecords};
    use backcraft_contracts::{
        AttemptState, JobOutput, JobPayload, JobStatus, JobSubmission, LedgerSection, MarkKind,
        PlanRequest, RequestId, RunHeader, RunRequest, SignalOutcome, UtcTimestamp,
        ValidationStatus,
    };
    let time = |text: &str| UtcTimestamp::parse_rfc3339(text).expect("valid fixture time");
    let root = HardeningTempRoot::new("chart-bundle");
    let mut store = Store::open(&root.0).expect("open store");
    let mut expected = backcraft_reporting::reporting::test_support::multi_market_fixture();
    materialize_storage_fixture_inputs(&store, &mut expected);
    let range_end = expected.plan.spec.range.end();
    for model in &mut expected.models {
        let terminal = model.account_marks.last_mut().expect("final account mark");
        assert_eq!(terminal.context.accounting_event_time, range_end);
        terminal.kind = MarkKind::Terminal;
    }
    assert_eq!(expected.datasets.len(), 1);
    seed_fixture_dataset(&mut store, &expected.datasets[0]);
    store
        .save_plan(
            &PlanRequest {
                request_id: RequestId::new("chart-bundle-plan").expect("plan request id"),
                spec: expected.plan.spec.clone(),
            },
            &expected.plan,
        )
        .expect("persist fixture plan");
    let job = store
        .submit_job(
            &JobSubmission {
                request_id: RequestId::new("chart-bundle-job").expect("job request id"),
                payload: JobPayload::Backtest {
                    request: RunRequest {
                        request_id: RequestId::new("chart-bundle-run").expect("run request id"),
                        plan_id: expected.plan.id.clone(),
                        input_digest: expected.plan.input_digest.clone(),
                        split_at_utc: None,
                    },
                },
            },
            time("2024-01-02T00:00:00Z"),
        )
        .expect("submit fixture run");
    let attempt = store
        .claim_next(time("2024-01-02T00:00:01Z"))
        .expect("claim fixture run")
        .expect("running fixture attempt");
    expected.manifest.job_id = job.id;
    expected.manifest.attempt_id = attempt.id.clone();
    store
        .begin_run(&RunHeader {
            manifest: expected.manifest.clone(),
            plan_id: expected.plan.id.clone(),
            state: JobStatus::Running,
            last_committed_event_seq: 0,
            semantic_digest: None,
        })
        .expect("begin fixture run");
    for model in &expected.models {
        store
            .append_model_facts(
                &expected.manifest.run_id,
                &model.model_id,
                &ModelFactBatch {
                    signals: model.signals.clone(),
                    order_events: model.order_events.clone(),
                    fills: model.fills.clone(),
                    account_marks: model.account_marks.clone(),
                },
            )
            .expect("append fixture facts");
        store
            .finish_model(&expected.manifest.run_id, model)
            .expect("finish fixture model");
    }
    expected.semantic_digest =
        backcraft_reporting::reporting::semantic_digest(&expected).expect("run digest");
    let validation = backcraft_reporting::reporting::verify_run(&expected);
    assert_eq!(validation.status, ValidationStatus::Pass);
    let model_count = u64::try_from(expected.models.len()).expect("model count");
    store
        .publish_attempt(
            &attempt.id,
            AttemptState::Completed {
                ended_at: time("2024-01-02T00:00:02Z"),
                output: JobOutput::Run {
                    run_id: expected.manifest.run_id.clone(),
                    completed_models: model_count,
                    blocked_models: 0,
                },
            },
            AttemptPublication::Run {
                run_id: expected.manifest.run_id.clone(),
                semantic_digest: expected.semantic_digest.clone(),
                expected_models: model_count,
                comparisons: backcraft_reporting::reporting::build_comparisons(
                    &expected,
                    &backcraft_research::research::causal_input_digest(
                        &expected.plan,
                        &expected.datasets,
                        expected.evidence.as_ref(),
                    )
                    .expect("fixture causal digest"),
                )
                .expect("fixture comparisons"),
                validation,
            },
        )
        .expect("publish fixture run");

    let run_id = expected.manifest.run_id.clone();
    let model = &expected.models[0];
    // Pre-split oracle, written out independently of the code under test.
    let decision_interval = expected.plan.spec.decision_interval;
    let market_code = model.market.code();
    let mut expected_closes = expected.datasets[0]
        .observations
        .iter()
        .map(|observation| &observation.candle)
        .filter(|candle| candle.market == market_code && candle.interval == decision_interval)
        .map(|candle| (candle.close_time_utc, candle.close.get()))
        .collect::<Vec<_>>();
    expected_closes.sort_by_key(|(close_time, _)| *close_time);
    assert!(!expected_closes.is_empty());
    let expected_blocked = model
        .signals
        .iter()
        .filter(|signal| {
            !matches!(
                signal.outcome,
                SignalOutcome::Executed | SignalOutcome::NoAction
            )
        })
        .map(|signal| signal.signal_time)
        .collect::<Vec<_>>();
    let read_sections = |store: &Store| {
        [
            LedgerSection::Fills,
            LedgerSection::Orders,
            LedgerSection::Signals,
        ]
        .map(|section| {
            match store
                .load_model_section_records(&run_id, &model.model_id, section)
                .expect("load section records")
            {
                ModelSectionRecords::Fills(records) => serde_json::to_value(records),
                ModelSectionRecords::Orders(records) => serde_json::to_value(records),
                ModelSectionRecords::Signals(records) => serde_json::to_value(records),
                ModelSectionRecords::Episodes(records) => serde_json::to_value(records),
            }
            .expect("section JSON")
        })
    };
    let check_bundle = |store: &Store| {
        let bundle = store
            .load_run_chart_bundle_inputs(&run_id, Some(&model.model_id), None, 64)
            .expect("load chart bundle inputs");
        assert_eq!(bundle.selected_model_id, model.model_id);
        assert_eq!(bundle.dataset_closes, expected_closes);
        assert!(bundle.fallback_mark_prices.is_empty());
        assert_eq!(bundle.blocked_signal_times, expected_blocked);
        assert_eq!(bundle.fills, model.fills);
    };

    check_bundle(&store);
    let detail_sections = read_sections(&store);
    store
        .seal_and_compact_run_ledger(&run_id)
        .expect("seal and compact fixture run");
    check_bundle(&store);
    let sealed_sections = read_sections(&store);
    assert_eq!(
        sealed_sections[0],
        serde_json::to_value(&model.fills).expect("fills JSON")
    );
    assert_eq!(
        sealed_sections[2],
        serde_json::to_value(&model.signals).expect("signals JSON")
    );
    assert_eq!(sealed_sections, detail_sections);
    store.close().expect("close store");
}
