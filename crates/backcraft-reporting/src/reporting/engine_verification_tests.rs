//! Engine runs over planned datasets whose results must pass the independent
//! run verification and semantic digest.

use backcraft_contracts::policy::{
    BoolExpr, CompareOp, FrozenPolicyRevision, NumericExpr, PolicyDefinition, PolicyIndicator,
    PolicyIndicatorKind, PolicyOrigin, PolicyProgram, PolicyRevisionRef, PolicyRule,
    PolicySignalExpiry, PolicyTarget, RulesProgram,
};
use backcraft_contracts::{
    BasisPoints, CandleInterval, CandleObservation, CandleRecord, CausalExecutionPolicy,
    ContentHash, CostPolicy, DatasetId, DatasetSnapshot, ExecutionPolicy, MarketDataOrigin,
    ModelStatus, PriceKrw, ReasonCode, ResolvedPlan, RunId, SCHEMA_VERSION, Side, StrategyKind,
    StrategySpec, UtcRange, UtcTimestamp, Weight,
};
use backcraft_engine::engine::run_model;
use backcraft_engine::engine::test_support::{
    amount, buy_and_hold_fixture, decimal, mtf_dataset, observation, price, qty, time,
};
use rust_decimal::Decimal;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end engine verification covers R3-A cost-basis profit protection, Episode state reset, and independent verify_run audit"
)]
fn r3a_cost_basis_profit_protection_runs_and_passes_independent_verify_run() {
    let origin = time("2025-01-01T23:00:00Z");
    let bars_spec = [
        // (open_offset_hours, open_price, close_price)
        (0_i64, "1000", "1000"), // 23:00..00:00 warmup
        (1, "1000", "1000"),     // 00:00..01:00 -> Cash decision: enter 0.5 weight
        (2, "1000", "1030"), // 01:00..02:00 -> Buy fill @ 1000 (01:00 open); close 1030 -> arm_50=1, floor_pnl=0.5*peak_liq_pnl
        (3, "1030", "1012"), // 02:00..03:00 -> Close 1012 drops below 50% protected net PnL -> exit to 0.0
        (4, "1012", "1012"), // 03:00..04:00 -> Sell fill @ 1012 (03:00 open); Cash decision: Episode state resets & re-enters!
        (5, "1012", "1015"), // 04:00..05:00 -> Buy fill @ 1012 (04:00 open); Episode 2 holds
    ];
    let raw = backcraft_contracts::RawObjectRef {
        id: backcraft_contracts::RawObjectId::from_seed("raw-r3a-h1"),
        relative_path: "raw/raw-r3a-h1".into(),
        source_url: "https://example.invalid/raw-r3a-h1".into(),
        fetched_at: time("2025-01-02T06:00:00Z"),
        persisted_at: time("2025-01-02T06:00:00Z"),
        http_status: 200,
        remaining_req: None,
        raw_sha256: ContentHash::of_bytes(b"raw-r3a-h1"),
        compressed_sha256: ContentHash::of_bytes(b"gzip-raw-r3a-h1"),
        raw_bytes: 1,
        compressed_bytes: 1,
        origin: MarketDataOrigin::SyntheticTestOnly,
        transport: None,
    };
    let observations: Vec<CandleObservation> = bars_spec
        .into_iter()
        .map(|(h, o, c)| {
            let open_t = UtcTimestamp(origin.0 + chrono::Duration::hours(h));
            let close_t = UtcTimestamp(open_t.0 + chrono::Duration::hours(1));
            let open_p = price(o);
            let close_p = price(c);
            let high_p = PriceKrw::new(open_p.get().max(close_p.get())).expect("high");
            let low_p = PriceKrw::new(open_p.get().min(close_p.get())).expect("low");
            let candle = CandleRecord {
                market: "KRW-BTC".into(),
                interval: CandleInterval::H1,
                open_time_utc: open_t,
                close_time_utc: close_t,
                open: open_p,
                high: high_p,
                low: low_p,
                close: close_p,
                volume: qty("1000"),
                quote_turnover: amount("1000000"),
                completed: true,
            };
            let digest = backcraft_contracts::observation_digest(&candle).expect("digest");
            CandleObservation {
                id: backcraft_contracts::ObservationId::from_seed(digest.as_str()),
                candle,
                content_digest: digest,
                raw_object_ids: vec![raw.id.clone()],
                constituent_ids: Vec::new(),
            }
        })
        .collect();
    let mut dataset = mtf_dataset("dataset-r3a-h1", observations);
    dataset.manifest.raw_objects = vec![raw];
    let dataset_digests =
        backcraft_contracts::dataset_digests(&dataset).expect("canonical dataset digests");
    dataset.manifest.id = backcraft_contracts::dataset_id(&dataset_digests);
    dataset.manifest.semantic_digest = dataset_digests.semantic;
    dataset.manifest.provenance_digest = dataset_digests.provenance;
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "r3a_cost_basis_profit_protect".into(),
        description: "SYNTHETIC_TEST_ONLY".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![PolicyIndicator {
                    id: "close".into(),
                    indicator: PolicyIndicatorKind::Close,
                    source_interval: None,
                    source_market: None,
                }],
                states: vec![
                    backcraft_contracts::PolicyState {
                        id: "arm_50".into(),
                        scope: backcraft_contracts::PolicyStateScope::Episode,
                        initial: 0.0,
                        next: NumericExpr::If {
                            condition: Box::new(BoolExpr::And {
                                conditions: vec![
                                    BoolExpr::PositionIs {
                                        state: backcraft_contracts::PositionState::Long,
                                    },
                                    BoolExpr::Compare {
                                        comparison: CompareOp::Gte,
                                        left: NumericExpr::LiquidationNetPnlKrw,
                                        right: NumericExpr::RoundTripCostKrw,
                                    },
                                ],
                            }),
                            then_value: Box::new(NumericExpr::Constant { value: 1.0 }),
                            else_value: Box::new(NumericExpr::State {
                                id: "arm_50".into(),
                            }),
                        },
                    },
                    backcraft_contracts::PolicyState {
                        id: "floor_pnl".into(),
                        scope: backcraft_contracts::PolicyStateScope::Episode,
                        initial: 0.0,
                        next: NumericExpr::If {
                            condition: Box::new(BoolExpr::Compare {
                                comparison: CompareOp::Gte,
                                left: NumericExpr::State {
                                    id: "arm_50".into(),
                                },
                                right: NumericExpr::Constant { value: 0.5 },
                            }),
                            then_value: Box::new(NumericExpr::Max {
                                left: Box::new(NumericExpr::State {
                                    id: "floor_pnl".into(),
                                }),
                                right: Box::new(NumericExpr::Mul {
                                    left: Box::new(NumericExpr::PeakLiquidationNetPnlKrw),
                                    right: Box::new(NumericExpr::Constant { value: 0.5 }),
                                }),
                            }),
                            else_value: Box::new(NumericExpr::Constant { value: 0.0 }),
                        },
                    },
                ],
                rules: vec![
                    PolicyRule {
                        id: "r3a_profit_protect_exit".into(),
                        condition: BoolExpr::And {
                            conditions: vec![
                                BoolExpr::PositionIs {
                                    state: backcraft_contracts::PositionState::Long,
                                },
                                BoolExpr::Compare {
                                    comparison: CompareOp::Gte,
                                    left: NumericExpr::State {
                                        id: "arm_50".into(),
                                    },
                                    right: NumericExpr::Constant { value: 0.5 },
                                },
                                BoolExpr::Compare {
                                    comparison: CompareOp::Lte,
                                    left: NumericExpr::LiquidationNetPnlKrw,
                                    right: NumericExpr::State {
                                        id: "floor_pnl".into(),
                                    },
                                },
                            ],
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 0.0 },
                        },
                    },
                    PolicyRule {
                        id: "enter_long".into(),
                        condition: BoolExpr::PositionIs {
                            state: backcraft_contracts::PositionState::Cash,
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 0.5 },
                        },
                    },
                ],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    };
    let reference = PolicyRevisionRef {
        policy_id: backcraft_contracts::PolicyId::new("policy-r3a-test").expect("policy id"),
        revision_id: backcraft_contracts::PolicyRevisionId::new("policy-rev-r3a-1")
            .expect("rev id"),
        definition_digest: ContentHash::of_value(&definition).expect("digest"),
    };
    let frozen = FrozenPolicyRevision {
        reference: reference.clone(),
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    };
    let (base, _, _, _, _) = buy_and_hold_fixture();
    let mut spec = base.spec;
    spec.schema_version = "3.0".into();
    spec.dataset_ids = vec![dataset.manifest.id.clone()];
    spec.range = UtcRange::new(time("2025-01-02T00:00:00Z"), time("2025-01-02T05:00:00Z"))
        .expect("eval range");
    spec.market_rules.valid_range = spec.range;
    spec.strategies.clear();
    spec.policy_selections = vec![reference];
    spec.causal_execution = Some(CausalExecutionPolicy::DeclaredPolicyWarmup);
    spec.capital_mode = Some(backcraft_contracts::CapitalMode::IndependentModels);
    spec.decision_interval = CandleInterval::H1;
    spec.execution_resolution = CandleInterval::H1;
    let fee_5bps = BasisPoints::new(decimal("5")).expect("5 bps");
    let zero_bps = BasisPoints::new(Decimal::ZERO).expect("0 bps");
    spec.costs = CostPolicy {
        buy_fee_bps: fee_5bps,
        sell_fee_bps: fee_5bps,
        maker_fee_bps: fee_5bps,
        half_spread_bps: zero_bps,
        slippage_bps: zero_bps,
        impact_bps: zero_bps,
        assumption_label: "r3a 5bps test".into(),
        dynamic: None,
    };
    let plan = backcraft_research::planning::resolve_with_policies(
        &spec,
        std::slice::from_ref(&dataset),
        None,
        std::slice::from_ref(&frozen),
    )
    .expect("resolve plan");
    let run_id = RunId::from_seed("run-r3a-test");
    let ledger = run_model(
        &plan,
        std::slice::from_ref(&dataset),
        None,
        &run_id,
        &plan.admissions[0],
        1,
        &|| false,
    )
    .expect("run_model succeeds");
    assert_eq!(ledger.status, ModelStatus::Completed);
    // Should have bought at 01:00, exited via r3a_profit_protect_exit at 03:00, and re-entered at 04:00
    assert!(
        ledger.signals.iter().any(|s| {
            s.policy_trace
                .as_ref()
                .and_then(|t| t.matched_rule_id.as_deref())
                == Some("r3a_profit_protect_exit")
        }),
        "expected r3a_profit_protect_exit signal in model ledger"
    );
    let mut bundle = backcraft_contracts::RunBundle {
        manifest: backcraft_contracts::RunManifest {
            schema_version: SCHEMA_VERSION.into(),
            run_id: run_id.clone(),
            job_id: backcraft_contracts::JobId::from_seed("job-r3a-test"),
            attempt_id: backcraft_contracts::AttemptId::from_seed("attempt-r3a-test"),
            created_at: time("2025-01-02T05:00:00Z"),
            code_revision: None,
            source_digest: ContentHash::of_bytes(b"source-r3a"),
            lockfile_digest: ContentHash::of_bytes(b"lock-r3a"),
            toolchain: "rust-1.98.0".into(),
            engine_version: backcraft_contracts::ENGINE_VERSION.into(),
            indicator_version: backcraft_contracts::INDICATOR_VERSION.into(),
            rounding_version: backcraft_contracts::ROUNDING_VERSION.into(),
            mode: "HISTORICAL_REPLAY".into(),
            historical_availability_model: "BAR_CLOSE_ASSUMED".into(),
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            origin: MarketDataOrigin::SyntheticTestOnly,
            numeric_tolerance: backcraft_contracts::NUMERIC_TOLERANCE.to_string(),
            metric_tolerance: 1e-10,
            start_policy: "START_FROM_CASH".into(),
            account_mode: "INDEPENDENT_ASSET_STRATEGY".into(),
            assumptions: vec!["r3a test".into()],
        },
        plan,
        datasets: vec![dataset],
        evidence: None,
        models: vec![ledger],
        semantic_digest: ContentHash::of_bytes(b"placeholder"),
    };
    bundle.semantic_digest =
        crate::reporting::semantic_digest(&bundle).expect("semantic digest succeeds");
    let verification = crate::reporting::verify_run(&bundle);
    assert_eq!(
        verification.status,
        backcraft_contracts::ValidationStatus::Pass,
        "independent verify_run failed: {:?}",
        verification.findings
    );
}

