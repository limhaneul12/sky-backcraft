//! Fixtures shared by the engine tests and by the higher-layer tests that drive
//! the engine through planning, research and reporting.
#![expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    reason = "fixture builders fail loudly; built only for tests or the test-support feature"
)]

use backcraft_contracts::policy::{
    BoolExpr, CompareOp, FrozenPolicyRevision, NumericExpr, PolicyDefinition, PolicyIndicator,
    PolicyIndicatorKind, PolicyOrigin, PolicyProgram, PolicyRevisionRef, PolicyRule,
    PolicySignalExpiry, PolicyTarget, RulesProgram,
};
use backcraft_contracts::{
    AdmissionStatus, AssetQuantity, BasisPoints, CandleInterval, CandleObservation, CandleRecord,
    CollectRequest, ContentHash, CostPolicy, DatasetId, DatasetManifest, DatasetSnapshot,
    DatasetStatus, ExecutionPolicy, MarketDataOrigin, MarketId, MarketRuleSnapshot, ModelAdmission,
    ModelId, POLICY_SCHEMA_VERSION, PlanId, PolicyId, PolicyRevisionId, PriceKrw, QuoteAmount,
    ReportClock, RequestId, ResolvedPlan, RuleProvenance, RuleSnapshotId, RunId, SCHEMA_VERSION,
    StrategyKind, TerminalPolicy, TickBand, UtcRange, UtcTimestamp, Weight,
};
use rust_decimal::Decimal;

pub fn decimal(value: &str) -> Decimal {
    value.parse().expect("fixture decimal must be exact")
}

pub fn price(value: &str) -> PriceKrw {
    PriceKrw::new(decimal(value)).expect("fixture price must be valid")
}

pub fn amount(value: &str) -> QuoteAmount {
    QuoteAmount::new(decimal(value)).expect("fixture amount must be valid")
}

pub fn qty(value: &str) -> AssetQuantity {
    AssetQuantity::new(decimal(value)).expect("fixture quantity must be valid")
}

pub fn zero_costs() -> CostPolicy {
    let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps is valid");
    CostPolicy {
        buy_fee_bps: zero,
        sell_fee_bps: zero,
        maker_fee_bps: zero,
        half_spread_bps: zero,
        slippage_bps: zero,
        impact_bps: zero,
        assumption_label: "synthetic zero-cost fixture".into(),
        dynamic: None,
    }
}

pub fn rules(min_notional: &str, quantity_step: &str, tick: &str) -> MarketRuleSnapshot {
    let start = UtcTimestamp::parse_rfc3339("2025-01-01T00:00:00Z").expect("valid time");
    let end = UtcTimestamp::parse_rfc3339("2025-01-03T00:00:00Z").expect("valid time");
    MarketRuleSnapshot {
        id: RuleSnapshotId::new("rule-fixture").expect("valid id"),
        provenance: RuleProvenance::ExplicitScenario,
        valid_range: UtcRange::new(start, end).expect("valid range"),
        observed_at: start,
        source_refs: vec!["synthetic://fixture".into()],
        assumption_label: "synthetic fixture".into(),
        min_notional: amount(min_notional),
        quantity_step: qty(quantity_step),
        ticks: vec![TickBand {
            lower_bound: amount("0"),
            tick: price(tick),
        }],
        fee_schedule: None,
        trading_state: None,
        maintenance_windows: Vec::new(),
    }
}

pub fn always_long_policy(seed: &str) -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: POLICY_SCHEMA_VERSION.into(),
        name: format!("always_long_{seed}"),
        description: "SYNTHETIC_TEST_ONLY".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                indicators: vec![PolicyIndicator {
                    id: "close".into(),
                    indicator: PolicyIndicatorKind::Close,
                    source_interval: None,
                    source_market: None,
                }],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "always_long".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Constant { value: 0.0 },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 1.0 },
                    },
                }],
                fallback: PolicyTarget::Weight {
                    value: NumericExpr::Constant { value: 0.0 },
                },
                signal_expiry: PolicySignalExpiry::EndOfRange,
                condition_roles: Vec::new(),
            },
        },
    };
    let digest = ContentHash::of_value(&definition).expect("definition digest");
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new(format!("policy-{seed}")).expect("policy id"),
            revision_id: PolicyRevisionId::new(format!("revision-{seed}")).expect("revision id"),
            definition_digest: digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    }
}

