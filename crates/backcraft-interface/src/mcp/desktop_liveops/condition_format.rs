//! Policy AST expression compiler, 12-path builtin formula synthesizer,
//! and Korean condition outcome / evidence formatters for `LiveOps`.

use super::{
    ConditionOutcomeStatusDto, ConditionOutcomeToneDto, ResolvedConditionEvidenceDto,
    ResolvedConditionOutcomeDto, ResolvedConditionRowDto,
};
use crate::contracts::{
    BoolExpr, CandleInterval, CompareOp, NumericExpr, PolicyConditionEvidence,
    PolicyConditionOutcome, PolicyConditionReason, PolicyConditionRole, PolicyConditionTrace,
    PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyRevision, PolicyTarget,
    PositionState, RulesProgram, StateParameters, StrategySpec,
};
use std::collections::{HashMap, HashSet};

const MAX_AST_FORMAT_DEPTH: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InequalityNotationMode {
    NegatedSymbol,
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "test exercises alternate notation mode")
    )]
    ObservedClause,
}

pub(super) struct BuiltinConditionResolution {
    pub(super) role: PolicyConditionRole,
    pub(super) display_name: &'static str,
    pub(super) expression: Option<String>,
    pub(super) tier: u8,
}

const fn extract_state_params(spec: &StrategySpec) -> Option<&StateParameters> {
    match spec {
        StrategySpec::S1 { state }
        | StrategySpec::S4 { state, .. }
        | StrategySpec::S5 { state }
        | StrategySpec::S1CoverageControl { state } => Some(state),
        StrategySpec::S2 { .. } | StrategySpec::S3 { .. } | StrategySpec::BuyAndHold => None,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive 12-path builtin strategy condition dictionary"
)]
pub(super) fn resolve_builtin_condition(
    ast_path: &str,
    strategy: Option<&StrategySpec>,
) -> Option<BuiltinConditionResolution> {
    let trimmed = ast_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let key = trimmed.strip_prefix("builtin:").unwrap_or(trimmed);

    let (role, display_name, fallback_name, expr) = match key {
        "entry:close_gt_upper_band" => (
            PolicyConditionRole::Entry,
            "상단 변동성 밴드 돌파",
            "종가 > 상단 변동성 밴드",
            strategy.and_then(extract_state_params).map(|st| {
                format!(
                    "종가 > EMA({}) × (1 + {} × 변동성({}))",
                    st.ema_length,
                    fmt_expr_f64(st.k),
                    st.vol_length
                )
            }),
        ),
        "entry:close_gt_prior_entry_high" => (
            PolicyConditionRole::Entry,
            "직전 구간 최고가 돌파",
            "종가 > 직전 구간 최고가",
            strategy.and_then(|spec| match spec {
                StrategySpec::S2 { entry_length, .. } => {
                    Some(format!("종가 > 직전 {entry_length}봉 최고가"))
                }
                _ => None,
            }),
        ),
        "entry:close_gt_ema" => (
            PolicyConditionRole::Entry,
            "추세 기준선 상회",
            "종가 > 추세 EMA",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 { trend_length, .. } => {
                    Some(format!("종가 > EMA({trend_length})"))
                }
                _ => None,
            }),
        ),
        "entry:rsi_lt_entry_threshold" => (
            PolicyConditionRole::Entry,
            "RSI 눌림목 진입",
            "RSI < 진입 기준값",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 {
                    rsi_length,
                    entry_threshold,
                    ..
                } => Some(format!(
                    "RSI({rsi_length}) < {}",
                    fmt_expr_f64(*entry_threshold)
                )),
                _ => None,
            }),
        ),
        "entry:starts_from_cash" => (
            PolicyConditionRole::Entry,
            "현금 상태에서 최초 진입",
            "보유 상태 = 현금",
            strategy.map(|_| "보유 상태 = 현금".to_owned()),
        ),
        "exit:close_lt_lower_band" => (
            PolicyConditionRole::Exit,
            "하단 변동성 밴드 이탈",
            "종가 < 하단 변동성 밴드",
            strategy.and_then(extract_state_params).map(|st| {
                format!(
                    "종가 < EMA({}) × (1 − {} × 변동성({}))",
                    st.ema_length,
                    fmt_expr_f64(st.k),
                    st.vol_length
                )
            }),
        ),
        "exit:close_lt_prior_exit_low" => (
            PolicyConditionRole::Exit,
            "직전 구간 최저가 이탈",
            "종가 < 직전 구간 최저가",
            strategy.and_then(|spec| match spec {
                StrategySpec::S2 { exit_length, .. } => {
                    Some(format!("종가 < 직전 {exit_length}봉 최저가"))
                }
                _ => None,
            }),
        ),
        "exit:close_lt_ema" => (
            PolicyConditionRole::Exit,
            "추세 기준선 하회",
            "종가 < 추세 EMA",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 { trend_length, .. } => {
                    Some(format!("종가 < EMA({trend_length})"))
                }
                _ => None,
            }),
        ),
        "exit:rsi_gt_exit_threshold" => (
            PolicyConditionRole::Exit,
            "RSI 회복 청산",
            "RSI > 청산 기준값",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 {
                    rsi_length,
                    exit_threshold,
                    ..
                } => Some(format!(
                    "RSI({rsi_length}) > {}",
                    fmt_expr_f64(*exit_threshold)
                )),
                _ => None,
            }),
        ),
        "exit:held_bars_gte_maximum" => (
            PolicyConditionRole::Exit,
            "최대 보유 봉 수 도달",
            "보유 봉 수 ≥ 최대 보유 한도",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 {
                    max_holding_bars, ..
                } => Some(format!("보유 봉 수 ≥ {max_holding_bars}")),
                _ => None,
            }),
        ),
        "rebalance:target_distance_within_band" => (
            PolicyConditionRole::Filter,
            "비중 재조정 허용 범위 이내",
            "|목표 비중 − 현재 비중| ≤ 재조정 허용 폭",
            strategy.and_then(|spec| match spec {
                StrategySpec::S4 { rebalance_band, .. } => Some(format!(
                    "|목표 비중 − 현재 비중| ≤ {}",
                    rebalance_band.get()
                )),
                _ => None,
            }),
        ),
        "action:target_equals_actual_weight" => (
            PolicyConditionRole::Filter,
            "목표 비중과 현재 비중 일치",
            "목표 비중 = 현재 비중",
            strategy.map(|_| "목표 비중 = 현재 비중".to_owned()),
        ),
        _ => return None,
    };

    if expr.is_some() {
        Some(BuiltinConditionResolution {
            role,
            display_name,
            expression: expr,
            tier: 1,
        })
    } else {
        Some(BuiltinConditionResolution {
            role,
            display_name: fallback_name,
            expression: None,
            tier: 2,
        })
    }
}

