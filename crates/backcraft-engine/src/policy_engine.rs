//! Bounded deterministic evaluator for frozen custom policy rule programs.

mod cross_feed;
mod parallel;
mod rules;
mod source_bars;
mod source_provenance;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tests;

pub use cross_feed::CrossIntervalFeed;
pub use parallel::ordered_parallel_try_map;
pub use source_bars::{
    PreparedBarCache, SourceWindow, describe_missing_bars, first_stream_gap, prepare_interval_bars,
    prepare_interval_bars_cached, source_causal_range,
};
pub use source_provenance::policy_source_provenance_digest;

use crate::strategy::{PositionView, StrategyEvaluation};
use backcraft_contracts::{
    CandleInterval, CandleObservation, FrozenPolicyRevision, IndicatorSnapshot, LabError, MarketId,
    PositionState, ReasonCode, ResolvedPlan, StrategyBinding, UtcTimestamp,
    VerifiedProviderCoverage, validate_frozen_policy,
};
use rules::{RuleEvaluation, RulesEvaluator};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyEvaluator {
    binding: StrategyBinding,
    inner: RulesEvaluator,
    decision_interval: CandleInterval,
    decision_warmup_bars: usize,
}

impl PolicyEvaluator {
    /// Compile directly from one immutable policy revision for a live causal stream.
    /// # Errors
    /// Rejects a corrupt revision or unsupported policy program.
    pub fn compile_frozen_revision(
        revision: &FrozenPolicyRevision,
        market: MarketId,
        interval: CandleInterval,
    ) -> Result<Self, LabError> {
        validate_frozen_policy(revision)?;
        let binding = StrategyBinding::Policy {
            reference: revision.reference.clone(),
            family: revision.family,
        };
        let inner = RulesEvaluator::new(&revision.definition, market, interval)?;
        let decision_warmup_bars = inner.warmup_bars;
        Ok(Self {
            binding,
            inner,
            decision_interval: interval,
            decision_warmup_bars,
        })
    }

    /// Compile a frozen policy revision into an evaluator.
    ///
    /// # Errors
    /// [`LabError::InputHashMismatch`] when the revision digest does not match, and compilation failures.
    pub fn compile(
        binding: StrategyBinding,
        plan: &ResolvedPlan,
        market: MarketId,
        interval: CandleInterval,
    ) -> Result<Self, LabError> {
        let _program = binding.program(plan)?;
        let reference = binding.policy_ref().ok_or_else(|| {
            LabError::InputHashMismatch("RULES policy lacks a frozen revision".into())
        })?;
        let definition = plan
            .policy_revisions
            .iter()
            .find(|revision| revision.reference == *reference)
            .map(|revision| &revision.definition)
            .ok_or_else(|| {
                LabError::InputHashMismatch("RULES policy revision is not frozen".into())
            })?;
        let inner = RulesEvaluator::new(definition, market, interval)?;
        let decision_warmup_bars = inner.warmup_bars;
        Ok(Self {
            binding,
            inner,
            decision_interval: interval,
            decision_warmup_bars,
        })
    }

