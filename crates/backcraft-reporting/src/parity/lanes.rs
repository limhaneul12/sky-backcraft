//! Pure causal runners for the three parity lanes:
//! 1. Historical Backtest (`backcraft_engine::engine::run_model`),
//! 2. Paper Execution (`EngineState` + `PolicyEvaluator` matching `PaperMarketCheckpoint`),
//! 3. Live Automation Replay (`AutomationCheckpoint` + protection + active window +
//!    order admission + optional delayed fill receipt).

use super::{ParityLaneStepStatus, ParityScenario, ParitySignal, ParityStepSnapshot};
use crate::reporting::fill_price_cost_quote;
use backcraft_contracts::checked::{
    add as checked_add, div as checked_div, mul as checked_mul, sub as checked_sub,
};
use backcraft_contracts::{
    AdmissionStatus, AssetQuantity, CandleObservation, CapitalMode, CausalExecutionPolicy,
    CollectRequest, ContentHash, DatasetId, DatasetManifest, DatasetSnapshot, DatasetStatus,
    EvidenceUnavailablePolicy, ExecutionPolicy, ExperimentSpec, FillRecord, FillTiming, LabError,
    MarketDataOrigin, MarketRuleSnapshot, ModelAdmission, ModelId, ModelLedger, OrderRecord,
    OrderStatus, PitPolicy, PlanId, PriceKrw, QuoteAmount, ReasonCode, ReportClock, RequestId,
    ResolvedPlan, RunId, Side, SignalOutcome, SignalRecord, SignedAmount, StrategyBinding,
    TerminalPolicy, UtcRange, UtcTimestamp, Weight, experiment_config_digest, inside_active_window,
};
use backcraft_engine::automation::AutomationCheckpoint;
use backcraft_engine::automation::protection::{
    compute_position_protection, evaluate_protection_breached,
};
use backcraft_engine::engine::EngineState;
use backcraft_engine::engine::execution::{bps_rate, floor_to_step, market_price, tick_for};
use backcraft_engine::engine::protection::ReentryCooldown;
use backcraft_engine::engine::{add_millis, run_model};
use backcraft_engine::policy_engine::PolicyEvaluator;
use backcraft_engine::strategy::{
    ExecutionContextSnapshot, MarketContextSnapshot, PositionAccountingSnapshot, PositionView,
};
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::BTreeMap;

/// Run the real historical backtest engine (`backcraft_engine::engine::run_model`)
/// over the frozen scenario and extract step-by-step six-axis snapshots.
pub(super) fn run_backtest_lane(
    scenario: &ParityScenario,
    first_gap_index: Option<usize>,
) -> Result<Vec<ParityStepSnapshot>, LabError> {
    let decision_count = scenario.evaluation_bars.len() - 1;
    let (plan, dataset) = build_backtest_plan_and_dataset(scenario, scenario.protection.clone())?;
    let admission = plan
        .admissions
        .first()
        .ok_or_else(|| LabError::Internal("parity backtest plan lacks admission".into()))?;
    let run_id = RunId::from_seed(&format!("parity-bt:{}", plan.input_digest));

    if first_gap_index.is_some() {
        // Verify real backtest engine fails closed on any gap inside the range.
        let result = run_model(&plan, &[dataset], None, &run_id, admission, 1, &|| false);
        match result {
            Err(LabError::DataGap(_) | LabError::InsufficientWarmup(_)) => {
                return (0..decision_count)
                    .map(|bar_index| {
                        blocked_gap_snapshot(
                            bar_index,
                            scenario.evaluation_bars[bar_index].candle.close_time_utc,
                            "DATA_GAP",
                        )
                    })
                    .collect();
            }
            Err(other) => return Err(other),
            Ok(_) => {
                return Err(LabError::AccountingInvariant(
                    "backtest engine unexpectedly succeeded across a missing candle gap".into(),
                ));
            }
        }
    }

    let ledger = run_model(&plan, &[dataset], None, &run_id, admission, 1, &|| false)?;
    extract_backtest_snapshots(scenario, &ledger)
}

