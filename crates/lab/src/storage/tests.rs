use super::*;
#[path = "legacy_benchmark_tests.rs"]
mod legacy_benchmark;
#[path = "realtime_tests.rs"]
mod realtime;
#[path = "replan_latency_tests.rs"]
mod replan_latency;
#[path = "run_summary_warning_tests.rs"]
mod run_summary_warning;
#[path = "stale_plan_verdict_tests.rs"]
mod stale_plan_verdict;
use crate::contracts::{
    AdmissionStatus, AssetQuantity, AttemptState, BasisPoints, CandleInterval, CandleRecord,
    CostPolicy, DatasetManifest, DatasetStatus, DeleteBlockerClass, DeleteEntryKind, DeletePreview,
    DeleteResource, EvidenceUnavailablePolicy, ExecutionPolicy, ExperimentSpec, HardDeleteRequest,
    JobOutput, JobPayload, JobProgress, JobStatus, JobSubmission, MarketRuleSnapshot,
    ModelAdmission, ModelId, PitPolicy, PlanId, PlanRequest, PolicyDefinition, PolicyProgram,
    PolicyRevision, PolicyWrite, PriceKrw, ProgressCountUnit, QualityIssue, QualityKind,
    QualitySeverity, QuoteAmount, ReportClock, ResolvedPlan, RuleProvenance, RuleSnapshotId,
    RunHeader, RunId, RunRequest, StrategyKind, StrategySpec, TerminalPolicy, TickBand, UtcRange,
    ValidationReport, ValidationStatus, Weight, builtin_policy_definitions,
    experiment_config_digest,
};
use rust_decimal::Decimal;
use std::str::FromStr;

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-{label}-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("create test root");
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ignored = fs::remove_dir_all(&self.0);
    }
}

fn time(text: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(text).expect("valid fixture time")
}

fn publish(store: &Store, body: &[u8], fetched: UtcTimestamp) -> PublishedRaw {
    store
        .publish_raw(RawObjectInput {
            source_url: "https://api.upbit.com/v1/candles/minutes/60?market=KRW-BTC".into(),
            fetched_at: fetched,
            persisted_at: fetched,
            http_status: 200,
            remaining_req: Some("group=candle; sec=9".into()),
            origin: MarketDataOrigin::ExchangeObserved,
            body: body.to_vec(),
        })
        .expect("publish fixture raw")
}

fn observation(raw: &RawObjectRef, open: &str) -> CandleObservation {
    observation_at(raw, "2024-01-01T00:00:00Z", open)
}

fn observation_at(raw: &RawObjectRef, open_at: &str, open: &str) -> CandleObservation {
    let open_time = time(open_at);
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::H1,
        open_time_utc: open_time,
        close_time_utc: UtcTimestamp(open_time.0 + chrono::Duration::hours(1)),
        open: PriceKrw::new(Decimal::from_str(open).expect("decimal")).expect("price"),
        high: PriceKrw::new(Decimal::from_str("110").expect("decimal")).expect("price"),
        low: PriceKrw::new(Decimal::from_str("90").expect("decimal")).expect("price"),
        close: PriceKrw::new(Decimal::from_str("105").expect("decimal")).expect("price"),
        volume: AssetQuantity::new(Decimal::from_str("2.5").expect("decimal")).expect("quantity"),
        quote_turnover: QuoteAmount::new(Decimal::from_str("250").expect("decimal"))
            .expect("amount"),
        completed: true,
    };
    let placeholder = ContentHash::of_bytes(b"placeholder");
    let mut observation = CandleObservation {
        id: crate::contracts::ObservationId::new("placeholder").expect("observation id"),
        content_digest: placeholder,
        candle,
        raw_object_ids: vec![raw.id.clone()],
        constituent_ids: Vec::new(),
    };
    let digest = observation_digest(&observation.candle).expect("observation digest");
    observation.id = crate::contracts::ObservationId::from_seed(digest.as_str());
    observation.content_digest = digest;
    observation
}

#[test]
fn direct_exchange_observation_preserves_existing_derived_lineage_and_replay() {
    let root = TempRoot::new("observed-derived-identity");
    let mut store = Store::open(&root.0).expect("open store");
    let derived_raw = publish(&store, b"derived-source", time("2024-01-01T02:00:00Z"));
    let direct_raw = publish(
        &store,
        b"direct-exchange-source",
        time("2024-01-01T02:01:00Z"),
    );
    store
        .catalog_raw(&derived_raw.object)
        .expect("catalog derived raw");
    store
        .catalog_raw(&direct_raw.object)
        .expect("catalog direct raw");
    let constituent = observation_at(&derived_raw.object, "2024-01-01T00:00:00Z", "100");
    let mut derived = observation_at(&derived_raw.object, "2024-01-01T01:00:00Z", "101");
    derived.constituent_ids = vec![constituent.id.clone()];
    let mut direct = derived.clone();
    direct.constituent_ids.clear();
    direct.raw_object_ids = vec![direct_raw.object.id.clone()];
    let transaction = store
        .connection
        .transaction()
        .expect("begin fixture transaction");
    insert_observation(&transaction, &constituent).expect("insert constituent");
    insert_observation(&transaction, &derived).expect("insert derived observation");
    insert_observation(&transaction, &direct).expect("append direct exchange provenance");
    insert_observation(&transaction, &direct).expect("replay direct provenance");
    let stored: String = transaction
        .query_row(
            "SELECT observation_json FROM candle_observations WHERE id=?1",
            [derived.id.as_str()],
            |row| row.get(0),
        )
        .expect("load unchanged stored observation");
    assert_eq!(
        stored,
        serde_json::to_string(&derived).expect("serialize original")
    );
    let constituents: u32 = transaction.query_row("SELECT COUNT(*) FROM observation_constituents WHERE observation_id=?1 AND constituent_id=?2", params![derived.id.as_str(), constituent.id.as_str()], |row| row.get(0)).expect("count preserved lineage");
    let raw_links: u32 = transaction
        .query_row(
            "SELECT COUNT(*) FROM observation_raw_objects WHERE observation_id=?1",
            [derived.id.as_str()],
            |row| row.get(0),
        )
        .expect("count independent provenance");
    assert_eq!(constituents, 1);
    assert_eq!(raw_links, 2);
    let mut incompatible = derived.clone();
    incompatible.constituent_ids = vec![derived.id.clone()];
    assert!(matches!(
        insert_observation(&transaction, &incompatible),
        Err(LabError::Conflict(_))
    ));
    transaction
        .commit()
        .expect("commit unchanged lineage plus HTTP evidence");
}

fn request(id: &str) -> CollectRequest {
    CollectRequest {
        request_id: RequestId::new(id).expect("request id"),
        markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
        range: UtcRange::new(time("2024-01-01T00:00:00Z"), time("2024-01-01T01:00:00Z"))
            .expect("range"),
        data_resolution: CandleInterval::H1,
        warmup_bars: 0,
        completed_only: true,
    }
}

fn page(
    request: &CollectRequest,
    raw: RawObjectRef,
    observation: CandleObservation,
) -> CollectionPage {
    CollectionPage {
        request_id: request.request_id.clone(),
        market: request.markets[0].clone(),
        requested_to: time("2024-01-01T01:00:00Z"),
        next_to: Some(time("2024-01-01T00:00:00Z")),
        raw_object: raw,
        observations: vec![observation],
        page_index: 0,
    }
}

fn snapshot(
    request: CollectRequest,
    raw: RawObjectRef,
    observation: CandleObservation,
) -> DatasetSnapshot {
    let placeholder = ContentHash::of_bytes(b"placeholder");
    let mut snapshot = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: "1".into(),
            id: DatasetId::new("placeholder").expect("dataset id"),
            request,
            coverage: UtcRange::new(time("2024-01-01T00:00:00Z"), time("2024-01-01T01:00:00Z"))
                .expect("range"),
            status: DatasetStatus::Ready,
            row_count: 1,
            normalizer_version: crate::contracts::NORMALIZER_VERSION.into(),
            gap_policy: "reject".into(),
            semantic_digest: placeholder.clone(),
            provenance_digest: placeholder,
            origin: MarketDataOrigin::ExchangeObserved,
            raw_objects: vec![raw],
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations: vec![observation],
    };
    let digests = dataset_digests(&snapshot).expect("dataset digests");
    snapshot.manifest.id = dataset_id(&digests);
    snapshot.manifest.semantic_digest = digests.semantic;
    snapshot.manifest.provenance_digest = digests.provenance;
    snapshot
}

fn ordered_link_snapshot(store: &Store, request_id: &str) -> DatasetSnapshot {
    let first_raw = publish(
        store,
        b"ordered-link source A",
        time("2024-01-01T02:00:00Z"),
    );
    let second_raw = publish(
        store,
        b"ordered-link source B",
        time("2024-01-01T03:00:00Z"),
    );
    let start = time("2024-01-01T00:00:00Z");
    let end = UtcTimestamp(start.0 + chrono::Duration::hours(3));
    let range = UtcRange::new(start, end).expect("three-hour range");
    let mut collect_request = request(request_id);
    collect_request.range = range;

    let mut first = observation_at(&first_raw.object, "2024-01-01T00:00:00Z", "100");
    first.raw_object_ids = vec![second_raw.object.id.clone(), first_raw.object.id.clone()];
    let mut second = observation_at(&first_raw.object, "2024-01-01T01:00:00Z", "101");
    second.raw_object_ids = vec![first_raw.object.id.clone()];
    second.constituent_ids = vec![first.id.clone()];
    let mut third = observation_at(&first_raw.object, "2024-01-01T02:00:00Z", "102");
    third.raw_object_ids = vec![second_raw.object.id.clone(), first_raw.object.id.clone()];
    third.constituent_ids = vec![second.id.clone(), first.id.clone()];

    let mut dataset = snapshot(collect_request, first_raw.object.clone(), first.clone());
    dataset.manifest.coverage = range;
    dataset.manifest.row_count = 3;
    dataset.manifest.raw_objects = vec![first_raw.object, second_raw.object];
    dataset.observations = vec![first, second, third];
    let digests = dataset_digests(&dataset).expect("ordered-link dataset digests");
    dataset.manifest.id = dataset_id(&digests);
    dataset.manifest.semantic_digest = digests.semantic;
    dataset.manifest.provenance_digest = digests.provenance;
    dataset
}

#[expect(
    clippy::too_many_lines,
    reason = "one exact fixture binds a real immutable dataset and complete frozen portfolio plan for publication/reopen tests"
)]
pub(super) fn save_portfolio_plan_fixture(
    store: &mut Store,
) -> Result<ResolvedPlan, Box<dyn std::error::Error>> {
    #[derive(serde::Serialize)]
    struct Input<'a> {
        config_digest: &'a ContentHash,
        dataset_digests: &'a [(DatasetId, ContentHash)],
        evidence_digest: &'a Option<ContentHash>,
    }

    let published = publish(
        store,
        b"portfolio plan dataset",
        time("2024-01-01T02:00:00Z"),
    );
    let dataset_request = request("portfolio-plan-dataset");
    let dataset = snapshot(
        dataset_request.clone(),
        published.object.clone(),
        observation(&published.object, "100"),
    );
    let dataset_id = store.finish_dataset(&dataset)?;
    let market = dataset_request.markets[0].clone();
    let zero = BasisPoints::new(Decimal::ZERO)?;
    let spec = ExperimentSpec {
        schema_version: "1.0".into(),
        causal_execution: None,
        capital_mode: Some(crate::contracts::CapitalMode::SharedPortfolio),
        dataset_ids: vec![dataset_id.clone()],
        markets: vec![market.clone()],
        range: dataset_request.range,
        strategies: vec![StrategySpec::BuyAndHold],
        policy_selections: Vec::new(),
        decision_interval: CandleInterval::H1,
        execution_resolution: CandleInterval::H1,
        latency_ms: 0,
        initial_cash: QuoteAmount::new(Decimal::from(300_000))?,
        costs: CostPolicy {
            buy_fee_bps: zero,
            sell_fee_bps: zero,
            maker_fee_bps: zero,
            half_spread_bps: zero,
            slippage_bps: zero,
            impact_bps: zero,
            assumption_label: "portfolio projection fixture".into(),
            dynamic: None,
        },
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        protection: None,
        market_rules: MarketRuleSnapshot {
            id: RuleSnapshotId::new("portfolio-projection-rules")?,
            provenance: RuleProvenance::ExplicitScenario,
            valid_range: dataset_request.range,
            observed_at: dataset_request.range.start(),
            source_refs: vec!["synthetic-portfolio-fixture".into()],
            assumption_label: "portfolio projection fixture".into(),
            min_notional: QuoteAmount::new(Decimal::ONE)?,
            quantity_step: AssetQuantity::new(Decimal::new(1, 4))?,
            ticks: vec![TickBand {
                lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                tick: PriceKrw::new(Decimal::ONE)?,
            }],
            fee_schedule: None,
            trading_state: None,
            maintenance_windows: Vec::new(),
        },
        market_rules_history: Vec::new(),
        terminal_policy: TerminalPolicy::MarkToMarket,
        evidence_snapshot_id: None,
        pit_policy: PitPolicy::StrictPit,
        evidence_unavailable: EvidenceUnavailablePolicy::CashWithMatchedControl,
        report_clock: ReportClock {
            timezone: "UTC".into(),
            min_annualization_days: 1,
            risk_free_annual: 0.0,
        },
        seed: 9,
    };
    let config_digest = experiment_config_digest(&spec, &[])?;
    let dataset_digests = vec![(dataset_id, dataset.manifest.semantic_digest.clone())];
    let evidence_digest = None;
    let input_digest = ContentHash::of_value(&Input {
        config_digest: &config_digest,
        dataset_digests: &dataset_digests,
        evidence_digest: &evidence_digest,
    })?;
    let plan = ResolvedPlan {
        id: PlanId::from_seed(input_digest.as_str()),
        spec: spec.clone(),
        config_digest,
        input_digest,
        dataset_digests,
        evidence_digest,
        admissions: vec![ModelAdmission {
            model_id: ModelId::from_seed("portfolio-projection-admission"),
            market,
            strategy: StrategyKind::BuyAndHold,
            policy_ref: None,
            status: AdmissionStatus::Eligible,
            reasons: Vec::new(),
        }],
        policy_revisions: Vec::new(),
        warnings: Vec::new(),
        estimated_events: 8,
    };
    store.save_plan(
        &PlanRequest {
            request_id: RequestId::new("portfolio-projection-plan")?,
            spec,
        },
        &plan,
    )?;
    Ok(plan)
}

