//! Run-bundle fixtures shared by reporting tests and higher-layer tests.
#![expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::too_many_lines,
    clippy::assigning_clones,
    reason = "moved test fixtures: they fail loudly on malformed literals and keep every fact explicit"
)]

use super::semantic_digest;
use backcraft_contracts::policy::{
    BoolExpr, CompareOp, NumericExpr, PolicyIndicator, PolicyIndicatorKind, PolicyRule,
    PolicySignalExpiry, PolicyTarget, RulesProgram,
};
use backcraft_contracts::{
    AccountMark, AccountState, AdmissionStatus, AssetQuantity, AttemptId, BasisPoints,
    CandleInterval, CandleObservation, CandleRecord, CollectRequest, ContentHash, CostPolicy,
    DatasetId, DatasetManifest, DatasetSnapshot, DatasetStatus, ENGINE_VERSION, EpisodeId,
    EpisodeRecord, EpisodeStatus, EventContext, ExecutionPolicy, ExperimentSpec, FillId,
    FillRecord, FillTiming, FrozenPolicyRevision, INDICATOR_VERSION, IndicatorSnapshot, JobId,
    MarkKind, MarketDataOrigin, MarketId, MarketRuleSnapshot, ModelAdmission, ModelId, ModelLedger,
    ModelStatus, NORMALIZER_VERSION, NamedPolicyValue, ObservationId, OrderId, OrderRecord,
    OrderStatus, PlanId, PolicyDefinition, PolicyId, PolicyOrigin, PolicyProgram, PolicyRevisionId,
    PolicyRevisionRef, PolicyTrace, PositionState, PriceKrw, QuoteAmount, ROUNDING_VERSION,
    RawObjectId, RawObjectRef, ReasonCode, ReportClock, RequestId, ResolvedPlan, RuleProvenance,
    RuleSnapshotId, RunBundle, RunId, RunManifest, SCHEMA_VERSION, Side, SignalId, SignalOutcome,
    SignalRecord, SignedAmount, SimulatedOrderType, StrategyBinding, StrategyKind, TerminalPolicy,
    TickBand, UtcRange, UtcTimestamp, Weight, experiment_config_digest,
};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