    /// Admit one contiguous decision bar and evaluate the policy on it.
    ///
    /// # Errors
    /// Propagates admission, indicator and evaluation failures.
    #[allow(
        clippy::large_types_passed_by_value,
        reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
    )]
    pub fn observe(
        &mut self,
        observation: &CandleObservation,
        position: PositionView,
    ) -> Result<Option<StrategyEvaluation>, LabError> {
        self.observe_with_provider_coverage(
            observation,
            position,
            &VerifiedProviderCoverage::empty(),
        )
    }

    /// Evaluate one actual completed bar, allowing only time gaps covered by
    /// raw-response absence evidence already verified by the storage owner.
    ///
    /// # Errors
    /// Preserves all dense-observation validation and fails closed outside exact coverage.
    #[allow(
        clippy::large_types_passed_by_value,
        reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
    )]
    pub fn observe_with_provider_coverage(
        &mut self,
        observation: &CandleObservation,
        position: PositionView,
        coverage: &VerifiedProviderCoverage,
    ) -> Result<Option<StrategyEvaluation>, LabError> {
        let policy_ref = self.binding.policy_ref().cloned();
        let result = if coverage.spans().is_empty() {
            self.inner.observe(observation, position)?
        } else {
            self.inner
                .observe_with_provider_coverage(observation, position, coverage)?
        };
        result
            .map(|evaluation| rule_strategy_evaluation(policy_ref, evaluation, position))
            .transpose()
    }

    /// Cross-interval indicator sources: `(indicator id, interval, kind
    /// warmup)` triples whose stream differs from the decision stream.
    fn source_indicators(&self) -> Vec<(String, CandleInterval, usize)> {
        self.inner.source_indicators()
    }

    /// External indicator sources: `(indicator id, source market, source interval,
    /// kind warmup)` tuples whose stream differs from the evaluated `(market, interval)`.
    #[must_use]
    pub fn cross_source_indicators(&self) -> Vec<(String, MarketId, CandleInterval, usize)> {
        self.inner.cross_source_indicators()
    }

    #[must_use]
    pub fn source_requirements(&self) -> Vec<(CandleInterval, usize)> {
        let mut requirements = Vec::<(CandleInterval, usize)>::new();
        for (_, interval, warmup) in self.source_indicators() {
            if let Some((_, current)) = requirements
                .iter_mut()
                .find(|(candidate, _)| *candidate == interval)
            {
                *current = (*current).max(warmup);
            } else {
                requirements.push((interval, warmup));
            }
        }
        requirements.sort_by_key(|(interval, _)| interval.duration().num_seconds());
        requirements
    }

    /// Deduplicated external `(source_market, source_interval, max_warmup)` requirements,
    /// deterministically ordered by `(market.code(), interval duration)`.
    #[must_use]
    pub fn cross_source_requirements(&self) -> Vec<(MarketId, CandleInterval, usize)> {
        let mut requirements = Vec::<(MarketId, CandleInterval, usize)>::new();
        for (_, market, interval, warmup) in self.cross_source_indicators() {
            if let Some((_, _, current)) =
                requirements
                    .iter_mut()
                    .find(|(candidate_market, candidate_interval, _)| {
                        *candidate_market == market && *candidate_interval == interval
                    })
            {
                *current = (*current).max(warmup);
            } else {
                requirements.push((market, interval, warmup));
            }
        }
        requirements.sort_by(|(m1, i1, _), (m2, i2, _)| {
            m1.code().cmp(&m2.code()).then_with(|| {
                i1.duration()
                    .num_seconds()
                    .cmp(&i2.duration().num_seconds())
            })
        });
        requirements
    }

    #[must_use]
    pub fn decision_warmup_bars(&self) -> usize {
        self.decision_warmup_bars
    }

    #[must_use]
    pub fn completed_bars_seen(&self) -> u64 {
        self.inner.completed_bars
    }

    #[must_use]
    pub fn cross_last_close(&self) -> BTreeMap<String, UtcTimestamp> {
        self.inner.cross_last_close.clone()
    }

    /// Feed one completed source bar to one cross-interval indicator.
    /// # Errors
    /// Propagates evaluator validation failures.
    pub fn observe_source(
        &mut self,
        id: &str,
        observation: &CandleObservation,
    ) -> Result<(), LabError> {
        self.observe_source_with_provider_coverage(
            id,
            observation,
            &VerifiedProviderCoverage::empty(),
        )
    }

    /// Feed one actual completed source bar under verified coverage for any gap
    /// between this source's previously observed close and the new open.
    ///
    /// # Errors
    /// Rejects undeclared sources, invalid source bars, and uncovered gaps.
    pub fn observe_source_with_provider_coverage(
        &mut self,
        id: &str,
        observation: &CandleObservation,
        coverage: &VerifiedProviderCoverage,
    ) -> Result<(), LabError> {
        if coverage.spans().is_empty() {
            self.inner.observe_source(id, observation)
        } else {
            self.inner
                .observe_source_with_provider_coverage(id, observation, coverage)
        }
    }

    /// Expiry of a signal under the plan's signal lifetime.
    ///
    /// # Errors
    /// [`LabError::InvalidConfig`] on overflow.
    pub fn signal_expiry(
        &self,
        decision_time: UtcTimestamp,
        interval: CandleInterval,
        range_end: UtcTimestamp,
    ) -> Result<UtcTimestamp, LabError> {
        let Some(bars) = self.inner.signal_expiry_bars() else {
            return Ok(range_end);
        };
        let seconds = interval
            .duration()
            .num_seconds()
            .checked_mul(i64::from(bars))
            .ok_or_else(|| LabError::InvalidConfig("policy signal expiry overflow".into()))?;
        let expiry = decision_time
            .0
            .checked_add_signed(chrono::Duration::seconds(seconds))
            .map(UtcTimestamp)
            .ok_or_else(|| {
                LabError::InvalidConfig("policy signal expiry timestamp overflow".into())
            })?;
        Ok(expiry.min(range_end))
    }

    /// Order-level signal expiry anchored at the first execution-bar open eligible at or
    /// after `effective_at` (`decision_time + latency_ms`), clamped to `range_end` while
    /// preserving `order.effective_at <= order.expires_at` when `effective_at <= range_end`.
    ///
    /// When `latency_ms == 0` (`effective_at == decision_time`), `first_open == decision_time`
    /// and this returns the exact same timestamp as [`Self::signal_expiry`].
    ///
    /// # Errors
    /// Propagates the errors of [`first_eligible_execution_open`].
    pub fn order_signal_expiry(
        &self,
        decision_time: UtcTimestamp,
        effective_at: UtcTimestamp,
        decision_interval: CandleInterval,
        execution_resolution: CandleInterval,
        range_end: UtcTimestamp,
    ) -> Result<UtcTimestamp, LabError> {
        let first_open =
            first_eligible_execution_open(decision_time, effective_at, execution_resolution)?;
        let clamped_open = first_open.min(range_end);
        let raw_expiry = self.signal_expiry(clamped_open, decision_interval, range_end)?;
        Ok(raw_expiry.max(effective_at.min(range_end)).min(range_end))
    }
}