pub fn ema_vol_rules_policy(
    ema_length: usize,
    vol_length: usize,
    seed: &str,
) -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: POLICY_SCHEMA_VERSION.into(),
        name: format!("ema_vol_{seed}"),
        description: "SYNTHETIC_TEST_ONLY".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                indicators: vec![
                    PolicyIndicator {
                        id: "close".into(),
                        indicator: PolicyIndicatorKind::Close,
                        source_interval: None,
                        source_market: None,
                    },
                    PolicyIndicator {
                        id: "ema".into(),
                        indicator: PolicyIndicatorKind::Ema {
                            window: ema_length,
                            series: backcraft_contracts::PolicySeries::Close,
                        },
                        source_interval: None,
                        source_market: None,
                    },
                    PolicyIndicator {
                        id: "vol".into(),
                        indicator: PolicyIndicatorKind::SampleVol {
                            window: vol_length,
                            series: backcraft_contracts::PolicySeries::Close,
                        },
                        source_interval: None,
                        source_market: None,
                    },
                ],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "above_ema".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Indicator { id: "ema".into() },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 1.0 },
                    },
                }],
                fallback: PolicyTarget::Weight {
                    value: NumericExpr::Constant { value: 0.0 },
                },
                signal_expiry: PolicySignalExpiry::EndOfRange,
                condition_roles: Vec::new(),
            },
        },
    };
    let digest = ContentHash::of_value(&definition).expect("definition digest");
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new(format!("policy-{seed}")).expect("policy id"),
            revision_id: PolicyRevisionId::new(format!("revision-{seed}")).expect("revision id"),
            definition_digest: digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    }
}

pub fn donchian_rules_policy(
    entry_window: usize,
    exit_window: usize,
    seed: &str,
) -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: POLICY_SCHEMA_VERSION.into(),
        name: format!("donchian_{seed}"),
        description: "SYNTHETIC_TEST_ONLY".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                indicators: vec![
                    PolicyIndicator {
                        id: "close".into(),
                        indicator: PolicyIndicatorKind::Close,
                        source_interval: None,
                        source_market: None,
                    },
                    PolicyIndicator {
                        id: "entry_high".into(),
                        indicator: PolicyIndicatorKind::PriorHigh {
                            window: entry_window,
                            series: backcraft_contracts::PolicySeries::High,
                        },
                        source_interval: None,
                        source_market: None,
                    },
                    PolicyIndicator {
                        id: "exit_low".into(),
                        indicator: PolicyIndicatorKind::PriorLow {
                            window: exit_window,
                            series: backcraft_contracts::PolicySeries::Low,
                        },
                        source_interval: None,
                        source_market: None,
                    },
                ],
                states: Vec::new(),
                rules: vec![
                    PolicyRule {
                        id: "enter_breakout".into(),
                        condition: BoolExpr::Compare {
                            comparison: CompareOp::Gt,
                            left: NumericExpr::Indicator { id: "close".into() },
                            right: NumericExpr::Indicator {
                                id: "entry_high".into(),
                            },
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 1.0 },
                        },
                    },
                    PolicyRule {
                        id: "exit_breakdown".into(),
                        condition: BoolExpr::Compare {
                            comparison: CompareOp::Lt,
                            left: NumericExpr::Indicator { id: "close".into() },
                            right: NumericExpr::Indicator {
                                id: "exit_low".into(),
                            },
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 0.0 },
                        },
                    },
                ],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
                condition_roles: Vec::new(),
            },
        },
    };
    let digest = ContentHash::of_value(&definition).expect("definition digest");
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new(format!("policy-{seed}")).expect("policy id"),
            revision_id: PolicyRevisionId::new(format!("revision-{seed}")).expect("revision id"),
            definition_digest: digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    }
}