#[expect(
    clippy::too_many_lines,
    reason = "complete validated v2 frozen-policy plan fixture"
)]
pub(super) fn save_v2_policy_plan_fixture(store: &mut Store, policy: &PolicyRevision) -> PlanId {
    #[derive(serde::Serialize)]
    struct Input<'a> {
        config_digest: &'a ContentHash,
        dataset_digests: &'a [(DatasetId, ContentHash)],
        evidence_digest: &'a Option<ContentHash>,
    }

    let published = publish(store, b"policy plan dataset", time("2024-01-01T02:00:00Z"));
    let dataset_request = request("policy-plan-dataset");
    let dataset = snapshot(
        dataset_request.clone(),
        published.object.clone(),
        observation(&published.object, "100"),
    );
    let dataset_id = store
        .finish_dataset(&dataset)
        .expect("finish policy-plan dataset");
    let market = dataset_request.markets[0].clone();
    let zero_bps = BasisPoints::new(Decimal::ZERO).expect("zero bps");
    let spec = ExperimentSpec {
        schema_version: "2.0".into(),
        causal_execution: None,
        capital_mode: None,
        dataset_ids: vec![dataset_id.clone()],
        markets: vec![market.clone()],
        range: dataset_request.range,
        strategies: Vec::new(),
        policy_selections: vec![policy.snapshot.reference.clone()],
        decision_interval: CandleInterval::H1,
        execution_resolution: CandleInterval::H1,
        latency_ms: 0,
        initial_cash: QuoteAmount::new(Decimal::from(1_000)).expect("cash"),
        costs: CostPolicy {
            buy_fee_bps: zero_bps,
            sell_fee_bps: zero_bps,
            maker_fee_bps: zero_bps,
            half_spread_bps: zero_bps,
            slippage_bps: zero_bps,
            impact_bps: zero_bps,
            assumption_label: "policy fixture".into(),
            dynamic: None,
        },
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE).expect("weight"),
        },
        protection: None,
        market_rules: MarketRuleSnapshot {
            id: RuleSnapshotId::new("policy-rule").expect("rule id"),
            provenance: RuleProvenance::ExplicitScenario,
            valid_range: dataset_request.range,
            observed_at: dataset_request.range.start(),
            source_refs: vec!["synthetic-policy-fixture".into()],
            assumption_label: "policy fixture".into(),
            min_notional: QuoteAmount::new(Decimal::ONE).expect("notional"),
            quantity_step: AssetQuantity::new(Decimal::new(1, 1)).expect("quantity step"),
            ticks: vec![TickBand {
                lower_bound: QuoteAmount::new(Decimal::ZERO).expect("lower bound"),
                tick: PriceKrw::new(Decimal::ONE).expect("tick"),
            }],
            fee_schedule: None,
            trading_state: None,
            maintenance_windows: Vec::new(),
        },
        market_rules_history: Vec::new(),
        terminal_policy: TerminalPolicy::MarkToMarket,
        evidence_snapshot_id: None,
        pit_policy: PitPolicy::StrictPit,
        evidence_unavailable: EvidenceUnavailablePolicy::CashWithMatchedControl,
        report_clock: ReportClock {
            timezone: "UTC".into(),
            min_annualization_days: 1,
            risk_free_annual: 0.0,
        },
        seed: 7,
    };
    let frozen = vec![policy.snapshot.clone()];
    let config_digest = experiment_config_digest(&spec, &frozen).expect("config digest");
    let dataset_digests = vec![(dataset_id, dataset.manifest.semantic_digest.clone())];
    let evidence_digest = None;
    let input_digest = ContentHash::of_value(&Input {
        config_digest: &config_digest,
        dataset_digests: &dataset_digests,
        evidence_digest: &evidence_digest,
    })
    .expect("input digest");
    let plan_id = PlanId::from_seed(input_digest.as_str());
    let plan = ResolvedPlan {
        id: plan_id.clone(),
        spec: spec.clone(),
        config_digest,
        input_digest,
        dataset_digests,
        evidence_digest,
        admissions: vec![ModelAdmission {
            model_id: ModelId::new("policy-model").expect("model id"),
            market,
            strategy: StrategyKind::Other,
            policy_ref: Some(policy.snapshot.reference.clone()),
            status: AdmissionStatus::Eligible,
            reasons: Vec::new(),
        }],
        policy_revisions: frozen,
        warnings: Vec::new(),
        estimated_events: 10,
    };
    store
        .save_plan(
            &PlanRequest {
                request_id: RequestId::new("policy-plan-request").expect("request id"),
                spec,
            },
            &plan,
        )
        .expect("save v2 plan");
    plan_id
}

#[test]
fn reopen_idempotency_conflict_and_snapshot_immutability() {
    let root = TempRoot::new("reopen");
    let mut store = Store::open(&root.0).expect("open store");
    let published = publish(
        &store,
        br#"[{"trade_price":105}]"#,
        time("2024-01-01T02:00:00Z"),
    );
    let first_request = request("request-a");
    store
        .begin_collection(&first_request)
        .expect("begin collection");
    assert_eq!(
        store
            .begin_collection(&first_request)
            .expect("idempotent begin"),
        normalized_request_digest(&first_request).expect("request digest")
    );
    store
        .catalog_collection_raw(&first_request.request_id, &published.object)
        .expect("catalog first raw response");
    store
        .catalog_collection_raw(&first_request.request_id, &published.object)
        .expect("idempotent raw response catalog");
    let rejected = publish(&store, b"rejected response", time("2024-01-01T02:01:00Z"));
    store
        .catalog_collection_raw(&first_request.request_id, &rejected.object)
        .expect("catalog rejected raw response");
    let mut conflicting_request = first_request.clone();
    conflicting_request.warmup_bars = 1;
    assert!(matches!(
        store.begin_collection(&conflicting_request),
        Err(LabError::Conflict(_))
    ));
    let first_observation = observation(&published.object, "100");
    let first_page = page(
        &first_request,
        published.object.clone(),
        first_observation.clone(),
    );
    store.commit_page(&first_page).expect("commit page");
    store.commit_page(&first_page).expect("idempotent page");
    let all_raw = store
        .load_collection_raw_objects(&first_request.request_id)
        .expect("load all collection responses");
    assert_eq!(all_raw.len(), 2);
    assert_eq!(all_raw[0].id, published.object.id);
    assert_eq!(all_raw[1].id, rejected.object.id);
    assert_eq!(
        store
            .collection_raw_bytes(&first_request.request_id)
            .expect("load collection byte count"),
        all_raw.iter().map(|raw| raw.raw_bytes).sum::<u64>()
    );
    let resumed = store
        .load_collection_pages(&first_request.request_id, &first_request.markets[0])
        .expect("load committed pages");
    assert_eq!(resumed.len(), 1);
    assert_eq!(
        resumed[0].observations[0].content_digest,
        first_observation.content_digest
    );

    let mut conflict = first_page.clone();
    conflict.requested_to = time("2024-01-01T02:00:00Z");
    assert!(matches!(
        store.commit_page(&conflict),
        Err(LabError::Conflict(_))
    ));

    let snapshot = snapshot(first_request, published.object, first_observation);
    let id = store.finish_dataset(&snapshot).expect("finish dataset");
    assert_eq!(
        store.finish_dataset(&snapshot).expect("idempotent dataset"),
        id
    );
    let second = publish(&store, b"second source", time("2024-01-02T02:00:00Z"));
    let second_request = request("request-b");
    store
        .begin_collection(&second_request)
        .expect("begin second collection");
    let second_observation = observation(&second.object, "101");
    store
        .commit_page(&page(&second_request, second.object, second_observation))
        .expect("commit later observation");
    store.close().expect("close store");

    let store = Store::open(&root.0).expect("reopen store");
    let loaded = store
        .load_dataset(&id)
        .expect("load dataset")
        .expect("dataset exists");
    assert_eq!(
        loaded.manifest.semantic_digest,
        snapshot.manifest.semantic_digest
    );
    assert_eq!(
        loaded.observations[0].content_digest,
        snapshot.observations[0].content_digest
    );
}

#[test]
fn ready_dataset_rejects_error_quality_issue() {
    let root = TempRoot::new("ready-quality");
    let mut store = Store::open(&root.0).expect("open store");
    let published = publish(&store, b"quality", time("2024-01-01T02:00:00Z"));
    let request = request("request-quality");
    let observation = observation(&published.object, "100");
    let mut invalid = snapshot(request, published.object, observation);
    invalid.manifest.quality_issues.push(QualityIssue {
        kind: QualityKind::UnknownSourceGap,
        severity: QualitySeverity::Error,
        market: invalid.manifest.request.markets[0].clone(),
        start: time("2024-01-01T00:00:00Z"),
        end: time("2024-01-01T01:00:00Z"),
        count: 1,
        raw_object_ids: vec![invalid.manifest.raw_objects[0].id.clone()],
        detail: "fixture error".into(),
    });
    assert!(matches!(
        store.finish_dataset(&invalid),
        Err(LabError::DataCorrupt(_))
    ));
}

#[test]
fn benign_duplicate_quality_changes_provenance_not_economic_semantic() {
    let root = TempRoot::new("duplicate-quality");
    let store = Store::open(&root.0).expect("open store");
    let published = publish(&store, b"duplicate", time("2024-01-01T02:00:00Z"));
    let base = snapshot(
        request("request-duplicate-quality"),
        published.object.clone(),
        observation(&published.object, "100"),
    );
    let mut overlap = base.clone();
    overlap.manifest.quality_issues.push(QualityIssue {
        kind: QualityKind::DuplicateIdentical,
        severity: QualitySeverity::Info,
        market: overlap.manifest.request.markets[0].clone(),
        start: time("2024-01-01T00:00:00Z"),
        end: time("2024-01-01T01:00:00Z"),
        count: 1,
        raw_object_ids: vec![published.object.id],
        detail: "overlapping retrieval page".into(),
    });
    let base_digests = dataset_digests(&base).expect("base digests");
    let overlap_digests = dataset_digests(&overlap).expect("overlap digests");
    assert_eq!(base_digests.semantic, overlap_digests.semantic);
    assert_ne!(base_digests.provenance, overlap_digests.provenance);
}

#[test]
fn failed_transaction_leaves_only_identifiable_orphan() {
    let root = TempRoot::new("transaction-failure");
    let mut store = Store::open(&root.0).expect("open store");
    let published = publish(&store, b"[]", time("2024-01-01T02:00:00Z"));
    let request = request("request-fail");
    store.begin_collection(&request).expect("begin collection");
    let page = page(
        &request,
        published.object.clone(),
        observation(&published.object, "100"),
    );
    store.connection.execute_batch(
        "CREATE TRIGGER fail_page BEFORE INSERT ON collection_pages BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    ).expect("install failure trigger");
    assert!(store.commit_page(&page).is_err());
    let resumed_pages = store
        .load_collection_pages(&request.request_id, &request.markets[0])
        .expect("load pages after failed commit");
    assert!(resumed_pages.is_empty());
    let orphans = store.scan_orphans().expect("orphan scan");
    assert_eq!(orphans, vec![published.object.relative_path]);

    let oversized = RawObjectInput {
        source_url: "https://api.upbit.com/".into(),
        fetched_at: time("2024-01-01T02:00:00Z"),
        persisted_at: time("2024-01-01T02:00:00Z"),
        http_status: 200,
        remaining_req: None,
        origin: MarketDataOrigin::ExchangeObserved,
        body: vec![0; MAX_RAW_OBJECT_BYTES + 1],
    };
    assert!(matches!(
        store.publish_raw(oversized),
        Err(LabError::ResourceLimit(_))
    ));

    let failing_body = b"filesystem failure";
    let raw_hash = ContentHash::of_bytes(failing_body);
    let shard_path = root.0.join(RAW_DIR).join(&raw_hash.as_str()[..2]);
    fs::write(&shard_path, b"not a directory").expect("inject path failure");
    assert!(
        store
            .publish_raw(RawObjectInput {
                source_url: "https://api.upbit.com/".into(),
                fetched_at: time("2024-01-01T03:00:00Z"),
                persisted_at: time("2024-01-01T03:00:00Z"),
                http_status: 200,
                remaining_req: None,
                origin: MarketDataOrigin::ExchangeObserved,
                body: failing_body.to_vec(),
            })
            .is_err()
    );
}

#[test]
fn migration_checksum_and_newer_version_fail_closed() {
    let checksum_root = TempRoot::new("checksum");
    {
        let store = Store::open(&checksum_root.0).expect("open store");
        store
            .connection
            .execute(
                "UPDATE schema_migrations SET checksum='bad' WHERE version=1",
                [],
            )
            .expect("corrupt checksum");
    }
    assert!(matches!(
        Store::open(&checksum_root.0),
        Err(LabError::DataCorrupt(_))
    ));

    let version_root = TempRoot::new("newer-version");
    {
        let store = Store::open(&version_root.0).expect("open store");
        store.connection.execute("INSERT INTO schema_migrations(version,name,checksum) VALUES (99,'future','future')", []).expect("insert future migration");
    }
    assert!(matches!(
        Store::open(&version_root.0),
        Err(LabError::DataCorrupt(_))
    ));
}

fn migration_checksums_through_24(connection: &rusqlite::Connection) -> Vec<(i64, String)> {
    let mut statement = connection
        .prepare(
            "SELECT version,checksum FROM schema_migrations \
             WHERE version BETWEEN 1 AND 24 ORDER BY version",
        )
        .expect("prepare prior migration checksum readback");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("read prior migration checksums")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect prior migration checksums")
}

fn maximum_migration_version(connection: &rusqlite::Connection) -> Option<i64> {
    connection
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .expect("read latest migration version")
}

fn paper_provider_proof_index_exists(connection: &rusqlite::Connection) -> bool {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master \
             WHERE type='index' AND name='paper_session_provider_proofs')",
            [],
            |row| row.get(0),
        )
        .expect("read paper provider proof index")
}

#[test]
fn paper_provider_proof_index_migration_upgrades_and_reopens_without_rewriting_prior_checksums() {
    let root = TempRoot::new("paper-proof-index-upgrade");
    let store = Store::open(&root.0).expect("open current schema");
    assert_eq!(maximum_migration_version(&store.connection), Some(28));
    let prior_checksums = migration_checksums_through_24(&store.connection);
    assert_eq!(prior_checksums.len(), 24);
    assert!(paper_provider_proof_index_exists(&store.connection));

    store
        .connection
        .execute_batch(
            "DROP INDEX IF EXISTS paper_session_provider_proofs; \
             DROP INDEX automation_account_snapshot_observed; \
             DROP TABLE automation_debrief_receipts; \
             DROP TABLE automation_account_flow_acknowledgements; \
             DELETE FROM schema_migrations WHERE version>=25;",
        )
        .expect("simulate a schema 24 database");
    assert_eq!(maximum_migration_version(&store.connection), Some(24));
    drop(store);

    let upgraded = Store::open(&root.0).expect("upgrade schema 24 to current");
    assert_eq!(maximum_migration_version(&upgraded.connection), Some(28));
    assert_eq!(
        migration_checksums_through_24(&upgraded.connection),
        prior_checksums
    );
    assert!(paper_provider_proof_index_exists(&upgraded.connection));
    let (name, checksum): (String, String) = upgraded
        .connection
        .query_row(
            "SELECT name,checksum FROM schema_migrations WHERE version=25",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read applied migration identity");
    assert_eq!(name, "0025_paper_provider_proofs_index");
    assert_eq!(
        checksum,
        crate::contracts::ContentHash::of_bytes(
            include_str!("migrations/0025_paper_provider_proofs_index.sql").as_bytes()
        )
        .to_string()
    );
    drop(upgraded);

    let reopened = Store::open(&root.0).expect("reopen current schema");
    assert_eq!(maximum_migration_version(&reopened.connection), Some(28));
    assert_eq!(
        migration_checksums_through_24(&reopened.connection),
        prior_checksums
    );
    assert!(paper_provider_proof_index_exists(&reopened.connection));
}

#[test]
fn malformed_paper_event_rolls_back_provider_proof_index_migration() {
    let root = TempRoot::new("paper-proof-index-rollback");
    let store = Store::open(&root.0).expect("open current schema");
    let prior_checksums = migration_checksums_through_24(&store.connection);
    store
        .connection
        .execute_batch(
            "DROP INDEX IF EXISTS paper_session_provider_proofs; \
             DROP INDEX automation_account_snapshot_observed; \
             DROP TABLE automation_debrief_receipts; \
             DROP TABLE automation_account_flow_acknowledgements; \
             DELETE FROM schema_migrations WHERE version>=25; \
             PRAGMA foreign_keys=OFF; \
             PRAGMA ignore_check_constraints=ON;",
        )
        .expect("simulate schema 24 and permit corrupt test input");
    store
        .connection
        .execute(
            "INSERT INTO paper_session_events(session_id,sequence,kind,occurred_at_utc,event_json) \
             VALUES ('synthetic-corrupt-session',1,'CANDLE_PROCESSED', \
                     '2025-01-02T00:00:00Z','{')",
            [],
        )
        .expect("insert malformed historical event");
    drop(store);

    assert!(
        Store::open(&root.0).is_err(),
        "migration must fail closed on malformed historical event JSON"
    );
    let connection = rusqlite::Connection::open(root.0.join("lab.sqlite"))
        .expect("open database after failed migration");
    let applied: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM schema_migrations WHERE version=25",
            [],
            |row| row.get(0),
        )
        .expect("read failed migration ledger");
    assert_eq!(applied, 0, "failed migration must not be recorded");
    assert!(!paper_provider_proof_index_exists(&connection));
    connection
        .execute(
            "DELETE FROM paper_session_events WHERE session_id='synthetic-corrupt-session'",
            [],
        )
        .expect("remove malformed test event");
    drop(connection);

    let repaired = Store::open(&root.0).expect("retry migration after removing corrupt input");
    assert_eq!(maximum_migration_version(&repaired.connection), Some(28));
    assert_eq!(
        migration_checksums_through_24(&repaired.connection),
        prior_checksums
    );
    assert!(paper_provider_proof_index_exists(&repaired.connection));
}

