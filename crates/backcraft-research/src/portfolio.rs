//! Shared-capital portfolio execution over frozen single-strategy plans.
//!
//! One cash pool funds every asset slot. Signals at one decision time compete
//! for the same cash under a deterministic arbitration policy, every rejected
//! signal keeps a typed reason, and the accounting identity
//! `equity - initial == realized + unrealized - fees` is re-checked at every
//! completed mark. Long/cash only; no leverage, short or margin.

use backcraft_contracts::checked::{
    add as checked_add, div as checked_div, mul as checked_mul, sub as checked_sub,
};
use backcraft_contracts::{
    AdmissionStatus, AssetQuantity, CandleObservation, ContentHash, DatasetSnapshot, LabError,
    MAX_PORTFOLIO_EVENTS, MarketId, ModelId, PortfolioFillRecord, PortfolioIntentRecord,
    PortfolioLedger, PortfolioMarkRecord, PortfolioRejectionReason, PortfolioRejectionRecord,
    PortfolioSpec, PortfolioStatus, PriceKrw, QuoteAmount, ReasonCode, RegimeEntryAction,
    RegimeGateAction, RegimeGateSpec, RegimeLabel, RegimeObservation, RegimePositionAction,
    ResolvedPlan, RunId, Side, SignedAmount, StrategyBinding, StrategyKind, TerminalPolicy,
    UtcTimestamp, Weight,
};
use backcraft_engine::engine::execution::{bps_rate, market_price, tick_for};
use backcraft_engine::policy_engine::{CrossIntervalFeed, PolicyEvaluator, PreparedBarCache};
use backcraft_engine::regime::{RegimeClassifier, RegimeHysteresisState, gate_action};
use backcraft_engine::strategy::{
    ExecutionContextSnapshot, MarketContextSnapshot, PositionAccountingSnapshot, PositionView,
};
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Aggregate equity identity tolerance; mirrors the single-model engine.
const NUMERIC_TOLERANCE: Decimal = backcraft_contracts::NUMERIC_TOLERANCE;

mod allocation;
mod fills;
mod metrics;
#[cfg(test)]
mod tests;

use allocation::arbitrate_and_fill;
use fills::execute_fill;
pub use metrics::portfolio_benchmarks;
use metrics::{attribution, reconcile, totals};

/// One per-market execution view: strategy evaluator plus its frozen bars.
struct MarketSlot {
    market: MarketId,
    model_id: ModelId,
    strategy_kind: StrategyKind,
    evaluator: PolicyEvaluator,
    decision_bars: Arc<[CandleObservation]>,
    execution_bars: Arc<[CandleObservation]>,
    qty: Decimal,
    price_basis: Decimal,
    open_entry_fee: Decimal,
    open_embedded_cost: Decimal,
    realized: Decimal,
    fees: Decimal,
    buy_notional: Decimal,
    sell_notional: Decimal,
    closed_trades: u64,
    max_weight_seen: Decimal,
    exposure_seconds: u64,
    episode_opened_at: Option<UtcTimestamp>,
    decision_marks_since_open: u64,
    episode_fill_count: u64,
    episode_buy_fill_count: u64,
    episode_sell_fill_count: u64,
    last_fill_price: Option<PriceKrw>,
    last_fill_qty: Option<AssetQuantity>,
    last_fill_at: Option<UtcTimestamp>,
    last_fill_side: Option<Side>,
    episode_peak_price: Option<PriceKrw>,
    reentry_cooldown: backcraft_engine::engine::protection::ReentryCooldown,
    gate: Option<(
        RegimeClassifier,
        Vec<CandleObservation>,
        RegimeHysteresisState,
    )>,
    /// Bounded causal cross-interval feed; empty for single-interval policies.
    source_feed: CrossIntervalFeed,
}

/// Shared cash ledger for the whole portfolio; the single spend authority.
struct SharedCash {
    initial: Decimal,
    total: Decimal,
    reserved: Decimal,
}

impl SharedCash {
    fn free(&self) -> Result<Decimal, LabError> {
        checked_sub(self.total, self.reserved, "portfolio free cash")
    }

    fn reserve(&mut self, amount: Decimal) -> Result<(), LabError> {
        let free = self.free()?;
        if amount > free {
            return Err(LabError::AccountingInvariant(format!(
                "portfolio reservation exceeds free cash: required {amount}, free {free}"
            )));
        }
        self.reserved = checked_add(self.reserved, amount, "portfolio reservation")?;
        Ok(())
    }

    fn release(&mut self, amount: Decimal) -> Result<(), LabError> {
        if amount > self.reserved {
            return Err(LabError::AccountingInvariant(format!(
                "portfolio release exceeds reserved cash: requested {amount}, reserved {}",
                self.reserved
            )));
        }
        self.reserved = checked_sub(self.reserved, amount, "portfolio release")?;
        Ok(())
    }

    fn settle_buy(&mut self, debit: Decimal) -> Result<(), LabError> {
        if debit > self.total {
            return Err(LabError::AccountingInvariant(format!(
                "portfolio buy debit exceeds total cash: debit {debit}, total {}",
                self.total
            )));
        }
        self.total = checked_sub(self.total, debit, "portfolio buy cash")?;
        if self.total < Decimal::ZERO {
            return Err(LabError::AccountingInvariant(format!(
                "portfolio cash went negative ({}); fees may never overdraw the pool",
                self.total
            )));
        }
        Ok(())
    }

    fn settle_sell(&mut self, proceeds: Decimal) -> Result<(), LabError> {
        self.total = checked_add(self.total, proceeds, "portfolio sell cash")?;
        Ok(())
    }
}

/// Append-only runner state with a bounded event budget.
struct RunnerState {
    seq: u64,
    spec: PortfolioSpec,
    intents: Vec<PortfolioIntentRecord>,
    fills: Vec<PortfolioFillRecord>,
    rejections: Vec<PortfolioRejectionRecord>,
    marks: Vec<PortfolioMarkRecord>,
    observations: Vec<RegimeObservation>,
    peak_equity: Decimal,
    record_count: usize,
    portfolio_exposure_seconds: u64,
}

