//! Static linter: deterministic warnings for unused indicators and states, shadowed
//! exits and constant-folded tautologies.

use super::{CompactRuleSpec, PolicyStaticWarning};
use backcraft_contracts::{
    BoolExpr, CompareOp, NumericExpr, PolicyConditionRole, PolicyRule, PolicyTarget, PositionState,
    RulesProgram,
};
use std::collections::BTreeSet;

// ============================================================================
// Static linter
// ============================================================================

pub(super) fn run_static_linter(
    program: &RulesProgram,
    compact_rules: &[CompactRuleSpec],
) -> Vec<PolicyStaticWarning> {
    let mut warnings = Vec::new();
    let mut used_indicators = BTreeSet::<String>::new();
    let mut used_states = BTreeSet::<String>::new();

    for state in &program.states {
        collect_numeric_refs(
            &state.next,
            &mut used_indicators,
            &mut used_states,
            Some(&state.id),
        );
    }
    for rule in &program.rules {
        collect_bool_refs(
            &rule.condition,
            &mut used_indicators,
            &mut used_states,
            None,
        );
        if let PolicyTarget::Weight { value } = &rule.target {
            collect_numeric_refs(value, &mut used_indicators, &mut used_states, None);
        }
    }
    if let PolicyTarget::Weight { value } = &program.fallback {
        collect_numeric_refs(value, &mut used_indicators, &mut used_states, None);
    }

    for indicator in &program.indicators {
        if !used_indicators.contains(&indicator.id) {
            warnings.push(PolicyStaticWarning {
                code: "UNUSED_INDICATOR".into(),
                path: format!("indicator:{}", indicator.id),
                message: format!(
                    "declared indicator '{}' is never referenced by any state, rule, or fallback",
                    indicator.id
                ),
            });
        }
    }

    for state in &program.states {
        if !used_states.contains(&state.id) {
            warnings.push(PolicyStaticWarning {
                code: "UNUSED_STATE".into(),
                path: format!("state:{}", state.id),
                message: format!(
                    "declared state '{}' is never read by any rule, fallback, or other state",
                    state.id
                ),
            });
        }
    }

    let mut earlier_unguarded_entry: Option<&str> = None;
    for (idx, rule) in program.rules.iter().enumerate() {
        let role = compact_rules.get(idx).and_then(|spec| spec.role);
        let is_exit = is_exit_rule(rule, role);
        let is_entry = is_entry_rule(rule, role, is_exit);

        if is_exit && let Some(entry_id) = earlier_unguarded_entry {
            warnings.push(PolicyStaticWarning {
                code: "EXIT_SHADOWED_BY_EARLIER_RULE".into(),
                path: format!("rule:{}", rule.id),
                message: format!(
                    "exit rule '{}' appears after earlier entry rule '{}' which does not guard on `position == CASH`; place exit rules first or add `position == CASH` to '{}'",
                    rule.id, entry_id, entry_id
                ),
            });
        }

        if is_entry
            && earlier_unguarded_entry.is_none()
            && !condition_requires_position(&rule.condition, PositionState::Cash)
        {
            earlier_unguarded_entry = Some(rule.id.as_str());
        }

        match try_eval_const_bool(&rule.condition) {
            Some(true) if idx + 1 < program.rules.len() => {
                warnings.push(PolicyStaticWarning {
                    code: "TAUTOLOGICAL_RULE_SHADOWS_LATER_RULES".into(),
                    path: format!("rule:{}", rule.id),
                    message: format!(
                        "rule '{}' condition is statically always true and shadows {} subsequent rule(s)",
                        rule.id,
                        program.rules.len() - idx - 1
                    ),
                });
            }
            Some(false) => {
                warnings.push(PolicyStaticWarning {
                    code: "UNREACHABLE_RULE".into(),
                    path: format!("rule:{}", rule.id),
                    message: format!(
                        "rule '{}' condition is statically always false and will never trigger",
                        rule.id
                    ),
                });
            }
            _ => {}
        }
    }

    warnings
}

fn is_exit_rule(rule: &PolicyRule, condition_role: Option<PolicyConditionRole>) -> bool {
    if condition_role == Some(PolicyConditionRole::Exit) {
        return true;
    }
    match &rule.target {
        PolicyTarget::Weight { value } => try_eval_const_num(value).is_some_and(|w| w <= 0.0),
        PolicyTarget::Hold => false,
    }
}

fn is_entry_rule(
    rule: &PolicyRule,
    condition_role: Option<PolicyConditionRole>,
    is_exit: bool,
) -> bool {
    if is_exit {
        return false;
    }
    if matches!(
        condition_role,
        Some(PolicyConditionRole::Entry | PolicyConditionRole::EntryQuota)
    ) {
        return true;
    }
    match &rule.target {
        PolicyTarget::Hold => false,
        PolicyTarget::Weight { value } => try_eval_const_num(value).is_none_or(|w| w > 0.0),
    }
}

fn condition_requires_position(expr: &BoolExpr, required: PositionState) -> bool {
    match expr {
        BoolExpr::PositionIs { state } => *state == required,
        BoolExpr::And { conditions } => conditions
            .iter()
            .any(|clause| condition_requires_position(clause, required)),
        BoolExpr::Or { conditions } => {
            !conditions.is_empty()
                && conditions
                    .iter()
                    .all(|clause| condition_requires_position(clause, required))
        }
        BoolExpr::Not { condition } => {
            matches!(condition.as_ref(), BoolExpr::PositionIs { state } if *state != required)
        }
        BoolExpr::Compare { .. }
        | BoolExpr::CrossesAbove { .. }
        | BoolExpr::CrossesBelow { .. } => false,
    }
}