struct RulesAstMap {
    expressions: HashMap<String, String>,
    declared_roles: HashMap<String, PolicyConditionRole>,
}

const fn interval_code(interval: CandleInterval) -> &'static str {
    match interval {
        CandleInterval::M1 => "m1",
        CandleInterval::M5 => "m5",
        CandleInterval::M15 => "m15",
        CandleInterval::H1 => "h1",
        CandleInterval::H4 => "h4",
        CandleInterval::D1 => "d1",
    }
}

const fn compare_op_symbol(op: CompareOp) -> &'static str {
    match op {
        CompareOp::Gt => ">",
        CompareOp::Gte => "≥",
        CompareOp::Lt => "<",
        CompareOp::Lte => "≤",
        CompareOp::Eq => "=",
    }
}

fn format_indicator_label(ind: &PolicyIndicator) -> String {
    let suffix = ind.source_interval.map_or_else(String::new, |interval| {
        format!("[{}]", interval_code(interval))
    });
    match &ind.indicator {
        PolicyIndicatorKind::Open => format!("시가{suffix}"),
        PolicyIndicatorKind::High => format!("고가{suffix}"),
        PolicyIndicatorKind::Low => format!("저가{suffix}"),
        PolicyIndicatorKind::Close => format!("종가{suffix}"),
        PolicyIndicatorKind::Volume => format!("거래량{suffix}"),
        PolicyIndicatorKind::QuoteTurnover => format!("거래대금{suffix}"),
        PolicyIndicatorKind::Sma { window } => format!("SMA({window}){suffix}"),
        PolicyIndicatorKind::Ema { window } => format!("EMA({window}){suffix}"),
        PolicyIndicatorKind::Rsi { window } => format!("RSI({window}){suffix}"),
        PolicyIndicatorKind::SampleVol { window } => format!("표본변동성({window}){suffix}"),
        PolicyIndicatorKind::AnnualVol { window } => format!("연율변동성({window}){suffix}"),
        PolicyIndicatorKind::PriorHigh { window } => format!("직전최고가({window}){suffix}"),
        PolicyIndicatorKind::PriorLow { window } => format!("직전최저가({window}){suffix}"),
        PolicyIndicatorKind::Atr { window } => format!("ATR({window}){suffix}"),
        PolicyIndicatorKind::BollingerUpper { window, multiplier } => {
            format!(
                "볼린저상단({window}, {}){suffix}",
                fmt_expr_f64(*multiplier)
            )
        }
        PolicyIndicatorKind::BollingerLower { window, multiplier } => {
            format!(
                "볼린저하단({window}, {}){suffix}",
                fmt_expr_f64(*multiplier)
            )
        }
        PolicyIndicatorKind::BollingerBandwidth { window, multiplier } => {
            format!("볼린저폭({window}, {}){suffix}", fmt_expr_f64(*multiplier))
        }
        PolicyIndicatorKind::BollingerPercentB { window, multiplier } => {
            format!("볼린저%B({window}, {}){suffix}", fmt_expr_f64(*multiplier))
        }
        PolicyIndicatorKind::MacdLine {
            fast_window,
            slow_window,
        } => format!("MACD({fast_window}, {slow_window}){suffix}"),
        PolicyIndicatorKind::MacdSignal {
            fast_window,
            slow_window,
            signal_window,
        } => format!("MACD시그널({fast_window}, {slow_window}, {signal_window}){suffix}"),
        PolicyIndicatorKind::MacdHistogram {
            fast_window,
            slow_window,
            signal_window,
        } => format!("MACD히스토그램({fast_window}, {slow_window}, {signal_window}){suffix}"),
        PolicyIndicatorKind::ZScore { window } => format!("Z점수({window}){suffix}"),
        PolicyIndicatorKind::Roc { window } => format!("변화율({window}){suffix}"),
        PolicyIndicatorKind::DrawdownFromHigh { window } => {
            format!("고점대비낙폭({window}){suffix}")
        }
    }
}