#[test]
fn repeated_economic_rows_create_distinct_immutable_provenance_snapshots() {
    let root = TempRoot::new("provenance-snapshots");
    let mut store = Store::open(&root.0).expect("open store");

    let first_raw = publish(&store, b"source A", time("2024-01-01T02:00:00Z"));
    let first_request = request("request-provenance-a");
    store
        .begin_collection(&first_request)
        .expect("begin first collection");
    let first_observation = observation(&first_raw.object, "100");
    store
        .commit_page(&page(
            &first_request,
            first_raw.object.clone(),
            first_observation.clone(),
        ))
        .expect("commit first page");
    let first_snapshot = snapshot(first_request, first_raw.object.clone(), first_observation);
    let first_id = store
        .finish_dataset(&first_snapshot)
        .expect("finish first snapshot");

    let second_raw = publish(&store, b"source B", time("2024-01-02T02:00:00Z"));
    let second_request = request("request-provenance-b");
    store
        .begin_collection(&second_request)
        .expect("begin second collection");
    let second_observation = observation(&second_raw.object, "100.0");
    store
        .commit_page(&page(
            &second_request,
            second_raw.object.clone(),
            second_observation.clone(),
        ))
        .expect("commit second page");
    let second_snapshot = snapshot(
        second_request,
        second_raw.object.clone(),
        second_observation,
    );
    let second_id = store
        .finish_dataset(&second_snapshot)
        .expect("finish second snapshot");

    assert_ne!(first_id, second_id);
    assert_eq!(
        first_snapshot.manifest.semantic_digest,
        second_snapshot.manifest.semantic_digest
    );
    assert_ne!(
        first_snapshot.manifest.provenance_digest,
        second_snapshot.manifest.provenance_digest
    );
    let first_loaded = store
        .load_dataset(&first_id)
        .expect("load first snapshot")
        .expect("first snapshot exists");
    let second_loaded = store
        .load_dataset(&second_id)
        .expect("load second snapshot")
        .expect("second snapshot exists");
    assert_eq!(
        first_loaded.observations[0].raw_object_ids,
        vec![first_raw.object.id]
    );
    assert_eq!(
        second_loaded.observations[0].raw_object_ids,
        vec![second_raw.object.id]
    );
    assert_eq!(
        dataset_digests(&first_loaded)
            .expect("first recheck")
            .provenance,
        first_loaded.manifest.provenance_digest
    );
    assert_eq!(
        dataset_digests(&second_loaded)
            .expect("second recheck")
            .provenance,
        second_loaded.manifest.provenance_digest
    );
}

#[test]
fn multi_member_dataset_preserves_ordered_raw_constituent_links_and_provenance_on_round_trip() {
    let root = TempRoot::new("dataset-ordered-links");
    let mut store = Store::open(&root.0).expect("open test store");
    let expected = ordered_link_snapshot(&store, "request-ordered-links");
    let expected_semantic = expected.manifest.semantic_digest.clone();
    let expected_provenance = expected.manifest.provenance_digest.clone();

    let id = store
        .finish_dataset(&expected)
        .expect("finish ordered-link dataset");
    assert_eq!(id, expected.manifest.id);
    let loaded = store
        .load_dataset(&id)
        .expect("load ordered-link dataset")
        .expect("dataset exists");

    assert_eq!(
        serde_json::to_vec(&loaded).expect("serialize loaded dataset"),
        serde_json::to_vec(&expected).expect("serialize expected dataset")
    );
    let loaded_digests = dataset_digests(&loaded).expect("loaded dataset digests");
    assert_eq!(loaded_digests.semantic, expected_semantic);
    assert_eq!(loaded_digests.provenance, expected_provenance);
}

#[test]
fn load_dataset_rejects_member_json_identity_mismatch() {
    let root = TempRoot::new("dataset-member-json-identity");
    let mut store = Store::open(&root.0).expect("open test store");
    let expected = ordered_link_snapshot(&store, "request-member-json-identity");
    let id = store.finish_dataset(&expected).expect("finish dataset");
    let stored_member_id = expected.observations[0].id.as_str();
    let mut mismatched_observation = expected.observations[0].clone();
    mismatched_observation.id = expected.observations[1].id.clone();
    let malformed_json =
        serde_json::to_string(&mismatched_observation).expect("serialize mismatched observation");
    let changed = store
        .connection
        .execute(
            "UPDATE candle_observations SET observation_json=?1 WHERE id=?2",
            rusqlite::params![malformed_json, stored_member_id],
        )
        .expect("inject member/JSON identity mismatch");
    assert_eq!(changed, 1);

    assert!(matches!(
        store.load_dataset(&id),
        Err(LabError::DataCorrupt(_))
    ));
}

#[test]
fn backup_restore_rechecks_raw_and_dataset_hashes() {
    let root = TempRoot::new("backup-source");
    let backup_parent = TempRoot::new("backup-parent");
    let restore_parent = TempRoot::new("restore-parent");
    let backup_path = backup_parent.0.join("snapshot");
    let restore_path = restore_parent.0.join("restored");
    let mut store = Store::open(&root.0).expect("open store");
    let published = publish(&store, b"backup payload", time("2024-01-01T02:00:00Z"));
    let request = request("request-backup");
    store.begin_collection(&request).expect("begin collection");
    let observation = observation(&published.object, "100");
    store
        .commit_page(&page(
            &request,
            published.object.clone(),
            observation.clone(),
        ))
        .expect("commit page");
    let snapshot = snapshot(request, published.object, observation);
    let id = store.finish_dataset(&snapshot).expect("finish dataset");
    store.backup(&backup_path).expect("create backup");

    let restored = Store::restore(&backup_path, &restore_path).expect("restore backup");
    let loaded = restored
        .load_dataset(&id)
        .expect("load restored dataset")
        .expect("restored dataset");
    assert_eq!(
        loaded.manifest.semantic_digest,
        snapshot.manifest.semantic_digest
    );
    assert_eq!(
        loaded.manifest.provenance_digest,
        snapshot.manifest.provenance_digest
    );
    assert!(
        restored
            .scan_orphans()
            .expect("restored orphan scan")
            .is_empty()
    );

    let locked_restore = restore_parent.0.join("locked-restored");
    fs::create_dir(&locked_restore).expect("create locked restore root");
    fs::write(locked_restore.join(OWNER_LOCK_FILE), b"held by fixture").expect("create owner lock");
    assert!(matches!(
        Store::restore(&backup_path, &locked_restore),
        Err(LabError::Conflict(_))
    ));
    let locked_store =
        Store::restore_locked(&backup_path, &locked_restore).expect("restore under held lock");
    assert!(locked_restore.join(OWNER_LOCK_FILE).is_file());
    assert!(
        locked_store
            .load_dataset(&id)
            .expect("load locked restored dataset")
            .is_some()
    );

    fs::write(
        backup_path
            .join(&snapshot.manifest.raw_objects[0].relative_path)
            .join(BODY_FILE),
        b"tampered compressed body",
    )
    .expect("tamper backup raw body");
    assert!(matches!(
        Store::restore(&backup_path, restore_parent.0.join("tampered-restore")),
        Err(LabError::DataCorrupt(_))
    ));
}

#[test]
fn repeated_raw_publication_returns_original_persisted_metadata() {
    let root = TempRoot::new("raw-reuse");
    let mut store = Store::open(&root.0).expect("open store");
    let first = publish(&store, b"same body", time("2024-01-01T02:00:00Z"));
    store.catalog_raw(&first.object).expect("catalog probe raw");
    store
        .catalog_raw(&first.object)
        .expect("idempotent catalog");
    assert_eq!(
        store
            .raw_objects()
            .read_verified(&first.object)
            .expect("read verified raw"),
        b"same body"
    );
    let second = store
        .publish_raw(RawObjectInput {
            source_url: first.object.source_url.clone(),
            fetched_at: first.object.fetched_at,
            persisted_at: time("2024-01-02T02:00:00Z"),
            http_status: first.object.http_status,
            remaining_req: first.object.remaining_req.clone(),
            origin: first.object.origin,
            body: b"same body".to_vec(),
        })
        .expect("idempotent raw publication");
    assert_eq!(second.object.id, first.object.id);
    assert_eq!(second.object.persisted_at, first.object.persisted_at);
    let canonical = observation(&first.object, "100");
    let scaled = observation(&first.object, "100.0");
    assert_eq!(canonical.content_digest, scaled.content_digest);
    assert_eq!(canonical.id, scaled.id);
}

#[test]
fn durable_job_attempts_enforce_idempotency_cancel_retry_and_recovery() {
    let root = TempRoot::new("job-lifecycle");
    let mut store = Store::open(&root.0).expect("open store");
    let submission = JobSubmission {
        request_id: RequestId::new("job-request").expect("request id"),
        payload: JobPayload::Collect {
            request: request("collection-request"),
        },
    };
    let queued = store
        .submit_job(&submission, time("2024-01-01T00:00:00Z"))
        .expect("submit job");
    assert_eq!(
        store
            .submit_job(&submission, time("2024-01-01T00:01:00Z"))
            .expect("idempotent submit")
            .id,
        queued.id
    );
    let claimed = store
        .claim_next(time("2024-01-01T00:02:00Z"))
        .expect("claim query")
        .expect("claimed attempt");
    assert_eq!(claimed.state.status(), JobStatus::Running);
    store
        .update_progress(
            &claimed.id,
            &JobProgress {
                stage: "collecting".into(),
                committed_records: Some(2),
                count_unit: Some(ProgressCountUnit::DatasetRows),
                last_committed_event_seq: None,
            },
        )
        .expect("update progress");
    store
        .request_cancel(&queued.id, time("2024-01-01T00:03:00Z"))
        .expect("request cancellation");
    assert!(matches!(
        store.finish_attempt(
            &claimed.id,
            AttemptState::Interrupted {
                ended_at: time("2024-01-01T00:04:00Z"),
                reason: "wrong terminal after cancel".into(),
            },
        ),
        Err(LabError::Cancelled(_))
    ));
    store
        .finish_attempt(
            &claimed.id,
            AttemptState::Cancelled {
                ended_at: time("2024-01-01T00:04:00Z"),
                reason: "cancelled".into(),
            },
        )
        .expect("finish cancelled");
    let retried = store
        .retry_job(&queued.id, time("2024-01-01T00:05:00Z"))
        .expect("retry job");
    assert_eq!(retried.attempts.len(), 2);
    store
        .claim_next(time("2024-01-01T00:06:00Z"))
        .expect("claim retry")
        .expect("retried attempt");
    assert_eq!(
        store
            .recover_interrupted(time("2024-01-01T00:07:00Z"))
            .expect("recover running"),
        1
    );
    let recovered = store.get_job(&queued.id).expect("get job").expect("job");
    assert_eq!(recovered.attempts[1].state.status(), JobStatus::Interrupted);
    store
        .connection
        .execute(
            "UPDATE job_attempts SET attempt_number=32 WHERE id=?1",
            [recovered.attempts[1].id.as_str()],
        )
        .expect("move fixture to attempt cap");
    store
        .connection
        .execute(
            "UPDATE jobs SET current_attempt_number=32 WHERE id=?1",
            [queued.id.as_str()],
        )
        .expect("move job to attempt cap");
    assert!(matches!(
        store.retry_job(&queued.id, time("2024-01-01T00:08:00Z")),
        Err(LabError::ResourceLimit(_))
    ));
}

#[test]
fn durable_job_queue_rejects_ninth_queued_request() {
    let root = TempRoot::new("job-capacity");
    let mut store = Store::open(&root.0).expect("open store");
    for index in 0..8 {
        let submission = JobSubmission {
            request_id: RequestId::new(format!("job-{index}")).expect("job request id"),
            payload: JobPayload::Collect {
                request: request(&format!("collect-{index}")),
            },
        };
        store
            .submit_job(&submission, time("2024-01-01T00:00:00Z"))
            .expect("queue within limit");
    }
    let ninth = JobSubmission {
        request_id: RequestId::new("job-9").expect("job request id"),
        payload: JobPayload::Collect {
            request: request("collect-9"),
        },
    };
    assert!(matches!(
        store.submit_job(&ninth, time("2024-01-01T00:00:00Z")),
        Err(LabError::CapacityExceeded(_))
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single cancellation race and transaction rollback publication fixture"
)]
fn attempt_publication_loses_cancel_race_and_rolls_back_injected_failure() {
    let root = TempRoot::new("attempt-publication");
    let mut store = Store::open(&root.0).expect("open store");
    // This storage-level publication/CAS fixture needs a valid queued request,
    // independent of artifact parsing, which is exercised by Verify tests.
    let submit = |request_id: &str| JobSubmission {
        request_id: RequestId::new(request_id).expect("request id"),
        payload: JobPayload::Collect {
            request: request(request_id),
        },
    };
    let report = |check_id: &str| ValidationReport {
        check_id: check_id.into(),
        status: ValidationStatus::Pass,
        run_id: None,
        input_digest: ContentHash::of_bytes(check_id.as_bytes()),
        checked_models: 0,
        checked_fills: 0,
        checked_marks: 0,
        findings: Vec::new(),
    };

    let cancelled_job = store
        .submit_job(&submit("publish-cancel"), time("2024-01-01T00:00:00Z"))
        .expect("submit cancel-race job");
    let cancelled_attempt = store
        .claim_next(time("2024-01-01T00:01:00Z"))
        .expect("claim cancel-race job")
        .expect("attempt");
    store
        .request_cancel(&cancelled_job.id, time("2024-01-01T00:02:00Z"))
        .expect("request cancellation");
    let cancelled_report = report("cancel-race-report");
    let cancelled_terminal = AttemptState::Completed {
        ended_at: time("2024-01-01T00:03:00Z"),
        output: JobOutput::Validation {
            report: cancelled_report.clone(),
        },
    };
    assert!(matches!(
        store.publish_attempt(
            &cancelled_attempt.id,
            cancelled_terminal,
            AttemptPublication::Validation(cancelled_report),
        ),
        Err(LabError::Cancelled(_))
    ));
    let cancelled_count: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM validation_results WHERE check_id='cancel-race-report'",
            [],
            |row| row.get(0),
        )
        .expect("count cancel-race reports");
    assert_eq!(cancelled_count, 0);

    assert_eq!(
        store
            .recover_interrupted(time("2024-01-01T00:04:00Z"))
            .expect("recover cancel-requested attempt"),
        1
    );
    assert_eq!(
        store
            .load_attempt(&cancelled_attempt.id)
            .expect("load recovered cancellation")
            .state
            .status(),
        JobStatus::Cancelled
    );
    let rollback_job = store
        .submit_job(&submit("publish-rollback"), time("2024-01-01T00:05:00Z"))
        .expect("submit rollback job");
    let rollback_attempt = store
        .claim_next(time("2024-01-01T00:06:00Z"))
        .expect("claim rollback job")
        .expect("attempt");
    store.connection.execute_batch(
        "CREATE TRIGGER fail_attempt_publication BEFORE UPDATE OF status ON job_attempts WHEN NEW.status='COMPLETED' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    ).expect("inject publication failure");
    let rollback_report = report("rollback-report");
    let rollback_terminal = AttemptState::Completed {
        ended_at: time("2024-01-01T00:07:00Z"),
        output: JobOutput::Validation {
            report: rollback_report.clone(),
        },
    };
    assert!(
        store
            .publish_attempt(
                &rollback_attempt.id,
                rollback_terminal,
                AttemptPublication::Validation(rollback_report),
            )
            .is_err()
    );
    let rollback_count: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM validation_results WHERE check_id='rollback-report'",
            [],
            |row| row.get(0),
        )
        .expect("count rollback reports");
    assert_eq!(rollback_count, 0);
    assert_eq!(
        store
            .load_attempt(&rollback_attempt.id)
            .expect("load rollback attempt")
            .state
            .status(),
        JobStatus::Running
    );
    store
        .connection
        .execute_batch("DROP TRIGGER fail_attempt_publication;")
        .expect("remove publication failure");
    let completed_report = report("rollback-report");
    store
        .publish_attempt(
            &rollback_attempt.id,
            AttemptState::Completed {
                ended_at: time("2024-01-01T00:08:00Z"),
                output: JobOutput::Validation {
                    report: completed_report.clone(),
                },
            },
            AttemptPublication::Validation(completed_report),
        )
        .expect("publish validation after rollback");
    store
        .connection
        .execute(
            "UPDATE job_attempts SET progress_stage='queued',committed_records=0,last_committed_event_seq=0 WHERE id=?1",
            [rollback_attempt.id.as_str()],
        )
        .expect("simulate historical stale terminal progress");
    let projected = store
        .get_job(&rollback_job.id)
        .expect("load historical projection")
        .expect("job exists");
    assert_eq!(projected.attempts[0].progress.stage, "validation_completed");
    assert_eq!(projected.attempts[0].progress.committed_records, Some(0));
    assert_eq!(
        projected.attempts[0].progress.count_unit,
        Some(ProgressCountUnit::CheckedModels)
    );
    assert_eq!(
        projected.attempts[0].progress.last_committed_event_seq,
        None
    );
}

