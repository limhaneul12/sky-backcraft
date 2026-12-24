//! Compact policy DSL compiler, warmup extractor, role auto-binder, and static linter.
//!
//! Compiles a human- and agent-friendly [`CompactPolicySpec`] into a canonical,
//! validated [`PolicyDefinition`] with bounded tokenization, bounded recursive-descent
//! parsing, exact AST metrics, multi-timeframe/cross-market warmup extraction, and
//! deterministic static analysis warnings.

use backcraft_contracts::{
    BoolExpr, CandleInterval, CompareOp, ContentHash, LabError, MarketId, NumericExpr,
    POLICY_SCHEMA_VERSION, PolicyConditionRole, PolicyConditionRoleDeclaration, PolicyDefinition,
    PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyRule, PolicySignalExpiry,
    PolicyState, RulesProgram,
};
use rust_decimal::prelude::ToPrimitive;
use std::collections::BTreeSet;

pub use backcraft_contracts::{
    CompactIndicatorSpec, CompactPolicySpec, CompactRuleSpec, CompactStateSpec, CompiledAstMetrics,
    CompiledSourceWarmup, PolicyCompilePreviewReport, PolicyStaticWarning,
};

mod analysis;
mod indicators;
mod lexer;
mod lint;
mod parser;

use analysis::{compute_ast_metrics, compute_required_warmup};
use indicators::parse_indicator_expr;
use lint::run_static_linter;
use parser::{
    parse_bool_expression, parse_builtin_numeric_operand, parse_numeric_expression,
    parse_target_expression,
};

const MAX_EXPRESSION_TOKENS: usize = 512;
const MAX_RECURSION_DEPTH: usize = 12;
const MAX_EXPRESSION_BYTES: usize = 8 * 1024;

struct ParsedIndicator {
    id: String,
    kind: PolicyIndicatorKind,
    source_interval: Option<CandleInterval>,
    source_market: Option<MarketId>,
}

/// Compile a [`CompactPolicySpec`] into a canonical, validated [`PolicyDefinition`].
///
/// # Errors
/// Returns [`LabError::InvalidConfig`] on syntax errors, unknown identifiers,
/// invalid indicator arguments, or failed policy validation; returns
/// [`LabError::ResourceLimit`] when token count, recursion depth, AST size,
/// or window-slot ceilings are exceeded.
pub fn compile_compact_policy(
    spec: &CompactPolicySpec,
    decision_interval: Option<CandleInterval>,
) -> Result<PolicyCompilePreviewReport, LabError> {
    let mut parsed_indicators = Vec::with_capacity(spec.indicators.len());
    let mut indicator_ids = BTreeSet::new();
    for item in &spec.indicators {
        validate_dsl_identifier(&item.id, "indicator")?;
        if !indicator_ids.insert(item.id.clone()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate indicator id '{}'",
                item.id
            )));
        }
        let parsed = parse_indicator_expr(&item.id, &item.expr)?;
        parsed_indicators.push(parsed);
    }

    let mut state_ids = BTreeSet::new();
    for item in &spec.states {
        validate_dsl_identifier(&item.id, "state")?;
        if indicator_ids.contains(&item.id) {
            return Err(LabError::InvalidConfig(format!(
                "state id '{}' collides with an indicator id",
                item.id
            )));
        }
        if !state_ids.insert(item.id.clone()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate state id '{}'",
                item.id
            )));
        }
    }

    let states = spec
        .states
        .iter()
        .map(|item| {
            let ctx = format!("state:{}:next", item.id);
            let next = parse_numeric_expression(&item.next, &indicator_ids, &state_ids, &ctx)?;
            Ok(PolicyState {
                id: item.id.clone(),
                initial: item.initial,
                scope: item.scope,
                next,
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;

    let (rules, condition_roles) = compile_rules(&spec.rules, &indicator_ids, &state_ids)?;

    let fallback = parse_target_expression(&spec.fallback, &indicator_ids, &state_ids, "fallback")?;
    let signal_expiry = spec.signal_expiry.unwrap_or(PolicySignalExpiry::EndOfRange);

    let indicators = parsed_indicators
        .iter()
        .map(|parsed| PolicyIndicator {
            id: parsed.id.clone(),
            indicator: parsed.kind.clone(),
            source_interval: parsed.source_interval,
            source_market: parsed.source_market.clone(),
        })
        .collect();

    let program = RulesProgram {
        indicators,
        states,
        rules,
        fallback,
        signal_expiry,
        condition_roles,
    };

    let definition = PolicyDefinition {
        schema_version: POLICY_SCHEMA_VERSION.to_owned(),
        name: spec.name.clone(),
        description: spec.description.clone(),
        program: PolicyProgram::Rules { program },
    };
    definition.validate()?;

    let definition_digest = ContentHash::of_value(&definition)?;
    let PolicyProgram::Rules { ref program } = definition.program;

    let ast_metrics = compute_ast_metrics(program)?;
    let required_warmup = compute_required_warmup(&parsed_indicators, program, decision_interval)?;
    let static_warnings = run_static_linter(program, &spec.rules);

    Ok(PolicyCompilePreviewReport {
        definition,
        definition_digest,
        ast_metrics,
        required_warmup,
        static_warnings,
    })
}

fn compile_rules(
    compact_rules: &[CompactRuleSpec],
    indicator_ids: &BTreeSet<String>,
    state_ids: &BTreeSet<String>,
) -> Result<(Vec<PolicyRule>, Vec<PolicyConditionRoleDeclaration>), LabError> {
    let mut rules = Vec::with_capacity(compact_rules.len());
    let mut condition_roles = Vec::new();
    let mut rule_ids = BTreeSet::new();
    for item in compact_rules {
        if !rule_ids.insert(item.id.clone()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate rule id '{}'",
                item.id
            )));
        }
        let when_ctx = format!("rule:{}:when", item.id);
        let condition = parse_bool_expression(&item.when, indicator_ids, state_ids, &when_ctx)?;
        let target_ctx = format!("rule:{}:target", item.id);
        let target = parse_target_expression(&item.target, indicator_ids, state_ids, &target_ctx)?;
        if let Some(role) = item.role
            && role != PolicyConditionRole::Unspecified
        {
            condition_roles.push(bind_condition_role(&item.id, role, &condition)?);
        }
        rules.push(PolicyRule {
            id: item.id.clone(),
            condition,
            target,
        });
    }
    Ok((rules, condition_roles))
}