fn format_numeric_expr(
    expr: &NumericExpr,
    indicators: &HashMap<&str, &PolicyIndicator>,
    state_ids: &HashSet<&str>,
    depth: usize,
) -> Option<String> {
    if depth > MAX_AST_FORMAT_DEPTH {
        return None;
    }
    match expr {
        NumericExpr::Constant { value } => value.is_finite().then(|| fmt_expr_f64(*value)),
        NumericExpr::Indicator { id } => indicators
            .get(id.as_str())
            .map(|indicator| format_indicator_label(indicator)),
        NumericExpr::State { id } => state_ids
            .contains(id.as_str())
            .then(|| "누적 상태값".to_owned()),
        NumericExpr::Add { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("({lhs} + {rhs})"))
        }
        NumericExpr::Sub { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("({lhs} − {rhs})"))
        }
        NumericExpr::Mul { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("({lhs} × {rhs})"))
        }
        NumericExpr::Div { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("({lhs} ÷ {rhs})"))
        }
        NumericExpr::Min { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("최솟값({lhs}, {rhs})"))
        }
        NumericExpr::Max { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("최댓값({lhs}, {rhs})"))
        }
        NumericExpr::Abs { value } => {
            let inner = format_numeric_expr(value, indicators, state_ids, depth + 1)?;
            Some(format!("|{inner}|"))
        }
        NumericExpr::Clamp { value, min, max } => {
            let val = format_numeric_expr(value, indicators, state_ids, depth + 1)?;
            let lo = format_numeric_expr(min, indicators, state_ids, depth + 1)?;
            let hi = format_numeric_expr(max, indicators, state_ids, depth + 1)?;
            Some(format!("범위제한({val}, {lo}..{hi})"))
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            let cond = format_bool_expr(condition, indicators, state_ids, depth + 1)?;
            let then_str = format_numeric_expr(then_value, indicators, state_ids, depth + 1)?;
            let else_str = format_numeric_expr(else_value, indicators, state_ids, depth + 1)?;
            Some(format!("(조건 {cond} ? {then_str} : {else_str})"))
        }
        other => numeric_operand_ko(other).map(str::to_owned),
    }
}

const fn numeric_operand_ko(expr: &NumericExpr) -> Option<&'static str> {
    match expr {
        NumericExpr::ActualWeight => Some("현재 비중"),
        NumericExpr::ActualQty => Some("보유 수량"),
        NumericExpr::HeldBars => Some("보유 봉 수"),
        NumericExpr::HeldSeconds => Some("보유 시간(초)"),
        NumericExpr::EntryPrice => Some("진입가"),
        NumericExpr::UnrealizedReturnBps => Some("미실현 수익률(bps)"),
        NumericExpr::TrailingDrawdownBps => Some("추적 낙폭(bps)"),
        NumericExpr::AvgEntryPrice => Some("평균 진입가"),
        NumericExpr::AvgCostPrice => Some("평균 단가"),
        NumericExpr::CostBasisKrw => Some("매수 원금"),
        NumericExpr::AllocatedEntryFeeKrw => Some("진입 수수료"),
        NumericExpr::TotalCostBasisKrw => Some("총 매수 원가"),
        NumericExpr::CostReturnBps => Some("원가 수익률(bps)"),
        NumericExpr::GrossUnrealizedPnlKrw => Some("총 미실현 손익"),
        NumericExpr::NetUnrealizedPnlKrw => Some("순 미실현 손익"),
        NumericExpr::NetUnrealizedReturnBps => Some("순 미실현 수익률(bps)"),
        NumericExpr::LiquidationNetPnlKrw => Some("청산 추정 순손익"),
        NumericExpr::LiquidationNetReturnBps => Some("청산 추정 수익률(bps)"),
        NumericExpr::RoundTripCostKrw => Some("왕복 비용"),
        NumericExpr::RoundTripCostBps => Some("왕복 비용(bps)"),
        NumericExpr::EpisodePeakClose => Some("보유 중 최고 종가"),
        NumericExpr::EpisodeTroughClose => Some("보유 중 최저 종가"),
        NumericExpr::PeakCostReturnBps => Some("최고 원가 수익률(bps)"),
        NumericExpr::CostTrailingDrawdownBps => Some("원가 추적 낙폭(bps)"),
        NumericExpr::PeakLiquidationNetPnlKrw => Some("최고 청산 순손익"),
        NumericExpr::PeakLiquidationReturnBps => Some("최고 청산 수익률(bps)"),
        NumericExpr::BarRangeBps => Some("봉 고저폭(bps)"),
        NumericExpr::BarBodyBps => Some("봉 몸통폭(bps)"),
        NumericExpr::CloseLocation => Some("종가 위치"),
        NumericExpr::EpisodeFillCount => Some("보유 중 체결 횟수"),
        NumericExpr::LastFillPrice => Some("최근 체결가"),
        NumericExpr::SecondsSinceLastFill => Some("최근 체결 후 경과(초)"),
        NumericExpr::MoveSinceLastFillBps => Some("최근 체결 후 변동(bps)"),
        NumericExpr::UtcHour => Some("시각(시)"),
        NumericExpr::UtcMinute => Some("시각(분)"),
        NumericExpr::EvidenceMultiplier => Some("근거 배수"),
        NumericExpr::EvidenceCoverage => Some("근거 충족률"),
        _ => None,
    }
}