/// Run the exact Paper execution state machine (matching `PaperMarketCheckpoint::step_bar`
/// in `crates/backcraft-paper/src/paper.rs`: `EngineState` + `PolicyEvaluator`,
/// `protection: None`, no active window, fail-closed `FEED_GAP` on missing bars).
#[expect(
    clippy::too_many_lines,
    reason = "mirrors PaperMarketCheckpoint::step_bar causally in one auditable loop"
)]
pub(super) fn run_paper_lane(
    scenario: &ParityScenario,
) -> Result<Vec<ParityStepSnapshot>, LabError> {
    let decision_count = scenario.evaluation_bars.len() - 1;
    let (plan, _) = build_backtest_plan_and_dataset(scenario, None)?;
    let admission = plan
        .admissions
        .first()
        .ok_or_else(|| LabError::Internal("parity paper plan lacks admission".into()))?;
    let binding = StrategyBinding::Policy {
        reference: scenario.policy.reference.clone(),
        family: scenario.policy.family,
    };
    let mut evaluator = PolicyEvaluator::compile(
        binding.clone(),
        &plan,
        scenario.market.clone(),
        scenario.decision_interval,
    )?;
    let required_pre_eval = evaluator.decision_warmup_bars().saturating_sub(1);
    let warmup_slice = causal_warmup_slice(&scenario.warmup_bars, required_pre_eval)?;
    for bar in warmup_slice {
        evaluator.observe(bar, PositionView::cash()?, None)?;
    }

    let run_id = RunId::from_seed(&format!("parity-paper:{}", plan.input_digest));
    let mut engine_state = EngineState::new(run_id, admission, binding, scenario.initial_cash, 1)?;
    engine_state.push_mark(
        backcraft_contracts::MarkKind::Initial,
        scenario.evaluation_bars[0].candle.open,
        scenario.evaluation_bars[0].id.clone(),
        Weight::new(Decimal::ZERO)?,
        scenario.evaluation_bars[0].candle.open_time_utc,
    )?;
    let _ = engine_state.take_unrecorded_mark();

    let mut pending = None;
    let mut prior_cursor = warmup_slice.last().map(|bar| bar.candle.close_time_utc);
    let mut snapshots = Vec::with_capacity(decision_count);
    let mut halted_by_gap = false;

    for bar_index in 0..decision_count {
        let decision_bar = &scenario.evaluation_bars[bar_index];
        let execution_bar = &scenario.evaluation_bars[bar_index + 1];
        if halted_by_gap
            || prior_cursor
                .is_some_and(|prev_close| decision_bar.candle.open_time_utc != prev_close)
        {
            halted_by_gap = true;
            snapshots.push(blocked_gap_snapshot(
                bar_index,
                decision_bar.candle.close_time_utc,
                "FEED_GAP",
            )?);
            continue;
        }
        // Paper evaluates `prev = decision_bar` when `execution_bar` arrives; if a gap
        // separates `decision_bar` and `execution_bar`, Paper enters RecoveryRequired.
        if execution_bar.candle.open_time_utc != decision_bar.candle.close_time_utc {
            halted_by_gap = true;
            snapshots.push(blocked_gap_snapshot(
                bar_index,
                decision_bar.candle.close_time_utc,
                "FEED_GAP",
            )?);
            continue;
        }

        let now = execution_bar.candle.open_time_utc;
        if pending
            .as_ref()
            .is_some_and(|order: &backcraft_engine::engine::PendingExecution| {
                order.order.expires_at < now
            })
        {
            let expired = pending
                .take()
                .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
            engine_state.expire_pending(&expired, now)?;
        }
        engine_state.push_mark(
            backcraft_contracts::MarkKind::ExecutionClose,
            decision_bar.candle.close,
            decision_bar.id.clone(),
            engine_state.last_target(),
            now,
        )?;
        engine_state.process_pending_at(
            &mut pending,
            execution_bar,
            decision_bar,
            scenario.participation_cap,
            &plan,
            false,
        )?;

        let marked = engine_state.account.value_at(decision_bar.candle.close)?;
        let position =
            engine_state.position_view(marked, decision_bar, pending.as_ref(), &plan, now)?;
        let evaluation = evaluator
            .observe(decision_bar, position, None)?
            .ok_or_else(|| {
                LabError::InsufficientWarmup("paper parity warmup did not complete".into())
            })?;
        let expiry =
            evaluator.signal_expiry(now, scenario.decision_interval, plan.spec.range.end())?;
        let signal_index =
            engine_state.push_signal(decision_bar, &evaluation, position.actual_weight, expiry)?;
        let target = evaluation.constrained_target_weight;
        if pending.as_ref().is_some_and(|order| order.target != target) {
            let cancelled = pending
                .take()
                .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
            engine_state.cancel_pending(&cancelled, now, ReasonCode::Cancelled)?;
        }
        if pending.is_none() && target != position.actual_weight {
            let tradable = plan.spec.rules_at(now)?.tradable_at(now);
            let effective_at = add_millis(now, plan.spec.latency_ms)?;
            let order_expiry = evaluator.order_signal_expiry(
                now,
                effective_at,
                scenario.decision_interval,
                scenario.decision_interval,
                plan.spec.range.end(),
            )?;
            if tradable {
                let position_value = checked_mul(
                    engine_state.account.qty(),
                    decision_bar.candle.close.get(),
                    "paper reference position",
                )?;
                let reference_equity = checked_add(
                    engine_state.account.cash_free()?,
                    position_value,
                    "paper reference equity",
                )?;
                let target_value = checked_mul(reference_equity, target.get(), "paper target")?;
                let requested_notional =
                    checked_sub(target_value, position_value, "paper target gap")?.abs();
                pending = engine_state.create_pending(
                    signal_index,
                    target,
                    decision_bar,
                    decision_bar,
                    requested_notional,
                    effective_at,
                    order_expiry,
                    &plan,
                )?;
            } else {
                engine_state.push_rejected_order(
                    signal_index,
                    now,
                    effective_at,
                    order_expiry,
                    ReasonCode::RuleBlocked,
                    &plan,
                )?;
                engine_state.set_signal_outcome(signal_index, SignalOutcome::RuleBlocked);
            }
        } else if pending.is_some() {
            engine_state.set_signal_outcome(signal_index, SignalOutcome::OrderUnfilled);
        }
        engine_state.record_decision_target(target);
        engine_state.process_pending_at(
            &mut pending,
            execution_bar,
            decision_bar,
            scenario.participation_cap,
            &plan,
            true,
        )?;

        let drained = engine_state.drain_records();
        let snapshot = snapshot_from_engine_records(
            bar_index,
            decision_bar.candle.close_time_utc,
            &drained.signals,
            &drained.orders,
            &drained.fills,
        )?;
        snapshots.push(snapshot);
        prior_cursor = Some(decision_bar.candle.close_time_utc);
    }

    Ok(snapshots)
}

struct LiveInFlightOrder {
    side: Side,
    settle_at_bar: usize,
    fill_price: PriceKrw,
    qty: Decimal,
    notional: Decimal,
    fee: Decimal,
    embedded_cost: Decimal,
    reserved_cash: Decimal,
    execution_time: UtcTimestamp,
}

struct LivePortfolioState {
    cash_total: Decimal,
    cash_reserved: Decimal,
    qty: Decimal,
    avg_entry_price: Option<PriceKrw>,
    episode_opened_at: Option<UtcTimestamp>,
    held_decision_bars: u64,
    cumulative_fees: Decimal,
}

impl LivePortfolioState {
    fn cash_free(&self) -> Result<Decimal, LabError> {
        checked_sub(self.cash_total, self.cash_reserved, "live free cash")
    }

