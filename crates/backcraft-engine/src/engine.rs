//! Pure deterministic model execution and exact spot-account accounting.

pub mod accounting;
pub mod execution;
pub(crate) mod intrabar;
pub mod protection;

use crate::evidence::EvidenceEvaluator;
use crate::policy_engine::{CrossIntervalFeed, PolicyEvaluator};
use crate::strategy::{
    ExecutionContextSnapshot, MarketContextSnapshot, PositionAccountingSnapshot, PositionView,
    StrategyEvaluation,
};
use accounting::{
    Account, MarkedAccount, aggregate_identity_within_tolerance, checked_add, checked_div,
    checked_mul, checked_sub,
};
use backcraft_contracts::{
    AccountMark, AdmissionStatus, AssetQuantity, CandleObservation, CausalExecutionPolicy,
    CostFeatureInputs, CostPolicy, CostProvenance, CostProxyInputs, DatasetSnapshot,
    ENGINE_VERSION, EpisodeId, EpisodeRecord, EpisodeStatus, EventContext, EvidenceSnapshot,
    ExecutionPolicy, FillId, FillRecord, FillTiming, LabError, MAX_DATASET_ROWS, MAX_MODEL_EVENTS,
    MarkKind, ModelAdmission, ModelLedger, ModelStatus, ObservationId, OrderId, OrderRecord,
    OrderStatus, PriceKrw, QuoteAmount, ReasonCode, ResolvedPlan, RunId, Side, SignalId,
    SignalOutcome, SignalRecord, SignedAmount, SimulatedOrderType, StrategyBinding, TerminalPolicy,
    UtcRange, UtcTimestamp, Weight,
};
use execution::{
    ExecutionDecision, PlannedFill, bps_rate, market_price, plan_market_arrival,
    plan_market_request, plan_passive_arrival, plan_passive_buy_request, plan_passive_sell_arrival,
    plan_passive_sell_request, tick_for,
};
use protection::{ProtectionTriggerKind, ReentryCooldown, evaluate_bar_oco_protection};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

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
/// model. Returned fact vectors are bounded by [`MAX_MODEL_EVENTS`].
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
    evidence: Option<&EvidenceSnapshot>,
    run_id: &RunId,
    admission: &ModelAdmission,
    seq_start: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<ModelLedger, LabError> {
    run_model_with_cache(
        plan, datasets, evidence, run_id, admission, seq_start, cancelled, None,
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
    evidence: Option<&EvidenceSnapshot>,
    run_id: &RunId,
    admission: &ModelAdmission,
    seq_start: u64,
    cancelled: &dyn Fn() -> bool,
    bar_cache: Option<&crate::policy_engine::PreparedBarCache>,
) -> Result<ModelLedger, LabError> {
    run_model_inner(
        plan, datasets, evidence, run_id, admission, seq_start, cancelled, bar_cache, None,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the model runner shares frozen execution inputs"
)]
#[expect(
    clippy::too_many_lines,
    reason = "prepared bar owners remain in scope across warmup and both execution intervals"
)]
fn run_model_inner(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    evidence: Option<&EvidenceSnapshot>,
    run_id: &RunId,
    admission: &ModelAdmission,
    seq_start: u64,
    cancelled: &dyn Fn() -> bool,
    bar_cache: Option<&crate::policy_engine::PreparedBarCache>,
    split: Option<&mut SplitCapture>,
) -> Result<ModelLedger, LabError> {
    plan.spec.validate()?;
    if plan.spec.capital_mode == Some(backcraft_contracts::CapitalMode::SharedPortfolio) {
        return Err(LabError::InvalidConfig(
            "SHARED_PORTFOLIO plans execute through the portfolio runner, not per-model backtests"
                .into(),
        ));
    }
    validate_admission(plan, admission)?;
    let strategy = backcraft_contracts::strategy_binding(plan, admission)?;
    if admission.status != AdmissionStatus::Eligible {
        return Ok(blocked_ledger(admission, strategy, seq_start));
    }
    let participation_cap = match plan.spec.execution {
        ExecutionPolicy::NextBarOpen { participation_cap }
        | ExecutionPolicy::PassiveBuy {
            participation_cap, ..
        }
        | ExecutionPolicy::PassiveLimit {
            participation_cap, ..
        } => participation_cap,
    };
    validate_frozen_inputs(plan, datasets, evidence)?;
    let mut evaluator = PolicyEvaluator::compile(
        strategy.clone(),
        plan,
        admission.market.clone(),
        plan.spec.decision_interval,
    )?;
    // Prepared streams own resampled rows; whole-vector replay borrows frozen inputs.
    let prepared_rows;
    let (decision_bars, execution_bars) = match plan.spec.causal_execution {
        Some(CausalExecutionPolicy::DeclaredPolicyWarmup) => {
            let decision_warmup =
                u32::try_from(evaluator.decision_warmup_bars()).map_err(|_| {
                    LabError::ResourceLimit("policy warmup exceeds range arithmetic".into())
                })?;
            let decision_range = plan
                .spec
                .range
                .with_warmup(decision_warmup, plan.spec.decision_interval)?;
            let execution_range = plan
                .spec
                .range
                .with_warmup(1, plan.spec.execution_resolution)?;
            prepared_rows = (
                crate::policy_engine::prepare_interval_bars_cached(
                    datasets,
                    &admission.market,
                    plan.spec.decision_interval,
                    crate::policy_engine::SourceWindow::declared_warmup(
                        decision_range,
                        plan.spec.range.start(),
                    ),
                    bar_cache,
                )?,
                crate::policy_engine::prepare_interval_bars_cached(
                    datasets,
                    &admission.market,
                    plan.spec.execution_resolution,
                    execution_range,
                    bar_cache,
                )?,
            );
            (
                prepared_rows.0.iter().collect::<Vec<_>>(),
                prepared_rows.1.iter().collect::<Vec<_>>(),
            )
        }
        None => (
            observations_for_range(
                datasets,
                &admission.market,
                plan.spec.decision_interval,
                None,
            )?,
            observations_for_range(
                datasets,
                &admission.market,
                plan.spec.execution_resolution,
                None,
            )?,
        ),
    };
    let initial_bar = execution_bars
        .iter()
        .copied()
        .find(|bar| bar.candle.open_time_utc == plan.spec.range.start())
        .ok_or_else(|| LabError::DataGap("missing execution bar at evaluation start".into()))?;
    let evidence_evaluator = Some(EvidenceEvaluator::new(evidence, plan.spec.pit_policy)?);
    let mut state = EngineState::new(
        run_id.clone(),
        admission,
        strategy.clone(),
        plan.spec.initial_cash,
        seq_start,
    )?;
    state.push_mark(
        MarkKind::Initial,
        initial_bar.candle.open,
        initial_bar.id.clone(),
        Weight::new(Decimal::ZERO)?,
        plan.spec.range.start(),
    )?;

    let start_execution = execution_bars
        .iter()
        .position(|bar| bar.candle.open_time_utc == plan.spec.range.start())
        .ok_or_else(|| LabError::DataGap("missing execution start grid point".into()))?;
    if start_execution == 0 {
        return Err(LabError::InsufficientWarmup(
            "execution needs one prior completed liquidity bar".into(),
        ));
    }
    // Cross-interval source bars: one bounded causal stream per declared
    // source interval, fed incrementally (never a full reaggregation).
    let mut source_feed = CrossIntervalFeed::new_with_cache(
        &evaluator,
        datasets,
        &admission.market,
        plan.spec.range,
        bar_cache,
    )?;
    let mut decision_index = 0usize;
    while decision_bars
        .get(decision_index)
        .is_some_and(|bar| bar.candle.close_time_utc < plan.spec.range.start())
    {
        let cash = PositionView::cash()?;
        source_feed.feed_until(
            &mut evaluator,
            decision_bars[decision_index].candle.close_time_utc,
        )?;
        evaluator.observe(
            decision_bars[decision_index],
            cash,
            evidence_evaluator.as_ref(),
        )?;
        decision_index += 1;
    }

    let mut continuation = EngineContinuation {
        state,
        evaluator,
        evidence_evaluator,
        source_feed,
        pending: None,
        decision_index,
        execution_index: start_execution,
        cancellation_checked_at: None,
    };
    let context = EngineRunContext {
        plan,
        datasets,
        decision_bars,
        execution_bars,
        participation_cap,
        cancelled,
    };

    if let Some(split) = split {
        advance_execution_segment(&mut continuation, &context, Some(split.at))?;
        let split_checkpoint = capture_split(split.at, plan, continuation)?;
        split.checkpoint = Some(split_checkpoint.summary);
        continuation = split_checkpoint.continuation;
    }

    advance_execution_segment(&mut continuation, &context, None)?;
    finish_model(continuation, &context)
}

struct EngineRunContext<'a> {
    plan: &'a ResolvedPlan,
    /// Frozen inputs, read only to name the dataset that records a gap.
    datasets: &'a [DatasetSnapshot],
    decision_bars: Vec<&'a CandleObservation>,
    execution_bars: Vec<&'a CandleObservation>,
    participation_cap: Weight,
    cancelled: &'a dyn Fn() -> bool,
}

/// Complete in-memory state for one point in the canonical execution grid.
/// The source feed owns its bars and per-indicator next-bar cursors.
struct EngineContinuation {
    state: EngineState,
    evaluator: PolicyEvaluator,
    evidence_evaluator: Option<EvidenceEvaluator>,
    source_feed: CrossIntervalFeed,
    pending: Option<PendingExecution>,
    decision_index: usize,
    execution_index: usize,
    cancellation_checked_at: Option<usize>,
}

/// Public checkpoint summary paired with the private, complete continuation.
struct EngineSplitCheckpoint {
    summary: EngineCheckpoint,
    continuation: EngineContinuation,
}