#[allow(
    clippy::too_many_lines,
    reason = "the hand-computed fixture keeps every linked F08 fact explicit"
)]
pub fn fixture() -> RunBundle {
    let run_id = RunId::new("run-f07").expect("test ID");
    let model_id = ModelId::new("model-btc-bh").expect("test ID");
    let market = MarketId::parse_upbit("KRW-BTC").expect("test market");
    let episode_id = EpisodeId::new("episode-roundtrip").expect("test ID");
    let buy_signal = SignalId::new("signal-buy").expect("test ID");
    let sell_signal = SignalId::new("signal-sell").expect("test ID");
    let buy_order = OrderId::new("order-buy").expect("test ID");
    let sell_order = OrderId::new("order-sell").expect("test ID");
    let buy_fill = FillId::new("fill-buy").expect("test ID");
    let sell_fill = FillId::new("fill-sell").expect("test ID");
    let rule_id = RuleSnapshotId::new("rule-fixture").expect("test ID");
    let range =
        UtcRange::new(ts("2024-01-01T00:00:00Z"), ts("2024-01-01T05:00:00Z")).expect("test range");
    let coverage = range
        .with_warmup(1, CandleInterval::H1)
        .expect("fixture coverage");
    let raw_object = fixture_raw_object("fixture-btc-raw");
    let placeholder = ContentHash::of_bytes(b"unpublished-fixture");
    let mut dataset = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: "1.0".into(),
            id: DatasetId::from_seed("unpublished-fixture"),
            request: CollectRequest {
                request_id: RequestId::new("request-collect").expect("test ID"),
                markets: vec![market.clone()],
                range,
                data_resolution: CandleInterval::H1,
                warmup_bars: 1,
                completed_only: true,
            },
            coverage,
            status: DatasetStatus::Ready,
            row_count: 6,
            normalizer_version: NORMALIZER_VERSION.into(),
            gap_policy: "REJECT".into(),
            semantic_digest: placeholder.clone(),
            provenance_digest: placeholder,
            origin: MarketDataOrigin::SyntheticTestOnly,
            raw_objects: vec![raw_object.clone()],
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations: vec![
            candle_observation(
                &market,
                "2023-12-31T23:00:00Z",
                "2024-01-01T00:00:00Z",
                "99",
                "99",
                "900",
                &raw_object.id,
            ),
            candle_observation(
                &market,
                "2024-01-01T00:00:00Z",
                "2024-01-01T01:00:00Z",
                "99",
                "100",
                "800",
                &raw_object.id,
            ),
            candle_observation(
                &market,
                "2024-01-01T01:00:00Z",
                "2024-01-01T02:00:00Z",
                "100",
                "101",
                "500",
                &raw_object.id,
            ),
            candle_observation(
                &market,
                "2024-01-01T02:00:00Z",
                "2024-01-01T03:00:00Z",
                "101",
                "110",
                "600",
                &raw_object.id,
            ),
            candle_observation(
                &market,
                "2024-01-01T03:00:00Z",
                "2024-01-01T04:00:00Z",
                "110",
                "109",
                "400",
                &raw_object.id,
            ),
            candle_observation(
                &market,
                "2024-01-01T04:00:00Z",
                "2024-01-01T05:00:00Z",
                "109",
                "109",
                "700",
                &raw_object.id,
            ),
        ],
    };
    let buy_decision_bar = dataset.observations[1].id.clone();
    let buy_liquidity_bar = dataset.observations[2].id.clone();
    let buy_execution_bar = dataset.observations[3].id.clone();
    let sell_liquidity_bar = dataset.observations[4].id.clone();
    let sell_execution_bar = dataset.observations[5].id.clone();
    let dataset_digests = backcraft_contracts::dataset_digests(&dataset).expect("dataset digests");
    let dataset_id = backcraft_contracts::dataset_id(&dataset_digests);
    dataset.manifest.id = dataset_id.clone();
    dataset.manifest.semantic_digest = dataset_digests.semantic.clone();
    dataset.manifest.provenance_digest = dataset_digests.provenance;
    let always_long_def = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "Always Long Fixture".into(),
        description: "SYNTHETIC_TEST_ONLY rules fixture".into(),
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
    let policy_ref = PolicyRevisionRef {
        policy_id: PolicyId::new("policy-fixture-bh").expect("policy ID"),
        revision_id: PolicyRevisionId::new("policy-fixture-bh-r1").expect("revision ID"),
        definition_digest: ContentHash::of_value(&always_long_def).expect("definition digest"),
    };
    let frozen_policy = FrozenPolicyRevision {
        reference: policy_ref.clone(),
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition: always_long_def,
    };
    let spec = ExperimentSpec {
        schema_version: "2.0".into(),
        causal_execution: None,
        capital_mode: None,
        dataset_ids: vec![dataset_id.clone()],
        markets: vec![market.clone()],
        range,
        policy_selections: vec![policy_ref.clone()],
        decision_interval: CandleInterval::H1,
        execution_resolution: CandleInterval::H1,
        latency_ms: 3_600_000,
        initial_cash: quote("2000"),
        costs: CostPolicy {
            buy_fee_bps: bps("10"),
            sell_fee_bps: bps("10"),
            maker_fee_bps: bps("10"),
            half_spread_bps: bps("0"),
            slippage_bps: bps("100"),
            impact_bps: bps("0"),
            assumption_label: "SYNTHETIC_TEST_ONLY F07 fixture".into(),
            dynamic: None,
        },
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: weight("1"),
        },
        protection: None,
        market_rules: MarketRuleSnapshot {
            id: rule_id.clone(),
            provenance: RuleProvenance::ExplicitScenario,
            valid_range: range,
            observed_at: ts("2024-01-01T00:00:00Z"),
            source_refs: vec!["synthetic-fixture".into()],
            assumption_label: "SYNTHETIC_TEST_ONLY".into(),
            min_notional: quote("1"),
            quantity_step: qty("0.01"),
            ticks: vec![TickBand {
                lower_bound: quote("0"),
                tick: price("0.01"),
            }],
            fee_schedule: None,
            trading_state: None,
            maintenance_windows: Vec::new(),
        },
        market_rules_history: Vec::new(),
        terminal_policy: TerminalPolicy::MarkToMarket,
        report_clock: ReportClock {
            timezone: "UTC".into(),
            min_annualization_days: 1,
            risk_free_annual: 0.0,
        },
        seed: 7,
    };
    let policy_revisions = vec![frozen_policy];
    let config_digest = experiment_config_digest(&spec, &policy_revisions).expect("config digest");
    let mut plan = ResolvedPlan {
        id: PlanId::new("plan-fixture").expect("test ID"),
        spec,
        config_digest,
        input_digest: ContentHash::of_bytes(b"pending"),
        dataset_digests: vec![(dataset_id, dataset_digests.semantic)],
        admissions: vec![ModelAdmission {
            model_id: model_id.clone(),
            market: market.clone(),
            strategy: StrategyKind::Other,
            policy_ref: Some(policy_ref.clone()),
            status: AdmissionStatus::Eligible,
            reasons: Vec::new(),
        }],
        policy_revisions,
        warnings: vec!["SYNTHETIC_TEST_ONLY".into()],
        estimated_events: 16,
    };
    plan.input_digest = ContentHash::of_value(&serde_json::json!({
        "config_digest": plan.config_digest,
        "dataset_digests": plan.dataset_digests,
    }))
    .expect("input digest");
    let context = |event_seq: u64, at: &str| -> EventContext {
        EventContext {
            run_id: run_id.clone(),
            model_id: model_id.clone(),
            market: market.clone(),
            event_seq,
            accounting_event_time: ts(at),
        }
    };
    let indicator = || IndicatorSnapshot {
        version: INDICATOR_VERSION.into(),
        ema: None,
        bar_sigma: None,
        annual_vol: None,
        rsi: None,
        entry_high: None,
        exit_low: None,
        completed_bars_seen: 1,
        policy_values: vec![NamedPolicyValue {
            id: "close".into(),
            value: 100.0,
        }],
    };
    let rule_trace = || {
        Some(PolicyTrace {
            condition_trace: None,
            source_provenance: None,
            matched_rule_id: Some("always_long".into()),
            state_before: Vec::new(),
            state_after: Vec::new(),
        })
    };
    let signals = vec![
        SignalRecord {
            decision_trace: None,
            actual_weight_at_decision: None,
            context: context(3, "2024-01-01T01:00:00Z"),
            signal_id: buy_signal.clone(),
            strategy: StrategyKind::Other,
            strategy_version: "bh-v1".into(),
            policy_ref: Some(policy_ref.clone()),
            policy_trace: rule_trace(),
            source_bar_ids: vec![buy_decision_bar.clone()],
            signal_time: ts("2024-01-01T01:00:00Z"),
            decision_available_at: ts("2024-01-01T01:00:00Z"),
            valid_until: ts("2024-01-01T03:00:00Z"),
            state_before: PositionState::Cash,
            state_after: PositionState::Long,
            raw_target_weight: weight("1"),
            constrained_target_weight: weight("1"),
            intended_side: Some(Side::Buy),
            reasons: vec![ReasonCode::StartFromCash],
            indicators: indicator(),
            outcome: SignalOutcome::Executed,
        },
        SignalRecord {
            decision_trace: None,
            actual_weight_at_decision: None,
            context: context(10, "2024-01-01T03:00:00Z"),
            signal_id: sell_signal.clone(),
            strategy: StrategyKind::Other,
            strategy_version: "bh-v1".into(),
            policy_ref: Some(policy_ref.clone()),
            policy_trace: rule_trace(),
            source_bar_ids: vec![buy_execution_bar.clone()],
            signal_time: ts("2024-01-01T03:00:00Z"),
            decision_available_at: ts("2024-01-01T03:00:00Z"),
            valid_until: ts("2024-01-01T05:00:00Z"),
            state_before: PositionState::Long,
            state_after: PositionState::Cash,
            raw_target_weight: weight("0"),
            constrained_target_weight: weight("0"),
            intended_side: Some(Side::Sell),
            reasons: vec![ReasonCode::BandExit],
            indicators: indicator(),
            outcome: SignalOutcome::Executed,
        },
    ];
    let buy_created = OrderRecord {
        context: context(4, "2024-01-01T01:00:00Z"),
        order_id: buy_order.clone(),
        parent_signal_id: buy_signal,
        episode_id: Some(episode_id.clone()),
        side: Side::Buy,
        order_type: SimulatedOrderType::Market,
        requested_price: None,
        requested_qty: qty("10"),
        created_at: ts("2024-01-01T01:00:00Z"),
        effective_at: ts("2024-01-01T02:00:00Z"),
        expires_at: ts("2024-01-01T03:00:00Z"),
        rule_snapshot_id: rule_id.clone(),
        policy_version: "next-open-v1".into(),
        reserved_cash: quote("1011.01"),
        cumulative_filled_qty: qty("0"),
        status: OrderStatus::Created,
        reason: ReasonCode::StartFromCash,
        order_origin: "SIMULATED".into(),
    };
    let mut buy_final = buy_created.clone();
    buy_final.context = context(6, "2024-01-01T02:00:00Z");
    buy_final.cumulative_filled_qty = qty("10");
    buy_final.status = OrderStatus::Filled;
    buy_final.reason = ReasonCode::MarketFilled;
    let sell_created = OrderRecord {
        context: context(11, "2024-01-01T03:00:00Z"),
        order_id: sell_order.clone(),
        parent_signal_id: sell_signal,
        episode_id: Some(episode_id.clone()),
        side: Side::Sell,
        order_type: SimulatedOrderType::Market,
        requested_price: None,
        requested_qty: qty("10"),
        created_at: ts("2024-01-01T03:00:00Z"),
        effective_at: ts("2024-01-01T04:00:00Z"),
        expires_at: ts("2024-01-01T05:00:00Z"),
        rule_snapshot_id: rule_id,
        policy_version: "next-open-v1".into(),
        reserved_cash: quote("0"),
        cumulative_filled_qty: qty("0"),
        status: OrderStatus::Created,
        reason: ReasonCode::BandExit,
        order_origin: "SIMULATED".into(),
    };
    let mut sell_final = sell_created.clone();
    sell_final.context = context(13, "2024-01-01T04:00:00Z");
    sell_final.cumulative_filled_qty = qty("10");
    sell_final.status = OrderStatus::Filled;
    sell_final.reason = ReasonCode::MarketFilled;
    let orders = vec![buy_final.clone(), sell_final.clone()];
    let order_events = vec![buy_created, buy_final, sell_created, sell_final];
    let fills = vec![
        FillRecord {
            context: context(7, "2024-01-01T02:00:00Z"),
            fill_id: buy_fill.clone(),
            order_id: buy_order.clone(),
            episode_id: episode_id.clone(),
            side: Side::Buy,
            price: price("101"),
            qty: qty("10"),
            notional: quote("1010"),
            fee: quote("1.01"),
            fee_bps: bps("10"),
            fee_currency: "KRW".into(),
            timing: FillTiming::Exact {
                at: ts("2024-01-01T02:00:00Z"),
            },
            source_bar_id: buy_execution_bar.clone(),
            liquidity_source_bar_id: buy_liquidity_bar.clone(),
            liquidity_source_close_time: ts("2024-01-01T02:00:00Z"),
            decision_reference: price("100"),
            bar_open_proxy: price("101"),
            arrival_mid: None,
            arrival_mid_null_reason: "DATA_NOT_CAPTURED".into(),
            adverse_slippage_bps: signed("100"),
            price_cost_attribution: signed("10"),
            liquidity_role_assumption: "TAKER_SCENARIO".into(),
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            model_version: "execution-v1".into(),
            artificial_terminal_exit: false,
            cost_provenance: None,
            accounting_mark_seq: 8,
        },
        FillRecord {
            context: context(14, "2024-01-01T04:00:00Z"),
            fill_id: sell_fill.clone(),
            order_id: sell_order.clone(),
            episode_id: episode_id.clone(),
            side: Side::Sell,
            price: price("109"),
            qty: qty("10"),
            notional: quote("1090"),
            fee: quote("1.09"),
            fee_bps: bps("10"),
            fee_currency: "KRW".into(),
            timing: FillTiming::Exact {
                at: ts("2024-01-01T04:00:00Z"),
            },
            source_bar_id: sell_execution_bar.clone(),
            liquidity_source_bar_id: sell_liquidity_bar.clone(),
            liquidity_source_close_time: ts("2024-01-01T04:00:00Z"),
            decision_reference: price("110"),
            bar_open_proxy: price("109"),
            arrival_mid: None,
            arrival_mid_null_reason: "DATA_NOT_CAPTURED".into(),
            adverse_slippage_bps: signed("90.9090909091"),
            price_cost_attribution: signed("10"),
            liquidity_role_assumption: "TAKER_SCENARIO".into(),
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            model_version: "execution-v1".into(),
            artificial_terminal_exit: false,
            cost_provenance: None,
            accounting_mark_seq: 15,
        },
    ];
    let state = |cash, qty_value, basis, gross, fees| AccountState {
        cash_total: quote(cash),
        cash_free: quote(cash),
        cash_reserved: quote("0"),
        qty: qty(qty_value),
        price_basis: quote(basis),
        gross_realized: signed(gross),
        cumulative_fees: quote(fees),
    };
    let marks = vec![
        AccountMark {
            context: context(1, "2024-01-01T00:00:00Z"),
            kind: MarkKind::Initial,
            state: state("2000", "0", "0", "0", "0"),
            mark_price: price("100"),
            source_bar_id: buy_decision_bar.clone(),
            position_value: quote("0"),
            gross_unrealized: signed("0"),
            equity: quote("2000"),
            target_weight: weight("0"),
            actual_weight: weight("0"),
            peak_equity: quote("2000"),
            drawdown: weight("0"),
        },
        AccountMark {
            context: context(2, "2024-01-01T01:00:00Z"),
            kind: MarkKind::ExecutionClose,
            state: state("2000", "0", "0", "0", "0"),
            mark_price: price("100"),
            source_bar_id: buy_decision_bar,
            position_value: quote("0"),
            gross_unrealized: signed("0"),
            equity: quote("2000"),
            target_weight: weight("0"),
            actual_weight: weight("0"),
            peak_equity: quote("2000"),
            drawdown: weight("0"),
        },
        AccountMark {
            context: context(5, "2024-01-01T02:00:00Z"),
            kind: MarkKind::ExecutionClose,
            state: AccountState {
                cash_total: quote("2000"),
                cash_free: quote("988.99"),
                cash_reserved: quote("1011.01"),
                qty: qty("0"),
                price_basis: quote("0"),
                gross_realized: signed("0"),
                cumulative_fees: quote("0"),
            },
            mark_price: price("101"),
            source_bar_id: buy_liquidity_bar,
            position_value: quote("0"),
            gross_unrealized: signed("0"),
            equity: quote("2000"),
            target_weight: weight("1"),
            actual_weight: weight("0"),
            peak_equity: quote("2000"),
            drawdown: weight("0"),
        },
        AccountMark {
            context: context(8, "2024-01-01T02:00:00Z"),
            kind: MarkKind::AfterFill,
            state: state("988.99", "10", "1010", "0", "1.01"),
            mark_price: price("101"),
            source_bar_id: buy_execution_bar.clone(),
            position_value: quote("1010"),
            gross_unrealized: signed("0"),
            equity: quote("1998.99"),
            target_weight: weight("1"),
            actual_weight: weight("0.5052551538526956112836982676"),
            peak_equity: quote("2000"),
            drawdown: weight("0.000505"),
        },
        AccountMark {
            context: context(9, "2024-01-01T03:00:00Z"),
            kind: MarkKind::ExecutionClose,
            state: state("988.99", "10", "1010", "0", "1.01"),
            mark_price: price("110"),
            source_bar_id: buy_execution_bar,
            position_value: quote("1100"),
            gross_unrealized: signed("90"),
            equity: quote("2088.99"),
            target_weight: weight("1"),
            actual_weight: weight_ratio("1100", "2088.99"),
            peak_equity: quote("2088.99"),
            drawdown: weight("0"),
        },
        AccountMark {
            context: context(12, "2024-01-01T04:00:00Z"),
            kind: MarkKind::ExecutionClose,
            state: state("988.99", "10", "1010", "0", "1.01"),
            mark_price: price("109"),
            source_bar_id: sell_liquidity_bar,
            position_value: quote("1090"),
            gross_unrealized: signed("80"),
            equity: quote("2078.99"),
            target_weight: weight("0"),
            actual_weight: weight_ratio("1090", "2078.99"),
            peak_equity: quote("2088.99"),
            drawdown: weight_ratio("10", "2088.99"),
        },
        AccountMark {
            context: context(15, "2024-01-01T04:00:00Z"),
            kind: MarkKind::AfterFill,
            state: state("2077.90", "0", "0", "80", "2.10"),
            mark_price: price("109"),
            source_bar_id: sell_execution_bar.clone(),
            position_value: quote("0"),
            gross_unrealized: signed("0"),
            equity: quote("2077.90"),
            target_weight: weight("0"),
            actual_weight: weight("0"),
            peak_equity: quote("2088.99"),
            drawdown: weight_ratio("11.09", "2088.99"),
        },
        AccountMark {
            context: context(16, "2024-01-01T05:00:00Z"),
            kind: MarkKind::ExecutionClose,
            state: state("2077.90", "0", "0", "80", "2.10"),
            mark_price: price("109"),
            source_bar_id: sell_execution_bar,
            position_value: quote("0"),
            gross_unrealized: signed("0"),
            equity: quote("2077.90"),
            target_weight: weight("0"),
            actual_weight: weight("0"),
            peak_equity: quote("2088.99"),
            drawdown: weight_ratio("11.09", "2088.99"),
        },
    ];
    let episodes = vec![EpisodeRecord {
        episode_id,
        run_id: run_id.clone(),
        model_id: model_id.clone(),
        market: market.clone(),
        status: EpisodeStatus::Closed,
        opened_at: ts("2024-01-01T02:00:00Z"),
        closed_at: Some(ts("2024-01-01T04:00:00Z")),
        fill_ids: vec![buy_fill, sell_fill],
        order_ids: vec![buy_order, sell_order],
        buy_vwap: price("101"),
        sell_vwap: Some(price("109")),
        max_qty: qty("10"),
        time_weighted_avg_qty: qty("10"),
        holding_seconds: 7200,
        realized_price_pnl: signed("80"),
        fees: quote("2.10"),
        net_realized: signed("77.90"),
        residual_basis: quote("0"),
        residual_qty: qty("0"),
        marked_unrealized: signed("0"),
        exit_reason: Some(ReasonCode::MarketFilled),
        start_equity: quote("2000"),
        mae_amount: signed("-1.01"),
        mfe_amount: signed("88.99"),
        mae_pct_of_start_equity: signed("-0.000505"),
        mfe_pct_of_start_equity: signed("0.044495"),
        time_to_mae_seconds: 0,
        time_to_mfe_seconds: 3600,
        sampling_definition: "execution-close net PnL path".into(),
        exit_peak_giveback: quote("11.09"),
    }];
    let model = ModelLedger {
        model_id,
        market,
        strategy: StrategyBinding::Policy {
            reference: policy_ref,
            family: StrategyKind::Other,
        },
        status: ModelStatus::Completed,
        status_reason: None,
        signals,
        orders,
        order_events,
        fills,
        episodes,
        account_marks: marks,
        last_event_seq: 16,
    };
    let manifest = RunManifest {
        schema_version: SCHEMA_VERSION.into(),
        run_id,
        job_id: JobId::new("job-f07").expect("test ID"),
        attempt_id: AttemptId::new("attempt-f07").expect("test ID"),
        created_at: ts("2024-01-02T00:00:00Z"),
        code_revision: Some("fixture".into()),
        source_digest: ContentHash::of_bytes(b"source"),
        lockfile_digest: ContentHash::of_bytes(b"lock"),
        toolchain: "1.98.0".into(),
        engine_version: ENGINE_VERSION.into(),
        indicator_version: INDICATOR_VERSION.into(),
        rounding_version: ROUNDING_VERSION.into(),
        mode: "HISTORICAL_REPLAY".into(),
        historical_availability_model: "BAR_CLOSE_ASSUMED".into(),
        execution_origin: "SIMULATED_ONLY".into(),
        fill_observed: false,
        origin: MarketDataOrigin::SyntheticTestOnly,
        numeric_tolerance: backcraft_contracts::NUMERIC_TOLERANCE
            .normalize()
            .to_string(),
        metric_tolerance: 1e-12,
        start_policy: "START_FROM_CASH".into(),
        account_mode: "INDEPENDENT_ASSET_STRATEGY".into(),
        assumptions: vec!["SYNTHETIC_TEST_ONLY".into()],
    };
    let mut bundle = RunBundle {
        manifest,
        plan,
        datasets: vec![dataset],
        models: vec![model],
        semantic_digest: ContentHash::of_bytes(b"pending-semantic"),
    };
    bundle.semantic_digest = semantic_digest(&bundle).expect("semantic digest");
    bundle
}

