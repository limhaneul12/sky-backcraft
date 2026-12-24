//! Pure deterministic model execution and exact spot-account accounting.

pub mod accounting;
mod episode;
pub mod execution;
mod exits;
pub(crate) mod intrabar;
mod orders;
pub mod protection;
mod run;

use crate::strategy::{
    ExecutionContextSnapshot, MarketContextSnapshot, PositionAccountingSnapshot, PositionView,
    StrategyEvaluation,
};
use accounting::{Account, MarkedAccount, checked_add, checked_div, checked_mul, checked_sub};
use backcraft_contracts::{
    AccountMark, AssetQuantity, CandleObservation, CostFeatureInputs, CostPolicy, CostProvenance,
    CostProxyInputs, DatasetSnapshot, EpisodeId, EpisodeRecord, EventContext, FillRecord,
    HARD_MAX_MODEL_EVENTS, LabError, MAX_DATASET_ROWS, ModelAdmission, ModelLedger, ModelStatus,
    OrderRecord, OrderStatus, PriceKrw, QuoteAmount, ReasonCode, ResolvedPlan, RunId, Side,
    SignalId, SignalOutcome, SignalRecord, SignedAmount, SimulatedOrderType, StrategyBinding,
    UtcRange, UtcTimestamp, Weight,
};
use execution::{PlannedFill, bps_rate, market_price, tick_for};
use protection::ReentryCooldown;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

pub(crate) use episode::ActiveEpisode;
use run::run_model_inner;
pub use run::{EngineCheckpoint, run_model_split_with_cache, validate_split};

const STRATEGY_VERSION: &str = "spot-lab-strategy-v1";
const EXECUTION_POLICY_VERSION: &str = "next-bar-open-v2-decision-mark-fixed-base-quantity";
const PASSIVE_POLICY_VERSION: &str = "passive-buy-v1-strict-penetration-partial-once-ttl1";
const PASSIVE_LIMIT_POLICY_VERSION: &str = "passive-limit-v1-strict-penetration-partial-once-ttl1";
const PROTECTION_POLICY_VERSION: &str = "position-protection-oco-v1";
const EPISODE_SAMPLING: &str = "EXECUTION_CLOSE_AND_AFTER_FILL_NET_PNL_V1";

const fn is_passive_order_type(order_type: SimulatedOrderType) -> bool {
    matches!(
        order_type,
        SimulatedOrderType::PassiveBuyLimit | SimulatedOrderType::PassiveSellLimit
    )
}