impl RunnerState {
    fn next_seq(&mut self) -> Result<u64, LabError> {
        let seq = self.seq;
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("portfolio event overflow".into()))?;
        self.record_count = self
            .record_count
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("portfolio event overflow".into()))?;
        if self.record_count > MAX_PORTFOLIO_EVENTS {
            return Err(LabError::ResourceLimit(format!(
                "portfolio event count exceeds {MAX_PORTFOLIO_EVENTS}"
            )));
        }
        Ok(seq)
    }

    fn push_intent(
        &mut self,
        time: UtcTimestamp,
        market: &MarketId,
        side: Side,
        target: Decimal,
        requested: Decimal,
        rank: u32,
    ) -> Result<(), LabError> {
        let seq = self.next_seq()?;
        self.intents.push(PortfolioIntentRecord {
            event_seq: seq,
            decision_time: time,
            market: market.clone(),
            side,
            target_weight: Weight::new(target)?,
            requested_notional: QuoteAmount::new(requested)?,
            arbitration_rank: rank,
        });
        Ok(())
    }

    fn push_rejection(
        &mut self,
        time: UtcTimestamp,
        market: &MarketId,
        side: Side,
        target: Decimal,
        requested: Decimal,
        reason: PortfolioRejectionReason,
    ) -> Result<(), LabError> {
        let seq = self.next_seq()?;
        self.rejections.push(PortfolioRejectionRecord {
            event_seq: seq,
            decision_time: time,
            market: market.clone(),
            side,
            target_weight: Weight::new(target)?,
            requested_notional: QuoteAmount::new(requested)?,
            reason,
        });
        Ok(())
    }

    fn push_mark(
        &mut self,
        marked: &PortfolioMark,
        slots: &[MarketSlot],
        cash: &SharedCash,
        time: UtcTimestamp,
    ) -> Result<(), LabError> {
        // Completed-mark identity: equity - initial == realized + unrealized - fees.
        let unrealized = unrealized_at(slots, time)?;
        let fees = slots.iter().map(|slot| slot.fees).sum::<Decimal>();
        let realized = slots.iter().map(|slot| slot.realized).sum::<Decimal>();
        let expected = checked_sub(
            checked_add(realized, unrealized, "gross path")?,
            fees,
            "net path",
        )?;
        let actual = checked_sub(marked.equity, cash.initial, "equity change")?;
        let residual = checked_sub(actual, expected, "identity residual")?;
        if residual.abs() > NUMERIC_TOLERANCE {
            return Err(LabError::AccountingInvariant(format!(
                "portfolio equity identity does not reconcile at {time}: actual_change={actual}, expected_change={expected}, residual={residual}"
            )));
        }
        let seq = self.next_seq()?;
        self.peak_equity = self.peak_equity.max(marked.equity);
        let peak = self.peak_equity;
        let drawdown = if peak.is_zero() {
            Decimal::ZERO
        } else {
            checked_div(
                checked_sub(peak, marked.equity, "drawdown")?,
                peak,
                "drawdown",
            )?
        };
        let stop = self.spec.risk.drawdown_stop.get();
        self.marks.push(PortfolioMarkRecord {
            event_seq: seq,
            time,
            cash: QuoteAmount::new(marked.cash)?,
            position_value: QuoteAmount::new(marked.position_value)?,
            gross_exposure_weight: Weight::new(marked.gross_weight)?,
            equity: QuoteAmount::new(marked.equity)?,
            peak_equity: QuoteAmount::new(peak)?,
            drawdown: Weight::new(drawdown)?,
            stopped: stop > Decimal::ZERO && drawdown >= stop,
            weights: marked.weights.clone(),
        });
        Ok(())
    }
}

/// Shared-account snapshot at one completed decision mark.
struct PortfolioMark {
    cash: Decimal,
    position_value: Decimal,
    gross_weight: Decimal,
    equity: Decimal,
    weights: BTreeMap<String, Decimal>,
}

/// One strategy signal at a shared decision time.
struct Signal {
    slot_index: usize,
    target: Decimal,
    raw_target: Decimal,
}

/// Explicit execution constraints currently enforced by [`run_portfolio`].
#[must_use]
pub const fn execution_constraints() -> backcraft_contracts::PortfolioExecutionConstraints {
    backcraft_contracts::PortfolioExecutionConstraints::current_v1()
}

