//! Deterministic, in-memory candidate evaluation against observed PAPER history.

use super::{PaperMarketCheckpoint, PaperSourceBars, PreparedPaperSourceFrame};
use crate::contracts::{
    CandleInterval, CandleObservation, ContentHash, FrozenPolicyRevision, LabError, ObservationId,
    PaperEventKind, PaperMarketSnapshot, PaperSessionEvent, PaperSessionId,
    PaperSessionStartRequest, PaperSessionView, PaperShadowDecisionDifference,
    PaperShadowDifferenceSummary, PaperShadowModelSource, PaperShadowModelSummary,
    PaperShadowReport, PaperShadowRequest, PriceCostAttributionUnit, ReasonCode, SignalRecord,
    SignedAmount, UtcTimestamp,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

const PAPER_SHADOW_SCHEMA_VERSION: &str = "1.0";
const PRICE_COST_SCHEMA_VERSION: &str = "quantity-weighted-quote-v2";

/// Sequence-fenced saved PAPER metadata loaded before source requirements are resolved.
pub(crate) struct PaperShadowContext {
    pub(crate) request: PaperShadowRequest,
    pub(crate) session: PaperSessionView,
    pub(crate) configuration: PaperSessionStartRequest,
    pub(crate) baseline_market: PaperMarketSnapshot,
    pub(crate) baseline_policy: FrozenPolicyRevision,
    pub(crate) candidate_policy: FrozenPolicyRevision,
    pub(crate) baseline_events: Vec<PaperSessionEvent>,
    pub(crate) decision_bars: Vec<CandleObservation>,
}

/// Candidate-derived source requirements and its isolated empty PAPER checkpoint.
pub(crate) struct PaperShadowReadPlan {
    pub(crate) context: PaperShadowContext,
    pub(crate) source_requirements: Vec<(CandleInterval, usize)>,
    pub(crate) candidate_checkpoint: PaperMarketCheckpoint,
}

/// A source observation plus the persisted witness for when it first became available.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct PaperShadowSourceObservation {
    pub(crate) observation: CandleObservation,
    pub(crate) available_at: UtcTimestamp,
}

/// Bounded saved observations attached to a prepared shadow evaluation.
pub(crate) struct PaperShadowInput {
    pub(crate) plan: PaperShadowReadPlan,
    pub(crate) source_bars: BTreeMap<CandleInterval, Vec<PaperShadowSourceObservation>>,
    /// Each saved decision event's sequence and the latest time the read that processed it
    /// provably reached, from [`reconcile_read_bounds`].
    pub(crate) reconcile_read_bounds: BTreeMap<u64, UtcTimestamp>,
}

/// The prefix of `LabError::InsufficientWarmup` messages for a candidate the saved PAPER
/// session's pre-start history cannot warm; the actionable hint keys on it.
pub(crate) const CANDIDATE_WARMUP_PREFIX: &str = "candidate policy ";

impl LabError {
    /// A shadow candidate that a session running it could not have warmed by its start.
    pub(crate) fn paper_shadow_candidate_warmup(detail: &str) -> Self {
        Self::InsufficientWarmup(format!("{CANDIDATE_WARMUP_PREFIX}{detail}"))
    }

    /// Whether this is [`Self::paper_shadow_candidate_warmup`].
    pub(crate) fn is_paper_shadow_candidate_warmup(&self) -> bool {
        matches!(self, Self::InsufficientWarmup(message) if message.starts_with(CANDIDATE_WARMUP_PREFIX))
    }
}