fn build_scalp_latency_observations_and_dataset() -> (Vec<CandleObservation>, DatasetSnapshot) {
    let origin = time("2025-01-01T23:00:00Z");
    let bars_spec = [
        (0, "1000", "1000"), // 23:00..00:00 warmup
        (1, "1000", "1000"), // 00:00..01:00 -> Cash decision at 01:00 requests Buy 0.5
        (2, "1000", "1030"), // 01:00..02:00 -> Buy fill @ 1000 at 02:00 open!
        (3, "1030", "1060"), // 02:00..03:00 -> Long decision at 03:00 triggers tp_exit
        (4, "1060", "1040"), // 03:00..04:00 -> Sell fill @ 1040 at 04:00 open!
        (5, "1040", "1040"), // 04:00..05:00 -> terminal bar
    ];
    let raw = backcraft_contracts::RawObjectRef {
        id: backcraft_contracts::RawObjectId::from_seed("raw-scalp-latency"),
        relative_path: "raw/raw-scalp-latency".into(),
        source_url: "https://example.invalid/raw-scalp-latency".into(),
        fetched_at: time("2025-01-02T05:00:00Z"),
        persisted_at: time("2025-01-02T05:00:00Z"),
        http_status: 200,
        remaining_req: None,
        raw_sha256: ContentHash::of_bytes(b"raw-scalp-latency"),
        compressed_sha256: ContentHash::of_bytes(b"gzip-raw-scalp-latency"),
        raw_bytes: 1,
        compressed_bytes: 1,
        origin: MarketDataOrigin::SyntheticTestOnly,
        transport: None,
    };
    let observations: Vec<CandleObservation> = bars_spec
        .into_iter()
        .map(|(h, o, c)| {
            let open_t = UtcTimestamp(origin.0 + chrono::Duration::hours(h));
            let close_t = UtcTimestamp(open_t.0 + chrono::Duration::hours(1));
            let open_p = price(o);
            let close_p = price(c);
            let high_p = PriceKrw::new(open_p.get().max(close_p.get())).expect("high");
            let low_p = PriceKrw::new(open_p.get().min(close_p.get())).expect("low");
            let candle = CandleRecord {
                market: "KRW-BTC".into(),
                interval: CandleInterval::H1,
                open_time_utc: open_t,
                close_time_utc: close_t,
                open: open_p,
                high: high_p,
                low: low_p,
                close: close_p,
                volume: qty("1000"),
                quote_turnover: amount("1000000"),
                completed: true,
            };
            let digest = backcraft_contracts::observation_digest(&candle).expect("digest");
            CandleObservation {
                id: backcraft_contracts::ObservationId::from_seed(digest.as_str()),
                candle,
                content_digest: digest,
                raw_object_ids: vec![raw.id.clone()],
                constituent_ids: Vec::new(),
            }
        })
        .collect();
    let mut dataset = mtf_dataset("dataset-scalp-latency", observations.clone());
    dataset.manifest.raw_objects = vec![raw];
    let dataset_digests =
        backcraft_contracts::dataset_digests(&dataset).expect("canonical dataset digests");
    dataset.manifest.id = backcraft_contracts::dataset_id(&dataset_digests);
    dataset.manifest.semantic_digest = dataset_digests.semantic;
    dataset.manifest.provenance_digest = dataset_digests.provenance;
    (observations, dataset)
}

