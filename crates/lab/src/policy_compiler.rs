//! Compact policy DSL compiler, warmup extractor, role auto-binder, and static linter.
//!
//! Compiles a human- and agent-friendly [`CompactPolicySpec`] into a canonical,
//! validated [`PolicyDefinition`] with bounded tokenization, bounded recursive-descent
//! parsing, exact AST metrics, multi-timeframe/cross-market warmup extraction, and
//! deterministic static analysis warnings.

use crate::contracts::{
    BoolExpr, CandleInterval, CompareOp, ContentHash, LabError, MarketId, NumericExpr,
    POLICY_SCHEMA_VERSION, PolicyConditionRole, PolicyConditionRoleDeclaration, PolicyDefinition,
    PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyRule, PolicySignalExpiry,
    PolicyState, PolicyStateScope, PolicyTarget, PositionState, RulesProgram,
};
use rust_decimal::prelude::ToPrimitive;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const MAX_EXPRESSION_TOKENS: usize = 512;
const MAX_RECURSION_DEPTH: usize = 12;
const MAX_EXPRESSION_BYTES: usize = 8 * 1024;

/// Compact indicator specification using expression syntax such as
/// `ema(close, 20, interval=h1)` or `rsi(14, market=KRW-BTC)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactIndicatorSpec {
    pub id: String,
    pub expr: String,
}

/// Compact state slot specification with a numeric expression for `next`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactStateSpec {
    pub id: String,
    pub initial: f64,
    #[serde(default)]
    pub scope: PolicyStateScope,
    pub next: String,
}

/// Compact ordered rule specification with optional semantic condition role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactRuleSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<PolicyConditionRole>,
    pub when: String,
    pub target: String,
}

/// Compact Policy DSL specification compiled into a canonical [`PolicyDefinition`].
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactPolicySpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub indicators: Vec<CompactIndicatorSpec>,
    #[serde(default)]
    pub states: Vec<CompactStateSpec>,
    pub rules: Vec<CompactRuleSpec>,
    pub fallback: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_expiry: Option<PolicySignalExpiry>,
}

/// Exact structural AST metrics computed over the compiled rules program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompiledAstMetrics {
    pub node_count: usize,
    pub max_depth: usize,
    pub indicator_count: usize,
    pub state_count: usize,
    pub rule_count: usize,
    pub window_slots: usize,
}

/// Required completed-bar warmup for one source candle stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompiledSourceWarmup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market: Option<MarketId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_interval: Option<CandleInterval>,
    pub warmup_bars: usize,
}

/// Non-fatal static analysis finding detected on a compiled rules policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyStaticWarning {
    pub code: String,
    pub path: String,
    pub message: String,
}

/// Compiled canonical policy definition plus digest, AST metrics, warmup, and lint warnings.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyCompilePreviewReport {
    pub definition: PolicyDefinition,
    pub definition_digest: ContentHash,
    pub ast_metrics: CompiledAstMetrics,
    pub required_warmup: Vec<CompiledSourceWarmup>,
    pub static_warnings: Vec<PolicyStaticWarning>,
}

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
    let PolicyProgram::Rules { ref program } = definition.program else {
        return Err(LabError::Internal(
            "compiled compact policy was not a rules program".into(),
        ));
    };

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
// Indicator expression parser
// ============================================================================

fn parse_indicator_expr(id: &str, expr: &str) -> Result<ParsedIndicator, LabError> {
    let trimmed = expr.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_EXPRESSION_BYTES {
        return Err(LabError::InvalidConfig(format!(
            "indicator '{id}' expression must be non-empty and <= {MAX_EXPRESSION_BYTES} bytes"
        )));
    }

    let (raw_name, raw_args) = if let Some(open_idx) = trimmed.find('(') {
        if !trimmed.ends_with(')') {
            return Err(LabError::InvalidConfig(format!(
                "indicator '{id}' expression has unmatched '('"
            )));
        }
        let name = trimmed[..open_idx].trim();
        let inner = trimmed[open_idx + 1..trimmed.len() - 1].trim();
        (name, Some(inner))
    } else {
        if trimmed.contains(')') {
            return Err(LabError::InvalidConfig(format!(
                "indicator '{id}' expression has unexpected ')'"
            )));
        }
        (trimmed, None)
    };

    if raw_name.is_empty()
        || !raw_name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(LabError::InvalidConfig(format!(
            "indicator '{id}' has invalid function name '{raw_name}'"
        )));
    }

    let mut positional = Vec::<&str>::new();
    let mut source_interval: Option<CandleInterval> = None;
    let mut source_market: Option<MarketId> = None;
    let mut seen_kwarg = false;

    if let Some(inner) = raw_args
        && !inner.is_empty()
    {
        for raw_arg in inner.split(',') {
            let arg = raw_arg.trim();
            if arg.is_empty() {
                return Err(LabError::InvalidConfig(format!(
                    "indicator '{id}' has an empty argument in '{expr}'"
                )));
            }
            if let Some((raw_key, raw_val)) = arg.split_once('=') {
                seen_kwarg = true;
                let key = raw_key.trim().to_ascii_lowercase();
                let val = strip_matching_quotes(raw_val.trim())?;
                match key.as_str() {
                    "interval" => {
                        if source_interval.is_some() {
                            return Err(LabError::InvalidConfig(format!(
                                "indicator '{id}' specifies duplicate 'interval' argument"
                            )));
                        }
                        source_interval = Some(CandleInterval::parse_code(val)?);
                    }
                    "market" => {
                        if source_market.is_some() {
                            return Err(LabError::InvalidConfig(format!(
                                "indicator '{id}' specifies duplicate 'market' argument"
                            )));
                        }
                        source_market = Some(MarketId::parse_upbit(val)?);
                    }
                    other => {
                        return Err(LabError::InvalidConfig(format!(
                            "indicator '{id}' has unsupported keyword argument '{other}'"
                        )));
                    }
                }
            } else {
                if seen_kwarg {
                    return Err(LabError::InvalidConfig(format!(
                        "indicator '{id}' has positional argument '{arg}' after keyword arguments"
                    )));
                }
                positional.push(arg);
            }
        }
    }

    let kind = build_indicator_kind(id, &raw_name.to_ascii_lowercase(), &positional)?;
    Ok(ParsedIndicator {
        id: id.to_owned(),
        kind,
        source_interval,
        source_market,
    })
}

fn strip_matching_quotes(value: &str) -> Result<&str, LabError> {
    if value.is_empty() {
        return Err(LabError::InvalidConfig(
            "indicator keyword argument value must not be empty".into(),
        ));
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        let inner = &value[1..value.len() - 1];
        if inner.is_empty() {
            return Err(LabError::InvalidConfig(
                "indicator keyword argument value must not be empty".into(),
            ));
        }
        Ok(inner)
    } else if bytes[0] == b'"' || bytes[0] == b'\'' {
        Err(LabError::InvalidConfig(format!(
            "unterminated quoted value '{value}'"
        )))
    } else {
        Ok(value)
    }
}