/// For each saved decision event (keyed by its sequence), the latest time the read that
/// processed it provably reached: its processed time (`now`, captured before the poll fetched)
/// or, if later, the persistence time of its decision bar or of an earlier decision bar processed
/// at the same `now`, all of which that read, or an earlier one, saw. No event or checkpoint row
/// records the read itself, so rows persisted after this bound are treated as unseen.
///
/// Deliberately conservative: one coordinator tick passes the same `now` to several reconciles
/// (the tick, the poll's pre-fetch and post-fetch calls), and saved events do not say where one
/// ends and the next begins. A bound taken over the whole `now` group would let an early step see
/// rows only a later reconcile read; the running max in event order never does. For a single
/// reconcile that processes a catch-up batch it can only show a step fewer rows than the live read
/// had, so the replay fails closed instead of deciding on rows the live step never saw.
pub(crate) fn reconcile_read_bounds(
    events: &[PaperSessionEvent],
    decision_availability: &BTreeMap<ObservationId, UtcTimestamp>,
) -> BTreeMap<u64, UtcTimestamp> {
    let mut running = BTreeMap::<UtcTimestamp, UtcTimestamp>::new();
    let mut bounds = BTreeMap::new();
    let mut ordered = events.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|event| event.sequence);
    for event in ordered {
        let Some(candle) = event
            .candle
            .as_ref()
            .filter(|_| event.kind == PaperEventKind::CandleProcessed)
        else {
            continue;
        };
        let processed_at = processed_at(event, candle);
        let read = decision_availability
            .get(&candle.observation_id)
            .copied()
            .map_or(processed_at, |available_at| available_at.max(processed_at));
        let bound = running
            .entry(processed_at)
            .and_modify(|bound| *bound = (*bound).max(read))
            .or_insert(read);
        bounds.insert(event.sequence, *bound);
    }
    bounds
}

/// When the saved session processed this decision event; the replay steps the candidate then.
fn processed_at(
    event: &PaperSessionEvent,
    candle: &crate::contracts::PaperCandleReference,
) -> UtcTimestamp {
    event.source_event_at.unwrap_or(candle.close_time)
}

#[derive(serde::Serialize)]
struct ShadowInputDigest<'a> {
    schema_version: &'static str,
    request: &'a PaperShadowRequest,
    session: &'a PaperSessionView,
    configuration: &'a PaperSessionStartRequest,
    baseline_policy: &'a FrozenPolicyRevision,
    candidate_policy: &'a FrozenPolicyRevision,
    baseline_events: &'a [PaperSessionEvent],
    decision_bars: &'a [CandleObservation],
    source_bars: &'a BTreeMap<CandleInterval, Vec<PaperShadowSourceObservation>>,
    reconcile_read_bounds: &'a BTreeMap<u64, UtcTimestamp>,
}

/// Resolve candidate-required source intervals before storage loads their saved input.
///
/// # Errors
/// Rejects invalid candidate policies, unsupported session configuration, or warmup bounds.
pub(crate) fn prepare(context: PaperShadowContext) -> Result<PaperShadowReadPlan, LabError> {
    // Saved shadow input is keyed by interval on the request market only.
    if [&context.baseline_policy, &context.candidate_policy]
        .iter()
        .any(|policy| {
            policy
                .definition
                .has_external_market_sources(&context.request.market)
        })
    {
        return Err(LabError::InvalidConfig(
            "paper shadow replay supports same-market policy indicators only".into(),
        ));
    }
    let market_start = context
        .configuration
        .markets
        .iter()
        .find(|start| start.market == context.request.market)
        .ok_or_else(|| LabError::DataCorrupt("paper shadow market configuration missing".into()))?;
    let seed = ContentHash::of_value(&(
        "paper-shadow-candidate-session-v1",
        &context.request.session_id,
        &context.request.candidate_policy_ref,
        context.request.expected_session_sequence,
        context.request.cutoff,
    ))?;
    let candidate_session_id = PaperSessionId::from_seed(seed.as_str());
    let candidate_checkpoint = PaperMarketCheckpoint::new(
        &candidate_session_id,
        context.request.market.clone(),
        &context.candidate_policy,
        context.configuration.decision_interval,
        context.configuration.execution_resolution,
        context.configuration.latency_ms,
        context.configuration.execution.clone(),
        market_start.initial_cash,
        market_start.costs.clone(),
        market_start.market_rules.clone(),
        context.session.started_at,
    )?;
    let decision_warmup_bars = candidate_checkpoint.evaluator.decision_warmup_bars().max(1);
    let source_requirements = candidate_checkpoint.evaluator.source_requirements();
    if decision_warmup_bars > crate::paper::MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS
        || source_requirements
            .iter()
            .any(|(_, count)| *count > crate::paper::MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS)
    {
        return Err(LabError::ResourceLimit(
            "candidate policy warmup exceeds the bounded saved PAPER history".into(),
        ));
    }
    Ok(PaperShadowReadPlan {
        context,
        source_requirements,
        candidate_checkpoint,
    })
}