fn format_bool_expr(
    expr: &BoolExpr,
    indicators: &HashMap<&str, &PolicyIndicator>,
    state_ids: &HashSet<&str>,
    depth: usize,
) -> Option<String> {
    if depth > MAX_AST_FORMAT_DEPTH {
        return None;
    }
    match expr {
        BoolExpr::Compare {
            comparison,
            left,
            right,
        } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("{lhs} {} {rhs}", compare_op_symbol(*comparison)))
        }
        BoolExpr::CrossesAbove { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("{lhs} 상향 돌파 {rhs}"))
        }
        BoolExpr::CrossesBelow { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("{lhs} 하향 이탈 {rhs}"))
        }
        BoolExpr::PositionIs { state } => {
            Some(format!("보유 상태 = {}", label_of_position_state(*state)))
        }
        BoolExpr::Not { condition } => {
            let inner = format_bool_expr(condition, indicators, state_ids, depth + 1)?;
            Some(format!("아님({inner})"))
        }
        BoolExpr::And { conditions } => {
            if conditions.is_empty() {
                return None;
            }
            let mut parts = Vec::with_capacity(conditions.len());
            for child in conditions {
                parts.push(format_bool_expr(child, indicators, state_ids, depth + 1)?);
            }
            Some(parts.join(" 그리고 "))
        }
        BoolExpr::Or { conditions } => {
            if conditions.is_empty() {
                return None;
            }
            let mut parts = Vec::with_capacity(conditions.len());
            for child in conditions {
                parts.push(format_bool_expr(child, indicators, state_ids, depth + 1)?);
            }
            Some(parts.join(" 또는 "))
        }
    }
}

struct RulesAstVisitor<'a> {
    indicators: HashMap<&'a str, &'a PolicyIndicator>,
    state_ids: HashSet<&'a str>,
    expressions: HashMap<String, String>,
}

impl RulesAstVisitor<'_> {
    fn visit_numeric(&mut self, expr: &NumericExpr, path: &str, depth: usize) {
        if depth > MAX_AST_FORMAT_DEPTH {
            return;
        }
        match expr {
            NumericExpr::Add { left, right }
            | NumericExpr::Sub { left, right }
            | NumericExpr::Mul { left, right }
            | NumericExpr::Div { left, right }
            | NumericExpr::Min { left, right }
            | NumericExpr::Max { left, right } => {
                self.visit_numeric(left, &format!("{path}:left"), depth + 1);
                self.visit_numeric(right, &format!("{path}:right"), depth + 1);
            }
            NumericExpr::Abs { value } => {
                self.visit_numeric(value, &format!("{path}:value"), depth + 1);
            }
            NumericExpr::Clamp { value, min, max } => {
                self.visit_numeric(value, &format!("{path}:value"), depth + 1);
                self.visit_numeric(min, &format!("{path}:min"), depth + 1);
                self.visit_numeric(max, &format!("{path}:max"), depth + 1);
            }
            NumericExpr::If {
                condition,
                then_value,
                else_value,
            } => {
                self.visit_bool(condition, &format!("{path}:if"), depth + 1);
                self.visit_numeric(then_value, &format!("{path}:then"), depth + 1);
                self.visit_numeric(else_value, &format!("{path}:else"), depth + 1);
            }
            _ => {}
        }
    }

    fn visit_bool(&mut self, expr: &BoolExpr, path: &str, depth: usize) {
        if depth > MAX_AST_FORMAT_DEPTH {
            return;
        }
        if let Some(formatted) = format_bool_expr(expr, &self.indicators, &self.state_ids, 0) {
            self.expressions.insert(path.to_owned(), formatted);
        }
        match expr {
            BoolExpr::Compare { left, right, .. }
            | BoolExpr::CrossesAbove { left, right }
            | BoolExpr::CrossesBelow { left, right } => {
                self.visit_numeric(left, &format!("{path}:left"), depth + 1);
                self.visit_numeric(right, &format!("{path}:right"), depth + 1);
            }
            BoolExpr::And { conditions } => {
                for (idx, child) in conditions.iter().enumerate() {
                    self.visit_bool(child, &format!("{path}:and:{idx}"), depth + 1);
                }
            }
            BoolExpr::Or { conditions } => {
                for (idx, child) in conditions.iter().enumerate() {
                    self.visit_bool(child, &format!("{path}:or:{idx}"), depth + 1);
                }
            }
            BoolExpr::Not { condition } => {
                self.visit_bool(condition, &format!("{path}:not"), depth + 1);
            }
            BoolExpr::PositionIs { .. } => {}
        }
    }

    fn visit_target(&mut self, target: &PolicyTarget, path: &str) {
        if let PolicyTarget::Weight { value } = target {
            self.visit_numeric(value, path, 0);
        }
    }
}

