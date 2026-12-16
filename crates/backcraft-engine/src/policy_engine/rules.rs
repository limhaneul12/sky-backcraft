//! Deterministic evaluator for frozen RULES policy programs.

mod condition_trace;
mod crosses;
mod expr;
mod indicators;
mod position;
#[cfg(test)]
mod tests;

use super::source_provenance::SourceProvenanceState;
use crate::evidence::EvidenceEvaluator;
use crate::strategy::PositionView;
use crate::strategy::indicators::finite;
use backcraft_contracts::policy::{
    NamedPolicyValue, PolicyConditionReason, PolicyConditionScope, PolicyConditionTrace,
    PolicyDefinition, PolicyEvidenceTrace, PolicyIndicatorSourceTrace, PolicyProgram,
    PolicySourceCaptureOrigin, PolicyStateScope, PolicyTarget, PolicyTrace, RulesProgram,
};
use backcraft_contracts::{
    CandleInterval, CandleObservation, CandleRecord, LabError, MarketId, PositionState,
    UtcTimestamp, VerifiedProviderCoverage, Weight,
};
use chrono::Timelike;
use condition_trace::ConditionTraceCollector;
use crosses::collect_all_crosses;
use expr::{eval_bool, eval_numeric, eval_target};
use indicators::{CandlePrices, IndicatorRuntime};
use position::{EpisodeAccountingState, EpisodePriceState};
use rust_decimal::{Decimal, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::str::FromStr;

#[derive(Debug, Clone)]
pub(super) struct RuleEvaluation {
    pub(super) decision_time: UtcTimestamp,
    pub(super) target: Weight,
    pub(super) trace: PolicyTrace,
    pub(super) indicator_values: Vec<NamedPolicyValue>,
    pub(super) completed_bars: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct RulesEvaluator {
    program: RulesProgram,
    market: MarketId,
    interval: CandleInterval,
    pub(super) warmup_bars: usize,
    pub(super) completed_bars: u64,
    last_close: Option<UtcTimestamp>,
    indicators: Vec<IndicatorRuntime>,
    state: BTreeMap<String, f64>,
    crosses: BTreeMap<String, CrossSample>,
    /// Latest warm value of each cross-interval indicator.
    cross_latest: BTreeMap<String, f64>,
    /// Last fed source close per cross-interval indicator (strict ordering).
    pub(super) cross_last_close: BTreeMap<String, UtcTimestamp>,
    requires_evidence: bool,
    /// Missing means a legacy checkpoint did not capture source provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_provenance: Option<BTreeMap<String, SourceProvenanceState>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_cash_close: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    episode_prices: Option<EpisodePriceState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    episode_accounting: Option<EpisodeAccountingState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_episode_opened_at: Option<UtcTimestamp>,
}

#[derive(Debug, Clone, Copy, Default)]
struct EvalAccountingValues {
    avg_entry_price: f64,
    avg_cost_price: f64,
    cost_basis_krw: f64,
    allocated_entry_fee_krw: f64,
    total_cost_basis_krw: f64,
    cost_return_bps: f64,
    gross_unrealized_pnl_krw: f64,
    net_unrealized_pnl_krw: f64,
    net_unrealized_return_bps: f64,
    liquidation_net_pnl_krw: f64,
    liquidation_net_return_bps: f64,
    round_trip_cost_krw: f64,
    round_trip_cost_bps: f64,
    episode_peak_close: f64,
    episode_trough_close: f64,
    peak_cost_return_bps: f64,
    cost_trailing_drawdown_bps: f64,
    peak_liquidation_net_pnl_krw: f64,
    peak_liquidation_return_bps: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct EvalExecutionValues {
    episode_fill_count: f64,
    last_fill_price: f64,
    seconds_since_last_fill: f64,
    move_since_last_fill_bps: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct CrossSample {
    previous: Option<(f64, f64)>,
    current: (f64, f64),
}

#[derive(Debug, Clone)]
struct EvalContext<'a> {
    indicators: &'a BTreeMap<String, f64>,
    state: &'a BTreeMap<String, f64>,
    actual_state: PositionState,
    actual_weight: f64,
    actual_qty: f64,
    held_bars: f64,
    held_seconds: f64,
    entry_price: f64,
    unrealized_return_bps: f64,
    trailing_drawdown_bps: f64,
    bar_range_bps: f64,
    bar_body_bps: f64,
    close_location: f64,
    execution: Option<EvalExecutionValues>,
    accounting: Option<EvalAccountingValues>,
    utc_hour: f64,
    utc_minute: f64,
    evidence_multiplier: f64,
    evidence_coverage: f64,
    crosses: &'a BTreeMap<String, CrossSample>,
}

impl RulesEvaluator {
    pub(super) fn new(
        definition: &PolicyDefinition,
        market: MarketId,
        interval: CandleInterval,
    ) -> Result<Self, LabError> {
        let warmup_bars = definition.decision_warmup_bars_for_market(&market, interval)?;
        let PolicyProgram::Rules { program } = &definition.program else {
            return Err(LabError::InvalidConfig(
                "rules evaluator requires a RULES policy definition".into(),
            ));
        };
        let indicators = program
            .indicators
            .iter()
            .map(|spec| IndicatorRuntime::new(spec, interval))
            .collect::<Vec<_>>();
        let source_provenance = Some(
            indicators
                .iter()
                .map(|indicator| {
                    (
                        indicator.id.clone(),
                        SourceProvenanceState::captured_from_evaluator_start(),
                    )
                })
                .collect(),
        );
        let state = program
            .states
            .iter()
            .map(|slot| (slot.id.clone(), slot.initial))
            .collect();
        Ok(Self {
            program: program.clone(),
            market,
            interval,
            warmup_bars,
            completed_bars: 0,
            last_close: None,
            indicators,
            state,
            crosses: BTreeMap::new(),
            cross_latest: BTreeMap::new(),
            cross_last_close: BTreeMap::new(),
            requires_evidence: definition.requires_evidence(),
            source_provenance,
            last_cash_close: None,
            episode_prices: None,
            episode_accounting: None,
            last_episode_opened_at: None,
        })
    }

    fn ensure_source_provenance(&mut self) {
        if self.source_provenance.is_none() {
            self.source_provenance = Some(
                self.indicators
                    .iter()
                    .map(|indicator| (indicator.id.clone(), SourceProvenanceState::not_captured()))
                    .collect(),
            );
        }
    }

    fn record_source_provenance(
        &mut self,
        indicator_id: &str,
        observation: &CandleObservation,
    ) -> Result<(), LabError> {
        self.ensure_source_provenance();
        let state = self
            .source_provenance
            .as_mut()
            .and_then(|states| states.get_mut(indicator_id))
            .ok_or_else(|| {
                LabError::Internal(format!(
                    "policy source provenance state is absent: {indicator_id}"
                ))
            })?;
        state.record(observation)
    }

    fn source_provenance_trace(&self) -> Result<Vec<PolicyIndicatorSourceTrace>, LabError> {
        self.indicators
            .iter()
            .map(|indicator| {
                let required_warmup_bars = u64::try_from(indicator.kind_warmup).map_err(|_| {
                    LabError::ResourceLimit(
                        "policy indicator warmup exceeds provenance counter capacity".into(),
                    )
                })?;
                let state = self
                    .source_provenance
                    .as_ref()
                    .and_then(|states| states.get(&indicator.id));
                Ok(PolicyIndicatorSourceTrace {
                    indicator_id: indicator.id.clone(),
                    source_market: indicator.source_market.clone(),
                    source_interval: indicator.source_interval,
                    required_warmup_bars,
                    capture_origin: state.map_or(PolicySourceCaptureOrigin::NotCaptured, |state| {
                        state.capture_origin
                    }),
                    capture_anchor: state.and_then(|state| state.capture_anchor.clone()),
                    captured_count: state.map_or(0, |state| state.captured_count),
                    recent_refs: state.map_or_else(Vec::new, |state| state.recent_refs.clone()),
                    rolling_digest: state.and_then(|state| state.rolling_digest.clone()),
                })
            })
            .collect()
    }

    /// External indicator sources: `(indicator id, interval, kind warmup)` triples
    /// whose stream differs from the decision stream.
    pub(super) fn source_indicators(&self) -> Vec<(String, CandleInterval, usize)> {
        self.indicators
            .iter()
            .filter(|indicator| !indicator.is_decision_stream(&self.market, self.interval))
            .map(|indicator| {
                (
                    indicator.id.clone(),
                    indicator.source_interval,
                    indicator.kind_warmup,
                )
            })
            .collect()
    }

    /// External indicator sources: `(indicator id, effective market, interval, kind warmup)`
    /// tuples whose stream differs from the decision `(market, interval)`.
    pub(super) fn cross_source_indicators(&self) -> Vec<(String, MarketId, CandleInterval, usize)> {
        self.indicators
            .iter()
            .filter(|indicator| !indicator.is_decision_stream(&self.market, self.interval))
            .map(|indicator| {
                (
                    indicator.id.clone(),
                    indicator.effective_market(&self.market).clone(),
                    indicator.source_interval,
                    indicator.kind_warmup,
                )
            })
            .collect()
    }

    /// Feed one completed source bar to one cross-interval indicator using
    /// the default dense-observation contract.
    /// # Errors
    /// Propagates source validation failures.
    pub(super) fn observe_source(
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

    /// Feed one completed source bar to one cross-interval indicator.
    ///
    /// Causal alignment is enforced here: the bar must belong to the
    /// indicator's declared source interval, be completed, and close strictly
    /// after the previously fed bar unless that gap is covered by verified
    /// provider evidence.
    /// # Errors
    /// Rejects unknown ids, decision-stream ids, foreign bars, incomplete or
    /// misaligned bars, regressions and corrupt OHLC relations.
    pub(super) fn observe_source_with_provider_coverage(
        &mut self,
        id: &str,
        observation: &CandleObservation,
        coverage: &VerifiedProviderCoverage,
    ) -> Result<(), LabError> {
        let Some(index) = self
            .indicators
            .iter()
            .position(|indicator| indicator.id == id)
        else {
            return Err(LabError::InvalidConfig(format!(
                "unknown policy indicator {id}"
            )));
        };
        let indicator = &self.indicators[index];
        let source = indicator.source_interval;
        let source_market = indicator.effective_market(&self.market);
        if indicator.is_decision_stream(&self.market, self.interval) {
            return Err(LabError::InvalidConfig(format!(
                "indicator {id} reads the decision stream; feed it through observe"
            )));
        }
        let candle = &observation.candle;
        if !is_contiguous_stream_bar(
            candle,
            source_market,
            source,
            self.cross_last_close.get(id).copied(),
            coverage,
        ) {
            return Err(LabError::DataGap(format!(
                "policy source {id} requires contiguous completed {} {source:?} bars closing forward",
                source_market.code()
            )));
        }
        validate_ohlc(candle)?;
        let prices = CandlePrices::from_observation(observation)?;
        let indicator = &mut self.indicators[index];
        if let Some(value) = indicator.update(observation, &prices, source)? {
            self.cross_latest.insert(id.to_string(), value);
        }
        self.record_source_provenance(id, observation)?;
        self.cross_last_close
            .insert(id.to_string(), candle.close_time_utc);
        Ok(())
    }

    /// Evaluate one actual decision bar under the default dense-observation
    /// contract.
    /// # Errors
    /// Propagates observation validation failures.
    #[allow(
        clippy::large_types_passed_by_value,
        reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
    )]
    pub(super) fn observe(
        &mut self,
        observation: &CandleObservation,
        position: PositionView,
        evidence: Option<&EvidenceEvaluator>,
    ) -> Result<Option<RuleEvaluation>, LabError> {
        self.observe_with_provider_coverage(
            observation,
            position,
            evidence,
            &VerifiedProviderCoverage::empty(),
        )
    }

    /// Evaluate one actual decision bar, allowing time gaps only where
    /// verified provider evidence covers the exact missing open-time range.
    ///
    /// # Errors
    /// Rejects uncovered or malformed observations and invalid policy state.
    #[allow(
        clippy::large_types_passed_by_value,
        reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
    )]
    pub(super) fn observe_with_provider_coverage(
        &mut self,
        observation: &CandleObservation,
        position: PositionView,
        evidence: Option<&EvidenceEvaluator>,
        coverage: &VerifiedProviderCoverage,
    ) -> Result<Option<RuleEvaluation>, LabError> {
        self.validate_observation(observation, coverage)?;
        let prices = CandlePrices::from_observation(observation)?;
        let values = self.update_decision_indicators(observation, &prices)?;
        self.completed_bars = self.completed_bars.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("policy completed-bar counter overflow".into())
        })?;
        self.last_close = Some(observation.candle.close_time_utc);
        if values.len() != self.indicators.len() {
            if position.actual_qty.get().is_zero() {
                self.last_cash_close = Some(prices.close);
                self.episode_prices = None;
                self.episode_accounting = None;
                self.last_episode_opened_at = None;
                self.reset_episode_state_slots();
            }
            return Ok(None);
        }
        self.evaluate_ready_observation(observation, &prices, position, evidence, &values)
    }

    #[allow(
        clippy::large_types_passed_by_value,
        reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
    )]
    fn evaluate_ready_observation(
        &mut self,
        observation: &CandleObservation,
        prices: &CandlePrices,
        position: PositionView,
        evidence: Option<&EvidenceEvaluator>,
        values: &BTreeMap<String, f64>,
    ) -> Result<Option<RuleEvaluation>, LabError> {
        let (multiplier, coverage, evidence_trace) =
            self.evidence_values(observation.candle.close_time_utc, evidence)?;
        let actual_state = position.state(observation.candle.close_time_utc)?;
        let (entry_price, unrealized_return_bps, trailing_drawdown_bps) =
            self.update_position_prices(prices.close, position, actual_state)?;
        let accounting = self.update_episode_accounting(prices.close, position, actual_state)?;
        let (bar_range_bps, bar_body_bps, close_location) = prices.microstructure_metrics()?;
        let execution =
            self.update_episode_execution(observation, position, actual_state, prices.close)?;
        let actual_weight =
            nonnegative_decimal_f64(position.actual_weight.get(), "policy actual weight")?;
        let actual_qty = nonnegative_decimal_f64(position.actual_qty.get(), "policy actual qty")?;
        let held_bars = u32::try_from(position.held_decision_bars.unwrap_or(0))
            .map(f64::from)
            .map_err(|_| LabError::ResourceLimit("policy held bars exceed u32".into()))?;
        finite(held_bars, "policy held bars")?;
        let held_seconds = Self::held_seconds(
            actual_state,
            position.episode_opened_at,
            observation.candle.close_time_utc,
        )?;
        let utc_hour = f64::from(observation.candle.close_time_utc.0.hour());
        let utc_minute = f64::from(observation.candle.close_time_utc.0.minute());

        self.reset_episode_scoped_states(actual_state, position.episode_opened_at);

        let before = self.state.clone();
        let base = EvalContext {
            indicators: values,
            state: &before,
            actual_state,
            actual_weight,
            actual_qty,
            held_bars,
            held_seconds,
            entry_price,
            unrealized_return_bps,
            trailing_drawdown_bps,
            bar_range_bps,
            bar_body_bps,
            close_location,
            execution,
            accounting,
            utc_hour,
            utc_minute,
            evidence_multiplier: multiplier,
            evidence_coverage: coverage,
            crosses: &self.crosses,
        };
        let next_crosses = collect_all_crosses(&self.program, &base, &self.crosses)?;
        let context = EvalContext {
            crosses: &next_crosses,
            ..base
        };
        let (after, working_state, state_trace) = self.evaluate_next_state(&context)?;
        let rules_context = EvalContext {
            state: &working_state,
            ..context
        };
        let (matched_rule_id, target_value, rule_trace) =
            self.evaluate_rules_with_trace(&rules_context)?;
        let condition_trace = state_trace
            .into_iter()
            .chain(rule_trace)
            .collect::<Vec<_>>();
        finite(target_value, "policy target")?;
        let target_decimal = Decimal::from_str(&target_value.to_string()).map_err(|error| {
            LabError::InvalidConfig(format!("policy target conversion: {error}"))
        })?;
        let target = Weight::new(target_decimal)?;
        if self.completed_bars < self.warmup_bars as u64 {
            self.state = after;
            self.crosses = next_crosses;
            return Ok(None);
        }
        let state_after = named_values(&after);
        self.state = after;
        self.crosses = next_crosses;
        let source_provenance = self.source_provenance_trace()?;
        Ok(Some(RuleEvaluation {
            decision_time: observation.candle.close_time_utc,
            target,
            trace: PolicyTrace {
                matched_rule_id,
                state_before: named_values(&before),
                state_after,
                evidence: evidence_trace,
                condition_trace: Some(condition_trace),
                source_provenance: Some(source_provenance),
            },
            indicator_values: named_values(values),
            completed_bars: self.completed_bars,
        }))
    }

    fn reset_episode_state_slots(&mut self) {
        for slot in &self.program.states {
            if slot.scope == PolicyStateScope::Episode {
                self.state.insert(slot.id.clone(), slot.initial);
            }
        }
    }

    fn reset_episode_scoped_states(
        &mut self,
        actual_state: PositionState,
        episode_opened_at: Option<UtcTimestamp>,
    ) {
        let has_episode_states = self
            .program
            .states
            .iter()
            .any(|slot| slot.scope == PolicyStateScope::Episode);
        if has_episode_states {
            if actual_state == PositionState::Cash
                || self.last_episode_opened_at != episode_opened_at
            {
                self.reset_episode_state_slots();
            }
            self.last_episode_opened_at = match actual_state {
                PositionState::Cash => None,
                PositionState::Long => episode_opened_at,
            };
        }
    }

    #[expect(
        clippy::type_complexity,
        reason = "returns (state_after, working_state_for_rules, condition_trace)"
    )]
    fn evaluate_next_state(
        &self,
        context: &EvalContext<'_>,
    ) -> Result<
        (
            BTreeMap<String, f64>,
            BTreeMap<String, f64>,
            Vec<PolicyConditionTrace>,
        ),
        LabError,
    > {
        let mut working_state = context.state.clone();
        let mut after = BTreeMap::new();
        let mut condition_trace = Vec::new();
        for slot in &self.program.states {
            let mut collector = ConditionTraceCollector::new(
                PolicyConditionScope::StateTransition {
                    state_id: slot.id.clone(),
                },
                &[],
            );
            let slot_context = EvalContext {
                state: &working_state,
                ..context.clone()
            };
            let raw_value = eval_numeric(
                &slot.next,
                &slot_context,
                &format!("state:{}:next", slot.id),
                Some(&mut collector),
            )?;
            finite(raw_value, "policy next state")?;
            let value = if slot.scope == PolicyStateScope::Episode
                && context.actual_state == PositionState::Cash
            {
                slot.initial
            } else {
                raw_value
            };
            if slot.scope == PolicyStateScope::Episode {
                working_state.insert(slot.id.clone(), value);
            }
            after.insert(slot.id.clone(), value);
            condition_trace.extend(collector.entries);
        }
        Ok((after, working_state, condition_trace))
    }

    fn evaluate_rules_with_trace(
        &self,
        context: &EvalContext<'_>,
    ) -> Result<(Option<String>, f64, Vec<PolicyConditionTrace>), LabError> {
        let mut matched_rule_id = None;
        let mut selected = None;
        let mut selected_rule_index = None;
        let mut condition_trace = Vec::new();
        for (index, rule) in self.program.rules.iter().enumerate() {
            let path = format!("rule:{}", rule.id);
            let condition_path = format!("{path}:when");
            let mut collector = ConditionTraceCollector::new(
                PolicyConditionScope::RuleCondition {
                    rule_id: rule.id.clone(),
                },
                &self.program.condition_roles,
            );
            let matched = eval_bool(
                &rule.condition,
                context,
                &condition_path,
                Some(&mut collector),
            )?;
            condition_trace.extend(collector.entries);
            if matched {
                matched_rule_id = Some(rule.id.clone());
                let mut target_collector = ConditionTraceCollector::new(
                    PolicyConditionScope::RuleTarget {
                        rule_id: rule.id.clone(),
                    },
                    &[],
                );
                selected = Some(eval_target(
                    &rule.target,
                    context,
                    &format!("{path}:target"),
                    Some(&mut target_collector),
                )?);
                condition_trace.extend(target_collector.entries);
                selected_rule_index = Some(index);
                break;
            }
            Self::append_target_guard_not_evaluated(
                &rule.target,
                PolicyConditionScope::RuleTarget {
                    rule_id: rule.id.clone(),
                },
                &format!("{path}:target"),
                PolicyConditionReason::RuleNotMatched,
                &mut condition_trace,
            );
        }
        self.append_traces_skipped_after_rule_match(selected_rule_index, &mut condition_trace);
        let target_value = if let Some(value) = selected {
            value
        } else {
            let mut fallback_collector =
                ConditionTraceCollector::new(PolicyConditionScope::FallbackTarget, &[]);
            let value = eval_target(
                &self.program.fallback,
                context,
                "fallback",
                Some(&mut fallback_collector),
            )?;
            condition_trace.extend(fallback_collector.entries);
            value
        };
        Ok((matched_rule_id, target_value, condition_trace))
    }

    fn append_traces_skipped_after_rule_match(
        &self,
        selected_rule_index: Option<usize>,
        trace: &mut Vec<PolicyConditionTrace>,
    ) {
        let Some(index) = selected_rule_index else {
            return;
        };
        for rule in &self.program.rules[index + 1..] {
            let condition_path = format!("rule:{}:when", rule.id);
            let mut collector = ConditionTraceCollector::new(
                PolicyConditionScope::RuleCondition {
                    rule_id: rule.id.clone(),
                },
                &self.program.condition_roles,
            );
            collector.mark_not_evaluated(
                &rule.condition,
                &condition_path,
                PolicyConditionReason::PriorRuleMatched,
            );
            trace.extend(collector.entries);
            Self::append_target_guard_not_evaluated(
                &rule.target,
                PolicyConditionScope::RuleTarget {
                    rule_id: rule.id.clone(),
                },
                &format!("rule:{}:target", rule.id),
                PolicyConditionReason::PriorRuleMatched,
                trace,
            );
        }
        Self::append_target_guard_not_evaluated(
            &self.program.fallback,
            PolicyConditionScope::FallbackTarget,
            "fallback",
            PolicyConditionReason::PriorRuleMatched,
            trace,
        );
    }

    fn append_target_guard_not_evaluated(
        target: &PolicyTarget,
        scope: PolicyConditionScope,
        ast_path: &str,
        reason: PolicyConditionReason,
        trace: &mut Vec<PolicyConditionTrace>,
    ) {
        let mut collector = ConditionTraceCollector::new(scope, &[]);
        collector.mark_target_not_evaluated(target, ast_path, reason);
        trace.extend(collector.entries);
    }

    pub(super) fn signal_expiry_bars(&self) -> Option<u32> {
        match self.program.signal_expiry {
            backcraft_contracts::policy::PolicySignalExpiry::EndOfRange => None,
            backcraft_contracts::policy::PolicySignalExpiry::DecisionBars { bars } => Some(bars),
        }
    }

    fn evidence_values(
        &self,
        at: UtcTimestamp,
        evidence: Option<&EvidenceEvaluator>,
    ) -> Result<(f64, f64, Option<PolicyEvidenceTrace>), LabError> {
        if !self.requires_evidence {
            return Ok((0.0, 0.0, None));
        }
        let evaluator = evidence.ok_or_else(|| {
            LabError::BlockedEvidence("custom policy requires frozen Evidence input".into())
        })?;
        let one = Weight::new(Decimal::ONE)?;
        let effect = evaluator.effect(&self.market, at, one, false)?;
        let multiplier = nonnegative_decimal_f64(effect.final_target.get(), "evidence multiplier")?;
        let coverage = if effect.coverage_available { 1.0 } else { 0.0 };
        Ok((
            multiplier,
            coverage,
            Some(PolicyEvidenceTrace {
                policy: effect.policy,
                snapshot_id: effect.snapshot_id,
                used_at: effect.used_at,
                eligible: effect.eligible,
                coverage_available: effect.coverage_available,
                multiplier: effect.final_target,
            }),
        ))
    }

    fn validate_observation(
        &self,
        observation: &CandleObservation,
        coverage: &VerifiedProviderCoverage,
    ) -> Result<(), LabError> {
        let candle = &observation.candle;
        if !is_contiguous_stream_bar(
            candle,
            &self.market,
            self.interval,
            self.last_close,
            coverage,
        ) {
            return Err(LabError::DataGap(
                "policy requires contiguous completed bars for its market and interval".into(),
            ));
        }
        validate_ohlc(candle)
    }
}