/// Execute one shared-capital portfolio run against frozen inputs.
///
/// # Errors
/// Rejects invalid specs, mismatched frozen inputs, misaligned market grids,
/// nonzero latency, unsupported terminal policies, arithmetic or invariant
/// failures, and explicit cancellation.
pub fn run_portfolio(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    spec: &PortfolioSpec,
    regime: Option<&RegimeGateSpec>,
    run_id: &RunId,
    seq_start: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<PortfolioLedger, LabError> {
    run_portfolio_with_split(
        plan, datasets, spec, regime, run_id, seq_start, cancelled, None,
    )
}

/// Validate the plan-level shape of a continuous portfolio split.
///
/// The loaded market grids are checked separately before either replay phase.
///
/// # Errors
/// [`LabError::InvalidConfig`] when the split does not fit the plan.
pub fn validate_split(plan: &ResolvedPlan, split_at: UtcTimestamp) -> Result<(), LabError> {
    let range = plan.spec.range;
    if split_at <= range.start() || split_at >= range.end() {
        return Err(LabError::InvalidConfig(
            "continuous portfolio split must be strictly inside the evaluation range".into(),
        ));
    }
    let final_scheduled_close = range
        .end()
        .0
        .checked_sub_signed(plan.spec.decision_interval.duration())
        .ok_or_else(|| {
            LabError::InvalidConfig(
                "evaluation range cannot represent its final decision close".into(),
            )
        })?;
    if split_at.0 >= final_scheduled_close {
        return Err(LabError::InvalidConfig(
            "continuous portfolio split must precede the final scheduled decision close".into(),
        ));
    }
    let split_range = backcraft_contracts::UtcRange::new(range.start(), split_at)?;
    split_range.aligned(plan.spec.decision_interval)?;
    split_range.aligned(plan.spec.execution_resolution)?;
    Ok(())
}

/// Run one shared-capital portfolio continuously across two in-memory phases.
///
/// The first phase stops after evaluating the split-time decision. The second
/// phase consumes that pending decision, continues the same owned replay state,
/// and performs terminal accounting once at the end of the full range.
///
/// # Errors
/// Rejects invalid split boundaries and the same run inputs/errors as
/// `run_portfolio`.
#[expect(
    clippy::too_many_arguments,
    reason = "same portfolio inputs as run_portfolio plus the requested split boundary"
)]
pub fn run_portfolio_split_continuous(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    spec: &PortfolioSpec,
    regime: Option<&RegimeGateSpec>,
    run_id: &RunId,
    seq_start: u64,
    cancelled: &dyn Fn() -> bool,
    split_at: UtcTimestamp,
) -> Result<PortfolioLedger, LabError> {
    run_portfolio_with_split(
        plan,
        datasets,
        spec,
        regime,
        run_id,
        seq_start,
        cancelled,
        Some(split_at),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "keeps the established run inputs and adds only an optional in-memory boundary"
)]
fn run_portfolio_with_split(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    spec: &PortfolioSpec,
    regime: Option<&RegimeGateSpec>,
    run_id: &RunId,
    seq_start: u64,
    cancelled: &dyn Fn() -> bool,
    split_at: Option<UtcTimestamp>,
) -> Result<PortfolioLedger, LabError> {
    plan.spec.validate()?;
    if let Some(split_at) = split_at {
        validate_split(plan, split_at)?;
    }
    spec.validate()?;
    if let Some(regime) = regime {
        regime.validate()?;
    }
    if plan.spec.latency_ms != 0 {
        return Err(LabError::InvalidConfig(
            "portfolio v1 requires zero configured latency".into(),
        ));
    }
    if plan.spec.capital_mode != Some(backcraft_contracts::CapitalMode::SharedPortfolio) {
        return Err(LabError::InvalidConfig(
            "the portfolio runner requires SHARED_PORTFOLIO capital mode on the frozen plan".into(),
        ));
    }
    if matches!(
        plan.spec.execution,
        backcraft_contracts::ExecutionPolicy::PassiveBuy { .. }
            | backcraft_contracts::ExecutionPolicy::PassiveLimit { .. }
    ) {
        return Err(LabError::InvalidConfig(
            "portfolio v1 executes every fill as a next-bar-open taker; passive execution is not supported"
                .into(),
        ));
    }
    backcraft_engine::engine::validate_frozen_datasets(plan, datasets)?;
    let participation_cap = match plan.spec.execution {
        backcraft_contracts::ExecutionPolicy::NextBarOpen { participation_cap }
        | backcraft_contracts::ExecutionPolicy::PassiveBuy {
            participation_cap, ..
        }
        | backcraft_contracts::ExecutionPolicy::PassiveLimit {
            participation_cap, ..
        } => participation_cap,
    };
    let (mut replay, split_index) = PortfolioReplay::new(
        plan,
        datasets,
        spec,
        regime,
        run_id,
        seq_start,
        participation_cap,
        split_at,
    )?;
    if let Some(split_index) = split_index {
        replay.run_phase(split_index + 1, Some(split_index), cancelled)?;
        if replay
            .pending_round
            .as_ref()
            .is_none_or(|pending| pending.step_index != split_index)
        {
            return Err(LabError::Internal(
                "portfolio split did not retain its boundary decision".into(),
            ));
        }
        let step_count = replay.timeline.len();
        replay.run_phase(step_count, None, cancelled)?;
    } else {
        let step_count = replay.timeline.len();
        replay.run_phase(step_count, None, cancelled)?;
    }
    replay.finish()
}

struct PendingPortfolioRound {
    step_index: usize,
    time: UtcTimestamp,
    signals: Vec<Signal>,
    regime_gross_cap: Option<Weight>,
}

/// Owned state for both phases of one shared-capital portfolio replay.
struct PortfolioReplay<'a> {
    plan: &'a ResolvedPlan,
    regime: Option<&'a RegimeGateSpec>,
    run_id: &'a RunId,
    participation_cap: Weight,
    adaptive_controls: Option<(u32, u32)>,
    timeline: Vec<UtcTimestamp>,
    next_step: usize,
    pending_round: Option<PendingPortfolioRound>,
    slots: Vec<MarketSlot>,
    cash: SharedCash,
    state: RunnerState,
}