fn build_scalp_latency_plan(dataset: &DatasetSnapshot) -> ResolvedPlan {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "scalp_one_bar_expiry_with_latency".into(),
        description: "SYNTHETIC_TEST_ONLY".into(),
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
                rules: vec![
                    PolicyRule {
                        id: "tp_exit".into(),
                        condition: BoolExpr::And {
                            conditions: vec![
                                BoolExpr::PositionIs {
                                    state: backcraft_contracts::PositionState::Long,
                                },
                                BoolExpr::Compare {
                                    comparison: CompareOp::Gte,
                                    left: NumericExpr::LiquidationNetReturnBps,
                                    right: NumericExpr::Constant { value: 200.0 },
                                },
                            ],
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 0.0 },
                        },
                    },
                    PolicyRule {
                        id: "enter_long".into(),
                        condition: BoolExpr::PositionIs {
                            state: backcraft_contracts::PositionState::Cash,
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 0.5 },
                        },
                    },
                ],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
            },
        },
    };
    let reference = PolicyRevisionRef {
        policy_id: backcraft_contracts::PolicyId::new("policy-scalp-lat").expect("policy id"),
        revision_id: backcraft_contracts::PolicyRevisionId::new("policy-rev-scalp-lat-1")
            .expect("rev id"),
        definition_digest: ContentHash::of_value(&definition).expect("digest"),
    };
    let frozen = FrozenPolicyRevision {
        reference: reference.clone(),
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    };
    let (base, _, _, _, _) = buy_and_hold_fixture();
    let mut spec = base.spec;
    spec.schema_version = "3.0".into();
    spec.dataset_ids = vec![dataset.manifest.id.clone()];
    spec.range = UtcRange::new(time("2025-01-02T00:00:00Z"), time("2025-01-02T05:00:00Z"))
        .expect("eval range");
    spec.market_rules.valid_range = spec.range;
    spec.strategies.clear();
    spec.policy_selections = vec![reference];
    spec.causal_execution = Some(CausalExecutionPolicy::DeclaredPolicyWarmup);
    spec.capital_mode = Some(backcraft_contracts::CapitalMode::IndependentModels);
    spec.decision_interval = CandleInterval::H1;
    spec.execution_resolution = CandleInterval::H1;
    spec.latency_ms = 250;
    let fee_5bps = BasisPoints::new(decimal("5")).expect("5 bps");
    let zero_bps = BasisPoints::new(Decimal::ZERO).expect("0 bps");
    spec.costs = CostPolicy {
        buy_fee_bps: fee_5bps,
        sell_fee_bps: fee_5bps,
        maker_fee_bps: fee_5bps,
        half_spread_bps: zero_bps,
        slippage_bps: zero_bps,
        impact_bps: zero_bps,
        assumption_label: "scalp latency test".into(),
        dynamic: None,
    };
    backcraft_research::planning::resolve_with_policies(
        &spec,
        std::slice::from_ref(dataset),
        None,
        std::slice::from_ref(&frozen),
    )
    .expect("resolve plan")
}

#[test]
fn subbar_latency_with_one_bar_signal_expiry_fills_at_next_bar_open_and_passes_audit() {
    let (_, dataset) = build_scalp_latency_observations_and_dataset();
    let plan = build_scalp_latency_plan(&dataset);
    let run_id = RunId::from_seed("run-scalp-lat-test");
    let ledger = run_model(
        &plan,
        std::slice::from_ref(&dataset),
        None,
        &run_id,
        &plan.admissions[0],
        1,
        &|| false,
    )
    .expect("run_model succeeds");
    assert_eq!(ledger.status, ModelStatus::Completed);
    assert!(
        ledger.fills.iter().any(|f| f.side == Side::Buy),
        "expected Buy fill under sub-bar latency + DecisionBars(1)"
    );
    assert!(
        ledger.fills.iter().any(|f| f.side == Side::Sell),
        "expected Sell fill under sub-bar latency + DecisionBars(1)"
    );
    assert!(
        ledger
            .orders
            .iter()
            .filter(|o| o.created_at < time("2025-01-02T04:00:00Z"))
            .all(|o| o.reason != ReasonCode::SignalExpired),
        "no non-terminal order should expire due to signal-expiry/latency collision: {:?}",
        ledger.orders
    );

    let mut bundle = backcraft_contracts::RunBundle {
        manifest: backcraft_contracts::RunManifest {
            schema_version: SCHEMA_VERSION.into(),
            run_id,
            job_id: backcraft_contracts::JobId::from_seed("job-scalp-lat-test"),
            attempt_id: backcraft_contracts::AttemptId::from_seed("attempt-scalp-lat-test"),
            created_at: time("2025-01-02T04:00:00Z"),
            code_revision: None,
            source_digest: ContentHash::of_bytes(b"source-scalp-lat"),
            lockfile_digest: ContentHash::of_bytes(b"lock-scalp-lat"),
            toolchain: "rust-1.98.0".into(),
            engine_version: backcraft_contracts::ENGINE_VERSION.into(),
            indicator_version: backcraft_contracts::INDICATOR_VERSION.into(),
            rounding_version: backcraft_contracts::ROUNDING_VERSION.into(),
            mode: "HISTORICAL_REPLAY".into(),
            historical_availability_model: "BAR_CLOSE_ASSUMED".into(),
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            origin: MarketDataOrigin::SyntheticTestOnly,
            numeric_tolerance: backcraft_contracts::NUMERIC_TOLERANCE.to_string(),
            metric_tolerance: 1e-10,
            start_policy: "START_FROM_CASH".into(),
            account_mode: "INDEPENDENT_ASSET_STRATEGY".into(),
            assumptions: vec!["scalp latency test".into()],
        },
        plan,
        datasets: vec![dataset],
        evidence: None,
        models: vec![ledger],
        semantic_digest: ContentHash::of_bytes(b"placeholder"),
    };
    bundle.semantic_digest =
        crate::reporting::semantic_digest(&bundle).expect("semantic digest succeeds");
    let verification = crate::reporting::verify_run(&bundle);
    assert_eq!(
        verification.status,
        backcraft_contracts::ValidationStatus::Pass,
        "independent verify_run failed: {:?}",
        verification.findings
    );
}

