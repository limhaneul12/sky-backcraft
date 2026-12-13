use super::*;
use backcraft_contracts::{
    AssetQuantity, BasisPoints, BoolExpr, CandleInterval, CandleObservation, CandleRecord,
    CompareOp, CostPolicy, FrozenPolicyRevision, IntrabarPathPolicy, MarketId, MarketRuleSnapshot,
    NumericExpr, ObservationId, PolicyDefinition, PolicyId, PolicyIndicator, PolicyIndicatorKind,
    PolicyOrigin, PolicyProgram, PolicyRevisionId, PolicyRevisionRef, PolicyRule,
    PolicySignalExpiry, PolicyTarget, PositionProtectionPolicy, PriceKrw, QuoteAmount,
    RuleProvenance, RuleSnapshotId, RulesProgram, StrategyKind, TickBand, UtcRange, UtcTimestamp,
    Weight,
};
use chrono::Duration;
use rust_decimal::Decimal;
use std::collections::BTreeMap;

fn ts(rfc3339: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(rfc3339).expect("valid rfc3339")
}

fn dec(value: &str) -> Decimal {
    Decimal::from_str_exact(value).expect("valid decimal")
}

fn quote(value: &str) -> QuoteAmount {
    QuoteAmount::new(dec(value)).expect("quote")
}

fn price(value: &str) -> PriceKrw {
    PriceKrw::new(dec(value)).expect("price")
}

fn bps(value: &str) -> BasisPoints {
    BasisPoints::new(dec(value)).expect("bps")
}

fn weight(value: &str) -> Weight {
    Weight::new(dec(value)).expect("weight")
}

fn market() -> MarketId {
    MarketId::parse_upbit("KRW-BTC").expect("market")
}

fn make_bar(
    base_open: UtcTimestamp,
    hour_offset: i64,
    open_p: &str,
    high_p: &str,
    low_p: &str,
    close_p: &str,
) -> CandleObservation {
    let open_time = UtcTimestamp(
        base_open
            .0
            .checked_add_signed(Duration::hours(hour_offset))
            .expect("open"),
    );
    let close_time = UtcTimestamp(
        open_time
            .0
            .checked_add_signed(Duration::hours(1))
            .expect("close"),
    );
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::H1,
        open_time_utc: open_time,
        close_time_utc: close_time,
        open: price(open_p),
        high: price(high_p),
        low: price(low_p),
        close: price(close_p),
        volume: AssetQuantity::new(dec("100000")).expect("volume"),
        quote_turnover: quote("1000000000"),
        completed: true,
    };
    CandleObservation {
        id: ObservationId::from_seed(&format!("parity-bar-{hour_offset}-{close_p}-{low_p}")),
        content_digest: ContentHash::of_value(&candle).expect("candle digest"),
        candle,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    }
}

fn flat_bar(base_open: UtcTimestamp, hour_offset: i64, p: &str) -> CandleObservation {
    make_bar(base_open, hour_offset, p, p, p, p)
}

fn rules_policy(name: &str, program: RulesProgram) -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: name.into(),
        description: "deterministic parity test policy".into(),
        program: PolicyProgram::Rules { program },
    };
    let digest = ContentHash::of_value(&definition).expect("policy digest");
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new(format!("policy-{name}")).expect("policy id"),
            revision_id: PolicyRevisionId::new(format!("rev-{name}-1")).expect("rev id"),
            definition_digest: digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    }
}

fn always_long_policy(target_w: f64) -> FrozenPolicyRevision {
    rules_policy(
        "always-long",
        RulesProgram {
            indicators: vec![PolicyIndicator {
                id: "close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: None,
                source_market: None,
            }],
            states: Vec::new(),
            rules: vec![PolicyRule {
                id: "enter-always".into(),
                condition: BoolExpr::Compare {
                    comparison: CompareOp::Gt,
                    left: NumericExpr::Indicator { id: "close".into() },
                    right: NumericExpr::Constant { value: 0.0 },
                },
                target: PolicyTarget::Weight {
                    value: NumericExpr::Constant { value: target_w },
                },
            }],
            fallback: PolicyTarget::Hold,
            signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
            condition_roles: Vec::new(),
        },
    )
}