impl<'a> PortfolioReplay<'a> {
    #[expect(
        clippy::too_many_arguments,
        reason = "constructs the one replay owner from the established runner inputs"
    )]
    fn new(
        plan: &'a ResolvedPlan,
        datasets: &[DatasetSnapshot],
        spec: &PortfolioSpec,
        regime: Option<&'a RegimeGateSpec>,
        run_id: &'a RunId,
        seq_start: u64,
        participation_cap: Weight,
        split_at: Option<UtcTimestamp>,
    ) -> Result<(Self, Option<usize>), LabError> {
        let mut slots = market_slots(plan, datasets, spec, regime, run_id)?;
        let timeline = shared_timeline(&slots, plan)?;
        let split_index = split_at
            .map(|split_at| executable_split_index(&slots, &timeline, split_at))
            .transpose()?;
        let adaptive_controls =
            regime.and_then(|regime_spec| regime_spec.rules.adaptive_controls());
        for slot in &mut slots {
            for bar in slot.decision_bars.iter() {
                if bar.candle.close_time_utc >= plan.spec.range.start() {
                    break;
                }
                let view = PositionView::cash()?;
                slot.source_feed
                    .feed_until(&mut slot.evaluator, bar.candle.close_time_utc)?;
                slot.evaluator.observe(bar, view)?;
            }
            if let Some((gate, gate_bars, hysteresis)) = &mut slot.gate {
                for bar in gate_bars {
                    if bar.candle.close_time_utc >= plan.spec.range.start() {
                        break;
                    }
                    let observation = gate.observe(bar, plan.spec.decision_interval)?;
                    if let (Some(observation), Some((hysteresis_bars, min_dwell_bars))) =
                        (observation, adaptive_controls)
                    {
                        let _ =
                            hysteresis.observe(observation.regime, hysteresis_bars, min_dwell_bars);
                    }
                }
            }
        }
        let cash = SharedCash {
            initial: spec.initial_cash.get(),
            total: spec.initial_cash.get(),
            reserved: Decimal::ZERO,
        };
        let state = RunnerState {
            seq: seq_start,
            spec: spec.clone(),
            intents: Vec::new(),
            fills: Vec::new(),
            rejections: Vec::new(),
            marks: Vec::new(),
            observations: Vec::new(),
            peak_equity: spec.initial_cash.get(),
            record_count: 0,
            portfolio_exposure_seconds: 0,
        };
        Ok((
            Self {
                plan,
                regime,
                run_id,
                participation_cap,
                adaptive_controls,
                timeline,
                next_step: 0,
                pending_round: None,
                slots,
                cash,
                state,
            },
            split_index,
        ))
    }

    /// Run complete rounds up to `end_exclusive`; optionally leave one evaluated
    /// boundary round pending so the next phase must consume that owned state.
    fn run_phase(
        &mut self,
        end_exclusive: usize,
        defer_after_evaluation_at: Option<usize>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), LabError> {
        if self.pending_round.is_some() {
            self.settle_pending_round()?;
        }
        while self.next_step < end_exclusive {
            let step_index = self.next_step;
            let pending_round = self.prepare_round(step_index, cancelled)?;
            self.pending_round = Some(pending_round);
            self.next_step = step_index
                .checked_add(1)
                .ok_or_else(|| LabError::ResourceLimit("portfolio time cursor overflow".into()))?;
            if defer_after_evaluation_at == Some(step_index) {
                return Ok(());
            }
            self.settle_pending_round()?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one shared decision mark evaluates every slot and advances its causal gates"
    )]
    #[allow(
        clippy::needless_range_loop,
        reason = "the decision round mutates and reads several market slots by index"
    )]
    fn prepare_round(
        &mut self,
        step_index: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<PendingPortfolioRound, LabError> {
        let time = *self
            .timeline
            .get(step_index)
            .ok_or_else(|| LabError::Internal("portfolio time cursor exceeded its grid".into()))?;
        backcraft_engine::engine::check_cancelled(cancelled)?;
        let marked = mark_state(&self.slots, self.cash.total, time)?;
        self.state
            .push_mark(&marked, &self.slots, &self.cash, time)?;
        let mut signals = Vec::new();
        let mut regime_gross_cap: Option<Weight> = None;
        for slot_index in 0..self.slots.len() {
            let Some(bar) = decision_bar_at(&self.slots[slot_index], time).cloned() else {
                return Err(LabError::DataGap(format!(
                    "market {} lacks a decision bar at {time}",
                    self.slots[slot_index].market
                )));
            };
            let position_value = checked_mul(
                self.slots[slot_index].qty,
                bar.candle.close.get(),
                "position value",
            )?;
            let actual_weight = if marked.equity.is_zero() {
                Decimal::ZERO
            } else {
                checked_div(position_value, marked.equity, "actual weight")?
            };
            {
                let slot = &mut self.slots[slot_index];
                if slot.qty > Decimal::ZERO {
                    if slot.episode_opened_at.is_none() {
                        slot.episode_opened_at = Some(bar.candle.close_time_utc);
                        slot.decision_marks_since_open = 0;
                    }
                    slot.decision_marks_since_open = slot
                        .decision_marks_since_open
                        .checked_add(1)
                        .ok_or_else(|| {
                            LabError::ResourceLimit("episode counter overflow".into())
                        })?;
                } else {
                    slot.episode_opened_at = None;
                    slot.decision_marks_since_open = 0;
                }
            }
            let holding = self.slots[slot_index].qty > Decimal::ZERO;
            let rules = self.plan.spec.rules_at(time)?;
            let fees = self.plan.spec.fee_policy_at(time)?;
            let close = bar.candle.close;
            let tick = PriceKrw::new(tick_for(close.get(), rules)?)?;
            let market_snapshot = MarketContextSnapshot {
                decision_close_krw: close,
                min_order_notional_krw: rules.min_notional,
                quantity_step: rules.quantity_step,
                tick_size_krw: tick,
                sell_fee_bps: fees.sell,
                buy_fee_bps: fees.buy,
                tradable: rules.tradable_at(time),
            };
            let execution_snapshot = ExecutionContextSnapshot {
                episode_fill_count: self.slots[slot_index].episode_fill_count,
                episode_buy_fill_count: self.slots[slot_index].episode_buy_fill_count,
                episode_sell_fill_count: self.slots[slot_index].episode_sell_fill_count,
                last_fill_price: self.slots[slot_index].last_fill_price,
                last_fill_qty: self.slots[slot_index].last_fill_qty,
                last_fill_at: self.slots[slot_index].last_fill_at,
                last_fill_side: self.slots[slot_index].last_fill_side,
                has_pending_order: false,
                pending_remaining_notional_krw: QuoteAmount::new(Decimal::ZERO)?,
                pending_partially_filled: false,
            };
            let accounting_snapshot = if holding {
                let slot = &self.slots[slot_index];
                let qty = slot.qty;
                let price_basis = slot.price_basis;
                let entry_fee = slot.open_entry_fee;
                let embedded_cost = slot.open_embedded_cost;
                let total_cost_basis =
                    checked_add(price_basis, entry_fee, "portfolio slot total cost basis")?;
                let avg_entry_price =
                    PriceKrw::new(checked_div(price_basis, qty, "portfolio avg entry price")?)?;
                let avg_cost_price = PriceKrw::new(checked_div(
                    total_cost_basis,
                    qty,
                    "portfolio avg cost price",
                )?)?;
                let gross_unrealized =
                    checked_sub(position_value, price_basis, "portfolio gross unrealized")?;
                let net_unrealized =
                    checked_sub(position_value, total_cost_basis, "portfolio net unrealized")?;
                let (exit_price, exit_unit_cost) =
                    market_price(close, Side::Sell, &self.plan.spec.costs, rules)?;
                let exit_notional =
                    checked_mul(qty, exit_price.get(), "portfolio estimated exit notional")?;
                let sell_fee_rate = bps_rate(fees.sell)?;
                let exit_fee =
                    checked_mul(exit_notional, sell_fee_rate, "portfolio estimated exit fee")?;
                let exit_embedded_cost = checked_mul(
                    qty,
                    exit_unit_cost.max(Decimal::ZERO),
                    "portfolio estimated exit embedded cost",
                )?;
                let net_exit_proceeds =
                    checked_sub(exit_notional, exit_fee, "portfolio net exit proceeds")?;
                let liquidation_net_pnl = checked_sub(
                    net_exit_proceeds,
                    total_cost_basis,
                    "portfolio estimated liquidation net pnl",
                )?;
                Some(PositionAccountingSnapshot {
                    avg_entry_price_krw: avg_entry_price,
                    avg_cost_price_krw: avg_cost_price,
                    price_basis_krw: QuoteAmount::new(price_basis)?,
                    allocated_entry_fee_krw: QuoteAmount::new(entry_fee)?,
                    allocated_entry_embedded_cost_krw: QuoteAmount::new(embedded_cost)?,
                    total_cost_basis_krw: QuoteAmount::new(total_cost_basis)?,
                    position_value_krw: QuoteAmount::new(position_value)?,
                    gross_unrealized_pnl_krw: SignedAmount::new(gross_unrealized)?,
                    net_unrealized_pnl_krw: SignedAmount::new(net_unrealized)?,
                    estimated_exit_price_krw: exit_price,
                    estimated_exit_notional_krw: QuoteAmount::new(exit_notional)?,
                    estimated_exit_fee_krw: QuoteAmount::new(exit_fee)?,
                    estimated_exit_embedded_cost_krw: QuoteAmount::new(exit_embedded_cost)?,
                    estimated_liquidation_net_pnl_krw: SignedAmount::new(liquidation_net_pnl)?,
                    cash_total_krw: QuoteAmount::new(self.cash.total)?,
                    cash_free_krw: QuoteAmount::new(self.cash.free()?)?,
                    cash_locked_krw: QuoteAmount::new(self.cash.reserved)?,
                    equity_krw: QuoteAmount::new(marked.equity)?,
                    cumulative_realized_pnl_krw: SignedAmount::new(slot.realized)?,
                    cumulative_fees_krw: QuoteAmount::new(slot.fees)?,
                })
            } else {
                None
            };
            let view = PositionView {
                actual_qty: AssetQuantity::new(self.slots[slot_index].qty)?,
                actual_weight: Weight::new(actual_weight)?,
                episode_opened_at: holding
                    .then_some(self.slots[slot_index].episode_opened_at)
                    .flatten(),
                held_decision_bars: holding
                    .then_some(self.slots[slot_index].decision_marks_since_open),
                execution: Some(execution_snapshot),
                accounting: accounting_snapshot,
                market: Some(market_snapshot),
            };
            let mut evaluation = {
                let slot = &mut self.slots[slot_index];
                slot.source_feed
                    .feed_until(&mut slot.evaluator, bar.candle.close_time_utc)?;
                slot.evaluator.observe(&bar, view)?
            }
            .ok_or_else(|| {
                LabError::InsufficientWarmup(
                    "strategy warmup did not complete by portfolio start".into(),
                )
            })?;
            self.slots[slot_index]
                .reentry_cooldown
                .hold_entry(&mut evaluation, view.actual_weight);
            let mut target = evaluation.constrained_target_weight.get();
            if let (Some(regime_spec), Some((gate, _, hysteresis))) =
                (self.regime, &mut self.slots[slot_index].gate)
            {
                // Warmup-incomplete classification applies the frozen UNKNOWN
                // rule: the gate never silently bypasses itself.
                let mut observation = gate.observe(&bar, self.plan.spec.decision_interval)?;
                let classified_regime = observation
                    .as_ref()
                    .map_or(RegimeLabel::Unknown, |observation| observation.regime);
                let applied_regime =
                    if let Some((hysteresis_bars, min_dwell_bars)) = self.adaptive_controls {
                        hysteresis.observe(classified_regime, hysteresis_bars, min_dwell_bars)
                    } else {
                        classified_regime
                    };
                let action = gate_action(regime_spec, applied_regime);
                match &action {
                    RegimeGateAction::AdaptiveV1 {
                        entry,
                        position,
                        risk_budget,
                        ..
                    } => {
                        if holding {
                            target = match position {
                                RegimePositionAction::FollowStrategy => target,
                                RegimePositionAction::HoldExisting => target.min(actual_weight),
                                RegimePositionAction::ReduceTo { max_weight } => {
                                    target.min(actual_weight).min(max_weight.get())
                                }
                                RegimePositionAction::Liquidate => Decimal::ZERO,
                            };
                            if *entry == RegimeEntryAction::Block {
                                target = target.min(actual_weight);
                            }
                        } else if *entry == RegimeEntryAction::Block {
                            target = Decimal::ZERO;
                        }
                        if let Some(cap) = risk_budget.max_gross_exposure() {
                            // Any market's regime can tighten the shared
                            // account budget; the strictest active cap wins.
                            regime_gross_cap = Some(match regime_gross_cap {
                                Some(current) if current.get() <= cap.get() => current,
                                _ => cap,
                            });
                        }
                    }
                    RegimeGateAction::Enabled
                    | RegimeGateAction::Disabled
                    | RegimeGateAction::ReducedExposure { .. } => {
                        // Keep the legacy target semantics for existing
                        // serialized gates; ADAPTIVE_V1 is explicit opt-in.
                        if !action.allows_entries() && target > Decimal::ZERO {
                            target = Decimal::ZERO;
                        } else if let Some(cap) = action.exposure_cap() {
                            target = target.min(cap.get());
                        }
                    }
                }
                if let Some(observation) = &mut observation {
                    // The ledger records the regime actually applied by the
                    // gate; causal_input_digest remains the classifier input.
                    observation.regime = applied_regime;
                }
                if let Some(observation) = observation {
                    self.state.observations.push(observation);
                }
            }
            signals.push(Signal {
                slot_index,
                target,
                raw_target: evaluation.raw_target_weight.get(),
            });
        }
        Ok(PendingPortfolioRound {
            step_index,
            time,
            signals,
            regime_gross_cap,
        })
    }

    fn settle_pending_round(&mut self) -> Result<(), LabError> {
        let pending = self.pending_round.take().ok_or_else(|| {
            LabError::Internal("portfolio phase has no pending decision round".into())
        })?;
        arbitrate_and_fill(
            &mut self.slots,
            &mut self.cash,
            &mut self.state,
            &pending.signals,
            pending.time,
            self.plan,
            self.participation_cap,
            pending.regime_gross_cap,
        )?;
        let next_time = self
            .timeline
            .get(pending.step_index + 1)
            .copied()
            .unwrap_or(self.plan.spec.range.end());
        self.apply_protection_between(pending.time, next_time)?;
        let step_seconds = u64::try_from((next_time.0 - pending.time.0).num_seconds()).unwrap_or(0);
        if step_seconds > 0 {
            let mut portfolio_has_position = false;
            for slot in &mut self.slots {
                if slot.qty > Decimal::ZERO {
                    slot.exposure_seconds = slot.exposure_seconds.saturating_add(step_seconds);
                    portfolio_has_position = true;
                }
            }
            if portfolio_has_position {
                self.state.portfolio_exposure_seconds = self
                    .state
                    .portfolio_exposure_seconds
                    .saturating_add(step_seconds);
            }
        }
        Ok(())
    }

    /// Evaluate causal OCO position protection across `[window_start, window_end)`
    /// using the shared `engine::protection::evaluate_bar_oco_protection` authority.
    #[allow(
        clippy::needless_range_loop,
        reason = "protection exits mutate individual market slots, shared cash and state"
    )]
    fn apply_protection_between(
        &mut self,
        window_start: UtcTimestamp,
        window_end: UtcTimestamp,
    ) -> Result<(), LabError> {
        let Some(protection) = &self.plan.spec.protection else {
            return Ok(());
        };
        for slot_index in 0..self.slots.len() {
            if self.slots[slot_index].qty <= Decimal::ZERO {
                continue;
            }
            let start_idx = self.slots[slot_index]
                .execution_bars
                .partition_point(|bar| bar.candle.open_time_utc < window_start);
            let end_idx = self.slots[slot_index]
                .execution_bars
                .partition_point(|bar| bar.candle.open_time_utc < window_end);
            for exec_idx in start_idx..end_idx {
                if self.slots[slot_index].qty <= Decimal::ZERO {
                    break;
                }
                let bar = self.slots[slot_index].execution_bars[exec_idx].clone();
                let execution_at = bar.candle.close_time_utc;
                let rules = self.plan.spec.rules_at(execution_at)?;
                let avg_entry_dec = checked_div(
                    self.slots[slot_index].price_basis,
                    self.slots[slot_index].qty,
                    "portfolio protection avg entry",
                )?;
                let entry_ref = PriceKrw::new(avg_entry_dec)?;
                let prior_peak = self.slots[slot_index]
                    .episode_peak_price
                    .unwrap_or(entry_ref)
                    .max(entry_ref);
                let outcome = backcraft_engine::engine::protection::evaluate_bar_oco_protection(
                    protection,
                    entry_ref,
                    prior_peak,
                    bar.candle.open,
                    bar.candle.high,
                    bar.candle.low,
                    bar.candle.close,
                    rules,
                )?;
                self.slots[slot_index].episode_peak_price = Some(outcome.updated_peak);
                if let Some(breach) = outcome.breach
                    && rules.tradable_at(execution_at)
                {
                    let liquidity_index = exec_idx.checked_sub(1).ok_or_else(|| {
                        LabError::InsufficientWarmup(
                            "portfolio protection exit needs one prior liquidity bar".into(),
                        )
                    })?;
                    let liquidity_source =
                        self.slots[slot_index].execution_bars[liquidity_index].clone();
                    if breach.kind
                        == backcraft_engine::engine::protection::ProtectionTriggerKind::HardStopLoss
                    {
                        self.slots[slot_index].reentry_cooldown =
                            backcraft_engine::engine::protection::ReentryCooldown::after_hard_stop(
                                protection.reentry_cooldown_bars,
                            );
                    }
                    let sell_qty = self.slots[slot_index].qty;
                    let requested = checked_mul(
                        sell_qty,
                        breach.execution_reference.get(),
                        "portfolio protection notional",
                    )?;
                    self.state.push_intent(
                        execution_at,
                        &self.slots[slot_index].market,
                        Side::Sell,
                        Decimal::ZERO,
                        requested,
                        0,
                    )?;
                    execute_fill(
                        &mut self.slots[slot_index],
                        &mut self.cash,
                        &mut self.state,
                        Side::Sell,
                        sell_qty,
                        None,
                        breach.execution_reference.get(),
                        breach.execution_reference.get(),
                        &bar,
                        &liquidity_source,
                        Weight::new(Decimal::ONE)?,
                        self.plan,
                        breach.kind.reason_code(),
                        execution_at,
                        execution_at,
                    )?;
                }
            }
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "terminal liquidation and portfolio-wide accounting close the one completed run"
    )]
    #[allow(
        clippy::needless_range_loop,
        reason = "terminal liquidation mutates each slot by index after reads"
    )]
    fn finish(mut self) -> Result<PortfolioLedger, LabError> {
        if self.pending_round.is_some() || self.next_step != self.timeline.len() {
            return Err(LabError::Internal(
                "portfolio finalization began before both replay phases completed".into(),
            ));
        }
        if self.plan.spec.terminal_policy == TerminalPolicy::LiquidateScenario {
            let terminal_time = self.plan.spec.range.end();
            for slot_index in 0..self.slots.len() {
                if self.slots[slot_index].qty.is_zero() {
                    continue;
                }
                let bar = self.slots[slot_index]
                    .execution_bars
                    .last()
                    .cloned()
                    .ok_or_else(|| LabError::DataGap("terminal execution bar missing".into()))?;
                if bar.candle.close_time_utc != terminal_time {
                    return Err(LabError::DataGap(
                        "terminal execution bar does not close at the range end".into(),
                    ));
                }
                let liquidity_index = self.slots[slot_index]
                    .execution_bars
                    .len()
                    .checked_sub(2)
                    .ok_or_else(|| {
                        LabError::InsufficientWarmup(
                            "terminal liquidation needs a prior liquidity bar".into(),
                        )
                    })?;
                let liquidity_source =
                    self.slots[slot_index].execution_bars[liquidity_index].clone();
                let terminal_qty = self.slots[slot_index].qty;
                execute_fill(
                    &mut self.slots[slot_index],
                    &mut self.cash,
                    &mut self.state,
                    Side::Sell,
                    terminal_qty,
                    None,
                    bar.candle.close.get(),
                    bar.candle.close.get(),
                    &bar,
                    &liquidity_source,
                    self.participation_cap,
                    self.plan,
                    ReasonCode::ArtificialTerminalExit,
                    terminal_time,
                    terminal_time,
                )?;
            }
        }
        let terminal_time = self.plan.spec.range.end();
        let terminal_mark = mark_state(&self.slots, self.cash.total, terminal_time)?;
        self.state
            .push_mark(&terminal_mark, &self.slots, &self.cash, terminal_time)?;
        let attribution = attribution(&self.slots, terminal_time)?;
        let totals = totals(&self.slots, &self.cash, &self.state, terminal_time)?;
        reconcile(&self.slots, &self.cash)?;
        // Attribution reconciliation: per-asset contributions explain whole-run PnL.
        {
            let portfolio_pnl = checked_sub(
                totals.terminal_equity.get(),
                self.cash.initial,
                "portfolio pnl",
            )?;
            let explained = attribution
                .iter()
                .map(|item| {
                    item.realized_pnl
                        .get()
                        .checked_add(item.unrealized_pnl.get())
                        .and_then(|value| value.checked_sub(item.fees.get()))
                })
                .sum::<Option<Decimal>>()
                .ok_or_else(|| LabError::AccountingInvariant("attribution sum overflow".into()))?;
            let residual = checked_sub(portfolio_pnl, explained, "attribution residual")?;
            if residual.abs() > NUMERIC_TOLERANCE {
                return Err(LabError::AccountingInvariant(format!(
                    "attribution does not reconcile: portfolio_pnl={portfolio_pnl}, explained={explained}, residual={residual}"
                )));
            }
        }
        let model_ids = self
            .slots
            .iter()
            .map(|slot| slot.model_id.clone())
            .collect();
        let state = self.state;
        Ok(PortfolioLedger {
            run_id: self.run_id.clone(),
            model_ids,
            spec: state.spec,
            decision_interval: self.plan.spec.decision_interval,
            execution_resolution: self.plan.spec.execution_resolution,
            status: PortfolioStatus::Completed,
            status_reason: None,
            intents: state.intents,
            fills: state.fills,
            rejections: state.rejections,
            marks: state.marks,
            attribution,
            totals,
            regime_observations: state.observations,
            last_event_seq: state.seq.saturating_sub(1),
        })
    }
}

