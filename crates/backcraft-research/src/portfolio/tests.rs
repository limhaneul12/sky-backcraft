use super::*;
use backcraft_contracts::{
    CandleInterval, CandleRecord, CollectRequest, DatasetId, DatasetManifest, DatasetStatus,
    ExecutionPolicy, MarketDataOrigin, MarketRuleSnapshot, ObservationId, PlanId,
    PortfolioAssetSpec, RegimeClassifierSpec, RegimeEntryAction, RegimeGateAction, RegimeGateRule,
    RegimeGateSpec, RegimeLabel, RegimePositionAction, RegimeRiskBudgetAction, ReportClock,
    RequestId, RuleProvenance, RuleSnapshotId, SCHEMA_VERSION, StrategySpec, TickBand, UtcRange,
};
use backcraft_engine::engine::run_model;
use std::str::FromStr;

mod benchmark_drawdown;

fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("fixture time")
}

fn decimal(value: &str) -> Decimal {
    Decimal::from_str(value).expect("fixture decimal")
}

fn price(value: &str) -> PriceKrw {
    PriceKrw::new(decimal(value)).expect("fixture price")
}

fn quote(value: &str) -> QuoteAmount {
    QuoteAmount::new(decimal(value)).expect("fixture quote")
}

fn rules() -> MarketRuleSnapshot {
    MarketRuleSnapshot {
        id: RuleSnapshotId::new("portfolio-rules").expect("rule id"),
        provenance: RuleProvenance::ExplicitScenario,
        valid_range: UtcRange::new(time("2025-01-01T00:00:00Z"), time("2025-01-03T00:00:00Z"))
            .expect("range"),
        observed_at: time("2025-01-01T00:00:00Z"),
        source_refs: vec!["synthetic://portfolio".into()],
        assumption_label: "portfolio fixture rules".into(),
        min_notional: quote("1"),
        quantity_step: AssetQuantity::new(decimal("0.0001")).expect("step"),
        ticks: vec![TickBand {
            lower_bound: quote("0"),
            tick: price("0.01"),
        }],
        fee_schedule: None,
        trading_state: None,
        maintenance_windows: Vec::new(),
    }
}

fn zero_costs() -> backcraft_contracts::CostPolicy {
    let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps");
    backcraft_contracts::CostPolicy {
        buy_fee_bps: zero,
        sell_fee_bps: zero,
        maker_fee_bps: zero,
        half_spread_bps: zero,
        slippage_bps: zero,
        impact_bps: zero,
        assumption_label: "portfolio zero-cost fixture".into(),
        dynamic: None,
    }
}

/// One market dataset with flat `volume=100` H1 bars over the given closes.
fn dataset(code: &str, prices: &[&str]) -> DatasetSnapshot {
    let market = MarketId::parse_upbit(code).expect("fixture market");
    let observations: Vec<CandleObservation> = prices
        .iter()
        .enumerate()
        .map(|(index, close)| {
            let open_time = time("2025-01-01T00:00:00Z").0
                + chrono::Duration::hours(i64::try_from(index).expect("index"));
            let close_price = price(close);
            CandleObservation {
                id: ObservationId::new(format!("{code}-obs-{index}")).expect("observation id"),
                candle: CandleRecord {
                    market: code.to_string(),
                    interval: CandleInterval::H1,
                    open_time_utc: UtcTimestamp(open_time),
                    close_time_utc: UtcTimestamp(open_time + chrono::Duration::hours(1)),
                    open: close_price,
                    high: close_price,
                    low: close_price,
                    close: close_price,
                    volume: AssetQuantity::new(Decimal::from(100)).expect("volume"),
                    quote_turnover: QuoteAmount::new(Decimal::from(100) * close_price.get())
                        .expect("turnover"),
                    completed: true,
                },
                content_digest: ContentHash::of_bytes(format!("{code}-{index}").as_bytes()),
                raw_object_ids: Vec::new(),
                constituent_ids: Vec::new(),
            }
        })
        .collect();
    let id = DatasetId::new(format!("dataset-{code}")).expect("dataset id");
    let start = time("2025-01-01T00:00:00Z");
    let end = UtcTimestamp(
        time("2025-01-01T00:00:00Z").0
            + chrono::Duration::hours(i64::try_from(prices.len()).expect("len")),
    );
    DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: SCHEMA_VERSION.into(),
            id: id.clone(),
            request: CollectRequest {
                request_id: RequestId::new(format!("request-{code}")).expect("request"),
                markets: vec![market],
                range: UtcRange::new(start, end).expect("range"),
                data_resolution: CandleInterval::H1,
                warmup_bars: 0,
                completed_only: true,
            },
            coverage: UtcRange::new(start, end).expect("coverage"),
            status: DatasetStatus::Ready,
            row_count: u64::try_from(observations.len()).unwrap_or(u64::MAX),
            normalizer_version: "fixture-v1".into(),
            gap_policy: "FAIL_CLOSED".into(),
            semantic_digest: ContentHash::of_bytes(code.as_bytes()),
            provenance_digest: ContentHash::of_bytes(format!("{code}-prov").as_bytes()),
            origin: MarketDataOrigin::SyntheticTestOnly,
            raw_objects: Vec::new(),
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations,
    }
}

/// A v1 plan with one strategy family across the given markets.
fn plan(markets: &[&str], strategy: StrategySpec) -> ResolvedPlan {
    let market_ids: Vec<MarketId> = markets
        .iter()
        .map(|code| MarketId::parse_upbit(code).expect("market"))
        .collect();
    let start = time("2025-01-01T02:00:00Z");
    let end = time("2025-01-01T10:00:00Z");
    let range = UtcRange::new(start, end).expect("range");
    let mut admissions = Vec::new();
    for market in &market_ids {
        admissions.push(backcraft_contracts::ModelAdmission {
            model_id: ModelId::from_seed(&format!("portfolio:{}", market.code())),
            market: market.clone(),
            strategy: strategy.kind(),
            policy_ref: None,
            status: backcraft_contracts::AdmissionStatus::Eligible,
            reasons: Vec::new(),
        });
    }
    ResolvedPlan {
        id: PlanId::new("plan-portfolio").expect("plan id"),
        spec: backcraft_contracts::ExperimentSpec {
            schema_version: SCHEMA_VERSION.into(),
            dataset_ids: markets
                .iter()
                .map(|code| DatasetId::new(format!("dataset-{code}")).expect("dataset"))
                .collect(),
            markets: market_ids,
            range,
            strategies: vec![strategy],
            policy_selections: Vec::new(),
            causal_execution: None,
            capital_mode: Some(backcraft_contracts::CapitalMode::SharedPortfolio),
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            initial_cash: quote("300000"),
            costs: zero_costs(),
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE).expect("weight"),
            },
            protection: None,
            market_rules: rules(),
            market_rules_history: Vec::new(),
            terminal_policy: TerminalPolicy::LiquidateScenario,
            evidence_snapshot_id: None,
            pit_policy: backcraft_contracts::PitPolicy::StrictPit,
            evidence_unavailable:
                backcraft_contracts::EvidenceUnavailablePolicy::CashWithMatchedControl,
            report_clock: ReportClock {
                timezone: "UTC".into(),
                min_annualization_days: 1,
                risk_free_annual: 0.0,
            },
            seed: 11,
        },
        config_digest: ContentHash::of_bytes(b"portfolio-config"),
        input_digest: ContentHash::of_bytes(b"portfolio-input"),
        dataset_digests: markets
            .iter()
            .map(|code| {
                (
                    DatasetId::new(format!("dataset-{code}")).expect("dataset"),
                    ContentHash::of_bytes(code.as_bytes()),
                )
            })
            .collect(),
        evidence_digest: None,
        admissions,
        policy_revisions: Vec::new(),
        warnings: Vec::new(),
        estimated_events: 128,
    }
}

fn portfolio_spec(
    initial: &str,
    assets: &[(&str, &str)],
    gross: &str,
    reserve: &str,
    stop: &str,
    arbitration: ArbitrationPolicy,
) -> PortfolioSpec {
    PortfolioSpec {
        initial_cash: quote(initial),
        assets: assets
            .iter()
            .map(|(code, cap)| PortfolioAssetSpec {
                market: MarketId::parse_upbit(code).expect("asset"),
                max_weight: Weight::new(decimal(cap)).expect("cap"),
            })
            .collect(),
        risk: backcraft_contracts::PortfolioRiskPolicy {
            max_gross_exposure: Weight::new(decimal(gross)).expect("gross"),
            min_cash_weight: Weight::new(decimal(reserve)).expect("reserve"),
            drawdown_stop: Weight::new(decimal(stop)).expect("stop"),
        },
        arbitration,
    }
}

