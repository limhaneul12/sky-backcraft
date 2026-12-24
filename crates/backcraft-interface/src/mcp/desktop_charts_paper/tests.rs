use super::*;
use crate::contracts::{
    AssetQuantity, AttemptState, BasisPoints, CandleInterval, ContentHash, CostPolicy, DatasetId,
    ExecutionPolicy, JobOutput, JobPayload, JobStatus, JobSubmission, MarkKind, MarketId,
    PaperMarketRuleScenario, PaperMarketStart, PaperSessionWrite, PlanId, PlanRequest, PolicyWrite,
    PriceKrw, QuoteAmount, RealtimeSubscriptionReadiness, RequestId, RunHeader, RunRequest,
    TickBand, Weight, experiment_config_digest,
};
use axum::Router;
use backcraft_storage::storage::owner::DatabaseOwner;
use backcraft_storage::storage::{
    AttemptPublication, ModelFactBatch, RawObjectInput, Store, dataset_digests, dataset_id,
};
use chrono::Duration;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

static CHART_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-charts-paper-{label}-{}-{}",
            std::process::id(),
            CHART_TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("create test root");
        Self(path)
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

enum HttpMethod {
    Get,
    Post,
}

async fn call_route(
    app: Router,
    method: HttpMethod,
    uri: &str,
    body: &[u8],
) -> (StatusCode, serde_json::Value) {
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = tcp.local_addr().expect("local addr");
    let stop = tokio_util::sync::CancellationToken::new();
    let server_stop = stop.clone();
    let server = tokio::spawn(async move {
        axum::serve(tcp, app)
            .with_graceful_shutdown(server_stop.cancelled_owned())
            .await
    });

    let client = reqwest::Client::new();
    let url = format!("http://{addr}{uri}");
    let req = match method {
        HttpMethod::Get => client.get(url),
        HttpMethod::Post => client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_vec()),
    };
    let resp = req.send().await.expect("send request");
    let status = StatusCode::from_u16(resp.status().as_u16()).expect("valid status");
    let bytes = resp.bytes().await.expect("read body");
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid json body");

    stop.cancel();
    server.await.expect("join server").expect("server ok");
    (status, json)
}

fn ts(rfc3339: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(rfc3339).expect("valid test timestamp")
}

fn dec(text: &str) -> Decimal {
    Decimal::from_str(text).expect("valid test decimal")
}

fn seed_completed_run_bundle(store: &mut Store) -> crate::contracts::RunBundle {
    seed_completed_run_bundle_with(store, |_| {})
}