/// Execute one admitted model against immutable inputs without clocks, I/O, or global state.
///
/// The caller owns cross-model ordering and passes the first sequence number reserved for this
/// model. Returned fact vectors are bounded by [`HARD_MAX_MODEL_EVENTS`].
///
/// # Errors
/// Rejects mismatched frozen inputs, unsupported G1 execution modes, invalid arithmetic,
/// event-capacity excess, or explicit cancellation.
#[allow(
    clippy::too_many_lines,
    reason = "the causal execution-grid loop is one ordered state-machine phase"
)]
pub fn run_model(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    run_id: &RunId,
    admission: &ModelAdmission,
    seq_start: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<ModelLedger, LabError> {
    run_model_with_cache(
        plan, datasets, run_id, admission, seq_start, cancelled, None,
    )
}

/// Execute one admitted model against immutable inputs with an optional
/// pre-warmed [`crate::policy_engine::PreparedBarCache`] to eliminate redundant
/// dataset scanning and MTF resampling across admissions.
///
/// # Errors
/// Has the same failure contract as [`run_model`].
#[allow(
    clippy::too_many_arguments,
    reason = "the cached model runner accepts frozen inputs and its optional prepared-bar cache"
)]
pub fn run_model_with_cache(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    run_id: &RunId,
    admission: &ModelAdmission,
    seq_start: u64,
    cancelled: &dyn Fn() -> bool,
    bar_cache: Option<&crate::policy_engine::PreparedBarCache>,
) -> Result<ModelLedger, LabError> {
    run_model_inner(
        plan, datasets, run_id, admission, seq_start, cancelled, bar_cache, None,
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingExecution {
    pub(crate) signal_index: usize,
    pub target: Weight,
    pub(crate) request: PlannedFill,
    pub order: OrderRecord,
    pub(crate) decision_reference: PriceKrw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutionMoment {
    MarketOpen,
    OrderbookClose,
    PassiveClose,
    ProtectionExit,
    TerminalClose,
}

/// Carried strategy decision snapshot used as fallback when an engine's
/// `signals` vector is drained between steps (e.g., paper trading) before an
/// intrabar protection exit fires.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CarriedStrategyDecision {
    indicators: backcraft_contracts::IndicatorSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy_trace: Option<backcraft_contracts::PolicyTrace>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineState {
    pub run_id: RunId,
    pub model_id: backcraft_contracts::ModelId,
    pub market: backcraft_contracts::MarketId,
    pub(crate) strategy: StrategyBinding,
    pub account: Account,
    pub seq: u64,
    record_count: usize,
    pub(crate) signals: Vec<SignalRecord>,
    pub(crate) orders: Vec<OrderRecord>,
    pub order_events: Vec<OrderRecord>,
    pub fills: Vec<FillRecord>,
    pub episodes: Vec<EpisodeRecord>,
    pub(crate) active_episode: Option<ActiveEpisode>,
    pub(crate) marks: Vec<AccountMark>,
    last_target: Weight,
    #[serde(default, skip_serializing_if = "ReentryCooldown::is_idle")]
    reentry_cooldown: ReentryCooldown,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_strategy_decision: Option<CarriedStrategyDecision>,
}

/// Every record an [`EngineState`] produced since its last drain.
#[derive(Debug)]
#[non_exhaustive]
pub struct EngineRecords {
    pub signals: Vec<SignalRecord>,
    pub orders: Vec<OrderRecord>,
    pub order_events: Vec<OrderRecord>,
    pub fills: Vec<FillRecord>,
    pub marks: Vec<AccountMark>,
    pub episodes: Vec<EpisodeRecord>,
}

impl EngineState {
    /// Records produced since the last drain, counted against the run limit.
    #[must_use]
    pub fn record_count(&self) -> usize {
        self.record_count
    }

    /// Target weight of the most recent decision.
    #[must_use]
    pub fn last_target(&self) -> Weight {
        self.last_target
    }

    /// Remember the target weight a decision aimed for.
    pub fn record_decision_target(&mut self, target: Weight) {
        self.last_target = target;
    }

    /// Apply any active hard-stop re-entry cooldown to a strategy evaluation
    /// before its signal is recorded.
    pub fn hold_entry_during_cooldown(
        &mut self,
        evaluation: &mut StrategyEvaluation,
        actual_weight: Weight,
    ) -> bool {
        self.reentry_cooldown.hold_entry(evaluation, actual_weight)
    }

    /// Persist the latest strategy decision's indicators and trace across
    /// `drain_records` boundaries when OCO protection is enabled.
    pub fn remember_strategy_decision(&mut self, signal_index: usize) {
        if let Some(signal) = self.signals.get(signal_index) {
            self.last_strategy_decision = Some(CarriedStrategyDecision {
                indicators: signal.indicators.clone(),
                policy_trace: signal.policy_trace.clone(),
            });
        }
    }

    /// Advance the active episode's running trailing-stop peak across a
    /// non-trading catch-up bar without emitting orders or fills.
    pub fn advance_protection_peak_without_trading(&mut self, bar_high: PriceKrw) {
        if self.account.qty() > Decimal::ZERO
            && let Some(episode) = self.active_episode.as_mut()
        {
            episode.running_peak_price = Some(
                episode
                    .running_peak_price
                    .map_or(bar_high, |peak| peak.max(bar_high)),
            );
        }
    }

    /// Signals recorded since the last drain.
    #[must_use]
    pub fn signals(&self) -> &[SignalRecord] {
        &self.signals
    }

    /// Open-order projections recorded since the last drain.
    #[must_use]
    pub fn orders(&self) -> &[OrderRecord] {
        &self.orders
    }

    /// Account marks recorded since the last drain.
    #[must_use]
    pub fn marks(&self) -> &[AccountMark] {
        &self.marks
    }

    /// Record how the signal at `signal_index` ended when the caller, not the
    /// engine, decided it (a rule-blocked or unfilled paper decision).
    pub fn set_signal_outcome(&mut self, signal_index: usize, outcome: SignalOutcome) {
        self.signals[signal_index].outcome = outcome;
    }

    /// Take back the mark recorded last and restart the record count, so a
    /// caller can keep that mark outside the drained records (the paper
    /// session's initial mark).
    pub fn take_unrecorded_mark(&mut self) -> Option<AccountMark> {
        let mark = self.marks.pop();
        self.record_count = 0;
        mark
    }

    /// Drop the open-order projections, hand over the order events not yet
    /// drained and restart the record count (paper lifecycle cancellation).
    pub fn take_lifecycle_cancellations(&mut self) -> Vec<OrderRecord> {
        self.orders.clear();
        let cancelled = std::mem::take(&mut self.order_events);
        self.record_count = 0;
        cancelled
    }

    /// Hand over every record produced since the last drain and restart the
    /// record count.
    pub fn drain_records(&mut self) -> EngineRecords {
        let records = EngineRecords {
            signals: std::mem::take(&mut self.signals),
            orders: std::mem::take(&mut self.orders),
            order_events: std::mem::take(&mut self.order_events),
            fills: std::mem::take(&mut self.fills),
            marks: std::mem::take(&mut self.marks),
            episodes: std::mem::take(&mut self.episodes),
        };
        self.record_count = 0;
        records
    }

    /// Start an empty engine state for one admitted model.
    ///
    /// # Errors
    /// Propagates contract validation failures.
    pub fn new(
        run_id: RunId,
        admission: &ModelAdmission,
        strategy: StrategyBinding,
        initial_cash: QuoteAmount,
        seq_start: u64,
    ) -> Result<Self, LabError> {
        Ok(Self {
            run_id,
            model_id: admission.model_id.clone(),
            market: admission.market.clone(),
            strategy,
            account: Account::new(initial_cash),
            seq: seq_start,
            record_count: 0,
            signals: Vec::new(),
            orders: Vec::new(),
            order_events: Vec::new(),
            fills: Vec::new(),
            episodes: Vec::new(),
            active_episode: None,
            marks: Vec::new(),
            last_target: Weight::new(Decimal::ZERO)?,
            reentry_cooldown: ReentryCooldown::default(),
            last_strategy_decision: None,
        })
    }

    /// Project the current position for strategy evaluation.
    ///
    /// # Errors
    /// [`LabError::ResourceLimit`] and checked-arithmetic failures.
    pub fn position_view(
        &mut self,
        marked: MarkedAccount,
        decision_bar: &CandleObservation,
        pending: Option<&PendingExecution>,
        plan: &ResolvedPlan,
        at: UtcTimestamp,
    ) -> Result<PositionView, LabError> {
        if let Some(episode) = &mut self.active_episode
            && at >= episode.opened_at
        {
            episode.decision_marks_since_open = episode
                .decision_marks_since_open
                .checked_add(1)
                .ok_or_else(|| {
                    LabError::ResourceLimit("episode holding counter overflow".into())
                })?;
        }
        let (opened_at, held, allocated_entry_fee, allocated_embedded_cost) =
            match &self.active_episode {
                Some(episode) => (
                    Some(episode.opened_at),
                    Some(episode.decision_marks_since_open),
                    episode.allocated_entry_fee,
                    episode.allocated_embedded_cost,
                ),
                None => (None, None, Decimal::ZERO, Decimal::ZERO),
            };
        let close = decision_bar.candle.close;
        let rules = plan.spec.rules_at(at)?;
        let (costs, _) = effective_costs(plan, at, decision_bar, marked.position_value)?;
        let tick = PriceKrw::new(tick_for(close.get(), rules)?)?;
        let market_snapshot = MarketContextSnapshot {
            decision_close_krw: close,
            min_order_notional_krw: rules.min_notional,
            quantity_step: rules.quantity_step,
            tick_size_krw: tick,
            sell_fee_bps: costs.sell_fee_bps,
            buy_fee_bps: costs.buy_fee_bps,
            tradable: rules.tradable_at(at),
        };
        let execution_snapshot = self.execution_snapshot(close, pending)?;
        let accounting_snapshot = self.accounting_snapshot(
            marked,
            close,
            allocated_entry_fee,
            allocated_embedded_cost,
            &costs,
            rules,
        )?;

        Ok(PositionView {
            actual_qty: AssetQuantity::new(self.account.qty())?,
            actual_weight: Weight::new(marked.actual_weight)?,
            episode_opened_at: opened_at,
            held_decision_bars: held,
            execution: Some(execution_snapshot),
            accounting: accounting_snapshot,
            market: Some(market_snapshot),
        })
    }

    fn execution_snapshot(
        &self,
        close: PriceKrw,
        pending: Option<&PendingExecution>,
    ) -> Result<ExecutionContextSnapshot, LabError> {
        let (has_pending_order, pending_remaining_notional_krw, pending_partially_filled) =
            if let Some(order_state) = pending {
                let rem_qty = checked_sub(
                    order_state.order.requested_qty.get(),
                    order_state.order.cumulative_filled_qty.get(),
                    "pending order remaining qty",
                )?
                .max(Decimal::ZERO);
                let ref_price = order_state.order.requested_price.unwrap_or(close).get();
                let rem_notional =
                    checked_mul(rem_qty, ref_price, "pending order remaining notional")?;
                (
                    true,
                    QuoteAmount::new(rem_notional)?,
                    order_state.order.cumulative_filled_qty.get() > Decimal::ZERO,
                )
            } else {
                (false, QuoteAmount::new(Decimal::ZERO)?, false)
            };

        let (
            episode_fill_count,
            episode_buy_fill_count,
            episode_sell_fill_count,
            last_fill_price,
            last_fill_qty,
            last_fill_at,
            last_fill_side,
        ) = match &self.active_episode {
            Some(episode) => (
                episode.episode_fill_count,
                episode.episode_buy_fill_count,
                episode.episode_sell_fill_count,
                episode.last_fill_price,
                episode.last_fill_qty,
                episode.last_fill_at,
                episode.last_fill_side,
            ),
            None => (0, 0, 0, None, None, None, None),
        };

        Ok(ExecutionContextSnapshot {
            episode_fill_count,
            episode_buy_fill_count,
            episode_sell_fill_count,
            last_fill_price,
            last_fill_qty,
            last_fill_at,
            last_fill_side,
            has_pending_order,
            pending_remaining_notional_krw,
            pending_partially_filled,
        })
    }

    fn accounting_snapshot(
        &self,
        marked: MarkedAccount,
        close: PriceKrw,
        allocated_entry_fee: Decimal,
        allocated_embedded_cost: Decimal,
        costs: &CostPolicy,
        rules: &backcraft_contracts::MarketRuleSnapshot,
    ) -> Result<Option<PositionAccountingSnapshot>, LabError> {
        let qty = self.account.qty();
        if qty <= Decimal::ZERO {
            return Ok(None);
        }
        let account_state = self.account.state()?;
        let price_basis = account_state.price_basis.get();
        let total_cost_basis = checked_add(
            price_basis,
            allocated_entry_fee,
            "position total cost basis",
        )?;
        let avg_entry_price =
            PriceKrw::new(checked_div(price_basis, qty, "position avg entry price")?)?;
        let avg_cost_price = PriceKrw::new(checked_div(
            total_cost_basis,
            qty,
            "position avg cost price",
        )?)?;
        let position_value = marked.position_value;
        let gross_unrealized = marked.gross_unrealized;
        let net_unrealized =
            checked_sub(position_value, total_cost_basis, "position net unrealized")?;
        let (exit_price, exit_unit_cost) = market_price(close, Side::Sell, costs, rules)?;
        let exit_notional = checked_mul(qty, exit_price.get(), "estimated exit notional")?;
        let sell_fee_rate = bps_rate(costs.sell_fee_bps)?;
        let exit_fee = checked_mul(exit_notional, sell_fee_rate, "estimated exit fee")?;
        let exit_embedded_cost = checked_mul(
            qty,
            exit_unit_cost.max(Decimal::ZERO),
            "estimated exit embedded cost",
        )?;
        let net_exit_proceeds =
            checked_sub(exit_notional, exit_fee, "estimated net exit proceeds")?;
        let liquidation_net_pnl = checked_sub(
            net_exit_proceeds,
            total_cost_basis,
            "estimated liquidation net pnl",
        )?;
        Ok(Some(PositionAccountingSnapshot {
            avg_entry_price_krw: avg_entry_price,
            avg_cost_price_krw: avg_cost_price,
            price_basis_krw: account_state.price_basis,
            allocated_entry_fee_krw: QuoteAmount::new(allocated_entry_fee)?,
            allocated_entry_embedded_cost_krw: QuoteAmount::new(allocated_embedded_cost)?,
            total_cost_basis_krw: QuoteAmount::new(total_cost_basis)?,
            position_value_krw: QuoteAmount::new(position_value)?,
            gross_unrealized_pnl_krw: SignedAmount::new(gross_unrealized)?,
            net_unrealized_pnl_krw: SignedAmount::new(net_unrealized)?,
            estimated_exit_price_krw: exit_price,
            estimated_exit_notional_krw: QuoteAmount::new(exit_notional)?,
            estimated_exit_fee_krw: QuoteAmount::new(exit_fee)?,
            estimated_exit_embedded_cost_krw: QuoteAmount::new(exit_embedded_cost)?,
            estimated_liquidation_net_pnl_krw: SignedAmount::new(liquidation_net_pnl)?,
            cash_total_krw: account_state.cash_total,
            cash_free_krw: account_state.cash_free,
            cash_locked_krw: account_state.cash_reserved,
            equity_krw: QuoteAmount::new(marked.equity)?,
            cumulative_realized_pnl_krw: account_state.gross_realized,
            cumulative_fees_krw: account_state.cumulative_fees,
        }))
    }

    /// Record one strategy evaluation as the next signal and return its index.
    ///
    /// # Errors
    /// Fails when the run event capacity is exhausted or the event context cannot be built.
    pub fn push_signal(
        &mut self,
        bar: &CandleObservation,
        evaluation: &StrategyEvaluation,
        actual_weight: Weight,
        valid_until: UtcTimestamp,
    ) -> Result<usize, LabError> {
        self.ensure_capacity(1)?;
        let context = self.next_context(evaluation.decision_time)?;
        let signal_id =
            SignalId::from_seed(&format!("model:{}:signal:bar:{}", self.model_id, bar.id));
        let intended_side = match evaluation.constrained_target_weight.cmp(&actual_weight) {
            std::cmp::Ordering::Greater => Some(Side::Buy),
            std::cmp::Ordering::Less => Some(Side::Sell),
            std::cmp::Ordering::Equal => None,
        };
        let no_action = intended_side.is_none();
        self.signals.push(SignalRecord {
            context,
            signal_id,
            strategy: self.strategy.kind(),
            strategy_version: STRATEGY_VERSION.into(),
            policy_ref: evaluation.policy_ref.clone(),
            policy_trace: evaluation.policy_trace.clone(),
            decision_trace: None,
            actual_weight_at_decision: Some(actual_weight),
            source_bar_ids: vec![bar.id.clone()],
            signal_time: evaluation.decision_time,
            decision_available_at: evaluation.decision_time,
            valid_until,
            state_before: evaluation.state_before,
            state_after: evaluation.state_after,
            raw_target_weight: evaluation.raw_target_weight,
            constrained_target_weight: evaluation.constrained_target_weight,
            intended_side,
            reasons: evaluation.reasons.clone(),
            indicators: evaluation.indicators.clone(),
            outcome: if no_action {
                SignalOutcome::NoAction
            } else {
                SignalOutcome::OrderUnfilled
            },
        });
        Ok(self.signals.len() - 1)
    }

    fn transition_order(
        &mut self,
        order: &OrderRecord,
        at: UtcTimestamp,
        status: OrderStatus,
        cumulative: AssetQuantity,
        reason: ReasonCode,
        episode_id: Option<EpisodeId>,
    ) -> Result<OrderRecord, LabError> {
        self.ensure_capacity(1)?;
        let mut event = order.clone();
        event.context = self.next_context(at)?;
        event.status = status;
        event.cumulative_filled_qty = cumulative;
        if episode_id.is_some() {
            event.episode_id = episode_id;
        }
        event.reason = reason;
        self.order_events.push(event.clone());
        Ok(event)
    }

    fn push_order_projection(&mut self, projection: OrderRecord) -> Result<(), LabError> {
        self.ensure_capacity(1)?;
        self.record_count += 1;
        self.orders.push(projection);
        Ok(())
    }

    fn next_context(&mut self, at: UtcTimestamp) -> Result<EventContext, LabError> {
        let event_seq = self.seq;
        self.seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("event sequence overflow".into()))?;
        self.record_count += 1;
        Ok(EventContext {
            run_id: self.run_id.clone(),
            model_id: self.model_id.clone(),
            market: self.market.clone(),
            event_seq,
            accounting_event_time: at,
        })
    }

    fn ensure_capacity(&self, additional: usize) -> Result<(), LabError> {
        if self
            .record_count
            .checked_add(additional)
            .is_none_or(|count| count > HARD_MAX_MODEL_EVENTS)
        {
            return Err(LabError::ResourceLimit(format!(
                "model event count exceeds {HARD_MAX_MODEL_EVENTS}"
            )));
        }
        Ok(())
    }

    pub(crate) fn into_ledger(self) -> ModelLedger {
        ModelLedger {
            model_id: self.model_id,
            market: self.market,
            strategy: self.strategy,
            status: ModelStatus::Completed,
            status_reason: None,
            signals: self.signals,
            orders: self.orders,
            order_events: self.order_events,
            fills: self.fills,
            episodes: self.episodes,
            account_marks: self.marks,
            last_event_seq: self.seq.saturating_sub(1),
        }
    }
}

/// Check that every frozen dataset matches its admitted identity and size limits.
///
/// # Errors
/// [`LabError::InputHashMismatch`] or [`LabError::ResourceLimit`].
pub fn validate_frozen_datasets(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
) -> Result<(), LabError> {
    if datasets.len() != plan.spec.dataset_ids.len()
        || datasets.len() != plan.dataset_digests.len()
        || datasets
            .iter()
            .any(|snapshot| snapshot.observations.len() > MAX_DATASET_ROWS)
    {
        return Err(LabError::ResourceLimit(
            "dataset inputs differ from the bounded frozen plan".into(),
        ));
    }
    for (dataset_id, digest) in &plan.dataset_digests {
        let snapshot = datasets
            .iter()
            .find(|candidate| &candidate.manifest.id == dataset_id)
            .ok_or_else(|| LabError::InputHashMismatch(format!("missing dataset {dataset_id}")))?;
        if &snapshot.manifest.semantic_digest != digest {
            return Err(LabError::InputHashMismatch(format!(
                "dataset digest mismatch: {dataset_id}"
            )));
        }
    }
    Ok(())
}

/// Select the observations of one market and interval inside a range.
///
/// # Errors
/// [`LabError::DataGap`] when the window is empty, incomplete or misaligned; [`LabError::Conflict`] on duplicate open times.
pub fn observations_for_range<'a>(
    datasets: &'a [DatasetSnapshot],
    market: &backcraft_contracts::MarketId,
    interval: backcraft_contracts::CandleInterval,
    causal_range: Option<UtcRange>,
) -> Result<Vec<&'a CandleObservation>, LabError> {
    let mut observations = datasets
        .iter()
        .flat_map(|dataset| dataset.observations.iter())
        .filter(|observation| {
            observation.candle.market == market.code() && observation.candle.interval == interval
        })
        .collect::<Vec<_>>();
    observations.sort_by(|left, right| {
        left.candle
            .open_time_utc
            .cmp(&right.candle.open_time_utc)
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });
    if let Some(range) = causal_range {
        observations.retain(|observation| range.contains(observation.candle.open_time_utc));
    }
    if observations.is_empty() {
        return Err(LabError::DataGap(format!(
            "no {interval:?} observations for {market}"
        )));
    }
    if observations
        .windows(2)
        .any(|pair| pair[0].candle.open_time_utc == pair[1].candle.open_time_utc)
    {
        return Err(LabError::Conflict(
            "duplicate market/interval candle open time".into(),
        ));
    }
    if observations.iter().any(|observation| {
        !observation.candle.completed
            || observation.candle.close_time_utc.0 - observation.candle.open_time_utc.0
                != interval.duration()
    }) || observations
        .windows(2)
        .any(|pair| pair[0].candle.close_time_utc != pair[1].candle.open_time_utc)
    {
        return Err(LabError::DataGap(
            "observation source window is incomplete or misaligned".into(),
        ));
    }
    Ok(observations)
}