fn adaptive_action(
    entry: RegimeEntryAction,
    position: RegimePositionAction,
    risk_budget: RegimeRiskBudgetAction,
    hysteresis_bars: u32,
    min_dwell_bars: u32,
) -> RegimeGateAction {
    RegimeGateAction::AdaptiveV1 {
        entry,
        position,
        risk_budget,
        hysteresis_bars,
        min_dwell_bars,
    }
}

fn adaptive_gate(
    trend_up: RegimeGateAction,
    trend_down: RegimeGateAction,
    chop: RegimeGateAction,
    unknown: RegimeGateAction,
) -> RegimeGateSpec {
    RegimeGateSpec {
        classifier: RegimeClassifierSpec {
            revision: "portfolio-adaptive-regime-v1".into(),
            sma_long: 6,
            sma_mid: 2,
            sma_short: 3,
            slope_lookback: 2,
            vol_lookback: 4,
            atr_lookback: 3,
            high_vol_annualized: None,
            low_vol_annualized: None,
        },
        rules: RegimeGateRule {
            trend_up,
            trend_down,
            chop,
            unknown,
        },
    }
}

fn raw_regime_observations(
    data: &DatasetSnapshot,
    spec: &RegimeClassifierSpec,
) -> Vec<backcraft_contracts::RegimeObservation> {
    let mut classifier = RegimeClassifier::new(
        spec.clone(),
        data.manifest.request.markets[0].clone(),
        ContentHash::of_bytes(b"portfolio-adaptive-regime-test"),
    );
    data.observations
        .iter()
        .filter_map(|bar| {
            classifier
                .observe(bar, CandleInterval::H1)
                .expect("regime fixture classifies")
        })
        .collect()
}

fn run(plan: &ResolvedPlan, datasets: &[DatasetSnapshot], spec: &PortfolioSpec) -> PortfolioLedger {
    run_portfolio(
        plan,
        datasets,
        spec,
        None,
        &RunId::new("run-portfolio").expect("run id"),
        100,
        &|| false,
    )
    .expect("portfolio run completes")
}

const FLAT_PRICES: [&str; 10] = [
    "100", "100", "100", "100", "100", "100", "100", "100", "100", "100",
];

#[test]
fn shared_pool_never_double_spends_and_reconciles() {
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "0.45"), ("KRW-XRP", "0.30")],
        "0.70",
        "0.20",
        "0.015",
        ArbitrationPolicy::Priority,
    );
    let ledger = run(&plan, &[btc, xrp], &spec);
    // Every mark reconciles (enforced internally) and cash never goes negative.
    for mark in &ledger.marks {
        assert!(
            mark.cash.get() >= Decimal::ZERO,
            "cash must stay nonnegative"
        );
        assert!(
            mark.gross_exposure_weight.get() <= decimal("0.7") + decimal("0.0001"),
            "gross exposure respects the cap: {}",
            mark.gross_exposure_weight.get()
        );
        for (code, weight) in &mark.weights {
            let cap = if code == "KRW-BTC" {
                decimal("0.45")
            } else {
                decimal("0.30")
            };
            assert!(
                *weight <= cap + decimal("0.0001"),
                "asset weight {code}={weight} exceeds its cap"
            );
        }
    }
    // The terminal equity identity: initial + realized + unrealized - fees.
    let terminal = ledger.marks.last().expect("terminal mark");
    let realized: Decimal = ledger
        .attribution
        .iter()
        .map(|a| a.realized_pnl.get())
        .sum();
    let unrealized: Decimal = ledger
        .attribution
        .iter()
        .map(|a| a.unrealized_pnl.get())
        .sum();
    let fees: Decimal = ledger.attribution.iter().map(|a| a.fees.get()).sum();
    let expected = Decimal::from(300_000) + realized + unrealized - fees;
    assert!(
        (terminal.equity.get() - expected).abs() <= decimal("0.00000001"),
        "terminal reconciliation: equity={} expected={expected}",
        terminal.equity.get()
    );
    // With flat prices and full liquidation, equity returns to initial.
    assert_eq!(terminal.equity.get(), Decimal::from(300_000));
    // Attribution reconciliation (doc §16): the per-asset contributions must
    // explain the whole portfolio PnL; run_portfolio already fails closed.
    let explained: Decimal = ledger
        .attribution
        .iter()
        .map(|item| item.realized_pnl.get() + item.unrealized_pnl.get() - item.fees.get())
        .sum();
    let pnl = terminal.equity.get() - Decimal::from(300_000);
    assert!((pnl - explained).abs() <= decimal("0.00000001"));
    // Attribution sums to the shared-pool activity; both assets traded.
    assert_eq!(ledger.attribution.len(), 2);
    let buys: Decimal = ledger
        .fills
        .iter()
        .filter(|fill| fill.side == Side::Buy)
        .map(|fill| fill.notional.get())
        .sum();
    let sells: Decimal = ledger
        .fills
        .iter()
        .filter(|fill| fill.side == Side::Sell)
        .map(|fill| fill.notional.get())
        .sum();
    assert!(
        buys > Decimal::ZERO && sells > Decimal::ZERO,
        "round trip completed"
    );
    // Turnover reflects both sides on the shared pool.
    assert_eq!(
        ledger.totals.turnover,
        (buys + sells) / Decimal::from(300_000)
    );
}

#[test]
fn simultaneous_buys_share_one_pool_without_double_spending() {
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.40"), ("KRW-XRP", "0.40")],
        "0.60",
        "0.00",
        "0",
        ArbitrationPolicy::Priority,
    );
    let ledger = run(&plan, &[btc, xrp], &spec);
    let first_decisions: Vec<_> = ledger
        .fills
        .iter()
        .filter(|fill| fill.side == Side::Buy)
        .filter(|fill| fill.decision_time == time("2025-01-01T02:00:00Z"))
        .collect();
    assert_eq!(
        first_decisions.len(),
        2,
        "both assets buy at the first decision"
    );
    let total: Decimal = first_decisions
        .iter()
        .map(|fill| fill.notional.get() + fill.fee.get())
        .sum();
    assert!(
        total <= Decimal::from(1000),
        "simultaneous buys must not exceed the shared pool: {total}"
    );
    // Priority order: BTC is served first and receives its full asset cap.
    let btc_fill = first_decisions
        .iter()
        .find(|fill| fill.market.code() == "KRW-BTC")
        .expect("btc fill");
    assert_eq!(btc_fill.notional.get(), Decimal::from(400));
    // XRP is capped by the gross exposure headroom that BTC left.
    let xrp_fill = first_decisions
        .iter()
        .find(|fill| fill.market.code() == "KRW-XRP")
        .expect("xrp fill");
    assert_eq!(xrp_fill.notional.get(), Decimal::from(200));
}

#[test]
fn rejected_signals_keep_typed_reasons() {
    // Gross cap 0.45 with BTC max 0.45 leaves zero headroom for XRP.
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.45"), ("KRW-XRP", "0.30")],
        "0.45",
        "0.00",
        "0",
        ArbitrationPolicy::Priority,
    );
    let ledger = run(&plan, &[btc, xrp], &spec);
    assert!(
        ledger
            .rejections
            .iter()
            .any(|rejection| rejection.market.code() == "KRW-XRP"
                && rejection.reason == PortfolioRejectionReason::GrossExposureCap),
        "gross cap rejection is recorded with its typed reason: {:?}",
        ledger.rejections
    );
    assert!(ledger.totals.rejected_signals >= 1);
    assert!(
        ledger
            .totals
            .rejection_reasons
            .contains_key("GROSS_EXPOSURE_CAP")
    );
}