    fn settle(&mut self, order: &LiveInFlightOrder) -> Result<(), LabError> {
        match order.side {
            Side::Buy => {
                self.cash_reserved = checked_sub(
                    self.cash_reserved,
                    order.reserved_cash,
                    "live release buy reserve",
                )?;
                let debit = checked_add(order.notional, order.fee, "live buy debit")?;
                self.cash_total = checked_sub(self.cash_total, debit, "live settle buy cash")?;
                let prev_value = match self.avg_entry_price {
                    Some(prev_price) if !self.qty.is_zero() => {
                        checked_mul(self.qty, prev_price.get(), "live prior basis")?
                    }
                    _ => Decimal::ZERO,
                };
                let next_qty = checked_add(self.qty, order.qty, "live buy qty")?;
                let next_basis = checked_add(prev_value, order.notional, "live buy basis")?;
                let avg = checked_div(next_basis, next_qty, "live avg entry price")?;
                if self.qty.is_zero() {
                    self.episode_opened_at = Some(order.execution_time);
                    self.held_decision_bars = 0;
                }
                self.qty = next_qty;
                self.avg_entry_price = Some(PriceKrw::new(avg)?);
            }
            Side::Sell => {
                let proceeds = checked_sub(order.notional, order.fee, "live sell proceeds")?;
                self.cash_total = checked_add(self.cash_total, proceeds, "live settle sell cash")?;
                self.qty = checked_sub(self.qty, order.qty, "live sell qty")?;
                if self.qty.is_zero() {
                    self.avg_entry_price = None;
                    self.episode_opened_at = None;
                    self.held_decision_bars = 0;
                }
            }
        }
        self.cumulative_fees =
            checked_add(self.cumulative_fees, order.fee, "live cumulative fees")?;
        Ok(())
    }
}