pub fn policy_fixture() -> RunBundle {
    let mut bundle = fixture();
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "Editable Rules".into(),
        description: "Frozen rules policy fixture".into(),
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
    let reference = PolicyRevisionRef {
        policy_id: PolicyId::new("policy-editable-rules").expect("policy ID"),
        revision_id: PolicyRevisionId::new("policy-editable-rules-r1").expect("revision ID"),
        definition_digest: ContentHash::of_value(&definition).expect("definition digest"),
    };
    bundle.plan.spec.schema_version = "2.0".into();
    bundle.plan.spec.policy_selections = vec![reference.clone()];
    bundle.plan.policy_revisions = vec![FrozenPolicyRevision {
        reference: reference.clone(),
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    }];
    bundle.plan.admissions[0].strategy = StrategyKind::Other;
    bundle.plan.admissions[0].policy_ref = Some(reference.clone());
    bundle.models[0].strategy = StrategyBinding::Policy {
        reference: reference.clone(),
        family: StrategyKind::Other,
    };
    for signal in &mut bundle.models[0].signals {
        signal.strategy = StrategyKind::Other;
        signal.policy_ref = Some(reference.clone());
        signal.policy_trace = Some(PolicyTrace {
            condition_trace: None,
            source_provenance: None,
            matched_rule_id: Some("always_long".into()),
            state_before: Vec::new(),
            state_after: Vec::new(),
        });
    }
    refresh_bundle_hashes(&mut bundle);
    bundle
}