fn threshold_entry_exit_policy(buy_gte: f64, sell_lte: f64, target_w: f64) -> FrozenPolicyRevision {
    rules_policy(
        "threshold-entry-exit",
        RulesProgram {
            indicators: vec![PolicyIndicator {
                id: "close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: None,
                source_market: None,
            }],
            states: Vec::new(),
            rules: vec![
                PolicyRule {
                    id: "exit-low".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Lte,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Constant { value: sell_lte },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 0.0 },
                    },
                },
                PolicyRule {
                    id: "enter-high".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gte,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Constant { value: buy_gte },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: target_w },
                    },
                },
            ],
            fallback: PolicyTarget::Hold,
            signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
            condition_roles: Vec::new(),
        },
    )
}

fn base_scenario(
    policy: FrozenPolicyRevision,
    warmup_bars: Vec<CandleObservation>,
    evaluation_bars: Vec<CandleObservation>,
    initial_cash: &str,
    min_notional: &str,
    fee_bps: &str,
) -> ParityScenario {
    let start = warmup_bars
        .first()
        .or_else(|| evaluation_bars.first())
        .expect("bar")
        .candle
        .open_time_utc;
    let end = evaluation_bars.last().expect("last").candle.close_time_utc;
    let valid_range = UtcRange::new(start, end).expect("valid range");
    let fee = bps(fee_bps);
    ParityScenario {
        market: market(),
        decision_interval: CandleInterval::H1,
        policy,
        warmup_bars,
        evaluation_bars,
        initial_cash: quote(initial_cash),
        costs: CostPolicy {
            buy_fee_bps: fee,
            sell_fee_bps: fee,
            maker_fee_bps: fee,
            half_spread_bps: bps("0"),
            slippage_bps: bps("0"),
            impact_bps: bps("0"),
            assumption_label: "deterministic parity fixture".into(),
            dynamic: None,
        },
        market_rules: MarketRuleSnapshot {
            id: RuleSnapshotId::new("parity-rules").expect("rules id"),
            provenance: RuleProvenance::ExplicitScenario,
            valid_range,
            observed_at: start,
            source_refs: vec!["synthetic-parity-fixture".into()],
            assumption_label: "upbit krw spot parity fixture".into(),
            min_notional: quote(min_notional),
            quantity_step: AssetQuantity::new(dec("0.0001")).expect("step"),
            ticks: vec![TickBand {
                lower_bound: quote("0"),
                tick: price("1"),
            }],
            fee_schedule: None,
            trading_state: None,
            maintenance_windows: Vec::new(),
        },
        participation_cap: weight("1"),
        protection: None,
        active_from: None,
        active_until: None,
        live_fill_delay_bars: BTreeMap::new(),
        build_identity: Some(ParityBuildIdentity {
            git_revision: "30e200c".into(),
            source_sha256: "source-hash-parity-v1".into(),
            lockfile_sha256: "lockfile-hash-parity-v1".into(),
            toolchain: "1.98.0".into(),
        }),
    }
}

#[test]
fn parity_report_digest_is_reproducible_for_identical_inputs_and_build_version() {
    let base = ts("2025-01-01T00:00:00Z");
    let eval = vec![
        flat_bar(base, 0, "10000"),
        flat_bar(base, 1, "10000"),
        flat_bar(base, 2, "12000"),
        flat_bar(base, 3, "8000"),
        flat_bar(base, 4, "8000"),
    ];
    let scenario = base_scenario(
        threshold_entry_exit_policy(10_000.0, 9_000.0, 0.5),
        Vec::new(),
        eval,
        "100000",
        "5000",
        "0",
    );

    let first = evaluate_three_lane_parity(&scenario).expect("first parity run");
    let second = evaluate_three_lane_parity(&scenario).expect("second parity run");
    assert_eq!(first.parity_report_digest, second.parity_report_digest);
    assert_eq!(first, second);
    assert_eq!(first.unexplained_difference_count, 0);

    // Changing build identity must change parity_report_digest deterministically.
    let mut different_build = scenario;
    different_build
        .build_identity
        .as_mut()
        .expect("build")
        .git_revision = "9999999".into();
    let third = evaluate_three_lane_parity(&different_build).expect("third parity run");
    assert_ne!(first.parity_report_digest, third.parity_report_digest);
}

