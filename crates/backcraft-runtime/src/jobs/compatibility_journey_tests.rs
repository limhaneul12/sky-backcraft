//! The journey compatibility fixture: a data root written only through store
//! calls of the runtime's own journeys, at pinned instants.
//!
//! It holds a mock-venue fill with its fee accrual, an account day baseline, a
//! private-stream observation, a paper session with a real checkpoint and
//! events, a finished run with its ledger, a job whose attempt was recovered as
//! interrupted, and a job whose attempt was left running when the process
//! died. The fixture is never regenerated: it stands for a database written by
//! the code before the runtime moved out of `spot-lab`. When a migration is
//! added, the pins here keep reading it through the upgrade; a newer fixture
//! may be added beside it, never in its place.
//!
//! Which tables the readers cover is derived, not declared: every non-empty
//! table must make the read-back fail when its rows are removed. Tables the
//! journeys never wrote are empty here and are therefore not covered across
//! moves. Among them are the real-money tables `trading_control_receipts`,
//! `live_order_control_intents`, `live_order_control_fail_safe_closures`,
//! `automation_live_activation_references`,
//! `automation_account_flow_acknowledgements` and `automation_debrief_receipts`,
//! as well as `deletion_journal` and the policy-delete, collection-schedule and
//! provider-absence tables.

use crate::contracts::{
    AttemptState, AutomationIntentId, AutomationOrderIdentifier, AutomationOrderKind,
    AutomationOrderRequest, AutomationRiskPolicy, AutomationSessionMode, AutomationSessionWrite,
    AutomationSide, BoolExpr, CandleInterval, CandleObservation, CandleRecord, CompareOp,
    ContentHash, DatasetId, ExecutionPolicy, JobOutput, JobPayload, JobStatus, JobSubmission,
    LabError, MarkKind, MarketId, NumericExpr, ObservationId, PaperMarketStart, PaperSessionWrite,
    PlanId, PlanRequest, PolicyDefinition, PolicyIndicator, PolicyIndicatorKind, PolicyProgram,
    PolicyRule, PolicySignalExpiry, PolicyTarget, PolicyWrite, PriceKrw, PrivateStreamObservation,
    PrivateStreamObservationKind, QuoteAmount, RawWebSocketTransport, RequestId, RulesProgram,
    RunHeader, RunRequest, UtcTimestamp, Weight, experiment_config_digest, observation_digest,
};
use backcraft_engine::automation::{AutomationOrderAdmission, VerifiedMarketRules};
use backcraft_storage::storage::{
    AttemptPublication, ModelFactBatch, RawObjectInput, Store, dataset_digests, dataset_id,
};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rust_decimal::Decimal;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

/// The database file of a data root.
const DATABASE_FILE: &str = "lab.sqlite";
/// Account of the durable mock venue.
const MOCK_ACCOUNT: &str = "mock:upbit-default";
/// Every `schema_migrations.applied_at` in the fixture; the column otherwise
/// takes `CURRENT_TIMESTAMP`.
const PINNED_APPLIED_AT: &str = "2026-10-14 00:00:00";
/// Request identifier of the job whose attempt was recovered as interrupted.
const INTERRUPTED_JOB_REQUEST: &str = "journey-interrupted-job";
/// Request identifier of the job whose attempt was running when the writer died.
const ABANDONED_JOB_REQUEST: &str = "journey-abandoned-job";

fn at(rfc3339: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(rfc3339).expect("pinned fixture instant")
}

fn krw(amount: i64) -> Result<QuoteAmount, LabError> {
    QuoteAmount::new(Decimal::from(amount))
}

fn internal(error: impl std::fmt::Display) -> LabError {
    LabError::Internal(error.to_string())
}

/// Close above zero targets half a percent of equity on every bar.
fn entry_policy() -> PolicyDefinition {
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: "journey-fixture-entry".into(),
        description: "one entry for the journey compatibility fixture".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![PolicyIndicator {
                    id: "close".into(),
                    indicator: PolicyIndicatorKind::Close,
                    source_interval: None,
                    source_market: None,
                }],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "enter".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Constant { value: 0.0 },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 0.005 },
                    },
                }],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    }
}

fn mock_risk() -> Result<AutomationRiskPolicy, LabError> {
    Ok(AutomationRiskPolicy {
        max_order_notional_krw: krw(100_000)?,
        max_daily_notional_krw: krw(1_000_000)?,
        max_asset_exposure_krw: krw(500_000)?,
        max_daily_loss_krw: krw(50_000)?,
        activation_loss_limit_krw: None,
        hard_stop_loss_bps: None,
        reentry_cooldown_bars: None,
        max_open_orders: 2,
        max_orders_per_interval: 1,
        max_balance_age_seconds: 60,
        max_feed_age_seconds: 3_600,
        max_spread_bps: None,
        max_estimated_slippage_bps: None,
        max_orderbook_age_seconds: None,
        block_warning_market_entries: false,
    })
}

fn mock_rules(observed_at: UtcTimestamp) -> VerifiedMarketRules {
    VerifiedMarketRules {
        market: "KRW-BTC".into(),
        source_mode: AutomationSessionMode::Mock,
        observed_at_utc: observed_at,
        state: "active".into(),
        bid_types: vec!["price".into()],
        ask_types: vec!["market".into()],
        bid_fee: Decimal::new(5, 4),
        ask_fee: Decimal::new(5, 4),
        bid_min_total: Decimal::from(5_000),
        ask_min_total: Decimal::from(5_000),
        max_total: Decimal::from(1_000_000_000),
        bid_price_unit: None,
        ask_price_unit: None,
    }
}

fn hourly_observation(open: &str, close_price: i64) -> Result<CandleObservation, LabError> {
    let open_time_utc = at(open);
    let close = PriceKrw::new(Decimal::from(close_price))?;
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::H1,
        open_time_utc,
        close_time_utc: UtcTimestamp(open_time_utc.0 + CandleInterval::H1.duration()),
        open: close,
        high: close,
        low: close,
        close,
        volume: crate::contracts::AssetQuantity::new(Decimal::ONE)?,
        quote_turnover: QuoteAmount::new(Decimal::from(close_price))?,
        completed: true,
    };
    let content_digest = observation_digest(&candle)?;
    Ok(CandleObservation {
        id: ObservationId::from_seed(content_digest.as_str()),
        candle,
        content_digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    })
}