/// Evaluate a candidate through the canonical deterministic PAPER engine in isolated memory.
///
/// Baseline decisions, orders, fills and account marks come from the persisted session events and
/// snapshot. Candidate orders and fills are produced by a separate `PaperMarketCheckpoint` over
/// the exact saved decision-bar prefix and source map. No exchange adapter or persistence owner is
/// reachable from this function.
///
/// # Errors
/// Rejects identity mismatches, missing causal observations, divergent saved cutoffs, and exact
/// accounting overflows.
pub(crate) fn evaluate(input: PaperShadowInput) -> Result<PaperShadowReport, LabError> {
    validate_input(&input)?;
    let input_digest = input_digest(&input)?;
    let PaperShadowInput {
        plan,
        source_bars,
        reconcile_read_bounds,
    } = input;
    let replay = replay_candidate(plan, &source_bars, &reconcile_read_bounds)?;
    build_report(replay, input_digest)
}

struct CandidateReplay {
    context: PaperShadowContext,
    market: PaperMarketSnapshot,
    events: Vec<PaperSessionEvent>,
}

#[allow(
    clippy::too_many_lines,
    reason = "one ordered causal loop drives the existing PAPER checkpoint across its saved bar prefix"
)]
fn replay_candidate(
    plan: PaperShadowReadPlan,
    source_bars: &BTreeMap<CandleInterval, Vec<PaperShadowSourceObservation>>,
    reconcile_read_bounds: &BTreeMap<u64, UtcTimestamp>,
) -> Result<CandidateReplay, LabError> {
    let PaperShadowReadPlan {
        context,
        source_requirements,
        candidate_checkpoint,
        ..
    } = plan;
    let mut candidate = candidate_checkpoint;
    let pre_start_source_bars = source_bars_available_by(
        source_bars,
        context.session.started_at,
        context.session.started_at,
        context.session.started_at,
        &candidate,
        &source_requirements,
        true,
    );
    // Same warm-up rule as the PAPER session: a pre-start bar counts by its close time, not by
    // when the start-time provider fetch persisted it.
    let pre_start_decision_bars = source_bars
        .get(&context.configuration.decision_interval)
        .into_iter()
        .flatten()
        .filter(|source| {
            super::usable_before_start(&source.observation, context.session.started_at)
        })
        .map(|source| source.observation.clone())
        .collect::<Vec<_>>();
    candidate.warm_up_pre_start(
        &pre_start_decision_bars,
        &pre_start_source_bars,
        None,
        context.session.started_at,
    )?;
    // The session's own readiness test: while it reports a gap a session running this candidate
    // keeps waiting, so there are no candidate decisions to compare.
    if let Some(gap) = candidate.pre_start_warmup_gap(context.session.started_at)? {
        return Err(LabError::paper_shadow_candidate_warmup(&format!(
            "{gap} (PAPER session start {}; {} saved pre-start decision bars), so a session running it would still be waiting for warm-up",
            context.session.started_at,
            pre_start_decision_bars.len(),
        )));
    }

    let decision_by_id = context
        .decision_bars
        .iter()
        .map(|bar| (bar.id.clone(), bar))
        .collect::<BTreeMap<_, _>>();
    let mut candidate_events = Vec::new();
    for event in &context.baseline_events {
        if event.kind != PaperEventKind::CandleProcessed {
            continue;
        }
        let candle = event.candle.as_ref().ok_or_else(|| {
            LabError::DataCorrupt("paper shadow candle event lost its observation".into())
        })?;
        let bar = decision_by_id
            .get(&candle.observation_id)
            .copied()
            .ok_or_else(|| {
                LabError::DataCorrupt(
                    "paper shadow decision bar is missing from its saved prefix".into(),
                )
            })?;
        let processed_at = processed_at(event, candle);
        let read_bound = reconcile_read_bounds
            .get(&event.sequence)
            .copied()
            .unwrap_or(processed_at);
        let event_source_bars = source_bars_available_by(
            source_bars,
            candle.close_time,
            read_bound,
            context.session.started_at,
            &candidate,
            &source_requirements,
            false,
        );
        let outcome = if event.provider_recovery.as_ref().is_some_and(|recovery| {
            recovery.phase == crate::contracts::PaperProviderRecoveryPhase::CatchUp
        }) {
            candidate.catch_up_paused_bars(
                std::slice::from_ref(bar),
                &event_source_bars,
                None,
                processed_at,
            )?
        } else {
            let mut source_frame =
                PreparedPaperSourceFrame::new(&candidate.evaluator, &event_source_bars);
            candidate.step_bar_with_prepared_sources(bar, &mut source_frame, None, processed_at)?
        };
        if let Some(reason) = outcome.recovery_required {
            return Err(LabError::DataGap(format!(
                "candidate replay cannot cross the saved PAPER recovery boundary: {reason}"
            )));
        }
        if outcome.did_advance {
            for pending in outcome.events {
                let sequence =
                    u64_len(candidate_events.len())?
                        .checked_add(1)
                        .ok_or_else(|| {
                            LabError::ResourceLimit("shadow event sequence overflow".into())
                        })?;
                candidate_events.push(super::materialize_candle_event(sequence, pending));
                if candidate_events.len() > crate::paper::MAX_PAPER_SESSION_VERIFICATION_EVENTS {
                    return Err(LabError::ResourceLimit(
                        "candidate shadow event history exceeds the verification bound".into(),
                    ));
                }
            }
        }
        if !outcome.did_advance
            && candidate
                .last_finalized_candle_at
                .is_none_or(|last| last < candle.close_time)
        {
            return Err(LabError::DataGap(format!(
                "candidate replay did not advance at saved cutoff {}",
                candle.close_time
            )));
        }
    }
    if candidate.last_finalized_candle_at != Some(context.request.cutoff) {
        return Err(LabError::DataGap(
            "candidate replay did not reach the observed PAPER cutoff".into(),
        ));
    }

    Ok(CandidateReplay {
        context,
        market: candidate.to_market_snapshot()?,
        events: candidate_events,
    })
}