fn executable_split_index(
    slots: &[MarketSlot],
    timeline: &[UtcTimestamp],
    split_at: UtcTimestamp,
) -> Result<usize, LabError> {
    let index = timeline.binary_search(&split_at).map_err(|_| {
        LabError::InvalidConfig(
            "continuous portfolio split must match a shared decision close".into(),
        )
    })?;
    if index == 0 || index + 1 >= timeline.len() {
        return Err(LabError::InvalidConfig(
            "continuous portfolio split must be a strict interior point of the shared grid".into(),
        ));
    }
    for slot in slots {
        let execution_index = execution_bar_index_at(slot, split_at).ok_or_else(|| {
            LabError::DataGap(format!(
                "market {} has no executable open at portfolio split {split_at}",
                slot.market
            ))
        })?;
        if execution_index == 0 {
            return Err(LabError::InsufficientWarmup(format!(
                "market {} has no prior liquidity bar at portfolio split {split_at}",
                slot.market
            )));
        }
    }
    Ok(index)
}

/// One strategy binding per market, matching the portfolio asset list.
#[expect(
    clippy::too_many_lines,
    reason = "slot construction binds frozen bars, policies and causal gates in one pass"
)]
fn market_slots(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    spec: &PortfolioSpec,
    regime: Option<&RegimeGateSpec>,
    run_id: &RunId,
) -> Result<Vec<MarketSlot>, LabError> {
    if plan.spec.markets.len() != spec.assets.len() {
        return Err(LabError::InvalidConfig(
            "portfolio assets must cover exactly the plan markets".into(),
        ));
    }
    let bar_cache = PreparedBarCache::prewarm_for_plan(plan, datasets, &|| false);
    let mut slots = Vec::new();
    for asset in &spec.assets {
        let admissions: Vec<_> = plan
            .admissions
            .iter()
            .filter(|admission| admission.market == asset.market)
            .collect();
        if admissions.len() != 1 {
            return Err(LabError::InvalidConfig(format!(
                "portfolio requires exactly one admitted strategy per market; {} has {}",
                asset.market,
                admissions.len()
            )));
        }
        let admission = admissions[0];
        if admission.status != AdmissionStatus::Eligible {
            return Err(LabError::InvalidConfig(format!(
                "portfolio market {} is not eligible",
                asset.market
            )));
        }
        let binding: StrategyBinding = backcraft_contracts::strategy_binding(plan, admission)?;
        let strategy_kind = binding.kind();
        let evaluator = PolicyEvaluator::compile(
            binding,
            plan,
            asset.market.clone(),
            plan.spec.decision_interval,
        )?;
        let warmup = u32::try_from(evaluator.decision_warmup_bars())
            .map_err(|_| LabError::ResourceLimit("policy warmup overflow".into()))?;
        let decision_range = plan
            .spec
            .range
            .with_warmup(warmup, plan.spec.decision_interval)?;
        let execution_range = plan
            .spec
            .range
            .with_warmup(1, plan.spec.execution_resolution)?;
        let decision_bars = backcraft_engine::policy_engine::prepare_interval_bars_cached(
            datasets,
            &asset.market,
            plan.spec.decision_interval,
            backcraft_engine::policy_engine::SourceWindow::declared_warmup(
                decision_range,
                plan.spec.range.start(),
            ),
            Some(&bar_cache),
        )?;
        let execution_bars = backcraft_engine::policy_engine::prepare_interval_bars_cached(
            datasets,
            &asset.market,
            plan.spec.execution_resolution,
            execution_range,
            Some(&bar_cache),
        )?;
        // Bounded causal cross-interval stream per declared source interval.
        let source_feed = CrossIntervalFeed::new_with_cache(
            &evaluator,
            datasets,
            &asset.market,
            plan.spec.range,
            Some(&bar_cache),
        )?;
        // The classifier keeps its own causal stream: its warmup is usually
        // longer than the strategy's, and the strategy stream must stay at
        // the declared policy warmup for reproducibility.
        let gate = match regime {
            Some(regime_spec) => {
                let gate_warmup = u32::try_from(regime_spec.classifier.warmup_bars())
                    .map_err(|_| LabError::ResourceLimit("classifier warmup overflow".into()))?;
                let gate_range = plan
                    .spec
                    .range
                    .with_warmup(gate_warmup, plan.spec.decision_interval)?;
                let gate_bars = backcraft_engine::engine::observations_for_range(
                    datasets,
                    &asset.market,
                    plan.spec.decision_interval,
                    Some(gate_range),
                )?
                .into_iter()
                .cloned()
                .collect();
                Some((
                    RegimeClassifier::new(
                        regime_spec.classifier.clone(),
                        asset.market.clone(),
                        plan_dataset_digest(plan),
                    ),
                    gate_bars,
                    RegimeHysteresisState::default(),
                ))
            }
            None => None,
        };
        slots.push(MarketSlot {
            market: asset.market.clone(),
            model_id: ModelId::from_seed(&format!("{run_id}:{}", asset.market.code())),
            strategy_kind,
            evaluator,
            decision_bars,
            execution_bars,
            qty: Decimal::ZERO,
            price_basis: Decimal::ZERO,
            open_entry_fee: Decimal::ZERO,
            open_embedded_cost: Decimal::ZERO,
            realized: Decimal::ZERO,
            fees: Decimal::ZERO,
            buy_notional: Decimal::ZERO,
            sell_notional: Decimal::ZERO,
            closed_trades: 0,
            max_weight_seen: Decimal::ZERO,
            exposure_seconds: 0,
            episode_opened_at: None,
            decision_marks_since_open: 0,
            episode_fill_count: 0,
            episode_buy_fill_count: 0,
            episode_sell_fill_count: 0,
            last_fill_price: None,
            last_fill_qty: None,
            last_fill_at: None,
            last_fill_side: None,
            episode_peak_price: None,
            reentry_cooldown: backcraft_engine::engine::protection::ReentryCooldown::default(),
            source_feed,
            gate,
        });
    }
    Ok(slots)
}