#[test]
fn prepared_dataset_is_not_frozen_after_cancellation_wins() {
    let root = TempRoot::new("dataset-publication-cancel");
    let mut store = Store::open(&root.0).expect("open store");
    let published = publish(&store, b"prepared dataset", time("2024-01-01T02:00:00Z"));
    let collect_request = request("prepared-collection");
    store
        .begin_collection(&collect_request)
        .expect("begin collection");
    let row = observation(&published.object, "100");
    store
        .commit_page(&page(
            &collect_request,
            published.object.clone(),
            row.clone(),
        ))
        .expect("commit prepared page");
    let prepared = snapshot(collect_request.clone(), published.object, row);
    let job = store
        .submit_job(
            &JobSubmission {
                request_id: RequestId::new("prepared-job").expect("job request id"),
                payload: JobPayload::Collect {
                    request: collect_request,
                },
            },
            time("2024-01-01T02:01:00Z"),
        )
        .expect("submit collection job");
    let attempt = store
        .claim_next(time("2024-01-01T02:02:00Z"))
        .expect("claim collection job")
        .expect("attempt");
    store
        .request_cancel(&job.id, time("2024-01-01T02:03:00Z"))
        .expect("request cancellation");
    let terminal = AttemptState::Completed {
        ended_at: time("2024-01-01T02:04:00Z"),
        output: JobOutput::Dataset {
            dataset_id: prepared.manifest.id.clone(),
        },
    };
    assert!(matches!(
        store.publish_attempt(
            &attempt.id,
            terminal,
            AttemptPublication::Dataset(Box::new(prepared.clone())),
        ),
        Err(LabError::Cancelled(_))
    ));
    assert!(
        store
            .load_dataset(&prepared.manifest.id)
            .expect("load cancelled dataset")
            .is_none()
    );
}

#[test]
fn root_reservations_share_capacity_with_raw_publication() {
    let root = TempRoot::new("root-reservation");
    let store = Store::open(&root.0).expect("open store");
    let guard = store
        .reserve_root_bytes(MAX_EXPORT_RESERVATION_BYTES)
        .expect("reserve bounded export");
    publish(
        &store,
        b"raw while export reserved",
        time("2024-01-01T02:00:00Z"),
    );
    assert!(matches!(
        store.reserve_root_bytes(MAX_DATA_ROOT_BYTES),
        Err(LabError::ResourceLimit(_))
    ));
    drop(guard);
    assert!(matches!(
        store.reserve_root_bytes(0),
        Err(LabError::InvalidConfig(_))
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single derived publication and atomic rollback fixture"
)]
fn derived_dataset_and_lineage_commit_atomically() {
    const TRANSFORM: &str = "utc-ohlcv-sum-v1";
    let root = TempRoot::new("derived-lineage");
    let mut store = Store::open(&root.0).expect("open store");
    let published = publish(&store, b"four source bars", time("2024-01-01T05:00:00Z"));
    let source_request = CollectRequest {
        request_id: RequestId::new("source-four-hours").expect("request id"),
        markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
        range: UtcRange::new(time("2024-01-01T00:00:00Z"), time("2024-01-01T04:00:00Z"))
            .expect("range"),
        data_resolution: CandleInterval::H1,
        warmup_bars: 0,
        completed_only: true,
    };
    let source_rows = (0..4)
        .map(|hour| {
            observation_at(
                &published.object,
                &format!("2024-01-01T{hour:02}:00:00Z"),
                &format!("{}", 100 + hour),
            )
        })
        .collect::<Vec<_>>();
    let placeholder = ContentHash::of_bytes(b"placeholder");
    let mut source = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: "1".into(),
            id: DatasetId::new("source-placeholder").expect("dataset id"),
            request: source_request.clone(),
            coverage: source_request.range,
            status: DatasetStatus::Ready,
            row_count: 4,
            normalizer_version: crate::contracts::NORMALIZER_VERSION.into(),
            gap_policy: "reject".into(),
            semantic_digest: placeholder.clone(),
            provenance_digest: placeholder.clone(),
            origin: MarketDataOrigin::ExchangeObserved,
            raw_objects: vec![published.object.clone()],
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations: source_rows,
    };
    let source_digests = dataset_digests(&source).expect("source digests");
    source.manifest.id = dataset_id(&source_digests);
    source.manifest.semantic_digest = source_digests.semantic;
    source.manifest.provenance_digest = source_digests.provenance;
    let source_id = store
        .finish_dataset(&source)
        .expect("finish source dataset");

    let target = CandleInterval::H4;
    let request_seed =
        serde_json::to_string(&(source_id.clone(), target, TRANSFORM)).expect("request seed");
    let derived_request = CollectRequest {
        request_id: RequestId::from_seed(&request_seed),
        markets: source_request.markets.clone(),
        range: source_request.range,
        data_resolution: target,
        warmup_bars: 0,
        completed_only: true,
    };
    let derived_rows =
        crate::contracts::resample(&source.observations, target).expect("resample source rows");
    let mut derived = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: source.manifest.schema_version.clone(),
            id: DatasetId::new("derived-placeholder").expect("dataset id"),
            request: derived_request.clone(),
            coverage: derived_request.range,
            status: DatasetStatus::Ready,
            row_count: 1,
            normalizer_version: format!("{}+{TRANSFORM}", crate::contracts::NORMALIZER_VERSION),
            gap_policy: source.manifest.gap_policy.clone(),
            semantic_digest: placeholder.clone(),
            provenance_digest: placeholder,
            origin: source.manifest.origin,
            raw_objects: source.manifest.raw_objects.clone(),
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations: derived_rows,
    };
    let derived_digests = dataset_digests(&derived).expect("derived digests");
    derived.manifest.id = dataset_id(&derived_digests);
    derived.manifest.semantic_digest = derived_digests.semantic;
    derived.manifest.provenance_digest = derived_digests.provenance;

    store.connection.execute_batch(
        "CREATE TRIGGER fail_derived_lineage BEFORE INSERT ON dataset_derivations BEGIN SELECT RAISE(ABORT, 'injected'); END;",
    ).expect("inject lineage failure");
    assert!(
        store
            .finish_derived_dataset(&source_id, &derived, TRANSFORM)
            .is_err()
    );
    assert!(
        store
            .load_dataset(&derived.manifest.id)
            .expect("load after rollback")
            .is_none()
    );
    store
        .connection
        .execute_batch("DROP TRIGGER fail_derived_lineage;")
        .expect("remove failure trigger");
    let derived_id = store
        .finish_derived_dataset(&source_id, &derived, TRANSFORM)
        .expect("finish derived dataset");
    let lineage = store
        .load_dataset_derivation(&derived_id)
        .expect("load lineage")
        .expect("lineage exists");
    assert_eq!(lineage.source_dataset_id, source_id);
    assert_eq!(lineage.target_interval, target);
    assert_eq!(lineage.transform_version, TRANSFORM);
}

#[test]
fn semantic_fact_ids_are_isolated_by_run_and_model() {
    let root = TempRoot::new("run-scoped-fact-ids");
    let store = Store::open(&root.0).expect("open store");
    store.connection.execute_batch(
        r"
        INSERT INTO plans(id,request_id,config_digest,input_digest,original_request_json,resolved_plan_json)
        VALUES ('plan-a','plan-request-a','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','{}','{}');
        INSERT INTO plans(id,request_id,config_digest,input_digest,original_request_json,resolved_plan_json)
        VALUES ('plan-b','plan-request-b','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','{}','{}');
        INSERT INTO jobs VALUES ('job-a','job-request-a','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','BACKTEST','{}',1,'RUNNING',0);
        INSERT INTO jobs VALUES ('job-b','job-request-b','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','BACKTEST','{}',1,'RUNNING',0);
        INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,state_json,progress_stage,committed_records,last_committed_event_seq,queued_at_ms,started_at_ms)
        VALUES ('attempt-a','job-a',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','RUNNING','{}','running',0,0,0,0);
        INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,state_json,progress_stage,committed_records,last_committed_event_seq,queued_at_ms,started_at_ms)
        VALUES ('attempt-b','job-b',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','RUNNING','{}','running',0,0,0,0);
        INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,last_committed_event_seq,manifest_json)
        VALUES ('run-a','job-a','attempt-a','plan-a','RUNNING',0,5,'{}');
        INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,last_committed_event_seq,manifest_json)
        VALUES ('run-b','job-b','attempt-b','plan-b','RUNNING',0,5,'{}');
        INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json)
        VALUES ('run-a','model-x','KRW-BTC','S1','{}'),('run-b','model-x','KRW-BTC','S1','{}');
        INSERT INTO candle_observations VALUES ('obs-x','KRW-BTC','h1',0,3600000,'1','1','1','1','1','1',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','{}');
        INSERT INTO run_events VALUES
          ('run-a',1,'model-x','SIGNAL',0,'signal-x'),('run-a',2,'model-x','ORDER_EVENT',0,'order-x'),
          ('run-a',3,'model-x','FILL',0,'fill-x'),('run-a',4,'model-x','ACCOUNT_MARK',0,'mark-4'),
          ('run-b',1,'model-x','SIGNAL',0,'signal-x'),('run-b',2,'model-x','ORDER_EVENT',0,'order-x'),
          ('run-b',3,'model-x','FILL',0,'fill-x'),('run-b',4,'model-x','ACCOUNT_MARK',0,'mark-4'),
          ('run-b',5,'model-x','SIGNAL',0,'signal-only-b');
        INSERT INTO signals VALUES
          ('signal-x','run-a','model-x',1,'KRW-BTC',0,0,1,'{}'),
          ('signal-x','run-b','model-x',1,'KRW-BTC',0,0,1,'{}'),
          ('signal-only-b','run-b','model-x',5,'KRW-BTC',0,0,1,'{}');
        INSERT INTO order_identities VALUES
          ('run-a','model-x','order-x','signal-x'),('run-b','model-x','order-x','signal-x');
        INSERT INTO order_events VALUES
          ('run-a','model-x',2,'order-x','CREATED',0,'{}'),
          ('run-b','model-x',2,'order-x','CREATED',0,'{}');
        INSERT INTO episode_identities VALUES
          ('run-a','model-x','episode-x'),('run-b','model-x','episode-x');
        INSERT INTO fills(fill_id,run_id,model_id,event_seq,order_id,episode_id,accounting_mark_seq,price_decimal,qty_decimal,notional_decimal,fee_decimal,source_bar_id,record_json,liquidity_source_bar_id,liquidity_source_close_time_ms)
        VALUES
          ('fill-x','run-a','model-x',3,'order-x','episode-x',4,'1','1','1','0','obs-x','{}','obs-x',3600000),
          ('fill-x','run-b','model-x',3,'order-x','episode-x',4,'1','1','1','0','obs-x','{}','obs-x',3600000);
        ",
    ).expect("insert identical semantic facts in two runs");
    let count: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM signals WHERE signal_id='signal-x'",
            [],
            |row| row.get(0),
        )
        .expect("count signals");
    assert_eq!(count, 2);
    assert!(store.connection.execute(
        "INSERT INTO order_identities(run_id,model_id,order_id,parent_signal_id) VALUES ('run-a','model-x','cross-order','signal-only-b')",
        [],
    ).is_err());
    assert!(
        store
            .connection
            .execute(
                "INSERT INTO signals VALUES ('signal-x','run-a','model-x',5,'KRW-BTC',0,0,1,'{}')",
                [],
            )
            .is_err()
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single immutable policy CAS, history, freeze and isolation regression"
)]
fn policy_revisions_are_idempotent_cas_frozen_and_isolated() {
    let root = TempRoot::new("policy-registry");
    let mut store = Store::open(&root.0).expect("open store");
    let definition = |name: &str, description: &str| PolicyDefinition {
        schema_version: "1.0".into(),
        name: name.into(),
        description: description.into(),
        program: PolicyProgram::Builtin {
            strategy: StrategySpec::BuyAndHold,
        },
    };
    let create_a = PolicyWrite::Create {
        request_id: RequestId::new("policy-create-a").expect("request id"),
        definition: definition("Policy A", "first"),
    };
    let first = store
        .write_policy(&create_a, time("2024-01-01T00:00:00.123456789Z"))
        .expect("create policy A");
    assert_eq!(
        serde_json::to_value(
            store
                .write_policy(&create_a, time("2024-01-02T00:00:00Z"))
                .expect("idempotent create")
        )
        .expect("retry JSON"),
        serde_json::to_value(&first).expect("original JSON")
    );
    let frozen_plan_id = save_v2_policy_plan_fixture(&mut store, &first);
    let second_policy = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("policy-create-b").expect("request id"),
                definition: definition("Policy B", "isolated"),
            },
            time("2024-01-01T00:01:00Z"),
        )
        .expect("create policy B");
    assert_ne!(
        first.snapshot.reference.policy_id,
        second_policy.snapshot.reference.policy_id
    );
    let revise = PolicyWrite::Revise {
        request_id: RequestId::new("policy-revise-a").expect("request id"),
        policy_id: first.snapshot.reference.policy_id.clone(),
        expected_parent_revision_id: first.snapshot.reference.revision_id.clone(),
        definition: definition("Policy A", "second"),
    };
    let second = store
        .write_policy(&revise, time("2024-01-01T01:00:00Z"))
        .expect("revise policy A");
    assert_eq!(second.snapshot.revision_number, 2);
    assert!(matches!(
        store.write_policy(
            &PolicyWrite::Revise {
                request_id: RequestId::new("policy-stale-a").expect("request id"),
                policy_id: first.snapshot.reference.policy_id.clone(),
                expected_parent_revision_id: first.snapshot.reference.revision_id.clone(),
                definition: definition("Policy A", "stale"),
            },
            time("2024-01-01T02:00:00Z"),
        ),
        Err(LabError::Conflict(_))
    ));
    let loaded_first = store
        .load_policy_revision(&first.snapshot.reference)
        .expect("load first revision")
        .expect("first revision exists");
    assert_eq!(loaded_first.snapshot.definition.description, "first");
    let history = store
        .policy_history(&first.snapshot.reference.policy_id, None, 100)
        .expect("policy history");
    assert_eq!(history.items.len(), 2);
    assert_eq!(history.items[0].revision_number, 2);
    let listed = store.list_policies(None, 1).expect("list policies");
    assert_eq!(listed.items.len(), 1);
    assert!(listed.next_cursor.is_some());

    let builtins = crate::contracts::builtin_policy_definitions().expect("builtin definitions");
    store
        .seed_builtin_policies(&builtins, time("2024-01-01T03:00:00Z"))
        .expect("seed builtins");
    let (builtin_id, _, builtin_definition) = &builtins[0];
    let builtin_head = store
        .policy_history(builtin_id, None, 1)
        .expect("builtin history")
        .items[0]
        .reference
        .clone();
    let mut edited_builtin = builtin_definition.clone();
    edited_builtin.description = "edited builtin head".into();
    let edited = store
        .write_policy(
            &PolicyWrite::Revise {
                request_id: RequestId::new("edit-builtin").expect("request id"),
                policy_id: builtin_id.clone(),
                expected_parent_revision_id: builtin_head.revision_id,
                definition: edited_builtin,
            },
            time("2024-01-01T04:00:00Z"),
        )
        .expect("edit builtin");
    store
        .seed_builtin_policies(&builtins, time("2024-01-01T05:00:00Z"))
        .expect("reopen seed skips existing builtins");
    let after_reseed = store
        .policy_history(builtin_id, None, 1)
        .expect("builtin history after reseed");
    assert_eq!(after_reseed.items[0].reference, edited.snapshot.reference);

    let frozen_plan = store
        .load_plan(&frozen_plan_id)
        .expect("load frozen plan")
        .expect("frozen plan exists");
    assert_eq!(
        frozen_plan.resolved.policy_revisions[0].reference,
        first.snapshot.reference
    );
    let original_json = serde_json::to_string(&frozen_plan.resolved).expect("plan json");
    let mut tampered = frozen_plan.resolved.clone();
    tampered.policy_revisions[0].definition.description = "tampered frozen body".into();
    let tampered_digest =
        ContentHash::of_value(&tampered.policy_revisions[0].definition).expect("tampered digest");
    tampered.policy_revisions[0].reference.definition_digest = tampered_digest;
    let tampered_reference = tampered.policy_revisions[0].reference.clone();
    tampered.spec.policy_selections[0] = tampered_reference.clone();
    tampered.admissions[0].policy_ref = Some(tampered_reference);
    store
        .connection
        .execute(
            "UPDATE plans SET resolved_plan_json=?1 WHERE id=?2",
            params![
                serde_json::to_string(&tampered).expect("tampered plan json"),
                frozen_plan_id.as_str()
            ],
        )
        .expect("tamper resolved plan body");
    assert!(store.load_plan(&frozen_plan_id).is_err());
    store
        .connection
        .execute(
            "UPDATE plans SET resolved_plan_json=?1 WHERE id=?2",
            params![original_json, frozen_plan_id.as_str()],
        )
        .expect("restore resolved plan json");
    store
        .connection
        .execute(
            "UPDATE plan_policy_revisions SET frozen_json=?1 WHERE plan_id=?2",
            params![
                serde_json::to_string(&second.snapshot).expect("second frozen json"),
                frozen_plan_id.as_str()
            ],
        )
        .expect("tamper frozen policy row");
    assert!(store.load_plan(&frozen_plan_id).is_err());
}

