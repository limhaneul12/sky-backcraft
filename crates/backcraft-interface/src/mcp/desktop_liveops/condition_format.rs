//! Policy AST expression compiler for `LiveOps`.
//! UI owns outcome labels, badge tones, evidence formatting, and screen-reader strings.

use super::ResolvedConditionRowDto;
use crate::contracts::{
    BoolExpr, CandleInterval, CompareOp, NumericExpr, PolicyConditionRole, PolicyConditionTrace,
    PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyRevision, PolicySeries,
    PolicyTarget, RulesProgram,
};
use std::collections::{HashMap, HashSet};

const MAX_AST_FORMAT_DEPTH: usize = 24;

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

const fn format_series_label(series: PolicySeries) -> &'static str {
    match series {
        PolicySeries::Open => "시가",
        PolicySeries::High => "고가",
        PolicySeries::Low => "저가",
        PolicySeries::Close => "종가",
        PolicySeries::Volume => "거래량",
        PolicySeries::QuoteTurnover => "거래대금",
    }
}

fn series_prefix(series: PolicySeries, default_series: PolicySeries) -> String {
    if series == default_series {
        String::new()
    } else {
        format!("{}, ", format_series_label(series))
    }
}

fn format_indicator_label(ind: &PolicyIndicator) -> String {
    use PolicyIndicatorKind as K;
    use PolicySeries as S;
    let suffix = ind.source_interval.map_or_else(String::new, |interval| {
        format!("[{}]", interval_code(interval))
    });
    let sp = |s: S, def: S| series_prefix(s, def);
    let win = |name: &str, s: S, def: S, w: usize| format!("{name}({}{w}){suffix}", sp(s, def));
    let bb = |name: &str, s: S, w: usize, m: f64| {
        format!(
            "{name}({}{w}, {}){suffix}",
            sp(s, S::Close),
            fmt_expr_f64(m)
        )
    };
    match &ind.indicator {
        K::Open => format!("시가{suffix}"),
        K::High => format!("고가{suffix}"),
        K::Low => format!("저가{suffix}"),
        K::Close => format!("종가{suffix}"),
        K::Volume => format!("거래량{suffix}"),
        K::QuoteTurnover => format!("거래대금{suffix}"),
        K::Sma { window, series } => win("SMA", *series, S::Close, *window),
        K::Ema { window, series } => win("EMA", *series, S::Close, *window),
        K::Rsi { window, series } => win("RSI", *series, S::Close, *window),
        K::SampleVol { window, series } => win("표본변동성", *series, S::Close, *window),
        K::AnnualVol { window, series } => win("연율변동성", *series, S::Close, *window),
        K::PriorHigh { window, series } => win("직전최고가", *series, S::High, *window),
        K::PriorLow { window, series } => win("직전최저가", *series, S::Low, *window),
        K::Atr { window } => format!("ATR({window}){suffix}"),
        K::Vwap { window } => format!("VWAP({window}){suffix}"),
        K::BollingerUpper {
            window,
            multiplier,
            series,
        } => bb("볼린저상단", *series, *window, *multiplier),
        K::BollingerLower {
            window,
            multiplier,
            series,
        } => bb("볼린저하단", *series, *window, *multiplier),
        K::BollingerBandwidth {
            window,
            multiplier,
            series,
        } => bb("볼린저폭", *series, *window, *multiplier),
        K::BollingerPercentB {
            window,
            multiplier,
            series,
        } => bb("볼린저%B", *series, *window, *multiplier),
        K::MacdLine {
            fast_window,
            slow_window,
            series,
        } => {
            format!(
                "MACD({}{fast_window}, {slow_window}){suffix}",
                sp(*series, S::Close)
            )
        }
        K::MacdSignal {
            fast_window,
            slow_window,
            signal_window,
            series,
        } => {
            format!(
                "MACD시그널({}{fast_window}, {slow_window}, {signal_window}){suffix}",
                sp(*series, S::Close)
            )
        }
        K::MacdHistogram {
            fast_window,
            slow_window,
            signal_window,
            series,
        } => {
            format!(
                "MACD히스토그램({}{fast_window}, {slow_window}, {signal_window}){suffix}",
                sp(*series, S::Close)
            )
        }
        K::ZScore { window, series } => win("Z점수", *series, S::Close, *window),
        K::Roc { window, series } => win("변화율", *series, S::Close, *window),
        K::DrawdownFromHigh { window, series } => win("고점대비낙폭", *series, S::Close, *window),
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
        BoolExpr::PositionIs { state } => Some(format!(
            "보유 상태 = {}",
            match state {
                crate::contracts::PositionState::Cash => "현금",
                crate::contracts::PositionState::Long => "보유",
            }
        )),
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
) -> Vec<ResolvedConditionRowDto> {
    if traces.is_empty() {
        return Vec::new();
    }

    let rules_map = policy_revision.map(|rev| {
        let PolicyProgram::Rules { program } = &rev.snapshot.definition.program;
        build_rules_ast_map(program)
    });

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
            &mut role_counters,
        ));
    }

    rows
}

fn resolve_single_condition_row(
    trace: &PolicyConditionTrace,
    base_path: &str,
    rules_map: Option<&RulesAstMap>,
    role_counters: &mut [usize; 6],
) -> ResolvedConditionRowDto {
    let effective_role = if trace.role != PolicyConditionRole::Unspecified {
        trace.role
    } else if let Some(role) = rules_map.and_then(|map| map.declared_roles.get(base_path)) {
        *role
    } else {
        PolicyConditionRole::Unspecified
    };

    let counter_slot = &mut role_counters[role_counter_index(effective_role)];
    *counter_slot += 1;
    let role_ordinal = *counter_slot;

    if let Some(expression) = rules_map.and_then(|map| map.expressions.get(base_path)) {
        return ResolvedConditionRowDto {
            ast_path: base_path.to_owned(),
            tier: 1,
            role: effective_role,
            role_ordinal,
            builtin_name: None,
            expression: Some(expression.clone()),
            raw_trace: trace.clone(),
        };
    }

    ResolvedConditionRowDto {
        ast_path: base_path.to_owned(),
        tier: 2,
        role: effective_role,
        role_ordinal,
        builtin_name: None,
        expression: None,
        raw_trace: trace.clone(),
    }
}

fn is_zero_f64(value: f64) -> bool {
    value.to_bits() == 0.0_f64.to_bits() || value.to_bits() == (-0.0_f64).to_bits()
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