pub fn buy_and_hold_fixture() -> (
    ResolvedPlan,
    DatasetSnapshot,
    ModelAdmission,
    RunId,
    UtcTimestamp,
) {
    let market = MarketId::parse_upbit("KRW-BTC").expect("fixture market");
    let evaluation_start = time("2025-01-02T00:00:00Z");
    let evaluation_end = time("2025-01-02T02:00:00Z");
    let range = UtcRange::new(evaluation_start, evaluation_end).expect("fixture range");
    let dataset_id = DatasetId::new("dataset-bh").expect("fixture dataset id");
    let semantic_digest = ContentHash::of_bytes(b"buy-and-hold-fixture");
    let observations = vec![
        observation("prior", "2025-01-01T23:00:00Z", "100", "100"),
        observation("first", "2025-01-02T00:00:00Z", "100", "101"),
        observation("second", "2025-01-02T01:00:00Z", "101", "110"),
    ];
    let dataset = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: SCHEMA_VERSION.into(),
            id: dataset_id.clone(),
            request: CollectRequest {
                request_id: RequestId::new("request-bh").expect("fixture request id"),
                markets: vec![market.clone()],
                range,
                data_resolution: CandleInterval::H1,
                warmup_bars: 1,
                completed_only: true,
            },
            coverage: UtcRange::new(time("2025-01-01T23:00:00Z"), evaluation_end)
                .expect("fixture coverage"),
            status: DatasetStatus::Ready,
            row_count: observations.len() as u64,
            normalizer_version: "fixture-v1".into(),
            gap_policy: "FAIL_CLOSED".into(),
            semantic_digest: semantic_digest.clone(),
            provenance_digest: ContentHash::of_bytes(b"fixture-provenance"),
            origin: MarketDataOrigin::SyntheticTestOnly,
            raw_objects: Vec::new(),
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations,
    };
    let policy = always_long_policy("bh");
    let model_id = ModelId::new("model-bh").expect("fixture model id");
    let admission = ModelAdmission {
        model_id: model_id.clone(),
        market: market.clone(),
        strategy: StrategyKind::Other,
        policy_ref: Some(policy.reference.clone()),
        status: AdmissionStatus::Eligible,
        reasons: Vec::new(),
    };
    let plan = ResolvedPlan {
        id: PlanId::new("plan-bh").expect("fixture plan id"),
        spec: backcraft_contracts::ExperimentSpec {
            schema_version: "2.0".into(),
            dataset_ids: vec![dataset_id.clone()],
            markets: vec![market],
            range,
            policy_selections: vec![policy.reference.clone()],
            causal_execution: None,
            capital_mode: None,
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            initial_cash: amount("1000"),
            costs: zero_costs(),
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE).expect("fixture cap"),
            },
            protection: None,
            market_rules: rules("1", "0.1", "1"),
            market_rules_history: Vec::new(),
            terminal_policy: TerminalPolicy::MarkToMarket,
            report_clock: ReportClock {
                timezone: "UTC".into(),
                min_annualization_days: 1,
                risk_free_annual: 0.0,
            },
            seed: 7,
        },
        config_digest: ContentHash::of_bytes(b"fixture-config"),
        input_digest: ContentHash::of_bytes(b"fixture-input"),
        dataset_digests: vec![(dataset_id, semantic_digest)],
        admissions: vec![admission.clone()],
        policy_revisions: vec![policy],
        warnings: Vec::new(),
        estimated_events: 32,
    };
    (
        plan,
        dataset,
        admission,
        RunId::new("run-bh").expect("fixture run id"),
        evaluation_start,
    )
}

pub fn observation(id: &str, open_at: &str, open: &str, close: &str) -> CandleObservation {
    let open_time = time(open_at);
    let close_time = UtcTimestamp(open_time.0 + chrono::Duration::hours(1));
    let open_price = price(open);
    let close_price = price(close);
    CandleObservation {
        id: backcraft_contracts::ObservationId::new(id).expect("fixture observation id"),
        candle: CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::H1,
            open_time_utc: open_time,
            close_time_utc: close_time,
            open: open_price,
            high: PriceKrw::new(open_price.get().max(close_price.get())).expect("fixture high"),
            low: PriceKrw::new(open_price.get().min(close_price.get())).expect("fixture low"),
            close: close_price,
            volume: qty("100"),
            quote_turnover: amount("10000"),
            completed: true,
        },
        content_digest: ContentHash::of_bytes(id.as_bytes()),
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    }
}

pub fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("fixture timestamp")
}

pub fn mtf_dataset(id: &str, observations: Vec<CandleObservation>) -> DatasetSnapshot {
    let first = observations.first().expect("dataset is not empty");
    let last = observations.last().expect("dataset is not empty");
    let interval = first.candle.interval;
    let coverage =
        UtcRange::new(first.candle.open_time_utc, last.candle.close_time_utc).expect("coverage");
    let semantic_digest = ContentHash::of_value(&observations).expect("semantic digest");
    DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: SCHEMA_VERSION.into(),
            id: DatasetId::new(id).expect("dataset id"),
            request: CollectRequest {
                request_id: RequestId::new(format!("request-{id}")).expect("request id"),
                markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
                range: coverage,
                data_resolution: interval,
                warmup_bars: 0,
                completed_only: true,
            },
            coverage,
            status: DatasetStatus::Ready,
            row_count: observations.len() as u64,
            normalizer_version: "fixture-v1".into(),
            gap_policy: "FAIL_CLOSED".into(),
            semantic_digest,
            provenance_digest: ContentHash::of_bytes(format!("provenance-{id}").as_bytes()),
            origin: MarketDataOrigin::SyntheticTestOnly,
            raw_objects: Vec::new(),
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations,
    }
}