#[test]
fn scenario_a_missing_candle_feed_gap_fails_closed_across_all_three_lanes() {
    let base = ts("2025-01-01T00:00:00Z");
    // Policy with 2-bar SMA requires 1 pre-evaluation warmup bar (hour 0); hour 1 is missing
    // before evaluation bar 0 (hour 2), so ALL three lanes must fail closed immediately.
    let sma2_policy = rules_policy(
        "sma2-gap-check",
        RulesProgram {
            indicators: vec![PolicyIndicator {
                id: "sma2".into(),
                indicator: PolicyIndicatorKind::Sma { window: 2 },
                source_interval: None,
                source_market: None,
            }],
            states: Vec::new(),
            rules: vec![PolicyRule {
                id: "enter-sma".into(),
                condition: BoolExpr::Compare {
                    comparison: CompareOp::Gt,
                    left: NumericExpr::Indicator { id: "sma2".into() },
                    right: NumericExpr::Constant { value: 0.0 },
                },
                target: PolicyTarget::Weight {
                    value: NumericExpr::Constant { value: 0.5 },
                },
            }],
            fallback: PolicyTarget::Hold,
            signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
            condition_roles: Vec::new(),
        },
    );
    let warmup = vec![flat_bar(base, 0, "10000")];
    let gapped_at_start = vec![flat_bar(base, 2, "10000"), flat_bar(base, 3, "10000")];
    let scenario_immediate =
        base_scenario(sma2_policy, warmup, gapped_at_start, "100000", "5000", "0");
    let immediate_report =
        evaluate_three_lane_parity(&scenario_immediate).expect("immediate gap report");
    assert_eq!(immediate_report.unexplained_difference_count, 0);
    assert_eq!(immediate_report.differences.len(), 0);
    assert_eq!(
        immediate_report.steps[0].backtest.status,
        ParityLaneStepStatus::BlockedGap
    );
    assert_eq!(
        immediate_report.steps[0].paper.status,
        ParityLaneStepStatus::BlockedGap
    );
    assert_eq!(
        immediate_report.steps[0].live_replay.status,
        ParityLaneStepStatus::BlockedGap
    );

    // Case 2: Mid-session gap (hour 0 -> hour 1 ok, hour 2 MISSING, hour 3 -> hour 4).
    let mid_gapped = vec![
        flat_bar(base, 0, "10000"),
        flat_bar(base, 1, "10000"),
        flat_bar(base, 3, "10000"),
        flat_bar(base, 4, "10000"),
    ];
    let scenario_mid = base_scenario(
        always_long_policy(0.5),
        Vec::new(),
        mid_gapped,
        "100000",
        "5000",
        "0",
    );
    let mid_report = evaluate_three_lane_parity(&scenario_mid).expect("mid-session gap report");
    assert_eq!(
        mid_report.unexplained_difference_count, 0,
        "mid-session gap must produce zero unexplained differences: {:?}",
        mid_report.differences
    );
    // At and after the gap (bar_index >= 2), ALL three lanes fail closed with zero fills.
    for step in &mid_report.steps[2..] {
        assert_eq!(step.backtest.status, ParityLaneStepStatus::BlockedGap);
        assert_eq!(step.paper.status, ParityLaneStepStatus::BlockedGap);
        assert_eq!(step.live_replay.status, ParityLaneStepStatus::BlockedGap);
        assert!(!step.backtest.order_admissible);
        assert!(!step.paper.order_admissible);
        assert!(!step.live_replay.order_admissible);
    }
    assert!(mid_report.differences.iter().all(|diff| {
        diff.kind == ParityDifferenceKind::IntentionalConservative
            && matches!(
                diff.code,
                ParityDifferenceCode::BacktestOfflineRangeGapAdmission
                    | ParityDifferenceCode::PaperAwaitingExecutionBarGapFence
            )
    }));
}

