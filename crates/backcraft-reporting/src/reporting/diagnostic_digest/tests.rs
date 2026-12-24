use super::math::usize_u64;
use super::*;
use backcraft_contracts::{
    AccountState, AssetQuantity, BasisPoints, CandleInterval, CostPolicy, EpisodeRecord,
    EpisodeStatus, EventContext, ExecutionPolicy, ExperimentSpec, FillId, FillRecord, FillTiming,
    INDICATOR_VERSION, IndicatorSnapshot, JobId, MarkKind, MarketDataOrigin, MarketRuleSnapshot,
    ModelAdmission, NullReason, ObservationId, OrderId, OrderRecord, OrderStatus, PlanId, PolicyId,
    PolicyRevisionId, PolicyRevisionRef, PositionState, PriceKrw, ReasonCode, ReportClock,
    ResolvedPlan, RuleProvenance, RuleSnapshotId, RunManifest, Side, SignalId, SignalOutcome,
    SignalRecord, SimulatedOrderType, StrategyBinding, StrategyKind, TerminalPolicy, TickBand,
    UtcRange, UtcTimestamp, Weight,
};
use rust_decimal::Decimal;

fn test_policy_ref() -> PolicyRevisionRef {
    PolicyRevisionRef {
        policy_id: PolicyId::new("policy-diag").expect("policy id"),
        revision_id: PolicyRevisionId::new("rev-diag").expect("rev id"),
        definition_digest: ContentHash::of_bytes(b"diag-policy"),
    }
}

fn dec(value: &str) -> Result<Decimal, LabError> {
    value
        .parse::<Decimal>()
        .map_err(|err| LabError::ContractParse(err.to_string()))
}

fn quote(value: &str) -> Result<QuoteAmount, LabError> {
    QuoteAmount::new(dec(value)?)
}

fn signed(value: &str) -> Result<SignedAmount, LabError> {
    SignedAmount::new(dec(value)?)
}

fn qty(value: &str) -> Result<AssetQuantity, LabError> {
    AssetQuantity::new(dec(value)?)
}

fn price(value: &str) -> Result<PriceKrw, LabError> {
    PriceKrw::new(dec(value)?)
}

fn bps(value: &str) -> Result<BasisPoints, LabError> {
    BasisPoints::new(dec(value)?)
}

fn weight(value: &str) -> Result<Weight, LabError> {
    Weight::new(dec(value)?)
}

fn ts(value: &str) -> Result<UtcTimestamp, LabError> {
    UtcTimestamp::parse_rfc3339(value)
}

struct TestScope {
    run_id: RunId,
    model_id: ModelId,
    market: MarketId,
}

impl TestScope {
    fn new(model: &str) -> Result<Self, LabError> {
        Ok(Self {
            run_id: RunId::new("run-diag-001")?,
            model_id: ModelId::new(model)?,
            market: MarketId::parse_upbit("KRW-BTC")?,
        })
    }

    fn context(&self, event_seq: u64, at: &str) -> Result<EventContext, LabError> {
        Ok(EventContext {
            run_id: self.run_id.clone(),
            model_id: self.model_id.clone(),
            market: self.market.clone(),
            event_seq,
            accounting_event_time: ts(at)?,
        })
    }

    fn empty_ledger(&self) -> ModelLedger {
        ModelLedger {
            model_id: self.model_id.clone(),
            market: self.market.clone(),
            strategy: StrategyBinding::Policy {
                reference: test_policy_ref(),
                family: StrategyKind::Other,
            },
            status: ModelStatus::Completed,
            status_reason: None,
            signals: Vec::new(),
            orders: Vec::new(),
            order_events: Vec::new(),
            fills: Vec::new(),
            episodes: Vec::new(),
            account_marks: Vec::new(),
            last_event_seq: 0,
        }
    }
}