/// [`seed_completed_run_bundle`] with `adjust` applied to the fixture
/// bundle before anything is digested or stored.
#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end fixture builder materializes raw objects, dataset, plan, and verified run facts"
)]
pub(in crate::mcp) fn seed_completed_run_bundle_with(
    store: &mut Store,
    adjust: impl FnOnce(&mut crate::contracts::RunBundle),
) -> crate::contracts::RunBundle {
    #[derive(serde::Serialize)]
    struct Input<'a> {
        config_digest: &'a ContentHash,
        dataset_digests: &'a [(DatasetId, ContentHash)],
    }

    let mut expected = backcraft_reporting::reporting::test_support::multi_market_fixture();
    adjust(&mut expected);
    for dataset in &mut expected.datasets {
        let mut raw_ids = std::collections::BTreeMap::new();
        for raw in &mut dataset.manifest.raw_objects {
            let old_id = raw.id.clone();
            let published = store
                .publish_raw(RawObjectInput {
                    source_url: raw.source_url.clone(),
                    fetched_at: raw.fetched_at,
                    persisted_at: raw.persisted_at,
                    http_status: raw.http_status,
                    remaining_req: raw.remaining_req.clone(),
                    origin: raw.origin,
                    body: format!("SYNTHETIC_CHART_TEST {old_id}").into_bytes(),
                })
                .expect("publish fixture raw");
            store
                .catalog_raw(&published.object)
                .expect("catalog fixture raw");
            raw_ids.insert(old_id, published.object.id.clone());
            *raw = published.object;
        }
        for observation in &mut dataset.observations {
            for raw_id in &mut observation.raw_object_ids {
                *raw_id = raw_ids.get(raw_id).expect("mapped raw").clone();
            }
        }
        for issue in &mut dataset.manifest.quality_issues {
            for raw_id in &mut issue.raw_object_ids {
                *raw_id = raw_ids.get(raw_id).expect("mapped issue raw").clone();
            }
        }
        let digests = dataset_digests(dataset).expect("dataset digests");
        dataset.manifest.id = dataset_id(&digests);
        dataset.manifest.semantic_digest = digests.semantic;
        dataset.manifest.provenance_digest = digests.provenance;
    }
    expected.plan.spec.dataset_ids = expected
        .datasets
        .iter()
        .map(|dataset| dataset.manifest.id.clone())
        .collect();
    expected.plan.dataset_digests = expected
        .datasets
        .iter()
        .map(|dataset| {
            (
                dataset.manifest.id.clone(),
                dataset.manifest.semantic_digest.clone(),
            )
        })
        .collect();
    expected.plan.config_digest =
        experiment_config_digest(&expected.plan.spec, &expected.plan.policy_revisions)
            .expect("config digest");
    expected.plan.input_digest = ContentHash::of_value(&Input {
        config_digest: &expected.plan.config_digest,
        dataset_digests: &expected.plan.dataset_digests,
    })
    .expect("input digest");
    expected.plan.id = PlanId::from_seed(expected.plan.input_digest.as_str());

    let range_end = expected.plan.spec.range.end();
    for model in &mut expected.models {
        if let Some(terminal) = model.account_marks.last_mut() {
            terminal.kind = MarkKind::Terminal;
            assert_eq!(terminal.context.accounting_event_time, range_end);
        }
    }

    for dataset in &expected.datasets {
        store
            .begin_collection(&dataset.manifest.request)
            .expect("begin collection");
        store
            .finish_dataset(dataset)
            .expect("finish fixture dataset");
    }
    backcraft_storage::storage::test_support::seed_fixture_policy_revisions(
        store,
        &expected.plan.policy_revisions,
    );
    store
        .save_plan(
            &PlanRequest {
                request_id: RequestId::new("charts-paper-fixture-plan").expect("req id"),
                spec: expected.plan.spec.clone(),
            },
            &expected.plan,
        )
        .expect("save fixture plan");
    let run_request = RunRequest {
        request_id: RequestId::new("charts-paper-fixture-run").expect("req id"),
        plan_id: expected.plan.id.clone(),
        input_digest: expected.plan.input_digest.clone(),
        split_at_utc: None,
    };
    let job = store
        .submit_job(
            &JobSubmission {
                request_id: RequestId::new("charts-paper-fixture-job").expect("req id"),
                payload: JobPayload::Backtest {
                    request: run_request,
                },
            },
            ts("2024-01-02T00:00:00Z"),
        )
        .expect("submit fixture job");
    let attempt = store
        .claim_next(ts("2024-01-02T00:00:01Z"))
        .expect("claim job")
        .expect("claimed attempt");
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
        .expect("begin run");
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
            .expect("append facts");
        store
            .finish_model(&expected.manifest.run_id, model)
            .expect("finish model");
    }
    expected.semantic_digest =
        backcraft_reporting::reporting::semantic_digest(&expected).expect("digest");
    let validation = backcraft_reporting::reporting::verify_run(&expected);
    let comparisons = backcraft_reporting::reporting::build_comparisons(
        &expected,
        &backcraft_research::research::causal_input_digest(&expected.plan, &expected.datasets)
            .expect("causal digest"),
    )
    .expect("comparisons");
    let model_count = u64::try_from(expected.models.len()).expect("model count");
    store
        .publish_attempt(
            &attempt.id,
            AttemptState::Completed {
                ended_at: ts("2024-01-02T00:00:02Z"),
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
                comparisons,
                validation,
            },
        )
        .expect("publish run");
    store
        .release_terminal_job_input_hold(&attempt.id)
        .expect("release terminal hold");
    expected
}