#[test]
fn position_view_preserves_episode_accounting_and_execution_snapshots_after_fill_drain() {
    let (obs, dataset) = build_scalp_latency_observations_and_dataset();
    let plan = build_scalp_latency_plan(&dataset);
    let adm = &plan.admissions[0];
    let binding = backcraft_contracts::strategy_binding(&plan, adm).expect("binding");
    let mut state = backcraft_engine::engine::EngineState::new(
        RunId::from_seed("run-scalp-drain-test"),
        adm,
        binding.clone(),
        plan.spec.initial_cash,
        1,
    )
    .expect("engine state");
    let mut eval_runner = backcraft_engine::policy_engine::PolicyEvaluator::compile(
        binding,
        &plan,
        adm.market.clone(),
        plan.spec.decision_interval,
    )
    .expect("compile evaluator");
    let cash = backcraft_engine::strategy::PositionView::cash().expect("cash");
    eval_runner.observe(&obs[0], cash, None).expect("warmup");
    let evaluation = eval_runner
        .observe(&obs[1], cash, None)
        .expect("eval")
        .expect("ready");
    let zero_w = Weight::new(Decimal::ZERO).expect("zero");
    let exp = time("2025-01-02T03:00:00Z");
    let sig_idx = state
        .push_signal(&obs[1], &evaluation, zero_w, exp)
        .expect("push signal");
    let half_w = Weight::new(decimal("0.5")).expect("w");
    let eff = time("2025-01-02T01:00:00Z");
    let mut pending = state
        .create_pending(
            sig_idx,
            half_w,
            &obs[1],
            &obs[1],
            decimal("500"),
            eff,
            exp,
            &plan,
        )
        .expect("create pending");
    assert!(pending.is_some(), "pending order must be created");
    let cap_w = Weight::new(Decimal::ONE).expect("cap");
    state
        .process_pending_at(&mut pending, &obs[2], &obs[1], cap_w, &plan, true)
        .expect("process pending fill");
    assert_eq!(state.fills.len(), 1);
    let close_at = obs[2].candle.close_time_utc;
    let marked_before = state.account.mark(obs[2].candle.close).expect("mark");
    let view_before = state
        .position_view(marked_before, &obs[2], None, &plan, close_at)
        .expect("view before drain");
    let drained_fills = std::mem::take(&mut state.fills);
    assert_eq!(drained_fills.len(), 1);
    assert!(state.fills.is_empty());

    let marked_after = state.account.mark(obs[2].candle.close).expect("mark");
    let view_after = state
        .position_view(marked_after, &obs[2], None, &plan, close_at)
        .expect("view after drain");
    assert_eq!(view_before.execution, view_after.execution);
    assert_eq!(view_before.accounting, view_after.accounting);
    let exec_snap = view_after.execution.expect("execution snapshot");
    let acc_snap = view_after.accounting.expect("accounting snapshot");
    assert_eq!(exec_snap.episode_fill_count, 1);
    assert!(acc_snap.allocated_entry_fee_krw.get() > Decimal::ZERO);
}

fn build_verified_bundle(
    plan: ResolvedPlan,
    dataset: DatasetSnapshot,
    ledger: backcraft_contracts::ModelLedger,
    run_id: RunId,
) -> backcraft_contracts::RunBundle {
    let mut bundle = backcraft_contracts::RunBundle {
        manifest: backcraft_contracts::RunManifest {
            schema_version: SCHEMA_VERSION.into(),
            run_id,
            job_id: backcraft_contracts::JobId::from_seed("job-neon-exec-test"),
            attempt_id: backcraft_contracts::AttemptId::from_seed("attempt-neon-exec-test"),
            created_at: plan.spec.range.end(),
            code_revision: None,
            source_digest: ContentHash::of_bytes(b"source-neon-exec"),
            lockfile_digest: ContentHash::of_bytes(b"lock-neon-exec"),
            toolchain: "rust-1.98.0".into(),
            engine_version: backcraft_contracts::ENGINE_VERSION.into(),
            indicator_version: backcraft_contracts::INDICATOR_VERSION.into(),
            rounding_version: backcraft_contracts::ROUNDING_VERSION.into(),
            mode: "HISTORICAL_REPLAY".into(),
            historical_availability_model: "BAR_CLOSE_ASSUMED".into(),
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            origin: MarketDataOrigin::SyntheticTestOnly,
            numeric_tolerance: backcraft_contracts::NUMERIC_TOLERANCE.to_string(),
            metric_tolerance: 1e-10,
            start_policy: "START_FROM_CASH".into(),
            account_mode: "INDEPENDENT_ASSET_STRATEGY".into(),
            assumptions: vec!["neon execution deterministic test".into()],
        },
        plan,
        datasets: vec![dataset],
        evidence: None,
        models: vec![ledger],
        semantic_digest: ContentHash::of_bytes(b"placeholder"),
    };
    bundle.semantic_digest =
        crate::reporting::semantic_digest(&bundle).expect("semantic digest succeeds");
    bundle
}

fn ohlc_observation(
    label: &str,
    open_time: &str,
    open: &str,
    high: &str,
    low: &str,
    close: &str,
) -> CandleObservation {
    let mut obs = observation(label, open_time, open, close);
    obs.candle.high = price(high);
    obs.candle.low = price(low);
    obs.content_digest = backcraft_contracts::observation_digest(&obs.candle).expect("digest");
    obs.id = backcraft_contracts::ObservationId::from_seed(obs.content_digest.as_str());
    obs
}

fn finalize_canonical_dataset(dataset: &mut DatasetSnapshot, label: &str) {
    let raw = backcraft_contracts::RawObjectRef {
        id: backcraft_contracts::RawObjectId::from_seed(&format!("raw-{label}")),
        relative_path: format!("raw/raw-{label}"),
        source_url: format!("https://example.invalid/raw-{label}"),
        fetched_at: dataset.manifest.coverage.end(),
        persisted_at: dataset.manifest.coverage.end(),
        http_status: 200,
        remaining_req: None,
        raw_sha256: ContentHash::of_bytes(label.as_bytes()),
        compressed_sha256: ContentHash::of_bytes(format!("gzip-{label}").as_bytes()),
        raw_bytes: 1,
        compressed_bytes: 1,
        origin: dataset.manifest.origin,
        transport: None,
    };
    for obs in &mut dataset.observations {
        obs.raw_object_ids = vec![raw.id.clone()];
    }
    dataset.manifest.raw_objects = vec![raw];
    dataset.manifest.row_count = u64::try_from(dataset.observations.len()).expect("row count");
    let digests = backcraft_contracts::dataset_digests(dataset).expect("canonical dataset digests");
    dataset.manifest.id = backcraft_contracts::dataset_id(&digests);
    dataset.manifest.semantic_digest = digests.semantic;
    dataset.manifest.provenance_digest = digests.provenance;
}