/// The plan-level dataset digest binds regime observation inputs.
fn plan_dataset_digest(plan: &ResolvedPlan) -> ContentHash {
    let mut combined = String::new();
    for (id, digest) in &plan.dataset_digests {
        combined.push_str(id.as_str());
        combined.push(':');
        combined.push_str(digest.as_str());
        combined.push(';');
    }
    ContentHash::of_bytes(combined.as_bytes())
}

/// Shared decision closes inside the evaluation range; misalignment fails closed.
fn shared_timeline(
    slots: &[MarketSlot],
    plan: &ResolvedPlan,
) -> Result<Vec<UtcTimestamp>, LabError> {
    let first = slots
        .first()
        .ok_or_else(|| LabError::InvalidConfig("no portfolio markets".into()))?;
    let in_range =
        |time: &UtcTimestamp| *time >= plan.spec.range.start() && *time < plan.spec.range.end();
    let timeline: Vec<UtcTimestamp> = first
        .decision_bars
        .iter()
        .map(|bar| bar.candle.close_time_utc)
        .filter(in_range)
        .collect();
    for slot in slots {
        let closes: Vec<UtcTimestamp> = slot
            .decision_bars
            .iter()
            .map(|bar| bar.candle.close_time_utc)
            .filter(in_range)
            .collect();
        if closes != timeline {
            return Err(LabError::DataGap(
                "market decision grids are not aligned; shared-capital arbitration requires identical decision closes".into(),
            ));
        }
    }
    Ok(timeline)
}