#[test]
fn causal_ema_computed_before_downsampling_has_zero_warmup_distortion() {
    let base = ts("2026-10-15T00:00:00Z");
    let mut full_series = Vec::with_capacity(80);
    for index in 0_i64..80 {
        let time = UtcTimestamp(base.0 + Duration::hours(index));
        let price = if index < 40 { dec("100") } else { dec("200") };
        full_series.push((time, price));
    }

    let (ema_20, ema_60) = compute_chart_emas_from_series(&full_series, None, &[], 10);
    assert_eq!(ema_20.len(), 10);
    assert_eq!(ema_60.len(), 10);
    assert!(
        ema_20
            .windows(2)
            .all(|pair| pair[0].time_utc < pair[1].time_utc)
    );

    // Hand-computed exact causal EMA(20) over all 80 bars:
    // bars 0..40 stay at 100.0; bars 40..80 step to 200.0 for 40 bars with k = 2/21.
    let k20: f64 = 2.0 / 21.0;
    let expected_final_ema20 = 200.0 - 100.0 * (1.0 - k20).powi(40);
    let actual_final_ema20 = ema_20.last().expect("final ema20").value;
    assert!(
        (actual_final_ema20 - expected_final_ema20).abs() < 1e-9,
        "expected {expected_final_ema20}, got {actual_final_ema20}"
    );

    // Naively computing EMA(20) after downsampling to 10 points would only see 5 bars at 200.0,
    // severely distorting the final EMA (~139.4 vs ~198.2).
    let naive_downsampled_final = 200.0 - 100.0 * (1.0 - k20).powi(5);
    assert!((actual_final_ema20 - naive_downsampled_final).abs() > 40.0);
}

#[test]
fn exact_max_drawdown_ratio_uses_decimal_and_normalizes_zero() {
    assert_eq!(format_worst_drawdown_ratio(None), None);
    assert_eq!(
        format_worst_drawdown_ratio(Some(dec("0.0000"))),
        Some("0".to_owned())
    );
    assert_eq!(
        format_worst_drawdown_ratio(Some(dec("0.12345678"))),
        Some("-0.12345678".to_owned())
    );
}