/// A MOCK session whose first account read records its day baseline; it decides one entry, sends it
/// to the durable mock venue and reconciles the fill and its fee.
#[allow(clippy::too_many_lines)] // One ordered fixture journey; splitting it hides the sequence.
fn mock_venue_journey(store: &mut Store) -> Result<(), LabError> {
    let started = at("2026-10-14T00:10:00Z");
    store.automation_seed_mock_venue(started)?;
    let policy = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("journey-policy")?,
                definition: entry_policy(),
            },
            started,
        )?
        .snapshot;
    let start = AutomationSessionWrite::Start {
        request_id: RequestId::new("journey-mock-start")?,
        policy_ref: policy.reference.clone(),
        market: MarketId::parse_upbit("KRW-BTC")?,
        decision_interval: CandleInterval::H1,
        mode: AutomationSessionMode::Mock,
        risk: mock_risk()?,
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    store.automation_begin_request(&start, Some(MOCK_ACCOUNT), started)?;
    let session = store
        .automation_write(&start, Some(policy), Some(MOCK_ACCOUNT.into()), started)?
        .session;

    // The first snapshot of the seeded venue records the day baseline.
    let genesis = store.automation_mock_venue_accounts()?;
    store.automation_record_account_snapshot(
        MOCK_ACCOUNT,
        AutomationSessionMode::Mock,
        started,
        started,
        &genesis,
    )?;

    let observation = hourly_observation("2026-10-14T00:00:00Z", 10_000)?;
    let decided = UtcTimestamp(observation.candle.close_time_utc.0 + chrono::Duration::seconds(1));
    let intent_id = AutomationIntentId::from_seed("journey-mock-entry");
    let evaluation = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc,
        "constrained_target_weight": 0.005,
    });
    store.automation_record_decision(
        &session.session_id,
        &observation,
        r#"{"cursor":1}"#,
        &intent_id,
        "BUY",
        &evaluation,
        decided,
    )?;
    let balances = store.automation_mock_venue_accounts()?;
    store.automation_record_account_snapshot(
        MOCK_ACCOUNT,
        AutomationSessionMode::Mock,
        decided,
        decided,
        &balances,
    )?;
    let identifier = AutomationOrderIdentifier::from_intent(&intent_id);
    let request = AutomationOrderRequest {
        client_identifier: identifier.clone(),
        market: MarketId::parse_upbit("KRW-BTC")?,
        side: AutomationSide::Bid,
        order: AutomationOrderKind::MarketBuy {
            budget: krw(50_000)?,
        },
    };
    let rules = mock_rules(decided);
    store.automation_admit_order_with_policy(
        AutomationOrderAdmission {
            session_id: session.session_id.clone(),
            intent_id,
            request: request.clone(),
            decision_mark: observation.candle.close,
            decision_time: observation.candle.close_time_utc,
            requested_notional: krw(50_000)?,
            quote_reserve: QuoteAmount::new(Decimal::from(50_025))?,
            asset_currency: "BTC".into(),
            asset_reserve: crate::contracts::AssetQuantity::new(Decimal::ZERO)?,
            fee_reserve: krw(25)?,
            rules: rules.clone(),
            evaluation_json: evaluation,
        },
        decided,
        LiveExecutionPolicy::Disabled,
    )?;
    store.automation_claim_order_for_send_with_policy(
        &identifier,
        &rules,
        decided,
        LiveExecutionPolicy::Disabled,
    )?;
    let detail = store.automation_mock_submit_order(&request, observation.candle.close, decided)?;
    store.automation_reconcile_order(&detail, decided)?;
    let settled = store.automation_mock_venue_accounts()?;
    store.automation_record_account_snapshot(
        MOCK_ACCOUNT,
        AutomationSessionMode::Mock,
        decided,
        decided,
        &settled,
    )?;
    Ok(())
}

/// One private order observation as the private stream records it.
fn private_stream_journey(store: &mut Store) -> Result<(), LabError> {
    let received = at("2026-10-14T01:00:02Z");
    store.record_private_stream_observation(&PrivateStreamObservation {
        account_identity: "journey-private-account".into(),
        generation: 1,
        kind: PrivateStreamObservationKind::OrderObserved,
        event_key: "journey-order-observed".into(),
        provider_at_utc: Some(received),
        received_at_utc: received,
        transport: Some(RawWebSocketTransport {
            connection_epoch: 1,
            message_sequence: 1,
            provider_at: Some(received),
            received_at: received,
        }),
        payload: serde_json::json!({"order_uuid": "journey-order", "volume": "0.25"}),
    })?;
    Ok(())
}

/// A paper session that steps real bars to a fill, then pauses.
fn paper_journey(store: &mut Store) -> Result<(), LabError> {
    use backcraft_paper::paper::test_support::{candle_obs, simple_rules, zero_cost_policy};
    let started = at("2025-01-02T00:00:00Z");
    store.seed_builtin_policies_once(
        &crate::contracts::builtin_policy_definitions()?,
        at("2025-01-01T00:00:00Z"),
    )?;
    let option = store
        .paper_start_options()?
        .policy_options
        .into_iter()
        .find(|option| option.family == crate::contracts::StrategyKind::S1)
        .ok_or_else(|| LabError::DataCorrupt("built-in S1 policy is missing".into()))?;
    let start = PaperSessionWrite::Start {
        request_id: RequestId::new("journey-paper-start")?,
        policy_ref: option.reference,
        decision_interval: CandleInterval::H1,
        execution_resolution: CandleInterval::H1,
        latency_ms: 0,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        markets: vec![PaperMarketStart {
            market: MarketId::parse_upbit("KRW-BTC")?,
            initial_cash: krw(1_000_000)?,
            costs: zero_cost_policy(),
            market_rules: simple_rules(),
        }],
    };
    let session_id = store.paper_write(&start, started)?.session.session_id;
    // S1 decides only after 99 pre-start bars that close by the start.
    let bars = (-99..35_i64)
        .map(|index| {
            let open = (started.0 + chrono::Duration::hours(index))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            candle_obs(
                &format!("journey-bar-{index}"),
                "KRW-BTC",
                CandleInterval::H1,
                &open,
                &(100 + index.max(0) * 5).to_string(),
                &(100 + (index + 1).max(0) * 5).to_string(),
            )
        })
        .collect::<Vec<_>>();
    let stepped_at = bars
        .last()
        .map(|bar| bar.candle.close_time_utc)
        .ok_or_else(|| LabError::Internal("no paper bars".into()))?;
    // The committed fixture predates this owner-batch feed; it stepped the bars
    // without storing them. The fixture is never regenerated, so this only
    // keeps the journey on the shipped reconcile path.
    let raw = store
        .publish_raw(RawObjectInput {
            source_url: "http://127.0.0.1/journey-paper-bars".into(),
            fetched_at: stepped_at,
            persisted_at: stepped_at,
            http_status: 200,
            remaining_req: None,
            origin: crate::contracts::MarketDataOrigin::SyntheticTestOnly,
            body: b"JOURNEY_FIXTURE paper bars".to_vec(),
        })?
        .object;
    let bars = bars
        .into_iter()
        .map(|mut bar| {
            bar.raw_object_ids = vec![raw.id.clone()];
            bar
        })
        .collect();
    store.reconcile_running_paper_sessions(&[(raw, bars)], stepped_at)?;
    let stepped = store.paper_get_session(&session_id, stepped_at)?.session;
    store.paper_write(
        &PaperSessionWrite::Pause {
            request_id: RequestId::new("journey-paper-pause")?,
            session_id,
            expected_sequence: stepped.sequence,
        },
        stepped_at,
    )?;
    Ok(())
}