fn hard_delete_request(preview: &DeletePreview, cascade: bool) -> HardDeleteRequest {
    HardDeleteRequest {
        preview: preview.clone(),
        cascade,
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one journey covers cascade scope, restrict refusal, restart recovery and reseeding"
)]
fn policy_cascade_delete_removes_frozen_plans_and_reseeding_stays_explicit() {
    let root = TempRoot::new("delete-policy-cascade");
    let mut store = Store::open(&root.0).expect("open store");
    let builtins = builtin_policy_definitions().expect("builtin policy definitions");
    assert!(
        store
            .seed_builtin_policies_once(&builtins, time("2024-01-01T00:00:00Z"))
            .expect("first seed")
    );
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "Research Policy".into(),
        description: "user research policy".into(),
        program: PolicyProgram::Builtin {
            strategy: StrategySpec::BuyAndHold,
        },
    };
    let policy = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("delete-policy-create").expect("request id"),
                definition,
            },
            time("2024-01-01T00:01:00Z"),
        )
        .expect("create policy");
    let frozen_plan_id = save_v2_policy_plan_fixture(&mut store, &policy);
    let plan_dataset_ids = store
        .load_plan(&frozen_plan_id)
        .expect("load frozen plan")
        .expect("plan present")
        .resolved
        .spec
        .dataset_ids
        .clone();

    let resource = DeleteResource::Policy {
        policy_id: policy.snapshot.reference.policy_id.clone(),
    };
    let preview = store
        .delete_preview(&resource, time("2024-01-02T00:00:00Z"))
        .expect("preview");
    assert!(preview.cascade_required);
    assert!(
        preview
            .blockers
            .iter()
            .any(|blocker| blocker.class == DeleteBlockerClass::LiveReference)
    );
    assert!(
        preview
            .cascade
            .iter()
            .any(|group| group.kind == DeleteEntryKind::Plan)
    );
    // Restrict refuses without cascade.
    assert!(matches!(
        store.execute_hard_delete(
            &hard_delete_request(&preview, false),
            time("2024-01-02T00:01:00Z")
        ),
        Err(LabError::Conflict(_))
    ));
    let outcome = store
        .execute_hard_delete(
            &hard_delete_request(&preview, true),
            time("2024-01-02T00:01:00Z"),
        )
        .expect("cascade delete");
    // Deletion folds the WAL cheaply (passive checkpoint); physical
    // compaction moved to the explicit maintenance compact operation.
    assert!(outcome.vacuumed);
    assert!(
        store
            .load_policy_revision(&policy.snapshot.reference)
            .expect("load")
            .is_none()
    );
    assert!(
        store
            .load_plan(&frozen_plan_id)
            .expect("load plan")
            .is_none()
    );
    // Frozen plans reference datasets but never own them: the shared snapshots
    // survive and only the plan (and its runs) go with the policy.
    for dataset_id in &plan_dataset_ids {
        assert!(store.load_dataset(dataset_id).expect("load").is_some());
    }
    assert!(matches!(
        store.delete_preview(&resource, time("2024-01-02T00:02:00Z")),
        Err(LabError::InvalidConfig(_))
    ));

    // A deleted built-in is never re-created by a plain reopen or reseed-once.
    assert!(store.list_policies(None, 100).is_ok());
    store.close().expect("close");
    let mut reopened = Store::open(&root.0).expect("reopen");
    assert!(
        !reopened
            .seed_builtin_policies_once(&builtins, time("2024-01-03T00:00:00Z"))
            .expect("seed once after reopen")
    );
    assert!(
        reopened
            .load_policy_revision(&policy.snapshot.reference)
            .expect("load")
            .is_none()
    );
    // Explicit reinstallation is the only path back, and it restores only
    // builtins: the deleted user research policy stays gone.
    reopened
        .seed_builtin_policies(&builtins, time("2024-01-04T00:00:00Z"))
        .expect("explicit reinstall");
    let reinstalled = reopened
        .list_policies(None, 100)
        .expect("list after reinstall");
    let ids: Vec<_> = reinstalled
        .items
        .iter()
        .map(|header| header.policy_id.clone())
        .collect();
    assert!(ids.contains(&builtins[0].0));
    assert!(!ids.contains(&policy.snapshot.reference.policy_id));
    reopened.close().expect("close");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one shared-raw deletion lifecycle proves exclusive cleanup, proof retention, stale preview and active-job refusal"
)]
fn dataset_hard_delete_removes_exclusive_files_refuses_stale_and_active_jobs() {
    let root = TempRoot::new("delete-dataset-files");
    let mut store = Store::open(&root.0).expect("open store");
    let first = publish(&store, b"delete-dataset-a", time("2024-01-01T02:00:00Z"));
    let second = publish(&store, b"delete-dataset-b", time("2024-01-01T02:01:00Z"));
    let request_a = request("delete-a");
    let request_b = request("delete-b");
    let dataset_a = store
        .finish_dataset(&snapshot(
            request_a.clone(),
            first.object.clone(),
            observation(&first.object, "100"),
        ))
        .expect("finish dataset a");
    let dataset_b = store
        .finish_dataset(&snapshot(
            request_b.clone(),
            second.object.clone(),
            observation(&second.object, "200"),
        ))
        .expect("finish dataset b");
    let raw_a_path = root.0.join(&first.object.relative_path);
    let raw_b_path = root.0.join(&second.object.relative_path);
    assert!(raw_a_path.exists() && raw_b_path.exists());

    let resource = DeleteResource::Dataset {
        dataset_id: dataset_a.clone(),
    };
    let preview = store
        .delete_preview(&resource, time("2024-01-02T00:00:00Z"))
        .expect("preview");
    assert!(!preview.cascade_required);
    assert_eq!(preview.exclusive_file_count, 1);
    assert_eq!(preview.blockers, Vec::new());
    // A stale digest cannot execute even inside the validity window.
    let mut stale = hard_delete_request(&preview, false);
    stale.preview.scope_digest = ContentHash::of_bytes(b"stale-scope");
    assert!(matches!(
        store.execute_hard_delete(&stale, time("2024-01-02T00:01:00Z")),
        Err(LabError::Conflict(_))
    ));
    // An expired preview is refused even with a valid token.
    let expired = hard_delete_request(&preview, false);
    assert!(matches!(
        store.execute_hard_delete(&expired, preview.expires_at),
        Err(LabError::Conflict(_))
    ));
    // An extended expiry without a matching token is refused as a token mismatch.
    let mut extended = hard_delete_request(&preview, false);
    extended.preview.expires_at = time("2024-01-03T00:00:00Z");
    assert!(matches!(
        store.execute_hard_delete(&extended, time("2024-01-02T00:01:00Z")),
        Err(LabError::Conflict(message)) if message.contains("token does not match")
    ));
    // Another resource cannot ride on this preview: its recomputed scope differs.
    let mut retargeted = hard_delete_request(&preview, false);
    retargeted.preview.resource = DeleteResource::Dataset {
        dataset_id: dataset_b.clone(),
    };
    assert!(matches!(
        store.execute_hard_delete(&retargeted, time("2024-01-02T00:01:00Z")),
        Err(LabError::Conflict(message)) if message.contains("scope changed")
    ));
    assert!(store.load_dataset(&dataset_b).expect("load").is_some());

    // Informational fields are not bound: altering them is accepted, and the
    // server still deletes exactly its recomputed scope of `resource`.
    let mut informational = hard_delete_request(&preview, false);
    informational.preview.cascade_required = true;
    informational.preview.cascade = Vec::new();
    informational.preview.retained_shared = Vec::new();
    informational.preview.reclaimable_file_bytes = None;
    informational.preview.exclusive_file_count = 99;
    informational.preview.db_row_estimate = 0;
    informational.preview.irreversible = false;
    let outcome = store
        .execute_hard_delete(&informational, time("2024-01-02T00:01:00Z"))
        .expect("delete dataset a");
    assert_eq!(outcome.resource, resource);
    assert!(outcome.deleted_db_rows > 0);
    assert_eq!(outcome.deleted_files, 1);
    assert!(!raw_a_path.exists());
    assert!(raw_b_path.exists());
    assert!(store.load_dataset(&dataset_a).expect("load").is_none());
    assert!(store.load_dataset(&dataset_b).expect("load").is_some());

    // A pending source-evidence reference must retain its raw even when the
    // dataset/observation that also owns it is deleted. This is an isolated FK
    // fixture, not a confirmed provider-absence claim.
    let digest = ContentHash::of_bytes(b"SYNTHETIC_TEST_ONLY retention reference");
    store.connection.execute(
        "INSERT INTO provider_absence_pending_reads(\
             market,interval,start_ms,end_ms,pre_anchor_id,pre_anchor_digest,post_anchor_id,post_anchor_digest,\
             first_raw_object_id,first_fetched_at_ms,first_body_digest,first_request_scope_digest) \
         VALUES ('KRW-BTC','m5',0,300000,'fixture-pre',?1,'fixture-post',?1,?2,?3,?4,?1)",
        params![digest.as_str(), second.object.id.as_str(), timestamp_ms(second.object.fetched_at), second.object.raw_sha256.as_str()],
    ).expect("seed a pending raw-reference retention fixture");
    let retained = store
        .delete_preview(
            &DeleteResource::Dataset {
                dataset_id: dataset_b.clone(),
            },
            time("2024-01-02T00:01:00Z"),
        )
        .expect("preview dataset with source-evidence reference");
    assert_eq!(retained.exclusive_file_count, 0);
    assert!(
        retained
            .retained_shared
            .iter()
            .any(|group| group.kind == DeleteEntryKind::RawObject && group.count == 1)
    );
    store
        .execute_hard_delete(
            &hard_delete_request(&retained, false),
            time("2024-01-02T00:01:00Z"),
        )
        .expect("delete dataset while retaining source evidence");
    assert!(store.load_dataset(&dataset_b).expect("load").is_none());
    assert!(raw_b_path.exists());
    store
        .raw_objects()
        .read_verified(&second.object)
        .expect("retained raw stays verifiable");
    assert!(store.scan_orphans().expect("orphan scan").is_empty());

    // Queued jobs in scope refuse deletion even with cascade.
    let job = store
        .submit_job(
            &JobSubmission {
                request_id: RequestId::new("delete-active-job").expect("request id"),
                payload: JobPayload::Collect {
                    request: request("delete-active-job-data"),
                },
            },
            time("2024-01-02T00:02:00Z"),
        )
        .expect("submit queued job");
    let preview = store
        .delete_preview(
            &DeleteResource::Job {
                job_id: job.id.clone(),
            },
            time("2024-01-02T00:03:00Z"),
        )
        .expect("preview active job");
    assert!(
        preview
            .blockers
            .iter()
            .any(|blocker| blocker.class == DeleteBlockerClass::ActiveJob)
    );
    assert!(matches!(
        store.execute_hard_delete(
            &hard_delete_request(&preview, true),
            time("2024-01-02T00:03:00Z")
        ),
        Err(LabError::Conflict(_))
    ));
    // The store still closes cleanly with the queued job retained.
    store.close().expect("close");
}

#[test]
fn slim_pages_store_headers_only_and_legacy_rows_still_rebuild() {
    let root = TempRoot::new("slim-legacy-pages");
    let mut store = Store::open(&root.0).expect("open store");
    let first = publish(&store, b"slim-page-raw", time("2024-01-01T02:00:00Z"));
    let second = publish(&store, b"legacy-page-raw", time("2024-01-01T02:01:00Z"));
    let request = request("slim-legacy");
    store.begin_collection(&request).expect("begin collection");

    let slim_page = page(
        &request,
        first.object.clone(),
        observation_at(&first.object, "2024-01-01T00:00:00Z", "100"),
    );
    store.commit_page(&slim_page).expect("commit slim page");
    store.commit_page(&slim_page).expect("idempotent recommit");

    // The legacy writer is simulated below with raw SQL, so the raw row the
    // old page references must be catalogued first, exactly as the old binary
    // did inside its own commit transaction.
    store
        .catalog_raw(&second.object)
        .expect("catalog legacy raw");
    let mut legacy = page(
        &request,
        second.object.clone(),
        observation_at(&second.object, "2024-01-01T01:00:00Z", "200"),
    );
    legacy.page_index = 1;
    let legacy_json = serde_json::to_string(&legacy).expect("legacy page json");
    let legacy_digest = ContentHash::of_bytes(legacy_json.as_bytes());
    store
        .connection
        .execute(
            "INSERT INTO collection_pages(request_id,market,page_index,requested_to_ms,next_to_ms,raw_object_id,page_digest,page_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                legacy.request_id.as_str(),
                legacy.market.code(),
                1_i64,
                timestamp_ms(legacy.requested_to),
                legacy.next_to.map(timestamp_ms),
                legacy.raw_object.id.as_str(),
                legacy_digest.as_str(),
                legacy_json
            ],
        )
        .expect("insert legacy page row");
    let transaction = store.connection.transaction().expect("begin legacy txn");
    insert_observation(&transaction, &legacy.observations[0]).expect("insert legacy observation");
    transaction
        .execute(
            "INSERT INTO collection_page_members(request_id,market,page_index,observation_id,position) VALUES (?1,?2,?3,?4,?5)",
            params![
                legacy.request_id.as_str(),
                legacy.market.code(),
                1_i64,
                legacy.observations[0].id.as_str(),
                0_i64
            ],
        )
        .expect("insert legacy page member");
    transaction.commit().expect("commit legacy page");

    let (slim_bytes, slim_digest): (i64, String) = store
        .connection
        .query_row(
            "SELECT length(page_json),page_digest FROM collection_pages WHERE page_index=0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("read slim page row");
    let expected_digest = ContentHash::of_bytes(
        serde_json::to_string(
            &SlimCollectionPage::from_collection_page(&slim_page).expect("slim header"),
        )
        .expect("slim json")
        .as_bytes(),
    );
    assert!(slim_bytes < 2048, "slim page stored {slim_bytes} bytes");
    assert_eq!(slim_digest, expected_digest.as_str());

    let loaded = store
        .load_collection_pages(&request.request_id, &request.markets[0])
        .expect("load mixed pages");
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].page_index, 0);
    assert_eq!(loaded[0].observations.len(), 1);
    assert_eq!(
        loaded[0].observations[0].raw_object_ids,
        vec![first.object.id.clone()]
    );
    assert_eq!(
        loaded[0].observations[0].content_digest,
        slim_page.observations[0].content_digest
    );
    assert_eq!(loaded[1].page_index, 1);
    assert_eq!(loaded[1].observations.len(), 1);
    assert_eq!(
        loaded[1].observations[0].raw_object_ids,
        vec![second.object.id.clone()]
    );
    assert_eq!(
        loaded[1].observations[0].content_digest,
        legacy.observations[0].content_digest
    );
    store.close().expect("close");
}