#[allow(
    clippy::too_many_lines,
    reason = "one immutable report projection keeps paired decisions and exact account costs on the same snapshot"
)]
fn build_report(
    replay: CandidateReplay,
    input_digest: ContentHash,
) -> Result<PaperShadowReport, LabError> {
    let context = replay.context;
    let candidate_market = replay.market;
    let baseline_signals = context
        .baseline_events
        .iter()
        .flat_map(|event| event.signals.iter())
        .collect::<Vec<_>>();
    let candidate_signals = replay
        .events
        .iter()
        .flat_map(|event| event.signals.iter())
        .collect::<Vec<_>>();
    let baseline_decisions = decision_map(baseline_signals.iter().copied())?;
    let candidate_decisions = decision_map(candidate_signals.iter().copied())?;
    let differences = compare_decisions(&baseline_decisions, &candidate_decisions)?;

    let baseline_fills = context
        .baseline_events
        .iter()
        .flat_map(|event| event.fills.iter())
        .collect::<Vec<_>>();
    let candidate_fills = replay
        .events
        .iter()
        .flat_map(|event| event.fills.iter())
        .collect::<Vec<_>>();
    let baseline_fee_sum = sum_fees(baseline_fills.iter().copied())?;
    if u64_len(baseline_signals.len())? != context.baseline_market.signal_count
        || u64_len(baseline_fills.len())? != context.baseline_market.fill_count
    {
        return Err(LabError::AccountingInvariant(
            "observed PAPER event facts differ from the persisted market counters".into(),
        ));
    }
    if baseline_fee_sum != context.baseline_market.total_fees.get() {
        return Err(LabError::AccountingInvariant(
            "observed PAPER fill fees differ from the persisted market snapshot".into(),
        ));
    }
    let candidate_fee_sum = sum_fees(candidate_fills.iter().copied())?;
    if candidate_fee_sum != candidate_market.total_fees.get()
        || u64_len(candidate_signals.len())? != candidate_market.signal_count
        || u64_len(candidate_fills.len())? != candidate_market.fill_count
    {
        return Err(LabError::AccountingInvariant(
            "candidate virtual event facts differ from its account snapshot".into(),
        ));
    }
    let baseline_price_cost = sum_price_costs(baseline_fills.iter().copied())?;
    let candidate_price_cost = sum_price_costs(candidate_fills.iter().copied())?;
    let baseline = model_summary(
        PaperShadowModelSource::ObservedPersistedPaper,
        context.baseline_policy.reference.clone(),
        &context.baseline_market,
        context.baseline_market.signal_count,
        count_orders(&context.baseline_events)?,
        u64_len(baseline_fills.len())?,
        baseline_price_cost,
    )?;
    let candidate_summary = model_summary(
        PaperShadowModelSource::IndependentCandidateReplay,
        context.candidate_policy.reference.clone(),
        &candidate_market,
        candidate_market.signal_count,
        count_orders(&replay.events)?,
        u64_len(candidate_fills.len())?,
        candidate_price_cost,
    )?;
    let fee_delta = signed_delta(candidate_fee_sum, baseline_fee_sum, "shadow fee delta")?;
    let price_cost_delta = signed_delta(
        candidate_price_cost,
        baseline_price_cost,
        "shadow price-cost delta",
    )?;
    let equity_delta = match (baseline.equity, candidate_summary.equity) {
        (Some(baseline), Some(candidate)) => Some(signed_delta(
            candidate.get(),
            baseline.get(),
            "shadow equity delta",
        )?),
        _ => None,
    };

    Ok(PaperShadowReport {
        schema_version: PAPER_SHADOW_SCHEMA_VERSION.into(),
        session_id: context.request.session_id.clone(),
        market: context.request.market.clone(),
        baseline_policy_ref: context.request.expected_baseline_policy_ref.clone(),
        candidate_policy_ref: context.request.candidate_policy_ref.clone(),
        as_of_sequence: context.request.expected_session_sequence,
        cutoff: context.request.cutoff,
        input_digest,
        baseline,
        candidate: candidate_summary,
        differences: PaperShadowDifferenceSummary {
            baseline_decisions: u64_len(baseline_decisions.len())?,
            candidate_decisions: u64_len(candidate_decisions.len())?,
            paired_decisions: differences.paired,
            decision_disagreements: differences.decision_disagreements,
            risk_disagreements: differences.risk_disagreements,
            execution_disagreements: differences.execution_disagreements,
            cumulative_fee_delta: fee_delta,
            price_cost_attribution_delta: price_cost_delta,
            equity_delta,
        },
        real_orders_emitted: 0,
        promotion_applied: false,
        decision_differences: differences.examples,
    })
}