fn build_rules_ast_map(program: &RulesProgram) -> RulesAstMap {
    let mut visitor = RulesAstVisitor {
        indicators: program
            .indicators
            .iter()
            .map(|ind| (ind.id.as_str(), ind))
            .collect(),
        state_ids: program.states.iter().map(|st| st.id.as_str()).collect(),
        expressions: HashMap::new(),
    };
    let declared_roles = program
        .condition_roles
        .iter()
        .map(|decl| (decl.ast_path.clone(), decl.role))
        .collect::<HashMap<_, _>>();

    for st in &program.states {
        visitor.visit_numeric(&st.next, &format!("state:{}:next", st.id), 0);
    }
    for rule in &program.rules {
        visitor.visit_bool(&rule.condition, &format!("rule:{}:when", rule.id), 0);
        visitor.visit_target(&rule.target, &format!("rule:{}:target", rule.id));
    }
    visitor.visit_target(&program.fallback, "fallback");

    RulesAstMap {
        expressions: visitor.expressions,
        declared_roles,
    }
}

fn strip_numeric_subpath(ast_path: &str) -> (&str, bool) {
    const SUFFIXES: [&str; 7] = [
        ":left", ":right", ":value", ":min", ":max", ":then", ":else",
    ];
    let mut current = ast_path;
    let mut stripped = false;
    loop {
        let mut matched = false;
        for suffix in SUFFIXES {
            if let Some(prefix) = current.strip_suffix(suffix) {
                current = prefix;
                stripped = true;
                matched = true;
                break;
            }
        }
        if !matched {
            return (current, stripped);
        }
    }
}

const fn role_counter_index(role: PolicyConditionRole) -> usize {
    match role {
        PolicyConditionRole::Unspecified => 0,
        PolicyConditionRole::Entry => 1,
        PolicyConditionRole::EntryQuota => 2,
        PolicyConditionRole::Filter => 3,
        PolicyConditionRole::Exit => 4,
        PolicyConditionRole::Classification => 5,
    }
}

pub(super) fn resolve_condition_rows(
    traces: &[PolicyConditionTrace],
    policy_revision: Option<&PolicyRevision>,
    mode: InequalityNotationMode,
) -> Vec<ResolvedConditionRowDto> {
    if traces.is_empty() {
        return Vec::new();
    }

    let program = policy_revision.map(|rev| &rev.snapshot.definition.program);
    let rules_map = match program {
        Some(PolicyProgram::Rules { program }) => Some(build_rules_ast_map(program)),
        _ => None,
    };
    let builtin_strategy = match program {
        Some(PolicyProgram::Builtin { strategy }) => Some(strategy),
        _ => None,
    };

    let explicit_paths = traces
        .iter()
        .filter(|row| !strip_numeric_subpath(&row.ast_path).1)
        .map(|row| row.ast_path.as_str())
        .collect::<HashSet<_>>();

    let mut seen_attributed_parents = HashSet::new();
    let mut role_counters = [0_usize; 6];
    let mut rows = Vec::with_capacity(traces.len());

    for trace in traces {
        let (base_path, is_subpath) = strip_numeric_subpath(&trace.ast_path);
        if is_subpath
            && (explicit_paths.contains(base_path) || !seen_attributed_parents.insert(base_path))
        {
            continue;
        }
        rows.push(resolve_single_condition_row(
            trace,
            base_path,
            rules_map.as_ref(),
            builtin_strategy,
            &mut role_counters,
            mode,
        ));
    }

    rows
}