/// Run the exact Live Automation decision & order-admission replay mirroring
/// `crates/backcraft-runtime/src/jobs/automation_service/` (decision.rs, admission.rs, cycle.rs):
/// - `AutomationCheckpoint` (`PolicyEvaluator` + `ReentryCooldown` + `catch_up_low`),
/// - finalized-bar hard stop-loss (`evaluate_protection_breached`) arming cooldown
///   without consuming it on the stop bar itself (exact 1-bar conservative offset),
/// - `[active_from, active_until)` window check (`OUTSIDE_ACTIVE_WINDOW`),
/// - `plan_order` + `fit_buy_to_unreserved_cash` + `min_total_krw` admission gate,
/// - unresolved delayed fill-receipt fencing (`UNRESOLVED_ORDER_RECEIPT_DELAYED`),
/// - fail-closed `FEED_GAP` handling on missing bars.
#[expect(
    clippy::too_many_lines,
    reason = "mirrors automation_service finalized-candle evaluation, protection, active window, sizing and delayed fill fencing in one causal pass"
)]
pub(super) fn run_live_replay_lane(
    scenario: &ParityScenario,
) -> Result<Vec<ParityStepSnapshot>, LabError> {
    let decision_count = scenario.evaluation_bars.len() - 1;
    let mut checkpoint = AutomationCheckpoint::compile(
        &scenario.policy,
        scenario.market.clone(),
        scenario.decision_interval,
    )?;
    let required_pre_eval = checkpoint
        .evaluator
        .decision_warmup_bars()
        .saturating_sub(1);
    let warmup_slice = causal_warmup_slice(&scenario.warmup_bars, required_pre_eval)?;
    for bar in warmup_slice {
        checkpoint
            .evaluator
            .observe(bar, PositionView::cash()?, None)?;
        checkpoint.last_observation = Some(bar.clone());
    }

    let mut portfolio = LivePortfolioState {
        cash_total: scenario.initial_cash.get(),
        cash_reserved: Decimal::ZERO,
        qty: Decimal::ZERO,
        avg_entry_price: None,
        episode_opened_at: None,
        held_decision_bars: 0,
        cumulative_fees: Decimal::ZERO,
    };
    let hard_stop_bps = scenario
        .protection
        .as_ref()
        .and_then(|policy| policy.hard_stop_loss_bps);
    let cooldown_bars = scenario
        .protection
        .as_ref()
        .and_then(|policy| policy.reentry_cooldown_bars);

    let mut in_flight: Option<LiveInFlightOrder> = None;
    let mut halted_by_gap = false;
    let mut snapshots = Vec::with_capacity(decision_count);

    for bar_index in 0..decision_count {
        let decision_bar = &scenario.evaluation_bars[bar_index];
        let execution_bar = &scenario.evaluation_bars[bar_index + 1];
        let decision_time = decision_bar.candle.close_time_utc;

        if halted_by_gap
            || checkpoint
                .last_observation
                .as_ref()
                .is_some_and(|prev| decision_bar.candle.open_time_utc != prev.candle.close_time_utc)
        {
            halted_by_gap = true;
            snapshots.push(blocked_gap_snapshot(bar_index, decision_time, "FEED_GAP")?);
            continue;
        }

        // Settle any delayed order whose venue receipt arrived by this bar.
        if in_flight
            .as_ref()
            .is_some_and(|order| order.settle_at_bar <= bar_index)
            && let Some(order) = in_flight.take()
        {
            portfolio.settle(&order)?;
        }

        // If an earlier order is still unresolved on the venue, live automation
        // returns before evaluating a new trade and catches up indicators conservatively
        // (automation_service/cycle.rs and decision.rs).
        if in_flight.is_some() {
            let actual_weight = live_actual_weight(&portfolio, decision_bar.candle.close)?;
            let cash_pos = PositionView::cash()?;
            let _ = checkpoint.evaluator.observe(decision_bar, cash_pos, None)?;
            checkpoint.last_observation = Some(decision_bar.clone());
            if portfolio.episode_opened_at.is_some() {
                portfolio.held_decision_bars = portfolio.held_decision_bars.saturating_add(1);
            }
            checkpoint.note_catch_up_low(decision_bar.candle.low);
            snapshots.push(ParityStepSnapshot {
                bar_index,
                decision_time,
                execution_time: None,
                status: ParityLaneStepStatus::DeferredUnresolvedOrder,
                signal: ParitySignal::Hold,
                target_weight: actual_weight,
                order_admissible: false,
                admission_reason: Some("UNRESOLVED_ORDER_RECEIPT_DELAYED".to_owned()),
                execution_price: None,
                fee: QuoteAmount::new(Decimal::ZERO)?,
                embedded_cost: SignedAmount::new(Decimal::ZERO)?,
                fee_and_cost: QuoteAmount::new(Decimal::ZERO)?,
                executed_quantity: AssetQuantity::new(Decimal::ZERO)?,
                reasons: vec!["UNRESOLVED_ORDER_RECEIPT_DELAYED".to_owned()],
                protection_triggered: false,
            });
            continue;
        }

        let position_value = checked_mul(
            portfolio.qty,
            decision_bar.candle.close.get(),
            "live position value",
        )?;
        let cash_free = portfolio.cash_free()?;
        let equity_krw = checked_add(cash_free, position_value, "live equity")?;
        let actual_weight = if equity_krw.is_zero() {
            Weight::new(Decimal::ZERO)?
        } else {
            Weight::new(checked_div(position_value, equity_krw, "live weight")?)?
        };
        if !portfolio.qty.is_zero() && portfolio.episode_opened_at.is_some() {
            portfolio.held_decision_bars = portfolio.held_decision_bars.saturating_add(1);
        }
        let position_view = build_live_position_view(
            &portfolio,
            actual_weight,
            equity_krw,
            position_value,
            decision_bar,
            &scenario.costs,
            &scenario.market_rules,
        )?;
        let protection = compute_position_protection(
            AssetQuantity::new(portfolio.qty)?,
            portfolio.avg_entry_price,
            portfolio.avg_entry_price,
            hard_stop_bps,
            None,
        );
        let mut evaluation = checkpoint
            .evaluator
            .observe(decision_bar, position_view, None)?
            .ok_or_else(|| {
                LabError::InsufficientWarmup("live replay warmup did not complete".into())
            })?;
        checkpoint.last_observation = Some(decision_bar.clone());

        let catch_up_low = checkpoint.catch_up_low.take();
        let worst_low = catch_up_low.map_or(decision_bar.candle.low, |low| {
            low.min(decision_bar.candle.low)
        });
        let breached =
            evaluate_protection_breached(&protection, worst_low, decision_bar.candle.close);
        let mut reasons: Vec<String> = evaluation
            .reasons
            .iter()
            .map(|code| format!("{code:?}"))
            .collect();

        if breached {
            evaluation.constrained_target_weight = Weight::new(Decimal::ZERO)?;
            evaluation.state_after = backcraft_contracts::PositionState::Cash;
            checkpoint.reentry_cooldown = ReentryCooldown::after_hard_stop(cooldown_bars);
            reasons.push("HARD_STOP_LOSS_BREACHED".to_owned());
        } else {
            if !inside_active_window(scenario.active_from, scenario.active_until, decision_time) {
                evaluation.constrained_target_weight = actual_weight;
                evaluation.state_after = evaluation.state_before;
                evaluation.reasons.push(ReasonCode::OutsideActiveWindow);
                reasons.push("OUTSIDE_ACTIVE_WINDOW".to_owned());
            }
            if checkpoint
                .reentry_cooldown
                .hold_entry(&mut evaluation, actual_weight)
            {
                reasons.push("REENTRY_COOLDOWN".to_owned());
            }
        }

        let target_weight = evaluation.constrained_target_weight;
        let signal = match target_weight.get().cmp(&actual_weight.get()) {
            std::cmp::Ordering::Greater => ParitySignal::Buy,
            std::cmp::Ordering::Less => ParitySignal::Sell,
            std::cmp::Ordering::Equal => ParitySignal::Hold,
        };

        if signal == ParitySignal::Hold {
            snapshots.push(ParityStepSnapshot {
                bar_index,
                decision_time,
                execution_time: None,
                status: ParityLaneStepStatus::Evaluated,
                signal,
                target_weight,
                order_admissible: false,
                admission_reason: reasons
                    .iter()
                    .find(|reason| {
                        reason.as_str() == "OUTSIDE_ACTIVE_WINDOW"
                            || reason.as_str() == "REENTRY_COOLDOWN"
                    })
                    .cloned(),
                execution_price: None,
                fee: QuoteAmount::new(Decimal::ZERO)?,
                embedded_cost: SignedAmount::new(Decimal::ZERO)?,
                fee_and_cost: QuoteAmount::new(Decimal::ZERO)?,
                executed_quantity: AssetQuantity::new(Decimal::ZERO)?,
                reasons,
                protection_triggered: breached,
            });
            continue;
        }

        // Mirrors automation_service/admission.rs plan_order + fit_buy_to_unreserved_cash + min_total check.
        if !scenario.market_rules.tradable_at(decision_time) {
            snapshots.push(rejected_live_snapshot(
                bar_index,
                decision_time,
                signal,
                target_weight,
                "RULE_BLOCKED",
                reasons,
                breached,
            )?);
            continue;
        }

        let bid_fee = bps_rate(scenario.costs.buy_fee_bps)?;
        let ask_fee = bps_rate(scenario.costs.sell_fee_bps)?;
        let min_total = scenario.market_rules.min_notional.get();
        let mark = decision_bar.candle.close.get();
        let target_value = checked_mul(equity_krw, target_weight.get(), "live target value")?;
        let delta = checked_sub(target_value, position_value, "live target delta")?;

        let planned = if delta > Decimal::ZERO {
            // Exact `plan_order` + `fit_buy_to_unreserved_cash` math (whole KRW budget).
            let raw_budget = delta.floor();
            if raw_budget <= Decimal::ZERO {
                Err("POSITION_ALREADY_AT_FROZEN_TARGET")
            } else {
                let multiplier = checked_add(Decimal::ONE, bid_fee, "live buy fee multiplier")?;
                let raw_debit = checked_mul(raw_budget, multiplier, "live buy debit")?;
                let mut budget = if raw_debit <= cash_free {
                    raw_budget
                } else {
                    checked_div(cash_free, multiplier, "live fitted buy budget")?.floor()
                };
                if budget > Decimal::ZERO
                    && checked_mul(budget, multiplier, "live fitted debit")? > cash_free
                {
                    budget -= Decimal::ONE;
                }
                if budget <= Decimal::ZERO {
                    Err("INSUFFICIENT_UNRESERVED_KRW")
                } else if budget < min_total {
                    Err("BELOW_MIN_TOTAL")
                } else {
                    Ok((Side::Buy, budget))
                }
            }
        } else {
            let reduction = checked_sub(Decimal::ZERO, delta, "live sell reduction")?;
            let volume = if target_weight.get().is_zero() {
                portfolio.qty
            } else {
                checked_div(reduction, mark, "live sell volume")?
                    .min(portfolio.qty)
                    .round_dp_with_strategy(8, RoundingStrategy::ToZero)
            };
            if volume <= Decimal::ZERO {
                Err("POSITION_ALREADY_AT_FROZEN_TARGET")
            } else {
                let requested_notional = checked_mul(volume, mark, "live sell notional")?;
                if requested_notional < min_total {
                    Err("BELOW_MIN_TOTAL")
                } else {
                    Ok((Side::Sell, volume))
                }
            }
        };

        let (side, amount) = match planned {
            Ok(planned) => planned,
            Err(reason) => {
                snapshots.push(rejected_live_snapshot(
                    bar_index,
                    decision_time,
                    signal,
                    target_weight,
                    reason,
                    reasons,
                    breached,
                )?);
                continue;
            }
        };

        // If a gap separates decision_bar and execution_bar, Live cannot fill at execution_bar.
        if execution_bar.candle.open_time_utc != decision_bar.candle.close_time_utc {
            halted_by_gap = true;
            snapshots.push(blocked_gap_snapshot(bar_index, decision_time, "FEED_GAP")?);
            continue;
        }

        let (fill_price, unit_price_cost) = market_price(
            execution_bar.candle.open,
            side,
            &scenario.costs,
            &scenario.market_rules,
        )?;
        let volume_cap = checked_mul(
            decision_bar.candle.volume.get(),
            scenario.participation_cap.get(),
            "live volume cap",
        )?;
        let (executed_qty, fee_rate) = match side {
            Side::Buy => {
                let raw_qty = checked_div(amount, fill_price.get(), "live fill qty")?;
                let qty = floor_to_step(
                    raw_qty.min(volume_cap),
                    scenario.market_rules.quantity_step.get(),
                )?;
                (qty, bid_fee)
            }
            Side::Sell => {
                let qty = floor_to_step(
                    amount.min(volume_cap),
                    scenario.market_rules.quantity_step.get(),
                )?;
                (qty, ask_fee)
            }
        };
        if executed_qty.is_zero() {
            snapshots.push(rejected_live_snapshot(
                bar_index,
                decision_time,
                signal,
                target_weight,
                "QUANTITY_ROUNDED_TO_ZERO",
                reasons,
                breached,
            )?);
            continue;
        }
        let notional = checked_mul(executed_qty, fill_price.get(), "live fill notional")?;
        if notional < min_total {
            snapshots.push(rejected_live_snapshot(
                bar_index,
                decision_time,
                signal,
                target_weight,
                "BELOW_MIN_TOTAL",
                reasons,
                breached,
            )?);
            continue;
        }
        let fee = checked_mul(notional, fee_rate, "live fill fee")?;
        let embedded_cost = checked_mul(unit_price_cost, executed_qty, "live embedded cost")?;
        let fee_and_cost = checked_add(
            fee,
            embedded_cost.max(Decimal::ZERO),
            "live total fee and cost",
        )?;
        let reserved_cash = if side == Side::Buy {
            checked_add(notional, fee, "live buy reservation")?
        } else {
            Decimal::ZERO
        };

        let delay_bars = scenario
            .live_fill_delay_bars
            .get(&bar_index)
            .copied()
            .unwrap_or(0);
        let order = LiveInFlightOrder {
            side,
            settle_at_bar: bar_index.saturating_add(usize::try_from(delay_bars).unwrap_or(0)),
            fill_price,
            qty: executed_qty,
            notional,
            fee,
            embedded_cost,
            reserved_cash,
            execution_time: execution_bar.candle.open_time_utc,
        };

        if delay_bars == 0 {
            portfolio.cash_reserved =
                checked_add(portfolio.cash_reserved, reserved_cash, "live reserve")?;
            portfolio.settle(&order)?;
            snapshots.push(ParityStepSnapshot {
                bar_index,
                decision_time,
                execution_time: Some(order.execution_time),
                status: ParityLaneStepStatus::Evaluated,
                signal,
                target_weight,
                order_admissible: true,
                admission_reason: None,
                execution_price: Some(order.fill_price),
                fee: QuoteAmount::new(order.fee)?,
                embedded_cost: SignedAmount::new(order.embedded_cost)?,
                fee_and_cost: QuoteAmount::new(fee_and_cost)?,
                executed_quantity: AssetQuantity::new(order.qty)?,
                reasons,
                protection_triggered: breached,
            });
        } else {
            // Order is admitted & submitted, but receipt is delayed until settle_at_bar.
            portfolio.cash_reserved = checked_add(
                portfolio.cash_reserved,
                reserved_cash,
                "live delayed reserve",
            )?;
            in_flight = Some(order);
            reasons.push("DELAYED_FILL_RECEIPT_PENDING".to_owned());
            snapshots.push(ParityStepSnapshot {
                bar_index,
                decision_time,
                execution_time: None,
                status: ParityLaneStepStatus::Evaluated,
                signal,
                target_weight,
                order_admissible: true,
                admission_reason: Some("DELAYED_FILL_RECEIPT_PENDING".to_owned()),
                execution_price: None,
                fee: QuoteAmount::new(Decimal::ZERO)?,
                embedded_cost: SignedAmount::new(Decimal::ZERO)?,
                fee_and_cost: QuoteAmount::new(Decimal::ZERO)?,
                executed_quantity: AssetQuantity::new(Decimal::ZERO)?,
                reasons,
                protection_triggered: breached,
            });
        }
    }

    Ok(snapshots)
}