fn make_mark(
    scope: &TestScope,
    event_seq: u64,
    at: &str,
    equity_str: &str,
) -> Result<AccountMark, LabError> {
    let eq = quote(equity_str)?;
    Ok(AccountMark {
        context: scope.context(event_seq, at)?,
        kind: MarkKind::ExecutionClose,
        state: AccountState {
            cash_total: eq,
            cash_free: eq,
            cash_reserved: quote("0")?,
            qty: qty("0")?,
            price_basis: quote("0")?,
            gross_realized: signed("0")?,
            cumulative_fees: quote("0")?,
        },
        mark_price: price("100")?,
        source_bar_id: ObservationId::from_seed(&format!("bar-{event_seq}")),
        position_value: quote("0")?,
        gross_unrealized: signed("0")?,
        equity: eq,
        target_weight: weight("0")?,
        actual_weight: weight("0")?,
        peak_equity: eq,
        drawdown: weight("0")?,
    })
}

fn make_signal(
    scope: &TestScope,
    event_seq: u64,
    id: &str,
    at: &str,
    intended_side: Option<Side>,
    outcome: SignalOutcome,
) -> Result<SignalRecord, LabError> {
    let when = ts(at)?;
    Ok(SignalRecord {
        context: scope.context(event_seq, at)?,
        signal_id: SignalId::new(id)?,
        strategy: StrategyKind::Other,
        strategy_version: "bh-v1".into(),
        policy_ref: Some(test_policy_ref()),
        policy_trace: None,
        decision_trace: None,
        actual_weight_at_decision: None,
        source_bar_ids: vec![ObservationId::from_seed(id)],
        signal_time: when,
        decision_available_at: when,
        valid_until: when,
        state_before: PositionState::Cash,
        state_after: PositionState::Long,
        raw_target_weight: weight("1")?,
        constrained_target_weight: weight("1")?,
        intended_side,
        reasons: vec![ReasonCode::BandEntry],
        indicators: IndicatorSnapshot {
            version: INDICATOR_VERSION.into(),
            ema: None,
            bar_sigma: None,
            annual_vol: None,
            rsi: None,
            entry_high: None,
            exit_low: None,
            completed_bars_seen: 1,
            policy_values: Vec::new(),
        },
        outcome,
    })
}

struct OrderSpec<'a> {
    seq: u64,
    order_id: &'a str,
    signal_id: &'a str,
    at: &'a str,
    filled_qty: &'a str,
    status: OrderStatus,
    reason: ReasonCode,
}

fn make_order(scope: &TestScope, order: &OrderSpec<'_>) -> Result<OrderRecord, LabError> {
    let when = ts(order.at)?;
    Ok(OrderRecord {
        context: scope.context(order.seq, order.at)?,
        order_id: OrderId::new(order.order_id)?,
        parent_signal_id: SignalId::new(order.signal_id)?,
        episode_id: None,
        side: Side::Buy,
        order_type: SimulatedOrderType::Market,
        requested_price: None,
        requested_qty: qty("10")?,
        created_at: when,
        effective_at: when,
        expires_at: when,
        rule_snapshot_id: RuleSnapshotId::new("rule-diag")?,
        policy_version: "next-open-v1".into(),
        reserved_cash: quote("0")?,
        cumulative_filled_qty: qty(order.filled_qty)?,
        status: order.status,
        reason: order.reason,
        order_origin: "SIMULATED".into(),
    })
}

struct FillSpec<'a> {
    seq: u64,
    fill_id: &'a str,
    order_id: &'a str,
    episode_id: &'a str,
    side: Side,
    fill_price: &'a str,
    fill_qty: &'a str,
    fee_krw: &'a str,
    price_cost_per_unit: &'a str,
    artificial_terminal_exit: bool,
}