fn resolve_single_condition_row(
    trace: &PolicyConditionTrace,
    base_path: &str,
    rules_map: Option<&RulesAstMap>,
    builtin_strategy: Option<&StrategySpec>,
    role_counters: &mut [usize; 6],
    mode: InequalityNotationMode,
) -> ResolvedConditionRowDto {
    let outcome = normalize_outcome(&trace.outcome);
    let evidence = format_evidence(trace.evidence.as_ref(), &outcome, mode);
    let builtin_candidate = resolve_builtin_condition(base_path, builtin_strategy);

    let effective_role = if trace.role != PolicyConditionRole::Unspecified {
        trace.role
    } else if let Some(role) = rules_map.and_then(|map| map.declared_roles.get(base_path)) {
        *role
    } else if let Some(candidate) = &builtin_candidate {
        candidate.role
    } else {
        PolicyConditionRole::Unspecified
    };

    let counter_slot = &mut role_counters[role_counter_index(effective_role)];
    *counter_slot += 1;
    let next_ordinal = *counter_slot;
    let role_label = label_of_role(effective_role);

    let tier1 = if let Some(map) = rules_map {
        map.expressions.get(base_path).map(|expr| {
            let display_name = if effective_role == PolicyConditionRole::EntryQuota {
                format!("진입 한도 ({expr})")
            } else {
                expr.clone()
            };
            (expr.clone(), display_name)
        })
    } else if let Some(candidate) = &builtin_candidate
        && candidate.tier == 1
        && let Some(expr) = &candidate.expression
    {
        let display_name = if candidate.display_name == expr.as_str() {
            expr.clone()
        } else {
            format!("{} ({expr})", candidate.display_name)
        };
        Some((expr.clone(), display_name))
    } else {
        None
    };

    if let Some((expression, display_name)) = tier1 {
        return ResolvedConditionRowDto {
            ast_path: base_path.to_owned(),
            tier: 1,
            role: effective_role,
            role_label: role_label.to_owned(),
            display_name,
            expression: Some(expression),
            outcome,
            evidence,
            raw_trace: trace.clone(),
        };
    }

    let ordinal_name = format!("{role_label} {next_ordinal}");
    let display_name = trace.evidence.as_ref().map_or_else(
        || ordinal_name.clone(),
        |ev| format!("{ordinal_name} · {}", label_of_evidence_kind(ev)),
    );

    ResolvedConditionRowDto {
        ast_path: base_path.to_owned(),
        tier: 2,
        role: effective_role,
        role_label: role_label.to_owned(),
        display_name,
        expression: None,
        outcome,
        evidence,
        raw_trace: trace.clone(),
    }
}

pub(super) fn normalize_outcome(outcome: &PolicyConditionOutcome) -> ResolvedConditionOutcomeDto {
    match outcome {
        PolicyConditionOutcome::True => ResolvedConditionOutcomeDto {
            status: ConditionOutcomeStatusDto::True,
            reason: None,
            label: "충족".to_owned(),
            detail_label: "충족".to_owned(),
            tone: ConditionOutcomeToneDto::Ok,
            is_short_circuited: false,
        },
        PolicyConditionOutcome::False => ResolvedConditionOutcomeDto {
            status: ConditionOutcomeStatusDto::False,
            reason: None,
            label: "미충족".to_owned(),
            detail_label: "미충족".to_owned(),
            tone: ConditionOutcomeToneDto::Err,
            is_short_circuited: false,
        },
        PolicyConditionOutcome::NotEvaluated(reason) => {
            let is_short_circuited = matches!(
                reason,
                PolicyConditionReason::AndShortCircuit | PolicyConditionReason::OrShortCircuit
            );
            let detail_label = if is_short_circuited {
                "평가 안 함 (앞 조건에서 결정)".to_owned()
            } else {
                format!("평가 안 함 ({})", label_of_condition_reason(*reason))
            };
            ResolvedConditionOutcomeDto {
                status: ConditionOutcomeStatusDto::NotEvaluated,
                reason: Some(*reason),
                label: "평가 안 함".to_owned(),
                detail_label,
                tone: ConditionOutcomeToneDto::Muted,
                is_short_circuited,
            }
        }
        PolicyConditionOutcome::NotCaptured(reason) => ResolvedConditionOutcomeDto {
            status: ConditionOutcomeStatusDto::NotCaptured,
            reason: Some(*reason),
            label: "기록 없음".to_owned(),
            detail_label: format!("기록 없음 ({})", label_of_condition_reason(*reason)),
            tone: ConditionOutcomeToneDto::Warn,
            is_short_circuited: false,
        },
        PolicyConditionOutcome::Unknown(reason) => ResolvedConditionOutcomeDto {
            status: ConditionOutcomeStatusDto::Unknown,
            reason: Some(*reason),
            label: "확인 불가".to_owned(),
            detail_label: format!("확인 불가 ({})", label_of_condition_reason(*reason)),
            tone: ConditionOutcomeToneDto::Warn,
            is_short_circuited: false,
        },
    }
}

struct CompareMeta {
    met: &'static str,
    unmet: &'static str,
    met_sr: &'static str,
    unmet_sr: &'static str,
}

const fn compare_meta(op: CompareOp) -> CompareMeta {
    match op {
        CompareOp::Gt => CompareMeta {
            met: ">",
            unmet: "≯",
            met_sr: "초과",
            unmet_sr: "초과 아님",
        },
        CompareOp::Gte => CompareMeta {
            met: "≥",
            unmet: "≱",
            met_sr: "이상",
            unmet_sr: "이상 아님",
        },
        CompareOp::Lt => CompareMeta {
            met: "<",
            unmet: "≮",
            met_sr: "미만",
            unmet_sr: "미만 아님",
        },
        CompareOp::Lte => CompareMeta {
            met: "≤",
            unmet: "≰",
            met_sr: "이하",
            unmet_sr: "이하 아님",
        },
        CompareOp::Eq => CompareMeta {
            met: "=",
            unmet: "≠",
            met_sr: "같음",
            unmet_sr: "같지 않음",
        },
    }
}