#[test]
fn scenario_b_bar_boundary_contiguous_entry_hold_exit_matches_all_six_axes() {
    let base = ts("2025-01-01T00:00:00Z");
    // 50 bps fee = 0.005; clean 100,000 KRW cash, 10,000 KRW price, target 0.50:
    // Exact post-fee buy sizing:
    //   Backtest/Paper: desired_notional = 0.5 * 100,000 / (1 + 0.5 * 0.005) = 50,000 / 1.0025 -> let's use 0 bps here
    //   and also verify non-zero fee with clean 1.00 target below!
    let eval = vec![
        flat_bar(base, 0, "10000"), // bar 0 close 01:00 -> BUY 0.5 (50,000 KRW = 5.0 BTC @ 10,000)
        flat_bar(base, 1, "10000"), // bar 1 open 01:00 fills BUY; close 02:00 -> HOLD
        flat_bar(base, 2, "8000"),  // bar 2 close 03:00 -> SELL to 0.0 (5.0 BTC @ 8,000)
        flat_bar(base, 3, "8000"),  // bar 3 open 03:00 fills SELL; close 04:00 -> HOLD
        flat_bar(base, 4, "8000"),  // terminal execution bar
    ];
    let scenario = base_scenario(
        threshold_entry_exit_policy(10_000.0, 8_500.0, 0.5),
        Vec::new(),
        eval,
        "100000",
        "5000",
        "0",
    );
    let report = evaluate_three_lane_parity(&scenario).expect("bar boundary parity");
    assert_eq!(report.unexplained_difference_count, 0);
    assert_eq!(
        report.differences.len(),
        0,
        "clean bar-boundary entry/hold/exit must match identically across all 6 axes: {:?}",
        report.differences
    );
    // Bar 0: exact entry at bar 1 open (01:00Z)
    assert_eq!(report.steps[0].backtest.signal, ParitySignal::Buy);
    assert_eq!(report.steps[0].backtest.executed_quantity.get(), dec("5"));
    assert_eq!(
        report.steps[0].backtest.execution_time,
        Some(ts("2025-01-01T01:00:00Z"))
    );
    assert_eq!(
        report.steps[0].backtest.execution_price,
        Some(price("10000"))
    );
    // Bar 2: exact exit at bar 3 open (03:00Z)
    assert_eq!(report.steps[2].backtest.signal, ParitySignal::Sell);
    assert_eq!(report.steps[2].backtest.executed_quantity.get(), dec("5"));
    assert_eq!(
        report.steps[2].backtest.execution_time,
        Some(ts("2025-01-01T03:00:00Z"))
    );
    assert_eq!(
        report.steps[2].backtest.execution_price,
        Some(price("8000"))
    );
}

#[test]
fn scenario_c_exchange_min_total_krw_blocks_orders_identically_across_lanes() {
    let base = ts("2025-01-01T00:00:00Z");
    // Initial cash = 4,000 KRW < Upbit min_total_krw = 5,000 KRW -> BUY signal is inadmissible.
    let eval = vec![
        flat_bar(base, 0, "10000"),
        flat_bar(base, 1, "10000"),
        flat_bar(base, 2, "10000"),
    ];
    let scenario = base_scenario(
        always_long_policy(1.0),
        Vec::new(),
        eval,
        "4000",
        "5000",
        "5", // 5 bps = 0.0005
    );
    let report = evaluate_three_lane_parity(&scenario).expect("min_total parity");
    assert_eq!(report.unexplained_difference_count, 0);
    assert_eq!(report.differences.len(), 0);
    for step in &report.steps {
        assert_eq!(step.backtest.signal, ParitySignal::Buy);
        assert_eq!(step.paper.signal, ParitySignal::Buy);
        assert_eq!(step.live_replay.signal, ParitySignal::Buy);
        assert!(!step.backtest.order_admissible);
        assert!(!step.paper.order_admissible);
        assert!(!step.live_replay.order_admissible);
        assert_eq!(step.backtest.executed_quantity.get(), Decimal::ZERO);
        assert_eq!(step.paper.executed_quantity.get(), Decimal::ZERO);
        assert_eq!(step.live_replay.executed_quantity.get(), Decimal::ZERO);
        assert_eq!(
            step.live_replay.admission_reason.as_deref(),
            Some("BELOW_MIN_TOTAL")
        );
    }
}