fn collect_numeric_refs(
    expr: &NumericExpr,
    indicators: &mut BTreeSet<String>,
    states: &mut BTreeSet<String>,
    ignore_self_state: Option<&str>,
) {
    match expr {
        NumericExpr::Indicator { id } => {
            indicators.insert(id.clone());
        }
        NumericExpr::State { id } => {
            if ignore_self_state != Some(id.as_str()) {
                states.insert(id.clone());
            }
        }
        NumericExpr::Add { left, right }
        | NumericExpr::Sub { left, right }
        | NumericExpr::Mul { left, right }
        | NumericExpr::Div { left, right }
        | NumericExpr::Min { left, right }
        | NumericExpr::Max { left, right } => {
            collect_numeric_refs(left, indicators, states, ignore_self_state);
            collect_numeric_refs(right, indicators, states, ignore_self_state);
        }
        NumericExpr::Abs { value } => {
            collect_numeric_refs(value, indicators, states, ignore_self_state);
        }
        NumericExpr::Clamp { value, min, max } => {
            collect_numeric_refs(value, indicators, states, ignore_self_state);
            collect_numeric_refs(min, indicators, states, ignore_self_state);
            collect_numeric_refs(max, indicators, states, ignore_self_state);
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            collect_bool_refs(condition, indicators, states, ignore_self_state);
            collect_numeric_refs(then_value, indicators, states, ignore_self_state);
            collect_numeric_refs(else_value, indicators, states, ignore_self_state);
        }
        _ => {}
    }
}

fn collect_bool_refs(
    expr: &BoolExpr,
    indicators: &mut BTreeSet<String>,
    states: &mut BTreeSet<String>,
    ignore_self_state: Option<&str>,
) {
    match expr {
        BoolExpr::Compare { left, right, .. }
        | BoolExpr::CrossesAbove { left, right }
        | BoolExpr::CrossesBelow { left, right } => {
            collect_numeric_refs(left, indicators, states, ignore_self_state);
            collect_numeric_refs(right, indicators, states, ignore_self_state);
        }
        BoolExpr::And { conditions } | BoolExpr::Or { conditions } => {
            for condition in conditions {
                collect_bool_refs(condition, indicators, states, ignore_self_state);
            }
        }
        BoolExpr::Not { condition } => {
            collect_bool_refs(condition, indicators, states, ignore_self_state);
        }
        BoolExpr::PositionIs { .. } => {}
    }
}

fn try_eval_const_num(expr: &NumericExpr) -> Option<f64> {
    let value = match expr {
        NumericExpr::Constant { value } => *value,
        NumericExpr::Add { left, right } => try_eval_const_num(left)? + try_eval_const_num(right)?,
        NumericExpr::Sub { left, right } => try_eval_const_num(left)? - try_eval_const_num(right)?,
        NumericExpr::Mul { left, right } => try_eval_const_num(left)? * try_eval_const_num(right)?,
        NumericExpr::Div { left, right } => {
            let denom = try_eval_const_num(right)?;
            if denom == 0.0 {
                return None;
            }
            try_eval_const_num(left)? / denom
        }
        NumericExpr::Min { left, right } => {
            try_eval_const_num(left)?.min(try_eval_const_num(right)?)
        }
        NumericExpr::Max { left, right } => {
            try_eval_const_num(left)?.max(try_eval_const_num(right)?)
        }
        NumericExpr::Abs { value } => try_eval_const_num(value)?.abs(),
        NumericExpr::Clamp { value, min, max } => {
            let v = try_eval_const_num(value)?;
            let lo = try_eval_const_num(min)?;
            let hi = try_eval_const_num(max)?;
            if lo > hi {
                return None;
            }
            v.clamp(lo, hi)
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            if try_eval_const_bool(condition)? {
                try_eval_const_num(then_value)?
            } else {
                try_eval_const_num(else_value)?
            }
        }
        _ => return None,
    };
    value.is_finite().then_some(value)
}

#[allow(clippy::float_cmp)]
fn try_eval_const_bool(expr: &BoolExpr) -> Option<bool> {
    match expr {
        BoolExpr::Compare {
            comparison,
            left,
            right,
        } => {
            let lhs = try_eval_const_num(left)?;
            let rhs = try_eval_const_num(right)?;
            Some(match comparison {
                CompareOp::Gt => lhs > rhs,
                CompareOp::Gte => lhs >= rhs,
                CompareOp::Lt => lhs < rhs,
                CompareOp::Lte => lhs <= rhs,
                CompareOp::Eq => lhs == rhs,
            })
        }
        BoolExpr::And { conditions } => {
            let mut all_true = true;
            for condition in conditions {
                match try_eval_const_bool(condition) {
                    Some(false) => return Some(false),
                    Some(true) => {}
                    None => all_true = false,
                }
            }
            all_true.then_some(true)
        }
        BoolExpr::Or { conditions } => {
            let mut has_long = false;
            let mut has_cash = false;
            let mut all_false = true;
            for condition in conditions {
                if matches!(
                    condition,
                    BoolExpr::PositionIs {
                        state: PositionState::Long
                    }
                ) {
                    has_long = true;
                }
                if matches!(
                    condition,
                    BoolExpr::PositionIs {
                        state: PositionState::Cash
                    }
                ) {
                    has_cash = true;
                }
                match try_eval_const_bool(condition) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => all_false = false,
                }
            }
            if has_long && has_cash {
                return Some(true);
            }
            all_false.then_some(false)
        }
        BoolExpr::Not { condition } => try_eval_const_bool(condition).map(|value| !value),
        BoolExpr::CrossesAbove { .. }
        | BoolExpr::CrossesBelow { .. }
        | BoolExpr::PositionIs { .. } => None,
    }
}