pub fn multi_market_fixture() -> RunBundle {
    let mut bundle = fixture();
    let eth_market = MarketId::parse_upbit("KRW-ETH").expect("test market");
    let eth_model_id = ModelId::new("model-eth-bh").expect("test ID");
    let eth_episode_id = EpisodeId::new("episode-eth-roundtrip").expect("test ID");
    let eth_buy_signal = SignalId::new("signal-eth-buy").expect("test ID");
    let eth_sell_signal = SignalId::new("signal-eth-sell").expect("test ID");
    let eth_buy_order = OrderId::new("order-eth-buy").expect("test ID");
    let eth_sell_order = OrderId::new("order-eth-sell").expect("test ID");
    let eth_buy_fill = FillId::new("fill-eth-buy").expect("test ID");
    let eth_sell_fill = FillId::new("fill-eth-sell").expect("test ID");
    let eth_raw = fixture_raw_object("fixture-eth-raw");

    let mut eth_model = bundle.models[0].clone();
    eth_model.model_id = eth_model_id.clone();
    eth_model.market = eth_market.clone();
    eth_model.last_event_seq = 32;
    for context in eth_model
        .signals
        .iter_mut()
        .map(|record| &mut record.context)
        .chain(
            eth_model
                .order_events
                .iter_mut()
                .map(|record| &mut record.context),
        )
        .chain(
            eth_model
                .orders
                .iter_mut()
                .map(|record| &mut record.context),
        )
        .chain(eth_model.fills.iter_mut().map(|record| &mut record.context))
        .chain(
            eth_model
                .account_marks
                .iter_mut()
                .map(|record| &mut record.context),
        )
    {
        context.model_id = eth_model_id.clone();
        context.market = eth_market.clone();
        context.event_seq += 16;
    }
    eth_model.signals[0].signal_id = eth_buy_signal.clone();
    eth_model.signals[1].signal_id = eth_sell_signal.clone();
    let mut observation_ids = BTreeMap::new();
    let eth_observations: Vec<_> = bundle.datasets[0]
        .observations
        .iter()
        .cloned()
        .map(|mut observation| {
            let original = observation.id.as_str().to_owned();
            observation.candle.market = eth_market.code().clone();
            observation.content_digest =
                backcraft_contracts::observation_digest(&observation.candle)
                    .expect("ETH observation digest");
            observation.id = ObservationId::from_seed(observation.content_digest.as_str());
            observation.raw_object_ids = vec![eth_raw.id.clone()];
            observation_ids.insert(original, observation.id.clone());
            observation
        })
        .collect();
    for signal in &mut eth_model.signals {
        signal.source_bar_ids = signal
            .source_bar_ids
            .iter()
            .map(|id| observation_ids[id.as_str()].clone())
            .collect();
    }
    for order in eth_model
        .orders
        .iter_mut()
        .chain(eth_model.order_events.iter_mut())
    {
        let buy = order.side == Side::Buy;
        order.order_id = if buy {
            eth_buy_order.clone()
        } else {
            eth_sell_order.clone()
        };
        order.parent_signal_id = if buy {
            eth_buy_signal.clone()
        } else {
            eth_sell_signal.clone()
        };
        order.episode_id = Some(eth_episode_id.clone());
    }
    for fill in &mut eth_model.fills {
        let buy = fill.side == Side::Buy;
        fill.fill_id = if buy {
            eth_buy_fill.clone()
        } else {
            eth_sell_fill.clone()
        };
        fill.order_id = if buy {
            eth_buy_order.clone()
        } else {
            eth_sell_order.clone()
        };
        fill.episode_id = eth_episode_id.clone();
        fill.source_bar_id = observation_ids[fill.source_bar_id.as_str()].clone();
        fill.liquidity_source_bar_id =
            observation_ids[fill.liquidity_source_bar_id.as_str()].clone();
        fill.accounting_mark_seq += 16;
    }
    for mark in &mut eth_model.account_marks {
        mark.source_bar_id = observation_ids[mark.source_bar_id.as_str()].clone();
    }
    let episode = &mut eth_model.episodes[0];
    episode.episode_id = eth_episode_id;
    episode.model_id = eth_model_id.clone();
    episode.market = eth_market.clone();
    episode.fill_ids = vec![eth_buy_fill, eth_sell_fill];
    episode.order_ids = vec![eth_buy_order, eth_sell_order];

    bundle.datasets[0].observations.extend(eth_observations);
    bundle.datasets[0].manifest.raw_objects.push(eth_raw);
    bundle.datasets[0]
        .manifest
        .request
        .markets
        .push(eth_market.clone());
    bundle.datasets[0].manifest.row_count = 12;
    let dataset_digests = backcraft_contracts::dataset_digests(&bundle.datasets[0])
        .expect("multi-market dataset digests");
    let dataset_id = backcraft_contracts::dataset_id(&dataset_digests);
    bundle.datasets[0].manifest.id = dataset_id.clone();
    bundle.datasets[0].manifest.semantic_digest = dataset_digests.semantic.clone();
    bundle.datasets[0].manifest.provenance_digest = dataset_digests.provenance;
    bundle.plan.spec.markets.push(eth_market.clone());
    bundle.plan.spec.dataset_ids[0] = dataset_id.clone();
    let policy_ref = bundle.plan.policy_revisions[0].reference.clone();
    bundle.plan.admissions.push(ModelAdmission {
        model_id: eth_model_id,
        market: eth_market,
        strategy: StrategyKind::Other,
        policy_ref: Some(policy_ref),
        status: AdmissionStatus::Eligible,
        reasons: Vec::new(),
    });
    bundle.plan.estimated_events = 32;
    bundle.plan.config_digest =
        experiment_config_digest(&bundle.plan.spec, &bundle.plan.policy_revisions)
            .expect("config digest");
    bundle.plan.dataset_digests[0] = (dataset_id, dataset_digests.semantic);
    bundle.models.push(eth_model);
    bundle.plan.input_digest = super::verify::input_digest(&bundle).expect("input digest");
    bundle.semantic_digest = semantic_digest(&bundle).expect("semantic digest");
    bundle
}