/// The reporting fixture run, published through the store as the runner does:
/// raw objects, datasets, the frozen plan, the job and attempt, the facts of
/// every model and the completed attempt.
#[expect(
    clippy::too_many_lines,
    reason = "one fixture run spans raw objects, datasets, plan, job and run facts"
)]
fn finished_run_journey(store: &mut Store) -> Result<(), LabError> {
    #[derive(serde::Serialize)]
    struct Input<'a> {
        config_digest: &'a ContentHash,
        dataset_digests: &'a [(DatasetId, ContentHash)],
        evidence_digest: &'a Option<ContentHash>,
    }

    let mut bundle = backcraft_reporting::reporting::test_support::multi_market_fixture();
    for dataset in &mut bundle.datasets {
        let mut raw_ids = std::collections::BTreeMap::new();
        for raw in &mut dataset.manifest.raw_objects {
            let old_id = raw.id.clone();
            let published = store.publish_raw(RawObjectInput {
                source_url: raw.source_url.clone(),
                fetched_at: raw.fetched_at,
                persisted_at: raw.persisted_at,
                http_status: raw.http_status,
                remaining_req: raw.remaining_req.clone(),
                origin: raw.origin,
                body: format!("JOURNEY_FIXTURE {old_id}").into_bytes(),
            })?;
            store.catalog_raw(&published.object)?;
            raw_ids.insert(old_id, published.object.id.clone());
            *raw = published.object;
        }
        let remap = |id: &mut crate::contracts::RawObjectId| -> Result<(), LabError> {
            *id = raw_ids
                .get(id)
                .ok_or_else(|| LabError::DataCorrupt("unmapped fixture raw".into()))?
                .clone();
            Ok(())
        };
        for observation in &mut dataset.observations {
            for raw_id in &mut observation.raw_object_ids {
                remap(raw_id)?;
            }
        }
        for issue in &mut dataset.manifest.quality_issues {
            for raw_id in &mut issue.raw_object_ids {
                remap(raw_id)?;
            }
        }
        let digests = dataset_digests(dataset)?;
        dataset.manifest.id = dataset_id(&digests);
        dataset.manifest.semantic_digest = digests.semantic;
        dataset.manifest.provenance_digest = digests.provenance;
    }
    bundle.plan.spec.dataset_ids = bundle
        .datasets
        .iter()
        .map(|dataset| dataset.manifest.id.clone())
        .collect();
    bundle.plan.dataset_digests = bundle
        .datasets
        .iter()
        .map(|dataset| {
            (
                dataset.manifest.id.clone(),
                dataset.manifest.semantic_digest.clone(),
            )
        })
        .collect();
    bundle.plan.config_digest =
        experiment_config_digest(&bundle.plan.spec, &bundle.plan.policy_revisions)?;
    bundle.plan.input_digest = ContentHash::of_value(&Input {
        config_digest: &bundle.plan.config_digest,
        dataset_digests: &bundle.plan.dataset_digests,
        evidence_digest: &bundle.plan.evidence_digest,
    })?;
    bundle.plan.id = PlanId::from_seed(bundle.plan.input_digest.as_str());
    let range_end = bundle.plan.spec.range.end();
    for model in &mut bundle.models {
        if let Some(terminal) = model.account_marks.last_mut() {
            terminal.kind = MarkKind::Terminal;
            assert_eq!(terminal.context.accounting_event_time, range_end);
        }
    }
    for dataset in &bundle.datasets {
        store.begin_collection(&dataset.manifest.request)?;
        store.finish_dataset(dataset)?;
    }
    store.save_plan(
        &PlanRequest {
            request_id: RequestId::new("journey-plan")?,
            spec: bundle.plan.spec.clone(),
        },
        &bundle.plan,
    )?;
    let run_request = RunRequest {
        request_id: RequestId::new("journey-run")?,
        plan_id: bundle.plan.id.clone(),
        input_digest: bundle.plan.input_digest.clone(),
        split_at_utc: None,
    };
    let job = store.submit_job(
        &JobSubmission {
            request_id: RequestId::new("journey-run")?,
            payload: JobPayload::Backtest {
                request: run_request,
            },
        },
        at("2024-01-02T00:00:00Z"),
    )?;
    let attempt = store
        .claim_next(at("2024-01-02T00:00:01Z"))?
        .ok_or_else(|| LabError::Internal("fixture run job was not claimed".into()))?;
    bundle.manifest.job_id = job.id;
    bundle.manifest.attempt_id = attempt.id.clone();
    store.begin_run(&RunHeader {
        manifest: bundle.manifest.clone(),
        plan_id: bundle.plan.id.clone(),
        state: JobStatus::Running,
        last_committed_event_seq: 0,
        semantic_digest: None,
    })?;
    for model in &bundle.models {
        store.append_model_facts(
            &bundle.manifest.run_id,
            &model.model_id,
            &ModelFactBatch {
                signals: model.signals.clone(),
                order_events: model.order_events.clone(),
                fills: model.fills.clone(),
                account_marks: model.account_marks.clone(),
            },
        )?;
        store.finish_model(&bundle.manifest.run_id, model)?;
    }
    bundle.semantic_digest = backcraft_reporting::reporting::semantic_digest(&bundle)?;
    let validation = backcraft_reporting::reporting::verify_run(&bundle);
    let comparisons = backcraft_reporting::reporting::build_comparisons(
        &bundle,
        &backcraft_research::research::causal_input_digest(
            &bundle.plan,
            &bundle.datasets,
            bundle.evidence.as_ref(),
        )?,
    )?;
    let model_count = u64::try_from(bundle.models.len()).map_err(internal)?;
    store.publish_attempt(
        &attempt.id,
        AttemptState::Completed {
            ended_at: at("2024-01-02T00:00:02Z"),
            output: JobOutput::Run {
                run_id: bundle.manifest.run_id.clone(),
                completed_models: model_count,
                blocked_models: 0,
            },
        },
        AttemptPublication::Run {
            run_id: bundle.manifest.run_id.clone(),
            semantic_digest: bundle.semantic_digest.clone(),
            expected_models: model_count,
            comparisons,
            validation,
        },
    )?;
    store.release_terminal_job_input_hold(&attempt.id)?;
    Ok(())
}

