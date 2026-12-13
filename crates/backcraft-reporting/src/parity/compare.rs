//! Six-axis pairwise parity comparison and strict, verifiable difference
//! classification between Backtest, Paper, and Live Replay.

use super::{
    ParityAxis, ParityDifference, ParityDifferenceCode, ParityDifferenceKind, ParityLane,
    ParityLaneStepStatus, ParityScenario, ParitySignal, ParityStepComparison, ParityStepSnapshot,
};
use backcraft_contracts::inside_active_window;
use rust_decimal::Decimal;

/// Compare all three lane pairs across all six axes on every causal step.
pub(super) fn compare_steps(
    scenario: &ParityScenario,
    steps: &[ParityStepComparison],
    first_gap_index: Option<usize>,
) -> Vec<ParityDifference> {
    let mut differences = Vec::new();
    let pairs = [
        (ParityLane::Backtest, ParityLane::Paper),
        (ParityLane::Backtest, ParityLane::LiveReplay),
        (ParityLane::Paper, ParityLane::LiveReplay),
    ];

    for (step_idx, step) in steps.iter().enumerate() {
        for (left_lane, right_lane) in pairs {
            let left = lane_snapshot(step, left_lane);
            let right = lane_snapshot(step, right_lane);
            for axis in [
                ParityAxis::Signal,
                ParityAxis::TargetWeight,
                ParityAxis::OrderAdmissible,
                ParityAxis::ExecutionPrice,
                ParityAxis::FeeAndCost,
                ParityAxis::ExecutedQuantity,
            ] {
                if !axis_equal(left, right, axis) {
                    let (kind, code, explanation) = classify_difference(
                        scenario,
                        steps,
                        step_idx,
                        first_gap_index,
                        left_lane,
                        right_lane,
                        left,
                        right,
                        axis,
                    );
                    differences.push(ParityDifference {
                        bar_index: step.bar_index,
                        decision_time: step.decision_time,
                        left_lane,
                        right_lane,
                        axis,
                        kind,
                        code,
                        left_value: format_axis(left, axis),
                        right_value: format_axis(right, axis),
                        explanation,
                    });
                }
            }
        }
    }
    differences
}

fn lane_snapshot(step: &ParityStepComparison, lane: ParityLane) -> &ParityStepSnapshot {
    match lane {
        ParityLane::Backtest => &step.backtest,
        ParityLane::Paper => &step.paper,
        ParityLane::LiveReplay => &step.live_replay,
    }
}

fn axis_equal(left: &ParityStepSnapshot, right: &ParityStepSnapshot, axis: ParityAxis) -> bool {
    match axis {
        ParityAxis::Signal => left.signal == right.signal,
        ParityAxis::TargetWeight => left.target_weight == right.target_weight,
        ParityAxis::OrderAdmissible => left.order_admissible == right.order_admissible,
        ParityAxis::ExecutionPrice => left.execution_price == right.execution_price,
        ParityAxis::FeeAndCost => left.fee_and_cost == right.fee_and_cost,
        ParityAxis::ExecutedQuantity => left.executed_quantity == right.executed_quantity,
    }
}