fn refresh_plan_digests(plan: &mut ResolvedPlan) {
    #[derive(serde::Serialize)]
    struct Input<'a> {
        config_digest: &'a ContentHash,
        dataset_digests: &'a [(DatasetId, ContentHash)],
        evidence_digest: &'a Option<ContentHash>,
    }
    plan.config_digest =
        backcraft_contracts::experiment_config_digest(&plan.spec, &plan.policy_revisions)
            .expect("config digest");
    plan.input_digest = ContentHash::of_value(&Input {
        config_digest: &plan.config_digest,
        dataset_digests: &plan.dataset_digests,
        evidence_digest: &plan.evidence_digest,
    })
    .expect("input digest");
}

#[test]
fn ambiguous_sl_tp_bar_respects_intrabar_path_policy_and_passes_verify_run() {
    use backcraft_contracts::{IntrabarPathPolicy, PositionProtectionPolicy, ValidationStatus};

    // Hand-computed fixture:
    // Entry at bar0.open = 100 (fee = 10 bps = 0.001, spread/slippage = 0):
    //   1000 / (100 * 1.001) = 9.990009... -> floored to step 0.1 => qty = 9.9
    //   entry notional = 990, entry fee = 0.99.
    // Protection: hard_stop_loss_bps = 500 (5% => 95), take_profit_bps = 500 (5% => 105).
    // Ambiguous bar1: O=104, H=106, L=94, C=100 (both 95 and 105 inside [94, 106]).
    //   dist(O, H) = 2 < dist(O, L) = 10.
    //   - PessimisticFirst: O(104)->L(94)->H(106)->C(100) => SL at 95 (notional 940.5, fee 0.9405).
    //   - AdaptiveOpenProximity: O(104)->H(106)->L(94)->C(100) => TP at 105 (notional 1039.5, fee 1.0395).
    for (policy, expected_price, expected_reason) in [
        (
            IntrabarPathPolicy::PessimisticFirst,
            "95",
            ReasonCode::ProtectionStopLoss,
        ),
        (
            IntrabarPathPolicy::AdaptiveOpenProximity,
            "105",
            ReasonCode::ProtectionTakeProfit,
        ),
    ] {
        let (mut plan, mut dataset, admission, run_id, _) = buy_and_hold_fixture();
        plan.spec.range = UtcRange::new(time("2025-01-02T00:00:00Z"), time("2025-01-02T02:00:00Z"))
            .expect("range");
        plan.spec.market_rules.valid_range = plan.spec.range;
        plan.spec.costs.buy_fee_bps = BasisPoints::new(decimal("10")).expect("fee");
        plan.spec.costs.sell_fee_bps = BasisPoints::new(decimal("10")).expect("fee");
        plan.spec.costs.maker_fee_bps = BasisPoints::new(decimal("5")).expect("fee");
        plan.spec.protection = Some(PositionProtectionPolicy {
            hard_stop_loss_bps: Some(500),
            reentry_cooldown_bars: None,
            take_profit_bps: Some(500),
            trailing_stop_bps: None,
            intrabar_path: policy,
        });
        dataset.observations = vec![
            ohlc_observation("prior", "2025-01-01T23:00:00Z", "100", "100", "100", "100"),
            ohlc_observation("bar0", "2025-01-02T00:00:00Z", "100", "101", "99", "100"),
            ohlc_observation("bar1", "2025-01-02T01:00:00Z", "104", "106", "94", "100"),
        ];
        dataset.manifest.request.range = plan.spec.range;
        dataset.manifest.request.warmup_bars = 1;
        dataset.manifest.coverage =
            UtcRange::new(time("2025-01-01T23:00:00Z"), time("2025-01-02T02:00:00Z"))
                .expect("coverage");
        finalize_canonical_dataset(&mut dataset, "ambiguous-sl-tp");
        plan.spec.dataset_ids = vec![dataset.manifest.id.clone()];
        plan.dataset_digests = vec![(
            dataset.manifest.id.clone(),
            dataset.manifest.semantic_digest.clone(),
        )];
        refresh_plan_digests(&mut plan);

        let ledger = run_model(
            &plan,
            std::slice::from_ref(&dataset),
            None,
            &run_id,
            &admission,
            1,
            &|| false,
        )
        .expect("protection backtest succeeds");

        assert_eq!(ledger.fills.len(), 2, "expected entry buy + OCO exit sell");
        let exit_fill = &ledger.fills[1];
        assert_eq!(exit_fill.side, Side::Sell);
        assert_eq!(exit_fill.price, price(expected_price));
        assert_eq!(exit_fill.qty.get(), decimal("9.9"));
        assert_eq!(exit_fill.fee_bps.get(), decimal("10"));

        let exit_order = ledger
            .orders
            .iter()
            .find(|o| o.order_id == exit_fill.order_id)
            .expect("exit order");
        let exit_signal = ledger
            .signals
            .iter()
            .find(|s| s.signal_id == exit_order.parent_signal_id)
            .expect("exit signal");
        assert_eq!(exit_signal.reasons, vec![expected_reason]);

        let bundle = build_verified_bundle(plan, dataset, ledger, run_id);
        let report = crate::reporting::verify_run(&bundle);
        assert_eq!(
            report.status,
            ValidationStatus::Pass,
            "verify_run failed for {policy:?}: {:?}",
            report.findings
        );
    }
}

#[test]
fn one_bar_latency_fill_valued_above_its_marks_keeps_recorded_peak_and_passes_verify_run() {
    use backcraft_contracts::ValidationStatus;

    // Decision at 00:00, one-bar latency: the buy fills at bar1.open = 100 in
    // the 01:00 step, after that step's recorded mark, and the decision is then
    // valued at bar0.close = 120. No recorded mark carries that value, so it
    // must not raise the peak that later recorded marks report.
    let (mut plan, mut dataset, admission, run_id, _) = buy_and_hold_fixture();
    plan.spec.range =
        UtcRange::new(time("2025-01-02T00:00:00Z"), time("2025-01-02T02:00:00Z")).expect("range");
    plan.spec.market_rules.valid_range = plan.spec.range;
    plan.spec.latency_ms = 3_600_000;
    dataset.observations = vec![
        ohlc_observation("prior", "2025-01-01T23:00:00Z", "100", "100", "100", "100"),
        ohlc_observation("bar0", "2025-01-02T00:00:00Z", "100", "120", "100", "120"),
        ohlc_observation("bar1", "2025-01-02T01:00:00Z", "100", "100", "100", "100"),
    ];
    dataset.manifest.request.range = plan.spec.range;
    dataset.manifest.request.warmup_bars = 1;
    dataset.manifest.coverage =
        UtcRange::new(time("2025-01-01T23:00:00Z"), time("2025-01-02T02:00:00Z"))
            .expect("coverage");
    finalize_canonical_dataset(&mut dataset, "one-bar-latency-peak");
    plan.spec.dataset_ids = vec![dataset.manifest.id.clone()];
    plan.dataset_digests = vec![(
        dataset.manifest.id.clone(),
        dataset.manifest.semantic_digest.clone(),
    )];
    refresh_plan_digests(&mut plan);

    let ledger = run_model(
        &plan,
        std::slice::from_ref(&dataset),
        None,
        &run_id,
        &admission,
        1,
        &|| false,
    )
    .expect("one-bar latency run succeeds");
    assert!(
        ledger
            .fills
            .iter()
            .any(|fill| fill.side == Side::Buy && fill.price.get() < decimal("120")),
        "expected the delayed buy to fill below the decision-bar close: {:?}",
        ledger.fills
    );

    let bundle = build_verified_bundle(plan, dataset, ledger, run_id);
    let report = crate::reporting::verify_run(&bundle);
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "verify_run failed: {:?}",
        report.findings
    );
}