/// One completed, aligned bar of exactly `(market, interval)` whose open follows
/// `previous_close` directly or across a gap covered by verified provider evidence.
fn is_contiguous_stream_bar(
    candle: &CandleRecord,
    market: &MarketId,
    interval: CandleInterval,
    previous_close: Option<UtcTimestamp>,
    coverage: &VerifiedProviderCoverage,
) -> bool {
    candle.market == market.code()
        && candle.interval == interval
        && candle.completed
        && candle.open_time_utc.0.timestamp_subsec_nanos() == 0
        && candle.close_time_utc.0.timestamp_subsec_nanos() == 0
        && candle
            .open_time_utc
            .0
            .timestamp()
            .rem_euclid(interval.duration().num_seconds())
            == 0
        && candle.close_time_utc.0 - candle.open_time_utc.0 == interval.duration()
        && previous_close.is_none_or(|previous| {
            coverage.covers(market, interval, previous, candle.open_time_utc)
        })
}

fn validate_ohlc(candle: &CandleRecord) -> Result<(), LabError> {
    if candle.high < candle.open
        || candle.high < candle.close
        || candle.low > candle.open
        || candle.low > candle.close
        || candle.high < candle.low
    {
        return Err(LabError::DataCorrupt("invalid policy OHLC relation".into()));
    }
    Ok(())
}

fn nonnegative_decimal_f64(value: Decimal, label: &str) -> Result<f64, LabError> {
    let value = value.to_f64().ok_or_else(|| {
        LabError::DataCorrupt(format!("{label} cannot be represented as finite f64"))
    })?;
    finite(value, label)?;
    if value < 0.0 {
        return Err(LabError::DataCorrupt(format!(
            "{label} must be nonnegative"
        )));
    }
    Ok(value)
}

fn signed_decimal_f64(value: Decimal, label: &str) -> Result<f64, LabError> {
    let value = value.to_f64().ok_or_else(|| {
        LabError::DataCorrupt(format!("{label} cannot be represented as finite f64"))
    })?;
    finite(value, label)?;
    Ok(value)
}

fn named_values(values: &BTreeMap<String, f64>) -> Vec<NamedPolicyValue> {
    values
        .iter()
        .map(|(id, value)| NamedPolicyValue {
            id: id.clone(),
            value: *value,
        })
        .collect()
}