#[test]
fn cash_reserve_blocks_the_last_buy_before_the_pool_runs_dry() {
    // Reserve 0.20 keeps 200 KRW free; BTC max 0.80 would want 800, but the
    // reserve headroom (1000-200=800) is exactly consumed by the cap.
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.80"), ("KRW-XRP", "0.30")],
        "0.80",
        "0.20",
        "0",
        ArbitrationPolicy::Priority,
    );
    let ledger = run(&plan, &[btc, xrp], &spec);
    let btc_buy = ledger
        .fills
        .iter()
        .find(|fill| fill.side == Side::Buy && fill.market.code() == "KRW-BTC")
        .expect("btc buys");
    assert_eq!(btc_buy.notional.get(), Decimal::from(800));
    let after = ledger
        .marks
        .iter()
        .find(|mark| mark.time == btc_buy.execution_time)
        .expect("post-fill mark");
    assert!(
        after.cash.get() >= Decimal::from(200) - decimal("0.0001"),
        "cash reserve holds after the buy: {}",
        after.cash.get()
    );
    assert!(
        ledger
            .rejections
            .iter()
            .any(|rejection| rejection.market.code() == "KRW-XRP"
                && rejection.reason == PortfolioRejectionReason::GrossExposureCap),
        "xrp cannot buy inside the gross cap"
    );
}

#[test]
fn drawdown_stop_blocks_new_buys_after_a_loss() {
    // BTC falls 10 percent after entry; the stop blocks the XRP entry that
    // was previously blocked only by the gross cap.
    let btc_prices = [
        "100", "100", "100", "100", "100", "90", "90", "90", "90", "90",
    ];
    let btc = dataset("KRW-BTC", &btc_prices);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.80"), ("KRW-XRP", "0.30")],
        "0.80",
        "0.20",
        "0.05",
        ArbitrationPolicy::Priority,
    );
    let ledger = run(&plan, &[btc, xrp], &spec);
    // The drawdown triggers when BTC marks 10 percent below the equity peak;
    // weight-restoring rebuys (BTC or XRP) are then blocked with the typed reason.
    let first_stop_time = ledger
        .rejections
        .iter()
        .find(|rejection| rejection.reason == PortfolioRejectionReason::PortfolioStop)
        .expect("drawdown stop rejects new buys")
        .decision_time;
    assert!(
        ledger
            .marks
            .iter()
            .any(|mark| mark.stopped && mark.drawdown.get() >= decimal("0.05")),
        "stopped marks expose the active drawdown state"
    );
    assert!(
        ledger
            .fills
            .iter()
            .filter(|fill| fill.side == Side::Buy)
            .all(|fill| fill.decision_time < first_stop_time),
        "no buy fills after the stop activates"
    );
}

#[test]
fn maximum_drawdown_retains_a_recovered_interior_trough() {
    let drawdown = maximum_drawdown([
        decimal("100"),
        decimal("120"),
        decimal("90"),
        decimal("130"),
        decimal("125"),
    ])
    .expect("drawdown is representable");
    assert_eq!(drawdown, decimal("0.25"));
}

#[test]
fn pro_rata_scaling_is_deterministic_and_never_overdraws() {
    // Two equal-cap assets compete for one constrained pool; pro-rata gives
    // each the same share of the available headroom.
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.45"), ("KRW-XRP", "0.45")],
        "0.60",
        "0.00",
        "0",
        ArbitrationPolicy::ProRata,
    );
    let ledger = run(&plan, &[btc, xrp], &spec);
    let first: Vec<_> = ledger
        .fills
        .iter()
        .filter(|fill| fill.side == Side::Buy && fill.decision_time == time("2025-01-01T02:00:00Z"))
        .collect();
    assert_eq!(first.len(), 2, "both buys scale into the pool");
    let btc_notional = first
        .iter()
        .find(|fill| fill.market.code() == "KRW-BTC")
        .expect("btc")
        .notional
        .get();
    let xrp_notional = first
        .iter()
        .find(|fill| fill.market.code() == "KRW-XRP")
        .expect("xrp")
        .notional
        .get();
    assert_eq!(
        btc_notional, xrp_notional,
        "equal caps and equal targets scale to equal shares"
    );
    let total: Decimal = first
        .iter()
        .map(|fill| fill.notional.get() + fill.fee.get())
        .sum();
    assert!(total <= Decimal::from(1000));
}

#[test]
fn arbitration_is_reproducible_across_runs() {
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.40"), ("KRW-XRP", "0.40")],
        "0.60",
        "0.00",
        "0",
        ArbitrationPolicy::ScoreRanked,
    );
    let first = run(&plan, &[btc.clone(), xrp.clone()], &spec);
    let second = run(&plan, &[btc, xrp], &spec);
    assert_eq!(first.fills.len(), second.fills.len());
    for (left, right) in first.fills.iter().zip(&second.fills) {
        assert_eq!(left.market, right.market);
        assert_eq!(left.notional, right.notional);
        assert_eq!(left.price, right.price);
    }
}

#[test]
fn fee_reservation_never_overdraws_the_pool() {
    let btc_prices = [
        "100", "100", "100", "100", "100", "100", "100", "100", "100", "100",
    ];
    let mut btc = dataset("KRW-BTC", &btc_prices);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let mut plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    // 100 bps buy fee and 50 bps price cost: the reservation must absorb both.
    plan.spec.costs.buy_fee_bps = BasisPoints::new(decimal("100")).expect("fee");
    plan.spec.costs.sell_fee_bps = BasisPoints::new(decimal("100")).expect("fee");
    plan.spec.costs.half_spread_bps = BasisPoints::new(decimal("50")).expect("cost");
    plan.spec.costs.assumption_label = "fee reservation fixture".into();
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.80"), ("KRW-XRP", "0.30")],
        "0.80",
        "0.00",
        "0",
        ArbitrationPolicy::Priority,
    );
    let _ = &mut btc;
    let ledger = run(&plan, &[btc, xrp], &spec);
    for mark in &ledger.marks {
        assert!(mark.cash.get() >= Decimal::ZERO, "fee never overdraws cash");
    }
    let btc_buy = ledger
        .fills
        .iter()
        .find(|fill| fill.side == Side::Buy)
        .expect("buy with fees");
    assert_eq!(btc_buy.fee_bps.get(), decimal("100"), "PIT fee applies");
    assert!(
        btc_buy.price.get() > Decimal::from(100),
        "price cost raises the buy price: {}",
        btc_buy.price.get()
    );
    assert!(
        btc_buy.cash_after.get() >= Decimal::ZERO,
        "cash after the fee-laden buy stays nonnegative"
    );
}

#[test]
fn benchmarks_are_comparable_on_the_same_period() {
    let btc = dataset(
        "KRW-BTC",
        &[
            "100", "100", "100", "110", "110", "110", "110", "110", "110", "110",
        ],
    );
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "0.45"), ("KRW-XRP", "0.30")],
        "0.70",
        "0.20",
        "0.015",
        ArbitrationPolicy::Priority,
    );
    let datasets = [btc, xrp];
    let ledger = run(&plan, &datasets, &spec);
    let benchmarks = portfolio_benchmarks(&plan, &datasets, &spec, &ledger).expect("benchmarks");
    assert_eq!(benchmarks.len(), 4, "cash, BTC B&H, XRP B&H, static");
    let cash = benchmarks
        .iter()
        .find(|benchmark| benchmark.kind == BenchmarkKind::Cash)
        .expect("cash benchmark");
    assert_eq!(cash.terminal_equity.get(), Decimal::from(300_000));
    let btc_bh = benchmarks
        .iter()
        .find(|benchmark| {
            benchmark.kind == BenchmarkKind::BuyAndHold
                && benchmark
                    .market
                    .as_ref()
                    .is_some_and(|m| m.code() == "KRW-BTC")
        })
        .expect("btc benchmark");
    assert_eq!(
        btc_bh.total_return,
        decimal("0.1"),
        "10 percent price rise on the shared range"
    );
    let static_bench = benchmarks
        .iter()
        .find(|benchmark| benchmark.kind == BenchmarkKind::StaticAllocation)
        .expect("static benchmark");
    assert_eq!(
        static_bench.total_return,
        decimal("0.05"),
        "equal-weight half of 10 percent"
    );
}

