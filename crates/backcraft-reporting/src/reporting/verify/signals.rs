//! Policy signal trace, state continuity and decision-source checks.

use super::Verifier;
use super::is_protection_signal;
use crate::contracts::{ModelLedger, PolicyProgram};
use std::collections::BTreeMap;

impl Verifier<'_> {
    pub(super) fn verify_policy_signal(
        &mut self,
        model: &ModelLedger,
        signal: &crate::contracts::SignalRecord,
        previous_state: Option<&[crate::contracts::NamedPolicyValue]>,
    ) {
        if signal.strategy != model.strategy.kind()
            || signal.policy_ref.as_ref() != model.strategy.policy_ref()
        {
            self.finding(format!(
                "{} signal {} does not match its model policy binding",
                model.model_id, signal.signal_id
            ));
            return;
        }
        let Ok(program) = model.strategy.program(&self.bundle.plan) else {
            return;
        };
        match (model.strategy.policy_ref(), &program, &signal.policy_trace) {
            (Some(_), PolicyProgram::Rules { program }, Some(trace)) => {
                let indicator_ids: Vec<_> = program
                    .indicators
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect();
                let state_ids: Vec<_> =
                    program.states.iter().map(|item| item.id.as_str()).collect();
                let matched_valid = trace
                    .matched_rule_id
                    .as_deref()
                    .is_none_or(|matched| program.rules.iter().any(|rule| rule.id == matched));
                if !matched_valid
                    || !exact_named_values(&signal.indicators.policy_values, &indicator_ids)
                    || !exact_named_values(&trace.state_before, &state_ids)
                    || !exact_named_values(&trace.state_after, &state_ids)
                {
                    self.finding(format!(
                        "{} signal {} has an invalid rules policy trace",
                        model.model_id, signal.signal_id
                    ));
                }
                self.verify_policy_trace_common(
                    model,
                    signal,
                    trace,
                    previous_state,
                    &program.states,
                );
            }
            _ => self.finding(format!(
                "{} signal {} has missing or unexpected policy trace data",
                model.model_id, signal.signal_id
            )),
        }
    }

    fn verify_policy_trace_common(
        &mut self,
        model: &ModelLedger,
        signal: &crate::contracts::SignalRecord,
        trace: &crate::contracts::PolicyTrace,
        previous_state: Option<&[crate::contracts::NamedPolicyValue]>,
        rules_states: &[crate::contracts::PolicyState],
    ) {
        let synthetic_exit = signal
            .reasons
            .contains(&crate::contracts::ReasonCode::ArtificialTerminalExit)
            || is_protection_signal(signal);
        let continuity_target = if synthetic_exit {
            &trace.state_after
        } else {
            &trace.state_before
        };
        let state_continuous = previous_state.is_none_or(|previous| {
            same_rules_state_values(previous, continuity_target, rules_states)
        });
        if !state_continuous {
            self.finding(format!(
                "{} signal {} policy state is not continuous",
                model.model_id, signal.signal_id
            ));
        }
    }

    pub(super) fn verify_signal_source(
        &mut self,
        model: &ModelLedger,
        signal: &crate::contracts::SignalRecord,
        observations: &BTreeMap<&str, &crate::contracts::CandleObservation>,
    ) {
        let is_protection = is_protection_signal(signal);
        let expected_interval = if is_protection {
            self.bundle.plan.spec.execution_resolution
        } else {
            self.bundle.plan.spec.decision_interval
        };
        let decision_bar = signal
            .source_bar_ids
            .last()
            .and_then(|id| observations.get(id.as_str()));
        if (is_protection && self.bundle.plan.spec.protection.is_none())
            || decision_bar.is_none_or(|observation| {
                observation.candle.market != model.market.code()
                    || observation.candle.interval != expected_interval
                    || !observation.candle.completed
                    || observation.candle.close_time_utc != signal.signal_time
                    || observation.candle.close_time_utc != signal.decision_available_at
                    || signal.context.accounting_event_time != signal.decision_available_at
            })
        {
            self.finding(format!(
                "{} signal {} decision source/time mismatch",
                model.model_id, signal.signal_id
            ));
        }
    }
}

fn exact_named_values(values: &[crate::contracts::NamedPolicyValue], expected: &[&str]) -> bool {
    values.len() == expected.len()
        && values
            .windows(2)
            .all(|pair| pair[0].id.as_str() < pair[1].id.as_str())
        && values.iter().all(|value| {
            value.value.is_finite() && expected.iter().any(|expected_id| value.id == *expected_id)
        })
}

#[allow(
    clippy::float_cmp,
    reason = "state continuity requires byte-stable deterministic replay values or exact episode reset to initial"
)]
fn same_rules_state_values(
    left: &[crate::contracts::NamedPolicyValue],
    right: &[crate::contracts::NamedPolicyValue],
    states: &[crate::contracts::PolicyState],
) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            if left.id != right.id {
                return false;
            }
            if left.value == right.value {
                return true;
            }
            states.iter().any(|slot| {
                slot.id == right.id
                    && slot.scope == crate::contracts::PolicyStateScope::Episode
                    && right.value == slot.initial
            })
        })
}
