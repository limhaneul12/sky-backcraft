//! A decision whose target the held position already meets creates no order.

use super::run_model;
use super::test_support::{amount, buy_and_hold_fixture, decimal, price, qty, time};
use backcraft_contracts::{
    BasisPoints, CandleInterval, CandleObservation, CandleRecord, ContentHash, CostPolicy,
    DatasetSnapshot, ExecutionPolicy, ModelAdmission, ModelLedger, ObservationId, OrderStatus,
    ReasonCode, ResolvedPlan, RunId, SignalOutcome, TickBand, UtcRange, Weight,
};

/// KRW-BTC daily opens and closes, 2026-10-04..2026-10-11.
const DAILY_OPEN_CLOSE: [(&str, &str, &str); 8] = [
    ("2026-10-04T00:00:00Z", "115216000", "116868000"),
    ("2026-10-05T00:00:00Z", "116900000", "115998000"),
    ("2026-10-06T00:00:00Z", "116000000", "115969000"),
    ("2026-10-07T00:00:00Z", "115969000", "113548000"),
    ("2026-10-08T00:00:00Z", "113548000", "112360000"),
    ("2026-10-09T00:00:00Z", "112360000", "113001000"),
    ("2026-10-10T00:00:00Z", "113001000", "113082000"),
    ("2026-10-11T00:00:00Z", "113087000", "113364000"),
];

fn daily(open_at: &str, open: &str, close: &str) -> CandleObservation {
    let open_time = time(open_at);
    let open_price = price(open);
    let close_price = price(close);
    CandleObservation {
        id: ObservationId::new(format!("d1-{}", &open_at[..10])).expect("fixture observation id"),
        candle: CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::D1,
            open_time_utc: open_time,
            close_time_utc: time(&(open_time.0 + chrono::Duration::days(1)).to_rfc3339()),
            open: open_price,
            high: price(&open_price.get().max(close_price.get()).to_string()),
            low: price(&open_price.get().min(close_price.get()).to_string()),
            close: close_price,
            volume: qty("1000"),
            quote_turnover: amount("115000000000"),
            completed: true,
        },
        content_digest: ContentHash::of_bytes(open_at.as_bytes()),
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    }
}

fn bps(value: &str) -> BasisPoints {
    BasisPoints::new(decimal(value)).expect("fixture bps")
}

/// The reported backtest (DEFECTS.md A): buy and hold on daily KRW-BTC with
/// 2x costs, a 1% participation cap, a 5,000 KRW minimum order and a 1e-8
/// quantity step, from `initial_cash`.
fn held_target_fixture(
    initial_cash: &str,
) -> (ResolvedPlan, DatasetSnapshot, ModelAdmission, RunId) {
    let (mut plan, mut dataset, admission, run_id, _) = buy_and_hold_fixture();
    let range = UtcRange::new(time("2026-10-05T00:00:00Z"), time("2026-10-12T00:00:00Z"))
        .expect("fixture range");
    dataset.observations = DAILY_OPEN_CLOSE
        .iter()
        .map(|(open_at, open, close)| daily(open_at, open, close))
        .collect();
    dataset.manifest.request.range = range;
    dataset.manifest.request.data_resolution = CandleInterval::D1;
    dataset.manifest.coverage =
        UtcRange::new(time("2026-10-04T00:00:00Z"), time("2026-10-12T00:00:00Z"))
            .expect("fixture coverage");
    dataset.manifest.row_count = dataset.observations.len() as u64;
    dataset.manifest.semantic_digest = ContentHash::of_bytes(b"held-target-daily");
    plan.dataset_digests[0].1 = dataset.manifest.semantic_digest.clone();
    plan.spec.range = range;
    plan.spec.decision_interval = CandleInterval::D1;
    plan.spec.execution_resolution = CandleInterval::D1;
    plan.spec.initial_cash = amount(initial_cash);
    plan.spec.costs = CostPolicy {
        buy_fee_bps: bps("5"),
        sell_fee_bps: bps("5"),
        maker_fee_bps: bps("5"),
        half_spread_bps: bps("2"),
        slippage_bps: bps("4"),
        impact_bps: bps("0"),
        assumption_label: "Scenario 2x".into(),
        dynamic: None,
    };
    plan.spec.execution = ExecutionPolicy::NextBarOpen {
        participation_cap: Weight::new(decimal("0.01")).expect("fixture cap"),
    };
    let rules = &mut plan.spec.market_rules;
    rules.valid_range = UtcRange::new(time("2026-01-01T00:00:00Z"), time("2026-12-31T00:00:00Z"))
        .expect("fixture rule range");
    rules.observed_at = time("2026-01-01T00:00:00Z");
    rules.min_notional = amount("5000");
    rules.quantity_step = qty("0.00000001");
    rules.ticks = vec![TickBand {
        lower_bound: amount("0"),
        tick: price("1000"),
    }];
    (plan, dataset, admission, run_id)
}

fn run_held_target(initial_cash: &str) -> ModelLedger {
    let (plan, dataset, admission, run_id) = held_target_fixture(initial_cash);
    run_model(&plan, &[dataset], &run_id, &admission, 1, &|| false)
        .expect("held-target fixture executes")
}