// Reporting fixtures use symbolic raw refs. Storage admission instead needs real
// immutable files and their corresponding dataset/plan content identities.
fn materialize_storage_fixture_inputs(store: &Store, bundle: &mut crate::contracts::RunBundle) {
    #[derive(serde::Serialize)]
    struct Input<'a> {
        config_digest: &'a ContentHash,
        dataset_digests: &'a [(DatasetId, ContentHash)],
        evidence_digest: &'a Option<ContentHash>,
    }
    for dataset in &mut bundle.datasets {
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
                    body: format!("SYNTHETIC_TEST_ONLY {old_id}").into_bytes(),
                })
                .expect("publish real immutable fixture raw");
            raw_ids.insert(old_id, published.object.id.clone());
            *raw = published.object;
        }
        for observation in &mut dataset.observations {
            for raw_id in &mut observation.raw_object_ids {
                *raw_id = raw_ids.get(raw_id).expect("fixture raw reference").clone();
            }
        }
        for issue in &mut dataset.manifest.quality_issues {
            for raw_id in &mut issue.raw_object_ids {
                *raw_id = raw_ids
                    .get(raw_id)
                    .expect("fixture issue reference")
                    .clone();
            }
        }
        let digests = dataset_digests(dataset).expect("materialized dataset digests");
        dataset.manifest.id = dataset_id(&digests);
        dataset.manifest.semantic_digest = digests.semantic;
        dataset.manifest.provenance_digest = digests.provenance;
    }
    bundle.plan.spec.dataset_ids = bundle
        .datasets
        .iter()
        .map(|d| d.manifest.id.clone())
        .collect();
    bundle.plan.dataset_digests = bundle
        .datasets
        .iter()
        .map(|d| (d.manifest.id.clone(), d.manifest.semantic_digest.clone()))
        .collect();
    bundle.plan.config_digest =
        experiment_config_digest(&bundle.plan.spec, &bundle.plan.policy_revisions)
            .expect("materialized config digest");
    bundle.plan.input_digest = ContentHash::of_value(&Input {
        config_digest: &bundle.plan.config_digest,
        dataset_digests: &bundle.plan.dataset_digests,
        evidence_digest: &bundle.plan.evidence_digest,
    })
    .expect("materialized input digest");
    bundle.plan.id = PlanId::from_seed(bundle.plan.input_digest.as_str());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one Store journey compares all three projections across compaction"
)]
fn compacted_multi_model_bundle_summary_and_costs_match_detail() {
    let root = TempRoot::new("compacted-multi-model-readers");
    let mut store = Store::open(&root.0).expect("open store");
    let mut expected = backcraft_reporting::reporting::test_support::multi_market_fixture();
    materialize_storage_fixture_inputs(&store, &mut expected);
    assert_eq!(expected.models.len(), 2);
    assert!(expected.models.iter().all(|model| !model.orders.is_empty()));
    let range_end = expected.plan.spec.range.end();
    for model in &mut expected.models {
        let terminal = model.account_marks.last_mut().expect("final account mark");
        assert_eq!(terminal.context.accounting_event_time, range_end);
        terminal.kind = crate::contracts::MarkKind::Terminal;
    }

    let dataset = &expected.datasets[0];
    store
        .begin_collection(&dataset.manifest.request)
        .expect("register fixture collection");
    let prepared = PreparedDatasetPublication {
        digests: dataset_digests(dataset).expect("fixture dataset digests"),
    };
    let transaction = store.connection.transaction().expect("dataset transaction");
    insert_dataset_rows(&transaction, dataset, &prepared, None).expect("persist fixture dataset");
    transaction.commit().expect("commit fixture dataset");

    store
        .save_plan(
            &PlanRequest {
                request_id: RequestId::new("compacted-reader-plan").expect("plan request id"),
                spec: expected.plan.spec.clone(),
            },
            &expected.plan,
        )
        .expect("persist fixture plan");
    let run_request = RunRequest {
        request_id: RequestId::new("compacted-reader-run").expect("run request id"),
        plan_id: expected.plan.id.clone(),
        input_digest: expected.plan.input_digest.clone(),
        split_at_utc: None,
    };
    let job = store
        .submit_job(
            &JobSubmission {
                request_id: RequestId::new("compacted-reader-job").expect("job request id"),
                payload: JobPayload::Backtest {
                    request: run_request,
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
    store
        .publish_attempt(
            &attempt.id,
            AttemptState::Completed {
                ended_at: time("2024-01-02T00:00:02Z"),
                output: JobOutput::Run {
                    run_id: expected.manifest.run_id.clone(),
                    completed_models: 2,
                    blocked_models: 0,
                },
            },
            AttemptPublication::Run {
                run_id: expected.manifest.run_id.clone(),
                semantic_digest: expected.semantic_digest.clone(),
                expected_models: 2,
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

    let detail_bundle = store
        .load_run_bundle(&expected.manifest.run_id)
        .expect("load detail bundle")
        .expect("detail bundle");
    let detail_summary = store
        .load_run_summary(&expected.manifest.run_id)
        .expect("load detail summary")
        .expect("detail summary");
    let detail_costs = expected
        .models
        .iter()
        .map(|model| {
            store
                .load_model_cost_summary(&expected.manifest.run_id, &model.model_id)
                .expect("load detail costs")
                .expect("detail costs")
        })
        .collect::<Vec<_>>();

    store
        .seal_and_compact_run_ledger(&expected.manifest.run_id)
        .expect("seal and compact fixture run");
    let compacted_bundle = store
        .load_run_bundle(&expected.manifest.run_id)
        .expect("load compacted bundle")
        .expect("compacted bundle");
    let compacted_summary = store
        .load_run_summary(&expected.manifest.run_id)
        .expect("load compacted summary")
        .expect("compacted summary");
    let compacted_costs = expected
        .models
        .iter()
        .map(|model| {
            store
                .load_model_cost_summary(&expected.manifest.run_id, &model.model_id)
                .expect("load compacted costs")
                .expect("compacted costs")
        })
        .collect::<Vec<_>>();

    assert_eq!(
        serde_json::to_value(compacted_bundle).expect("compacted bundle JSON"),
        serde_json::to_value(detail_bundle).expect("detail bundle JSON")
    );
    assert_eq!(
        serde_json::to_value(compacted_summary).expect("compacted summary JSON"),
        serde_json::to_value(detail_summary).expect("detail summary JSON")
    );
    assert_eq!(
        serde_json::to_value(compacted_costs).expect("compacted costs JSON"),
        serde_json::to_value(detail_costs).expect("detail costs JSON")
    );
    store.close().expect("close store");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one journey covers seal, readback, compaction, corrupt rejection and delete integration"
)]
fn run_ledger_sealing_round_trips_compacts_and_joins_hard_delete() {
    let root = TempRoot::new("ledger-seal");
    let mut store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute_batch(
            r#"
        INSERT INTO plans(id,request_id,config_digest,input_digest,original_request_json,resolved_plan_json)
        VALUES ('plan-seal','plan-request-seal','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','{}','{}');
        INSERT INTO jobs VALUES ('job-seal','job-request-seal','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','BACKTEST','{}',1,'COMPLETED',0);
        INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,state_json,progress_stage,committed_records,last_committed_event_seq,queued_at_ms,started_at_ms)
        VALUES ('attempt-seal','job-seal',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','COMPLETED','{}','done',0,4,0,0);
        INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,last_committed_event_seq,manifest_json,ledger_state)
        VALUES ('run-seal','job-seal','attempt-seal','plan-seal','COMPLETED',0,4,'{}','DETAIL');
        INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json,status,last_committed_event_seq)
        VALUES ('run-seal','model-seal','KRW-BTC','S1','{}','COMPLETED',4);
        INSERT INTO run_events VALUES
          ('run-seal',1,'model-seal','SIGNAL',100,'signal-seal'),
          ('run-seal',2,'model-seal','ORDER_EVENT',200,'order-seal'),
          ('run-seal',3,'model-seal','FILL',300,'fill-seal'),
          ('run-seal',4,'model-seal','ACCOUNT_MARK',400,'mark-4');
        INSERT INTO signals VALUES
          ('signal-seal','run-seal','model-seal',1,'KRW-BTC',100,100,1,'{"marker":"signal"}');
        INSERT INTO order_identities VALUES
          ('run-seal','model-seal','order-seal','signal-seal');
        INSERT INTO order_events VALUES
          ('run-seal','model-seal',2,'order-seal','CREATED',200,'{"marker":"order_event"}');
        INSERT INTO candle_observations VALUES ('obs-seal','KRW-BTC','h1',0,3600000,'1','1','1','1','1','1',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','{}');
        INSERT INTO episode_identities VALUES
          ('run-seal','model-seal','episode-seal');
        INSERT INTO episodes(run_id,model_id,episode_id,status,opened_at_ms,closed_at_ms,net_realized_decimal,fees_decimal,record_json)
        VALUES ('run-seal','model-seal','episode-seal','OPEN',100,NULL,'0','0','{}');
        INSERT INTO fills(fill_id,run_id,model_id,event_seq,order_id,episode_id,accounting_mark_seq,price_decimal,qty_decimal,notional_decimal,fee_decimal,source_bar_id,record_json,liquidity_source_bar_id,liquidity_source_close_time_ms)
        VALUES ('fill-seal','run-seal','model-seal',3,'order-seal','episode-seal',4,'1','1','1','0','obs-seal','{"marker":"fill"}','obs-seal',3600000);
        INSERT INTO episode_fills(run_id,model_id,episode_id,fill_id,position) VALUES ('run-seal','model-seal','episode-seal','fill-seal',0);
        INSERT INTO account_marks VALUES
          ('run-seal','model-seal',4,'INITIAL','1','0','0','0','0','0','1','obs-seal','{"marker":"mark"}');
        "#,
        )
        .expect("insert sealed-run fixture");
    let run_id = RunId::new("run-seal").expect("run id");
    let fact_rows = |store: &Store, table: &str| -> i64 {
        store
            .connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE run_id='run-seal'"),
                [],
                |row| row.get(0),
            )
            .expect("count fact rows")
    };

    // Detail growth before sealing (the Before state).
    let detail_rows: i64 = [
        "signals",
        "order_events",
        "orders",
        "fills",
        "account_marks",
        "run_events",
    ]
    .iter()
    .map(|table| fact_rows(&store, table))
    .sum();
    assert_eq!(detail_rows, 8);

    let stats = store.seal_run_ledger(&run_id).expect("seal run ledger");
    assert_eq!(stats.chunks, 1);
    // 4 run_events + 3 event-keyed fact rows (signals, order_events, fills,
    // account_marks); this fixture intentionally omits the final orders
    // projection row.
    assert_eq!(stats.events, 4);
    assert_eq!(
        store.run_ledger_state(&run_id).expect("ledger state"),
        super::ledger_seal::RunLedgerState::Sealed
    );
    let chunk_count: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM run_ledger_chunks", [], |row| {
            row.get(0)
        })
        .expect("chunk rows");
    assert_eq!(chunk_count, 1);
    // Sealing does not remove anything by itself.
    assert_eq!(
        [
            "signals",
            "order_events",
            "orders",
            "fills",
            "account_marks",
            "run_events"
        ]
        .iter()
        .map(|table| fact_rows(&store, table))
        .sum::<i64>(),
        detail_rows
    );
    let chunk_files = read_directories(&root.0.join("ledgers"))
        .expect("shards")
        .len();
    assert!(chunk_files > 0, "chunk file must be published");

    // Compaction removes the detail rows but keeps episodes and identities.
    let removed = store.compact_run_ledger(&run_id).expect("compact");
    assert!(removed > 0);
    assert_eq!(
        super::ledger_seal::RunLedgerState::Compacted,
        store.run_ledger_state(&run_id).expect("ledger state")
    );
    for table in [
        "signals",
        "order_events",
        "orders",
        "fills",
        "account_marks",
        "run_events",
        "order_identities",
        "episode_fills",
        "episode_orders",
    ] {
        assert_eq!(fact_rows(&store, table), 0, "{table} must be compacted");
    }
    let episodes: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM episode_identities", [], |row| {
            row.get(0)
        })
        .expect("episode identities kept");
    assert_eq!(episodes, 1);

    // Sealed lines still round-trip after compaction.
    let lines = store
        .load_run_ledger_lines(&run_id)
        .expect("sealed lines")
        .expect("sealed run must return lines");
    assert_eq!(lines.len(), 4);
    let mut kinds: Vec<&'static str> = lines
        .iter()
        .map(super::ledger_seal::LedgerLine::kind)
        .collect();
    kinds.sort_unstable();
    assert_eq!(kinds, vec!["ACCOUNT_MARK", "FILL", "ORDER_EVENT", "SIGNAL"]);

    // Corrupt chunk bytes are rejected, never served as a normal run.
    let chunk_file = std::fs::read_dir(root.0.join("ledgers"))
        .expect("shards")
        .next()
        .expect("one shard")
        .expect("shard entry")
        .path();
    let chunk_path = std::fs::read_dir(&chunk_file)
        .expect("chunk dir")
        .next()
        .expect("chunk file")
        .expect("chunk entry")
        .path();
    let mut bytes = std::fs::read(&chunk_path).expect("chunk bytes");
    let flip = bytes.len() / 2;
    bytes[flip] ^= 0xFF;
    std::fs::write(&chunk_path, &bytes).expect("corrupt chunk");
    assert!(store.load_run_ledger_lines(&run_id).is_err());
    std::fs::write(&chunk_path, {
        bytes[flip] ^= 0xFF;
        &bytes
    })
    .expect("restore chunk bytes");

    // Persisted chunk counts never degrade to zero/default on corruption.
    store
        .connection
        .execute_batch("PRAGMA ignore_check_constraints=ON")
        .expect("allow corrupt metadata only in this fixture");
    store
        .connection
        .execute(
            "UPDATE run_ledger_chunks SET event_count=-1 WHERE run_id=?1",
            [run_id.as_str()],
        )
        .expect("corrupt stored event count");
    assert!(matches!(
        store.load_run_ledger_lines(&run_id),
        Err(LabError::DataCorrupt(_))
    ));
    store
        .connection
        .execute(
            "UPDATE run_ledger_chunks SET event_count=4 WHERE run_id=?1",
            [run_id.as_str()],
        )
        .expect("restore stored event count");
    store
        .connection
        .execute_batch("PRAGMA ignore_check_constraints=OFF")
        .expect("restore fixture constraint checks");

    // A COMPACTED run without its chunk catalogue is corrupt, not an empty ledger.
    store
        .connection
        .execute_batch(
            "CREATE TEMP TABLE saved_run_ledger_chunk AS SELECT * FROM run_ledger_chunks WHERE run_id='run-seal';
             DELETE FROM run_ledger_chunks WHERE run_id='run-seal';",
        )
        .expect("detach chunk catalogue");
    assert!(matches!(
        super::ledger_seal::run_ledger_source(&store, &run_id),
        Err(LabError::DataCorrupt(_))
    ));
    store
        .connection
        .execute_batch(
            "INSERT INTO run_ledger_chunks SELECT * FROM saved_run_ledger_chunk;
             DROP TABLE saved_run_ledger_chunk;",
        )
        .expect("restore chunk catalogue");

    // Hard delete covers the sealed chunk catalog and its file.
    let preview = store
        .delete_preview(
            &DeleteResource::Run {
                run_id: run_id.clone(),
            },
            time("2024-01-01T02:30:00Z"),
        )
        .expect("delete preview");
    assert!(
        preview
            .cascade
            .iter()
            .any(|group| group.kind == DeleteEntryKind::Artifact && group.count == 1),
        "preview must disclose the sealed chunk file"
    );
    let outcome = store
        .execute_hard_delete(
            &HardDeleteRequest {
                preview: preview.clone(),
                cascade: true,
            },
            time("2024-01-01T02:35:00Z"),
        )
        .expect("hard delete sealed run");
    assert_eq!(outcome.deleted_files, 1);
    assert!(!chunk_path.exists());
    // The run is gone entirely: no ledger lines can ever be served for it.
    assert!(matches!(
        store.load_run_ledger_lines(&run_id),
        Ok(None) | Err(LabError::InvalidConfig(_))
    ));
    store.close().expect("close");
}

#[test]
fn sealed_writes_shrink_per_run_sqlite_growth() {
    let root = TempRoot::new("ledger-growth");
    let mut store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute_batch(
            r"
        INSERT INTO plans(id,request_id,config_digest,input_digest,original_request_json,resolved_plan_json)
        VALUES ('plan-growth','plan-request-growth','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','{}','{}');
        INSERT INTO jobs VALUES ('job-growth','job-request-growth','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','BACKTEST','{}',1,'COMPLETED',0);
        INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,state_json,progress_stage,committed_records,last_committed_event_seq,queued_at_ms,started_at_ms)
        VALUES ('attempt-growth','job-growth',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','COMPLETED','{}','done',0,600,0,0);
        INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,last_committed_event_seq,manifest_json,ledger_state)
        VALUES ('run-growth','job-growth','attempt-growth','plan-growth','COMPLETED',0,600,'{}','DETAIL');
        INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json,status,last_committed_event_seq)
        VALUES ('run-growth','model-growth','KRW-BTC','S1','{}','COMPLETED',600);
        INSERT INTO candle_observations VALUES ('obs-growth','KRW-BTC','h1',0,3600000,'1','1','1','1','1','1',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','{}');
        ",
        )
        .expect("insert growth fixture");
    for seq in 1..=300_i64 {
        store
            .connection
            .execute(
                "INSERT INTO run_events VALUES ('run-growth',?1,'model-growth','SIGNAL',?2,'signal-growth')",
                rusqlite::params![seq, seq * 100],
            )
            .expect("insert event");
        store
            .connection
            .execute(
                "INSERT INTO signals VALUES ('signal-growth-'||?1,'run-growth','model-growth',?1,'KRW-BTC',?2,?2,1,'{\"pad\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}')",
                rusqlite::params![seq, seq * 100],
            )
            .expect("insert signal");
    }
    let pages_before: i64 = store
        .connection
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .expect("page count");
    let stats = store
        .seal_run_ledger(&RunId::new("run-growth").expect("run id"))
        .expect("seal");
    store
        .compact_run_ledger(&RunId::new("run-growth").expect("run id"))
        .expect("compact");
    store
        .connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .expect("checkpoint");
    let pages_after: i64 = store
        .connection
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .expect("page count");
    let freelist: i64 = store
        .connection
        .pragma_query_value(None, "freelist_count", |row| row.get(0))
        .expect("freelist");
    println!(
        "detail_pages_before_seal={pages_before} pages_after_compact={pages_after} reusable_freelist_pages={freelist} sealed_chunks={} sealed_compressed_bytes={} sealed_uncompressed_bytes={}",
        stats.chunks, stats.compressed_bytes, stats.uncompressed_bytes
    );
    // Freed detail pages return to the freelist for reuse by the next run; the
    // file shrinks only via an explicit VACUUM, which compaction does not run.
    assert!(freelist > 0, "compaction must return pages for reuse");
    assert!(pages_after <= pages_before);
    store.close().expect("close");
}