#[test]
fn misaligned_market_grids_fail_closed() {
    // XRP misses one decision close: shared arbitration is undefined.
    let mut xrp_prices = FLAT_PRICES.to_vec();
    xrp_prices[4] = "100";
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let mut xrp = dataset("KRW-XRP", &xrp_prices);
    xrp.observations.remove(4);
    xrp.manifest.row_count = u64::try_from(xrp.observations.len()).unwrap_or(u64::MAX);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.45"), ("KRW-XRP", "0.30")],
        "0.70",
        "0.20",
        "0",
        ArbitrationPolicy::Priority,
    );
    let result = run_portfolio(
        &plan,
        &[btc, xrp],
        &spec,
        None,
        &RunId::new("run-misaligned").expect("run id"),
        100,
        &|| false,
    );
    assert!(matches!(result, Err(LabError::DataGap(_))));
}

#[test]
fn regime_gating_changes_the_executed_path() {
    // A steady rise: always-on S2 enters at the first decision while the
    // TREND_UP-only gate waits for the classifier warmup, so the executed
    // paths differ (entry price and marked equity).
    let path = [
        "100", "101", "102", "103", "104", "105", "106", "107", "108", "109", "110", "111", "112",
        "113", "114", "115", "116", "117", "118", "119",
    ];
    let xrp = dataset("KRW-XRP", &path);
    let mut plan = plan(
        &["KRW-XRP"],
        StrategySpec::S2 {
            entry_length: 2,
            exit_length: 2,
        },
    );
    // Four decision closes of warmup exist before the evaluation start.
    plan.spec.range = UtcRange::new(time("2025-01-01T06:00:00Z"), time("2025-01-01T10:00:00Z"))
        .expect("gated range");
    plan.spec.terminal_policy = TerminalPolicy::MarkToMarket;
    let always_on = portfolio_spec(
        "300000",
        &[("KRW-XRP", "1")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let gated_spec = RegimeGateSpec {
        classifier: backcraft_contracts::RegimeClassifierSpec {
            revision: "test-gate-v1".into(),
            sma_long: 6,
            sma_mid: 2,
            sma_short: 3,
            slope_lookback: 2,
            vol_lookback: 4,
            atr_lookback: 3,
            high_vol_annualized: None,
            low_vol_annualized: None,
        },
        rules: backcraft_contracts::RegimeGateRule {
            trend_up: backcraft_contracts::RegimeGateAction::Enabled,
            trend_down: backcraft_contracts::RegimeGateAction::Disabled,
            chop: backcraft_contracts::RegimeGateAction::Disabled,
            unknown: backcraft_contracts::RegimeGateAction::Disabled,
        },
    };
    let always = run(&plan, std::slice::from_ref(&xrp), &always_on);
    let gated = run_portfolio(
        &plan,
        std::slice::from_ref(&xrp),
        &always_on,
        Some(&gated_spec),
        &RunId::new("run-gated").expect("run id"),
        100,
        &|| false,
    )
    .expect("gated run completes");
    assert!(
        !gated.regime_observations.is_empty(),
        "gating records regime observations"
    );
    assert!(
        gated
            .regime_observations
            .iter()
            .any(|observation| observation.regime == RegimeLabel::TrendUp),
        "the rising segment labels TREND_UP"
    );
    // The gated run must not buy while the label is not TREND_UP.
    let up_times: std::collections::BTreeSet<_> = gated
        .regime_observations
        .iter()
        .filter(|observation| observation.regime == RegimeLabel::TrendUp)
        .map(|observation| observation.decision_time)
        .collect();
    for fill in &gated.fills {
        if fill.side == Side::Buy {
            assert!(
                up_times.contains(&fill.decision_time),
                "gated buys happen only in TREND_UP (fill at {} not in {up_times:?}; labels {:?})",
                fill.decision_time,
                gated
                    .regime_observations
                    .iter()
                    .map(|observation| (observation.decision_time, observation.regime))
                    .collect::<Vec<_>>()
            );
        }
    }
    // Turnover drops when the gate exits at the trend transition.
    assert!(
        gated.totals.turnover <= always.totals.turnover,
        "gating reduces churn: gated={} always={}",
        gated.totals.turnover,
        always.totals.turnover
    );
    // Both runs reconcile internally; results differ.
    assert_eq!(always.status, PortfolioStatus::Completed);
    assert_eq!(gated.status, PortfolioStatus::Completed);
    assert_ne!(
        always.totals.terminal_equity, gated.totals.terminal_equity,
        "gating changes the executed path on a trending-then-falling market"
    );
}

#[test]
fn legacy_regime_gate_keeps_legacy_wire_shape_and_portfolio_economics() {
    let data = dataset("KRW-BTC", &["100"; 16]);
    let plan = plan(&["KRW-BTC"], StrategySpec::BuyAndHold);
    let portfolio = portfolio_spec(
        "1000",
        &[("KRW-BTC", "1")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let no_gate = run(&plan, std::slice::from_ref(&data), &portfolio);
    let legacy_gate = RegimeGateSpec {
        classifier: adaptive_gate(
            RegimeGateAction::Enabled,
            RegimeGateAction::Enabled,
            RegimeGateAction::Enabled,
            RegimeGateAction::Enabled,
        )
        .classifier,
        rules: RegimeGateRule {
            trend_up: RegimeGateAction::Enabled,
            trend_down: RegimeGateAction::Enabled,
            chop: RegimeGateAction::Enabled,
            unknown: RegimeGateAction::Enabled,
        },
    };
    let gated = run_portfolio(
        &plan,
        std::slice::from_ref(&data),
        &portfolio,
        Some(&legacy_gate),
        &RunId::new("run-portfolio").expect("run id"),
        100,
        &|| false,
    )
    .expect("legacy gated portfolio completes");

    for (ungated, legacy) in [
        (
            serde_json::to_value(&no_gate.intents).expect("serialize intents"),
            serde_json::to_value(&gated.intents).expect("serialize legacy intents"),
        ),
        (
            serde_json::to_value(&no_gate.fills).expect("serialize fills"),
            serde_json::to_value(&gated.fills).expect("serialize legacy fills"),
        ),
        (
            serde_json::to_value(&no_gate.marks).expect("serialize marks"),
            serde_json::to_value(&gated.marks).expect("serialize legacy marks"),
        ),
        (
            serde_json::to_value(&no_gate.totals).expect("serialize totals"),
            serde_json::to_value(&gated.totals).expect("serialize legacy totals"),
        ),
    ] {
        assert_eq!(legacy, ungated, "legacy gate changes portfolio economics");
    }

    let legacy_action =
        serde_json::to_value(RegimeGateAction::Enabled).expect("serialize legacy action");
    assert_eq!(legacy_action, serde_json::json!({"kind": "ENABLED"}));
    let decoded: RegimeGateAction =
        serde_json::from_value(legacy_action).expect("deserialize stored legacy action");
    assert!(matches!(decoded, RegimeGateAction::Enabled));
    let adaptive_action = adaptive_action(
        RegimeEntryAction::Allow,
        RegimePositionAction::FollowStrategy,
        RegimeRiskBudgetAction::PortfolioDefault,
        1,
        0,
    );
    let adaptive_json = serde_json::to_value(adaptive_action).expect("serialize adaptive action");
    assert_eq!(adaptive_json["kind"], "ADAPTIVE_V1");
    let decoded: RegimeGateAction =
        serde_json::from_value(adaptive_json).expect("deserialize adaptive action");
    assert!(matches!(
        decoded,
        RegimeGateAction::AdaptiveV1 {
            hysteresis_bars: 1,
            min_dwell_bars: 0,
            ..
        }
    ));
}

#[test]
fn adaptive_regime_hysteresis_ignores_whipsaw_and_honors_minimum_dwell() {
    let path = [
        "100", "101", "102", "103", "104", "105", "106", "107", "108", "109", "110", "111", "112",
        "111", "113", "114", "115", "116", "117", "95", "90", "85", "80", "75", "70", "65", "60",
        "55", "50", "45", "40", "35", "30", "25", "20", "20", "20", "20", "20", "20", "20",
    ];
    let data = dataset("KRW-XRP", &path);
    let mut plan = plan(&["KRW-XRP"], StrategySpec::BuyAndHold);
    plan.spec.range = UtcRange::new(time("2025-01-01T02:00:00Z"), data.manifest.coverage.end())
        .expect("fixture range");
    plan.spec.terminal_policy = TerminalPolicy::MarkToMarket;

    let classifier_spec = adaptive_gate(
        RegimeGateAction::Enabled,
        RegimeGateAction::Enabled,
        RegimeGateAction::Enabled,
        RegimeGateAction::Enabled,
    )
    .classifier;
    let raw = raw_regime_observations(&data, &classifier_spec);
    let labels: Vec<_> = raw.iter().map(|observation| observation.regime).collect();
    let first_stable_up = labels
        .windows(2)
        .position(|pair| pair[0] == RegimeLabel::TrendUp && pair[1] == RegimeLabel::TrendUp)
        .map(|index| index + 1)
        .expect("fixture contains a sustained up regime");
    let transient = (1..labels.len() - 1)
        .find(|index| {
            labels[index - 1] == RegimeLabel::TrendUp
                && labels[*index] != RegimeLabel::TrendUp
                && labels[*index] != RegimeLabel::Unknown
                && labels[index + 1] == RegimeLabel::TrendUp
        })
        .expect("fixture contains a one-bar regime whipsaw");
    let persistent_down = labels
        .windows(6)
        .enumerate()
        .find_map(|(index, window)| {
            (index > transient && window.iter().all(|label| *label == RegimeLabel::TrendDown))
                .then_some(index)
        })
        .expect("fixture contains a sustained down regime");
    // Keep the up regime for two full bars beyond the first down candidate.
    let min_dwell_bars =
        u32::try_from(persistent_down - first_stable_up + 2).expect("bounded fixture dwell");
    let action = || {
        adaptive_action(
            RegimeEntryAction::Allow,
            RegimePositionAction::FollowStrategy,
            RegimeRiskBudgetAction::PortfolioDefault,
            2,
            min_dwell_bars,
        )
    };
    let gate = adaptive_gate(action(), action(), action(), action());
    gate.validate().expect("adaptive gate validates");
    let mut mismatched_guard = gate.clone();
    if let RegimeGateAction::AdaptiveV1 { min_dwell_bars, .. } = &mut mismatched_guard.rules.unknown
    {
        *min_dwell_bars = 0;
    }
    assert!(mismatched_guard.validate().is_err());
    let mut mixed_versions = gate.clone();
    mixed_versions.rules.chop = RegimeGateAction::Enabled;
    assert!(mixed_versions.validate().is_err());

    let portfolio = portfolio_spec(
        "10000",
        &[("KRW-XRP", "1")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let ledger = run_portfolio(
        &plan,
        std::slice::from_ref(&data),
        &portfolio,
        Some(&gate),
        &RunId::new("run-adaptive-dwell").expect("run id"),
        100,
        &|| false,
    )
    .expect("adaptive portfolio completes");
    let effective_at = |index: usize| {
        let time = raw[index].decision_time;
        ledger
            .regime_observations
            .iter()
            .find(|observation| observation.decision_time == time)
            .map(|observation| observation.regime)
            .expect("effective regime is recorded for each evaluation bar")
    };

    let transition_index = (persistent_down + 1)
        .max(first_stable_up + usize::try_from(min_dwell_bars).expect("dwell usize") + 1);
    assert_eq!(effective_at(first_stable_up), RegimeLabel::TrendUp);
    assert_eq!(effective_at(transient), RegimeLabel::TrendUp);
    assert_eq!(effective_at(persistent_down), RegimeLabel::TrendUp);
    assert_eq!(effective_at(transition_index - 1), RegimeLabel::TrendUp);
    assert_eq!(effective_at(transition_index), RegimeLabel::TrendDown);
}

#[test]
fn adaptive_entry_block_does_not_force_exit_of_an_existing_position() {
    let path = [
        "100", "101", "102", "103", "104", "105", "106", "107", "108", "109", "110", "111", "112",
        "111", "113", "114", "115", "116", "117", "95", "90", "85", "80", "75", "70", "65", "60",
        "55", "50", "45", "40", "35", "30", "25", "20", "20", "20", "20", "20", "20", "20",
    ];
    let data = dataset("KRW-XRP", &path);
    let mut plan = plan(&["KRW-XRP"], StrategySpec::BuyAndHold);
    plan.spec.range = UtcRange::new(time("2025-01-01T02:00:00Z"), data.manifest.coverage.end())
        .expect("fixture range");
    plan.spec.terminal_policy = TerminalPolicy::MarkToMarket;

    let allowed = || {
        adaptive_action(
            RegimeEntryAction::Allow,
            RegimePositionAction::FollowStrategy,
            RegimeRiskBudgetAction::PortfolioDefault,
            1,
            0,
        )
    };
    let blocked = || {
        adaptive_action(
            RegimeEntryAction::Block,
            RegimePositionAction::FollowStrategy,
            RegimeRiskBudgetAction::PortfolioDefault,
            1,
            0,
        )
    };
    let gate = adaptive_gate(allowed(), blocked(), allowed(), allowed());
    let portfolio = portfolio_spec(
        "10000",
        &[("KRW-XRP", "1")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let ledger = run_portfolio(
        &plan,
        std::slice::from_ref(&data),
        &portfolio,
        Some(&gate),
        &RunId::new("run-entry-block").expect("run id"),
        100,
        &|| false,
    )
    .expect("adaptive portfolio completes");

    assert!(ledger.fills.iter().any(|fill| fill.side == Side::Buy));
    assert!(
        ledger
            .regime_observations
            .iter()
            .any(|observation| observation.regime == RegimeLabel::TrendDown)
    );
    assert!(
        ledger.fills.iter().all(|fill| fill.side != Side::Sell),
        "entry blocking alone must preserve the held position"
    );
}

#[test]
fn adaptive_account_risk_budget_caps_combined_market_exposure() {
    let flat = ["100"; 16];
    let btc = dataset("KRW-BTC", &flat);
    let xrp = dataset("KRW-XRP", &flat);
    let budget_plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let budget_action = || {
        adaptive_action(
            RegimeEntryAction::Allow,
            RegimePositionAction::FollowStrategy,
            RegimeRiskBudgetAction::MaxGrossExposure {
                max_weight: Weight::new(decimal("0.25")).expect("risk budget"),
            },
            1,
            0,
        )
    };
    let gate = adaptive_gate(
        budget_action(),
        budget_action(),
        budget_action(),
        budget_action(),
    );
    let portfolio = portfolio_spec(
        "1000",
        &[("KRW-BTC", "1"), ("KRW-XRP", "1")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::ProRata,
    );
    let capped = run_portfolio(
        &budget_plan,
        &[btc, xrp],
        &portfolio,
        Some(&gate),
        &RunId::new("run-account-budget").expect("run id"),
        100,
        &|| false,
    )
    .expect("account risk budget completes");
    assert!(
        capped
            .marks
            .iter()
            .all(|mark| { mark.gross_exposure_weight.get() <= decimal("0.25") })
    );
}

#[test]
fn adaptive_risk_budget_does_not_suppress_strategy_exits() {
    let path = [
        "100", "101", "102", "103", "104", "105", "106", "107", "108", "109", "110", "111", "112",
        "111", "113", "114", "115", "116", "117", "95", "90", "85", "80", "75", "70", "65", "60",
        "55", "50", "45", "40", "35", "30", "25", "20", "20", "20", "20", "20", "20", "20",
    ];
    let data = dataset("KRW-XRP", &path);
    let mut exit_plan = plan(
        &["KRW-XRP"],
        StrategySpec::S2 {
            entry_length: 2,
            exit_length: 2,
        },
    );
    exit_plan.spec.range =
        UtcRange::new(time("2025-01-01T03:00:00Z"), data.manifest.coverage.end())
            .expect("fixture range");
    exit_plan.spec.terminal_policy = TerminalPolicy::MarkToMarket;
    let unbounded = adaptive_action(
        RegimeEntryAction::Allow,
        RegimePositionAction::FollowStrategy,
        RegimeRiskBudgetAction::MaxGrossExposure {
            max_weight: Weight::new(decimal("0.8")).expect("up-regime risk budget"),
        },
        1,
        0,
    );
    let blocked_budget = adaptive_action(
        RegimeEntryAction::Block,
        RegimePositionAction::HoldExisting,
        RegimeRiskBudgetAction::MaxGrossExposure {
            max_weight: Weight::new(decimal("0.2")).expect("down-regime risk budget"),
        },
        1,
        0,
    );
    let exit_gate = adaptive_gate(
        unbounded.clone(),
        blocked_budget,
        unbounded.clone(),
        unbounded,
    );
    exit_gate.validate().expect("adaptive exit gate validates");
    let exit_portfolio = portfolio_spec(
        "10000",
        &[("KRW-XRP", "1")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let baseline = run(&exit_plan, std::slice::from_ref(&data), &exit_portfolio);
    let run_id = RunId::new("run-risk-exit-order").expect("run id");
    let gated = run_portfolio(
        &exit_plan,
        std::slice::from_ref(&data),
        &exit_portfolio,
        Some(&exit_gate),
        &run_id,
        100,
        &|| false,
    )
    .expect("risk-gated strategy exit completes");
    let baseline_sell_times: Vec<_> = baseline
        .fills
        .iter()
        .filter(|fill| fill.side == Side::Sell)
        .map(|fill| fill.decision_time)
        .collect();
    let gated_sell_times: Vec<_> = gated
        .fills
        .iter()
        .filter(|fill| fill.side == Side::Sell)
        .map(|fill| fill.decision_time)
        .collect();
    assert!(
        !baseline_sell_times.is_empty(),
        "the strategy exits on the decline"
    );
    assert_eq!(gated_sell_times, baseline_sell_times);
    let exit_time = gated_sell_times[0];
    assert!(
        gated
            .regime_observations
            .iter()
            .any(|observation| observation.decision_time == exit_time
                && observation.regime == RegimeLabel::TrendDown)
    );
    assert!(gated.marks.iter().any(|mark| mark.time == exit_time
        && mark.gross_exposure_weight.get() > decimal("0.2")));

    assert_split_exit_parity(
        &data,
        &exit_plan,
        &exit_portfolio,
        &exit_gate,
        &run_id,
        &gated,
        exit_time,
    );
}

fn assert_split_exit_parity(
    data: &DatasetSnapshot,
    plan: &ResolvedPlan,
    portfolio: &PortfolioSpec,
    gate: &RegimeGateSpec,
    run_id: &RunId,
    uninterrupted: &PortfolioLedger,
    split_at: UtcTimestamp,
) {
    let decision_times: Vec<_> = data
        .observations
        .iter()
        .map(|bar| bar.candle.close_time_utc)
        .filter(|time| *time >= plan.spec.range.start() && *time < plan.spec.range.end())
        .collect();
    let split_index = decision_times
        .iter()
        .position(|time| *time == split_at)
        .expect("risk-gated exit is on the shared decision grid");
    assert!(split_index > 0 && split_index + 1 < decision_times.len());
    assert!(
        uninterrupted
            .intents
            .iter()
            .any(|intent| { intent.decision_time == split_at && intent.side == Side::Sell })
    );
    let split = run_portfolio_split_continuous(
        plan,
        std::slice::from_ref(data),
        portfolio,
        Some(gate),
        run_id,
        100,
        &|| false,
        split_at,
    )
    .expect("split risk-gated portfolio completes");
    assert_eq!(
        serde_json::to_vec(&split).expect("serialize split ledger"),
        serde_json::to_vec(uninterrupted).expect("serialize uninterrupted ledger"),
        "split decision, active regime/risk state, and final ledger must remain byte-identical"
    );
}

#[test]
fn continuous_portfolio_split_rejects_non_interior_or_non_grid_boundaries() {
    let data = dataset("KRW-BTC", &["100"; 16]);
    let plan = plan(&["KRW-BTC"], StrategySpec::BuyAndHold);
    let portfolio = portfolio_spec(
        "1000",
        &[("KRW-BTC", "1")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let start = plan.spec.range.start();
    let end = plan.spec.range.end();
    assert!(validate_split(&plan, start).is_err());
    assert!(validate_split(&plan, end).is_err());
    let final_scheduled_close = UtcTimestamp(end.0 - plan.spec.decision_interval.duration());
    assert!(validate_split(&plan, final_scheduled_close).is_err());
    assert!(validate_split(&plan, UtcTimestamp(start.0 + chrono::Duration::minutes(30))).is_err());

    let decision_times: Vec<_> = data
        .observations
        .iter()
        .map(|bar| bar.candle.close_time_utc)
        .filter(|time| *time >= start && *time < end)
        .collect();
    let slots = market_slots(
        &plan,
        std::slice::from_ref(&data),
        &portfolio,
        None,
        &RunId::new("run-invalid-portfolio-split").expect("run id"),
    )
    .expect("portfolio slots");
    let timeline = shared_timeline(&slots, &plan).expect("shared decision grid");
    assert!(executable_split_index(&slots, &timeline, timeline[0]).is_err());
    assert!(
        executable_split_index(&slots, &timeline, *timeline.last().expect("decision grid"))
            .is_err()
    );
    let valid_interior = timeline[2];
    assert!(executable_split_index(&slots, &timeline, valid_interior).is_ok());
    let mut missing_execution_slots = market_slots(
        &plan,
        std::slice::from_ref(&data),
        &portfolio,
        None,
        &RunId::new("run-missing-split-open").expect("run id"),
    )
    .expect("portfolio slots");
    missing_execution_slots[0].execution_bars = missing_execution_slots[0]
        .execution_bars
        .iter()
        .filter(|bar| bar.candle.open_time_utc != valid_interior)
        .cloned()
        .collect::<Vec<_>>()
        .into();
    assert!(executable_split_index(&missing_execution_slots, &timeline, valid_interior).is_err());

    let split = |at| {
        run_portfolio_split_continuous(
            &plan,
            std::slice::from_ref(&data),
            &portfolio,
            None,
            &RunId::new("run-invalid-portfolio-split").expect("run id"),
            100,
            &|| false,
            at,
        )
    };
    let first_observed_close = decision_times[0];
    assert!(split(first_observed_close).is_err());
    let final_observed_close = *decision_times.last().expect("decision grid");
    assert!(validate_split(&plan, final_observed_close).is_err());
    assert!(split(final_observed_close).is_err());
}

#[test]
fn buy_reservation_anticipates_the_cost_adjusted_worst_price() {
    // fee 100bps + price cost 50bps: the reservation must cap the quantity at
    // the tick-rounded, cost-uplifted execution price, not the raw open.
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let mut plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    plan.spec.costs.buy_fee_bps = BasisPoints::new(decimal("100")).expect("fee");
    plan.spec.costs.sell_fee_bps = BasisPoints::new(decimal("100")).expect("fee");
    plan.spec.costs.half_spread_bps = BasisPoints::new(decimal("50")).expect("cost");
    plan.spec.costs.assumption_label = "worst-price reservation fixture".into();
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.80"), ("KRW-XRP", "0.30")],
        "0.80",
        "0.00",
        "0",
        ArbitrationPolicy::Priority,
    );
    let ledger = run(&plan, &[btc, xrp], &spec);
    let buy = ledger
        .fills
        .iter()
        .find(|fill| fill.side == Side::Buy && fill.market.code() == "KRW-BTC")
        .expect("btc buy");
    // fee 100bps = 0.01, price cost 50bps = 0.005:
    // reserved = 800 x 1.015 = 812; worst price = 100 x 1.005 = 100.50;
    // quantity cap = 812 / (100.50 x 1.01) = 7.99960... -> 7.9996 on step.
    assert_eq!(buy.qty.get(), decimal("7.9996"));
    assert_eq!(buy.price.get(), decimal("100.50"));
    // Settled debit stays inside the reservation: 7.9996 x 100.50 x 1.01.
    assert_eq!(
        buy.cash_after.get(),
        decimal("188.000602"),
        "cash after the buy equals the pool minus the reservation-bound debit"
    );
    for mark in &ledger.marks {
        assert!(mark.cash.get() >= Decimal::ZERO);
    }
}

#[test]
fn portfolio_rejects_passive_execution_plans_fail_closed() {
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let mut plan = plan(&["KRW-BTC"], StrategySpec::BuyAndHold);
    plan.spec.execution = ExecutionPolicy::PassiveBuy {
        offset_bps: BasisPoints::new(decimal("10")).expect("offset"),
        penetration_ticks: 1,
        fill_fraction: backcraft_contracts::PassiveFraction::Half,
        ttl_execution_bars: 1,
        participation_cap: Weight::new(Decimal::ONE).expect("cap"),
    };
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.45")],
        "0.70",
        "0.20",
        "0",
        ArbitrationPolicy::Priority,
    );
    let result = run_portfolio(
        &plan,
        std::slice::from_ref(&btc),
        &spec,
        None,
        &RunId::new("run-passive").expect("run id"),
        100,
        &|| false,
    );
    assert!(
        matches!(
            result,
            Err(LabError::InvalidConfig(message))
                if message.contains("passive execution is not supported")
        ),
        "passive plans must fail closed, not run as silent takers"
    );
}

#[test]
fn shared_portfolio_plans_refuse_per_model_execution_and_require_the_mode() {
    // A SHARED_PORTFOLIO plan must not run through per-model backtests...
    let btc = dataset("KRW-BTC", &FLAT_PRICES);
    let mut plan = plan(&["KRW-BTC"], StrategySpec::BuyAndHold);
    plan.spec.capital_mode = Some(backcraft_contracts::CapitalMode::SharedPortfolio);
    let admission = plan.admissions[0].clone();
    let result = run_model(
        &plan,
        std::slice::from_ref(&btc),
        None,
        &RunId::new("run-shared-refusal").expect("run id"),
        &admission,
        1,
        &|| false,
    );
    assert!(
        matches!(&result, Err(LabError::InvalidConfig(message)) if message.contains("portfolio runner")),
        "shared plans refuse the per-model runner: {result:?}"
    );
    // ...and the portfolio runner refuses plans without the explicit mode.
    let mut independent = plan.clone();
    independent.spec.capital_mode = None;
    let spec = portfolio_spec(
        "1000",
        &[("KRW-BTC", "0.45")],
        "0.70",
        "0.20",
        "0",
        ArbitrationPolicy::Priority,
    );
    let result = run_portfolio(
        &independent,
        std::slice::from_ref(&btc),
        &spec,
        None,
        &RunId::new("run-mode-missing").expect("run id"),
        100,
        &|| false,
    );
    assert!(
        matches!(&result, Err(LabError::InvalidConfig(message)) if message.contains("SHARED_PORTFOLIO")),
        "portfolio runner requires the explicit mode: {result:?}"
    );
}

fn setup_completion_costs(plan: &mut ResolvedPlan) {
    plan.spec.capital_mode = Some(backcraft_contracts::CapitalMode::SharedPortfolio);
    plan.spec.initial_cash = quote("300000");
    plan.spec.costs.buy_fee_bps = BasisPoints::new(decimal("5")).expect("fee");
    plan.spec.costs.sell_fee_bps = BasisPoints::new(decimal("5")).expect("fee");
    plan.spec.costs.half_spread_bps = BasisPoints::new(decimal("1")).expect("cost");
    plan.spec.costs.slippage_bps = BasisPoints::new(decimal("2")).expect("cost");
    plan.spec.costs.impact_bps = BasisPoints::new(decimal("1")).expect("cost");
}

fn assert_portfolio_invariants(ledger: &PortfolioLedger) {
    assert_eq!(ledger.status, PortfolioStatus::Completed);
    assert!(!ledger.fills.is_empty(), "Expected fills to execute");

    // Portfolio asset + cash sum equality on every mark
    for mark in &ledger.marks {
        let sum = mark.cash.get() + mark.position_value.get();
        assert_eq!(
            mark.equity.get(),
            sum,
            "Equity must equal cash + position_value at {}: equity={}, sum={}",
            mark.time,
            mark.equity.get(),
            sum
        );
    }

    // Attribution reconciliation
    let total_explained: Decimal = ledger
        .attribution
        .iter()
        .map(|a| a.realized_pnl.get() + a.unrealized_pnl.get() - a.fees.get())
        .sum();
    let portfolio_pnl = ledger.totals.terminal_equity.get() - Decimal::from(300_000);
    let diff = (portfolio_pnl - total_explained).abs();
    assert!(
        diff <= Decimal::new(1, 2),
        "Attribution must reconcile: portfolio_pnl={portfolio_pnl}, explained={total_explained}"
    );
}

#[test]
fn shared_capital_btc_xrp_300k_buy_and_hold_completion_test() {
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "0.50"), ("KRW-XRP", "0.50")],
        "1.00",
        "0.00",
        "0.00",
        ArbitrationPolicy::ProRata,
    );
    let make_datasets = || {
        let mut btc = dataset("KRW-BTC", &FLAT_PRICES);
        let mut xrp = dataset("KRW-XRP", &FLAT_PRICES);
        for obs in &mut btc.observations {
            obs.candle.volume = AssetQuantity::new(Decimal::from(1_000_000)).expect("vol");
        }
        for obs in &mut xrp.observations {
            obs.candle.volume = AssetQuantity::new(Decimal::from(1_000_000)).expect("vol");
        }
        vec![btc, xrp]
    };

    let mut plan1 = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    setup_completion_costs(&mut plan1);
    let run_id = RunId::new("run-bh-1").expect("run id");

    let ledger1 = run_portfolio(&plan1, &make_datasets(), &spec, None, &run_id, 1, &|| false)
        .expect("Buy & Hold execution should succeed");
    assert_portfolio_invariants(&ledger1);

    // Exposure seconds: both assets held for 8 hours (28,800s); totals matches portfolio exposure time
    assert_eq!(ledger1.totals.exposure_seconds, 8 * 3600);
    for a in &ledger1.attribution {
        assert_eq!(a.exposure_seconds, 8 * 3600);
    }

    // Cost drag: price_cost must equal qty * unit_difference (KRW quote cost, not unit delta)
    for fill in &ledger1.fills {
        let unit_diff = fill
            .price_difference_per_unit
            .expect("unit price diff")
            .get();
        let expected_cost = (unit_diff * fill.qty.get()).round_dp(2);
        let actual_cost = fill.price_cost.get();
        assert!(
            (actual_cost - expected_cost).abs() <= Decimal::new(1, 2),
            "fill price_cost ({actual_cost}) must equal qty * unit_diff ({expected_cost})"
        );
    }
    let total_fill_price_cost: Decimal = ledger1.fills.iter().map(|f| f.price_cost.get()).sum();
    assert_eq!(ledger1.totals.price_cost_drag.get(), total_fill_price_cost);

    // Determinism: running again with identical inputs must produce the exact same result
    let ledger2 = run_portfolio(&plan1, &make_datasets(), &spec, None, &run_id, 1, &|| false)
        .expect("Replay should succeed");

    assert_eq!(
        serde_json::to_string(&ledger1).unwrap(),
        serde_json::to_string(&ledger2).unwrap(),
        "Execution must be deterministic"
    );
}

#[test]
fn shared_capital_btc_xrp_300k_s2_completion_test() {
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "0.50"), ("KRW-XRP", "0.50")],
        "1.00",
        "0.00",
        "0.00",
        ArbitrationPolicy::ProRata,
    );
    let prices_btc = [
        "100", "101", "102", "103", "104", "105", "104", "103", "102", "101", "100", "99", "98",
        "97", "96", "95",
    ];
    let prices_xrp = [
        "10", "11", "12", "13", "14", "15", "16", "17", "18", "19", "20", "21", "22", "23", "24",
        "25",
    ];
    let make_datasets = || {
        let mut btc = dataset("KRW-BTC", &prices_btc);
        let mut xrp = dataset("KRW-XRP", &prices_xrp);
        for obs in &mut btc.observations {
            obs.candle.volume = AssetQuantity::new(Decimal::from(1_000_000)).expect("vol");
        }
        for obs in &mut xrp.observations {
            obs.candle.volume = AssetQuantity::new(Decimal::from(1_000_000)).expect("vol");
        }
        vec![btc, xrp]
    };

    let strategy_s2 = StrategySpec::S2 {
        entry_length: 2,
        exit_length: 2,
    };
    let mut plan_s2 = plan(&["KRW-BTC", "KRW-XRP"], strategy_s2);
    setup_completion_costs(&mut plan_s2);
    plan_s2.spec.range =
        UtcRange::new(time("2025-01-01T04:00:00Z"), time("2025-01-01T14:00:00Z")).expect("range");
    plan_s2.spec.terminal_policy = TerminalPolicy::MarkToMarket;

    let run_id = RunId::new("run-s2-1").expect("run id");

    let ledger1 = run_portfolio(&plan_s2, &make_datasets(), &spec, None, &run_id, 1, &|| {
        false
    })
    .expect("S2 execution should succeed");
    assert_portfolio_invariants(&ledger1);

    // Determinism: running again produces identical ledger
    let ledger2 = run_portfolio(&plan_s2, &make_datasets(), &spec, None, &run_id, 1, &|| {
        false
    })
    .expect("S2 replay should succeed");

    assert_eq!(
        serde_json::to_string(&ledger1).unwrap(),
        serde_json::to_string(&ledger2).unwrap(),
        "S2 execution must be deterministic"
    );
}

#[test]
fn single_market_portfolio_and_engine_reconcile_fills_fees_and_terminal_equity() {
    let mut btc = dataset("KRW-BTC", &FLAT_PRICES);
    for obs in &mut btc.observations {
        obs.candle.volume = AssetQuantity::new(Decimal::from(1_000_000)).expect("vol");
    }
    let datasets = vec![btc];

    let mut engine_plan = plan(&["KRW-BTC"], StrategySpec::BuyAndHold);
    engine_plan.spec.capital_mode = None;
    engine_plan.spec.initial_cash = quote("300000");
    engine_plan.spec.costs.buy_fee_bps = BasisPoints::new(decimal("5")).expect("fee");
    engine_plan.spec.costs.sell_fee_bps = BasisPoints::new(decimal("5")).expect("fee");
    engine_plan.spec.costs.half_spread_bps = BasisPoints::new(decimal("0")).expect("cost");
    engine_plan.spec.costs.slippage_bps = BasisPoints::new(decimal("2")).expect("cost");
    engine_plan.spec.costs.impact_bps = BasisPoints::new(decimal("0")).expect("cost");

    let run_id = RunId::new("run-diff-eq").expect("run id");
    let admission = engine_plan.admissions[0].clone();
    let model_ledger = run_model(
        &engine_plan,
        &datasets,
        None,
        &run_id,
        &admission,
        1,
        &|| false,
    )
    .expect("single-market engine run should succeed");

    let mut portfolio_plan = engine_plan;
    portfolio_plan.spec.capital_mode = Some(backcraft_contracts::CapitalMode::SharedPortfolio);
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "1.00")],
        "1.00",
        "0.00",
        "0.00",
        ArbitrationPolicy::Priority,
    );
    let portfolio_ledger =
        run_portfolio(&portfolio_plan, &datasets, &spec, None, &run_id, 1, &|| {
            false
        })
        .expect("single-market portfolio run should succeed");

    assert_eq!(
        model_ledger.fills.len(),
        portfolio_ledger.fills.len(),
        "single-market fill count must match between engine and portfolio"
    );
    for (engine_fill, port_fill) in model_ledger.fills.iter().zip(&portfolio_ledger.fills) {
        assert_eq!(engine_fill.side, port_fill.side);
        assert_eq!(engine_fill.price, port_fill.price);
        assert_eq!(engine_fill.qty, port_fill.qty);
        assert_eq!(engine_fill.notional, port_fill.notional);
        assert_eq!(engine_fill.fee, port_fill.fee);
    }
    let engine_terminal_equity = model_ledger
        .account_marks
        .last()
        .expect("engine terminal mark")
        .equity;
    assert_eq!(
        engine_terminal_equity, portfolio_ledger.totals.terminal_equity,
        "single-market terminal equity must match exactly between engine and portfolio"
    );
}

#[test]
fn single_market_portfolio_and_engine_reconcile_oco_protection_fills_and_equity() {
    let mut btc = dataset("KRW-BTC", &FLAT_PRICES);
    for (idx, obs) in btc.observations.iter_mut().enumerate() {
        obs.candle.volume = AssetQuantity::new(Decimal::from(1_000_000)).expect("vol");
        // Intrabar wick drops 10% on bar 5 (breaching the 5% hard stop-loss even
        // though close recovers to open), proving causal intrabar OCO parity.
        if idx == 5 {
            let drop_low = obs
                .candle
                .open
                .get()
                .checked_mul(decimal("0.90"))
                .expect("drop");
            obs.candle.low = PriceKrw::new(drop_low).expect("low");
        }
    }
    let datasets = vec![btc];

    let mut engine_plan = plan(&["KRW-BTC"], StrategySpec::BuyAndHold);
    engine_plan.spec.capital_mode = None;
    engine_plan.spec.initial_cash = quote("300000");
    engine_plan.spec.protection = Some(backcraft_contracts::PositionProtectionPolicy {
        hard_stop_loss_bps: Some(500),
        reentry_cooldown_bars: None,
        take_profit_bps: Some(1_500),
        trailing_stop_bps: None,
        intrabar_path: backcraft_contracts::IntrabarPathPolicy::PessimisticFirst,
    });

    let run_id = RunId::new("run-prot-eq").expect("run id");
    let admission = engine_plan.admissions[0].clone();
    let model_ledger = run_model(
        &engine_plan,
        &datasets,
        None,
        &run_id,
        &admission,
        1,
        &|| false,
    )
    .expect("single-market engine protection run should succeed");

    let mut portfolio_plan = engine_plan;
    portfolio_plan.spec.capital_mode = Some(backcraft_contracts::CapitalMode::SharedPortfolio);
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "1.00")],
        "1.00",
        "0.00",
        "0.00",
        ArbitrationPolicy::Priority,
    );
    let portfolio_ledger =
        run_portfolio(&portfolio_plan, &datasets, &spec, None, &run_id, 1, &|| {
            false
        })
        .expect("single-market portfolio protection run should succeed");

    assert!(
        model_ledger.fills.len() >= 2,
        "protection stop-loss must trigger an exit fill before rehearing"
    );
    assert_eq!(
        model_ledger.fills.len(),
        portfolio_ledger.fills.len(),
        "protection fill count must match between engine and portfolio"
    );
    for (engine_fill, port_fill) in model_ledger.fills.iter().zip(&portfolio_ledger.fills) {
        assert_eq!(engine_fill.side, port_fill.side);
        assert_eq!(engine_fill.price, port_fill.price);
        assert_eq!(engine_fill.qty, port_fill.qty);
        assert_eq!(engine_fill.notional, port_fill.notional);
        assert_eq!(engine_fill.fee, port_fill.fee);
    }
    let engine_terminal_equity = model_ledger
        .account_marks
        .last()
        .expect("engine terminal mark")
        .equity;
    assert_eq!(
        engine_terminal_equity, portfolio_ledger.totals.terminal_equity,
        "terminal equity under OCO protection must match between engine and portfolio"
    );
}