#[test]
fn a_met_target_creates_no_order_and_a_first_entry_rejection_stays() {
    // The entry is the only order: partly filled for want of cash, then
    // cancelled. On every later bar the remaining delta is below one
    // quantity step: no order, and the decision is NO_ACTION.
    let held = run_held_target("1000000");
    assert_eq!(held.fills.len(), 1);
    let orders: Vec<_> = held.orders.iter().map(|order| order.status).collect();
    assert_eq!(orders, [OrderStatus::Cancelled], "{:#?}", held.orders);
    assert_eq!(held.order_events.len(), 3);
    let outcomes: Vec<_> = held.signals.iter().map(|signal| signal.outcome).collect();
    assert_eq!(
        outcomes,
        [
            SignalOutcome::Executed,
            SignalOutcome::NoAction,
            SignalOutcome::NoAction,
            SignalOutcome::NoAction,
            SignalOutcome::NoAction,
            SignalOutcome::NoAction,
            SignalOutcome::NoAction,
        ]
    );

    // One KRW cannot pay the minimum order and nothing is held: each
    // decision has no cash, and no order is recorded or rejected.
    let first_entry = run_held_target("1");
    assert!(first_entry.fills.is_empty());
    assert!(first_entry.orders.is_empty() && first_entry.order_events.is_empty());
    assert!(
        first_entry
            .signals
            .iter()
            .all(|signal| signal.outcome == SignalOutcome::CapitalBlocked)
    );

    // Dust below one step under a flat target is not a met target: the
    // episode cannot close, and the rejection says why.
    let (plan, ..) = held_target_fixture("1000000");
    let mut dust = super::accounting::Account::new(amount("1000000"));
    dust.reserve(amount("0.5845")).expect("reserve dust cost");
    dust.apply_fill(
        backcraft_contracts::Side::Buy,
        price("116900000"),
        qty("0.000000005"),
        amount("0"),
        amount("0.5845"),
    )
    .expect("dust fill");
    let decision = super::execution::plan_market_request(
        &dust,
        Weight::new(decimal("0")).expect("flat target"),
        price("116000000"),
        &plan.spec.costs,
        &plan.spec.market_rules,
    )
    .expect("dust sell plan");
    assert!(decision.fill.is_none() && !decision.target_met);
    assert_eq!(decision.reason, ReasonCode::QuantityRoundedToZero);
}

/// 3,000 KRW buys whole quantity steps but not the 5,000 KRW minimum order:
/// on every bar that is no cash, not an order the market rejected.
#[test]
fn cash_below_the_minimum_order_is_capital_blocked_without_orders() {
    let ledger = run_held_target("3000");
    assert!(ledger.signals.len() >= 2);
    assert!(
        ledger.orders.is_empty() && ledger.order_events.is_empty(),
        "{:#?}",
        ledger.orders
    );
    assert!(
        ledger
            .signals
            .iter()
            .all(|signal| signal.outcome == SignalOutcome::CapitalBlocked
                && signal.reasons.contains(&ReasonCode::CapitalBlocked))
    );
}

/// A sell worth less than the minimum order is rejected: 0.6 bought at
/// 10,000 is worth 4,200 at 7,000, so the exit is refused and the dust stays.
#[test]
fn a_sell_below_the_minimum_order_is_rejected_and_the_position_stays() {
    use backcraft_contracts::{
        BoolExpr, CompareOp, NumericExpr, PolicyIndicator, PolicyIndicatorKind, PolicyRule,
        PolicySignalExpiry, PolicyTarget, RulesProgram, Side, StrategyKind,
    };
    let rule = |id: &str, comparison, threshold: f64, weight: f64| PolicyRule {
        id: id.into(),
        condition: BoolExpr::Compare {
            comparison,
            left: NumericExpr::Indicator { id: "close".into() },
            right: NumericExpr::Constant { value: threshold },
        },
        target: PolicyTarget::Weight {
            value: NumericExpr::Constant { value: weight },
        },
    };
    let policy = crate::policy_engine::test_support::revision_for(
        RulesProgram {
            indicators: vec![PolicyIndicator {
                id: "close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: None,
                source_market: None,
            }],
            states: Vec::new(),
            rules: vec![
                rule("exit", CompareOp::Lte, 7_500.0, 0.0),
                rule("enter", CompareOp::Gte, 9_500.0, 0.6),
            ],
            fallback: PolicyTarget::Hold,
            signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
            condition_roles: Vec::new(),
        },
        "dust-exit",
    );
    let (mut plan, mut dataset, mut admission, run_id, _) = buy_and_hold_fixture();
    let observation = super::test_support::observation;
    dataset.observations = vec![
        observation("prior", "2025-01-01T23:00:00Z", "10000", "10000"),
        observation("first", "2025-01-02T00:00:00Z", "10000", "7000"),
        observation("second", "2025-01-02T01:00:00Z", "7000", "7000"),
    ];
    plan.spec.initial_cash = amount("10000");
    plan.spec.market_rules.min_notional = amount("5000");
    plan.spec.schema_version = "2.0".into();
    plan.spec.policy_selections = vec![policy.reference.clone()];
    admission.strategy = StrategyKind::Other;
    admission.policy_ref = Some(policy.reference.clone());
    plan.policy_revisions = vec![policy];
    plan.admissions = vec![admission.clone()];

    let ledger = run_model(&plan, &[dataset], &run_id, &admission, 1, &|| false)
        .expect("a refused exit is a completed economic outcome");
    assert_eq!(ledger.fills.len(), 1, "{:#?}", ledger.fills);
    assert_eq!(ledger.fills[0].side, Side::Buy);
    assert!(ledger.signals.iter().any(|signal| {
        signal.intended_side == Some(Side::Sell) && signal.outcome == SignalOutcome::RuleBlocked
    }));
    let terminal = ledger.account_marks.last().expect("terminal mark");
    assert_eq!(terminal.state.qty.get(), decimal("0.6"));
}