fn source_bars_available_by(
    source_bars: &BTreeMap<CandleInterval, Vec<PaperShadowSourceObservation>>,
    decision_close: UtcTimestamp,
    available_by: UtcTimestamp,
    session_started_at: UtcTimestamp,
    checkpoint: &PaperMarketCheckpoint,
    requirements: &[(CandleInterval, usize)],
    pre_start: bool,
) -> PaperSourceBars {
    requirements
        .iter()
        .map(|(interval, _)| {
            let after_close = if pre_start {
                None
            } else {
                checkpoint
                    .source_cursors
                    .get(interval)
                    .and_then(|cursor| cursor.last_bar_close_utc)
                    .or(Some(session_started_at))
            };
            let rows = source_bars
                .get(interval)
                .into_iter()
                .flatten()
                .filter(|source| {
                    if pre_start {
                        // Warm-up history: the session's close-time rule, not persistence time.
                        return super::usable_before_start(&source.observation, session_started_at);
                    }
                    // Post-start point in time: visible only once persisted by the replayed
                    // reconcile's read bound.
                    source.observation.candle.close_time_utc <= decision_close
                        && source.available_at <= available_by
                        && after_close
                            .is_none_or(|after| source.observation.candle.close_time_utc > after)
                })
                .map(|source| source.observation.clone())
                .collect();
            ((checkpoint.market.clone(), *interval), rows)
        })
        .collect()
}

struct DecisionComparison {
    paired: u64,
    decision_disagreements: u64,
    risk_disagreements: u64,
    execution_disagreements: u64,
    examples: Vec<PaperShadowDecisionDifference>,
}

fn validate_input(input: &PaperShadowInput) -> Result<(), LabError> {
    let context = &input.plan.context;
    context.request.validate()?;
    if context.session.session_id != context.request.session_id
        || context.session.sequence != context.request.expected_session_sequence
        || context.session.state != crate::contracts::PaperSessionState::Running
        || context.session.mode != crate::contracts::PaperSessionMode::Simulated
        || context.session.policy_ref != context.request.expected_baseline_policy_ref
        || context.baseline_policy.reference != context.request.expected_baseline_policy_ref
        || context.candidate_policy.reference != context.request.candidate_policy_ref
        || context.baseline_market.market != context.request.market
        || context.baseline_market.last_finalized_candle_at != Some(context.request.cutoff)
    {
        return Err(LabError::Conflict(
            "paper shadow input identity differs from its request fence".into(),
        ));
    }
    if context.configuration.policy_ref != context.request.expected_baseline_policy_ref
        || context.configuration.decision_interval != context.session.decision_interval
        || context.configuration.execution_resolution != context.session.execution_resolution
    {
        return Err(LabError::DataCorrupt(
            "paper shadow configuration does not match the persisted session".into(),
        ));
    }
    if context.baseline_market.verification.status
        != crate::contracts::PaperVerificationStatus::Pass
    {
        return Err(LabError::BlockedEvidence(
            "paper shadow baseline is not independently verified".into(),
        ));
    }
    if context.decision_bars.is_empty()
        || context
            .decision_bars
            .last()
            .map(|bar| bar.candle.close_time_utc)
            != Some(context.request.cutoff)
    {
        return Err(LabError::DataGap(
            "paper shadow input has no exact finalized decision cutoff".into(),
        ));
    }
    Ok(())
}