#[test]
fn portfolio_execution_constraints_match_enforced_v1_guards() {
    let constraints = execution_constraints();
    assert_eq!(
        constraints.fill_model,
        backcraft_contracts::PortfolioFillModel::NextBarOpen
    );
    assert_eq!(constraints.configured_latency_bars, 0);
    assert!(!constraints.passive_limit_supported);

    let datasets = vec![dataset("KRW-BTC", &FLAT_PRICES)];
    let spec = portfolio_spec(
        "100000",
        &[("KRW-BTC", "1.00")],
        "1.00",
        "0.00",
        "0.00",
        ArbitrationPolicy::Priority,
    );
    let run_id = RunId::new("run-constraints-guard").expect("run id");

    let mut nonzero_latency = plan(&["KRW-BTC"], StrategySpec::BuyAndHold);
    nonzero_latency.spec.latency_ms = 1_000;
    assert!(matches!(
        run_portfolio(&nonzero_latency, &datasets, &spec, None, &run_id, 1, &|| false),
        Err(LabError::InvalidConfig(msg)) if msg.contains("zero configured latency")
    ));

    let mut passive_limit = plan(&["KRW-BTC"], StrategySpec::BuyAndHold);
    passive_limit.spec.execution = backcraft_contracts::ExecutionPolicy::PassiveLimit {
        buy_offset_bps: BasisPoints::new(decimal("5")).expect("bps"),
        sell_offset_bps: BasisPoints::new(decimal("5")).expect("bps"),
        penetration_ticks: 1,
        fill_fraction: backcraft_contracts::PassiveFraction::Full,
        ttl_execution_bars: 1,
        participation_cap: Weight::new(Decimal::ONE).expect("cap"),
    };
    assert!(matches!(
        run_portfolio(&passive_limit, &datasets, &spec, None, &run_id, 1, &|| false),
        Err(LabError::InvalidConfig(msg)) if msg.contains("passive execution is not supported")
    ));
}