#[test]
fn scenario_d_residual_dust_balance_blocks_exit_identically_across_lanes() {
    let base = ts("2025-01-01T00:00:00Z");
    // Initial cash = 10,000 KRW, min_total_krw = 5,000 KRW, fee = 0 bps:
    // - Bar 0 (close 10,000): BUY target 0.60 -> 6,000 KRW >= 5,000 KRW -> buys 0.6 BTC @ 10,000.
    // - Bar 1 (open 10,000, close 7,000): 0.6 BTC is now worth 4,200 KRW < 5,000 KRW (residual dust!).
    //   Strategy signals SELL (target 0.0), and ALL THREE lanes reject the sub-min_total dust exit.
    let eval = vec![
        flat_bar(base, 0, "10000"),
        make_bar(base, 1, "10000", "10000", "7000", "7000"),
        flat_bar(base, 2, "7000"),
    ];
    let scenario = base_scenario(
        threshold_entry_exit_policy(9_500.0, 7_500.0, 0.6),
        Vec::new(),
        eval,
        "10000",
        "5000",
        "0",
    );
    let report = evaluate_three_lane_parity(&scenario).expect("residual dust parity");
    assert_eq!(report.unexplained_difference_count, 0);
    assert_eq!(
        report.differences.len(),
        0,
        "residual dust scenario must agree across all 3 lanes: {:?}",
        report.differences
    );
    // Bar 0: initial 6,000 KRW buy executes cleanly.
    assert!(report.steps[0].backtest.order_admissible);
    assert_eq!(report.steps[0].backtest.executed_quantity.get(), dec("0.6"));
    // Bar 1: 4,200 KRW dust exit is rejected identically on Backtest, Paper, and Live.
    assert_eq!(report.steps[1].backtest.signal, ParitySignal::Sell);
    assert_eq!(report.steps[1].paper.signal, ParitySignal::Sell);
    assert_eq!(report.steps[1].live_replay.signal, ParitySignal::Sell);
    assert!(!report.steps[1].backtest.order_admissible);
    assert!(!report.steps[1].paper.order_admissible);
    assert!(!report.steps[1].live_replay.order_admissible);
    assert_eq!(
        report.steps[1].backtest.executed_quantity.get(),
        Decimal::ZERO
    );
    assert_eq!(
        report.steps[1].live_replay.admission_reason.as_deref(),
        Some("BELOW_MIN_TOTAL")
    );
}

#[test]
fn scenario_e_delayed_fill_receipt_fences_live_without_duplicate_order() {
    let base = ts("2025-01-01T00:00:00Z");
    let eval = vec![
        flat_bar(base, 0, "10000"), // bar 0: BUY 0.5; Live venue receipt delayed by 2 bars (settles at bar 2)
        flat_bar(base, 1, "10000"), // bar 1: Live order still unresolved -> fenced (no duplicate buy!)
        flat_bar(base, 2, "10000"), // bar 2: Live receipt settled -> HOLD at target 0.5 matching Backtest & Paper!
        flat_bar(base, 3, "10000"), // terminal execution bar
    ];
    let mut scenario = base_scenario(
        always_long_policy(0.5),
        Vec::new(),
        eval,
        "100000",
        "5000",
        "0",
    );
    scenario.live_fill_delay_bars.insert(0, 2);

    let report = evaluate_three_lane_parity(&scenario).expect("delayed fill receipt parity");
    assert_eq!(
        report.unexplained_difference_count, 0,
        "delayed fill receipt must produce zero unexplained differences: {:?}",
        report.differences
    );
    assert_eq!(
        report.steps[0].live_replay.admission_reason.as_deref(),
        Some("DELAYED_FILL_RECEIPT_PENDING")
    );
    assert_eq!(
        report.steps[1].live_replay.status,
        ParityLaneStepStatus::DeferredUnresolvedOrder
    );
    assert_eq!(
        report.steps[1].live_replay.admission_reason.as_deref(),
        Some("UNRESOLVED_ORDER_RECEIPT_DELAYED")
    );
    assert!(!report.steps[1].live_replay.order_admissible);
    // Bar 2: once delayed receipt settles, all 3 lanes converge on Hold at target 0.5!
    assert_eq!(report.steps[2].backtest.signal, ParitySignal::Hold);
    assert_eq!(report.steps[2].paper.signal, ParitySignal::Hold);
    assert_eq!(report.steps[2].live_replay.signal, ParitySignal::Hold);
    assert_eq!(report.steps[2].live_replay.target_weight, weight("0.5"));
    assert!(report.differences.iter().any(|diff| {
        diff.kind == ParityDifferenceKind::IntentionalConservative
            && diff.code == ParityDifferenceCode::LiveDelayedFillReceiptFence
    }));
}