fn validate_dsl_identifier(id: &str, kind: &str) -> Result<(), LabError> {
    let valid_shape = (1..=64).contains(&id.len())
        && id.bytes().enumerate().all(|(idx, byte)| {
            if idx == 0 {
                byte.is_ascii_alphabetic() || byte == b'_'
            } else {
                byte.is_ascii_alphanumeric() || byte == b'_'
            }
        });
    if !valid_shape {
        return Err(LabError::InvalidConfig(format!(
            "{kind} id '{id}' must start with an ASCII letter or '_' and contain 1..=64 ASCII alphanumeric or '_' characters"
        )));
    }
    let lower = id.to_ascii_lowercase();
    if is_reserved_dsl_word(&lower) || parse_builtin_numeric_operand(&lower).is_some() {
        return Err(LabError::InvalidConfig(format!(
            "{kind} id '{id}' conflicts with a reserved DSL keyword or built-in operand"
        )));
    }
    Ok(())
}

fn is_reserved_dsl_word(lower: &str) -> bool {
    matches!(
        lower,
        "and"
            | "or"
            | "not"
            | "if"
            | "min"
            | "max"
            | "abs"
            | "clamp"
            | "hold"
            | "position"
            | "long"
            | "cash"
            | "in_position"
            | "is_long"
            | "is_cash"
            | "crosses_above"
            | "cross_above"
            | "crosses_below"
            | "cross_below"
    )
}

// ============================================================================
// Auto `condition_roles` path binder
// ============================================================================

fn bind_condition_role(
    rule_id: &str,
    role: PolicyConditionRole,
    condition: &BoolExpr,
) -> Result<PolicyConditionRoleDeclaration, LabError> {
    let root_path = format!("rule:{rule_id}:when");
    if role != PolicyConditionRole::EntryQuota {
        return Ok(PolicyConditionRoleDeclaration {
            ast_path: root_path,
            role,
        });
    }

    if is_entry_quota_expr(condition) {
        return Ok(PolicyConditionRoleDeclaration {
            ast_path: root_path,
            role,
        });
    }
    if let BoolExpr::And { conditions } = condition {
        let mut matches = conditions
            .iter()
            .enumerate()
            .filter(|(_, clause)| is_entry_quota_expr(clause))
            .map(|(idx, _)| idx);
        if let Some(first_idx) = matches.next() {
            if matches.next().is_some() {
                return Err(LabError::InvalidConfig(format!(
                    "rule '{rule_id}' with ENTRY_QUOTA role contains multiple `state < positive_int` clauses; isolate a single quota guard"
                )));
            }
            return Ok(PolicyConditionRoleDeclaration {
                ast_path: format!("{root_path}:and:{first_idx}"),
                role,
            });
        }
    }
    Err(LabError::InvalidConfig(format!(
        "rule '{rule_id}' with ENTRY_QUOTA role requires a `state < positive_integer` condition"
    )))
}

fn is_entry_quota_expr(expr: &BoolExpr) -> bool {
    matches!(
        expr,
        BoolExpr::Compare {
            comparison: CompareOp::Lt,
            left: NumericExpr::State { .. },
            right: NumericExpr::Constant { value },
        } if is_positive_exact_u32(*value)
    )
}

fn is_positive_exact_u32(value: f64) -> bool {
    value
        .to_u32()
        .is_some_and(|integer| integer > 0 && f64::from(integer).to_bits() == value.to_bits())
}

#[cfg(test)]
mod tests;