#[test]
fn gap_down_open_below_stop_fills_at_cost_adjusted_open_not_trigger() {
    use backcraft_contracts::{IntrabarPathPolicy, PositionProtectionPolicy, ValidationStatus};

    // Hand-computed fixture:
    // half_spread_bps = 100 (1%), sell_fee_bps = 10, tick = 1.
    // bar0.open = 100 -> buy fill price = ceil(100 * 1.01) = 101.
    // hard_stop_loss_bps = 500 (5%) => stop_trigger = 101 * 0.95 = 95.95.
    // bar1 opens at 90 (gap-down strictly below 95.95!):
    //   MUST fill at market_price(90, Side::Sell) = floor(90 * 0.99) = floor(89.1) = 89.
    //   NEVER magically fills at 95 or 95.95 above bar_open!
    let (mut plan, mut dataset, admission, run_id, _) = buy_and_hold_fixture();
    plan.spec.range =
        UtcRange::new(time("2025-01-02T00:00:00Z"), time("2025-01-02T02:00:00Z")).expect("range");
    plan.spec.market_rules.valid_range = plan.spec.range;
    plan.spec.costs.buy_fee_bps = BasisPoints::new(decimal("10")).expect("fee");
    plan.spec.costs.sell_fee_bps = BasisPoints::new(decimal("10")).expect("fee");
    plan.spec.costs.half_spread_bps = BasisPoints::new(decimal("100")).expect("spread");
    plan.spec.protection = Some(PositionProtectionPolicy {
        hard_stop_loss_bps: Some(500),
        reentry_cooldown_bars: None,
        take_profit_bps: None,
        trailing_stop_bps: None,
        intrabar_path: IntrabarPathPolicy::PessimisticFirst,
    });
    dataset.observations = vec![
        ohlc_observation("prior", "2025-01-01T23:00:00Z", "100", "100", "100", "100"),
        ohlc_observation("bar0", "2025-01-02T00:00:00Z", "100", "101", "99", "100"),
        ohlc_observation("bar1", "2025-01-02T01:00:00Z", "90", "96", "88", "95"),
    ];
    dataset.manifest.request.range = plan.spec.range;
    dataset.manifest.request.warmup_bars = 1;
    dataset.manifest.coverage =
        UtcRange::new(time("2025-01-01T23:00:00Z"), time("2025-01-02T02:00:00Z"))
            .expect("coverage");
    finalize_canonical_dataset(&mut dataset, "gap-down-stop");
    plan.spec.dataset_ids = vec![dataset.manifest.id.clone()];
    plan.dataset_digests = vec![(
        dataset.manifest.id.clone(),
        dataset.manifest.semantic_digest.clone(),
    )];
    refresh_plan_digests(&mut plan);

    let ledger = run_model(
        &plan,
        std::slice::from_ref(&dataset),
        None,
        &run_id,
        &admission,
        1,
        &|| false,
    )
    .expect("gap-down protection succeeds");

    assert_eq!(ledger.fills.len(), 2);
    assert_eq!(ledger.fills[0].price, price("101"));
    assert_eq!(ledger.fills[1].side, Side::Sell);
    assert_eq!(ledger.fills[1].price, price("89"));

    let bundle = build_verified_bundle(plan, dataset, ledger, run_id);
    let report = crate::reporting::verify_run(&bundle);
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "verify_run failed: {:?}",
        report.findings
    );
}

#[test]
fn trailing_stop_uses_causal_running_peak_and_passes_verify_run() {
    use backcraft_contracts::{IntrabarPathPolicy, PositionProtectionPolicy, ValidationStatus};

    // Hand-computed fixture:
    // Entry at bar0.open = 100. trailing_stop_bps = 500 (5%).
    // bar0: O=100, H=120, L=99, C=118.
    //   PessimisticFirst: O(100)->L(99 > 95)->H(120, peak=120, trail=114)->C(118 > 114). No breach.
    // bar1: O=116, H=117, L=113, C=116.
    //   At L=113 <= 114 => TrailingStop triggers at exact price 114!
    let (mut plan, mut dataset, admission, run_id, _) = buy_and_hold_fixture();
    plan.spec.range =
        UtcRange::new(time("2025-01-02T00:00:00Z"), time("2025-01-02T02:00:00Z")).expect("range");
    plan.spec.market_rules.valid_range = plan.spec.range;
    plan.spec.costs.buy_fee_bps = BasisPoints::new(decimal("10")).expect("fee");
    plan.spec.costs.sell_fee_bps = BasisPoints::new(decimal("10")).expect("fee");
    plan.spec.protection = Some(PositionProtectionPolicy {
        hard_stop_loss_bps: None,
        reentry_cooldown_bars: None,
        take_profit_bps: None,
        trailing_stop_bps: Some(500),
        intrabar_path: IntrabarPathPolicy::PessimisticFirst,
    });
    dataset.observations = vec![
        ohlc_observation("prior", "2025-01-01T23:00:00Z", "100", "100", "100", "100"),
        ohlc_observation("bar0", "2025-01-02T00:00:00Z", "100", "120", "99", "118"),
        ohlc_observation("bar1", "2025-01-02T01:00:00Z", "116", "117", "113", "116"),
    ];
    dataset.manifest.request.range = plan.spec.range;
    dataset.manifest.request.warmup_bars = 1;
    dataset.manifest.coverage =
        UtcRange::new(time("2025-01-01T23:00:00Z"), time("2025-01-02T02:00:00Z"))
            .expect("coverage");
    finalize_canonical_dataset(&mut dataset, "trailing-stop-causal");
    plan.spec.dataset_ids = vec![dataset.manifest.id.clone()];
    plan.dataset_digests = vec![(
        dataset.manifest.id.clone(),
        dataset.manifest.semantic_digest.clone(),
    )];
    refresh_plan_digests(&mut plan);

    let ledger = run_model(
        &plan,
        std::slice::from_ref(&dataset),
        None,
        &run_id,
        &admission,
        1,
        &|| false,
    )
    .expect("trailing stop succeeds");

    assert_eq!(ledger.fills.len(), 2);
    let exit_fill = &ledger.fills[1];
    assert_eq!(exit_fill.side, Side::Sell);
    assert_eq!(exit_fill.price, price("114"));
    let exit_order = ledger
        .orders
        .iter()
        .find(|o| o.order_id == exit_fill.order_id)
        .expect("exit order");
    let exit_signal = ledger
        .signals
        .iter()
        .find(|s| s.signal_id == exit_order.parent_signal_id)
        .expect("exit signal");
    assert_eq!(
        exit_signal.reasons,
        vec![ReasonCode::ProtectionTrailingStop]
    );

    let bundle = build_verified_bundle(plan, dataset, ledger, run_id);
    let report = crate::reporting::verify_run(&bundle);
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "verify_run failed: {:?}",
        report.findings
    );
}