fn live_actual_weight(
    portfolio: &LivePortfolioState,
    mark_close: PriceKrw,
) -> Result<Weight, LabError> {
    let position_value = checked_mul(portfolio.qty, mark_close.get(), "live deferred pos value")?;
    let equity = checked_add(
        portfolio.cash_free()?,
        position_value,
        "live deferred equity",
    )?;
    if equity.is_zero() {
        Weight::new(Decimal::ZERO)
    } else {
        Weight::new(checked_div(position_value, equity, "live deferred weight")?)
    }
}

fn build_live_position_view(
    portfolio: &LivePortfolioState,
    actual_weight: Weight,
    equity_krw: Decimal,
    position_value: Decimal,
    decision_bar: &CandleObservation,
    costs: &backcraft_contracts::CostPolicy,
    rules: &MarketRuleSnapshot,
) -> Result<PositionView, LabError> {
    let close = decision_bar.candle.close;
    let tick = PriceKrw::new(tick_for(close.get(), rules)?)?;
    let accounting = if let Some(avg_entry) = portfolio.avg_entry_price
        && !portfolio.qty.is_zero()
    {
        let price_basis = checked_mul(portfolio.qty, avg_entry.get(), "live price basis")?;
        let gross_unrealized = checked_sub(position_value, price_basis, "live gross unrealized")?;
        let (est_exit_price, est_exit_unit_cost) = market_price(close, Side::Sell, costs, rules)?;
        let est_exit_notional = checked_mul(
            portfolio.qty,
            est_exit_price.get(),
            "live est exit notional",
        )?;
        let sell_fee_rate = bps_rate(costs.sell_fee_bps)?;
        let est_exit_fee = checked_mul(est_exit_notional, sell_fee_rate, "live est exit fee")?;
        let est_exit_embedded = checked_mul(
            portfolio.qty,
            est_exit_unit_cost.max(Decimal::ZERO),
            "live est exit embedded",
        )?;
        let est_liquidation_net = checked_sub(
            checked_sub(est_exit_notional, est_exit_fee, "live exit net proceeds")?,
            price_basis,
            "live est liquidation net pnl",
        )?;
        Some(PositionAccountingSnapshot {
            avg_entry_price_krw: avg_entry,
            avg_cost_price_krw: avg_entry,
            price_basis_krw: QuoteAmount::new(price_basis)?,
            allocated_entry_fee_krw: QuoteAmount::new(Decimal::ZERO)?,
            allocated_entry_embedded_cost_krw: QuoteAmount::new(Decimal::ZERO)?,
            total_cost_basis_krw: QuoteAmount::new(price_basis)?,
            position_value_krw: QuoteAmount::new(position_value)?,
            gross_unrealized_pnl_krw: SignedAmount::new(gross_unrealized)?,
            net_unrealized_pnl_krw: SignedAmount::new(gross_unrealized)?,
            estimated_exit_price_krw: est_exit_price,
            estimated_exit_notional_krw: QuoteAmount::new(est_exit_notional)?,
            estimated_exit_fee_krw: QuoteAmount::new(est_exit_fee)?,
            estimated_exit_embedded_cost_krw: QuoteAmount::new(est_exit_embedded)?,
            estimated_liquidation_net_pnl_krw: SignedAmount::new(est_liquidation_net)?,
            cash_total_krw: QuoteAmount::new(portfolio.cash_total)?,
            cash_free_krw: QuoteAmount::new(portfolio.cash_free()?)?,
            cash_locked_krw: QuoteAmount::new(portfolio.cash_reserved)?,
            equity_krw: QuoteAmount::new(equity_krw)?,
            cumulative_realized_pnl_krw: SignedAmount::new(Decimal::ZERO)?,
            cumulative_fees_krw: QuoteAmount::new(portfolio.cumulative_fees)?,
        })
    } else {
        None
    };
    Ok(PositionView {
        actual_qty: AssetQuantity::new(portfolio.qty)?,
        actual_weight,
        episode_opened_at: portfolio.episode_opened_at,
        held_decision_bars: portfolio
            .episode_opened_at
            .map(|_| portfolio.held_decision_bars),
        execution: Some(ExecutionContextSnapshot {
            episode_fill_count: u64::from(portfolio.episode_opened_at.is_some()),
            episode_buy_fill_count: u64::from(portfolio.episode_opened_at.is_some()),
            episode_sell_fill_count: 0,
            last_fill_price: portfolio.avg_entry_price,
            last_fill_qty: (!portfolio.qty.is_zero())
                .then(|| AssetQuantity::new(portfolio.qty))
                .transpose()?,
            last_fill_at: portfolio.episode_opened_at,
            last_fill_side: portfolio.episode_opened_at.map(|_| Side::Buy),
            has_pending_order: false,
            pending_remaining_notional_krw: QuoteAmount::new(Decimal::ZERO)?,
            pending_partially_filled: false,
        }),
        accounting,
        market: Some(MarketContextSnapshot {
            decision_close_krw: close,
            min_order_notional_krw: rules.min_notional,
            quantity_step: rules.quantity_step,
            tick_size_krw: tick,
            sell_fee_bps: costs.sell_fee_bps,
            buy_fee_bps: costs.buy_fee_bps,
            tradable: rules.tradable_at(decision_bar.candle.close_time_utc),
        }),
    })
}