#[test]
fn scenario_f_active_window_expiration_blocks_live_entries_with_outside_active_window() {
    let base = ts("2025-01-01T00:00:00Z");
    // Bar 0 closes 01:00 (below buy threshold -> Hold), Bar 1 closes 02:00 (above buy threshold -> Buy!).
    // Active window ends at 02:00Z (`active_until` is exclusive), so Bar 1 is OUTSIDE_ACTIVE_WINDOW.
    let eval = vec![
        flat_bar(base, 0, "9000"),
        flat_bar(base, 1, "11000"),
        flat_bar(base, 2, "11000"),
    ];
    let mut scenario = base_scenario(
        threshold_entry_exit_policy(10_500.0, 8_000.0, 0.5),
        Vec::new(),
        eval,
        "100000",
        "5000",
        "0",
    );
    scenario.active_from = Some(ts("2025-01-01T00:00:00Z"));
    scenario.active_until = Some(ts("2025-01-01T02:00:00Z"));

    let report = evaluate_three_lane_parity(&scenario).expect("active window expiration parity");
    assert_eq!(
        report.unexplained_difference_count, 0,
        "active window expiry must produce zero unexplained differences: {:?}",
        report.differences
    );
    // Bar 0 (inside window): all 3 lanes Hold cleanly.
    assert_eq!(report.steps[0].backtest.signal, ParitySignal::Hold);
    assert_eq!(report.steps[0].live_replay.signal, ParitySignal::Hold);
    // Bar 1 (close 02:00Z == active_until): Backtest & Paper Buy, Live blocks with OUTSIDE_ACTIVE_WINDOW.
    assert_eq!(report.steps[1].backtest.signal, ParitySignal::Buy);
    assert_eq!(report.steps[1].paper.signal, ParitySignal::Buy);
    assert_eq!(report.steps[1].live_replay.signal, ParitySignal::Hold);
    assert!(!report.steps[1].live_replay.order_admissible);
    assert_eq!(
        report.steps[1].live_replay.admission_reason.as_deref(),
        Some("OUTSIDE_ACTIVE_WINDOW")
    );
    assert!(
        report.steps[1]
            .live_replay
            .reasons
            .iter()
            .any(|reason| reason == "OUTSIDE_ACTIVE_WINDOW")
    );
    assert!(report.differences.iter().any(|diff| {
        diff.bar_index == 1
            && diff.kind == ParityDifferenceKind::IntentionalConservative
            && diff.code == ParityDifferenceCode::LiveOutsideActiveWindow
    }));
}