fn collect_submission(request: &str) -> Result<JobSubmission, LabError> {
    let request_id = RequestId::new(request)?;
    Ok(JobSubmission {
        request_id: request_id.clone(),
        payload: JobPayload::Collect {
            request: crate::contracts::CollectRequest {
                request_id,
                markets: vec![MarketId::parse_upbit("KRW-BTC")?],
                range: crate::contracts::UtcRange::new(
                    at("2024-01-01T00:00:00Z"),
                    at("2024-01-01T01:00:00Z"),
                )?,
                data_resolution: CandleInterval::H1,
                warmup_bars: 0,
                completed_only: true,
            },
        },
    })
}

/// One attempt the runtime recovered as interrupted at its next start, and one
/// attempt still running when the writer stopped without that recovery.
fn job_journey(store: &mut Store) -> Result<(), LabError> {
    store.submit_job(
        &collect_submission(INTERRUPTED_JOB_REQUEST)?,
        at("2026-10-14T02:00:00Z"),
    )?;
    store
        .claim_next(at("2026-10-14T02:00:01Z"))?
        .ok_or_else(|| LabError::Internal("interrupted job was not claimed".into()))?;
    store.recover_interrupted(at("2026-10-14T02:05:00Z"))?;
    store.submit_job(
        &collect_submission(ABANDONED_JOB_REQUEST)?,
        at("2026-10-14T02:10:00Z"),
    )?;
    store
        .claim_next(at("2026-10-14T02:10:01Z"))?
        .ok_or_else(|| LabError::Internal("abandoned job was not claimed".into()))?;
    Ok(())
}

/// Files of a data root, as `(relative path, bytes)` in path order.
type RootFiles = Vec<(String, Vec<u8>)>;

/// Length-prefixed `(path, bytes)` entries, gzip-compressed.
fn pack(files: &RootFiles) -> Result<Vec<u8>, LabError> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    for (path, bytes) in files {
        let path_len = u32::try_from(path.len()).map_err(internal)?;
        let bytes_len = u64::try_from(bytes.len()).map_err(internal)?;
        encoder
            .write_all(&path_len.to_le_bytes())
            .and_then(|()| encoder.write_all(path.as_bytes()))
            .and_then(|()| encoder.write_all(&bytes_len.to_le_bytes()))
            .and_then(|()| encoder.write_all(bytes))
            .map_err(internal)?;
    }
    encoder.finish().map_err(internal)
}

fn unpack(archive: &[u8]) -> Result<RootFiles, LabError> {
    let mut data = Vec::new();
    flate2::read::GzDecoder::new(archive)
        .read_to_end(&mut data)
        .map_err(internal)?;
    let mut files = Vec::new();
    let mut rest = data.as_slice();
    let take = |count: usize, rest: &mut &[u8]| -> Result<Vec<u8>, LabError> {
        if rest.len() < count {
            return Err(LabError::DataCorrupt("truncated journey fixture".into()));
        }
        let (head, tail) = rest.split_at(count);
        *rest = tail;
        Ok(head.to_vec())
    };
    while !rest.is_empty() {
        let path_len = u32::from_le_bytes(
            take(4, &mut rest)?
                .try_into()
                .map_err(|_| LabError::DataCorrupt("path length".into()))?,
        );
        let path = String::from_utf8(take(
            usize::try_from(path_len).map_err(internal)?,
            &mut rest,
        )?)
        .map_err(internal)?;
        let bytes_len = u64::from_le_bytes(
            take(8, &mut rest)?
                .try_into()
                .map_err(|_| LabError::DataCorrupt("file length".into()))?,
        );
        let bytes = take(usize::try_from(bytes_len).map_err(internal)?, &mut rest)?;
        files.push((path, bytes));
    }
    Ok(files)
}

fn raw_files(root: &Path, directory: &Path, files: &mut RootFiles) -> Result<(), LabError> {
    let mut entries = std::fs::read_dir(directory)
        .map_err(internal)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(internal)?;
    entries.sort_by_key(std::fs::DirEntry::path);
    for entry in entries {
        let path = entry.path();
        if entry.file_type().map_err(internal)?.is_dir() {
            raw_files(root, &path, files)?;
        } else {
            let relative = path
                .strip_prefix(root)
                .map_err(internal)?
                .to_string_lossy()
                .into_owned();
            files.push((relative, std::fs::read(&path).map_err(internal)?));
        }
    }
    Ok(())
}