fn input_digest(input: &PaperShadowInput) -> Result<ContentHash, LabError> {
    let context = &input.plan.context;
    ContentHash::of_value(&ShadowInputDigest {
        schema_version: "paper-shadow-input-v2",
        request: &context.request,
        session: &context.session,
        configuration: &context.configuration,
        baseline_policy: &context.baseline_policy,
        candidate_policy: &context.candidate_policy,
        baseline_events: &context.baseline_events,
        decision_bars: &context.decision_bars,
        source_bars: &input.source_bars,
        reconcile_read_bounds: &input.reconcile_read_bounds,
    })
}

fn decision_map<'a>(
    signals: impl IntoIterator<Item = &'a SignalRecord>,
) -> Result<BTreeMap<UtcTimestamp, &'a SignalRecord>, LabError> {
    let mut decisions = BTreeMap::new();
    for signal in signals {
        if decisions.insert(signal.signal_time, signal).is_some() {
            return Err(LabError::DataCorrupt(
                "multiple PAPER decisions share one decision cutoff".into(),
            ));
        }
    }
    Ok(decisions)
}

fn compare_decisions(
    baseline: &BTreeMap<UtcTimestamp, &SignalRecord>,
    candidate: &BTreeMap<UtcTimestamp, &SignalRecord>,
) -> Result<DecisionComparison, LabError> {
    let cutoffs = baseline
        .keys()
        .chain(candidate.keys())
        .copied()
        .collect::<BTreeSet<_>>();
    let mut result = DecisionComparison {
        paired: 0,
        decision_disagreements: 0,
        risk_disagreements: 0,
        execution_disagreements: 0,
        examples: Vec::new(),
    };
    for cutoff in cutoffs {
        let baseline_signal = baseline.get(&cutoff).copied();
        let candidate_signal = candidate.get(&cutoff).copied();
        if baseline_signal.is_some() && candidate_signal.is_some() {
            increment(&mut result.paired, "paired decision count")?;
        }
        let decision_differs = match (baseline_signal, candidate_signal) {
            (Some(left), Some(right)) => {
                left.raw_target_weight != right.raw_target_weight
                    || left.intended_side != right.intended_side
                    || left.state_after != right.state_after
            }
            _ => true,
        };
        let risk_differs = match (baseline_signal, candidate_signal) {
            (Some(left), Some(right)) => {
                risk_limited(left) != risk_limited(right)
                    || left.constrained_target_weight != right.constrained_target_weight
                    || risk_reasons(left) != risk_reasons(right)
            }
            _ => true,
        };
        let execution_differs = match (baseline_signal, candidate_signal) {
            (Some(left), Some(right)) => left.outcome != right.outcome,
            _ => true,
        };
        if decision_differs {
            increment(
                &mut result.decision_disagreements,
                "decision disagreement count",
            )?;
        }
        if risk_differs {
            increment(&mut result.risk_disagreements, "risk disagreement count")?;
        }
        if execution_differs {
            increment(
                &mut result.execution_disagreements,
                "execution disagreement count",
            )?;
        }
        if (decision_differs || risk_differs || execution_differs)
            && result.examples.len() < crate::contracts::MAX_PAPER_SHADOW_DIFFERENCES
        {
            result.examples.push(PaperShadowDecisionDifference {
                decision_cutoff: cutoff,
                baseline_target: baseline_signal.map(|signal| signal.raw_target_weight),
                candidate_target: candidate_signal.map(|signal| signal.raw_target_weight),
                baseline_constrained_target: baseline_signal
                    .map(|signal| signal.constrained_target_weight),
                candidate_constrained_target: candidate_signal
                    .map(|signal| signal.constrained_target_weight),
                baseline_side: baseline_signal.and_then(|signal| signal.intended_side),
                candidate_side: candidate_signal.and_then(|signal| signal.intended_side),
                baseline_outcome: baseline_signal.map(|signal| signal.outcome),
                candidate_outcome: candidate_signal.map(|signal| signal.outcome),
                baseline_risk_limited: baseline_signal.map(risk_limited),
                candidate_risk_limited: candidate_signal.map(risk_limited),
                baseline_risk_reasons: baseline_signal.map(risk_reasons).unwrap_or_default(),
                candidate_risk_reasons: candidate_signal.map(risk_reasons).unwrap_or_default(),
                decision_differs,
                risk_differs,
                execution_differs,
            });
        }
    }
    Ok(result)
}