fn format_axis(snapshot: &ParityStepSnapshot, axis: ParityAxis) -> String {
    match axis {
        ParityAxis::Signal => format!("{:?}", snapshot.signal),
        ParityAxis::TargetWeight => snapshot.target_weight.get().to_string(),
        ParityAxis::OrderAdmissible => match &snapshot.admission_reason {
            Some(reason) => format!("{} ({reason})", snapshot.order_admissible),
            None => snapshot.order_admissible.to_string(),
        },
        ParityAxis::ExecutionPrice => snapshot
            .execution_price
            .map_or_else(|| "NONE".to_owned(), |price| price.get().to_string()),
        ParityAxis::FeeAndCost => snapshot.fee_and_cost.get().to_string(),
        ParityAxis::ExecutedQuantity => snapshot.executed_quantity.get().to_string(),
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "single auditable classifier enforces strict verifiable preconditions for every intentional conservative difference"
)]
fn classify_difference(
    scenario: &ParityScenario,
    steps: &[ParityStepComparison],
    step_idx: usize,
    first_gap_index: Option<usize>,
    left_lane: ParityLane,
    right_lane: ParityLane,
    left: &ParityStepSnapshot,
    right: &ParityStepSnapshot,
    axis: ParityAxis,
) -> (ParityDifferenceKind, ParityDifferenceCode, String) {
    let step = &steps[step_idx];

    // 1. Offline Backtest whole-range gap admission vs causal online Paper/Live pre-gap evaluation.
    if let Some(gap_index) = first_gap_index
        && step.bar_index < gap_index
        && ((left_lane == ParityLane::Backtest && left.status == ParityLaneStepStatus::BlockedGap)
            || (right_lane == ParityLane::Backtest
                && right.status == ParityLaneStepStatus::BlockedGap))
    {
        return (
            ParityDifferenceKind::IntentionalConservative,
            ParityDifferenceCode::BacktestOfflineRangeGapAdmission,
            format!(
                "offline backtest fails closed across the full range due to a gap at bar {gap_index}, while causal online lanes evaluate bar {} and fail closed at bar {gap_index}",
                step.bar_index
            ),
        );
    }

    // 1b. Paper awaits the next execution candle before evaluating bar_{gap-1};
    // Live evaluates bar_{gap-1} at its own finalized close and halts at gap.
    if let Some(gap_index) = first_gap_index
        && step.bar_index + 1 == gap_index
        && ((left_lane == ParityLane::Paper && right_lane == ParityLane::LiveReplay)
            || (left_lane == ParityLane::LiveReplay && right_lane == ParityLane::Paper))
        && step.paper.status == ParityLaneStepStatus::BlockedGap
        && !step.live_replay.order_admissible
    {
        return (
            ParityDifferenceKind::IntentionalConservative,
            ParityDifferenceCode::PaperAwaitingExecutionBarGapFence,
            format!(
                "paper buffers bar {} awaiting execution bar {gap_index} and halts on FEED_GAP, whereas live evaluated bar {} at its finalized close before the missing candle at bar {gap_index}",
                step.bar_index, step.bar_index
            ),
        );
    }

    // 2. Live operational active window ([active_from, active_until)) suppression.
    if (scenario.active_from.is_some() || scenario.active_until.is_some())
        && (left_lane == ParityLane::LiveReplay || right_lane == ParityLane::LiveReplay)
    {
        let live = &step.live_replay;
        let outside_now = !inside_active_window(
            scenario.active_from,
            scenario.active_until,
            step.decision_time,
        );
        let live_suppressed_now = outside_now
            && live.signal == ParitySignal::Hold
            && !live.order_admissible
            && live
                .reasons
                .iter()
                .any(|reason| reason == "OUTSIDE_ACTIVE_WINDOW");
        let prior_window_suppression = steps[..step_idx].iter().any(|prior| {
            !inside_active_window(
                scenario.active_from,
                scenario.active_until,
                prior.decision_time,
            ) && prior
                .live_replay
                .reasons
                .iter()
                .any(|reason| reason == "OUTSIDE_ACTIVE_WINDOW")
        });
        if live_suppressed_now || prior_window_suppression {
            return (
                ParityDifferenceKind::IntentionalConservative,
                ParityDifferenceCode::LiveOutsideActiveWindow,
                "live automation enforces the configured active window (OUTSIDE_ACTIVE_WINDOW) to block new entries outside operational hours while backtest and paper have no schedule window".to_owned(),
            );
        }
    }

    // 3. Live delayed fill receipt fencing (unresolved venue order across bar boundary).
    if !scenario.live_fill_delay_bars.is_empty()
        && (left_lane == ParityLane::LiveReplay || right_lane == ParityLane::LiveReplay)
    {
        let live_delayed_here = step.live_replay.status
            == ParityLaneStepStatus::DeferredUnresolvedOrder
            || step
                .live_replay
                .admission_reason
                .as_deref()
                .is_some_and(|reason| {
                    reason == "DELAYED_FILL_RECEIPT_PENDING"
                        || reason == "UNRESOLVED_ORDER_RECEIPT_DELAYED"
                });
        let prior_live_delay = steps[..step_idx].iter().any(|prior| {
            prior.live_replay.status == ParityLaneStepStatus::DeferredUnresolvedOrder
                || prior
                    .live_replay
                    .admission_reason
                    .as_deref()
                    .is_some_and(|reason| reason == "DELAYED_FILL_RECEIPT_PENDING")
        });
        if live_delayed_here || prior_live_delay {
            return (
                ParityDifferenceKind::IntentionalConservative,
                ParityDifferenceCode::LiveDelayedFillReceiptFence,
                "live automation fences order submission while an earlier venue order's fill receipt remains unresolved, preventing duplicate orders across bar boundaries".to_owned(),
            );
        }
    }

    // 4. Hard stop-loss finalized-bar fill & reentry_cooldown_bars 1-bar conservative offset.
    if let Some(protection) = &scenario.protection
        && protection.hard_stop_loss_bps.is_some()
    {
        // 4a. Paper currently runs with `protection: None` (`crates/backcraft-paper/src/paper.rs`).
        if left_lane == ParityLane::Paper || right_lane == ParityLane::Paper {
            let other_triggered_stop = steps[..=step_idx].iter().any(|prior| {
                prior.backtest.protection_triggered || prior.live_replay.protection_triggered
            });
            if other_triggered_stop {
                return (
                    ParityDifferenceKind::IntentionalConservative,
                    ParityDifferenceCode::PaperProtectionNotConfigurable,
                    "paper sessions currently execute with protection=None, whereas backtest and live conservatively enforce configured hard stop-loss protection".to_owned(),
                );
            }
        }

        // 4b. Backtest vs Live on the stop-loss breach bar itself: intrabar trigger fill vs
        // finalized-bar close detection + async next-bar open fill.
        if (left_lane == ParityLane::Backtest && right_lane == ParityLane::LiveReplay)
            || (left_lane == ParityLane::LiveReplay && right_lane == ParityLane::Backtest)
        {
            if step.backtest.protection_triggered
                && step.live_replay.protection_triggered
                && matches!(axis, ParityAxis::ExecutionPrice | ParityAxis::FeeAndCost)
            {
                return (
                    ParityDifferenceKind::IntentionalConservative,
                    ParityDifferenceCode::LiveFinalizedBarStopLossFill,
                    "live automation evaluates hard stop-loss on finalized bar close and liquidates asynchronously at next-bar market open rather than backtest's intrabar trigger price".to_owned(),
                );
            }

            // 4c. Known 1-bar conservative cooldown offset after a hard stop-loss:
            // Backtest's intrabar stop-loss consumes 1 cooldown bar on the stop bar's
            // own close evaluation; Live arms cooldown at the stop bar's close and
            // holds re-entry 1 bar longer.
            let cooldown_bars = usize::try_from(protection.reentry_cooldown_bars.unwrap_or(0))
                .unwrap_or(usize::MAX);
            let prior_stop_bar = steps[..step_idx].iter().rposition(|prior| {
                prior.backtest.protection_triggered && prior.live_replay.protection_triggered
            });
            if let Some(stop_idx) = prior_stop_bar {
                let bars_since_stop = step_idx - stop_idx;
                let live_holding_cooldown = step
                    .live_replay
                    .reasons
                    .iter()
                    .any(|reason| reason == "REENTRY_COOLDOWN")
                    && step.live_replay.signal == ParitySignal::Hold
                    && !step.live_replay.order_admissible;
                let backtest_reentered_one_bar_earlier = cooldown_bars > 0
                    && stop_idx + cooldown_bars < steps.len()
                    && steps[stop_idx + cooldown_bars].backtest.signal == ParitySignal::Buy
                    && steps[stop_idx + cooldown_bars].backtest.order_admissible;
                let live_delayed_reentry = cooldown_bars > 0
                    && bars_since_stop == cooldown_bars + 1
                    && backtest_reentered_one_bar_earlier
                    && step.live_replay.signal == ParitySignal::Buy
                    && step.live_replay.order_admissible
                    && step.live_replay.target_weight == step.backtest.target_weight
                    && !step.backtest.order_admissible
                    && step.backtest.executed_quantity.get().is_zero();
                let downstream_qty_cost_drift = bars_since_stop > cooldown_bars + 1
                    && step.backtest.signal == step.live_replay.signal
                    && step.backtest.target_weight == step.live_replay.target_weight
                    && step.backtest.order_admissible == step.live_replay.order_admissible
                    && matches!(axis, ParityAxis::ExecutedQuantity | ParityAxis::FeeAndCost);
                if (cooldown_bars > 0 && bars_since_stop <= cooldown_bars && live_holding_cooldown)
                    || live_delayed_reentry
                    || downstream_qty_cost_drift
                {
                    return (
                        ParityDifferenceKind::IntentionalConservative,
                        ParityDifferenceCode::LiveStopLossCooldownOneBarOffset,
                        format!(
                            "live stop-loss liquidation triggers on finalized bar close and fills asynchronously, shifting reentry_cooldown_bars={cooldown_bars} re-entry by 1 bar relative to backtest intrabar stop-loss"
                        ),
                    );
                }
            }
        }
    }

    // 5. Live whole-KRW quote budget rounding (`ord_type=price` `budget = delta.floor()`).
    if (left_lane == ParityLane::LiveReplay || right_lane == ParityLane::LiveReplay)
        && left.signal == right.signal
        && left.signal == ParitySignal::Buy
        && left.target_weight == right.target_weight
        && left.order_admissible
        && right.order_admissible
        && left.execution_price == right.execution_price
        && matches!(axis, ParityAxis::ExecutedQuantity | ParityAxis::FeeAndCost)
    {
        let (live, other) = if left_lane == ParityLane::LiveReplay {
            (left, right)
        } else {
            (right, left)
        };
        if let Some(price) = live.execution_price
            && live.executed_quantity.get() <= other.executed_quantity.get()
        {
            let qty_gap = other.executed_quantity.get() - live.executed_quantity.get();
            let notional_gap = qty_gap * price.get();
            let step_notional = scenario.market_rules.quantity_step.get() * price.get();
            let allowed_gap = Decimal::ONE + step_notional;
            if notional_gap <= allowed_gap {
                return (
                    ParityDifferenceKind::IntentionalConservative,
                    ParityDifferenceCode::LiveQuoteBudgetWholeKrwFloor,
                    "live market-buy budgets floor to whole KRW (ord_type=price), yielding a conservatively equal-or-smaller filled quantity within 1 KRW plus 1 quantity step".to_owned(),
                );
            }
        }
    }

    (
        ParityDifferenceKind::UnexplainedBug,
        ParityDifferenceCode::UnexplainedDivergence,
        format!(
            "unexplained divergence on {axis:?} between {left_lane:?} ({}) and {right_lane:?} ({}) at bar {}",
            format_axis(left, axis),
            format_axis(right, axis),
            step.bar_index
        ),
    )
}