fn build_indicator_kind(
    id: &str,
    func: &str,
    positional: &[&str],
) -> Result<PolicyIndicatorKind, LabError> {
    match func {
        "open" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::Open),
        "high" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::High),
        "low" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::Low),
        "close" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::Close),
        "volume" => expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::Volume),
        "quote_turnover" => {
            expect_no_args(id, func, positional).map(|()| PolicyIndicatorKind::QuoteTurnover)
        }
        "sma" => parse_single_window(id, func, positional, Some("close"))
            .map(|window| PolicyIndicatorKind::Sma { window }),
        "ema" => parse_single_window(id, func, positional, Some("close"))
            .map(|window| PolicyIndicatorKind::Ema { window }),
        "rsi" => parse_single_window(id, func, positional, Some("close"))
            .map(|window| PolicyIndicatorKind::Rsi { window }),
        "sample_vol" => parse_single_window(id, func, positional, Some("close"))
            .map(|window| PolicyIndicatorKind::SampleVol { window }),
        "annual_vol" => parse_single_window(id, func, positional, Some("close"))
            .map(|window| PolicyIndicatorKind::AnnualVol { window }),
        "prior_high" => parse_single_window(id, func, positional, Some("high"))
            .map(|window| PolicyIndicatorKind::PriorHigh { window }),
        "prior_low" => parse_single_window(id, func, positional, Some("low"))
            .map(|window| PolicyIndicatorKind::PriorLow { window }),
        "atr" => parse_single_window(id, func, positional, None)
            .map(|window| PolicyIndicatorKind::Atr { window }),
        "z_score" => parse_single_window(id, func, positional, Some("close"))
            .map(|window| PolicyIndicatorKind::ZScore { window }),
        "roc" => parse_single_window(id, func, positional, Some("close"))
            .map(|window| PolicyIndicatorKind::Roc { window }),
        "drawdown_from_high" => parse_single_window(id, func, positional, Some("close"))
            .map(|window| PolicyIndicatorKind::DrawdownFromHigh { window }),
        "bollinger_upper" => parse_bollinger_args(id, func, positional)
            .map(|(window, multiplier)| PolicyIndicatorKind::BollingerUpper { window, multiplier }),
        "bollinger_lower" => parse_bollinger_args(id, func, positional)
            .map(|(window, multiplier)| PolicyIndicatorKind::BollingerLower { window, multiplier }),
        "bollinger_bandwidth" => {
            parse_bollinger_args(id, func, positional).map(|(window, multiplier)| {
                PolicyIndicatorKind::BollingerBandwidth { window, multiplier }
            })
        }
        "bollinger_percent_b" => {
            parse_bollinger_args(id, func, positional).map(|(window, multiplier)| {
                PolicyIndicatorKind::BollingerPercentB { window, multiplier }
            })
        }
        "macd_line" => {
            parse_macd_two_args(id, func, positional).map(|(fast_window, slow_window)| {
                PolicyIndicatorKind::MacdLine {
                    fast_window,
                    slow_window,
                }
            })
        }
        "macd_signal" => parse_macd_three_args(id, func, positional).map(
            |(fast_window, slow_window, signal_window)| PolicyIndicatorKind::MacdSignal {
                fast_window,
                slow_window,
                signal_window,
            },
        ),
        "macd_histogram" => parse_macd_three_args(id, func, positional).map(
            |(fast_window, slow_window, signal_window)| PolicyIndicatorKind::MacdHistogram {
                fast_window,
                slow_window,
                signal_window,
            },
        ),
        other => Err(LabError::InvalidConfig(format!(
            "indicator '{id}' uses unknown indicator function '{other}'"
        ))),
    }
}

fn expect_no_args(id: &str, func: &str, positional: &[&str]) -> Result<(), LabError> {
    if positional.is_empty() {
        Ok(())
    } else {
        Err(LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) takes no positional arguments, got {}",
            positional.len()
        )))
    }
}

fn strip_optional_series<'a>(
    id: &str,
    func: &str,
    positional: &'a [&'a str],
    expected_series: Option<&str>,
    expected_numeric_count: usize,
) -> Result<&'a [&'a str], LabError> {
    if positional.len() == expected_numeric_count {
        return Ok(positional);
    }
    if let Some(series) = expected_series
        && positional.len() == expected_numeric_count + 1
    {
        if positional[0].eq_ignore_ascii_case(series) {
            return Ok(&positional[1..]);
        }
        return Err(LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) only supports '{series}' series, got '{}'",
            positional[0]
        )));
    }
    Err(LabError::InvalidConfig(format!(
        "indicator '{id}' ({func}) received {} positional argument(s), expected {}",
        positional.len(),
        expected_numeric_count
    )))
}

fn parse_window_arg(id: &str, func: &str, raw: &str) -> Result<usize, LabError> {
    raw.parse::<usize>().map_err(|_| {
        LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) expected positive integer window, got '{raw}'"
        ))
    })
}

fn parse_finite_f64_arg(id: &str, func: &str, raw: &str) -> Result<f64, LabError> {
    let parsed = raw.parse::<f64>().map_err(|_| {
        LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) expected finite float argument, got '{raw}'"
        ))
    })?;
    if !parsed.is_finite() {
        return Err(LabError::InvalidConfig(format!(
            "indicator '{id}' ({func}) argument must be finite, got '{raw}'"
        )));
    }
    Ok(parsed)
}

fn parse_single_window(
    id: &str,
    func: &str,
    positional: &[&str],
    expected_series: Option<&str>,
) -> Result<usize, LabError> {
    let nums = strip_optional_series(id, func, positional, expected_series, 1)?;
    parse_window_arg(id, func, nums[0])
}

fn parse_bollinger_args(
    id: &str,
    func: &str,
    positional: &[&str],
) -> Result<(usize, f64), LabError> {
    let nums = strip_optional_series(id, func, positional, Some("close"), 2)?;
    let window = parse_window_arg(id, func, nums[0])?;
    let multiplier = parse_finite_f64_arg(id, func, nums[1])?;
    Ok((window, multiplier))
}

fn parse_macd_two_args(
    id: &str,
    func: &str,
    positional: &[&str],
) -> Result<(usize, usize), LabError> {
    let nums = strip_optional_series(id, func, positional, Some("close"), 2)?;
    let fast = parse_window_arg(id, func, nums[0])?;
    let slow = parse_window_arg(id, func, nums[1])?;
    Ok((fast, slow))
}

fn parse_macd_three_args(
    id: &str,
    func: &str,
    positional: &[&str],
) -> Result<(usize, usize, usize), LabError> {
    let nums = strip_optional_series(id, func, positional, Some("close"), 3)?;
    let fast = parse_window_arg(id, func, nums[0])?;
    let slow = parse_window_arg(id, func, nums[1])?;
    let signal = parse_window_arg(id, func, nums[2])?;
    Ok((fast, slow, signal))
}

// ============================================================================
// Expression tokenizer
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Ident(String),
    LParen,
    RParen,
    Comma,
    Plus,
    Minus,
    Star,
    Slash,
    Gt,
    Gte,
    Lt,
    Lte,
    EqEq,
    AndAnd,
    OrOr,
    Bang,
}

fn tokenize(input: &str, context: &str) -> Result<Vec<Token>, LabError> {
    if input.len() > MAX_EXPRESSION_BYTES {
        return Err(LabError::ResourceLimit(format!(
            "{context}: expression exceeds {MAX_EXPRESSION_BYTES} bytes"
        )));
    }
    let bytes = input.as_bytes();
    let mut idx = 0_usize;
    let mut tokens = Vec::new();

    while idx < bytes.len() {
        let byte = bytes[idx];
        if byte.is_ascii_whitespace() {
            idx += 1;
            continue;
        }
        let next = bytes.get(idx + 1).copied();
        let token = match (byte, next) {
            (b'(', _) => {
                idx += 1;
                Token::LParen
            }
            (b')', _) => {
                idx += 1;
                Token::RParen
            }
            (b',', _) => {
                idx += 1;
                Token::Comma
            }
            (b'+', _) => {
                idx += 1;
                Token::Plus
            }
            (b'-', _) => {
                idx += 1;
                Token::Minus
            }
            (b'*', _) => {
                idx += 1;
                Token::Star
            }
            (b'/', _) => {
                idx += 1;
                Token::Slash
            }
            (b'>', Some(b'=')) => {
                idx += 2;
                Token::Gte
            }
            (b'>', _) => {
                idx += 1;
                Token::Gt
            }
            (b'<', Some(b'=')) => {
                idx += 2;
                Token::Lte
            }
            (b'<', _) => {
                idx += 1;
                Token::Lt
            }
            (b'=', Some(b'=')) => {
                idx += 2;
                Token::EqEq
            }
            (b'&', Some(b'&')) => {
                idx += 2;
                Token::AndAnd
            }
            (b'|', Some(b'|')) => {
                idx += 2;
                Token::OrOr
            }
            (b'!', _) => {
                idx += 1;
                Token::Bang
            }
            (b, _) if b.is_ascii_digit() => lex_number(input, &mut idx, context)?,
            (b, _) if b.is_ascii_alphabetic() || b == b'_' => lex_ident(input, &mut idx),
            _ => {
                return Err(LabError::InvalidConfig(format!(
                    "{context}: unexpected character '{}' at byte {idx}",
                    input[idx..].chars().next().unwrap_or('?')
                )));
            }
        };

        tokens.push(token);
        if tokens.len() > MAX_EXPRESSION_TOKENS {
            return Err(LabError::ResourceLimit(format!(
                "{context}: expression exceeds {MAX_EXPRESSION_TOKENS} tokens"
            )));
        }
    }

    if tokens.is_empty() {
        return Err(LabError::InvalidConfig(format!(
            "{context}: expression must not be empty"
        )));
    }
    Ok(tokens)
}