pub fn refresh_bundle_hashes(bundle: &mut RunBundle) {
    bundle.plan.config_digest =
        experiment_config_digest(&bundle.plan.spec, &bundle.plan.policy_revisions)
            .expect("config digest");
    bundle.plan.input_digest = super::verify::input_digest(bundle).expect("input digest");
    bundle.semantic_digest = semantic_digest(bundle).expect("semantic digest");
}

pub fn candle_observation(
    market: &MarketId,
    open_time: &str,
    close_time: &str,
    open: &str,
    close: &str,
    volume: &str,
    raw_object_id: &RawObjectId,
) -> CandleObservation {
    let candle = CandleRecord {
        market: market.code().clone(),
        interval: CandleInterval::H1,
        open_time_utc: ts(open_time),
        close_time_utc: ts(close_time),
        open: price(open),
        high: price("111"),
        low: price("98"),
        close: price(close),
        volume: qty(volume),
        quote_turnover: quote("100000"),
        completed: true,
    };
    let content_digest =
        backcraft_contracts::observation_digest(&candle).expect("canonical observation digest");
    CandleObservation {
        id: ObservationId::from_seed(content_digest.as_str()),
        content_digest,
        candle,
        raw_object_ids: vec![raw_object_id.clone()],
        constituent_ids: Vec::new(),
    }
}