#[test]
fn parameter_sweep_freezes_deterministic_policies_and_reuses_duplicates()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{ParameterSweepMode, PolicyRevisionRef, StrategySpec, SweepValue};
    let root = TempRoot::new("policy-sweep");
    let mut store = Store::open(&root.0)?;
    let template = StrategySpec::S2 {
        entry_length: 20,
        exit_length: 10,
    };
    let tuple = |entry: u32, exit: u32| {
        std::collections::BTreeMap::from([
            ("entry_length".to_string(), SweepValue::Integer(entry)),
            ("exit_length".to_string(), SweepValue::Integer(exit)),
        ])
    };
    let mode = ParameterSweepMode::Tuples {
        tuples: vec![tuple(20, 10), tuple(55, 20), tuple(20, 10)],
    };
    let now = time("2024-01-01T00:00:00Z");
    let first = store.sweep_policy(
        &RequestId::new("sweep-one")?,
        StrategyKind::S2,
        &template,
        &mode,
        None,
        now,
    )?;
    assert_eq!(first.plan.candidates.len(), 2, "duplicate tuple suppressed");
    assert_eq!(first.plan.duplicates_suppressed, 1);
    assert_eq!(first.revisions.len(), 2);
    for revision in &first.revisions {
        assert_eq!(revision.revision_number, 1);
    }
    // Rerunning the same request is idempotent and reuses the policies.
    let rerun = store.sweep_policy(
        &RequestId::new("sweep-one")?,
        StrategyKind::S2,
        &template,
        &mode,
        None,
        now,
    )?;
    let references = |result: &crate::contracts::PolicySweepResult| {
        result
            .revisions
            .iter()
            .map(|revision| revision.reference.clone())
            .collect::<std::collections::BTreeSet<PolicyRevisionRef>>()
    };
    assert_eq!(references(&first), references(&rerun));
    // A different request with the same candidates reuses the same policies.
    let reused = store.sweep_policy(
        &RequestId::new("sweep-two")?,
        StrategyKind::S2,
        &template,
        &mode,
        None,
        now,
    )?;
    assert_eq!(references(&first), references(&reused));
    // The frozen definitions differ per candidate and stay loadable.
    let loaded = store
        .load_policy_revision(&first.revisions[1].reference)?
        .expect("reused revision loads");
    let crate::contracts::FrozenPolicyRevision {
        definition, family, ..
    } = loaded.snapshot;
    assert_eq!(family, StrategyKind::S2);
    let crate::contracts::PolicyDefinition {
        program: crate::contracts::PolicyProgram::Builtin { strategy },
        ..
    } = definition
    else {
        panic!("sweep candidates are builtin definitions");
    };
    assert!(matches!(
        strategy,
        StrategySpec::S2 {
            entry_length: 55,
            exit_length: 20
        }
    ));
    Ok(())
}

#[test]
fn sweep_preflight_and_oversized_materialization_write_no_policy_rows()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{
        ParameterSweepMode, StrategySpec, SweepValue, preflight_parameter_sweep,
    };
    let root = TempRoot::new("policy-sweep-preflight");
    let mut store = Store::open(&root.0)?;
    let template = StrategySpec::S2 {
        entry_length: 20,
        exit_length: 10,
    };
    let mode = ParameterSweepMode::Grid {
        axes: std::collections::BTreeMap::from([
            (
                "entry_length".to_string(),
                (1..=100).map(SweepValue::Integer).collect(),
            ),
            (
                "exit_length".to_string(),
                (1..=100).map(SweepValue::Integer).collect(),
            ),
        ]),
    };
    let before: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM policies", [], |row| row.get(0))?;
    let report = preflight_parameter_sweep(StrategyKind::S2, &template, &mode, None)?;
    assert_eq!(report.exact_tuple_count, 10_000);
    assert_eq!(report.candidate_count, 10_000);
    assert!(!report.resource_admissible);
    assert!(matches!(
        store.sweep_policy(
            &RequestId::new("oversized-sweep")?,
            StrategyKind::S2,
            &template,
            &mode,
            None,
            time("2024-01-01T00:00:00Z"),
        ),
        Err(LabError::ResourceLimit(_))
    ));
    let after: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM policies", [], |row| row.get(0))?;
    assert_eq!(after, before, "preflight rejection must precede DB writes");
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one seeded ledger journey proves publish, paging, rejection and failure rows"
)]
fn portfolio_run_publishes_atomically_and_pages_facts() -> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{
        ArbitrationPolicy, AssetQuantity, BasisPoints, PortfolioAssetSpec, PortfolioFactKind,
        PortfolioFillRecord, PortfolioMarkRecord, PortfolioRejectionReason,
        PortfolioRejectionRecord, PortfolioRiskPolicy, PortfolioRunRequest, PortfolioSpec,
        PortfolioTotals, PriceKrw, QuoteAmount, RunId, Side, Weight,
    };
    use std::str::FromStr;
    let root = TempRoot::new("portfolio-store");
    let mut store = Store::open(&root.0)?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let plan = save_portfolio_plan_fixture(&mut store)?;
    let request = PortfolioRunRequest {
        request_id: RequestId::new("portfolio-store-request")?,
        plan_id: plan.id.clone(),
        input_digest: plan.input_digest.clone(),
        split_at_utc: None,
        portfolio: PortfolioSpec {
            initial_cash: QuoteAmount::new(Decimal::from(300_000))?,
            assets: vec![PortfolioAssetSpec {
                market: market.clone(),
                max_weight: Weight::new(Decimal::new(45, 2))?,
            }],
            risk: PortfolioRiskPolicy {
                max_gross_exposure: Weight::new(Decimal::new(70, 2))?,
                min_cash_weight: Weight::new(Decimal::new(20, 2))?,
                drawdown_stop: Weight::new(Decimal::new(15, 3))?,
            },
            arbitration: ArbitrationPolicy::Priority,
        },
        regime: Some(crate::contracts::RegimeGateSpec {
            classifier: crate::contracts::RegimeClassifierSpec {
                revision: "store-gate-v1".into(),
                sma_long: 6,
                sma_mid: 2,
                sma_short: 3,
                slope_lookback: 2,
                vol_lookback: 4,
                atr_lookback: 3,
                high_vol_annualized: None,
                low_vol_annualized: None,
            },
            rules: crate::contracts::RegimeGateRule {
                trend_up: crate::contracts::RegimeGateAction::Enabled,
                trend_down: crate::contracts::RegimeGateAction::Disabled,
                chop: crate::contracts::RegimeGateAction::Disabled,
                unknown: crate::contracts::RegimeGateAction::Disabled,
            },
        }),
    };
    let run_id = RunId::new("run-portfolio-store")?;
    let ledger = crate::contracts::PortfolioLedger {
        run_id: run_id.clone(),
        model_ids: vec![ModelId::from_seed("portfolio-projection-model")],
        spec: request.portfolio.clone(),
        decision_interval: crate::contracts::CandleInterval::H1,
        execution_resolution: crate::contracts::CandleInterval::H1,
        status: crate::contracts::PortfolioStatus::Completed,
        status_reason: None,
        intents: Vec::new(),
        fills: vec![PortfolioFillRecord {
            event_seq: 1,
            market: market.clone(),
            side: Side::Buy,
            price: PriceKrw::new(Decimal::from(100))?,
            qty: AssetQuantity::new(Decimal::ONE)?,
            notional: QuoteAmount::new(Decimal::from(100))?,
            fee: QuoteAmount::new(Decimal::ZERO)?,
            fee_bps: BasisPoints::new(Decimal::ZERO)?,
            price_cost: crate::contracts::SignedAmount::new(Decimal::ZERO)?,
            price_difference_per_unit: None,
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            decision_time: time("2025-01-01T01:00:00Z"),
            execution_time: time("2025-01-01T01:00:00Z"),
            source_bar_id: "obs-1".into(),
            liquidity_source_bar_id: "obs-0".into(),
            cash_after: QuoteAmount::new(Decimal::from(299_900))?,
        }],
        rejections: vec![PortfolioRejectionRecord {
            event_seq: 2,
            decision_time: time("2025-01-01T02:00:00Z"),
            market: market.clone(),
            side: Side::Buy,
            target_weight: Weight::new(Decimal::new(30, 2))?,
            requested_notional: QuoteAmount::new(Decimal::from(1_000))?,
            reason: PortfolioRejectionReason::GrossExposureCap,
        }],
        marks: vec![PortfolioMarkRecord {
            event_seq: 3,
            time: time("2025-01-01T02:00:00Z"),
            cash: QuoteAmount::new(Decimal::from(299_900))?,
            position_value: QuoteAmount::new(Decimal::from(100))?,
            gross_exposure_weight: Weight::new(Decimal::from(100) / Decimal::from(300_000))?,
            equity: QuoteAmount::new(Decimal::from(300_000))?,
            peak_equity: QuoteAmount::new(Decimal::from(300_000))?,
            drawdown: Weight::new(Decimal::ZERO)?,
            stopped: false,
            weights: std::collections::BTreeMap::from([(
                "KRW-BTC".into(),
                Decimal::from(100) / Decimal::from(300_000),
            )]),
        }],
        attribution: vec![crate::contracts::PortfolioAttribution {
            market: market.clone(),
            strategy: StrategyKind::BuyAndHold,
            buy_notional: QuoteAmount::new(Decimal::from(100))?,
            sell_notional: QuoteAmount::new(Decimal::ZERO)?,
            fees: QuoteAmount::new(Decimal::ZERO)?,
            realized_pnl: crate::contracts::SignedAmount::new(Decimal::ZERO)?,
            unrealized_pnl: crate::contracts::SignedAmount::new(Decimal::ZERO)?,
            closed_trades: 0,
            max_weight_seen: Weight::new(Decimal::ZERO)?,
            exposure_seconds: 0,
        }],
        totals: PortfolioTotals {
            terminal_equity: QuoteAmount::new(Decimal::from(300_000))?,
            total_return: Decimal::ZERO,
            max_drawdown: Weight::new(Decimal::ZERO)?,
            turnover: Decimal::ZERO,
            total_fees: QuoteAmount::new(Decimal::ZERO)?,
            price_cost_drag: crate::contracts::SignedAmount::new(Decimal::ZERO)?,
            exposure_seconds: 0,
            rejected_signals: 1,
            rejection_reasons: std::collections::BTreeMap::from([("GROSS_EXPOSURE_CAP".into(), 1)]),
        },
        regime_observations: Vec::new(),
        last_event_seq: 3,
    };
    let benchmarks = serde_json::json!([{"kind": "CASH"}]);
    store.publish_portfolio_run(&request, &ledger, &benchmarks)?;
    let summary = store
        .portfolio_run_summary(&run_id)?
        .expect("published summary");
    assert_eq!(summary.status, "completed");
    assert_eq!(summary.fact_count, 3);
    assert_eq!(summary.totals["rejected_signals"], 1);
    assert_eq!(summary.benchmarks[0]["kind"], "CASH");
    let projection = store
        .portfolio_summary_projection(&run_id)?
        .expect("known run has projection state");
    let crate::contracts::PortfolioProjection::Available { data: projection } = projection else {
        panic!("new run must have a summary projection");
    };
    assert_eq!(projection.initial_cash.get(), Decimal::from(300_000));
    assert_eq!(
        projection.cash_weight,
        Decimal::from(299_900) / Decimal::from(300_000)
    );
    assert_eq!(projection.policy_sources.len(), 1);
    let equity = store
        .portfolio_equity(&run_id, 0, 10)?
        .expect("known run has equity state");
    let crate::contracts::PortfolioProjection::Available { data: equity } = equity else {
        panic!("new run must have equity projection");
    };
    assert_eq!(equity.total_count, 1);
    let allocations = store
        .portfolio_allocations(&run_id, 0, 10)?
        .expect("known run has allocations");
    let crate::contracts::PortfolioProjection::Available { data: allocations } = allocations else {
        panic!("new run must have allocation projection");
    };
    assert_eq!(allocations.items[0].assets[0].market, market);
    let rebalances = store
        .portfolio_rebalances(&run_id, 0, 10)?
        .expect("known run has rebalances");
    let crate::contracts::PortfolioProjection::Available { data: rebalances } = rebalances else {
        panic!("new run must have rebalance projection");
    };
    assert_eq!(rebalances.total_count, 1);
    let contributions = store
        .portfolio_contributions(&run_id)?
        .expect("known run has contributions");
    let crate::contracts::PortfolioProjection::Available {
        data: contributions,
    } = contributions
    else {
        panic!("new run must have contribution projection");
    };
    assert_eq!(contributions.residual.get(), Decimal::ZERO);
    assert_eq!(contributions.market.len(), 1);
    assert!(store.portfolio_regime_timeline(&run_id, 0, 10)?.is_some());
    assert!(store.portfolio_regime_summary(&run_id)?.is_some());
    let marks = store.portfolio_facts(&run_id, PortfolioFactKind::Mark, 0, 10)?;
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["event_seq"], 3);
    let rejections = store.portfolio_facts(&run_id, PortfolioFactKind::Rejection, 0, 10)?;
    assert_eq!(
        rejections[0]["reason"],
        serde_json::json!("GROSS_EXPOSURE_CAP")
    );
    assert!(
        store
            .portfolio_facts(&run_id, PortfolioFactKind::Mark, 0, 0)
            .is_err()
    );
    let runs = store.list_portfolio_runs(0, 10)?;
    assert_eq!(runs, vec![run_id.as_str().to_string()]);
    // Republication of the same (request, run) pair is an idempotent no-op.
    store.publish_portfolio_run(&request, &ledger, &benchmarks)?;
    let changed_benchmarks = serde_json::json!([{"kind": "CASH", "changed": true}]);
    assert!(matches!(
        store.publish_portfolio_run(&request, &ledger, &changed_benchmarks),
        Err(LabError::Conflict(_))
    ));
    // The frozen regime gate persists with the run spec for reproducibility.
    let spec_json: String = store
        .connection
        .query_row(
            "SELECT spec_json FROM portfolio_runs WHERE id=?1",
            [run_id.as_str()],
            |row| row.get(0),
        )
        .map_err(|error| LabError::Internal(format!("sqlite test read: {error}")))?;
    assert!(
        spec_json.contains("store-gate-v1"),
        "regime gate must be frozen in the run spec: {spec_json}"
    );
    drop(store);
    let reopened = Store::open(&root.0)?;
    assert!(matches!(
        reopened.portfolio_summary_projection(&run_id)?,
        Some(crate::contracts::PortfolioProjection::Available { .. })
    ));
    reopened.connection.execute(
        "INSERT INTO portfolio_runs(id,request_id,plan_id,input_digest,spec_json,status,created_at_ms,completed_at_ms,error_json,totals_json,benchmarks_json) \
         VALUES ('legacy-portfolio-run','legacy-portfolio-request',?1,?2,'{}','completed',0,0,NULL,'{}','[]')",
        rusqlite::params![plan.id.as_str(), plan.input_digest.as_str()],
    )?;
    assert!(matches!(
        reopened.portfolio_summary_projection(&RunId::new("legacy-portfolio-run")?)?,
        Some(crate::contracts::PortfolioProjection::Unavailable {
            reason: crate::contracts::PortfolioProjectionUnavailableReason::LegacyProjectionMissing,
        })
    ));
    let _ = Decimal::from_str("0");
    Ok(())
}