fn risk_limited(signal: &SignalRecord) -> bool {
    signal.raw_target_weight != signal.constrained_target_weight || !risk_reasons(signal).is_empty()
}

fn risk_reasons(signal: &SignalRecord) -> Vec<ReasonCode> {
    signal
        .reasons
        .iter()
        .copied()
        .filter(|reason| {
            matches!(
                reason,
                ReasonCode::CapitalBlocked
                    | ReasonCode::RuleBlocked
                    | ReasonCode::QuantityRoundedToZero
                    | ReasonCode::VolumeCap
            )
        })
        .collect()
}

fn model_summary(
    source: PaperShadowModelSource,
    policy_ref: crate::contracts::PolicyRevisionRef,
    snapshot: &PaperMarketSnapshot,
    decision_count: u64,
    order_count: u64,
    fill_count: u64,
    price_cost_attribution: Decimal,
) -> Result<PaperShadowModelSummary, LabError> {
    Ok(PaperShadowModelSummary {
        source,
        policy_ref,
        decision_count,
        order_count,
        fill_count,
        initial_cash: snapshot.initial_cash,
        cash_total: snapshot.cash_total,
        cash_free: snapshot.cash_free,
        cash_reserved: snapshot.cash_reserved,
        quantity: snapshot.quantity,
        equity: snapshot.equity,
        cumulative_fees: snapshot.total_fees,
        price_cost_schema_version: PRICE_COST_SCHEMA_VERSION.into(),
        price_cost_attribution_unit: PriceCostAttributionUnit::Krw,
        price_cost_attribution: SignedAmount::new(price_cost_attribution)?,
    })
}

fn count_orders(events: &[PaperSessionEvent]) -> Result<u64, LabError> {
    let mut ids = BTreeSet::new();
    for order in events
        .iter()
        .flat_map(|event| event.orders.iter().chain(&event.order_events))
    {
        ids.insert(order.order_id.clone());
    }
    u64_len(ids.len())
}

fn sum_fees<'a>(
    fills: impl IntoIterator<Item = &'a crate::contracts::FillRecord>,
) -> Result<Decimal, LabError> {
    fills.into_iter().try_fold(Decimal::ZERO, |sum, fill| {
        sum.checked_add(fill.fee.get())
            .ok_or_else(|| LabError::AccountingInvariant("shadow fee sum overflow".into()))
    })
}

fn sum_price_costs<'a>(
    fills: impl IntoIterator<Item = &'a crate::contracts::FillRecord>,
) -> Result<Decimal, LabError> {
    fills.into_iter().try_fold(Decimal::ZERO, |sum, fill| {
        let cost = crate::reporting::fill_price_cost_quote(fill)?.get();
        sum.checked_add(cost)
            .ok_or_else(|| LabError::AccountingInvariant("shadow price-cost sum overflow".into()))
    })
}

fn signed_delta(
    candidate: Decimal,
    baseline: Decimal,
    label: &str,
) -> Result<SignedAmount, LabError> {
    let delta = candidate
        .checked_sub(baseline)
        .ok_or_else(|| LabError::AccountingInvariant(format!("{label} overflow")))?;
    SignedAmount::new(delta)
}

fn increment(value: &mut u64, label: &str) -> Result<(), LabError> {
    *value = value
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit(format!("{label} overflow")))?;
    Ok(())
}

fn u64_len(value: usize) -> Result<u64, LabError> {
    u64::try_from(value).map_err(|_| LabError::ResourceLimit("shadow count exceeds u64".into()))
}

#[cfg(test)]
mod tests;