fn format_comparison_strings(
    left: &str,
    op: CompareOp,
    right: &str,
    satisfied: Option<bool>,
    mode: InequalityNotationMode,
) -> (String, String) {
    let meta = compare_meta(op);
    match satisfied {
        Some(true) => (
            format!("{left} {} {right}", meta.met),
            format!("{left}, {right} {}", meta.met_sr),
        ),
        Some(false) => match mode {
            InequalityNotationMode::ObservedClause => (
                format!("관측 {left} · 조건 {} {right}", meta.met),
                format!("{left}, {right} {}", meta.unmet_sr),
            ),
            InequalityNotationMode::NegatedSymbol => (
                format!("{left} {} {right}", meta.unmet),
                format!("{left}, {right} {}", meta.unmet_sr),
            ),
        },
        None => (
            format!("관측 {left} · 기준 {} {right}", meta.met),
            format!("관측 {left}, 기준 {right} {} 확인 불가", meta.met_sr),
        ),
    }
}

pub(super) fn format_evidence(
    evidence: Option<&PolicyConditionEvidence>,
    outcome: &ResolvedConditionOutcomeDto,
    mode: InequalityNotationMode,
) -> ResolvedConditionEvidenceDto {
    let missing_sr = if outcome.is_short_circuited {
        "평가 안 함, 앞 조건에서 결정"
    } else {
        "근거 값 없음"
    };
    let Some(ev) = evidence else {
        return ResolvedConditionEvidenceDto {
            text: "—".to_owned(),
            sr_text: missing_sr.to_owned(),
            kind_label: "근거 없음".to_owned(),
        };
    };
    let kind_label = label_of_evidence_kind(ev).to_owned();
    if outcome.status == ConditionOutcomeStatusDto::NotEvaluated {
        return ResolvedConditionEvidenceDto {
            text: "—".to_owned(),
            sr_text: missing_sr.to_owned(),
            kind_label,
        };
    }

    let satisfied = match outcome.status {
        ConditionOutcomeStatusDto::True => Some(true),
        ConditionOutcomeStatusDto::False => Some(false),
        ConditionOutcomeStatusDto::Unknown
        | ConditionOutcomeStatusDto::NotEvaluated
        | ConditionOutcomeStatusDto::NotCaptured => None,
    };

    let (text, sr_text) = format_evidence_pair(ev, satisfied, mode);
    ResolvedConditionEvidenceDto {
        text,
        sr_text,
        kind_label,
    }
}

fn format_evidence_pair(
    ev: &PolicyConditionEvidence,
    satisfied: Option<bool>,
    mode: InequalityNotationMode,
) -> (String, String) {
    match ev {
        PolicyConditionEvidence::Comparison {
            left,
            comparison,
            right,
        } => {
            let lhs_val = left.get();
            let rhs_val = right.get();
            let has_fractional = !is_integer_f64(lhs_val) || !is_integer_f64(rhs_val);
            let lhs = format_operand_f64(lhs_val, has_fractional);
            let rhs = format_operand_f64(rhs_val, has_fractional);
            format_comparison_strings(&lhs, *comparison, &rhs, satisfied, mode)
        }
        PolicyConditionEvidence::CountComparison {
            left,
            comparison,
            right,
        } => {
            let lhs = group_numeric_text(&left.to_string());
            let rhs = group_numeric_text(&right.to_string());
            format_comparison_strings(&lhs, *comparison, &rhs, satisfied, mode)
        }
        PolicyConditionEvidence::WeightComparison {
            left,
            comparison,
            right,
        } => {
            let lhs = group_numeric_text(&left.get().to_string());
            let rhs = group_numeric_text(&right.get().to_string());
            format_comparison_strings(&lhs, *comparison, &rhs, satisfied, mode)
        }
        PolicyConditionEvidence::Position { expected, actual } => {
            let exp = label_of_position_state(*expected);
            let act = label_of_position_state(*actual);
            (
                format!("기대 {exp} · 실제 {act}"),
                format!("기대 상태 {exp}, 실제 상태 {act}"),
            )
        }
        PolicyConditionEvidence::WeightBand {
            target,
            actual,
            difference,
            band,
        } => {
            let target_s = group_numeric_text(&target.get().to_string());
            let actual_s = group_numeric_text(&actual.get().to_string());
            let diff_s = group_numeric_text(&difference.get().to_string());
            let band_s = group_numeric_text(&band.get().to_string());
            (
                format!("목표 {target_s} · 실제 {actual_s} (차이 {diff_s} / 허용 {band_s})"),
                format!(
                    "목표 비중 {target_s}, 실제 비중 {actual_s}, 차이 {diff_s}, 허용 범위 {band_s}"
                ),
            )
        }
        PolicyConditionEvidence::Crossing { previous, current } => {
            let cur_l = format_bare_f64(current.left.get());
            let cur_r = format_bare_f64(current.right.get());
            if let Some(prev) = previous {
                let prev_l = format_bare_f64(prev.left.get());
                let prev_r = format_bare_f64(prev.right.get());
                (
                    format!("직전 {prev_l}/{prev_r} · 현재 {cur_l}/{cur_r}"),
                    format!("직전 좌우 값 {prev_l} 대 {prev_r}, 현재 좌우 값 {cur_l} 대 {cur_r}"),
                )
            } else {
                (
                    format!("직전 이력 없음 · 현재 {cur_l}/{cur_r}"),
                    format!("직전 교차 이력 없음, 현재 좌우 값 {cur_l} 대 {cur_r}"),
                )
            }
        }
    }
}