fn make_fill(scope: &TestScope, fill: &FillSpec<'_>) -> Result<FillRecord, LabError> {
    let when = ts("2025-01-01T02:00:00Z")?;
    let p = price(fill.fill_price)?;
    let q = qty(fill.fill_qty)?;
    let notional = QuoteAmount::new(p.get() * q.get())?;
    Ok(FillRecord {
        context: scope.context(fill.seq, "2025-01-01T02:00:00Z")?,
        fill_id: FillId::new(fill.fill_id)?,
        order_id: OrderId::new(fill.order_id)?,
        episode_id: backcraft_contracts::EpisodeId::new(fill.episode_id)?,
        side: fill.side,
        price: p,
        qty: q,
        notional,
        fee: quote(fill.fee_krw)?,
        fee_bps: bps("10")?,
        fee_currency: "KRW".into(),
        timing: FillTiming::Exact { at: when },
        source_bar_id: ObservationId::from_seed("exec-bar"),
        liquidity_source_bar_id: ObservationId::from_seed("liq-bar"),
        liquidity_source_close_time: when,
        decision_reference: p,
        bar_open_proxy: p,
        arrival_mid: None,
        arrival_mid_null_reason: "DATA_NOT_CAPTURED".into(),
        adverse_slippage_bps: signed("0")?,
        price_cost_attribution: signed(fill.price_cost_per_unit)?,
        liquidity_role_assumption: "TAKER_SCENARIO".into(),
        execution_origin: "SIMULATED_ONLY".into(),
        fill_observed: false,
        model_version: "execution-v1".into(),
        artificial_terminal_exit: fill.artificial_terminal_exit,
        cost_provenance: None,
        accounting_mark_seq: fill.seq + 1,
    })
}

struct EpisodeSpec<'a> {
    episode_id: &'a str,
    fill_ids: &'a [&'a str],
    realized_price_pnl: &'a str,
    fees: &'a str,
    net_realized: &'a str,
    start_equity: &'a str,
    adverse_excursion: &'a str,
    favorable_excursion: &'a str,
    exit_reason: Option<ReasonCode>,
}

fn make_episode(scope: &TestScope, spec: &EpisodeSpec<'_>) -> Result<EpisodeRecord, LabError> {
    let fills = spec
        .fill_ids
        .iter()
        .map(|id| FillId::new(*id))
        .collect::<Result<Vec<_>, _>>()?;
    let start_eq = quote(spec.start_equity)?;
    let adverse = signed(spec.adverse_excursion)?;
    let favorable = signed(spec.favorable_excursion)?;
    Ok(EpisodeRecord {
        episode_id: backcraft_contracts::EpisodeId::new(spec.episode_id)?,
        run_id: scope.run_id.clone(),
        model_id: scope.model_id.clone(),
        market: scope.market.clone(),
        status: EpisodeStatus::Closed,
        opened_at: ts("2025-01-01T01:00:00Z")?,
        closed_at: Some(ts("2025-01-01T02:00:00Z")?),
        fill_ids: fills,
        order_ids: Vec::new(),
        buy_vwap: price("100")?,
        sell_vwap: Some(price("108")?),
        max_qty: qty("10")?,
        time_weighted_avg_qty: qty("10")?,
        holding_seconds: 3600,
        realized_price_pnl: signed(spec.realized_price_pnl)?,
        fees: quote(spec.fees)?,
        net_realized: signed(spec.net_realized)?,
        residual_basis: quote("0")?,
        residual_qty: qty("0")?,
        marked_unrealized: signed("0")?,
        exit_reason: spec.exit_reason,
        start_equity: start_eq,
        mae_amount: adverse,
        mfe_amount: favorable,
        mae_pct_of_start_equity: SignedAmount::new(adverse.get() / start_eq.get())?,
        mfe_pct_of_start_equity: SignedAmount::new(favorable.get() / start_eq.get())?,
        time_to_mae_seconds: 600,
        time_to_mfe_seconds: 1800,
        sampling_definition: "test".into(),
        exit_peak_giveback: quote("0")?,
    })
}