fn rejected_live_snapshot(
    bar_index: usize,
    decision_time: UtcTimestamp,
    signal: ParitySignal,
    target_weight: Weight,
    reason: &str,
    mut reasons: Vec<String>,
    protection_triggered: bool,
) -> Result<ParityStepSnapshot, LabError> {
    reasons.push(reason.to_owned());
    Ok(ParityStepSnapshot {
        bar_index,
        decision_time,
        execution_time: None,
        status: ParityLaneStepStatus::Evaluated,
        signal,
        target_weight,
        order_admissible: false,
        admission_reason: Some(reason.to_owned()),
        execution_price: None,
        fee: QuoteAmount::new(Decimal::ZERO)?,
        embedded_cost: SignedAmount::new(Decimal::ZERO)?,
        fee_and_cost: QuoteAmount::new(Decimal::ZERO)?,
        executed_quantity: AssetQuantity::new(Decimal::ZERO)?,
        reasons,
        protection_triggered,
    })
}

fn blocked_gap_snapshot(
    bar_index: usize,
    decision_time: UtcTimestamp,
    reason: &str,
) -> Result<ParityStepSnapshot, LabError> {
    Ok(ParityStepSnapshot {
        bar_index,
        decision_time,
        execution_time: None,
        status: ParityLaneStepStatus::BlockedGap,
        signal: ParitySignal::Hold,
        target_weight: Weight::new(Decimal::ZERO)?,
        order_admissible: false,
        admission_reason: Some(reason.to_owned()),
        execution_price: None,
        fee: QuoteAmount::new(Decimal::ZERO)?,
        embedded_cost: SignedAmount::new(Decimal::ZERO)?,
        fee_and_cost: QuoteAmount::new(Decimal::ZERO)?,
        executed_quantity: AssetQuantity::new(Decimal::ZERO)?,
        reasons: vec![reason.to_owned()],
        protection_triggered: false,
    })
}