#[test]
fn wal_checkpoint_and_compact_reclaim_without_corruption() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::contracts::CheckpointMode;
    let root = TempRoot::new("wal-closure");
    let mut store = Store::open(&root.0)?;
    // Inflate the database with disposable pages, then drop them to create
    // freelist pages a VACUUM can reclaim.
    // Disable autocheckpoint so the bulk write leaves real WAL frames for
    // the explicit checkpoint to fold.
    store
        .connection
        .execute_batch("PRAGMA wal_autocheckpoint=0;")
        .map_err(|error| LabError::Internal(format!("sqlite wal fixture: {error}")))?;
    store
        .connection
        .execute_batch(
            "CREATE TABLE pressure_fixture(id INTEGER PRIMARY KEY, payload TEXT);\
             WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i < 20000) \
             INSERT INTO pressure_fixture(payload) \
             SELECT printf('%.2000d', 1) FROM seq;",
        )
        .map_err(|error| LabError::Internal(format!("sqlite fixture: {error}")))?;
    let checkpoint = store.checkpoint_wal(CheckpointMode::Truncate)?;
    assert_eq!(checkpoint.mode, CheckpointMode::Truncate);
    assert!(!checkpoint.busy, "sole owner must not report busy");
    assert!(
        checkpoint.before.wal_bytes > 0,
        "fixture must leave WAL frames"
    );
    assert_eq!(
        checkpoint.after.wal_bytes, 0,
        "TRUNCATE folds and shrinks the WAL for a sole owner"
    );
    // Frame counts describe the WAL left after the checkpoint, so an emptying
    // TRUNCATE reports 0/0; the folded size is the before/after byte difference.
    assert_eq!(
        (checkpoint.log_frames, checkpoint.checkpointed_frames),
        (0, 0)
    );
    // The empty checkpoint right after a TRUNCATE has no WAL frames left.
    let idempotent = store.checkpoint_wal(CheckpointMode::Passive)?;
    assert_eq!(idempotent.after.wal_bytes, 0);
    assert!(checkpoint.busy_reason.is_none());
    let reader = rusqlite::Connection::open(store.connection.path().ok_or("database path")?)?;
    reader.execute_batch("BEGIN; SELECT COUNT(*) FROM pressure_fixture;")?;
    store.connection.execute(
        "INSERT INTO pressure_fixture(payload) VALUES ('reader-pinned-write')",
        [],
    )?;
    let busy = store.checkpoint_wal(CheckpointMode::Truncate)?;
    assert!(busy.busy);
    assert_eq!(
        busy.busy_reason,
        Some(crate::contracts::CheckpointBusyReason::SqliteBusy)
    );
    assert!(busy.after.wal_bytes > 0);
    reader.execute_batch("ROLLBACK;")?;
    let recovered = store.checkpoint_wal(CheckpointMode::Truncate)?;
    assert!(!recovered.busy);
    assert!(recovered.busy_reason.is_none());
    assert_eq!(recovered.after.wal_bytes, 0);
    // Restore default autocheckpoint for the compaction journey.
    store
        .connection
        .execute_batch("PRAGMA wal_autocheckpoint=1000;")
        .map_err(|error| LabError::Internal(format!("sqlite wal restore: {error}")))?;

    // Dropped pages become freelist; only an explicit compaction reclaims them.
    store
        .connection
        .execute_batch("DROP TABLE pressure_fixture;")
        .map_err(|error| LabError::Internal(format!("sqlite fixture drop: {error}")))?;
    let outcome = store.compact_database()?;
    assert_eq!(outcome.integrity, "ok");
    assert!(
        outcome.after.allocated_bytes <= outcome.before.allocated_bytes,
        "VACUUM must not grow the main database"
    );
    assert!(
        outcome.reclaimed_bytes > 0,
        "dropped freelist pages must be reclaimed: before={} after={}",
        outcome.before.allocated_bytes,
        outcome.after.allocated_bytes
    );
    assert!(outcome.after.wal_bytes == 0, "final TRUNCATE leaves no WAL");
    // Reopened storage is intact after the compaction journey.
    drop(store);
    let reopened = Store::open(&root.0)?;
    assert_eq!(
        reopened
            .connection
            .query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
            .map_err(|error| LabError::Internal(format!("sqlite reopen: {error}")))?,
        "ok"
    );
    Ok(())
}

#[test]
fn storage_pressure_classifier_refuses_hard_and_wal_bands_only() {
    let limit = 1024 * 1024 * 1024_u64;
    // Healthy: no error.
    assert!(crate::storage::classify_storage_pressure(0, 0, limit).is_ok());
    // Soft band (95 percent): allowed, only logged.
    let soft = limit * 95 / 100;
    assert!(crate::storage::classify_storage_pressure(soft, 0, limit).is_ok());
    // Hard band (>=96 percent): DB_STORAGE_PRESSURE with numeric evidence.
    let hard = limit.saturating_mul(96).div_ceil(100);
    assert!(matches!(
        crate::storage::classify_storage_pressure(hard, 0, limit),
        Err(LabError::StoragePressure(message))
            if message.starts_with("DB_STORAGE_PRESSURE") && message.contains("utilization=96%")
    ));
    // WAL pressure is independent of the main file: DB_STORAGE_PRESSURE must
    // not swallow it, and the remedy names the checkpoint operation.
    let small_main = limit / 10;
    let big_wal = 256 * 1024 * 1024_u64 + 1;
    assert!(matches!(
        crate::storage::classify_storage_pressure(small_main, big_wal, limit),
        Err(LabError::StoragePressure(message))
            if message.starts_with("WAL_STORAGE_PRESSURE") && message.contains("checkpoint")
    ));
    // Zero limit is corrupt accounting, never an admission decision.
    assert!(matches!(
        crate::storage::classify_storage_pressure(1, 0, 0),
        Err(LabError::DataCorrupt(_))
    ));
}

#[test]
fn hard_delete_batch_contract_keeps_per_resource_echo_and_bound() {
    let root = TempRoot::new("hard-delete-batch");
    let mut store = Store::open(&root.0).expect("open store");
    let builtins = builtin_policy_definitions().expect("builtin policy definitions");
    store
        .seed_builtin_policies_once(&builtins, time("2024-01-01T00:00:00Z"))
        .expect("seed builtins");
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "Batch Delete Policy".into(),
        description: "batch delete fixture".into(),
        program: PolicyProgram::Builtin {
            strategy: StrategySpec::BuyAndHold,
        },
    };
    let policy = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("batch-delete-policy").expect("request id"),
                definition,
            },
            time("2024-01-01T00:01:00Z"),
        )
        .expect("create policy");
    let resource = DeleteResource::Policy {
        policy_id: policy.snapshot.reference.policy_id.clone(),
    };
    let preview = store
        .delete_preview(&resource, time("2024-01-02T00:00:00Z"))
        .expect("preview");
    let batch = vec![hard_delete_request(&preview, true)];
    assert!(
        batch.len() <= crate::contracts::MAX_HARD_DELETE_BATCH,
        "batches stay within the contract bound"
    );
    // Each batched request keeps the exact-echo semantics of the single path.
    let mut outcomes = Vec::with_capacity(batch.len());
    for request in &batch {
        outcomes.push(
            store
                .execute_hard_delete(request, time("2024-01-02T00:01:00Z"))
                .expect("batched delete executes"),
        );
    }
    assert_eq!(outcomes.len(), batch.len());
    assert!(outcomes[0].deleted_db_rows > 0);
    // The per-delete WAL fold ran; physical compaction stays explicit.
    assert!(outcomes[0].vacuumed);
    // The same preview is now stale or the resource is gone: replays fail
    // closed like single deletes.
    assert!(
        store
            .execute_hard_delete(&batch[0], time("2024-01-02T00:02:00Z"))
            .is_err(),
        "stale preview replay must fail"
    );
}

#[test]
fn dataset_identity_canonical_quality_and_source_order_goldens() {
    let root = TempRoot::new("dataset-identity-goldens");
    let store = Store::open(&root.0).expect("fixture store");
    let mut dataset = ordered_link_snapshot(&store, "dataset-identity-goldens");
    let base = dataset_digests(&dataset).expect("base digests");
    dataset.observations.reverse();
    dataset.manifest.raw_objects.reverse();
    assert_eq!(dataset_digests(&dataset).expect("reordered digests"), base);
    dataset.observations.reverse();
    dataset.manifest.raw_objects.reverse();
    dataset.observations[0].raw_object_ids.reverse();
    let source_reordered = dataset_digests(&dataset).expect("source-order digests");
    assert_eq!(source_reordered.semantic, base.semantic);
    assert_ne!(source_reordered.provenance, base.provenance);
    dataset.observations[0].raw_object_ids.reverse();
    dataset.manifest.quality_issues.push(QualityIssue {
        kind: QualityKind::DuplicateIdentical,
        severity: QualitySeverity::Info,
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        start: dataset.manifest.coverage.start(),
        end: dataset.manifest.coverage.end(),
        count: 2,
        raw_object_ids: dataset.observations[0].raw_object_ids.clone(),
        detail: "중복 \"quoted\"\nsource".into(),
    });
    let duplicate = dataset_digests(&dataset).expect("duplicate digests");
    assert_eq!(duplicate.semantic, base.semantic);
    assert_ne!(duplicate.provenance, base.provenance);
    dataset.manifest.status = DatasetStatus::BlockedData;
    dataset.manifest.quality_issues[0].kind = QualityKind::DuplicateConflict;
    dataset.manifest.quality_issues[0].severity = QualitySeverity::Error;
    let blocked = dataset_digests(&dataset).expect("blocked digests");
    assert_ne!(blocked.semantic, base.semantic);
    // Fixed digests captured from the original Value-based canonical encoding.
    for (digests, semantic, provenance) in [
        (
            base,
            "6d71aa34c383b4d57d0fcc39ab3e71513126c08d424adaaf5c893bf83d4026bc",
            "a1e368752bc4a22afbc3adc5caa06d06aa455ea38b26000332963b62e0f5c5b2",
        ),
        (
            source_reordered,
            "6d71aa34c383b4d57d0fcc39ab3e71513126c08d424adaaf5c893bf83d4026bc",
            "8813300ece3782ad7039e6690a911edb87b8a495a84d07a283c35a40470d84a5",
        ),
        (
            duplicate,
            "6d71aa34c383b4d57d0fcc39ab3e71513126c08d424adaaf5c893bf83d4026bc",
            "170481c901ed8fbb618cfe3be607c6762fee4316dd53e1a9a0bfbe8b8984ee68",
        ),
        (
            blocked,
            "045f8b8d9db6a0be6d97dcf448e21c2c01f4584f047dbbe2b4cfadcd434fde1b",
            "f851c1f8baa3ea19e30a1f2496769cebbd689cad65b7562fe3c149042eaeca6f",
        ),
    ] {
        assert_eq!(
            digests.normalized_request.as_str(),
            "e392a3ee648a20e671020ce8369839f84d84de2e95d78c3ff6a0dd21bc4ed25b"
        );
        assert_eq!(digests.semantic.as_str(), semantic);
        assert_eq!(digests.provenance.as_str(), provenance);
    }
}

#[test]
fn hard_delete_and_batch_cascade_runs_with_comparisons_attempt_outputs_and_portfolio_runs() {
    let root = TempRoot::new("hard-delete-closure-fk");
    let mut store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute_batch(
            r#"
            INSERT INTO policies VALUES ('policy-del-a','RULES','USER',0,'rev-del-a',1,'Delete Policy A'),('policy-del-b','RULES','USER',0,'rev-del-b',1,'Delete Policy B');
            INSERT INTO policy_revisions VALUES ('policy-del-a','rev-del-a',1,NULL,'req-pol-a','1111111111111111111111111111111111111111111111111111111111111111','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',0,'Delete Policy A','{}'),('policy-del-b','rev-del-b',1,NULL,'req-pol-b','2222222222222222222222222222222222222222222222222222222222222222','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',0,'Delete Policy B','{}');
            INSERT INTO plans(id,request_id,config_digest,input_digest,original_request_json,resolved_plan_json) VALUES ('plan-del-a','req-plan-a','4444444444444444444444444444444444444444444444444444444444444444','5555555555555555555555555555555555555555555555555555555555555555','{}','{}'),('plan-del-b','req-plan-b','6666666666666666666666666666666666666666666666666666666666666666','7777777777777777777777777777777777777777777777777777777777777777','{}','{}');
            INSERT INTO plan_policy_revisions VALUES ('plan-del-a',0,'policy-del-a','rev-del-a','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','{}'),('plan-del-b',0,'policy-del-b','rev-del-b','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','{}');
            INSERT INTO jobs VALUES ('job-del-a','req-job-a','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','BACKTEST','{}',1,'COMPLETED',0),('job-del-export-a','req-job-exp-a','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','EXPORT','{}',1,'COMPLETED',0),('job-del-b','req-job-b','cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc','PORTFOLIO_BACKTEST','{}',1,'COMPLETED',0),('job-del-failed-b','req-job-fail-b','dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd','BACKTEST','{}',1,'FAILED',0);
            INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,state_json,progress_stage,committed_records,last_committed_event_seq,queued_at_ms,started_at_ms) VALUES ('att-del-a','job-del-a',1,'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','COMPLETED','{"status":"COMPLETED","output":{"kind":"RUN","run_id":"run-del-a","completed_models":1,"blocked_models":0}}','done',0,0,0,0),('att-del-exp-a','job-del-export-a',1,'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','COMPLETED','{"status":"COMPLETED","output":{"kind":"ARTIFACTS","artifact_ids":["art-del-a"]}}','done',0,0,0,0),('att-del-b','job-del-b',1,'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc','COMPLETED','{"status":"COMPLETED","output":{"kind":"PORTFOLIO","run_id":"port-run-b"}}','done',0,0,0,0),('att-del-failed-b','job-del-failed-b',1,'dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd','FAILED','{"status":"FAILED"}','failed',0,0,0,0);
            INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,last_committed_event_seq,manifest_json,ledger_state) VALUES ('run-del-a','job-del-a','att-del-a','plan-del-a','COMPLETED',0,0,'{}','DETAIL'),('run-failed-b','job-del-failed-b','att-del-failed-b','plan-del-b','FAILED',0,0,'{}','DETAIL');
            INSERT INTO job_attempt_run_outputs VALUES ('att-del-a','run-del-a',1,0);
            INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json,status,last_committed_event_seq,policy_id,policy_revision_id,policy_definition_digest) VALUES ('run-del-a','model-del-a','KRW-BTC','POLICY','{}','COMPLETED',0,'policy-del-a','rev-del-a','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa');
            INSERT INTO run_model_comparisons VALUES ('run-del-a','model-del-a','{}');
            INSERT INTO run_artifacts VALUES ('art-del-a','run-del-a','exports/run-del-a/summary.json','application/json',2,'cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc',NULL,NULL,1,'{}');
            INSERT INTO job_attempt_artifact_outputs VALUES ('att-del-exp-a','art-del-a',0);
            INSERT INTO portfolio_runs VALUES ('port-run-b','req-port-b','plan-del-b','7777777777777777777777777777777777777777777777777777777777777777','{}','completed',0,0,NULL,'{}','[]');
            INSERT INTO portfolio_facts VALUES ('port-run-b',1,'mark','{}');
            INSERT INTO portfolio_projection_meta VALUES ('port-run-b','req-dig','led-dig','ben-dig','{}','{}',0,NULL);
            INSERT INTO portfolio_projection_rows VALUES ('port-run-b','equity',0,'{}');
            "#,
        )
        .expect("seed hard-delete FK closure fixture");
    let export_dir = root.0.join("exports/run-del-a");
    std::fs::create_dir_all(&export_dir).expect("create export dir");
    std::fs::write(export_dir.join("summary.json"), b"{}").expect("write export file");

    let now = time("2025-01-02T00:00:00Z");
    let preview = |store: &Store, id: &str| {
        let policy_id = crate::contracts::PolicyId::new(id).expect("policy id");
        store
            .delete_preview(&DeleteResource::Policy { policy_id }, now)
            .expect("preview policy")
    };
    let (preview_a, preview_b) = (
        preview(&store, "policy-del-a"),
        preview(&store, "policy-del-b"),
    );
    assert!(preview_a.cascade_required && preview_b.cascade_required);
    let outcomes = store
        .execute_hard_delete_batch(
            &[
                HardDeleteRequest {
                    preview: preview_a,
                    cascade: true,
                },
                HardDeleteRequest {
                    preview: preview_b,
                    cascade: true,
                },
            ],
            time("2025-01-02T00:01:00Z"),
        )
        .expect("batch cascade hard delete must succeed without FK errors");
    assert!(outcomes.iter().all(|o| o.deleted_db_rows > 0 && o.vacuumed));
    for sql in [
        "SELECT COUNT(*) FROM policies WHERE origin='USER'",
        "SELECT COUNT(*) FROM plans",
        "SELECT COUNT(*) FROM runs",
        "SELECT COUNT(*) FROM run_models",
        "SELECT COUNT(*) FROM run_model_comparisons",
        "SELECT COUNT(*) FROM run_artifacts",
        "SELECT COUNT(*) FROM job_attempt_run_outputs",
        "SELECT COUNT(*) FROM job_attempt_artifact_outputs",
        "SELECT COUNT(*) FROM portfolio_runs",
        "SELECT COUNT(*) FROM portfolio_facts",
        "SELECT COUNT(*) FROM portfolio_projection_meta",
        "SELECT COUNT(*) FROM portfolio_projection_rows",
        "SELECT COUNT(*) FROM jobs",
        "SELECT COUNT(*) FROM job_attempts",
    ] {
        let count: i64 = store
            .connection
            .query_row(sql, [], |r| r.get(0))
            .expect("count");
        assert_eq!(count, 0, "expected 0 for {sql}");
    }
    store.close().expect("close store");
}