#[test]
fn paper_ws_banner_and_recent_reconnects_format_kst_and_recovery_progress() {
    let mut feed = RealtimeFeedStatus::unavailable();
    feed.state = RealtimeConnectionState::Recovering;
    feed.events_last_60s = 48;
    feed.last_received_at_utc = Some(ts("2026-10-15T18:14:00Z"));
    feed.subscription_readiness
        .push(RealtimeSubscriptionReadiness {
            market: MarketId::parse_upbit("KRW-BTC").expect("market"),
            interval: CandleInterval::H1,
            ready: false,
            blockers: Vec::new(),
            pending_rest_confirmation: false,
            revision_snapshot_count: 0,
            last_revision_open_time_utc: None,
            last_revision_detected_at_utc: None,
            last_received_at_utc: Some(ts("2026-10-15T18:14:00Z")),
            provider_at_utc: None,
            latest_websocket_open_time_utc: None,
            latest_rest_close_time_utc: None,
            last_rest_fetched_at_utc: None,
            confirmed_provider_absence_spans: Vec::new(),
            provider_recovery_progress: Some(ProviderRecoveryProgressSummary {
                next_page_to_utc: Some(ts("2026-10-15T12:00:00Z")),
                pages_scanned: 3,
                rows_scanned: 600,
                page_limit: 12,
                row_limit: 2_400,
                pending_absence_confirmation: false,
            }),
        });
    let banner = build_paper_ws_banner(&feed);
    assert!(banner.is_recovering);
    assert_eq!(banner.state, RealtimeConnectionState::Recovering);
    assert_eq!(banner.recovery_pages_scanned, Some(3));
    assert_eq!(banner.recovery_page_limit, Some(12));
    assert_eq!(
        paper_market_ws_status(
            PaperSessionState::Running,
            PaperFreshness::Live,
            feed.subscription_readiness.first(),
        ),
        PaperMarketWsStatusDto::RecoveringRest
    );

    // Once backwards paging finishes (`next_page_to_utc == None` and no pending absence),
    // the retained 1/64 bootstrap receipt must NOT keep the UI stuck in `RecoveringRest`.
    feed.state = RealtimeConnectionState::Ready;
    feed.subscription_readiness[0].ready = true;
    feed.subscription_readiness[0].provider_recovery_progress =
        Some(ProviderRecoveryProgressSummary {
            next_page_to_utc: None,
            pages_scanned: 1,
            rows_scanned: 199,
            page_limit: 64,
            row_limit: 12_800,
            pending_absence_confirmation: false,
        });
    let ready_banner = build_paper_ws_banner(&feed);
    assert!(!ready_banner.is_recovering);
    assert_eq!(ready_banner.state, RealtimeConnectionState::Ready);
    assert_eq!(ready_banner.recovery_pages_scanned, None);
    assert_eq!(ready_banner.recovery_page_limit, None);
    assert_eq!(
        paper_market_ws_status(
            PaperSessionState::Running,
            PaperFreshness::Live,
            feed.subscription_readiness.first(),
        ),
        PaperMarketWsStatusDto::RealtimeOk
    );

    let reconnects = format_paper_recent_reconnects(&[
        RealtimeReconnectSample {
            disconnected_at_utc: ts("2026-10-15T18:14:00Z"),
            reconnected_at_utc: ts("2026-10-15T18:14:01.200Z"),
            duration_ms: 1_200,
            reason: "Remote EOF".to_owned(),
        },
        RealtimeReconnectSample {
            disconnected_at_utc: ts("2026-10-15T19:00:00Z"),
            reconnected_at_utc: ts("2026-10-15T19:01:05Z"),
            duration_ms: 65_000,
            reason: "Ping timeout".to_owned(),
        },
    ]);
    assert_eq!(reconnects.len(), 2);
    // Newest reconnect first.
    assert_eq!(reconnects[0].reason, "Ping timeout");
    assert_eq!(reconnects[0].duration_ms, 65_000);
    assert_eq!(reconnects[1].reason, "Remote EOF");
    assert_eq!(reconnects[1].duration_ms, 1_200);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end HTTP journey verifies run-chart-bundle, exact CSV export, and atomic strategies_and_runs prune"
)]
async fn run_chart_bundle_csv_export_and_strategies_and_runs_prune_work_end_to_end() {
    let root = TestRoot::new("chart-csv-prune");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
    let now = ts("2026-10-15T00:00:00Z");

    let bundle_fixture = owner
        .handle()
        .call("seed_run_for_chart_and_csv", |store| {
            Ok(seed_completed_run_bundle(store))
        })
        .await
        .expect("seed completed run");
    let run_id = bundle_fixture.manifest.run_id.as_str().to_owned();
    let first_model_id = bundle_fixture.models[0].model_id.as_str().to_owned();

    // Also seed an unreferenced USER policy to verify atomic strategies_and_runs prune.
    let mut unref_def =
        backcraft_engine::engine::test_support::always_long_policy("charts-prune-unref-pol")
            .definition;
    unref_def.name = "Unreferenced Prune Target".to_owned();
    let unref_policy = owner
        .handle()
        .call("seed_unref_policy", move |store| {
            store.write_policy(
                &PolicyWrite::Create {
                    request_id: RequestId::new("charts-prune-unref-pol")?,
                    definition: unref_def,
                },
                now,
            )
        })
        .await
        .expect("create unreferenced policy");
    let unref_policy_id = unref_policy
        .snapshot
        .reference
        .policy_id
        .as_str()
        .to_owned();

    let app = super::super::router(owner.handle());

    // 1. Auto-selected run-chart-bundle without explicit model_id
    let (bundle_status, bundle_json) = call_route(
        app.clone(),
        HttpMethod::Post,
        "/desktop/ui/run-chart-bundle",
        serde_json::to_vec(&serde_json::json!({
            "run_id": run_id,
            "max_points": 64
        }))
        .expect("serialize bundle req")
        .as_slice(),
    )
    .await;
    assert_eq!(bundle_status, StatusCode::OK);
    assert_eq!(bundle_json["selected_model_id"], first_model_id);
    assert!(bundle_json["net_pnl"].is_string());
    assert!(bundle_json["max_drawdown_ratio"].is_string());
    assert!(
        !bundle_json["ema_20"]
            .as_array()
            .expect("ema_20 array")
            .is_empty()
    );
    assert!(
        !bundle_json["ema_60"]
            .as_array()
            .expect("ema_60 array")
            .is_empty()
    );
    let markers = bundle_json["markers"].as_array().expect("markers array");
    assert!(
        markers
            .iter()
            .any(|marker| marker["side"] == "BUY" && marker["text"] == "매수")
    );

    // 2. Exact Decimal CSV export for fills + invalid section rejection
    let (csv_status, csv_json) = call_route(
        app.clone(),
        HttpMethod::Post,
        "/desktop/ui/run-ledger-csv",
        serde_json::to_vec(&serde_json::json!({
            "run_id": run_id,
            "model_id": first_model_id,
            "section": "fills"
        }))
        .expect("serialize csv req")
        .as_slice(),
    )
    .await;
    assert_eq!(csv_status, StatusCode::OK);
    assert_eq!(
        csv_json["filename"],
        format!("sky-backcraft-{run_id}-{first_model_id}-fills.csv")
    );
    let row_count = csv_json["row_count"].as_u64().expect("row_count");
    assert!(row_count >= 1);
    let csv_text = csv_json["csv"].as_str().expect("csv text");
    assert!(csv_text.starts_with(
        "run_id,model_id,market,strategy,policy_id,revision_id,section,timestamp_utc,side_or_status,price_or_pnl,quantity,fee,detail_json\r\n"
    ));
    assert!(csv_text.ends_with("\r\n"));

    let (bad_section_status, _) = call_route(
        app.clone(),
        HttpMethod::Post,
        "/desktop/ui/run-ledger-csv",
        serde_json::to_vec(&serde_json::json!({
            "run_id": run_id,
            "model_id": first_model_id,
            "section": "unknown"
        }))
        .expect("serialize bad csv req")
        .as_slice(),
    )
    .await;
    assert_eq!(bad_section_status, StatusCode::BAD_REQUEST);

    // 2b. Single-pass compacted chart bundle & CSV export must remain identical to DETAIL.
    let run_id_for_seal = RunId::new(run_id.clone()).expect("valid run id");
    owner
        .handle()
        .call("seal_and_compact_for_bundle_parity", move |store| {
            store
                .seal_and_compact_run_ledger(&run_id_for_seal)
                .map(|_| ())
        })
        .await
        .expect("seal and compact run");
    let (compacted_bundle_status, compacted_bundle_json) = call_route(
        app.clone(),
        HttpMethod::Post,
        "/desktop/ui/run-chart-bundle",
        serde_json::to_vec(&serde_json::json!({
            "run_id": run_id,
            "max_points": 64
        }))
        .expect("serialize compacted bundle req")
        .as_slice(),
    )
    .await;
    assert_eq!(compacted_bundle_status, StatusCode::OK);
    assert_eq!(compacted_bundle_json, bundle_json);
    let (compacted_csv_status, compacted_csv_json) = call_route(
        app.clone(),
        HttpMethod::Post,
        "/desktop/ui/run-ledger-csv",
        serde_json::to_vec(&serde_json::json!({
            "run_id": run_id,
            "model_id": first_model_id,
            "section": "fills"
        }))
        .expect("serialize compacted csv req")
        .as_slice(),
    )
    .await;
    assert_eq!(compacted_csv_status, StatusCode::OK);
    assert_eq!(compacted_csv_json, csv_json);

    // 3. Atomic strategies_and_runs prune deletes both completed runs and unreferenced USER policies.
    let (prune_status, prune_json) = call_route(
        app.clone(),
        HttpMethod::Post,
        "/desktop/ui/storage-prune",
        br#"{"target":"strategies_and_runs","keep_recent":0,"compact":false}"#,
    )
    .await;
    assert_eq!(prune_status, StatusCode::OK);
    assert_eq!(prune_json["target"], "strategies_and_runs");
    assert_eq!(prune_json["deleted_runs"], 1);
    assert_eq!(prune_json["deleted_policies"], 2);

    // Confirm deleted policy is gone.
    let (missing_pol_status, _) = call_route(
        app,
        HttpMethod::Post,
        "/desktop/ui/policy-detail",
        serde_json::to_vec(&serde_json::json!({ "policy_id": unref_policy_id }))
            .expect("serialize policy detail")
            .as_slice(),
    )
    .await;
    assert_eq!(missing_pol_status, StatusCode::BAD_REQUEST);

    owner.shutdown().expect("shutdown owner");
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end HTTP journey verifies the paper-overview join and atomic paper-stop-all"
)]
async fn paper_overview_and_stop_all_work_end_to_end() {
    let root = TestRoot::new("policy-paper-overview");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
    let now = ts("2026-10-15T01:00:00Z");

    let mut def_v1 =
        backcraft_engine::engine::test_support::always_long_policy("paper-overview-pol-v1")
            .definition;
    def_v1.name = "Paper Strategy v1".to_owned();
    let mut def_v2 = def_v1.clone();
    def_v2.name = "Paper Strategy v2".to_owned();

    let rev_v2 = owner
        .handle()
        .call("seed_revised_policy", move |store| {
            let v1 = store.write_policy(
                &PolicyWrite::Create {
                    request_id: RequestId::new("paper-overview-pol-v1")?,
                    definition: def_v1,
                },
                now,
            )?;
            let v2 = store.write_policy(
                &PolicyWrite::Revise {
                    request_id: RequestId::new("paper-overview-pol-v2")?,
                    policy_id: v1.snapshot.reference.policy_id.clone(),
                    expected_parent_revision_id: v1.snapshot.reference.revision_id.clone(),
                    definition: def_v2,
                },
                UtcTimestamp(now.0 + Duration::seconds(10)),
            )?;
            Ok(v2)
        })
        .await
        .expect("create and revise policy");

    // Start 2 active paper sessions (1 RUNNING, 1 PAUSED) + 1 STOPPED session.
    let policy_ref = rev_v2.snapshot.reference.clone();
    let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps");
    owner
        .handle()
        .call("seed_paper_sessions", move |store| {
            let make_start = |req: &str| PaperSessionWrite::Start {
                request_id: RequestId::new(req).expect("req id"),
                policy_ref: policy_ref.clone(),
                decision_interval: CandleInterval::H1,
                execution_resolution: CandleInterval::H1,
                latency_ms: 0,
                execution: ExecutionPolicy::NextBarOpen {
                    participation_cap: Weight::new(Decimal::ONE).expect("weight"),
                },
                orderbook_execution: None,
                protection: None,
                markets: vec![PaperMarketStart {
                    market: MarketId::parse_upbit("KRW-BTC").expect("market"),
                    initial_cash: QuoteAmount::new(dec("100000")).expect("cash"),
                    costs: CostPolicy {
                        buy_fee_bps: zero,
                        sell_fee_bps: zero,
                        maker_fee_bps: zero,
                        half_spread_bps: zero,
                        slippage_bps: zero,
                        impact_bps: zero,
                        assumption_label: "test".to_owned(),
                        dynamic: None,
                    },
                    market_rules: PaperMarketRuleScenario::SimulatedScenario {
                        min_notional: QuoteAmount::new(dec("10")).expect("min"),
                        quantity_step: AssetQuantity::new(dec("0.0001")).expect("step"),
                        ticks: vec![TickBand {
                            lower_bound: QuoteAmount::new(Decimal::ZERO).expect("lb"),
                            tick: PriceKrw::new(Decimal::ONE).expect("tick"),
                        }],
                        assumption_label: "test".to_owned(),
                    },
                }],
            };
            let _running = store.paper_write(&make_start("paper-ov-1"), now)?;
            let paused = store.paper_write(&make_start("paper-ov-2"), now)?;
            let _ = store.paper_write(
                &PaperSessionWrite::Pause {
                    request_id: RequestId::new("paper-ov-2-pause")?,
                    session_id: paused.session.session_id,
                    expected_sequence: paused.session.sequence,
                },
                now,
            )?;
            let stopped = store.paper_write(&make_start("paper-ov-3"), now)?;
            let _ = store.paper_write(
                &PaperSessionWrite::Stop {
                    request_id: RequestId::new("paper-ov-3-stop")?,
                    session_id: stopped.session.session_id,
                    expected_sequence: stopped.session.sequence,
                },
                now,
            )?;
            Ok(())
        })
        .await
        .expect("seed paper sessions");

    let app = super::super::router(owner.handle());

    // 1. GET /desktop/ui/paper-overview joins policy metadata and counts active/stopped.
    let (ov_status, ov_json) = call_route(
        app.clone(),
        HttpMethod::Get,
        "/desktop/ui/paper-overview",
        b"",
    )
    .await;
    assert_eq!(ov_status, StatusCode::OK);
    assert_eq!(ov_json["active_count"], 2);
    assert_eq!(ov_json["stopped_count"], 1);
    let sessions = ov_json["sessions"].as_array().expect("sessions array");
    assert_eq!(sessions.len(), 3);
    assert!(
        sessions
            .iter()
            .all(|entry| entry["strategy_name"] == "Paper Strategy v2")
    );
    for state in ["RUNNING", "PAUSED", "STOPPED"] {
        assert!(
            sessions
                .iter()
                .any(|entry| entry["session"]["state"] == state)
        );
    }

    // 2. POST /desktop/ui/paper-stop-all stops both active sessions atomically.
    let (stop_status, stop_json) = call_route(
        app.clone(),
        HttpMethod::Post,
        "/desktop/ui/paper-stop-all",
        b"{}",
    )
    .await;
    assert_eq!(stop_status, StatusCode::OK);
    assert_eq!(stop_json["stopped_count"], 2);

    let (after_status, after_json) =
        call_route(app, HttpMethod::Get, "/desktop/ui/paper-overview", b"").await;
    assert_eq!(after_status, StatusCode::OK);
    assert_eq!(after_json["active_count"], 0);
    assert_eq!(after_json["stopped_count"], 3);

    owner.shutdown().expect("shutdown owner");
}