fn make_spec(market: &MarketId) -> Result<ExperimentSpec, LabError> {
    let range = UtcRange::new(ts("2025-01-01T00:00:00Z")?, ts("2025-01-02T00:00:00Z")?)?;
    Ok(ExperimentSpec {
        schema_version: "2.0".into(),
        dataset_ids: vec![backcraft_contracts::DatasetId::from_seed("diag-ds")],
        markets: vec![market.clone()],
        range,
        policy_selections: vec![test_policy_ref()],
        causal_execution: None,
        capital_mode: None,
        decision_interval: CandleInterval::H1,
        execution_resolution: CandleInterval::H1,
        latency_ms: 0,
        initial_cash: quote("10000")?,
        costs: CostPolicy {
            buy_fee_bps: bps("10")?,
            sell_fee_bps: bps("10")?,
            maker_fee_bps: bps("5")?,
            half_spread_bps: bps("0")?,
            slippage_bps: bps("0")?,
            impact_bps: bps("0")?,
            assumption_label: "diag-test".into(),
            dynamic: None,
        },
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: weight("1")?,
        },
        protection: None,
        market_rules: MarketRuleSnapshot {
            id: RuleSnapshotId::new("rule-diag")?,
            provenance: RuleProvenance::ExplicitScenario,
            valid_range: range,
            observed_at: ts("2025-01-01T00:00:00Z")?,
            source_refs: vec!["synthetic://diag".into()],
            assumption_label: "diag-test".into(),
            min_notional: quote("1")?,
            quantity_step: qty("0.01")?,
            ticks: vec![TickBand {
                lower_bound: quote("0")?,
                tick: price("1")?,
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
        seed: 42,
    })
}

fn make_bundle(models: Vec<ModelLedger>, eligible_count: usize) -> Result<RunBundle, LabError> {
    let run_id = RunId::new("run-diag-001")?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let spec = make_spec(&market)?;
    let digest = ContentHash::of_bytes(b"diag-fixture");
    let admissions = (0..eligible_count)
        .map(|idx| {
            Ok(ModelAdmission {
                model_id: ModelId::new(format!("model-{idx}"))?,
                market: market.clone(),
                strategy: StrategyKind::Other,
                policy_ref: Some(test_policy_ref()),
                status: AdmissionStatus::Eligible,
                reasons: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;

    Ok(RunBundle {
        manifest: RunManifest {
            schema_version: "1.0".into(),
            run_id,
            job_id: JobId::new("job-diag")?,
            attempt_id: backcraft_contracts::AttemptId::new("attempt-diag")?,
            created_at: ts("2025-01-02T00:00:00Z")?,
            code_revision: None,
            source_digest: digest.clone(),
            lockfile_digest: digest.clone(),
            toolchain: "1.98.0".into(),
            engine_version: "engine-v2".into(),
            indicator_version: INDICATOR_VERSION.into(),
            rounding_version: "rounding-v2".into(),
            mode: "BACKTEST".into(),
            historical_availability_model: "STRICT_PIT".into(),
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            origin: MarketDataOrigin::SyntheticTestOnly,
            numeric_tolerance: "0.00000001".into(),
            metric_tolerance: 1e-9,
            start_policy: "CASH".into(),
            account_mode: "INDEPENDENT_MODELS".into(),
            assumptions: Vec::new(),
        },
        plan: ResolvedPlan {
            id: PlanId::new("plan-diag")?,
            spec,
            config_digest: digest.clone(),
            input_digest: digest.clone(),
            dataset_digests: Vec::new(),
            admissions,
            policy_revisions: Vec::new(),
            warnings: Vec::new(),
            estimated_events: 100,
        },
        datasets: Vec::new(),
        models,
        semantic_digest: digest,
    })
}

#[test]
fn exact_decimal_cost_leakage_reconciliation() -> Result<(), LabError> {
    let scope = TestScope::new("model-0")?;
    // Hand-computed exact decimals:
    // Buy: qty=12.5, price_cost_attribution=3.20 -> embedded=40.00 KRW, fee=1.25 KRW
    // Sell: qty=12.5, price_cost_attribution=4.80 -> embedded=60.00 KRW, fee=1.75 KRW
    // Total embedded=100.00, fees=3.00, cost_drag=103.00, gross=200.00, net=197.00
    // Pre-cost gross=300.00 -> ratio=103/300, shadow_return=300/10000=0.03
    let mut ledger = scope.empty_ledger();
    ledger.fills = vec![
        make_fill(
            &scope,
            &FillSpec {
                seq: 2,
                fill_id: "fill-b",
                order_id: "ord-b",
                episode_id: "ep-1",
                side: Side::Buy,
                fill_price: "100",
                fill_qty: "12.5",
                fee_krw: "1.25",
                price_cost_per_unit: "3.20",
                artificial_terminal_exit: false,
            },
        )?,
        make_fill(
            &scope,
            &FillSpec {
                seq: 4,
                fill_id: "fill-s",
                order_id: "ord-s",
                episode_id: "ep-1",
                side: Side::Sell,
                fill_price: "116",
                fill_qty: "12.5",
                fee_krw: "1.75",
                price_cost_per_unit: "4.80",
                artificial_terminal_exit: false,
            },
        )?,
    ];
    ledger.episodes = vec![make_episode(
        &scope,
        &EpisodeSpec {
            episode_id: "ep-1",
            fill_ids: &["fill-b", "fill-s"],
            realized_price_pnl: "200",
            fees: "3.00",
            net_realized: "197.00",
            start_equity: "10000",
            adverse_excursion: "-25",
            favorable_excursion: "250",
            exit_reason: Some(ReasonCode::MarketFilled),
        },
    )?];
    ledger.account_marks = vec![
        make_mark(&scope, 1, "2025-01-01T00:00:00Z", "10000")?,
        make_mark(&scope, 5, "2025-01-01T02:00:00Z", "10197")?,
    ];
    let bundle = make_bundle(vec![ledger], 1)?;

    let digest = build_run_diagnostic_digest(&bundle, Some(&scope.model_id), None)?;
    assert_eq!(digest.schema_version, DIAGNOSTIC_DIGEST_SCHEMA_VERSION);
    assert_eq!(digest.effective_trial_count, 1);

    let cost = &digest.models[0].cost_leakage;
    assert_eq!(cost.gross_price_pnl.get(), dec("200")?);
    assert_eq!(cost.explicit_fees.get(), dec("3.00")?);
    assert_eq!(cost.net_pnl.get(), dec("197.00")?);
    assert_eq!(cost.embedded_price_cost_krw.get(), dec("100.00")?);
    assert_eq!(cost.total_cost_drag_krw.get(), dec("103.00")?);
    let ratio = cost
        .cost_to_positive_gross_ratio
        .value
        .ok_or_else(|| LabError::Internal("expected ratio".into()))?;
    assert!((ratio - (103.0 / 300.0)).abs() < 1e-12);
    let shadow = cost
        .zero_cost_shadow_return
        .value
        .ok_or_else(|| LabError::Internal("expected shadow return".into()))?;
    assert!((shadow - 0.03).abs() < 1e-12);

    let encoded = serde_json::to_string(&digest)?;
    let decoded: RunDiagnosticDigest = serde_json::from_str(&encoded)?;
    assert_eq!(decoded.models[0].cost_leakage.net_pnl, cost.net_pnl);
    Ok(())
}

fn exit_efficiency_ledger(scope: &TestScope) -> Result<ModelLedger, LabError> {
    let mut ledger = scope.empty_ledger();
    // ep-1: giveback (mfe=100 > fees=5 && net=-20 < 0), capture=-0.20, mae=-50 bps
    // ep-2: winner (mfe=200, net=120), capture=+0.60, mae=-10 bps
    // ep-3: artificial terminal exit -> excluded from strategy exit efficiency
    ledger.fills = [
        (1, "f1", "o1", "ep-1", "98", "5", false),
        (2, "f2", "o2", "ep-2", "112", "5", false),
        (3, "f3", "o3", "ep-3", "99", "2", true),
    ]
    .iter()
    .map(
        |&(seq, fill_id, order_id, episode_id, fill_price, fee_krw, artificial)| {
            make_fill(
                scope,
                &FillSpec {
                    seq,
                    fill_id,
                    order_id,
                    episode_id,
                    side: Side::Sell,
                    fill_price,
                    fill_qty: "10",
                    fee_krw,
                    price_cost_per_unit: "0",
                    artificial_terminal_exit: artificial,
                },
            )
        },
    )
    .collect::<Result<Vec<_>, _>>()?;
    ledger.episodes = [
        (
            "ep-1",
            "f1",
            "-15",
            "5",
            "-20",
            "-50",
            "100",
            ReasonCode::MarketFilled,
        ),
        (
            "ep-2",
            "f2",
            "125",
            "5",
            "120",
            "-10",
            "200",
            ReasonCode::MarketFilled,
        ),
        (
            "ep-3",
            "f3",
            "-8",
            "2",
            "-10",
            "-300",
            "50",
            ReasonCode::ArtificialTerminalExit,
        ),
    ]
    .iter()
    .map(|&(ep, fid, gross, fees, net, adv, fav, reason)| {
        make_episode(
            scope,
            &EpisodeSpec {
                episode_id: ep,
                fill_ids: &[fid],
                realized_price_pnl: gross,
                fees,
                net_realized: net,
                start_equity: "10000",
                adverse_excursion: adv,
                favorable_excursion: fav,
                exit_reason: Some(reason),
            },
        )
    })
    .collect::<Result<Vec<_>, _>>()?;
    Ok(ledger)
}

#[test]
fn profit_giveback_and_artificial_exit_exclusion() -> Result<(), LabError> {
    let scope = TestScope::new("model-0")?;
    let bundle = make_bundle(vec![exit_efficiency_ledger(&scope)?], 1)?;
    let digest = build_run_diagnostic_digest(&bundle, None, None)?;
    let model = &digest.models[0];

    assert_eq!(model.exit_efficiency.closed_strategy_episodes, 2);
    assert_eq!(model.exit_efficiency.artificial_terminal_exits, 1);
    assert_eq!(model.exit_efficiency.profit_giveback_episodes, 1);
    let giveback_ratio = model
        .exit_efficiency
        .profit_giveback_ratio
        .value
        .ok_or_else(|| LabError::Internal("expected giveback ratio".into()))?;
    assert!((giveback_ratio - 0.5).abs() < 1e-12);
    let med_capture = model
        .exit_efficiency
        .median_mfe_capture_ratio
        .value
        .ok_or_else(|| LabError::Internal("expected median capture".into()))?;
    assert!((med_capture - 0.20).abs() < 1e-12);
    let med_mae = model
        .exit_efficiency
        .median_mae_to_initial_equity_bps
        .value
        .ok_or_else(|| LabError::Internal("expected median mae".into()))?;
    assert!((med_mae - (-30.0)).abs() < 1e-12);
    assert!(
        model
            .findings
            .iter()
            .any(|f| f.code == DiagnosticFindingCode::HighProfitGiveback
                && f.severity == DiagnosticSeverity::Critical)
    );
    Ok(())
}

fn funnel_signals(scope: &TestScope) -> Result<Vec<SignalRecord>, LabError> {
    [
        (
            10,
            "s1",
            "2025-01-01T01:00:00Z",
            None,
            SignalOutcome::NoAction,
        ),
        (
            11,
            "s2",
            "2025-01-01T02:00:00Z",
            Some(Side::Buy),
            SignalOutcome::Executed,
        ),
        (
            12,
            "s3",
            "2025-01-01T03:00:00Z",
            Some(Side::Buy),
            SignalOutcome::OrderUnfilled,
        ),
        (
            13,
            "s4",
            "2025-01-01T04:00:00Z",
            Some(Side::Buy),
            SignalOutcome::OrderUnfilled,
        ),
        (
            14,
            "s5",
            "2025-01-01T05:00:00Z",
            Some(Side::Buy),
            SignalOutcome::CapitalBlocked,
        ),
    ]
    .iter()
    .map(|&(seq, id, at, side, outcome)| make_signal(scope, seq, id, at, side, outcome))
    .collect()
}

fn funnel_orders(scope: &TestScope) -> Result<Vec<OrderRecord>, LabError> {
    [
        (
            20,
            "o1",
            "s2",
            "2025-01-01T02:00:00Z",
            "10",
            OrderStatus::Filled,
            ReasonCode::MarketFilled,
        ),
        (
            21,
            "o2",
            "s3",
            "2025-01-01T03:00:00Z",
            "0",
            OrderStatus::Expired,
            ReasonCode::PassiveNotPenetrated,
        ),
        (
            22,
            "o3",
            "s4",
            "2025-01-01T04:00:00Z",
            "0",
            OrderStatus::Cancelled,
            ReasonCode::WouldTakeOrUnknown,
        ),
        (
            23,
            "o4",
            "s5",
            "2025-01-01T05:00:00Z",
            "0",
            OrderStatus::Rejected,
            ReasonCode::CapitalBlocked,
        ),
        (
            24,
            "o5",
            "s5",
            "2025-01-01T05:00:00Z",
            "0",
            OrderStatus::Rejected,
            ReasonCode::VolumeCap,
        ),
    ]
    .iter()
    .map(
        |&(seq, order_id, signal_id, at, filled_qty, status, reason)| {
            make_order(
                scope,
                &OrderSpec {
                    seq,
                    order_id,
                    signal_id,
                    at,
                    filled_qty,
                    status,
                    reason,
                },
            )
        },
    )
    .collect()
}

#[test]
fn execution_funnel_counts_and_conversion_ratio() -> Result<(), LabError> {
    let scope = TestScope::new("model-0")?;
    let mut ledger = scope.empty_ledger();
    ledger.signals = funnel_signals(&scope)?;
    ledger.orders = funnel_orders(&scope)?;

    let bundle = make_bundle(vec![ledger], 1)?;
    let digest = build_run_diagnostic_digest(&bundle, None, None)?;
    let funnel = &digest.models[0].execution_funnel;

    assert_eq!(funnel.total_signals, 5);
    assert_eq!(funnel.actionable_signals, 4);
    assert_eq!(funnel.filled_orders, 1);
    assert_eq!(funnel.volume_capped_orders, 1);
    assert_eq!(funnel.passive_unpenetrated_orders, 1);
    assert_eq!(funnel.passive_would_take_orders, 1);
    assert_eq!(funnel.blocked_orders, 1);
    assert_eq!(funnel.cancelled_or_expired_orders, 2);
    let conversion = funnel
        .fill_conversion_ratio
        .value
        .ok_or_else(|| LabError::Internal("expected conversion ratio".into()))?;
    assert!((conversion - 0.25).abs() < 1e-12);
    Ok(())
}

#[test]
fn psr_dsr_monotonicity_across_trial_counts() -> Result<(), LabError> {
    let scope = TestScope::new("model-0")?;
    let equities = [
        ("2025-01-01T00:00:00Z", "10000"),
        ("2025-01-01T01:00:00Z", "10120"),
        ("2025-01-01T02:00:00Z", "10090"),
        ("2025-01-01T03:00:00Z", "10250"),
        ("2025-01-01T04:00:00Z", "10310"),
        ("2025-01-01T05:00:00Z", "10290"),
        ("2025-01-01T06:00:00Z", "10460"),
        ("2025-01-01T07:00:00Z", "10520"),
        ("2025-01-01T08:00:00Z", "10480"),
        ("2025-01-01T09:00:00Z", "10650"),
        ("2025-01-01T10:00:00Z", "10720"),
    ];
    let mut ledger = scope.empty_ledger();
    ledger.account_marks = equities
        .iter()
        .enumerate()
        .map(|(idx, (at, eq))| make_mark(&scope, usize_u64(idx + 1), at, eq))
        .collect::<Result<Vec<_>, _>>()?;
    let bundle = make_bundle(vec![ledger], 1)?;

    let g1 = &build_run_diagnostic_digest(&bundle, None, Some(1))?.models[0].overfitting_guard;
    let g4 = &build_run_diagnostic_digest(&bundle, None, Some(4))?.models[0].overfitting_guard;
    let g32 = &build_run_diagnostic_digest(&bundle, None, Some(32))?.models[0].overfitting_guard;

    assert_eq!(g1.return_sample_count, 10);
    let psr1 = g1
        .psr
        .value
        .ok_or_else(|| LabError::Internal("expected psr".into()))?;
    let dsr1 = g1
        .dsr
        .value
        .ok_or_else(|| LabError::Internal("expected dsr1".into()))?;
    let dsr4 = g4
        .dsr
        .value
        .ok_or_else(|| LabError::Internal("expected dsr4".into()))?;
    let dsr32 = g32
        .dsr
        .value
        .ok_or_else(|| LabError::Internal("expected dsr32".into()))?;

    assert!((psr1 - dsr1).abs() < 1e-12);
    assert!(dsr1 > dsr4, "expected dsr(1)={dsr1} > dsr(4)={dsr4}");
    assert!(dsr4 > dsr32, "expected dsr(4)={dsr4} > dsr(32)={dsr32}");
    assert!(
        g32.expected_max_null_sharpe.value.unwrap_or(0.0)
            > g4.expected_max_null_sharpe.value.unwrap_or(0.0)
    );
    Ok(())
}

#[test]
fn fail_closed_insufficient_sample_flat_cash_and_unknown_model_filter() -> Result<(), LabError> {
    let short_scope = TestScope::new("model-short")?;
    let flat_scope = TestScope::new("model-flat")?;

    let mut short_ledger = short_scope.empty_ledger();
    short_ledger.account_marks = [
        ("2025-01-01T00:00:00Z", "10000"),
        ("2025-01-01T01:00:00Z", "10100"),
        ("2025-01-01T02:00:00Z", "10200"),
        ("2025-01-01T03:00:00Z", "10150"),
    ]
    .iter()
    .enumerate()
    .map(|(idx, (at, eq))| make_mark(&short_scope, usize_u64(idx + 1), at, eq))
    .collect::<Result<Vec<_>, _>>()?;

    let mut flat_ledger = flat_scope.empty_ledger();
    flat_ledger.account_marks = (0..7)
        .map(|idx| {
            make_mark(
                &flat_scope,
                usize_u64(idx + 1),
                &format!("2025-01-01T0{idx}:00:00Z"),
                "10000",
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    let bundle = make_bundle(vec![short_ledger, flat_ledger], 2)?;
    let digest = build_run_diagnostic_digest(&bundle, None, None)?;
    assert_eq!(digest.effective_trial_count, 2);

    for model in &digest.models {
        let guard = &model.overfitting_guard;
        assert_eq!(guard.overfit_risk, OverfitRiskLevel::InsufficientSample);
        assert_eq!(guard.step_sharpe.value, None);
        assert_eq!(
            guard.step_sharpe.null_reason,
            Some(NullReason::InsufficientSamples)
        );
        assert_eq!(guard.psr.value, None);
        assert_eq!(guard.psr.null_reason, Some(NullReason::InsufficientSamples));
        assert_eq!(guard.dsr.value, None);
        assert_eq!(guard.dsr.null_reason, Some(NullReason::InsufficientSamples));
        assert!(
            model
                .findings
                .iter()
                .any(|f| f.code == DiagnosticFindingCode::InsufficientOverfitSample)
        );
        assert!(
            model
                .findings
                .iter()
                .any(|f| f.code == DiagnosticFindingCode::NoActionableSignals)
        );
    }

    let unknown = ModelId::new("model-does-not-exist")?;
    let err = build_run_diagnostic_digest(&bundle, Some(&unknown), None);
    assert!(matches!(err, Err(LabError::InvalidConfig(_))));
    Ok(())
}