/// First execution-bar open time `t_open` on the `execution_resolution` grid at or after
/// `decision_time` that satisfies `t_open >= effective_at`.
///
/// When `latency_ms == 0` (`effective_at <= decision_time`), `t_open == decision_time`.
/// When `latency_ms > 0` (`effective_at > decision_time`), `t_open` advances by
/// `ceil((effective_at - decision_time) / execution_resolution) * execution_resolution`.
///
/// # Errors
/// [`LabError::InvalidConfig`] on overflow or an unusable resolution.
pub fn first_eligible_execution_open(
    decision_time: UtcTimestamp,
    effective_at: UtcTimestamp,
    execution_resolution: CandleInterval,
) -> Result<UtcTimestamp, LabError> {
    let res_ms = execution_resolution.duration().num_milliseconds();
    if res_ms <= 0 {
        return Err(LabError::InvalidConfig(
            "execution resolution must have positive duration".into(),
        ));
    }
    if effective_at <= decision_time {
        return Ok(decision_time);
    }
    let delta_ms = (effective_at.0 - decision_time.0).num_milliseconds().max(1);
    let bars_to_advance = delta_ms
        .checked_add(res_ms - 1)
        .ok_or_else(|| LabError::InvalidConfig("execution latency alignment overflow".into()))?
        / res_ms;
    let advance_ms = bars_to_advance
        .checked_mul(res_ms)
        .ok_or_else(|| LabError::InvalidConfig("execution latency alignment overflow".into()))?;
    decision_time
        .0
        .checked_add_signed(chrono::Duration::milliseconds(advance_ms))
        .map(UtcTimestamp)
        .ok_or_else(|| LabError::InvalidConfig("first eligible execution open overflow".into()))
}

#[allow(
    clippy::large_types_passed_by_value,
    reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
)]
fn rule_strategy_evaluation(
    policy_ref: Option<backcraft_contracts::PolicyRevisionRef>,
    evaluation: RuleEvaluation,
    position: PositionView,
) -> Result<StrategyEvaluation, LabError> {
    let state_before = position.state(evaluation.decision_time)?;
    let state_after = if evaluation.target.get().is_zero() {
        PositionState::Cash
    } else {
        PositionState::Long
    };
    let reason = if evaluation.trace.matched_rule_id.is_some() {
        ReasonCode::PolicyRule
    } else {
        ReasonCode::PolicyFallback
    };
    Ok(StrategyEvaluation {
        decision_time: evaluation.decision_time,
        state_before,
        state_after,
        raw_target_weight: evaluation.target,
        constrained_target_weight: evaluation.target,
        reasons: vec![reason],
        indicators: IndicatorSnapshot {
            version: "policy-rules-v1".into(),
            ema: None,
            bar_sigma: None,
            annual_vol: None,
            rsi: None,
            entry_high: None,
            exit_low: None,
            completed_bars_seen: evaluation.completed_bars,
            policy_values: evaluation.indicator_values,
        },
        policy_ref,
        policy_trace: Some(evaluation.trace),
    })
}
