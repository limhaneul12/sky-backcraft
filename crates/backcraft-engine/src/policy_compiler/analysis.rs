//! AST metrics, window-slot accounting and multi-source warmup extraction for a
//! compiled rules program.

use super::{CompiledAstMetrics, CompiledSourceWarmup, ParsedIndicator};
use backcraft_contracts::{
    BoolExpr, CandleInterval, LabError, MarketId, NumericExpr, PolicyIndicatorKind, PolicyTarget,
    RulesProgram,
};
use std::collections::BTreeMap;

// ============================================================================
// AST metrics & multi-source warmup calculator
// ============================================================================

pub(super) fn compute_ast_metrics(program: &RulesProgram) -> Result<CompiledAstMetrics, LabError> {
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
        PolicyIndicatorKind::Sma { window, .. }
        | PolicyIndicatorKind::Ema { window, .. }
        | PolicyIndicatorKind::Rsi { window, .. }
        | PolicyIndicatorKind::SampleVol { window, .. }
        | PolicyIndicatorKind::AnnualVol { window, .. }
        | PolicyIndicatorKind::PriorHigh { window, .. }
        | PolicyIndicatorKind::PriorLow { window, .. }
        | PolicyIndicatorKind::Atr { window }
        | PolicyIndicatorKind::Vwap { window }
        | PolicyIndicatorKind::BollingerUpper { window, .. }
        | PolicyIndicatorKind::BollingerLower { window, .. }
        | PolicyIndicatorKind::BollingerBandwidth { window, .. }
        | PolicyIndicatorKind::BollingerPercentB { window, .. }
        | PolicyIndicatorKind::ZScore { window, .. }
        | PolicyIndicatorKind::Roc { window, .. }
        | PolicyIndicatorKind::DrawdownFromHigh { window, .. } => Ok(*window),
        PolicyIndicatorKind::MacdLine {
            fast_window,
            slow_window,
            ..
        } => fast_window.checked_add(*slow_window).ok_or_else(|| {
            LabError::ResourceLimit("aggregate policy window slots overflow".into())
        }),
        PolicyIndicatorKind::MacdSignal {
            fast_window,
            slow_window,
            signal_window,
            ..
        }
        | PolicyIndicatorKind::MacdHistogram {
            fast_window,
            slow_window,
            signal_window,
            ..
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
        | NumericExpr::UtcMinute => {}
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

pub(super) fn compute_required_warmup(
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