#[allow(
    clippy::too_many_lines,
    reason = "one canonical execution-grid segment preserves ordered engine transitions"
)]
fn advance_execution_segment(
    continuation: &mut EngineContinuation,
    context: &EngineRunContext<'_>,
    stop_at: Option<UtcTimestamp>,
) -> Result<(), LabError> {
    let plan = context.plan;
    while let Some(execution_bar) = context
        .execution_bars
        .get(continuation.execution_index)
        .copied()
    {
        let execution_index = continuation.execution_index;
        if continuation.cancellation_checked_at != Some(execution_index) {
            check_cancelled(context.cancelled)?;
            continuation.cancellation_checked_at = Some(execution_index);
        }
        let now = execution_bar.candle.open_time_utc;
        if now >= plan.spec.range.end() {
            break;
        }
        if stop_at == Some(now) {
            return Ok(());
        }
        let liquidity_source = context.execution_bars[execution_index - 1];
        if liquidity_source.candle.close_time_utc > now {
            return Err(LabError::DataGap(
                "execution bar is not aligned with its prior liquidity source".into(),
            ));
        }
        if liquidity_source.candle.close_time_utc < now {
            // Never fill or decide across a missing execution bar; plan
            // admission blocks such windows before any compute.
            return Err(LabError::DataGap(format!(
                "execution bar is not aligned with its prior liquidity source: {}",
                crate::policy_engine::describe_missing_bars(
                    context.datasets,
                    &execution_bar.candle.market,
                    plan.spec.execution_resolution,
                    liquidity_source.candle.close_time_utc,
                    now,
                )
            )));
        }
        if continuation
            .pending
            .as_ref()
            .is_some_and(|order| order.order.expires_at < now)
        {
            let expired = continuation
                .pending
                .take()
                .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
            continuation.state.expire_pending(&expired, now)?;
        }
        if plan.spec.protection.is_some()
            && continuation.state.account.qty() > Decimal::ZERO
            && liquidity_source.candle.open_time_utc >= plan.spec.range.start()
        {
            let prior_liquidity = execution_index
                .checked_sub(2)
                .and_then(|index| context.execution_bars.get(index))
                .copied()
                .ok_or_else(|| {
                    LabError::InsufficientWarmup(
                        "protection execution needs a prior completed liquidity bar".into(),
                    )
                })?;
            continuation.state.process_protection_on_bar(
                &mut continuation.pending,
                liquidity_source,
                prior_liquidity,
                plan,
            )?;
        }
        if continuation
            .pending
            .as_ref()
            .is_some_and(|order| is_passive_order_type(order.order.order_type))
        {
            let passive_liquidity = execution_index
                .checked_sub(2)
                .and_then(|index| context.execution_bars.get(index))
                .copied()
                .ok_or_else(|| {
                    LabError::InsufficientWarmup(
                        "passive execution needs a prior completed liquidity bar".into(),
                    )
                })?;
            continuation.state.process_passive_close(
                &mut continuation.pending,
                liquidity_source,
                passive_liquidity,
                context.participation_cap,
                plan,
            )?;
        }
        continuation.state.push_mark(
            MarkKind::ExecutionClose,
            liquidity_source.candle.close,
            liquidity_source.id.clone(),
            continuation.state.last_target,
            now,
        )?;
        continuation.state.process_pending_at(
            &mut continuation.pending,
            execution_bar,
            liquidity_source,
            context.participation_cap,
            plan,
            false,
        )?;

        if let Some(decision_bar) = context
            .decision_bars
            .get(continuation.decision_index)
            .copied()
        {
            if decision_bar.candle.close_time_utc == now {
                continuation.source_feed.feed_until(
                    &mut continuation.evaluator,
                    decision_bar.candle.close_time_utc,
                )?;
                let marked = continuation
                    .state
                    .account
                    .value_at(decision_bar.candle.close)?;
                let position = continuation.state.position_view(
                    marked,
                    decision_bar,
                    continuation.pending.as_ref(),
                    plan,
                    now,
                )?;
                let mut evaluation = continuation
                    .evaluator
                    .observe(
                        decision_bar,
                        position,
                        continuation.evidence_evaluator.as_ref(),
                    )?
                    .ok_or_else(|| {
                        LabError::InsufficientWarmup(
                            "strategy warmup did not complete by evaluation start".into(),
                        )
                    })?;
                continuation
                    .state
                    .reentry_cooldown
                    .hold_entry(&mut evaluation, position.actual_weight);
                let expiry = continuation.evaluator.signal_expiry(
                    now,
                    plan.spec.decision_interval,
                    plan.spec.range.end(),
                )?;
                let signal_index = continuation.state.push_signal(
                    decision_bar,
                    &evaluation,
                    position.actual_weight,
                    expiry,
                )?;
                let target = evaluation.constrained_target_weight;
                if continuation
                    .pending
                    .as_ref()
                    .is_some_and(|order| order.target != target)
                {
                    let cancelled = continuation
                        .pending
                        .take()
                        .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
                    continuation
                        .state
                        .cancel_pending(&cancelled, now, ReasonCode::Cancelled)?;
                }
                if continuation.pending.is_none() && target != position.actual_weight {
                    let decision_at = decision_bar.candle.close_time_utc;
                    let tradable = plan.spec.rules_at(decision_at)?.tradable_at(decision_at);
                    let effective_at = add_millis(now, plan.spec.latency_ms)?;
                    let order_signal_expiry = continuation.evaluator.order_signal_expiry(
                        now,
                        effective_at,
                        plan.spec.decision_interval,
                        plan.spec.execution_resolution,
                        plan.spec.range.end(),
                    )?;
                    let order_expiry = passive_order_expiry(
                        &plan.spec.execution,
                        target > position.actual_weight,
                        &context.execution_bars,
                        execution_index,
                        effective_at,
                        order_signal_expiry,
                    );
                    if tradable {
                        let position_value = checked_mul(
                            continuation.state.account.qty(),
                            decision_bar.candle.close.get(),
                            "reference position",
                        )?;
                        let reference_equity = checked_add(
                            continuation.state.account.cash_free()?,
                            position_value,
                            "reference equity",
                        )?;
                        let target_value =
                            checked_mul(reference_equity, target.get(), "target value")?;
                        let requested_notional =
                            checked_sub(target_value, position_value, "target gap")?.abs();
                        continuation.pending = continuation.state.create_pending(
                            signal_index,
                            target,
                            decision_bar,
                            liquidity_source,
                            requested_notional,
                            effective_at,
                            order_expiry,
                            plan,
                        )?;
                    } else {
                        continuation.state.push_rejected_order(
                            signal_index,
                            decision_at,
                            effective_at,
                            order_expiry,
                            ReasonCode::RuleBlocked,
                            plan,
                        )?;
                        continuation.state.signals[signal_index].outcome =
                            SignalOutcome::RuleBlocked;
                    }
                } else if continuation.pending.is_some() {
                    continuation.state.signals[signal_index].outcome = SignalOutcome::OrderUnfilled;
                }
                continuation.state.last_target = target;
                continuation.decision_index += 1;
                continuation.state.process_pending_at(
                    &mut continuation.pending,
                    execution_bar,
                    liquidity_source,
                    context.participation_cap,
                    plan,
                    true,
                )?;
            } else if decision_bar.candle.close_time_utc < now {
                return Err(LabError::DataGap(
                    "decision close is not aligned to the execution grid".into(),
                ));
            }
        }
        continuation.execution_index += 1;
    }
    if stop_at.is_some() {
        return Err(LabError::DataGap(
            "continuous split execution open is missing".into(),
        ));
    }
    Ok(())
}

fn prior_bar_before<'a>(
    execution_bars: &[&'a CandleObservation],
    target: &CandleObservation,
    missing_reason: &str,
) -> Result<&'a CandleObservation, LabError> {
    let index = execution_bars
        .iter()
        .position(|bar| bar.id == target.id)
        .ok_or_else(|| LabError::Internal("terminal execution bar disappeared".into()))?;
    index
        .checked_sub(1)
        .and_then(|prior| execution_bars.get(prior))
        .copied()
        .ok_or_else(|| LabError::InsufficientWarmup(missing_reason.into()))
}

fn finish_model(
    continuation: EngineContinuation,
    context: &EngineRunContext<'_>,
) -> Result<ModelLedger, LabError> {
    let mut state = continuation.state;
    let mut pending = continuation.pending;
    let plan = context.plan;
    let terminal_bar = context
        .execution_bars
        .iter()
        .copied()
        .rev()
        .find(|bar| bar.candle.close_time_utc == plan.spec.range.end())
        .ok_or_else(|| LabError::DataGap("missing terminal execution mark".into()))?;
    if plan.spec.protection.is_some()
        && state.account.qty() > Decimal::ZERO
        && terminal_bar.candle.open_time_utc >= plan.spec.range.start()
    {
        let prior_liquidity = prior_bar_before(
            &context.execution_bars,
            terminal_bar,
            "terminal protection bar lacks prior liquidity source",
        )?;
        state.process_protection_on_bar(&mut pending, terminal_bar, prior_liquidity, plan)?;
    }
    if pending
        .as_ref()
        .is_some_and(|order| is_passive_order_type(order.order.order_type))
    {
        let passive_liquidity = prior_bar_before(
            &context.execution_bars,
            terminal_bar,
            "terminal passive bar lacks prior liquidity source",
        )?;
        state.process_passive_close(
            &mut pending,
            terminal_bar,
            passive_liquidity,
            context.participation_cap,
            plan,
        )?;
    }
    if pending
        .as_ref()
        .is_some_and(|order| order.order.expires_at < plan.spec.range.end())
    {
        let expired = pending
            .take()
            .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
        state.expire_pending(&expired, plan.spec.range.end())?;
    }
    state.push_mark(
        MarkKind::ExecutionClose,
        terminal_bar.candle.close,
        terminal_bar.id.clone(),
        state.last_target,
        plan.spec.range.end(),
    )?;
    if let Some(item) = pending.take() {
        state.expire_pending(&item, plan.spec.range.end())?;
    }

    if plan.spec.terminal_policy == TerminalPolicy::LiquidateScenario
        && state.account.qty() > Decimal::ZERO
    {
        state.execute_terminal_liquidation(terminal_bar, context.participation_cap, plan)?;
    }
    state.push_mark(
        MarkKind::Terminal,
        terminal_bar.candle.close,
        terminal_bar.id.clone(),
        state.last_target,
        terminal_bar.candle.close_time_utc,
    )?;
    state.finish_episode(
        terminal_bar.candle.close,
        terminal_bar.candle.close_time_utc,
    )?;
    let mut ledger = state.into_ledger();
    if matches!(plan.spec.schema_version.as_str(), "1.0" | "2.0") {
        // Historical model-ledger serialization is pinned by replay. Paper uses
        // EngineState directly and v3 retains the new observational fields.
        for signal in &mut ledger.signals {
            signal.actual_weight_at_decision = None;
            signal.decision_trace = None;
            if let Some(trace) = signal
                .policy_trace
                .as_mut()
                .and_then(|trace| trace.condition_trace.as_mut())
            {
                for condition in trace {
                    condition.evidence = None;
                }
            }
        }
    }
    Ok(ledger)
}