fn lex_number(input: &str, idx: &mut usize, context: &str) -> Result<Token, LabError> {
    let bytes = input.as_bytes();
    let start = *idx;
    while *idx < bytes.len() && bytes[*idx].is_ascii_digit() {
        *idx += 1;
    }
    if *idx < bytes.len() && bytes[*idx] == b'.' {
        *idx += 1;
        let frac_start = *idx;
        while *idx < bytes.len() && bytes[*idx].is_ascii_digit() {
            *idx += 1;
        }
        if *idx == frac_start {
            return Err(LabError::InvalidConfig(format!(
                "{context}: malformed decimal literal '{}'",
                &input[start..*idx]
            )));
        }
    }
    if *idx < bytes.len() && matches!(bytes[*idx], b'e' | b'E') {
        *idx += 1;
        if *idx < bytes.len() && matches!(bytes[*idx], b'+' | b'-') {
            *idx += 1;
        }
        let exp_start = *idx;
        while *idx < bytes.len() && bytes[*idx].is_ascii_digit() {
            *idx += 1;
        }
        if *idx == exp_start {
            return Err(LabError::InvalidConfig(format!(
                "{context}: malformed exponent in numeric literal '{}'",
                &input[start..*idx]
            )));
        }
    }
    if *idx < bytes.len()
        && (bytes[*idx].is_ascii_alphabetic() || bytes[*idx] == b'_' || bytes[*idx] == b'.')
    {
        return Err(LabError::InvalidConfig(format!(
            "{context}: invalid numeric literal starting at '{}'",
            &input[start..=*idx]
        )));
    }
    let slice = &input[start..*idx];
    let value = slice.parse::<f64>().map_err(|_| {
        LabError::InvalidConfig(format!("{context}: invalid numeric literal '{slice}'"))
    })?;
    if !value.is_finite() {
        return Err(LabError::InvalidConfig(format!(
            "{context}: numeric literal '{slice}' must be finite"
        )));
    }
    Ok(Token::Number(value))
}

fn lex_ident(input: &str, idx: &mut usize) -> Token {
    let bytes = input.as_bytes();
    let start = *idx;
    while *idx < bytes.len() && (bytes[*idx].is_ascii_alphanumeric() || bytes[*idx] == b'_') {
        *idx += 1;
    }
    Token::Ident(input[start..*idx].to_owned())
}

// ============================================================================
// Bounded recursive-descent parser
// ============================================================================

fn parse_target_expression(
    input: &str,
    indicators: &BTreeSet<String>,
    states: &BTreeSet<String>,
    context: &str,
) -> Result<PolicyTarget, LabError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(LabError::InvalidConfig(format!(
            "{context}: target expression must not be empty"
        )));
    }
    if trimmed.eq_ignore_ascii_case("hold") {
        return Ok(PolicyTarget::Hold);
    }
    let value = parse_numeric_expression(trimmed, indicators, states, context)?;
    Ok(PolicyTarget::Weight { value })
}

fn parse_numeric_expression(
    input: &str,
    indicators: &BTreeSet<String>,
    states: &BTreeSet<String>,
    context: &str,
) -> Result<NumericExpr, LabError> {
    let tokens = tokenize(input, context)?;
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        indicators,
        states,
        context,
    };
    let expr = parser.parse_num_expr(1)?;
    parser.expect_eof()?;
    Ok(expr)
}

fn parse_bool_expression(
    input: &str,
    indicators: &BTreeSet<String>,
    states: &BTreeSet<String>,
    context: &str,
) -> Result<BoolExpr, LabError> {
    let tokens = tokenize(input, context)?;
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        indicators,
        states,
        context,
    };
    let expr = parser.parse_bool_expr(1)?;
    parser.expect_eof()?;
    Ok(expr)
}

struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    indicators: &'a BTreeSet<String>,
    states: &'a BTreeSet<String>,
    context: &'a str,
}