#[test]
fn scenario_g_stop_loss_reentry_cooldown_reproduces_exact_one_bar_conservative_offset() {
    let base = ts("2025-01-01T00:00:00Z");
    // 3% hard stop-loss (300 bps -> trigger at 9,700 KRW on 10,000 entry), reentry_cooldown_bars = 1:
    // - Bar 0 (00:00..01:00, flat 10,000): All 3 lanes BUY target 0.5 (5 BTC @ 10,000 at bar 1 open).
    // - Bar 1 (01:00..02:00, open 10,000, low 9,600, close 9,650): Breaches 9,700 stop!
    //     * Backtest liquidates intrabar at 9,700 AND consumes 1 cooldown bar at bar 1 close!
    //     * Live detects breach at bar 1 close, sells at bar 2 open (9,650), and arms cooldown=1.
    // - Bar 2 (02:00..03:00, flat 9,650):
    //     * Backtest cooldown is already 0 -> RE-ENTERS (BUY 0.5)!
    //     * Live cooldown is 1 -> HOLDS (HOLD, REENTRY_COOLDOWN)! (Exact 1-bar conservative offset!)
    // - Bar 3 (03:00..04:00, flat 9,650):
    //     * Backtest already holds (HOLD 0.5).
    //     * Live cooldown is now 0 -> RE-ENTERS (BUY 0.5)!
    // - Bar 4 (04:00..05:00, flat 9,650): Both Backtest and Live hold 0.5.
    // - Bar 5 (05:00..06:00, flat 9,650): Terminal execution bar.
    let eval = vec![
        flat_bar(base, 0, "10000"),
        make_bar(base, 1, "10000", "10000", "9600", "9650"),
        flat_bar(base, 2, "9650"),
        flat_bar(base, 3, "9650"),
        flat_bar(base, 4, "9650"),
        flat_bar(base, 5, "9650"),
    ];
    let mut scenario = base_scenario(
        always_long_policy(0.5),
        Vec::new(),
        eval,
        "100000",
        "5000",
        "0",
    );
    scenario.protection = Some(PositionProtectionPolicy {
        hard_stop_loss_bps: Some(300),
        take_profit_bps: None,
        trailing_stop_bps: None,
        intrabar_path: IntrabarPathPolicy::PessimisticFirst,
        reentry_cooldown_bars: Some(1),
    });

    let report = evaluate_three_lane_parity(&scenario).expect("stop-loss cooldown parity");
    assert_eq!(
        report.unexplained_difference_count, 0,
        "stop-loss + reentry_cooldown 1-bar conservative offset must leave zero unexplained bugs: {:?}",
        report.differences
    );

    // Bar 0: identical entry across all 3 lanes.
    assert_eq!(report.steps[0].backtest.signal, ParitySignal::Buy);
    assert_eq!(report.steps[0].live_replay.signal, ParitySignal::Buy);

    // Bar 1: stop-loss breach on both Backtest (intrabar 9,700) and Live (finalized-bar 9,650).
    assert!(report.steps[1].backtest.protection_triggered);
    assert!(report.steps[1].live_replay.protection_triggered);
    assert_eq!(report.steps[1].backtest.signal, ParitySignal::Sell);
    assert_eq!(report.steps[1].live_replay.signal, ParitySignal::Sell);
    assert_eq!(
        report.steps[1].backtest.execution_price,
        Some(price("9700"))
    );
    assert_eq!(
        report.steps[1].live_replay.execution_price,
        Some(price("9650"))
    );

    // Bar 2: exact 1-bar conservative offset reproduced!
    assert_eq!(report.steps[2].backtest.signal, ParitySignal::Buy);
    assert_eq!(report.steps[2].live_replay.signal, ParitySignal::Hold);
    assert_eq!(
        report.steps[2].live_replay.admission_reason.as_deref(),
        Some("REENTRY_COOLDOWN")
    );

    // Bar 3: Backtest already re-entered on bar 2 (no new order); Live completes its
    // 1-bar delayed re-entry cleanly.
    assert!(!report.steps[3].backtest.order_admissible);
    assert_eq!(
        report.steps[3].backtest.executed_quantity.get(),
        Decimal::ZERO
    );
    assert_eq!(report.steps[3].live_replay.signal, ParitySignal::Buy);
    assert!(report.steps[3].live_replay.order_admissible);
    assert_eq!(report.steps[3].live_replay.target_weight, weight("0.5"));
    assert!(report.steps[3].live_replay.executed_quantity.get() > Decimal::ZERO);

    // Bar 4: Backtest and Live both already hold target 0.5 (no new orders).
    assert!(!report.steps[4].backtest.order_admissible);
    assert!(!report.steps[4].live_replay.order_admissible);

    assert!(report.differences.iter().any(|diff| {
        diff.bar_index == 1
            && diff.kind == ParityDifferenceKind::IntentionalConservative
            && diff.code == ParityDifferenceCode::LiveFinalizedBarStopLossFill
    }));
    assert!(report.differences.iter().any(|diff| {
        diff.bar_index == 2
            && diff.left_lane == ParityLane::Backtest
            && diff.right_lane == ParityLane::LiveReplay
            && diff.axis == ParityAxis::Signal
            && diff.kind == ParityDifferenceKind::IntentionalConservative
            && diff.code == ParityDifferenceCode::LiveStopLossCooldownOneBarOffset
    }));
}

#[test]
fn classifier_flags_unexplained_divergence_as_unexplained_bug() {
    let base = ts("2025-01-01T00:00:00Z");
    let eval = vec![flat_bar(base, 0, "10000"), flat_bar(base, 1, "10000")];
    let scenario = base_scenario(
        always_long_policy(0.5),
        Vec::new(),
        eval,
        "100000",
        "5000",
        "0",
    );
    let baseline = evaluate_three_lane_parity(&scenario).expect("baseline");
    assert_eq!(baseline.unexplained_difference_count, 0);

    // Inject an artificial unexplained bug on LiveReplay's signal axis.
    let mut mutated_steps = baseline.steps;
    mutated_steps[0].live_replay.signal = ParitySignal::Hold;
    mutated_steps[0].live_replay.target_weight = weight("0");
    mutated_steps[0].live_replay.order_admissible = false;

    let audited = compare_recorded_steps(&scenario, mutated_steps).expect("audit mutated steps");
    assert!(
        audited.unexplained_difference_count > 0,
        "injected divergence without valid conservative guard must fail closed as UnexplainedBug"
    );
    assert!(audited.differences.iter().any(|diff| {
        diff.kind == ParityDifferenceKind::UnexplainedBug
            && diff.code == ParityDifferenceCode::UnexplainedDivergence
    }));
}