pub fn fixture_raw_object(seed: &str) -> RawObjectRef {
    RawObjectRef {
        id: RawObjectId::from_seed(seed),
        relative_path: format!("raw/{seed}"),
        source_url: format!("https://example.invalid/{seed}"),
        fetched_at: ts("2024-01-01T06:00:00Z"),
        persisted_at: ts("2024-01-01T06:00:00Z"),
        http_status: 200,
        remaining_req: None,
        raw_sha256: ContentHash::of_bytes(seed.as_bytes()),
        compressed_sha256: ContentHash::of_bytes(format!("gzip-{seed}").as_bytes()),
        raw_bytes: 1,
        compressed_bytes: 1,
        origin: MarketDataOrigin::SyntheticTestOnly,
        transport: None,
    }
}

pub fn ts(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("test timestamp")
}
pub fn dec(value: &str) -> Decimal {
    Decimal::from_str_exact(value).expect("test decimal")
}
pub fn price(value: &str) -> PriceKrw {
    PriceKrw::new(dec(value)).expect("test price")
}
pub fn quote(value: &str) -> QuoteAmount {
    QuoteAmount::new(dec(value)).expect("test quote")
}
pub fn qty(value: &str) -> AssetQuantity {
    AssetQuantity::new(dec(value)).expect("test quantity")
}
pub fn weight(value: &str) -> Weight {
    Weight::new(dec(value)).expect("test weight")
}
pub fn weight_ratio(numerator: &str, denominator: &str) -> Weight {
    Weight::new(dec(numerator) / dec(denominator)).expect("test weight ratio")
}
pub fn bps(value: &str) -> BasisPoints {
    BasisPoints::new(dec(value)).expect("test bps")
}
pub fn signed(value: &str) -> SignedAmount {
    SignedAmount::new(dec(value)).expect("test signed amount")
}