/// Add a latency in milliseconds to a timestamp.
///
/// # Errors
/// [`LabError::InvalidConfig`] when the result overflows.
pub fn add_millis(time: UtcTimestamp, millis: u64) -> Result<UtcTimestamp, LabError> {
    let millis = i64::try_from(millis)
        .map_err(|_| LabError::InvalidConfig("latency does not fit timestamp arithmetic".into()))?;
    time.0
        .checked_add_signed(chrono::Duration::milliseconds(millis))
        .map(UtcTimestamp)
        .ok_or_else(|| LabError::InvalidConfig("latency timestamp overflow".into()))
}

fn slippage_bps(side: Side, fill: Decimal, reference: Decimal) -> Result<Decimal, LabError> {
    let ratio = checked_sub(
        checked_div(fill, reference, "slippage ratio")?,
        Decimal::ONE,
        "slippage",
    )?;
    let signed = match side {
        Side::Buy => ratio,
        Side::Sell => -ratio,
    };
    checked_mul(signed, Decimal::from(10_000), "slippage bps")
}

/// Proxy liquidity features of one completed bar: `(high-low)/close` range
/// fraction and the observed `quote_turnover`. Zero-close bars are flat.
fn liquidity_features(liquidity: &CandleObservation) -> Result<(Decimal, Decimal), LabError> {
    let close = liquidity.candle.close.get();
    let turnover = liquidity.candle.quote_turnover.get();
    if close.is_zero() {
        return Ok((Decimal::ZERO, turnover));
    }
    let range = checked_sub(
        liquidity.candle.high.get(),
        liquidity.candle.low.get(),
        "bar range",
    )?;
    let fraction = checked_div(range, close, "bar range fraction")?;
    Ok((fraction, turnover))
}