/// Write the journeys into `root` and return its files: the database through
/// `VACUUM INTO` with the migration ledger's clock pinned, then every
/// published raw object.
fn generate(root: &Path) -> Result<RootFiles, LabError> {
    let mut store = Store::open(root)?;
    finished_run_journey(&mut store)?;
    mock_venue_journey(&mut store)?;
    private_stream_journey(&mut store)?;
    paper_journey(&mut store)?;
    job_journey(&mut store)?;
    let database = root.join("journey-fixture.vacuum");
    store
        .connection
        .execute("VACUUM INTO ?1", [database.to_string_lossy().as_ref()])
        .map_err(internal)?;
    store.close()?;
    let pinned = rusqlite::Connection::open(&database).map_err(internal)?;
    pinned
        .execute(
            "UPDATE schema_migrations SET applied_at=?1",
            [PINNED_APPLIED_AT],
        )
        .map_err(internal)?;
    pinned.execute_batch("VACUUM").map_err(internal)?;
    drop(pinned);
    let mut files = vec![(
        DATABASE_FILE.to_owned(),
        std::fs::read(&database).map_err(internal)?,
    )];
    std::fs::remove_file(&database).map_err(internal)?;
    raw_files(root, &root.join("raw"), &mut files)?;
    Ok(files)
}

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Result<Self, LabError> {
        let path = std::env::temp_dir().join(format!(
            "backcraft-journey-fixture-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(internal)?
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).map_err(internal)?;
        Ok(Self(path))
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes the journey fixture to the path in
/// `SKY_BACKCRAFT_JOURNEY_COMPAT_FIXTURE`. The committed fixture is never
/// regenerated; this stays so the journeys that wrote it can be read.
#[test]
#[ignore = "generates the journey compatibility fixture on request"]
fn generate_journey_compatibility_fixture() -> Result<(), LabError> {
    let output = std::env::var_os("SKY_BACKCRAFT_JOURNEY_COMPAT_FIXTURE")
        .map(PathBuf::from)
        .ok_or_else(|| {
            LabError::InvalidConfig("SKY_BACKCRAFT_JOURNEY_COMPAT_FIXTURE is not set".into())
        })?;
    let first = TempRoot::new("first")?;
    let second = TempRoot::new("second")?;
    let files = generate(&first.0)?;
    if files != generate(&second.0)? {
        return Err(LabError::Internal(
            "two generations of the journey fixture differ".into(),
        ));
    }
    std::fs::write(&output, pack(&files)?).map_err(internal)
}

/// Written by `generate_journey_compatibility_fixture` before the runtime left
/// `spot-lab`.
const FIXTURE: &[u8] = include_bytes!("compatibility-journey-fixture.bin.gz");

/// Digest of every row of every table in the fixture database.
const FIXTURE_ROWS_DIGEST: &str =
    "ad1d65dad077e2fa6e14f9b7e8a9b50f492ec9981438fadc3fbf02dc0626ec3e";

/// Rows per non-empty table, each read back below through a production reader.
const FIXTURE_TABLE_ROWS: &[(&str, i64)] = &[
    ("account_marks", 16),
    ("application_metadata", 1),
    ("automation_account_day_baselines", 1),
    ("automation_account_days", 1),
    ("automation_account_snapshots", 3),
    ("automation_candles", 1),
    ("automation_fee_accruals", 1),
    ("automation_fills", 1),
    ("automation_intents", 1),
    ("automation_mock_venue_accounts", 4),
    ("automation_mock_venue_identifiers", 1),
    ("automation_mock_venue_orders", 1),
    ("automation_mock_venue_seed", 1),
    ("automation_mock_venue_trades", 1),
    ("automation_orders", 1),
    ("automation_risk_reservations", 1),
    ("automation_session_events", 7),
    ("automation_session_requests", 1),
    ("automation_sessions", 1),
    ("candle_observations", 12),
    ("collections", 1),
    ("dataset_members", 12),
    ("dataset_observation_raw_objects", 12),
    ("dataset_raw_objects", 2),
    ("datasets", 1),
    ("episode_fills", 4),
    ("episode_identities", 2),
    ("episode_orders", 4),
    ("episodes", 2),
    ("fills", 4),
    ("job_attempt_run_outputs", 1),
    ("job_attempts", 3),
    ("jobs", 3),
    ("live_order_control_state", 1),
    ("observation_raw_objects", 12),
    ("order_events", 8),
    ("order_identities", 4),
    ("orders", 4),
    ("paper_market_checkpoints", 1),
    ("paper_request_receipts", 2),
    ("paper_session_events", 36),
    ("paper_sessions", 1),
    ("plan_datasets", 1),
    ("plans", 1),
    ("policies", 8),
    ("policy_revisions", 8),
    ("private_stream_observations", 1),
    ("raw_objects", 2),
    ("run_events", 32),
    ("run_model_comparisons", 2),
    ("run_models", 2),
    ("runs", 1),
    ("schema_migrations", 28),
    ("signal_source_bars", 4),
    ("signals", 4),
    ("trading_control_state", 1),
    ("validation_results", 1),
];

fn restore(root: &Path) -> Result<(), LabError> {
    for (relative, bytes) in unpack(FIXTURE)? {
        let path = root.join(&relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(internal)?;
        }
        std::fs::write(path, bytes).map_err(internal)?;
    }
    Ok(())
}

fn table_rows(connection: &rusqlite::Connection) -> Result<Vec<(String, i64)>, LabError> {
    let tables = connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' \
             ORDER BY name",
        )
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(internal)?;
    let mut counts = Vec::new();
    for table in tables {
        let count: i64 = connection
            .query_row(&format!("SELECT COUNT(*) FROM \"{table}\""), [], |row| {
                row.get(0)
            })
            .map_err(internal)?;
        if count > 0 {
            counts.push((table, count));
        }
    }
    Ok(counts)
}

/// Every row of every table but `skipped`, rows sorted within each table, as
/// one digest.
fn rows_digest(connection: &rusqlite::Connection, skipped: &[&str]) -> Result<String, LabError> {
    use rusqlite::types::Value;
    use std::fmt::Write as _;
    let mut dump = String::new();
    for (table, _) in table_rows(connection)? {
        if skipped.contains(&table.as_str()) {
            continue;
        }
        // Compare every original field before and after v31. Verify the two
        // new receipt metadata fields separately in the upgrade test below.
        let projection = if table == "automation_fills" {
            "trade_uuid,client_identifier,session_id,market,side,price_krw,volume,\
             funds_krw,trade_time_utc,source_digest,created_at_utc"
        } else {
            "*"
        };
        let mut statement = connection
            .prepare(&format!("SELECT {projection} FROM \"{table}\""))
            .map_err(internal)?;
        let columns = statement.column_count();
        let mut rows = statement
            .query_map([], |row| {
                (0..columns)
                    .map(|index| {
                        row.get::<_, Value>(index).map(|value| match value {
                            Value::Null => "N".to_owned(),
                            Value::Integer(integer) => format!("I{integer}"),
                            Value::Real(real) => format!("R{real:?}"),
                            Value::Text(text) => format!("T{text:?}"),
                            Value::Blob(blob) => format!("B{}", ContentHash::of_bytes(&blob)),
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()
                    .map(|cells| cells.join("\u{1f}"))
            })
            .map_err(internal)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(internal)?;
        rows.sort();
        writeln!(dump, "{table} {}", rows.len()).map_err(internal)?;
        for row in rows {
            writeln!(dump, "{row}").map_err(internal)?;
        }
    }
    Ok(ContentHash::of_bytes(dump.as_bytes()).to_string())
}

fn request(id: &str) -> RequestId {
    RequestId::new(id).expect("fixture request id")
}

/// Read every non-empty table of the fixture through the readers the runtime
/// and its projections use, asserting what each returns.
#[expect(
    clippy::too_many_lines,
    reason = "one reader pass over every table the journeys wrote"
)]
fn read_back(store: &mut Store) -> Result<(), LabError> {
    use backcraft_storage::storage::ModelSectionRecords;
    let now = at("2026-10-14T03:00:00Z");

    // Jobs: the finished run's job, the recovered one and the abandoned one.
    let jobs = store.job_history(None, 10)?;
    assert_eq!(jobs.total_count, 3);
    let mut statuses = Vec::new();
    for entry in &jobs.items {
        let job = store
            .get_job(&entry.job_id)?
            .ok_or_else(|| LabError::DataCorrupt("listed job is missing".into()))?;
        assert_eq!(job.attempts.len(), 1);
        statuses.push((
            job.request_id.as_str().to_owned(),
            job.attempts[0].state.status(),
        ));
    }
    statuses.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        statuses,
        vec![
            (ABANDONED_JOB_REQUEST.to_owned(), JobStatus::Running),
            (INTERRUPTED_JOB_REQUEST.to_owned(), JobStatus::Interrupted),
            ("journey-run".to_owned(), JobStatus::Completed),
        ]
    );

    // The finished run with its ledger, plan, datasets and raw objects.
    let runs = store.run_history(None, 10)?;
    assert_eq!(runs.total_count, 1);
    let run_id = runs.items[0].run_id.clone();
    assert_eq!(runs.items[0].completed_models, 2);
    let bundle = store
        .load_run_bundle(&run_id)?
        .ok_or_else(|| LabError::DataCorrupt("finished run is missing".into()))?;
    assert_eq!(
        Some(backcraft_reporting::reporting::semantic_digest(&bundle)?),
        runs.items[0].semantic_digest
    );
    let count = |select: fn(&crate::contracts::ModelLedger) -> usize| -> usize {
        bundle.models.iter().map(select).sum()
    };
    assert_eq!(bundle.models.len(), 2);
    assert_eq!(count(|model| model.signals.len()), 4);
    assert_eq!(count(|model| model.fills.len()), 4);
    assert_eq!(count(|model| model.account_marks.len()), 16);
    assert_eq!(count(|model| model.order_events.len()), 8);
    let summary = store
        .load_run_summary(&run_id)?
        .ok_or_else(|| LabError::DataCorrupt("finished run summary is missing".into()))?;
    assert_eq!(summary.run_id, run_id);
    let mut episodes = 0;
    for model in &bundle.models {
        match store.load_model_section_records(
            &run_id,
            &model.model_id,
            crate::contracts::LedgerSection::Episodes,
        )? {
            ModelSectionRecords::Episodes(records) => {
                for episode in &records {
                    store.episode_exit_details(episode)?;
                }
                episodes += records.len();
            }
            _ => return Err(LabError::DataCorrupt("episode section".into())),
        }
    }
    assert_eq!(episodes, 2);
    let plan = store
        .load_plan(&bundle.plan.id)?
        .ok_or_else(|| LabError::DataCorrupt("finished run plan is missing".into()))?;
    assert_eq!(plan.resolved.id, bundle.plan.id);
    assert_eq!(store.list_datasets(0, 10)?.0.len(), 1);
    for dataset in &bundle.datasets {
        let stored = store
            .load_dataset(&dataset.manifest.id)?
            .ok_or_else(|| LabError::DataCorrupt("run dataset is missing".into()))?;
        assert_eq!(stored.observations.len(), 12);
        for raw in &stored.manifest.raw_objects {
            store.raw_objects().read_verified(raw)?;
        }
        store.load_collection_raw_objects(&stored.manifest.request.request_id)?;
    }

    // Policies, including the built-in seed flag.
    let policies = store.list_policies(None, 100)?;
    assert_eq!(policies.total_count, 8);
    for policy in &policies.items {
        assert_eq!(
            store
                .policy_history(&policy.policy_id, None, 10)?
                .total_count,
            1
        );
    }
    assert!(
        !store.seed_builtin_policies_once(&crate::contracts::builtin_policy_definitions()?, now)?
    );

    // The MOCK session: request, view with its account risk, events,
    // decisions, ledger, day baseline and the durable mock venue.
    let started = store.automation_readback_request(&request("journey-mock-start"))?;
    assert_eq!(
        started.state,
        crate::contracts::AutomationRequestReadbackState::Applied
    );
    let session_id = started
        .response
        .ok_or_else(|| LabError::DataCorrupt("start readback has no response".into()))?
        .session
        .session_id;
    let view = store.automation_get_session_with_policy(
        &session_id,
        now,
        LiveExecutionPolicy::Disabled,
    )?;
    assert_eq!(
        view.state,
        crate::contracts::AutomationSessionState::Running
    );
    let events: crate::contracts::AutomationEventPage =
        serde_json::from_value(store.automation_query_with_policy(
            crate::contracts::AutomationSessionQuery::Events {
                cursor: None,
                session_id: session_id.clone(),
                after_sequence: None,
                limit: 100,
                tail: false,
            },
            now,
            LiveExecutionPolicy::Disabled,
        )?)
        .map_err(internal)?;
    assert_eq!(events.items.len(), 7);
    let decisions: crate::contracts::AutomationDecisionPage =
        serde_json::from_value(store.automation_query_with_policy(
            crate::contracts::AutomationSessionQuery::Decisions {
                cursor: None,
                session_id: session_id.clone(),
                offset: Some(0),
                limit: 10,
            },
            now,
            LiveExecutionPolicy::Disabled,
        )?)
        .map_err(internal)?;
    assert_eq!(decisions.total_count, 1);
    let ledger = store.automation_ledger(&session_id, None, 100)?;
    assert_eq!((ledger.orders.len(), ledger.fills.len()), (1, 1));
    let order = &ledger.orders[0];
    assert_eq!(order.state, crate::contracts::AutomationOrderState::Filled);
    assert_eq!(order.paid_fee_krw.get(), Decimal::from(25));
    let baseline = store.automation_baseline_status_with_policy(
        &session_id,
        Some("2026-10-14"),
        now,
        LiveExecutionPolicy::Disabled,
    )?;
    assert!(baseline.baseline.is_some(), "{baseline:?}");
    store.automation_session_stop_facts(&session_id)?;
    assert_eq!(store.automation_mock_venue_accounts()?.len(), 4);
    assert!(
        store
            .automation_mock_order_by_identifier(&order.client_identifier)?
            .is_some()
    );

    // The private stream and the two durable controls.
    let observations = store.private_stream_observations("journey-private-account", 0, 100)?;
    assert_eq!(observations.len(), 1);
    store.trading_control_snapshot()?;
    store.live_order_control_snapshot()?;

    // The paper session: receipts, view and events. Its checkpoint is read
    // by the resume in the caller.
    let paper = store.paper_readback_request(&request("journey-paper-start"), now)?;
    let paper_id = paper
        .receipt
        .ok_or_else(|| LabError::DataCorrupt("paper start receipt is missing".into()))?
        .session_id;
    assert!(
        store
            .paper_readback_request(&request("journey-paper-pause"), now)?
            .found
    );
    let session = store.paper_get_session(&paper_id, now)?.session;
    assert_eq!(session.state, crate::contracts::PaperSessionState::Paused);
    let events = store.paper_list_events(&paper_id, None, 100)?;
    assert_eq!(events.total_count, 36);

    // The MOCK session's account position at its decision mark, read when its
    // last account snapshot was fresh.
    let position = store.automation_account_position(
        &session_id,
        PriceKrw::new(Decimal::from(10_000))?,
        at("2026-10-14T01:00:01Z"),
    )?;
    assert_eq!(
        format!(
            "{} {} {} {}",
            position.actual_qty.get(),
            position.equity_krw.get(),
            position.unreserved_krw.get(),
            position.account_observed_at.0.to_rfc3339(),
        ),
        FIXTURE_POSITION
    );

    // A delete preview computes a resource's whole dependency scope without
    // deleting it; its row estimate and scope digest pin every row in scope.
    let mut resources = vec![
        crate::contracts::DeleteResource::Run { run_id },
        crate::contracts::DeleteResource::PaperSession {
            session_id: paper_id,
        },
    ];
    resources.extend(bundle.datasets.iter().map(|dataset| {
        crate::contracts::DeleteResource::Dataset {
            dataset_id: dataset.manifest.id.clone(),
        }
    }));
    resources.extend(
        jobs.items
            .iter()
            .map(|entry| crate::contracts::DeleteResource::Job {
                job_id: entry.job_id.clone(),
            }),
    );
    resources.extend(policies.items.iter().map(|policy| {
        crate::contracts::DeleteResource::Policy {
            policy_id: policy.policy_id.clone(),
        }
    }));
    let previews = resources
        .iter()
        .map(|resource| {
            store.delete_preview(resource, now).map(|preview| {
                format!(
                    "{} {} {}",
                    resource.label(),
                    preview.db_row_estimate,
                    preview.scope_digest
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(previews, FIXTURE_DELETE_PREVIEWS);
    Ok(())
}

/// Quantity, equity, unreserved KRW and observation time of the MOCK session's
/// account position at its decision mark.
const FIXTURE_POSITION: &str = "5 9999975.0000 9949975.0000 2026-10-14T01:00:01+00:00";

/// `label row-estimate scope-digest` of the delete preview of every run, paper
/// session, dataset, job and policy in the fixture.
const FIXTURE_DELETE_PREVIEWS: &[&str] = &[
    "run:run-f07 97 1c6f21a9b97b15c420d26193869e370f4ca0f811973cef1d111521284562ebcd",
    "paper_session:paper-session-053a820b410523708d416f201de1e5b18bf1080df750360624c20cfebb5399ed 40 3f6d7a50923c5909b6557549f67cc0a64dbfb7f082121abf8e9dd91002c6e8a1",
    "dataset:dataset-0ceba6a5e5c52282f504f162bf279d38fd5fe990bd7d870475eb0a570bf151be 140 e03dcac05da0062adb419e5abed24256ffca6629ab1508cd95b65c54a4e374bd",
    "job:job-4a833875ef49b6f04b2fcd852d412f45f3c4356ba3e1b7d5523c42e1efc4f750 2 af50a9c9350fe077111eeb480d73e2c29f90eb0e2d737bccd8ffaafd32a27e3b",
    "job:job-79d1a80bbb646d32408c3bb7bcf80d8ef44e5a5f29138f921ad64044421b1a10 2 deecbe2146a094e64bad1356c5856e57770963f6d7dcbba257a2ab2a7a0a6d25",
    "job:job-0f704a89b7a2b2f52aa17984210beec4b058a21b68eeca466c9e1b640ca33fc4 97 1c6f21a9b97b15c420d26193869e370f4ca0f811973cef1d111521284562ebcd",
    "policy:builtin-buy-and-hold 2 8824c394ea44b483f24fc882ea149f48468134ec4dd03162c17980f19ebc2942",
    "policy:builtin-s1 2 c1324deeb53644616b11400dfbb932184c82d7799ca0d3cbff0840bb2f2125d1",
    "policy:builtin-s1-coverage-control 2 6d22dd642276f6e554c6225fb62a176ecbbb52f194fb03a35eda270357e77e93",
    "policy:builtin-s2 2 9d76fee75a8575df4d7323a9d86fdce3d590bf8294e3c0bfdd60546a7efcb0f4",
    "policy:builtin-s3 2 6ef56dfef1a54cbcca78aab6b98f02f603348b0a1aed2780814e6d6ab5b3fde2",
    "policy:builtin-s4 2 ca1cf83cfb50cfbaf1ed1b8aae312598571f64370904728e48f509ed589da98d",
    "policy:builtin-s5 2 adf4a26917927f565d4bb57a22c0903e150c10564133152d097d0e335b2a031d",
    "policy:policy-feedea4063c57375e08a93cd622a04e342b651ff6ba26eea7fac4553b02cd4ee 2 97c5ffd98d5f2c65bce11b412c9e383ac9eaf8d978a8b327e05f1c89d1c6b0a7",
];

#[test]
fn the_journey_fixture_reads_back_through_the_production_readers() -> Result<(), LabError> {
    let root = TempRoot::new("read")?;
    restore(&root.0)?;
    let path = root.0.join(DATABASE_FILE);
    let before = rusqlite::Connection::open(&path).map_err(internal)?;
    let tables = table_rows(&before)?;
    assert_eq!(
        tables
            .iter()
            .map(|(table, rows)| (table.as_str(), *rows))
            .collect::<Vec<_>>(),
        FIXTURE_TABLE_ROWS
    );
    assert_eq!(rows_digest(&before, &[])?, FIXTURE_ROWS_DIGEST);
    let rows = rows_digest(&before, &["schema_migrations"])?;
    drop(before);

    let mut store = Store::open(&root.0)?;
    read_back(&mut store)?;
    store.close()?;

    // The fixture contains one unambiguous fill. Its original facts survive.
    let after = rusqlite::Connection::open(&path).map_err(internal)?;
    assert_eq!(rows_digest(&after, &["schema_migrations"])?, rows);
    let receipt: (i64, bool) = after
        .query_row(
            "SELECT receipt_sequence,receipt_order_inferred FROM automation_fills",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(internal)?;
    assert_eq!(receipt, (1, false));
    drop(after);

    // An earlier engine wrote the paused paper session's checkpoint: it
    // cannot resume under this one, and it can still be stopped.
    let resume_at = at("2025-01-04T00:00:00Z");
    let mut store = Store::open(&root.0)?;
    let paper_id = store
        .paper_readback_request(&request("journey-paper-start"), resume_at)?
        .receipt
        .ok_or_else(|| LabError::DataCorrupt("paper start receipt is missing".into()))?
        .session_id;
    let paused = store.paper_get_session(&paper_id, resume_at)?;
    let refused = store.paper_write(
        &PaperSessionWrite::Resume {
            request_id: request("journey-paper-resume"),
            session_id: paper_id.clone(),
            expected_sequence: paused.session.sequence,
        },
        resume_at,
    );
    assert!(
        matches!(&refused, Err(LabError::Conflict(reason))
            if reason.starts_with("ENGINE_VERSION_CHANGED")
                && reason.contains("spot-lab-engine-v2-policy-state")
                && reason.contains(backcraft_contracts::ENGINE_VERSION)),
        "{refused:?}"
    );
    let stopped = store.paper_write(
        &PaperSessionWrite::Stop {
            request_id: request("journey-paper-stop"),
            session_id: paper_id,
            expected_sequence: paused.session.sequence,
        },
        resume_at,
    )?;
    assert_eq!(
        stopped.session.state,
        crate::contracts::PaperSessionState::Stopped
    );
    store.close()
}

/// Which tables the reader pass covers is derived, not declared: for every
/// non-empty table, a fresh copy of the fixture with that table's rows removed
/// must fail to open or to read back. A table whose rows can vanish without any
/// reader assertion noticing fails this test by name.
#[test]
fn every_written_table_has_a_reader_assertion() -> Result<(), LabError> {
    let tables = {
        let root = TempRoot::new("tables")?;
        restore(&root.0)?;
        let connection =
            rusqlite::Connection::open(root.0.join(DATABASE_FILE)).map_err(internal)?;
        table_rows(&connection)?
    };
    let mut unread = Vec::new();
    for (table, _) in &tables {
        let root = TempRoot::new("without")?;
        restore(&root.0)?;
        remove_rows(&root.0.join(DATABASE_FILE), table)?;
        let read =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), LabError> {
                let mut store = Store::open(&root.0)?;
                read_back(&mut store)?;
                store.close()
            }));
        if matches!(read, Ok(Ok(()))) {
            unread.push(table.clone());
        }
    }
    let expected = UNREAD_IN_THIS_STATE
        .iter()
        .map(|(table, _)| (*table).to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        unread, expected,
        "non-empty fixture tables whose rows no reader assertion depends on"
    );
    Ok(())
}

/// Non-empty tables that no read-only production reader depends on in the
/// fixture's state, and why. Any other table without a reader assertion, or a
/// table here that gains one, fails the test above.
const UNREAD_IN_THIS_STATE: &[(&str, &str)] = &[
    (
        "automation_mock_venue_seed",
        "read only when a baseline is recorded and when the mock venue submits an order, both writes",
    ),
    (
        "automation_mock_venue_trades",
        "read only as 'the account day has activity', which the fills and fee accruals of the same day also answer",
    ),
    (
        "automation_risk_reservations",
        "the fixture's only reservation belongs to a filled order, and readers count only active reservations",
    ),
];

/// Delete every row of `table`, dropping its triggers first (append-only
/// tables refuse deletes) and with foreign keys off.
fn remove_rows(database: &Path, table: &str) -> Result<(), LabError> {
    let connection = rusqlite::Connection::open(database).map_err(internal)?;
    let triggers = connection
        .prepare("SELECT name FROM sqlite_master WHERE type='trigger' AND tbl_name=?1")
        .and_then(|mut statement| {
            statement
                .query_map([table], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(internal)?;
    let mut batch = String::from("PRAGMA foreign_keys=OFF;");
    for trigger in triggers {
        batch.push_str("DROP TRIGGER \"");
        batch.push_str(&trigger);
        batch.push_str("\";");
    }
    batch.push_str("DELETE FROM \"");
    batch.push_str(table);
    batch.push_str("\";");
    connection.execute_batch(&batch).map_err(internal)
}

/// A job whose attempt was running when the earlier writer died is recovered
/// by the runtime that starts next, and its retry runs to a terminal state.
#[test]
fn a_job_abandoned_by_the_earlier_writer_is_recovered_and_retried()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::JobControl;
    let root = TempRoot::new("recover")?;
    restore(&root.0)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let jobs = super::JobRuntime::start(
            database.clone(),
            backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:9")?,
            root.0.clone(),
            None,
        )
        .await?;
        let service = jobs.service();
        assert_eq!(service.status().await?.running_attempts, 0);
        let history = database
            .call("journey_fixture_jobs", |store| store.job_history(None, 10))
            .await?;
        let job_id = |request: &str| {
            history
                .items
                .iter()
                .find(|entry| entry.request_id.as_str() == request)
                .map(|entry| entry.job_id.clone())
                .expect("fixture job")
        };
        let abandoned = service
            .control(JobControl::Get {
                job_id: job_id(ABANDONED_JOB_REQUEST),
            })
            .await?;
        assert!(matches!(
            abandoned.attempts[0].state,
            AttemptState::Interrupted { .. }
        ));
        let interrupted = service
            .control(JobControl::Get {
                job_id: job_id(INTERRUPTED_JOB_REQUEST),
            })
            .await?;
        assert!(matches!(
            &interrupted.attempts[0].state,
            AttemptState::Interrupted { ended_at, .. } if *ended_at == at("2026-10-14T02:05:00Z")
        ));

        let retried = service
            .control(JobControl::Retry {
                job_id: abandoned.id.clone(),
            })
            .await?;
        assert_eq!(retried.attempts.len(), 2);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let job = service
                .control(JobControl::Get {
                    job_id: abandoned.id.clone(),
                })
                .await?;
            if job.attempts[1].state.is_terminal() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the retried attempt did not finish"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        jobs.shutdown().await?;
        Ok::<(), Box<dyn std::error::Error>>(())
    });
    drop(runtime);
    owner.shutdown()?;
    result
}
