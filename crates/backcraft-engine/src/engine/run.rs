//! Run driver: frozen-input validation, the canonical execution-grid loop,
//! terminal handling and the continuous split checkpoint.

use super::accounting::{checked_add, checked_mul, checked_sub};
use super::{
    EngineState, PendingExecution, add_millis, check_cancelled, is_passive_order_type,
    observations_for_range, validate_frozen_datasets,
};
use crate::policy_engine::{CrossIntervalFeed, PolicyEvaluator};
use crate::strategy::PositionView;
use backcraft_contracts::{
    AdmissionStatus, CandleObservation, CausalExecutionPolicy, DatasetSnapshot, ExecutionPolicy,
    LabError, MarkKind, ModelAdmission, ModelLedger, ModelStatus, OrderRecord, ReasonCode,
    ResolvedPlan, RunId, SignalOutcome, StrategyBinding, TerminalPolicy, UtcRange, UtcTimestamp,
    Weight,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[allow(
    clippy::too_many_arguments,
    reason = "the model runner shares frozen execution inputs"
)]
#[expect(
    clippy::too_many_lines,
    reason = "prepared bar owners remain in scope across warmup and both execution intervals"
)]
pub(super) fn run_model_inner(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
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
    validate_frozen_datasets(plan, datasets)?;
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
        evaluator.observe(decision_bars[decision_index], cash)?;
        decision_index += 1;
    }

    let mut continuation = EngineContinuation {
        state,
        evaluator,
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
                    .observe(decision_bar, position)?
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
    if plan.spec.schema_version == "2.0" {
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

pub(super) struct SplitCapture {
    at: UtcTimestamp,
    checkpoint: Option<EngineCheckpoint>,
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

/// Replay an eligible independent model across two execution-grid intervals,
/// sharing prepared bars.
///
/// The first interval stops before the split open. A private owned continuation
/// then advances the second interval with the same evaluator, pending order,
/// ledger prefix and source cursors. Terminal handling runs once after it ends.
/// The returned [`EngineCheckpoint`] is a summary; it is not durable restart state.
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

fn blocked_ledger(
    admission: &ModelAdmission,
    strategy: StrategyBinding,
    seq_start: u64,
) -> ModelLedger {
    let status = match admission.status {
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