/// Fees and slippage in effect at `at`, resolved from the point-in-time rule
/// snapshot and the optional dynamic OHLCV-proxy cost model. The dynamic model
/// only reads the completed liquidity-source bar, never the execution bar.
///
/// # Errors
/// Propagates rule-snapshot and checked-arithmetic failures.
pub fn effective_costs(
    plan: &ResolvedPlan,
    at: UtcTimestamp,
    liquidity: &CandleObservation,
    requested_notional: Decimal,
) -> Result<(CostPolicy, Option<CostProvenance>), LabError> {
    let mut costs = plan.spec.costs.clone();
    let fees = plan.spec.fee_policy_at(at)?;
    costs.buy_fee_bps = fees.buy;
    costs.sell_fee_bps = fees.sell;
    costs.maker_fee_bps = fees.maker;
    let Some(dynamic) = &plan.spec.costs.dynamic else {
        return Ok((costs, None));
    };
    let (range_fraction, turnover) = liquidity_features(liquidity)?;
    let effective = dynamic.effective_slippage_bps(CostFeatureInputs {
        bar_range_fraction: range_fraction,
        quote_turnover: turnover,
        requested_notional,
    })?;
    costs.slippage_bps = effective;
    let participation_rate = if turnover.is_zero() {
        Decimal::ZERO
    } else {
        checked_div(requested_notional, turnover, "participation rate")?
    };
    let provenance = CostProvenance {
        model_kind: dynamic.kind(),
        effective_slippage_bps: effective,
        proxy_inputs: CostProxyInputs {
            liquidity_bar_id: liquidity.id.clone(),
            bar_range_bps: checked_mul(range_fraction, Decimal::from(10_000), "bar range bps")?,
            quote_turnover: QuoteAmount::new(turnover)?,
            requested_notional: QuoteAmount::new(requested_notional)?,
            participation_rate,
        },
    };
    Ok((costs, Some(provenance)))
}

/// Return early when the caller has requested cancellation.
///
/// # Errors
/// [`LabError::Cancelled`] when `cancelled` reports true.
pub fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), LabError> {
    if cancelled() {
        Err(LabError::Cancelled(
            "model execution cancelled at deterministic checkpoint".into(),
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod held_target_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tests;