/// Public summary captured before the second segment's first execution open.
///
/// The complete in-memory continuation remains private to the engine; this
/// summary is not a durable restart checkpoint.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct EngineCheckpoint {
    pub at: UtcTimestamp,
    pub plan_id: backcraft_contracts::PlanId,
    pub model_id: backcraft_contracts::ModelId,
    pub account: backcraft_contracts::AccountState,
    pub pending_order: Option<OrderRecord>,
    pub policy_state: serde_json::Value,
    pub last_sequence: u64,
}

struct SplitCapture {
    at: UtcTimestamp,
    checkpoint: Option<EngineCheckpoint>,
}

/// Replay an eligible independent model across two execution-grid intervals.
///
/// The first interval stops before the split open. A private owned continuation
/// then advances the second interval with the same evaluator, pending order,
/// ledger prefix and source cursors. Terminal handling runs once after it ends.
/// The returned [`EngineCheckpoint`] is a summary; it is not durable restart state.
///
/// # Errors
/// Rejects blocked models, off-grid/out-of-range splits, and ordinary replay errors.
#[allow(
    clippy::too_many_arguments,
    reason = "same frozen inputs as run_model plus one execution boundary"
)]
pub fn run_model_split_continuous(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    evidence: Option<&EvidenceSnapshot>,
    run_id: &RunId,
    admission: &ModelAdmission,
    seq_start: u64,
    split_at: UtcTimestamp,
    cancelled: &dyn Fn() -> bool,
) -> Result<(EngineCheckpoint, ModelLedger), LabError> {
    run_model_split_with_cache(
        plan, datasets, evidence, run_id, admission, seq_start, split_at, cancelled, None,
    )
}

/// Check that a continuous split lies before the range end, under independent capital, on the execution grid.
///
/// # Errors
/// [`LabError::InvalidConfig`] when it does not.
pub fn validate_split(plan: &ResolvedPlan, split_at: UtcTimestamp) -> Result<(), LabError> {
    if split_at >= plan.spec.range.end() {
        return Err(LabError::InvalidConfig(
            "continuous split must be inside the evaluation range".into(),
        ));
    }
    if plan.spec.capital_mode == Some(backcraft_contracts::CapitalMode::SharedPortfolio) {
        return Err(LabError::InvalidConfig(
            "continuous model splits require independent capital".into(),
        ));
    }
    UtcRange::new(plan.spec.range.start(), split_at)?.aligned(plan.spec.execution_resolution)
}

/// Run one model on both sides of a split point, sharing prepared bars.
///
/// # Errors
/// [`LabError::InvalidConfig`] or [`LabError::DataGap`], and any error of the model run.
#[expect(
    clippy::too_many_arguments,
    reason = "same inputs as the cached model runner plus the split boundary"
)]
pub fn run_model_split_with_cache(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    evidence: Option<&EvidenceSnapshot>,
    run_id: &RunId,
    admission: &ModelAdmission,
    seq_start: u64,
    split_at: UtcTimestamp,
    cancelled: &dyn Fn() -> bool,
    bar_cache: Option<&crate::policy_engine::PreparedBarCache>,
) -> Result<(EngineCheckpoint, ModelLedger), LabError> {
    validate_split(plan, split_at)?;
    if admission.status != AdmissionStatus::Eligible {
        return Err(LabError::InvalidConfig(
            "continuous split requires an eligible model".into(),
        ));
    }
    let mut split = SplitCapture {
        at: split_at,
        checkpoint: None,
    };
    let ledger = run_model_inner(
        plan,
        datasets,
        evidence,
        run_id,
        admission,
        seq_start,
        cancelled,
        bar_cache,
        Some(&mut split),
    )?;
    let checkpoint = split
        .checkpoint
        .ok_or_else(|| LabError::DataGap("continuous split execution open is missing".into()))?;
    Ok((checkpoint, ledger))
}