fn causal_warmup_slice(
    warmup_bars: &[CandleObservation],
    required_pre_eval: usize,
) -> Result<&[CandleObservation], LabError> {
    if warmup_bars.len() < required_pre_eval {
        return Err(LabError::InsufficientWarmup(format!(
            "parity scenario needs at least {required_pre_eval} warmup bars, got {}",
            warmup_bars.len()
        )));
    }
    let start = warmup_bars.len() - required_pre_eval;
    Ok(&warmup_bars[start..])
}

fn build_backtest_plan_and_dataset(
    scenario: &ParityScenario,
    protection: Option<backcraft_contracts::PositionProtectionPolicy>,
) -> Result<(ResolvedPlan, DatasetSnapshot), LabError> {
    let first_eval = &scenario.evaluation_bars[0];
    let last_eval = scenario
        .evaluation_bars
        .last()
        .ok_or_else(|| LabError::InvalidConfig("parity evaluation bars empty".into()))?;
    // `range` starts at `first_eval.close_time_utc` so `first_eval` is the first
    // decision bar (evaluated at its close, filled at `evaluation_bars[1].open`).
    let eval_range = UtcRange::new(
        first_eval.candle.close_time_utc,
        last_eval.candle.close_time_utc,
    )?;
    let (dataset_id, semantic_digest, dataset) = build_parity_dataset(scenario)?;
    let coverage = dataset.manifest.coverage;

    let mut rules = scenario.market_rules.clone();
    if eval_range.start() < rules.valid_range.start() || eval_range.end() > rules.valid_range.end()
    {
        rules.valid_range = UtcRange::new(
            rules.valid_range.start().min(coverage.start()),
            rules.valid_range.end().max(coverage.end()),
        )?;
    }

    let spec = ExperimentSpec {
        schema_version: "3.0".into(),
        dataset_ids: vec![dataset_id.clone()],
        markets: vec![scenario.market.clone()],
        range: eval_range,
        strategies: Vec::new(),
        policy_selections: vec![scenario.policy.reference.clone()],
        causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
        capital_mode: Some(CapitalMode::IndependentModels),
        decision_interval: scenario.decision_interval,
        execution_resolution: scenario.decision_interval,
        latency_ms: 0,
        initial_cash: scenario.initial_cash,
        costs: scenario.costs.clone(),
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: scenario.participation_cap,
        },
        protection,
        market_rules: rules,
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
        seed: 0,
    };
    spec.validate()?;
    let policies = vec![scenario.policy.clone()];
    let config_digest = experiment_config_digest(&spec, &policies)?;
    let input_digest = ContentHash::of_value(&(&config_digest, &semantic_digest))?;
    let model_id = ModelId::new(format!(
        "model-parity-{}",
        scenario.market.code().to_ascii_lowercase()
    ))?;
    let plan = ResolvedPlan {
        id: PlanId::new("plan-parity-harness")?,
        spec,
        config_digest,
        input_digest,
        dataset_digests: vec![(dataset_id, semantic_digest)],
        evidence_digest: None,
        admissions: vec![ModelAdmission {
            model_id,
            market: scenario.market.clone(),
            strategy: scenario.policy.family,
            policy_ref: Some(scenario.policy.reference.clone()),
            status: AdmissionStatus::Eligible,
            reasons: Vec::new(),
        }],
        policy_revisions: policies,
        warnings: Vec::new(),
        estimated_events: 100,
    };
    Ok((plan, dataset))
}

fn build_parity_dataset(
    scenario: &ParityScenario,
) -> Result<(DatasetId, ContentHash, DatasetSnapshot), LabError> {
    let mut all_bars =
        Vec::with_capacity(scenario.warmup_bars.len() + scenario.evaluation_bars.len());
    all_bars.extend(scenario.warmup_bars.iter().cloned());
    all_bars.extend(scenario.evaluation_bars.iter().cloned());
    let coverage = UtcRange::new(
        all_bars[0].candle.open_time_utc,
        all_bars
            .last()
            .ok_or_else(|| LabError::Internal("empty bars".into()))?
            .candle
            .close_time_utc,
    )?;
    let dataset_id = DatasetId::new("dataset-parity-harness")?;
    let semantic_digest = ContentHash::of_value(&all_bars)?;
    let dataset = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: "1.0".into(),
            id: dataset_id.clone(),
            request: CollectRequest {
                request_id: RequestId::new("parity-collect")?,
                markets: vec![scenario.market.clone()],
                range: coverage,
                data_resolution: scenario.decision_interval,
                warmup_bars: u32::try_from(scenario.warmup_bars.len()).unwrap_or(u32::MAX),
                completed_only: true,
            },
            coverage,
            status: DatasetStatus::Ready,
            row_count: u64::try_from(all_bars.len()).unwrap_or(u64::MAX),
            normalizer_version: "parity-v1".into(),
            gap_policy: "strict-fail-closed".into(),
            semantic_digest: semantic_digest.clone(),
            provenance_digest: ContentHash::of_bytes(b"parity-dataset"),
            origin: MarketDataOrigin::SyntheticTestOnly,
            raw_objects: Vec::new(),
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations: all_bars,
    };
    Ok((dataset_id, semantic_digest, dataset))
}