#[test]
fn passive_limit_executes_symmetric_buy_and_sell_with_maker_fees_and_passes_verify_run() {
    use backcraft_contracts::{PassiveFraction, SimulatedOrderType, ValidationStatus};

    // Hand-computed fixture with S2(entry=1, exit=1), warmup_bars = 2:
    //   buy_offset_bps = 100 (1%), sell_offset_bps = 100 (1%), penetration_ticks = 1,
    //   fill_fraction = Full, ttl = 1, taker_fee = 10 bps, maker_fee = 5 bps, tick = 1, step = 0.1.
    //   w0 (22:00..23:00): O=90, H=90, L=90, C=90
    //   w1 (23:00..00:00): O=100, H=100, L=95, C=100 -> close(100) > w0.high(90) => BUY target=1.0
    //     buy limit = floor(100 * 0.99) = 99; threshold = 99 - 1 = 98 (strictly low < 98).
    //   bar0 (00:00..01:00): O=100 (>99), H=105, L=97 (<98), C=102
    //     PassiveBuyLimit fills at 99 with maker_fee = 5 bps (1000/(99*1.0005) = 10.095... -> qty = 10.0).
    //     Decision at 01:00: bar0.close(102) >= w1.low(95) => holds Long.
    //   bar1 (01:00..02:00): O=102, H=102, L=90, C=95 -> close(95) < bar0.low(97) => SELL target=0.0
    //     sell limit = ceil(95 * 1.01) = ceil(95.95) = 96; threshold = 96 + 1 = 97 (strictly high > 97).
    //   bar2 (02:00..03:00): O=95 (<96), H=99 (>97), L=94, C=95
    //     PassiveSellLimit fills at 96 with maker_fee = 5 bps, qty = 10.0, notional = 960, fee = 0.48.
    let (mut plan, mut dataset, mut admission, run_id, _) = buy_and_hold_fixture();
    plan.spec.strategies = vec![StrategySpec::S2 {
        entry_length: 1,
        exit_length: 1,
    }];
    admission.strategy = StrategyKind::S2;
    plan.admissions = vec![admission.clone()];
    plan.spec.range =
        UtcRange::new(time("2025-01-02T00:00:00Z"), time("2025-01-02T03:00:00Z")).expect("range");
    plan.spec.market_rules.valid_range = plan.spec.range;
    plan.spec.costs.buy_fee_bps = BasisPoints::new(decimal("10")).expect("fee");
    plan.spec.costs.sell_fee_bps = BasisPoints::new(decimal("10")).expect("fee");
    plan.spec.costs.maker_fee_bps = BasisPoints::new(decimal("5")).expect("maker fee");
    plan.spec.execution = ExecutionPolicy::PassiveLimit {
        buy_offset_bps: BasisPoints::new(decimal("100")).expect("buy offset"),
        sell_offset_bps: BasisPoints::new(decimal("100")).expect("sell offset"),
        penetration_ticks: 1,
        fill_fraction: PassiveFraction::Full,
        ttl_execution_bars: 1,
        participation_cap: Weight::new(Decimal::ONE).expect("cap"),
    };
    dataset.observations = vec![
        ohlc_observation("w0", "2025-01-01T22:00:00Z", "90", "90", "90", "90"),
        ohlc_observation("w1", "2025-01-01T23:00:00Z", "100", "100", "95", "100"),
        ohlc_observation("bar0", "2025-01-02T00:00:00Z", "100", "105", "97", "102"),
        ohlc_observation("bar1", "2025-01-02T01:00:00Z", "102", "102", "90", "95"),
        ohlc_observation("bar2", "2025-01-02T02:00:00Z", "95", "99", "94", "95"),
    ];
    dataset.manifest.request.range = plan.spec.range;
    dataset.manifest.request.warmup_bars = 2;
    dataset.manifest.coverage =
        UtcRange::new(time("2025-01-01T22:00:00Z"), time("2025-01-02T03:00:00Z"))
            .expect("coverage");
    finalize_canonical_dataset(&mut dataset, "passive-limit-symmetric");
    plan.spec.dataset_ids = vec![dataset.manifest.id.clone()];
    plan.dataset_digests = vec![(
        dataset.manifest.id.clone(),
        dataset.manifest.semantic_digest.clone(),
    )];
    refresh_plan_digests(&mut plan);

    let ledger = run_model(
        &plan,
        std::slice::from_ref(&dataset),
        None,
        &run_id,
        &admission,
        1,
        &|| false,
    )
    .expect("symmetric passive limit backtest succeeds");

    assert_eq!(ledger.fills.len(), 2, "expected passive buy + passive sell");
    let buy_fill = &ledger.fills[0];
    let sell_fill = &ledger.fills[1];
    assert_eq!(buy_fill.side, Side::Buy);
    assert_eq!(buy_fill.price, price("99"));
    assert_eq!(buy_fill.qty.get(), decimal("10.0"));
    assert_eq!(buy_fill.fee_bps.get(), decimal("5"));
    assert_eq!(sell_fill.side, Side::Sell);
    assert_eq!(sell_fill.price, price("96"));
    assert_eq!(sell_fill.qty.get(), decimal("10.0"));
    assert_eq!(sell_fill.notional.get(), decimal("960.0"));
    assert_eq!(sell_fill.fee.get(), decimal("0.48"));
    assert_eq!(sell_fill.fee_bps.get(), decimal("5"));

    let buy_order = ledger
        .orders
        .iter()
        .find(|o| o.order_id == buy_fill.order_id)
        .expect("buy order");
    let sell_order = ledger
        .orders
        .iter()
        .find(|o| o.order_id == sell_fill.order_id)
        .expect("sell order");
    assert_eq!(buy_order.order_type, SimulatedOrderType::PassiveBuyLimit);
    assert_eq!(sell_order.order_type, SimulatedOrderType::PassiveSellLimit);

    let bundle = build_verified_bundle(plan, dataset, ledger, run_id);
    let report = crate::reporting::verify_run(&bundle);
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "verify_run failed: {:?}",
        report.findings
    );
}