fn capture_split(
    now: UtcTimestamp,
    plan: &ResolvedPlan,
    mut continuation: EngineContinuation,
) -> Result<EngineSplitCheckpoint, LabError> {
    // Keep the emitted ledger prefix in place. Pending orders still refer to
    // signals in that prefix by index and later facts keep its sequence.
    let encoded = serde_json::to_vec(&(
        &continuation.state.account,
        &continuation.state.active_episode,
        continuation.state.last_target,
        continuation.state.seq,
        continuation.state.record_count,
        &continuation.pending,
    ))?;
    (
        continuation.state.account,
        continuation.state.active_episode,
        continuation.state.last_target,
        continuation.state.seq,
        continuation.state.record_count,
        continuation.pending,
    ) = serde_json::from_slice(&encoded)?;
    continuation.state.account.validate()?;
    let policy_state = serde_json::to_value(&continuation.evaluator)?;
    continuation.evaluator = PolicyEvaluator::deserialize(&policy_state)?;
    let summary = EngineCheckpoint {
        at: now,
        plan_id: plan.id.clone(),
        model_id: continuation.state.model_id.clone(),
        account: continuation.state.account.state()?,
        pending_order: continuation
            .pending
            .as_ref()
            .map(|pending| pending.order.clone()),
        policy_state,
        last_sequence: continuation.state.seq,
    };
    Ok(EngineSplitCheckpoint {
        summary,
        continuation,
    })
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
    PassiveClose,
    ProtectionExit,
    TerminalClose,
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
            decision_trace: evaluation.decision_trace.clone(),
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
            evidence_effect: evaluation.evidence_effect.clone(),
            outcome: if no_action {
                SignalOutcome::NoAction
            } else {
                SignalOutcome::OrderUnfilled
            },
        });
        Ok(self.signals.len() - 1)
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_order_request(
        &self,
        is_terminal_liquidation: bool,
        execution: &ExecutionPolicy,
        intended_side: Option<Side>,
        target: Weight,
        decision_close: PriceKrw,
        costs: &CostPolicy,
        rules: &backcraft_contracts::MarketRuleSnapshot,
    ) -> Result<(ExecutionDecision, SimulatedOrderType, &'static str), LabError> {
        match (is_terminal_liquidation, execution, intended_side) {
            (false, ExecutionPolicy::PassiveBuy { offset_bps, .. }, Some(Side::Buy)) => Ok((
                plan_passive_buy_request(
                    &self.account,
                    target,
                    decision_close,
                    *offset_bps,
                    costs.maker_fee_bps,
                    rules,
                )?,
                SimulatedOrderType::PassiveBuyLimit,
                PASSIVE_POLICY_VERSION,
            )),
            (false, ExecutionPolicy::PassiveLimit { buy_offset_bps, .. }, Some(Side::Buy)) => Ok((
                plan_passive_buy_request(
                    &self.account,
                    target,
                    decision_close,
                    *buy_offset_bps,
                    costs.maker_fee_bps,
                    rules,
                )?,
                SimulatedOrderType::PassiveBuyLimit,
                PASSIVE_LIMIT_POLICY_VERSION,
            )),
            (
                false,
                ExecutionPolicy::PassiveLimit {
                    sell_offset_bps, ..
                },
                Some(Side::Sell),
            ) => Ok((
                plan_passive_sell_request(
                    &self.account,
                    target,
                    decision_close,
                    *sell_offset_bps,
                    costs.maker_fee_bps,
                    rules,
                )?,
                SimulatedOrderType::PassiveSellLimit,
                PASSIVE_LIMIT_POLICY_VERSION,
            )),
            _ => Ok((
                plan_market_request(&self.account, target, decision_close, costs, rules)?,
                SimulatedOrderType::Market,
                EXECUTION_POLICY_VERSION,
            )),
        }
    }

    /// Plan an order for the latest signal and reserve its cash.
    ///
    /// # Errors
    /// Propagates execution-planning, cash-reservation, capacity and accounting failures.
    #[expect(
        clippy::too_many_arguments,
        reason = "one ordered request-planning phase needs signal, liquidity, sizing and timing inputs"
    )]
    pub fn create_pending(
        &mut self,
        signal_index: usize,
        target: Weight,
        decision_bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        requested_notional: Decimal,
        effective_at: UtcTimestamp,
        expires_at: UtcTimestamp,
        plan: &ResolvedPlan,
    ) -> Result<Option<PendingExecution>, LabError> {
        let decision_at = decision_bar.candle.close_time_utc;
        let (costs, provenance) =
            effective_costs(plan, decision_at, liquidity_source, requested_notional)?;
        let rules = plan.spec.rules_at(decision_at)?;
        let is_terminal_liquidation = self.signals[signal_index]
            .reasons
            .contains(&ReasonCode::ArtificialTerminalExit);
        let intended_side = self.signals[signal_index].intended_side;
        let (mut decision, order_type, policy_version) = self.plan_order_request(
            is_terminal_liquidation,
            &plan.spec.execution,
            intended_side,
            target,
            decision_bar.candle.close,
            &costs,
            rules,
        )?;
        let is_passive = is_passive_order_type(order_type);
        if let Some(fill) = decision.fill.as_mut() {
            fill.cost_provenance = provenance;
        }
        let Some(request) = decision.fill else {
            if decision.target_met {
                // The held position already meets the target within the
                // market's quantity resolution: nothing to order, nothing
                // rejected.
                self.signals[signal_index].outcome = SignalOutcome::NoAction;
                return Ok(None);
            }
            if decision.reason == ReasonCode::CapitalBlocked {
                // No cash for even the minimum order: nothing was ordered, so
                // no order is recorded or rejected.
                let signal = &mut self.signals[signal_index];
                signal.outcome = SignalOutcome::CapitalBlocked;
                signal.reasons.push(ReasonCode::CapitalBlocked);
                return Ok(None);
            }
            self.push_rejected_order(
                signal_index,
                decision_bar.candle.close_time_utc,
                effective_at,
                expires_at,
                decision.reason,
                plan,
            )?;
            self.signals[signal_index].outcome = SignalOutcome::RuleBlocked;
            return Ok(None);
        };
        if request.side == Side::Buy {
            self.account.reserve(request.reserved_cash)?;
        }
        self.ensure_capacity(1)?;
        let context = self.next_context(decision_bar.candle.close_time_utc)?;
        let order = OrderRecord {
            order_id: OrderId::from_seed(&format!(
                "model:{}:order:event:{}",
                self.model_id, context.event_seq
            )),
            context,
            parent_signal_id: self.signals[signal_index].signal_id.clone(),
            episode_id: self
                .active_episode
                .as_ref()
                .map(|episode| episode.id.clone()),
            side: request.side,
            order_type,
            requested_price: is_passive.then_some(request.price),
            requested_qty: request.qty,
            created_at: decision_bar.candle.close_time_utc,
            effective_at,
            expires_at,
            rule_snapshot_id: rules.id.clone(),
            policy_version: policy_version.into(),
            reserved_cash: request.reserved_cash,
            cumulative_filled_qty: AssetQuantity::new(Decimal::ZERO)?,
            status: OrderStatus::Created,
            reason: self.signals[signal_index]
                .reasons
                .iter()
                .copied()
                .find(|reason| *reason != ReasonCode::NoAction)
                .unwrap_or(ReasonCode::HoldState),
            order_origin: "SIMULATED".into(),
        };
        self.order_events.push(order.clone());
        Ok(Some(PendingExecution {
            signal_index,
            target,
            request,
            order,
            decision_reference: decision_bar.candle.close,
        }))
    }

    /// Fill or reject a pending order at an execution bar.
    ///
    /// # Errors
    /// Propagates execution, accounting and capacity failures; [`LabError::Internal`] on a broken pending-order invariant.
    #[allow(clippy::too_many_arguments)]
    pub fn process_pending_at(
        &mut self,
        pending: &mut Option<PendingExecution>,
        execution_bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        participation_cap: Weight,
        plan: &ResolvedPlan,
        allow_created_now: bool,
    ) -> Result<(), LabError> {
        let Some(order) = pending.as_ref() else {
            return Ok(());
        };
        if is_passive_order_type(order.order.order_type) {
            return Ok(());
        }
        let now = execution_bar.candle.open_time_utc;
        if now >= order.order.expires_at {
            let order = pending
                .take()
                .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
            return self.expire_pending(&order, now);
        }
        if now < order.order.effective_at || (!allow_created_now && order.order.created_at == now) {
            return Ok(());
        }
        let order = pending
            .take()
            .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
        if order.request.side == Side::Buy {
            self.account.release(order.request.reserved_cash)?;
        }
        let rules = plan.spec.rules_at(now)?;
        let decision = if rules.tradable_at(now) {
            let (arrival_costs, arrival_provenance) =
                effective_costs(plan, now, liquidity_source, order.request.notional.get())?;
            let mut arrival = plan_market_arrival(
                &self.account,
                &order.request,
                execution_bar.candle.open,
                &arrival_costs,
                rules,
                liquidity_source.candle.volume,
                participation_cap,
            )?;
            if let Some(fill) = arrival.fill.as_mut() {
                fill.cost_provenance = arrival_provenance;
            }
            arrival
        } else {
            ExecutionDecision {
                fill: None,
                reason: ReasonCode::RuleBlocked,
                target_met: false,
            }
        };
        self.record_execution(
            &order,
            decision,
            execution_bar,
            liquidity_source,
            ExecutionMoment::MarketOpen,
        )
    }

    /// Settle a resting passive order against one closed execution bar.
    ///
    /// # Errors
    /// Propagates execution, accounting and capacity failures; [`LabError::Internal`] on a broken pending-order invariant.
    pub fn process_passive_close(
        &mut self,
        pending: &mut Option<PendingExecution>,
        completed_bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        participation_cap: Weight,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        let Some(order) = pending.as_ref() else {
            return Ok(());
        };
        if !is_passive_order_type(order.order.order_type)
            || completed_bar.candle.open_time_utc < order.order.effective_at
        {
            return Ok(());
        }
        if completed_bar.candle.close_time_utc > order.order.expires_at {
            let expires_at = order.order.expires_at;
            let expired = pending
                .take()
                .ok_or_else(|| LabError::Internal("pending passive order disappeared".into()))?;
            return self.expire_pending(&expired, expires_at);
        }
        let rules = plan.spec.rules_at(completed_bar.candle.close_time_utc)?;
        if !rules.tradable_at(completed_bar.candle.close_time_utc) {
            // A suspended or maintained market leaves the passive order pending;
            // the bounded TTL still expires it deterministically.
            return Ok(());
        }
        let order = pending
            .take()
            .ok_or_else(|| LabError::Internal("pending passive order disappeared".into()))?;
        if order.request.side == Side::Buy {
            self.account.release(order.request.reserved_cash)?;
        }
        let (penetration_ticks, fill_fraction) = match &plan.spec.execution {
            ExecutionPolicy::PassiveBuy {
                penetration_ticks,
                fill_fraction,
                ..
            }
            | ExecutionPolicy::PassiveLimit {
                penetration_ticks,
                fill_fraction,
                ..
            } => (*penetration_ticks, *fill_fraction),
            ExecutionPolicy::NextBarOpen { .. } => {
                return Err(LabError::Internal(
                    "passive execution policy disappeared".into(),
                ));
            }
        };
        let decision = match order.order.order_type {
            SimulatedOrderType::PassiveBuyLimit => plan_passive_arrival(
                &order.request,
                completed_bar.candle.open,
                completed_bar.candle.low,
                liquidity_source.candle.volume,
                participation_cap,
                fill_fraction,
                penetration_ticks,
                rules,
            )?,
            SimulatedOrderType::PassiveSellLimit => plan_passive_sell_arrival(
                &self.account,
                &order.request,
                completed_bar.candle.open,
                completed_bar.candle.high,
                liquidity_source.candle.volume,
                participation_cap,
                fill_fraction,
                penetration_ticks,
                rules,
            )?,
            SimulatedOrderType::Market => {
                return Err(LabError::Internal(
                    "market order reached passive close handler".into(),
                ));
            }
        };
        self.record_execution(
            &order,
            decision,
            completed_bar,
            liquidity_source,
            ExecutionMoment::PassiveClose,
        )
    }

    #[allow(
        clippy::too_many_lines,
        reason = "OCO protection evaluation, pending cancellation, and ledger emission form one atomic phase"
    )]
    pub(crate) fn process_protection_on_bar(
        &mut self,
        pending: &mut Option<PendingExecution>,
        completed_bar: &CandleObservation,
        prior_liquidity: &CandleObservation,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        let Some(policy) = &plan.spec.protection else {
            return Ok(());
        };
        if self.account.qty() <= Decimal::ZERO
            || completed_bar.candle.open_time_utc < plan.spec.range.start()
        {
            return Ok(());
        }
        let execution_at = completed_bar.candle.close_time_utc;
        let rules = plan.spec.rules_at(execution_at)?;
        let qty = self.account.qty();
        let account_state = self.account.state()?;
        let avg_entry = PriceKrw::new(checked_div(
            account_state.price_basis.get(),
            qty,
            "protection avg entry price",
        )?)?;
        let prior_peak = self
            .active_episode
            .as_ref()
            .and_then(|episode| episode.running_peak_price)
            .unwrap_or(avg_entry)
            .max(avg_entry);

        let outcome = evaluate_bar_oco_protection(
            policy,
            avg_entry,
            prior_peak,
            completed_bar.candle.open,
            completed_bar.candle.high,
            completed_bar.candle.low,
            completed_bar.candle.close,
            rules,
        )?;
        let Some(breach) = outcome.breach else {
            if let Some(episode) = self.active_episode.as_mut() {
                episode.running_peak_price = Some(outcome.updated_peak);
            }
            return Ok(());
        };
        if !rules.tradable_at(execution_at) {
            if let Some(episode) = self.active_episode.as_mut() {
                episode.running_peak_price = Some(outcome.updated_peak);
            }
            return Ok(());
        }
        if let Some(cancelled) = pending.take() {
            self.cancel_pending(&cancelled, execution_at, ReasonCode::Cancelled)?;
        }

        let estimated_notional = checked_mul(
            qty,
            breach.execution_reference.get(),
            "protection estimated notional",
        )?;
        let (costs, provenance) =
            effective_costs(plan, execution_at, prior_liquidity, estimated_notional)?;
        let (fill_price, price_cost_attribution) =
            market_price(breach.execution_reference, Side::Sell, &costs, rules)?;
        let notional = checked_mul(qty, fill_price.get(), "protection exit notional")?;
        let fee_rate = bps_rate(costs.sell_fee_bps)?;
        let fee = checked_mul(notional, fee_rate, "protection exit fee")?;
        let fill = PlannedFill {
            side: Side::Sell,
            price: fill_price,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps: costs.sell_fee_bps,
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            price_cost_attribution,
            reason: ReasonCode::MarketFilled,
            cost_provenance: provenance,
        };

        if breach.kind == ProtectionTriggerKind::HardStopLoss {
            self.reentry_cooldown = ReentryCooldown::after_hard_stop(policy.reentry_cooldown_bars);
        }
        let zero = Weight::new(Decimal::ZERO)?;
        let trigger_reason = breach.kind.reason_code();
        let signal_index = self.push_protection_signal(completed_bar, zero, trigger_reason)?;
        self.ensure_capacity(1)?;
        let order_context = self.next_context(execution_at)?;
        let order = OrderRecord {
            order_id: OrderId::from_seed(&format!(
                "model:{}:order:event:{}",
                self.model_id, order_context.event_seq
            )),
            context: order_context,
            parent_signal_id: self.signals[signal_index].signal_id.clone(),
            episode_id: self
                .active_episode
                .as_ref()
                .map(|episode| episode.id.clone()),
            side: Side::Sell,
            order_type: SimulatedOrderType::Market,
            requested_price: Some(breach.trigger_price),
            requested_qty: fill.qty,
            created_at: execution_at,
            effective_at: execution_at,
            expires_at: execution_at,
            rule_snapshot_id: rules.id.clone(),
            policy_version: PROTECTION_POLICY_VERSION.into(),
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            cumulative_filled_qty: AssetQuantity::new(Decimal::ZERO)?,
            status: OrderStatus::Created,
            reason: trigger_reason,
            order_origin: "SIMULATED".into(),
        };
        self.order_events.push(order.clone());
        let protection_pending = PendingExecution {
            signal_index,
            target: zero,
            request: fill.clone(),
            order,
            decision_reference: completed_bar.candle.close,
        };
        let decision = ExecutionDecision {
            fill: Some(fill),
            reason: ReasonCode::MarketFilled,
            target_met: false,
        };
        self.last_target = zero;
        self.record_execution(
            &protection_pending,
            decision,
            completed_bar,
            prior_liquidity,
            ExecutionMoment::ProtectionExit,
        )
    }

    fn push_protection_signal(
        &mut self,
        bar: &CandleObservation,
        zero: Weight,
        reason: ReasonCode,
    ) -> Result<usize, LabError> {
        self.ensure_capacity(1)?;
        let (indicators, mut policy_trace) = self
            .signals
            .last()
            .map(|signal| (signal.indicators.clone(), signal.policy_trace.clone()))
            .ok_or_else(|| {
                LabError::AccountingInvariant(
                    "protection exit has no prior strategy decision".into(),
                )
            })?;
        if let Some(trace) = policy_trace.as_mut() {
            trace.state_before = trace.state_after.clone();
            trace.matched_rule_id = None;
            trace.condition_trace = None;
        }
        let context = self.next_context(bar.candle.close_time_utc)?;
        self.signals.push(SignalRecord {
            signal_id: SignalId::from_seed(&format!(
                "model:{}:protection-signal:bar:{}",
                self.model_id, bar.id
            )),
            context,
            strategy: self.strategy.kind(),
            strategy_version: STRATEGY_VERSION.into(),
            policy_ref: self.strategy.policy_ref().cloned(),
            policy_trace,
            decision_trace: None,
            actual_weight_at_decision: None,
            source_bar_ids: vec![bar.id.clone()],
            signal_time: bar.candle.close_time_utc,
            decision_available_at: bar.candle.close_time_utc,
            valid_until: bar.candle.close_time_utc,
            state_before: backcraft_contracts::PositionState::Long,
            state_after: backcraft_contracts::PositionState::Cash,
            raw_target_weight: zero,
            constrained_target_weight: zero,
            intended_side: Some(Side::Sell),
            reasons: vec![reason],
            indicators,
            evidence_effect: None,
            outcome: SignalOutcome::OrderUnfilled,
        });
        Ok(self.signals.len() - 1)
    }

    /// Cancel a pending order and release its reserved cash.
    ///
    /// # Errors
    /// Propagates cash-release, projection and capacity failures.
    pub fn cancel_pending(
        &mut self,
        pending: &PendingExecution,
        at: UtcTimestamp,
        reason: ReasonCode,
    ) -> Result<(), LabError> {
        if pending.request.side == Side::Buy {
            self.account.release(pending.request.reserved_cash)?;
        }
        let projection = self.transition_order(
            &pending.order,
            at,
            OrderStatus::Cancelled,
            AssetQuantity::new(Decimal::ZERO)?,
            reason,
            None,
        )?;
        self.push_order_projection(projection)?;
        if let Some(signal) = self
            .signals
            .get_mut(pending.signal_index)
            .filter(|signal| signal.signal_id == pending.order.parent_signal_id)
        {
            signal.outcome = SignalOutcome::OrderUnfilled;
            signal.reasons.push(reason);
        }
        Ok(())
    }

    /// Expire a pending order and release its reserved cash.
    ///
    /// # Errors
    /// Propagates cash-release, projection and capacity failures.
    pub fn expire_pending(
        &mut self,
        pending: &PendingExecution,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        if pending.request.side == Side::Buy {
            self.account.release(pending.request.reserved_cash)?;
        }
        let projection = self.transition_order(
            &pending.order,
            at.min(pending.order.expires_at),
            OrderStatus::Expired,
            AssetQuantity::new(Decimal::ZERO)?,
            ReasonCode::SignalExpired,
            None,
        )?;
        self.push_order_projection(projection)?;
        if let Some(signal) = self
            .signals
            .get_mut(pending.signal_index)
            .filter(|signal| signal.signal_id == pending.order.parent_signal_id)
        {
            signal.outcome = SignalOutcome::SignalExpired;
            signal.reasons.push(ReasonCode::SignalExpired);
        }
        Ok(())
    }

    fn execute_terminal_liquidation(
        &mut self,
        bar: &CandleObservation,
        participation_cap: Weight,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        if plan.spec.latency_ms != 0 {
            return Err(LabError::InvalidConfig(
                backcraft_contracts::TERMINAL_LIQUIDATION_LATENCY_MESSAGE.into(),
            ));
        }
        let zero = Weight::new(Decimal::ZERO)?;
        let signal_index = self.push_terminal_signal(bar, zero)?;
        let expiry = add_millis(bar.candle.close_time_utc, 1)?;
        let pending = self
            .create_pending(
                signal_index,
                zero,
                bar,
                bar,
                Decimal::ZERO,
                bar.candle.close_time_utc,
                expiry,
                plan,
            )?
            .ok_or_else(|| {
                LabError::AccountingInvariant("terminal liquidation request was rejected".into())
            })?;
        if pending.request.side == Side::Buy {
            return Err(LabError::AccountingInvariant(
                "terminal liquidation produced a buy request".into(),
            ));
        }
        let terminal_at = bar.candle.close_time_utc;
        let (terminal_costs, provenance) =
            effective_costs(plan, terminal_at, bar, pending.request.notional.get())?;
        let rules = plan.spec.rules_at(terminal_at)?;
        let mut decision = plan_market_arrival(
            &self.account,
            &pending.request,
            bar.candle.close,
            &terminal_costs,
            rules,
            bar.candle.volume,
            participation_cap,
        )?;
        if let Some(fill) = decision.fill.as_mut() {
            fill.cost_provenance = provenance;
        }
        self.last_target = zero;
        self.record_execution(&pending, decision, bar, bar, ExecutionMoment::TerminalClose)
    }

    fn push_terminal_signal(
        &mut self,
        bar: &CandleObservation,
        zero: Weight,
    ) -> Result<usize, LabError> {
        self.ensure_capacity(1)?;
        let (indicators, policy_trace) = self
            .signals
            .last()
            .map(|signal| (signal.indicators.clone(), signal.policy_trace.clone()))
            .ok_or_else(|| {
                LabError::AccountingInvariant(
                    "terminal liquidation has no strategy decision".into(),
                )
            })?;
        let context = self.next_context(bar.candle.close_time_utc)?;
        self.signals.push(SignalRecord {
            signal_id: SignalId::from_seed(&format!(
                "model:{}:terminal-signal:bar:{}",
                self.model_id, bar.id
            )),
            context,
            strategy: self.strategy.kind(),
            strategy_version: STRATEGY_VERSION.into(),
            policy_ref: self.strategy.policy_ref().cloned(),
            policy_trace,
            decision_trace: None,
            actual_weight_at_decision: None,
            source_bar_ids: vec![bar.id.clone()],
            signal_time: bar.candle.close_time_utc,
            decision_available_at: bar.candle.close_time_utc,
            valid_until: bar.candle.close_time_utc,
            state_before: backcraft_contracts::PositionState::Long,
            state_after: backcraft_contracts::PositionState::Cash,
            raw_target_weight: zero,
            constrained_target_weight: zero,
            intended_side: Some(Side::Sell),
            reasons: vec![ReasonCode::ArtificialTerminalExit],
            indicators,
            evidence_effect: None,
            outcome: SignalOutcome::OrderUnfilled,
        });
        Ok(self.signals.len() - 1)
    }

    #[allow(
        clippy::too_many_lines,
        reason = "fill, accounting mark, episode, and terminal order transition are one atomic phase"
    )]
    fn record_execution(
        &mut self,
        pending: &PendingExecution,
        decision: ExecutionDecision,
        bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        moment: ExecutionMoment,
    ) -> Result<(), LabError> {
        let execution_at = match moment {
            ExecutionMoment::MarketOpen => bar.candle.open_time_utc,
            ExecutionMoment::PassiveClose
            | ExecutionMoment::ProtectionExit
            | ExecutionMoment::TerminalClose => bar.candle.close_time_utc,
        };
        let artificial_terminal_exit = moment == ExecutionMoment::TerminalClose;
        let Some(fill) = decision.fill else {
            let status = if moment == ExecutionMoment::PassiveClose {
                OrderStatus::Expired
            } else if decision.reason == ReasonCode::VolumeCap {
                OrderStatus::Cancelled
            } else {
                OrderStatus::Rejected
            };
            let projection = self.transition_order(
                &pending.order,
                execution_at,
                status,
                AssetQuantity::new(Decimal::ZERO)?,
                decision.reason,
                None,
            )?;
            self.push_order_projection(projection)?;
            if let Some(signal) = self
                .signals
                .get_mut(pending.signal_index)
                .filter(|signal| signal.signal_id == pending.order.parent_signal_id)
            {
                signal.outcome = match decision.reason {
                    ReasonCode::CapitalBlocked => SignalOutcome::CapitalBlocked,
                    ReasonCode::RuleBlocked | ReasonCode::QuantityRoundedToZero => {
                        SignalOutcome::RuleBlocked
                    }
                    _ => SignalOutcome::OrderUnfilled,
                };
                signal.reasons.push(decision.reason);
            }
            return Ok(());
        };
        if fill.side == Side::Buy {
            self.account.reserve(fill.reserved_cash)?;
        }
        let episode_id = self.ensure_episode(&fill, bar, execution_at)?;
        let partial = fill.qty < pending.order.requested_qty;
        let transition = self.transition_order(
            &pending.order,
            execution_at,
            if partial {
                OrderStatus::PartiallyFilled
            } else {
                OrderStatus::Filled
            },
            fill.qty,
            fill.reason,
            Some(episode_id.clone()),
        )?;
        let fill_context = self.next_context(execution_at)?;
        let accounting_mark_seq = self.seq;
        let fill_id = FillId::from_seed(&format!(
            "model:{}:fill:event:{}",
            self.model_id, fill_context.event_seq
        ));
        let before_qty = self.account.qty();
        let applied = self.account.apply_fill(
            fill.side,
            fill.price,
            fill.qty,
            fill.fee,
            fill.reserved_cash,
        )?;
        let remaining_reservation = if partial && fill.side == Side::Buy {
            QuoteAmount::new(checked_sub(
                pending.order.reserved_cash.get(),
                fill.reserved_cash.get(),
                "partial-fill remaining reservation",
            )?)?
        } else {
            QuoteAmount::new(Decimal::ZERO)?
        };
        if !remaining_reservation.get().is_zero() {
            self.account.reserve(remaining_reservation)?;
        }
        self.fills.push(FillRecord {
            context: fill_context,
            fill_id: fill_id.clone(),
            order_id: pending.order.order_id.clone(),
            episode_id: episode_id.clone(),
            side: fill.side,
            price: fill.price,
            qty: fill.qty,
            notional: fill.notional,
            fee: fill.fee,
            fee_bps: fill.fee_bps,
            fee_currency: "KRW".into(),
            timing: if matches!(
                moment,
                ExecutionMoment::PassiveClose | ExecutionMoment::ProtectionExit
            ) {
                FillTiming::Interval {
                    start: bar.candle.open_time_utc,
                    end: bar.candle.close_time_utc,
                    accounting_at: execution_at,
                }
            } else {
                FillTiming::Exact { at: execution_at }
            },
            source_bar_id: bar.id.clone(),
            decision_reference: pending.decision_reference,
            bar_open_proxy: bar.candle.open,
            liquidity_source_bar_id: liquidity_source.id.clone(),
            liquidity_source_close_time: liquidity_source.candle.close_time_utc,
            arrival_mid: None,
            arrival_mid_null_reason: "DATA_NOT_CAPTURED".into(),
            adverse_slippage_bps: backcraft_contracts::SignedAmount::new(slippage_bps(
                fill.side,
                fill.price.get(),
                pending.decision_reference.get(),
            )?)?,
            price_cost_attribution: backcraft_contracts::SignedAmount::new(
                fill.price_cost_attribution,
            )?,
            liquidity_role_assumption: match moment {
                ExecutionMoment::PassiveClose => "MAKER_SCENARIO_STRICT_PENETRATION".into(),
                ExecutionMoment::ProtectionExit => "TAKER_SCENARIO_OCO_PROTECTION".into(),
                ExecutionMoment::MarketOpen | ExecutionMoment::TerminalClose => {
                    "TAKER_SCENARIO_PRIOR_COMPLETED_VOLUME".into()
                }
            },
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            model_version: ENGINE_VERSION.into(),
            artificial_terminal_exit,
            cost_provenance: fill.cost_provenance.clone(),
            accounting_mark_seq,
        });
        self.update_episode(
            &fill,
            fill_id,
            pending.order.order_id.clone(),
            applied.removed_basis,
            applied.realized_price_pnl,
            before_qty,
            if artificial_terminal_exit {
                ReasonCode::ArtificialTerminalExit
            } else {
                ReasonCode::MarketFilled
            },
            execution_at,
        )?;
        self.push_mark(
            MarkKind::AfterFill,
            fill.price,
            bar.id.clone(),
            if artificial_terminal_exit {
                Weight::new(Decimal::ZERO)?
            } else {
                self.last_target
            },
            execution_at,
        )?;
        if partial {
            if !remaining_reservation.get().is_zero() {
                self.account.release(remaining_reservation)?;
            }
            let cancelled = self.transition_order(
                &transition,
                execution_at,
                OrderStatus::Cancelled,
                fill.qty,
                ReasonCode::Cancelled,
                Some(episode_id),
            )?;
            self.push_order_projection(cancelled)?;
        } else {
            self.push_order_projection(transition)?;
        }
        if let Some(signal) = self
            .signals
            .get_mut(pending.signal_index)
            .filter(|signal| signal.signal_id == pending.order.parent_signal_id)
        {
            signal.outcome = SignalOutcome::Executed;
        }
        Ok(())
    }

    /// Record an order the engine rejected before execution.
    ///
    /// # Errors
    /// [`LabError::AccountingInvariant`] on an inconsistent rejection, and capacity failures.
    pub fn push_rejected_order(
        &mut self,
        signal_index: usize,
        created_at: UtcTimestamp,
        effective_at: UtcTimestamp,
        expires_at: UtcTimestamp,
        reason: ReasonCode,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        self.ensure_capacity(3)?;
        let rule_snapshot_id = plan.spec.rules_at(created_at)?.id.clone();
        let created_context = self.next_context(created_at)?;
        let side = self.signals[signal_index].intended_side.ok_or_else(|| {
            LabError::AccountingInvariant("rejected order has no intended side".into())
        })?;
        let created = OrderRecord {
            order_id: OrderId::from_seed(&format!(
                "model:{}:order:event:{}",
                self.model_id, created_context.event_seq
            )),
            context: created_context,
            parent_signal_id: self.signals[signal_index].signal_id.clone(),
            episode_id: self
                .active_episode
                .as_ref()
                .map(|episode| episode.id.clone()),
            side,
            order_type: SimulatedOrderType::Market,
            requested_price: None,
            requested_qty: AssetQuantity::new(Decimal::ZERO)?,
            created_at,
            effective_at,
            expires_at,
            rule_snapshot_id,
            policy_version: EXECUTION_POLICY_VERSION.into(),
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            cumulative_filled_qty: AssetQuantity::new(Decimal::ZERO)?,
            status: OrderStatus::Created,
            reason: self.signals[signal_index]
                .reasons
                .iter()
                .copied()
                .find(|candidate| *candidate != ReasonCode::NoAction)
                .unwrap_or(ReasonCode::HoldState),
            order_origin: "SIMULATED".into(),
        };
        self.order_events.push(created.clone());
        let mut rejected = created;
        rejected.context = self.next_context(created_at)?;
        rejected.status = OrderStatus::Rejected;
        rejected.reason = reason;
        self.order_events.push(rejected.clone());
        self.push_order_projection(rejected)?;
        Ok(())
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

    fn ensure_episode(
        &mut self,
        fill: &PlannedFill,
        bar: &CandleObservation,
        opened_at: UtcTimestamp,
    ) -> Result<EpisodeId, LabError> {
        if let Some(episode) = &self.active_episode {
            return Ok(episode.id.clone());
        }
        if fill.side != Side::Buy || !self.account.qty().is_zero() {
            return Err(LabError::AccountingInvariant(
                "sell fill has no open episode".into(),
            ));
        }
        let start_equity = self.account.mark(fill.price)?.equity;
        let id = EpisodeId::from_seed(&format!(
            "model:{}:episode:entry-bar:{}",
            self.model_id, bar.id
        ));
        self.active_episode = Some(ActiveEpisode::new(id.clone(), opened_at, start_equity));
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn update_episode(
        &mut self,
        fill: &PlannedFill,
        fill_id: FillId,
        order_id: OrderId,
        removed_basis: Decimal,
        realized: Decimal,
        before_qty: Decimal,
        exit_reason: ReasonCode,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        let episode = self.active_episode.as_mut().ok_or_else(|| {
            LabError::AccountingInvariant("fill did not resolve an episode".into())
        })?;
        episode.record_fill(fill, fill_id, order_id, removed_basis, realized, at)?;
        episode.sample_qty(before_qty, at)?;
        episode.max_qty = episode.max_qty.max(self.account.qty());
        episode.sample_qty(self.account.qty(), at)?;
        let marked = self.account.mark(fill.price)?;
        episode.sample_pnl(
            checked_sub(
                checked_add(
                    episode.realized,
                    marked.gross_unrealized,
                    "episode gross path",
                )?,
                episode.fees,
                "episode net path",
            )?,
            at,
        )?;
        if self.account.qty().is_zero() {
            let mut closed = self.active_episode.take().ok_or_else(|| {
                LabError::AccountingInvariant("closed episode disappeared".into())
            })?;
            closed.closed_at = Some(at);
            closed.exit_reason = Some(exit_reason);
            let record = closed.record(
                &self.run_id,
                &self.model_id,
                &self.market,
                &self.account,
                fill.price,
            )?;
            self.push_episode_record(record)?;
        }
        Ok(())
    }

    /// Record one mark-to-market of the account.
    ///
    /// # Errors
    /// Propagates checked-arithmetic, marking and capacity failures.
    pub fn push_mark(
        &mut self,
        kind: MarkKind,
        price: PriceKrw,
        source_bar_id: ObservationId,
        target: Weight,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        self.ensure_capacity(1)?;
        let marked = self.account.mark(price)?;
        if let Some(episode) = &mut self.active_episode {
            episode.sample_qty(self.account.qty(), at)?;
            episode.sample_pnl(
                checked_sub(
                    checked_add(
                        episode.realized,
                        marked.gross_unrealized,
                        "episode gross path",
                    )?,
                    episode.fees,
                    "episode net path",
                )?,
                at,
            )?;
        }
        let context = self.next_context(at)?;
        self.marks.push(AccountMark {
            context,
            kind,
            state: self.account.state()?,
            mark_price: price,
            source_bar_id,
            position_value: QuoteAmount::new(marked.position_value)?,
            gross_unrealized: backcraft_contracts::SignedAmount::new(marked.gross_unrealized)?,
            equity: QuoteAmount::new(marked.equity)?,
            target_weight: target,
            actual_weight: Weight::new(marked.actual_weight)?,
            peak_equity: QuoteAmount::new(marked.peak_equity)?,
            drawdown: Weight::new(marked.drawdown)?,
        });
        Ok(())
    }

    fn finish_episode(&mut self, price: PriceKrw, at: UtcTimestamp) -> Result<(), LabError> {
        if let Some(mut episode) = self.active_episode.take() {
            episode.sample_qty(self.account.qty(), at)?;
            let record = episode.record(
                &self.run_id,
                &self.model_id,
                &self.market,
                &self.account,
                price,
            )?;
            self.push_episode_record(record)?;
        }
        Ok(())
    }

    fn push_episode_record(&mut self, record: EpisodeRecord) -> Result<(), LabError> {
        self.ensure_capacity(1)?;
        self.record_count += 1;
        self.episodes.push(record);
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
            .is_none_or(|count| count > MAX_MODEL_EVENTS)
        {
            return Err(LabError::ResourceLimit(format!(
                "model event count exceeds {MAX_MODEL_EVENTS}"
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ActiveEpisode {
    pub(crate) id: EpisodeId,
    pub(crate) opened_at: UtcTimestamp,
    pub(crate) closed_at: Option<UtcTimestamp>,
    pub(crate) fill_ids: Vec<FillId>,
    pub(crate) order_ids: Vec<OrderId>,
    pub(crate) buy_notional: Decimal,
    pub(crate) buy_qty: Decimal,
    pub(crate) sell_notional: Decimal,
    pub(crate) sell_qty: Decimal,
    pub(crate) removed_basis: Decimal,
    pub(crate) max_qty: Decimal,
    pub(crate) quantity_seconds: Decimal,
    pub(crate) last_qty: Decimal,
    pub(crate) last_sample_at: UtcTimestamp,
    pub(crate) realized: Decimal,
    pub(crate) fees: Decimal,
    pub(crate) start_equity: Decimal,
    pub(crate) mae: Decimal,
    pub(crate) mfe: Decimal,
    pub(crate) mae_at: UtcTimestamp,
    pub(crate) mfe_at: UtcTimestamp,
    pub(crate) exit_reason: Option<ReasonCode>,
    pub(crate) decision_marks_since_open: u64,
    #[serde(default)]
    pub(crate) episode_fill_count: u64,
    #[serde(default)]
    pub(crate) episode_buy_fill_count: u64,
    #[serde(default)]
    pub(crate) episode_sell_fill_count: u64,
    #[serde(default)]
    pub(crate) running_qty: Decimal,
    #[serde(default)]
    pub(crate) allocated_entry_fee: Decimal,
    #[serde(default)]
    pub(crate) allocated_embedded_cost: Decimal,
    #[serde(default)]
    pub(crate) last_fill_price: Option<PriceKrw>,
    #[serde(default)]
    pub(crate) last_fill_qty: Option<AssetQuantity>,
    #[serde(default)]
    pub(crate) last_fill_at: Option<UtcTimestamp>,
    #[serde(default)]
    pub(crate) last_fill_side: Option<Side>,
    #[serde(default)]
    pub(crate) running_peak_price: Option<PriceKrw>,
}

impl ActiveEpisode {
    fn new(id: EpisodeId, opened_at: UtcTimestamp, start_equity: Decimal) -> Self {
        Self {
            id,
            opened_at,
            closed_at: None,
            fill_ids: Vec::new(),
            order_ids: Vec::new(),
            buy_notional: Decimal::ZERO,
            buy_qty: Decimal::ZERO,
            sell_notional: Decimal::ZERO,
            sell_qty: Decimal::ZERO,
            removed_basis: Decimal::ZERO,
            max_qty: Decimal::ZERO,
            quantity_seconds: Decimal::ZERO,
            last_qty: Decimal::ZERO,
            last_sample_at: opened_at,
            realized: Decimal::ZERO,
            fees: Decimal::ZERO,
            start_equity,
            mae: Decimal::ZERO,
            mfe: Decimal::ZERO,
            mae_at: opened_at,
            mfe_at: opened_at,
            exit_reason: None,
            decision_marks_since_open: 0,
            episode_fill_count: 0,
            episode_buy_fill_count: 0,
            episode_sell_fill_count: 0,
            running_qty: Decimal::ZERO,
            allocated_entry_fee: Decimal::ZERO,
            allocated_embedded_cost: Decimal::ZERO,
            last_fill_price: None,
            last_fill_qty: None,
            last_fill_at: None,
            last_fill_side: None,
            running_peak_price: None,
        }
    }

    fn record_fill(
        &mut self,
        fill: &PlannedFill,
        fill_id: FillId,
        order_id: OrderId,
        removed_basis: Decimal,
        realized: Decimal,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        let expected_count = u64::try_from(self.fill_ids.len()).map_err(|_| {
            LabError::AccountingInvariant("episode fill_ids length exceeds u64".into())
        })?;
        if self.episode_fill_count != expected_count {
            return Err(LabError::AccountingInvariant(
                "active episode fill counter desynchronized from fill_ids".into(),
            ));
        }
        let next_count = self
            .episode_fill_count
            .checked_add(1)
            .ok_or_else(|| LabError::AccountingInvariant("episode fill counter overflow".into()))?;
        let next_fees = checked_add(self.fees, fill.fee.get(), "episode fees")?;
        let next_realized = checked_add(self.realized, realized, "episode realized")?;
        match fill.side {
            Side::Buy => self.record_buy_fill(fill)?,
            Side::Sell => self.record_sell_fill(fill, removed_basis)?,
        }
        self.fill_ids.push(fill_id);
        self.order_ids.push(order_id);
        self.fees = next_fees;
        self.realized = next_realized;
        self.episode_fill_count = next_count;
        self.last_fill_price = Some(fill.price);
        self.last_fill_qty = Some(fill.qty);
        self.last_fill_at = Some(at);
        self.last_fill_side = Some(fill.side);
        Ok(())
    }

    fn record_buy_fill(&mut self, fill: &PlannedFill) -> Result<(), LabError> {
        let next_buy_count = self.episode_buy_fill_count.checked_add(1).ok_or_else(|| {
            LabError::AccountingInvariant("episode buy fill counter overflow".into())
        })?;
        let next_buy_notional =
            checked_add(self.buy_notional, fill.notional.get(), "episode buys")?;
        let next_buy_qty = checked_add(self.buy_qty, fill.qty.get(), "episode buy quantity")?;
        let next_running_qty = checked_add(self.running_qty, fill.qty.get(), "episode buy qty")?;
        let next_allocated_fee = checked_add(
            self.allocated_entry_fee,
            fill.fee.get(),
            "episode allocated entry fee",
        )?;
        let fill_embedded = checked_mul(
            fill.price_cost_attribution.max(Decimal::ZERO),
            fill.qty.get(),
            "episode buy embedded cost",
        )?;
        let next_allocated_embedded = checked_add(
            self.allocated_embedded_cost,
            fill_embedded,
            "episode allocated embedded cost",
        )?;
        self.buy_notional = next_buy_notional;
        self.buy_qty = next_buy_qty;
        self.episode_buy_fill_count = next_buy_count;
        self.running_qty = next_running_qty;
        self.allocated_entry_fee = next_allocated_fee;
        self.allocated_embedded_cost = next_allocated_embedded;
        self.running_peak_price = Some(
            self.running_peak_price
                .map_or(fill.price, |peak| peak.max(fill.price)),
        );
        Ok(())
    }

    fn record_sell_fill(
        &mut self,
        fill: &PlannedFill,
        removed_basis: Decimal,
    ) -> Result<(), LabError> {
        let next_sell_count = self.episode_sell_fill_count.checked_add(1).ok_or_else(|| {
            LabError::AccountingInvariant("episode sell fill counter overflow".into())
        })?;
        let next_sell_notional =
            checked_add(self.sell_notional, fill.notional.get(), "episode sells")?;
        let next_sell_qty = checked_add(self.sell_qty, fill.qty.get(), "episode sell quantity")?;
        let next_removed_basis =
            checked_add(self.removed_basis, removed_basis, "episode removed basis")?;
        let sell_qty = fill.qty.get();
        let (next_running_qty, next_allocated_fee, next_allocated_embedded) =
            if sell_qty >= self.running_qty {
                (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO)
            } else {
                let rem_qty = checked_sub(self.running_qty, sell_qty, "episode remaining qty")?;
                let ratio = checked_div(rem_qty, self.running_qty, "episode retain ratio")?;
                let ret_fee = checked_mul(self.allocated_entry_fee, ratio, "retained entry fee")?;
                let ret_emb = checked_mul(
                    self.allocated_embedded_cost,
                    ratio,
                    "retained embedded cost",
                )?;
                (rem_qty, ret_fee, ret_emb)
            };
        self.sell_notional = next_sell_notional;
        self.sell_qty = next_sell_qty;
        self.removed_basis = next_removed_basis;
        self.episode_sell_fill_count = next_sell_count;
        self.running_qty = next_running_qty;
        self.allocated_entry_fee = next_allocated_fee;
        self.allocated_embedded_cost = next_allocated_embedded;
        Ok(())
    }

    fn sample_qty(&mut self, qty: Decimal, at: UtcTimestamp) -> Result<(), LabError> {
        let seconds = (at.0 - self.last_sample_at.0).num_seconds();
        if seconds < 0 {
            return Err(LabError::AccountingInvariant(
                "episode samples moved backward in time".into(),
            ));
        }
        self.quantity_seconds = checked_add(
            self.quantity_seconds,
            checked_mul(self.last_qty, Decimal::from(seconds), "quantity seconds")?,
            "episode quantity seconds",
        )?;
        self.last_qty = qty;
        self.last_sample_at = at;
        self.max_qty = self.max_qty.max(qty);
        Ok(())
    }

    fn sample_pnl(&mut self, pnl: Decimal, at: UtcTimestamp) -> Result<(), LabError> {
        if at < self.opened_at {
            return Err(LabError::AccountingInvariant(
                "episode pnl sample predates entry".into(),
            ));
        }
        if pnl < self.mae {
            self.mae = pnl;
            self.mae_at = at;
        }
        if pnl > self.mfe {
            self.mfe = pnl;
            self.mfe_at = at;
        }
        Ok(())
    }

    fn record(
        self,
        run_id: &RunId,
        model_id: &backcraft_contracts::ModelId,
        market: &backcraft_contracts::MarketId,
        account: &Account,
        mark_price: PriceKrw,
    ) -> Result<EpisodeRecord, LabError> {
        let end = self.closed_at.unwrap_or(self.last_sample_at);
        let holding_seconds = u64::try_from((end.0 - self.opened_at.0).num_seconds())
            .map_err(|_| LabError::AccountingInvariant("negative episode duration".into()))?;
        let average_qty = if holding_seconds == 0 {
            account.qty()
        } else {
            checked_div(
                self.quantity_seconds,
                Decimal::from(holding_seconds),
                "average quantity",
            )?
        };
        let marked_unrealized = checked_sub(
            checked_mul(account.qty(), mark_price.get(), "episode terminal value")?,
            account.state()?.price_basis.get(),
            "episode marked unrealized",
        )?;
        let net = checked_sub(self.realized, self.fees, "episode net realized")?;
        let recomputed_realized = checked_sub(
            self.sell_notional,
            self.removed_basis,
            "episode recomputed realized",
        )?;
        let realized_residual = checked_sub(
            recomputed_realized,
            self.realized,
            "episode realized residual",
        )?;
        if !aggregate_identity_within_tolerance(recomputed_realized, self.realized)? {
            return Err(LabError::AccountingInvariant(format!(
                "episode sell proceeds and removed basis do not reconcile: sell_notional={}, removed_basis={}, recomputed_realized={recomputed_realized}, accumulated_realized={}, residual={realized_residual}, fees={}",
                self.sell_notional, self.removed_basis, self.realized, self.fees,
            )));
        }
        let adverse_fraction = checked_div(self.mae, self.start_equity, "episode MAE percent")?;
        let favorable_fraction = checked_div(self.mfe, self.start_equity, "episode MFE percent")?;
        let final_path = checked_sub(
            checked_add(self.realized, marked_unrealized, "episode final gross")?,
            self.fees,
            "episode final net",
        )?;
        Ok(EpisodeRecord {
            episode_id: self.id,
            run_id: run_id.clone(),
            model_id: model_id.clone(),
            market: market.clone(),
            status: if self.closed_at.is_some() {
                EpisodeStatus::Closed
            } else {
                EpisodeStatus::Open
            },
            opened_at: self.opened_at,
            closed_at: self.closed_at,
            fill_ids: self.fill_ids,
            order_ids: self.order_ids,
            buy_vwap: PriceKrw::new(checked_div(self.buy_notional, self.buy_qty, "buy VWAP")?)?,
            sell_vwap: if self.sell_qty.is_zero() {
                None
            } else {
                Some(PriceKrw::new(checked_div(
                    self.sell_notional,
                    self.sell_qty,
                    "sell VWAP",
                )?)?)
            },
            max_qty: AssetQuantity::new(self.max_qty)?,
            time_weighted_avg_qty: AssetQuantity::new(average_qty)?,
            holding_seconds,
            realized_price_pnl: backcraft_contracts::SignedAmount::new(self.realized)?,
            fees: QuoteAmount::new(self.fees)?,
            net_realized: backcraft_contracts::SignedAmount::new(net)?,
            residual_basis: account.state()?.price_basis,
            residual_qty: AssetQuantity::new(account.qty())?,
            marked_unrealized: backcraft_contracts::SignedAmount::new(marked_unrealized)?,
            exit_reason: self.exit_reason,
            start_equity: QuoteAmount::new(self.start_equity)?,
            mae_amount: backcraft_contracts::SignedAmount::new(self.mae)?,
            mfe_amount: backcraft_contracts::SignedAmount::new(self.mfe)?,
            mae_pct_of_start_equity: backcraft_contracts::SignedAmount::new(adverse_fraction)?,
            mfe_pct_of_start_equity: backcraft_contracts::SignedAmount::new(favorable_fraction)?,
            time_to_mae_seconds: u64::try_from((self.mae_at.0 - self.opened_at.0).num_seconds())
                .map_err(|_| LabError::AccountingInvariant("negative MAE time".into()))?,
            time_to_mfe_seconds: u64::try_from((self.mfe_at.0 - self.opened_at.0).num_seconds())
                .map_err(|_| LabError::AccountingInvariant("negative MFE time".into()))?,
            sampling_definition: EPISODE_SAMPLING.into(),
            exit_peak_giveback: QuoteAmount::new((self.mfe - final_path).max(Decimal::ZERO))?,
        })
    }
}

fn validate_admission(plan: &ResolvedPlan, admission: &ModelAdmission) -> Result<(), LabError> {
    let matches = plan.admissions.iter().any(|candidate| {
        candidate.model_id == admission.model_id
            && candidate.market == admission.market
            && candidate.strategy == admission.strategy
            && candidate.policy_ref == admission.policy_ref
            && candidate.status == admission.status
    });
    if !matches {
        return Err(LabError::InvalidConfig(
            "model admission is not frozen in plan".into(),
        ));
    }
    Ok(())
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

fn validate_frozen_inputs(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    evidence: Option<&EvidenceSnapshot>,
) -> Result<(), LabError> {
    validate_frozen_datasets(plan, datasets)?;
    match (&plan.evidence_digest, evidence) {
        (Some(expected), Some(snapshot)) if expected == &snapshot.digest => {}
        (None, None) => {}
        (Some(_), _) | (None, Some(_)) => {
            return Err(LabError::InputHashMismatch(
                "Evidence snapshot/digest mismatch".into(),
            ));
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

fn passive_order_expiry(
    policy: &ExecutionPolicy,
    is_buy: bool,
    execution_bars: &[&CandleObservation],
    current_index: usize,
    effective_at: UtcTimestamp,
    signal_expiry: UtcTimestamp,
) -> UtcTimestamp {
    let is_passive = match policy {
        ExecutionPolicy::NextBarOpen { .. } => false,
        ExecutionPolicy::PassiveBuy { .. } => is_buy,
        ExecutionPolicy::PassiveLimit { .. } => true,
    };
    if !is_passive {
        return signal_expiry;
    }
    execution_bars
        .iter()
        .skip(current_index)
        .find(|bar| {
            bar.candle.open_time_utc >= effective_at && bar.candle.close_time_utc <= signal_expiry
        })
        .map_or(signal_expiry, |bar| bar.candle.close_time_utc)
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
fn effective_costs(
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

fn blocked_ledger(
    admission: &ModelAdmission,
    strategy: StrategyBinding,
    seq_start: u64,
) -> ModelLedger {
    let status = match admission.status {
        AdmissionStatus::BlockedEvidence => ModelStatus::BlockedEvidence,
        AdmissionStatus::BlockedData => ModelStatus::BlockedData,
        AdmissionStatus::Eligible => ModelStatus::Skipped,
    };
    ModelLedger {
        model_id: admission.model_id.clone(),
        market: admission.market.clone(),
        strategy,
        status,
        status_reason: Some(admission.reasons.join("; ")),
        signals: Vec::new(),
        orders: Vec::new(),
        order_events: Vec::new(),
        fills: Vec::new(),
        episodes: Vec::new(),
        account_marks: Vec::new(),
        last_event_seq: seq_start.saturating_sub(1),
    }
}

#[cfg(test)]
mod held_target_tests;
#[cfg(test)]
mod identity_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tests;