/// Mark every market at the latest decision close at or before `time`.
fn mark_state(
    slots: &[MarketSlot],
    cash_total: Decimal,
    time: UtcTimestamp,
) -> Result<PortfolioMark, LabError> {
    let mut position_value = Decimal::ZERO;
    let mut slot_values = Vec::with_capacity(slots.len());
    for slot in slots {
        let close = close_at(slot, time)?;
        let value = checked_mul(slot.qty, close, "marked position")?;
        position_value = checked_add(position_value, value, "position sum")?;
        slot_values.push((slot.market.code(), value));
    }
    let equity = checked_add(cash_total, position_value, "portfolio equity")?;
    let mut weights = BTreeMap::new();
    for (market_code, value) in slot_values {
        let weight = if equity.is_zero() {
            Decimal::ZERO
        } else {
            checked_div(value, equity, "asset weight")?
        };
        weights.insert(market_code, weight);
    }
    let gross_weight = if equity.is_zero() {
        Decimal::ZERO
    } else {
        checked_div(position_value, equity, "gross weight")?
    };
    Ok(PortfolioMark {
        cash: cash_total,
        position_value,
        gross_weight,
        equity,
        weights,
    })
}

/// Latest decision close at or before `time`; the terminal instant prefers the
/// execution bar that closes exactly at the range end.
fn close_at(slot: &MarketSlot, time: UtcTimestamp) -> Result<Decimal, LabError> {
    if let Ok(index) = slot
        .execution_bars
        .binary_search_by_key(&time, |bar| bar.candle.close_time_utc)
    {
        return Ok(slot.execution_bars[index].candle.close.get());
    }
    slot.decision_bars
        .partition_point(|bar| bar.candle.close_time_utc <= time)
        .checked_sub(1)
        .and_then(|index| slot.decision_bars.get(index))
        .map(|bar| bar.candle.close.get())
        .ok_or_else(|| {
            LabError::DataGap(format!(
                "portfolio market {} has no causal close at or before {time}",
                slot.market
            ))
        })
}

/// Find one exact close in the prepared, strictly ordered decision grid.
fn decision_bar_at(slot: &MarketSlot, time: UtcTimestamp) -> Option<&CandleObservation> {
    let index = slot
        .decision_bars
        .binary_search_by_key(&time, |bar| bar.candle.close_time_utc)
        .ok()?;
    slot.decision_bars.get(index)
}

/// Find one exact open in the prepared, strictly ordered execution grid.
fn execution_bar_index_at(slot: &MarketSlot, time: UtcTimestamp) -> Option<usize> {
    slot.execution_bars
        .binary_search_by_key(&time, |bar| bar.candle.open_time_utc)
        .ok()
}

/// Unrealized profit of every position at `time` (mark value minus basis).
fn unrealized_at(slots: &[MarketSlot], time: UtcTimestamp) -> Result<Decimal, LabError> {
    let mut total = Decimal::ZERO;
    for slot in slots {
        let close = close_at(slot, time)?;
        let value = checked_mul(slot.qty, close, "marked value")?;
        total = checked_add(
            total,
            checked_sub(value, slot.price_basis, "unrealized")?,
            "total unrealized",
        )?;
    }
    Ok(total)
}