#[test]
fn a_rule_exit_is_named_in_new_exports_and_older_exports_still_verify() {
    let (_, dataset) = build_scalp_latency_observations_and_dataset();
    let plan = build_scalp_latency_plan(&dataset);
    let run_id = RunId::from_seed("run-scalp-exit-rule-export");
    let ledger = run_model(
        &plan,
        std::slice::from_ref(&dataset),
        None,
        &run_id,
        &plan.admissions[0],
        1,
        &|| false,
    )
    .expect("run_model succeeds");
    let bundle = build_verified_bundle(plan, dataset, ledger, run_id);
    let root = std::env::temp_dir().join(format!(
        "backcraft-exit-rule-export-{}-{}",
        std::process::id(),
        bundle.manifest.run_id
    ));
    std::fs::create_dir_all(&root).expect("temp root");
    let export = crate::reporting::export_run(&bundle, &root, None).expect("export");
    let review_path = export.directory.join("review.json");
    let mut review: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&review_path).expect("read review")).expect("review");
    let exit = &mut review["models"][0]["episode_summaries"][0]["exit_details"];
    assert_eq!(exit["strategy_exit_rule_id"], "tp_exit");
    crate::reporting::read_export_package(&export.directory).expect("a new export verifies");

    // The same package as the v4 writer wrote it: no rule id in the review.
    exit.as_object_mut()
        .expect("exit details")
        .remove("strategy_exit_rule_id");
    let legacy_review = serde_json::to_vec(&review).expect("encode v4 review");
    std::fs::write(&review_path, &legacy_review).expect("write v4 review");
    let manifest_path = export.directory.join("manifest.json");
    let mut manifest: crate::reporting::ExportManifest =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
            .expect("manifest");
    manifest.schema_version = "spot-lab-export-v4".into();
    for artifact in &mut manifest.artifacts {
        if artifact.relative_path == "review.json" {
            artifact.bytes = u64::try_from(legacy_review.len()).expect("review length");
            artifact.sha256 = ContentHash::of_bytes(&legacy_review);
        }
        artifact.id = backcraft_contracts::ArtifactId::for_file(
            &artifact.run_id,
            &super::export::legacy_v4_catalog_path(
                &manifest.run_id,
                &manifest.scope,
                &artifact.relative_path,
            ),
            &artifact.sha256,
        );
    }
    std::fs::write(
        &manifest_path,
        serde_json::to_vec(&manifest).expect("encode v4 manifest"),
    )
    .expect("write v4 manifest");
    crate::reporting::read_export_package(&export.directory)
        .expect("an earlier v4 export still verifies");
    std::fs::remove_dir_all(root).expect("remove temp export");
}

/// h1 bars, buy-and-hold, hard stop 500 bp (entry 100 -> trigger 95).
/// bar0 enters at 100; bar1 trades down to 90, so the stop fills at 95 and is
/// accounted at bar1 close (02:00). The 02:00 decision wants to re-enter at
/// bar2 open (also 02:00); so does the 03:00 one if it is still flat.
fn stop_then_reentry(
    reentry_cooldown_bars: Option<u32>,
) -> (
    backcraft_contracts::ModelLedger,
    backcraft_contracts::ValidationReport,
) {
    use backcraft_contracts::{IntrabarPathPolicy, PositionProtectionPolicy};

    let (mut plan, mut dataset, admission, run_id, _) = buy_and_hold_fixture();
    plan.spec.range =
        UtcRange::new(time("2025-01-02T00:00:00Z"), time("2025-01-02T04:00:00Z")).expect("range");
    plan.spec.market_rules.valid_range = plan.spec.range;
    plan.spec.protection = Some(PositionProtectionPolicy {
        hard_stop_loss_bps: Some(500),
        reentry_cooldown_bars,
        take_profit_bps: None,
        trailing_stop_bps: None,
        intrabar_path: IntrabarPathPolicy::PessimisticFirst,
    });
    dataset.observations = vec![
        ohlc_observation("prior", "2025-01-01T23:00:00Z", "100", "100", "100", "100"),
        ohlc_observation("bar0", "2025-01-02T00:00:00Z", "100", "101", "99", "100"),
        ohlc_observation("bar1", "2025-01-02T01:00:00Z", "100", "100", "90", "92"),
        ohlc_observation("bar2", "2025-01-02T02:00:00Z", "92", "93", "91", "92"),
        ohlc_observation("bar3", "2025-01-02T03:00:00Z", "92", "93", "91", "92"),
    ];
    dataset.manifest.request.range = plan.spec.range;
    dataset.manifest.request.warmup_bars = 1;
    dataset.manifest.coverage =
        UtcRange::new(time("2025-01-01T23:00:00Z"), time("2025-01-02T04:00:00Z"))
            .expect("coverage");
    finalize_canonical_dataset(&mut dataset, "stop-then-reentry");
    plan.spec.dataset_ids = vec![dataset.manifest.id.clone()];
    plan.dataset_digests = vec![(
        dataset.manifest.id.clone(),
        dataset.manifest.semantic_digest.clone(),
    )];
    refresh_plan_digests(&mut plan);

    let ledger = run_model(
        &plan,
        std::slice::from_ref(&dataset),
        None,
        &run_id,
        &admission,
        1,
        &|| false,
    )
    .expect("stop and re-entry backtest succeeds");
    let bundle = build_verified_bundle(plan, dataset, ledger.clone(), run_id);
    (ledger, crate::reporting::verify_run(&bundle))
}

fn parent_signal_time(
    ledger: &backcraft_contracts::ModelLedger,
    fill: &backcraft_contracts::FillRecord,
) -> UtcTimestamp {
    let order = ledger
        .orders
        .iter()
        .find(|order| order.order_id == fill.order_id)
        .expect("fill order");
    ledger
        .signals
        .iter()
        .find(|signal| signal.signal_id == order.parent_signal_id)
        .expect("order signal")
        .signal_time
}

#[test]
fn a_reentry_cooldown_holds_entries_inside_its_window_only() {
    use backcraft_contracts::{SignalOutcome, ValidationStatus};

    let (ledger, report) = stop_then_reentry(Some(1));
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "verify_run failed: {:?}",
        report.findings
    );
    // The 02:00 decision is the one bar of the window: held, with no order.
    let held: Vec<_> = ledger
        .signals
        .iter()
        .filter(|signal| signal.reasons.contains(&ReasonCode::ReentryCooldown))
        .collect();
    assert_eq!(held.len(), 1, "{:#?}", ledger.signals);
    assert_eq!(held[0].signal_time, time("2025-01-02T02:00:00Z"));
    assert_eq!(held[0].outcome, SignalOutcome::NoAction);
    assert!(
        ledger
            .orders
            .iter()
            .all(|order| order.parent_signal_id != held[0].signal_id)
    );
    // The 03:00 decision is past the window and enters.
    let sides: Vec<Side> = ledger.fills.iter().map(|fill| fill.side).collect();
    assert_eq!(sides, [Side::Buy, Side::Sell, Side::Buy]);
    assert_eq!(
        parent_signal_time(&ledger, &ledger.fills[2]),
        time("2025-01-02T03:00:00Z")
    );
}

#[test]
fn stop_before_the_last_bar_then_same_instant_reentry_passes_verify_run() {
    use backcraft_contracts::ValidationStatus;

    let (ledger, report) = stop_then_reentry(None);
    let sides: Vec<Side> = ledger.fills.iter().map(|fill| fill.side).collect();
    assert_eq!(sides, vec![Side::Buy, Side::Sell, Side::Buy]);
    assert_eq!(
        parent_signal_time(&ledger, &ledger.fills[2]),
        time("2025-01-02T02:00:00Z")
    );
    assert_eq!(
        report.status,
        ValidationStatus::Pass,
        "verify_run failed: {:?}",
        report.findings
    );
}