impl ExprParser<'_> {
    fn check_depth(&self, depth: usize) -> Result<(), LabError> {
        if depth > MAX_RECURSION_DEPTH {
            return Err(LabError::ResourceLimit(format!(
                "{}: expression recursion depth exceeds {MAX_RECURSION_DEPTH}",
                self.context
            )));
        }
        Ok(())
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn advance(&mut self) -> Option<&Token> {
        let token = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(token)
    }

    fn expect_token(&mut self, expected: &Token, label: &str) -> Result<(), LabError> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Ok(())
        } else {
            Err(LabError::InvalidConfig(format!(
                "{}: expected {label} at token index {}",
                self.context, self.pos
            )))
        }
    }

    fn expect_eof(&self) -> Result<(), LabError> {
        if self.pos == self.tokens.len() {
            Ok(())
        } else {
            Err(LabError::InvalidConfig(format!(
                "{}: unexpected trailing token {:?} at index {}",
                self.context,
                self.tokens.get(self.pos),
                self.pos
            )))
        }
    }

    fn consume_or_op(&mut self) -> bool {
        match self.peek() {
            Some(Token::OrOr) => {
                self.pos += 1;
                true
            }
            Some(Token::Ident(word)) if word.eq_ignore_ascii_case("or") => {
                self.pos += 1;
                true
            }
            _ => false,
        }
    }

    fn consume_and_op(&mut self) -> bool {
        match self.peek() {
            Some(Token::AndAnd) => {
                self.pos += 1;
                true
            }
            Some(Token::Ident(word)) if word.eq_ignore_ascii_case("and") => {
                self.pos += 1;
                true
            }
            _ => false,
        }
    }

    fn consume_not_op(&mut self) -> bool {
        match self.peek() {
            Some(Token::Bang) => {
                self.pos += 1;
                true
            }
            Some(Token::Ident(word)) if word.eq_ignore_ascii_case("not") => {
                self.pos += 1;
                true
            }
            _ => false,
        }
    }

    fn consume_compare_op(&mut self) -> Option<CompareOp> {
        let op = match self.peek()? {
            Token::Gt => CompareOp::Gt,
            Token::Gte => CompareOp::Gte,
            Token::Lt => CompareOp::Lt,
            Token::Lte => CompareOp::Lte,
            Token::EqEq => CompareOp::Eq,
            _ => return None,
        };
        self.pos += 1;
        Some(op)
    }

    fn parse_bool_expr(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;
        self.parse_bool_or(depth)
    }

    fn parse_bool_or(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;
        let first = self.parse_bool_and(depth)?;
        if !self.consume_or_op() {
            return Ok(first);
        }
        let mut conditions = Vec::new();
        push_flattened_or(&mut conditions, first);
        loop {
            let next = self.parse_bool_and(depth)?;
            push_flattened_or(&mut conditions, next);
            if !self.consume_or_op() {
                break;
            }
        }
        Ok(BoolExpr::Or { conditions })
    }

    fn parse_bool_and(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;
        let first = self.parse_bool_not(depth)?;
        if !self.consume_and_op() {
            return Ok(first);
        }
        let mut conditions = Vec::new();
        push_flattened_and(&mut conditions, first);
        loop {
            let next = self.parse_bool_not(depth)?;
            push_flattened_and(&mut conditions, next);
            if !self.consume_and_op() {
                break;
            }
        }
        Ok(BoolExpr::And { conditions })
    }

    fn parse_bool_not(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;
        if self.consume_not_op() {
            let inner = self.parse_bool_not(depth + 1)?;
            return Ok(BoolExpr::Not {
                condition: Box::new(inner),
            });
        }
        self.parse_bool_primary(depth)
    }

    fn parse_bool_primary(&mut self, depth: usize) -> Result<BoolExpr, LabError> {
        self.check_depth(depth)?;

        if self.peek() == Some(&Token::LParen) && self.is_parenthesized_bool() {
            self.pos += 1;
            let expr = self.parse_bool_expr(depth + 1)?;
            self.expect_token(&Token::RParen, "')'")?;
            return Ok(expr);
        }

        if let Some(Token::Ident(ident)) = self.peek().cloned() {
            let lower = ident.to_ascii_lowercase();
            match lower.as_str() {
                "in_position" | "is_long" => {
                    self.pos += 1;
                    return Ok(BoolExpr::PositionIs {
                        state: PositionState::Long,
                    });
                }
                "is_cash" => {
                    self.pos += 1;
                    return Ok(BoolExpr::PositionIs {
                        state: PositionState::Cash,
                    });
                }
                "position" => {
                    return self.parse_position_predicate();
                }
                "crosses_above" | "cross_above" => {
                    self.pos += 1;
                    let (left, right) = self.parse_two_numeric_args(depth + 1)?;
                    return Ok(BoolExpr::CrossesAbove { left, right });
                }
                "crosses_below" | "cross_below" => {
                    self.pos += 1;
                    let (left, right) = self.parse_two_numeric_args(depth + 1)?;
                    return Ok(BoolExpr::CrossesBelow { left, right });
                }
                _ => {}
            }
        }

        let left = self.parse_num_expr(depth + 1)?;
        let Some(comparison) = self.consume_compare_op() else {
            return Err(LabError::InvalidConfig(format!(
                "{}: expected comparison operator (>, >=, <, <=, ==) at token index {}",
                self.context, self.pos
            )));
        };
        let right = self.parse_num_expr(depth + 1)?;
        Ok(BoolExpr::Compare {
            comparison,
            left,
            right,
        })
    }

    fn parse_position_predicate(&mut self) -> Result<BoolExpr, LabError> {
        self.pos += 1; // consume `position`
        self.expect_token(&Token::EqEq, "'==' after 'position'")?;
        let Some(Token::Ident(state_ident)) = self.advance().cloned() else {
            return Err(LabError::InvalidConfig(format!(
                "{}: expected LONG or CASH after 'position =='",
                self.context
            )));
        };
        let state = match state_ident.to_ascii_uppercase().as_str() {
            "LONG" => PositionState::Long,
            "CASH" => PositionState::Cash,
            other => {
                return Err(LabError::InvalidConfig(format!(
                    "{}: unsupported position state '{other}' (expected LONG or CASH)",
                    self.context
                )));
            }
        };
        Ok(BoolExpr::PositionIs { state })
    }

    /// Determine in O(n) without backtracking whether the `(...)` group starting
    /// at `self.pos` is a parenthesized boolean expression (as opposed to a
    /// parenthesized numeric expression forming the LHS of a comparison).
    fn is_parenthesized_bool(&self) -> bool {
        let Some(close_idx) = matching_rparen(self.tokens, self.pos) else {
            return false;
        };
        let mut start = self.pos + 1;
        let mut end = close_idx;
        while start < end
            && self.tokens.get(start) == Some(&Token::LParen)
            && matching_rparen(self.tokens, start) == Some(end - 1)
        {
            start += 1;
            end -= 1;
        }
        let mut paren_depth = 0_usize;
        for token in &self.tokens[start..end] {
            match token {
                Token::LParen => paren_depth += 1,
                Token::RParen => paren_depth = paren_depth.saturating_sub(1),
                _ if paren_depth == 0 && is_top_level_bool_token(token) => return true,
                _ => {}
            }
        }
        false
    }

    fn parse_num_expr(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        self.parse_add_expr(depth)
    }

    fn parse_add_expr(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        let mut expr = self.parse_mul_expr(depth)?;
        while let Some(token) = self.peek() {
            match token {
                Token::Plus => {
                    self.pos += 1;
                    let right = self.parse_mul_expr(depth)?;
                    expr = NumericExpr::Add {
                        left: Box::new(expr),
                        right: Box::new(right),
                    };
                }
                Token::Minus => {
                    self.pos += 1;
                    let right = self.parse_mul_expr(depth)?;
                    expr = NumericExpr::Sub {
                        left: Box::new(expr),
                        right: Box::new(right),
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_mul_expr(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        let mut expr = self.parse_unary_expr(depth)?;
        while let Some(token) = self.peek() {
            match token {
                Token::Star => {
                    self.pos += 1;
                    let right = self.parse_unary_expr(depth)?;
                    expr = NumericExpr::Mul {
                        left: Box::new(expr),
                        right: Box::new(right),
                    };
                }
                Token::Slash => {
                    self.pos += 1;
                    let right = self.parse_unary_expr(depth)?;
                    expr = NumericExpr::Div {
                        left: Box::new(expr),
                        right: Box::new(right),
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_unary_expr(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        match self.peek() {
            Some(Token::Minus) => {
                self.pos += 1;
                let inner = self.parse_unary_expr(depth + 1)?;
                match inner {
                    NumericExpr::Constant { value } => {
                        let negated = if value == 0.0 { 0.0 } else { -value };
                        Ok(NumericExpr::Constant { value: negated })
                    }
                    other => Ok(NumericExpr::Sub {
                        left: Box::new(NumericExpr::Constant { value: 0.0 }),
                        right: Box::new(other),
                    }),
                }
            }
            Some(Token::Plus) => {
                self.pos += 1;
                self.parse_unary_expr(depth + 1)
            }
            _ => self.parse_primary_num(depth),
        }
    }

    fn parse_primary_num(&mut self, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        match self.peek().cloned() {
            Some(Token::Number(value)) => {
                self.pos += 1;
                Ok(NumericExpr::Constant { value })
            }
            Some(Token::LParen) => {
                self.pos += 1;
                let expr = self.parse_num_expr(depth + 1)?;
                self.expect_token(&Token::RParen, "')'")?;
                Ok(expr)
            }
            Some(Token::Ident(ident)) => {
                if self.peek_at(1) == Some(&Token::LParen) {
                    self.pos += 1;
                    self.parse_numeric_call(&ident, depth + 1)
                } else {
                    self.pos += 1;
                    self.resolve_numeric_identifier(&ident)
                }
            }
            other => Err(LabError::InvalidConfig(format!(
                "{}: expected numeric operand, found {:?} at token index {}",
                self.context, other, self.pos
            ))),
        }
    }

    fn parse_numeric_call(&mut self, name: &str, depth: usize) -> Result<NumericExpr, LabError> {
        self.check_depth(depth)?;
        match name.to_ascii_lowercase().as_str() {
            "min" => {
                let (left, right) = self.parse_two_numeric_args(depth)?;
                Ok(NumericExpr::Min {
                    left: Box::new(left),
                    right: Box::new(right),
                })
            }
            "max" => {
                let (left, right) = self.parse_two_numeric_args(depth)?;
                Ok(NumericExpr::Max {
                    left: Box::new(left),
                    right: Box::new(right),
                })
            }
            "abs" => {
                self.expect_token(&Token::LParen, "'('")?;
                let value = self.parse_num_expr(depth)?;
                self.expect_token(&Token::RParen, "')'")?;
                Ok(NumericExpr::Abs {
                    value: Box::new(value),
                })
            }
            "clamp" => {
                self.expect_token(&Token::LParen, "'('")?;
                let value = self.parse_num_expr(depth)?;
                self.expect_token(&Token::Comma, "','")?;
                let min = self.parse_num_expr(depth)?;
                self.expect_token(&Token::Comma, "','")?;
                let max = self.parse_num_expr(depth)?;
                self.expect_token(&Token::RParen, "')'")?;
                Ok(NumericExpr::Clamp {
                    value: Box::new(value),
                    min: Box::new(min),
                    max: Box::new(max),
                })
            }
            "if" => {
                self.expect_token(&Token::LParen, "'('")?;
                let condition = self.parse_bool_expr(depth)?;
                self.expect_token(&Token::Comma, "','")?;
                let then_value = self.parse_num_expr(depth)?;
                self.expect_token(&Token::Comma, "','")?;
                let else_value = self.parse_num_expr(depth)?;
                self.expect_token(&Token::RParen, "')'")?;
                Ok(NumericExpr::If {
                    condition: Box::new(condition),
                    then_value: Box::new(then_value),
                    else_value: Box::new(else_value),
                })
            }
            _ => Err(LabError::InvalidConfig(format!(
                "{}: unknown numeric function '{name}'",
                self.context
            ))),
        }
    }

    fn parse_two_numeric_args(
        &mut self,
        depth: usize,
    ) -> Result<(NumericExpr, NumericExpr), LabError> {
        self.expect_token(&Token::LParen, "'('")?;
        let left = self.parse_num_expr(depth)?;
        self.expect_token(&Token::Comma, "','")?;
        let right = self.parse_num_expr(depth)?;
        self.expect_token(&Token::RParen, "')'")?;
        Ok((left, right))
    }

    fn resolve_numeric_identifier(&self, ident: &str) -> Result<NumericExpr, LabError> {
        if self.indicators.contains(ident) {
            return Ok(NumericExpr::Indicator {
                id: ident.to_owned(),
            });
        }
        if self.states.contains(ident) {
            return Ok(NumericExpr::State {
                id: ident.to_owned(),
            });
        }
        if let Some(builtin) = parse_builtin_numeric_operand(&ident.to_ascii_lowercase()) {
            return Ok(builtin);
        }
        Err(LabError::InvalidConfig(format!(
            "{}: unknown identifier '{ident}' (declare it in indicators/states or use a supported built-in operand)",
            self.context
        )))
    }
}

fn matching_rparen(tokens: &[Token], open_pos: usize) -> Option<usize> {
    if tokens.get(open_pos) != Some(&Token::LParen) {
        return None;
    }
    let mut depth = 0_usize;
    for (idx, token) in tokens.iter().enumerate().skip(open_pos) {
        match token {
            Token::LParen => depth += 1,
            Token::RParen => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_top_level_bool_token(token: &Token) -> bool {
    match token {
        Token::Gt
        | Token::Gte
        | Token::Lt
        | Token::Lte
        | Token::EqEq
        | Token::AndAnd
        | Token::OrOr
        | Token::Bang => true,
        Token::Ident(word) => matches!(
            word.to_ascii_lowercase().as_str(),
            "and"
                | "or"
                | "not"
                | "position"
                | "in_position"
                | "is_long"
                | "is_cash"
                | "crosses_above"
                | "cross_above"
                | "crosses_below"
                | "cross_below"
        ),
        _ => false,
    }
}

fn push_flattened_and(target: &mut Vec<BoolExpr>, expr: BoolExpr) {
    match expr {
        BoolExpr::And { conditions } => target.extend(conditions),
        other => target.push(other),
    }
}

fn push_flattened_or(target: &mut Vec<BoolExpr>, expr: BoolExpr) {
    match expr {
        BoolExpr::Or { conditions } => target.extend(conditions),
        other => target.push(other),
    }
}

fn parse_builtin_numeric_operand(lower: &str) -> Option<NumericExpr> {
    match lower {
        "actual_weight" => Some(NumericExpr::ActualWeight),
        "actual_qty" => Some(NumericExpr::ActualQty),
        "held_bars" => Some(NumericExpr::HeldBars),
        "held_seconds" => Some(NumericExpr::HeldSeconds),
        "entry_price" => Some(NumericExpr::EntryPrice),
        "unrealized_return_bps" => Some(NumericExpr::UnrealizedReturnBps),
        "trailing_drawdown_bps" => Some(NumericExpr::TrailingDrawdownBps),
        "avg_entry_price" => Some(NumericExpr::AvgEntryPrice),
        "avg_cost_price" => Some(NumericExpr::AvgCostPrice),
        "cost_basis_krw" => Some(NumericExpr::CostBasisKrw),
        "allocated_entry_fee_krw" => Some(NumericExpr::AllocatedEntryFeeKrw),
        "total_cost_basis_krw" => Some(NumericExpr::TotalCostBasisKrw),
        "cost_return_bps" => Some(NumericExpr::CostReturnBps),
        "gross_unrealized_pnl_krw" => Some(NumericExpr::GrossUnrealizedPnlKrw),
        "net_unrealized_pnl_krw" => Some(NumericExpr::NetUnrealizedPnlKrw),
        "net_unrealized_return_bps" => Some(NumericExpr::NetUnrealizedReturnBps),
        "liquidation_net_pnl_krw" => Some(NumericExpr::LiquidationNetPnlKrw),
        "liquidation_net_return_bps" => Some(NumericExpr::LiquidationNetReturnBps),
        "round_trip_cost_krw" => Some(NumericExpr::RoundTripCostKrw),
        "round_trip_cost_bps" => Some(NumericExpr::RoundTripCostBps),
        "episode_peak_close" => Some(NumericExpr::EpisodePeakClose),
        "episode_trough_close" => Some(NumericExpr::EpisodeTroughClose),
        "peak_cost_return_bps" => Some(NumericExpr::PeakCostReturnBps),
        "cost_trailing_drawdown_bps" => Some(NumericExpr::CostTrailingDrawdownBps),
        "peak_liquidation_net_pnl_krw" => Some(NumericExpr::PeakLiquidationNetPnlKrw),
        "peak_liquidation_return_bps" => Some(NumericExpr::PeakLiquidationReturnBps),
        "bar_range_bps" => Some(NumericExpr::BarRangeBps),
        "bar_body_bps" => Some(NumericExpr::BarBodyBps),
        "close_location" => Some(NumericExpr::CloseLocation),
        "episode_fill_count" => Some(NumericExpr::EpisodeFillCount),
        "last_fill_price" => Some(NumericExpr::LastFillPrice),
        "seconds_since_last_fill" => Some(NumericExpr::SecondsSinceLastFill),
        "move_since_last_fill_bps" => Some(NumericExpr::MoveSinceLastFillBps),
        "utc_hour" => Some(NumericExpr::UtcHour),
        "utc_minute" => Some(NumericExpr::UtcMinute),
        "evidence_multiplier" => Some(NumericExpr::EvidenceMultiplier),
        "evidence_coverage" => Some(NumericExpr::EvidenceCoverage),
        _ => None,
    }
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

// ============================================================================
// AST metrics & multi-source warmup calculator
// ============================================================================

fn compute_ast_metrics(program: &RulesProgram) -> Result<CompiledAstMetrics, LabError> {
    let mut node_count = 0_usize;
    let mut max_depth = 0_usize;

    for state in &program.states {
        measure_numeric(&state.next, 1, &mut node_count, &mut max_depth);
    }
    for rule in &program.rules {
        measure_bool(&rule.condition, 1, &mut node_count, &mut max_depth);
        if let PolicyTarget::Weight { value } = &rule.target {
            measure_numeric(value, 1, &mut node_count, &mut max_depth);
        }
    }
    if let PolicyTarget::Weight { value } = &program.fallback {
        measure_numeric(value, 1, &mut node_count, &mut max_depth);
    }

    let mut window_slots = 0_usize;
    for indicator in &program.indicators {
        let slots = indicator_window_slots(&indicator.indicator)?;
        window_slots = window_slots.checked_add(slots).ok_or_else(|| {
            LabError::ResourceLimit("aggregate policy window slots overflow".into())
        })?;
    }

    Ok(CompiledAstMetrics {
        node_count,
        max_depth,
        indicator_count: program.indicators.len(),
        state_count: program.states.len(),
        rule_count: program.rules.len(),
        window_slots,
    })
}

fn indicator_window_slots(kind: &PolicyIndicatorKind) -> Result<usize, LabError> {
    match kind {
        PolicyIndicatorKind::Open
        | PolicyIndicatorKind::High
        | PolicyIndicatorKind::Low
        | PolicyIndicatorKind::Close
        | PolicyIndicatorKind::Volume
        | PolicyIndicatorKind::QuoteTurnover => Ok(0),
        PolicyIndicatorKind::Sma { window }
        | PolicyIndicatorKind::Ema { window }
        | PolicyIndicatorKind::Rsi { window }
        | PolicyIndicatorKind::SampleVol { window }
        | PolicyIndicatorKind::AnnualVol { window }
        | PolicyIndicatorKind::PriorHigh { window }
        | PolicyIndicatorKind::PriorLow { window }
        | PolicyIndicatorKind::Atr { window }
        | PolicyIndicatorKind::BollingerUpper { window, .. }
        | PolicyIndicatorKind::BollingerLower { window, .. }
        | PolicyIndicatorKind::BollingerBandwidth { window, .. }
        | PolicyIndicatorKind::BollingerPercentB { window, .. }
        | PolicyIndicatorKind::ZScore { window }
        | PolicyIndicatorKind::Roc { window }
        | PolicyIndicatorKind::DrawdownFromHigh { window } => Ok(*window),
        PolicyIndicatorKind::MacdLine {
            fast_window,
            slow_window,
        } => fast_window.checked_add(*slow_window).ok_or_else(|| {
            LabError::ResourceLimit("aggregate policy window slots overflow".into())
        }),
        PolicyIndicatorKind::MacdSignal {
            fast_window,
            slow_window,
            signal_window,
        }
        | PolicyIndicatorKind::MacdHistogram {
            fast_window,
            slow_window,
            signal_window,
        } => fast_window
            .checked_add(*slow_window)
            .and_then(|sum| sum.checked_add(*signal_window))
            .ok_or_else(|| {
                LabError::ResourceLimit("aggregate policy window slots overflow".into())
            }),
    }
}

fn measure_numeric(expr: &NumericExpr, depth: usize, nodes: &mut usize, max_depth: &mut usize) {
    *nodes = nodes.saturating_add(1);
    *max_depth = (*max_depth).max(depth);
    match expr {
        NumericExpr::Add { left, right }
        | NumericExpr::Sub { left, right }
        | NumericExpr::Mul { left, right }
        | NumericExpr::Div { left, right }
        | NumericExpr::Min { left, right }
        | NumericExpr::Max { left, right } => {
            measure_numeric(left, depth + 1, nodes, max_depth);
            measure_numeric(right, depth + 1, nodes, max_depth);
        }
        NumericExpr::Abs { value } => measure_numeric(value, depth + 1, nodes, max_depth),
        NumericExpr::Clamp { value, min, max } => {
            measure_numeric(value, depth + 1, nodes, max_depth);
            measure_numeric(min, depth + 1, nodes, max_depth);
            measure_numeric(max, depth + 1, nodes, max_depth);
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            measure_bool(condition, depth + 1, nodes, max_depth);
            measure_numeric(then_value, depth + 1, nodes, max_depth);
            measure_numeric(else_value, depth + 1, nodes, max_depth);
        }
        NumericExpr::Constant { .. }
        | NumericExpr::Indicator { .. }
        | NumericExpr::State { .. }
        | NumericExpr::ActualWeight
        | NumericExpr::ActualQty
        | NumericExpr::HeldBars
        | NumericExpr::HeldSeconds
        | NumericExpr::EntryPrice
        | NumericExpr::UnrealizedReturnBps
        | NumericExpr::TrailingDrawdownBps
        | NumericExpr::AvgEntryPrice
        | NumericExpr::AvgCostPrice
        | NumericExpr::CostBasisKrw
        | NumericExpr::AllocatedEntryFeeKrw
        | NumericExpr::TotalCostBasisKrw
        | NumericExpr::CostReturnBps
        | NumericExpr::GrossUnrealizedPnlKrw
        | NumericExpr::NetUnrealizedPnlKrw
        | NumericExpr::NetUnrealizedReturnBps
        | NumericExpr::LiquidationNetPnlKrw
        | NumericExpr::LiquidationNetReturnBps
        | NumericExpr::RoundTripCostKrw
        | NumericExpr::RoundTripCostBps
        | NumericExpr::EpisodePeakClose
        | NumericExpr::EpisodeTroughClose
        | NumericExpr::PeakCostReturnBps
        | NumericExpr::CostTrailingDrawdownBps
        | NumericExpr::PeakLiquidationNetPnlKrw
        | NumericExpr::PeakLiquidationReturnBps
        | NumericExpr::BarRangeBps
        | NumericExpr::BarBodyBps
        | NumericExpr::CloseLocation
        | NumericExpr::EpisodeFillCount
        | NumericExpr::LastFillPrice
        | NumericExpr::SecondsSinceLastFill
        | NumericExpr::MoveSinceLastFillBps
        | NumericExpr::UtcHour
        | NumericExpr::UtcMinute
        | NumericExpr::EvidenceMultiplier
        | NumericExpr::EvidenceCoverage => {}
    }
}

fn measure_bool(expr: &BoolExpr, depth: usize, nodes: &mut usize, max_depth: &mut usize) {
    *nodes = nodes.saturating_add(1);
    *max_depth = (*max_depth).max(depth);
    match expr {
        BoolExpr::Compare { left, right, .. }
        | BoolExpr::CrossesAbove { left, right }
        | BoolExpr::CrossesBelow { left, right } => {
            measure_numeric(left, depth + 1, nodes, max_depth);
            measure_numeric(right, depth + 1, nodes, max_depth);
        }
        BoolExpr::And { conditions } | BoolExpr::Or { conditions } => {
            for condition in conditions {
                measure_bool(condition, depth + 1, nodes, max_depth);
            }
        }
        BoolExpr::Not { condition } => measure_bool(condition, depth + 1, nodes, max_depth),
        BoolExpr::PositionIs { .. } => {}
    }
}

fn compute_required_warmup(
    parsed_indicators: &[ParsedIndicator],
    program: &RulesProgram,
    decision_interval: Option<CandleInterval>,
) -> Result<Vec<CompiledSourceWarmup>, LabError> {
    let has_cross = program_has_cross(program);
    let mut decision_base = 1_usize;
    let mut external = BTreeMap::<(Option<MarketId>, Option<CandleInterval>), usize>::new();

    for parsed in parsed_indicators {
        let warmup = parsed.kind.warmup_bars();
        let effective_interval = parsed.source_interval.or(decision_interval);
        let is_decision_stream =
            parsed.source_market.is_none() && effective_interval == decision_interval;

        if is_decision_stream {
            decision_base = decision_base.max(warmup);
        } else {
            let key = (parsed.source_market.clone(), effective_interval);
            let entry = external.entry(key).or_insert(0);
            *entry = (*entry).max(warmup);
        }
    }

    let decision_warmup = decision_base
        .checked_add(usize::from(has_cross))
        .ok_or_else(|| LabError::ResourceLimit("policy warmup calculation overflow".into()))?;

    let mut result = Vec::with_capacity(1 + external.len());
    result.push(CompiledSourceWarmup {
        source_market: None,
        source_interval: decision_interval,
        warmup_bars: decision_warmup,
    });

    let mut external_entries = external.into_iter().collect::<Vec<_>>();
    external_entries.sort_by(|((m_a, i_a), _), ((m_b, i_b), _)| {
        m_a.is_some()
            .cmp(&m_b.is_some())
            .then_with(|| m_a.cmp(m_b))
            .then_with(|| {
                i_a.map_or(0, |interval| interval.duration().num_seconds())
                    .cmp(&i_b.map_or(0, |interval| interval.duration().num_seconds()))
            })
    });
    for ((source_market, source_interval), warmup_bars) in external_entries {
        result.push(CompiledSourceWarmup {
            source_market,
            source_interval,
            warmup_bars,
        });
    }
    Ok(result)
}

fn program_has_cross(program: &RulesProgram) -> bool {
    program.states.iter().any(|s| numeric_has_cross(&s.next))
        || program
            .rules
            .iter()
            .any(|r| bool_has_cross(&r.condition) || target_has_cross(&r.target))
        || target_has_cross(&program.fallback)
}

fn target_has_cross(target: &PolicyTarget) -> bool {
    match target {
        PolicyTarget::Hold => false,
        PolicyTarget::Weight { value } => numeric_has_cross(value),
    }
}

fn numeric_has_cross(expr: &NumericExpr) -> bool {
    match expr {
        NumericExpr::Add { left, right }
        | NumericExpr::Sub { left, right }
        | NumericExpr::Mul { left, right }
        | NumericExpr::Div { left, right }
        | NumericExpr::Min { left, right }
        | NumericExpr::Max { left, right } => numeric_has_cross(left) || numeric_has_cross(right),
        NumericExpr::Abs { value } => numeric_has_cross(value),
        NumericExpr::Clamp { value, min, max } => {
            numeric_has_cross(value) || numeric_has_cross(min) || numeric_has_cross(max)
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            bool_has_cross(condition)
                || numeric_has_cross(then_value)
                || numeric_has_cross(else_value)
        }
        _ => false,
    }
}

fn bool_has_cross(expr: &BoolExpr) -> bool {
    match expr {
        BoolExpr::CrossesAbove { .. } | BoolExpr::CrossesBelow { .. } => true,
        BoolExpr::Compare { left, right, .. } => {
            numeric_has_cross(left) || numeric_has_cross(right)
        }
        BoolExpr::And { conditions } | BoolExpr::Or { conditions } => {
            conditions.iter().any(bool_has_cross)
        }
        BoolExpr::Not { condition } => bool_has_cross(condition),
        BoolExpr::PositionIs { .. } => false,
    }
}

// ============================================================================
// Static linter
// ============================================================================

fn run_static_linter(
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_indicator(id: &str, expr: &str) -> CompactIndicatorSpec {
        CompactIndicatorSpec {
            id: id.into(),
            expr: expr.into(),
        }
    }

    #[test]
    fn round_trip_compile_passes_definition_validate_and_flattens_boolean_chains()
    -> Result<(), LabError> {
        let spec = CompactPolicySpec {
            name: "EMA-RSI Trend Pullback".into(),
            description: "Exit first, then enter with unary negative and builtin operands".into(),
            indicators: vec![
                sample_indicator("px", "close"),
                sample_indicator("ema_fast", "ema(close, 20)"),
                sample_indicator("ema_slow", "ema(60)"),
                sample_indicator("rsi14", "rsi(14)"),
                sample_indicator("bb_hi", "bollinger_upper(20, 2.0)"),
                sample_indicator("macd_h", "macd_histogram(12, 26, 9)"),
            ],
            states: vec![CompactStateSpec {
                id: "cooldown".into(),
                initial: 0.0,
                scope: PolicyStateScope::Episode,
                next: "if(in_position, cooldown + 1, 0)".into(),
            }],
            rules: vec![
                CompactRuleSpec {
                    id: "exit_profit_or_stop".into(),
                    role: Some(PolicyConditionRole::Exit),
                    when: "position == LONG and (px >= bb_hi or unrealized_return_bps <= -150 or held_bars >= 24)"
                        .into(),
                    target: "0.0".into(),
                },
                CompactRuleSpec {
                    id: "enter_pullback".into(),
                    role: Some(PolicyConditionRole::Entry),
                    when: "position == CASH and ema_fast > ema_slow and rsi14 < 35 and macd_h > 0 and cooldown == 0"
                        .into(),
                    target: "clamp(1.0 - abs(cost_trailing_drawdown_bps) / 10000, 0.25, 1.0)".into(),
                },
            ],
            fallback: "HOLD".into(),
            signal_expiry: Some(PolicySignalExpiry::DecisionBars { bars: 2 }),
        };

        let report = compile_compact_policy(&spec, Some(CandleInterval::H1))?;
        report.definition.validate()?;
        assert_eq!(
            report.definition_digest,
            ContentHash::of_value(&report.definition)?
        );
        assert_eq!(report.ast_metrics.indicator_count, 6);
        assert_eq!(report.ast_metrics.state_count, 1);
        assert_eq!(report.ast_metrics.rule_count, 2);
        assert!(
            report.static_warnings.is_empty(),
            "unexpected warnings: {:?}",
            report.static_warnings
        );

        let PolicyProgram::Rules { ref program } = report.definition.program else {
            return Err(LabError::Internal("expected rules program".into()));
        };
        match &program.rules[1].condition {
            BoolExpr::And { conditions } => assert_eq!(conditions.len(), 5),
            other => {
                return Err(LabError::Internal(format!(
                    "expected flattened And, got {other:?}"
                )));
            }
        }
        assert_eq!(program.condition_roles.len(), 2);
        assert_eq!(
            program.condition_roles[0].ast_path,
            "rule:exit_profit_or_stop:when"
        );
        assert_eq!(
            program.condition_roles[1].ast_path,
            "rule:enter_pullback:when"
        );
        Ok(())
    }

    #[test]
    fn entry_quota_role_auto_binds_exact_and_clause_path_and_validates() -> Result<(), LabError> {
        let spec = CompactPolicySpec {
            name: "Quota Guarded Breakout".into(),
            description: "Tests auto-path binding for ENTRY_QUOTA".into(),
            indicators: vec![
                sample_indicator("px", "close"),
                sample_indicator("hi20", "prior_high(20)"),
            ],
            states: vec![CompactStateSpec {
                id: "entries_used".into(),
                initial: 0.0,
                scope: PolicyStateScope::Global,
                next: "if(crosses_above(px, hi20), entries_used + 1, entries_used)".into(),
            }],
            rules: vec![CompactRuleSpec {
                id: "enter_limited".into(),
                role: Some(PolicyConditionRole::EntryQuota),
                when: "is_cash && crosses_above(px, hi20) && entries_used < 5".into(),
                target: "1.0".into(),
            }],
            fallback: "hold".into(),
            signal_expiry: None,
        };

        let report = compile_compact_policy(&spec, Some(CandleInterval::H1))?;
        report.definition.validate()?;
        let PolicyProgram::Rules { ref program } = report.definition.program else {
            return Err(LabError::Internal("expected rules program".into()));
        };
        assert_eq!(
            program.condition_roles,
            vec![PolicyConditionRoleDeclaration {
                ast_path: "rule:enter_limited:when:and:2".into(),
                role: PolicyConditionRole::EntryQuota,
            }]
        );
        // prior_high(20) warmup = 21, plus +1 for crosses_above = 22.
        assert_eq!(report.required_warmup.len(), 1);
        assert_eq!(report.required_warmup[0].warmup_bars, 22);
        Ok(())
    }

    #[test]
    fn cross_market_and_mtf_warmup_extraction_separates_streams_deterministically()
    -> Result<(), LabError> {
        let spec = CompactPolicySpec {
            name: "Cross-Market MTF Regime".into(),
            description: "M15 altcoin conditioned on H4 self trend and H1 KRW-BTC regime".into(),
            indicators: vec![
                sample_indicator("px", "close"),
                sample_indicator("rsi_m15", "rsi(14)"),
                sample_indicator("ema_h4", "ema(close, 60, interval=h4)"),
                sample_indicator("btc_sma_h1", "sma(200, interval=h1, market=KRW-BTC)"),
                sample_indicator("btc_roc_h1", "roc(12, market=KRW-BTC, interval=h1)"),
            ],
            states: Vec::new(),
            rules: vec![CompactRuleSpec {
                id: "enter".into(),
                role: Some(PolicyConditionRole::Entry),
                when: "position == CASH and px > ema_h4 and rsi_m15 < 35 and btc_sma_h1 > 0 and btc_roc_h1 > 0".into(),
                target: "0.8".into(),
            }],
            fallback: "HOLD".into(),
            signal_expiry: None,
        };

        let report = compile_compact_policy(&spec, Some(CandleInterval::M15))?;
        report.definition.validate()?;
        let PolicyProgram::Rules { ref program } = report.definition.program else {
            return Err(LabError::Internal("expected rules program".into()));
        };
        let btc_ind = program
            .indicators
            .iter()
            .find(|ind| ind.id == "btc_sma_h1")
            .ok_or_else(|| LabError::Internal("missing btc_sma_h1".into()))?;
        assert_eq!(
            btc_ind.source_market,
            Some(MarketId::parse_upbit("KRW-BTC")?)
        );
        assert_eq!(
            report.required_warmup,
            vec![
                CompiledSourceWarmup {
                    source_market: None,
                    source_interval: Some(CandleInterval::M15),
                    warmup_bars: 15, // rsi(14) -> 15
                },
                CompiledSourceWarmup {
                    source_market: None,
                    source_interval: Some(CandleInterval::H4),
                    warmup_bars: 60, // ema(60) -> 60
                },
                CompiledSourceWarmup {
                    source_market: Some(MarketId::parse_upbit("KRW-BTC")?),
                    source_interval: Some(CandleInterval::H1),
                    warmup_bars: 200, // max(sma(200)=200, roc(12)=13)
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn static_linter_flags_unused_indicator_unused_state_shadowed_exit_and_tautology()
    -> Result<(), LabError> {
        let spec = CompactPolicySpec {
            name: "Linted Policy".into(),
            description: String::new(),
            indicators: vec![
                sample_indicator("px", "close"),
                sample_indicator("unused_atr", "atr(14)"),
            ],
            states: vec![CompactStateSpec {
                id: "dead_counter".into(),
                initial: 0.0,
                scope: PolicyStateScope::Global,
                next: "dead_counter + 1".into(),
            }],
            rules: vec![
                CompactRuleSpec {
                    id: "unguarded_entry".into(),
                    role: None,
                    when: "px > 100".into(),
                    target: "1.0".into(),
                },
                CompactRuleSpec {
                    id: "always_true".into(),
                    role: None,
                    when: "1 + 1 == 2".into(),
                    target: "HOLD".into(),
                },
                CompactRuleSpec {
                    id: "late_exit".into(),
                    role: Some(PolicyConditionRole::Exit),
                    when: "in_position and px < 90".into(),
                    target: "0.0".into(),
                },
            ],
            fallback: "HOLD".into(),
            signal_expiry: None,
        };

        let report = compile_compact_policy(&spec, None)?;
        let codes = report
            .static_warnings
            .iter()
            .map(|warning| warning.code.as_str())
            .collect::<Vec<_>>();
        assert!(codes.contains(&"UNUSED_INDICATOR"), "codes: {codes:?}");
        assert!(codes.contains(&"UNUSED_STATE"), "codes: {codes:?}");
        assert!(
            codes.contains(&"EXIT_SHADOWED_BY_EARLIER_RULE"),
            "codes: {codes:?}"
        );
        assert!(
            codes.contains(&"TAUTOLOGICAL_RULE_SHADOWS_LATER_RULES"),
            "codes: {codes:?}"
        );
        Ok(())
    }

    #[test]
    fn fails_closed_on_unknown_identifier_excessive_depth_and_malformed_syntax() {
        let unknown_spec = CompactPolicySpec {
            name: "Unknown Ident".into(),
            description: String::new(),
            indicators: vec![sample_indicator("px", "close")],
            states: Vec::new(),
            rules: vec![CompactRuleSpec {
                id: "r1".into(),
                role: None,
                when: "px > nonexistent_signal".into(),
                target: "1.0".into(),
            }],
            fallback: "HOLD".into(),
            signal_expiry: None,
        };
        assert!(matches!(
            compile_compact_policy(&unknown_spec, None),
            Err(LabError::InvalidConfig(_))
        ));

        let deep_target = format!("{}px{}", "abs(".repeat(13), ")".repeat(13));
        let deep_spec = CompactPolicySpec {
            name: "Too Deep".into(),
            description: String::new(),
            indicators: vec![sample_indicator("px", "close")],
            states: Vec::new(),
            rules: vec![CompactRuleSpec {
                id: "r1".into(),
                role: None,
                when: "px > 0".into(),
                target: deep_target,
            }],
            fallback: "HOLD".into(),
            signal_expiry: None,
        };
        assert!(matches!(
            compile_compact_policy(&deep_spec, None),
            Err(LabError::ResourceLimit(_))
        ));

        let malformed_spec = CompactPolicySpec {
            name: "Malformed".into(),
            description: String::new(),
            indicators: vec![sample_indicator("px", "close")],
            states: Vec::new(),
            rules: vec![CompactRuleSpec {
                id: "r1".into(),
                role: None,
                when: "px = 100".into(),
                target: "1.0".into(),
            }],
            fallback: "HOLD".into(),
            signal_expiry: None,
        };
        assert!(matches!(
            compile_compact_policy(&malformed_spec, None),
            Err(LabError::InvalidConfig(_))
        ));
    }

    #[test]
    fn supports_all_24_indicator_variants_and_parenthesized_numeric_comparisons()
    -> Result<(), LabError> {
        let indicators = [
            ("o", "open"),
            ("h", "high"),
            ("l", "low"),
            ("c", "close"),
            ("v", "volume"),
            ("qt", "quote_turnover"),
            ("s", "sma(10)"),
            ("e", "ema(10)"),
            ("r", "rsi(14)"),
            ("sv", "sample_vol(20)"),
            ("av", "annual_vol(20)"),
            ("ph", "prior_high(20)"),
            ("pl", "prior_low(20)"),
            ("a", "atr(14)"),
            ("bu", "bollinger_upper(20, 2.0)"),
            ("bl", "bollinger_lower(20, 2.0)"),
            ("bbw", "bollinger_bandwidth(20, 2.0)"),
            ("bpb", "bollinger_percent_b(20, 2.0)"),
            ("ml", "macd_line(12, 26)"),
            ("ms", "macd_signal(12, 26, 9)"),
            ("mh", "macd_histogram(12, 26, 9)"),
            ("z", "z_score(20)"),
            ("rc", "roc(12)"),
            ("dd", "drawdown_from_high(20)"),
        ];
        for (id, expr) in indicators {
            let parsed = parse_indicator_expr(id, expr)?;
            assert_eq!(parsed.id, id);
        }

        // Verify `(a + b) > c` and `(if(a > b, 1, 2) + 3) > 4` parse cleanly.
        let ind_set = BTreeSet::from(["a".to_owned(), "b".to_owned(), "c".to_owned()]);
        let state_set = BTreeSet::new();
        let cmp = parse_bool_expression("(a + b) * 2 > c", &ind_set, &state_set, "test")?;
        assert!(matches!(
            cmp,
            BoolExpr::Compare {
                comparison: CompareOp::Gt,
                ..
            }
        ));

        let nested_if = parse_bool_expression(
            "(if(a > b, 1, 2) + 3) >= c and (not is_long)",
            &ind_set,
            &state_set,
            "test",
        )?;
        assert!(matches!(nested_if, BoolExpr::And { .. }));
        Ok(())
    }
}