const fn label_of_position_state(state: PositionState) -> &'static str {
    match state {
        PositionState::Cash => "현금",
        PositionState::Long => "보유",
    }
}

const fn label_of_condition_reason(reason: PolicyConditionReason) -> &'static str {
    match reason {
        PolicyConditionReason::AndShortCircuit | PolicyConditionReason::OrShortCircuit => {
            "앞 조건에서 결정"
        }
        PolicyConditionReason::IfBranchNotSelected => "선택되지 않은 분기",
        PolicyConditionReason::PriorRuleMatched => "선행 규칙 충족",
        PolicyConditionReason::RuleNotMatched => "규칙 미일치",
        PolicyConditionReason::CrossHistoryUnavailable => "이전 교차 이력 부족",
        PolicyConditionReason::TraceNotCaptured => "조건 기록 미수집",
        PolicyConditionReason::RiskLimitBlocked => "위험 한도 차단",
    }
}

const fn label_of_evidence_kind(evidence: &PolicyConditionEvidence) -> &'static str {
    match evidence {
        PolicyConditionEvidence::Comparison { .. } => "값 비교",
        PolicyConditionEvidence::Crossing { .. } => "교차 비교",
        PolicyConditionEvidence::Position { .. } => "보유 상태 비교",
        PolicyConditionEvidence::CountComparison { .. } => "횟수 비교",
        PolicyConditionEvidence::WeightBand { .. } => "비중 편차 비교",
        PolicyConditionEvidence::WeightComparison { .. } => "비중 비교",
    }
}

const fn label_of_role(role: PolicyConditionRole) -> &'static str {
    match role {
        PolicyConditionRole::Entry => "진입",
        PolicyConditionRole::EntryQuota => "진입 한도",
        PolicyConditionRole::Filter => "필터",
        PolicyConditionRole::Exit => "청산",
        PolicyConditionRole::Classification => "분류",
        PolicyConditionRole::Unspecified => "조건",
    }
}

fn is_zero_f64(value: f64) -> bool {
    value.to_bits() == 0.0_f64.to_bits() || value.to_bits() == (-0.0_f64).to_bits()
}

fn is_integer_f64(value: f64) -> bool {
    value.is_finite() && value.trunc().to_bits() == value.to_bits()
}

fn normalize_zero_f64(value: f64) -> f64 {
    if is_zero_f64(value) { 0.0 } else { value }
}

fn fmt_expr_f64(value: f64) -> String {
    normalize_zero_f64(value).to_string()
}

pub(super) fn group_numeric_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "—".to_owned();
    }
    let (neg, unsigned) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    let (int_part, frac_part) = match unsigned.find('.') {
        Some(idx) => (&unsigned[..idx], &unsigned[idx..]),
        None => (unsigned, ""),
    };
    if int_part.is_empty() || !int_part.bytes().all(|byte| byte.is_ascii_digit()) {
        return trimmed.to_owned();
    }
    let mut grouped = String::with_capacity(
        usize::from(neg) * 3 + int_part.len() + int_part.len() / 3 + frac_part.len(),
    );
    if neg {
        grouped.push('−');
    }
    let len = int_part.len();
    for (idx, ch) in int_part.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped.push_str(frac_part);
    grouped
}

fn format_bare_f64(value: f64) -> String {
    if !value.is_finite() {
        return "—".to_owned();
    }
    let normalized = normalize_zero_f64(value);
    if is_integer_f64(normalized) && normalized.abs() < 1e20 {
        return group_numeric_text(&format!("{normalized:.0}"));
    }
    let prec12 = format!("{normalized:.11e}");
    let rounded = prec12.parse::<f64>().unwrap_or(normalized);
    group_numeric_text(&normalize_zero_f64(rounded).to_string())
}

fn format_operand_f64(value: f64, preserve_decimal_if_other_has_it: bool) -> String {
    if !value.is_finite() {
        return "—".to_owned();
    }
    let normalized = normalize_zero_f64(value);
    if is_integer_f64(normalized) && preserve_decimal_if_other_has_it && normalized.abs() < 1_000.0
    {
        return format!("{}.0", group_numeric_text(&format!("{normalized:.0}")));
    }
    format_bare_f64(normalized)
}