fn extract_backtest_snapshots(
    scenario: &ParityScenario,
    ledger: &ModelLedger,
) -> Result<Vec<ParityStepSnapshot>, LabError> {
    let decision_count = scenario.evaluation_bars.len() - 1;
    let mut signals_by_time: BTreeMap<UtcTimestamp, Vec<&SignalRecord>> = BTreeMap::new();
    for signal in &ledger.signals {
        signals_by_time
            .entry(signal.signal_time)
            .or_default()
            .push(signal);
    }
    let mut snapshots = Vec::with_capacity(decision_count);
    for bar_index in 0..decision_count {
        let decision_time = scenario.evaluation_bars[bar_index].candle.close_time_utc;
        let bar_signals = signals_by_time
            .get(&decision_time)
            .map_or(&[][..], Vec::as_slice);
        let owned_signals: Vec<SignalRecord> =
            bar_signals.iter().map(|signal| (*signal).clone()).collect();
        snapshots.push(snapshot_from_engine_records(
            bar_index,
            decision_time,
            &owned_signals,
            &ledger.orders,
            &ledger.fills,
        )?);
    }
    Ok(snapshots)
}

fn snapshot_from_engine_records(
    bar_index: usize,
    decision_time: UtcTimestamp,
    bar_signals: &[SignalRecord],
    orders: &[OrderRecord],
    fills: &[FillRecord],
) -> Result<ParityStepSnapshot, LabError> {
    let protection_signal = bar_signals.iter().find(|signal| {
        signal.reasons.iter().any(|reason| {
            matches!(
                reason,
                ReasonCode::ProtectionStopLoss
                    | ReasonCode::ProtectionTrailingStop
                    | ReasonCode::ProtectionTakeProfit
            )
        })
    });
    let primary = protection_signal
        .or_else(|| bar_signals.last())
        .ok_or_else(|| {
            LabError::Internal(format!(
                "engine produced no signal at bar {bar_index} ({decision_time})"
            ))
        })?;

    let mut reasons = Vec::new();
    for signal in bar_signals {
        for reason in &signal.reasons {
            let label = format!("{reason:?}");
            if !reasons.contains(&label) {
                reasons.push(label);
            }
        }
    }

    let order = orders
        .iter()
        .find(|order| order.parent_signal_id == primary.signal_id);
    let fill = order.and_then(|ord| fills.iter().find(|fill| fill.order_id == ord.order_id));

    let signal = match primary.intended_side {
        Some(Side::Buy) => ParitySignal::Buy,
        Some(Side::Sell) => ParitySignal::Sell,
        None => ParitySignal::Hold,
    };
    let (order_admissible, admission_reason) = engine_order_admission(signal, primary, order);
    let fill_axes = engine_fill_axes(fill)?;

    Ok(ParityStepSnapshot {
        bar_index,
        decision_time,
        execution_time: fill_axes.execution_time,
        status: ParityLaneStepStatus::Evaluated,
        signal,
        target_weight: primary.constrained_target_weight,
        order_admissible,
        admission_reason,
        execution_price: fill_axes.execution_price,
        fee: fill_axes.fee,
        embedded_cost: fill_axes.embedded_cost,
        fee_and_cost: fill_axes.fee_and_cost,
        executed_quantity: fill_axes.executed_quantity,
        reasons,
        protection_triggered: protection_signal.is_some(),
    })
}

struct EngineFillAxes {
    execution_time: Option<UtcTimestamp>,
    execution_price: Option<PriceKrw>,
    fee: QuoteAmount,
    embedded_cost: SignedAmount,
    fee_and_cost: QuoteAmount,
    executed_quantity: AssetQuantity,
}

fn engine_order_admission(
    signal: ParitySignal,
    primary: &SignalRecord,
    order: Option<&OrderRecord>,
) -> (bool, Option<String>) {
    match (signal, primary.outcome, order) {
        (ParitySignal::Hold, _, _) => (
            false,
            primary
                .reasons
                .iter()
                .find(|reason| {
                    matches!(
                        reason,
                        ReasonCode::ReentryCooldown | ReasonCode::OutsideActiveWindow
                    )
                })
                .map(|reason| format!("{reason:?}")),
        ),
        (_, SignalOutcome::Executed, _) => (true, None),
        (_, SignalOutcome::CapitalBlocked, _) => (false, Some("CAPITAL_BLOCKED".to_owned())),
        (_, SignalOutcome::RuleBlocked, Some(ord)) if ord.status == OrderStatus::Rejected => {
            (false, Some(format!("{:?}", ord.reason)))
        }
        (_, SignalOutcome::RuleBlocked, _) => (false, Some("RULE_BLOCKED".to_owned())),
        (_, SignalOutcome::NoAction, _) => (false, Some("NO_ACTION".to_owned())),
        (_, other, Some(ord)) => (false, Some(format!("{other:?}:{:?}", ord.reason))),
        (_, other, None) => (false, Some(format!("{other:?}"))),
    }
}

fn engine_fill_axes(fill: Option<&FillRecord>) -> Result<EngineFillAxes, LabError> {
    if let Some(fill) = fill {
        let exec_time = match fill.timing {
            FillTiming::Exact { at } => at,
            FillTiming::Interval { accounting_at, .. } => accounting_at,
        };
        let embedded = fill_price_cost_quote(fill)?;
        let total_cost = checked_add(
            fill.fee.get(),
            embedded.get().max(Decimal::ZERO),
            "engine fill fee and cost",
        )?;
        Ok(EngineFillAxes {
            execution_time: Some(exec_time),
            execution_price: Some(fill.price),
            fee: fill.fee,
            embedded_cost: embedded,
            fee_and_cost: QuoteAmount::new(total_cost)?,
            executed_quantity: fill.qty,
        })
    } else {
        Ok(EngineFillAxes {
            execution_time: None,
            execution_price: None,
            fee: QuoteAmount::new(Decimal::ZERO)?,
            embedded_cost: SignedAmount::new(Decimal::ZERO)?,
            fee_and_cost: QuoteAmount::new(Decimal::ZERO)?,
            executed_quantity: AssetQuantity::new(Decimal::ZERO)?,
        })
    }
}
