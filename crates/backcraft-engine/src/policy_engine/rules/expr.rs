//! Numeric and boolean expression evaluation over one decision context.

use super::EvalContext;
use super::condition_trace::ConditionTraceCollector;
use super::crosses::eval_bool_cross;
use crate::strategy::indicators::finite;
use backcraft_contracts::policy::{
    BoolExpr, CompareOp, FinitePolicyNumber, NumericExpr, PolicyConditionEvidence,
    PolicyConditionReason, PolicyTarget,
};
use backcraft_contracts::{LabError, PositionState};

pub(super) fn eval_target(
    target: &PolicyTarget,
    context: &EvalContext<'_>,
    path: &str,
    trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<f64, LabError> {
    match target {
        PolicyTarget::Hold => Ok(context.actual_weight),
        PolicyTarget::Weight { value } => eval_numeric(value, context, path, trace),
    }
}

pub(super) fn eval_numeric(
    expr: &NumericExpr,
    context: &EvalContext<'_>,
    path: &str,
    trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<f64, LabError> {
    let value = match expr {
        NumericExpr::Constant { value } => *value,
        NumericExpr::Indicator { id } => *context.indicators.get(id).ok_or_else(|| {
            LabError::InsufficientWarmup(format!("policy indicator is not ready: {id}"))
        })?,
        NumericExpr::State { id } => *context
            .state
            .get(id)
            .ok_or_else(|| LabError::InvalidConfig(format!("policy state is absent: {id}")))?,
        NumericExpr::ActualWeight => context.actual_weight,
        NumericExpr::ActualQty => context.actual_qty,
        NumericExpr::HeldBars => context.held_bars,
        NumericExpr::HeldSeconds => context.held_seconds,
        NumericExpr::EntryPrice => context.entry_price,
        NumericExpr::UnrealizedReturnBps => context.unrealized_return_bps,
        NumericExpr::TrailingDrawdownBps => context.trailing_drawdown_bps,
        NumericExpr::AvgEntryPrice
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
        | NumericExpr::PeakLiquidationReturnBps => eval_accounting_operand(expr, context, path)?,
        NumericExpr::BarRangeBps => context.bar_range_bps,
        NumericExpr::BarBodyBps => context.bar_body_bps,
        NumericExpr::CloseLocation => context.close_location,
        NumericExpr::EpisodeFillCount
        | NumericExpr::LastFillPrice
        | NumericExpr::SecondsSinceLastFill
        | NumericExpr::MoveSinceLastFillBps => eval_execution_operand(expr, context, path)?,
        NumericExpr::UtcHour => context.utc_hour,
        NumericExpr::UtcMinute => context.utc_minute,
        NumericExpr::EvidenceMultiplier => context.evidence_multiplier,
        NumericExpr::EvidenceCoverage => context.evidence_coverage,
        NumericExpr::Add { .. }
        | NumericExpr::Sub { .. }
        | NumericExpr::Mul { .. }
        | NumericExpr::Div { .. }
        | NumericExpr::Min { .. }
        | NumericExpr::Max { .. } => eval_numeric_binary(expr, context, path, trace)?,
        NumericExpr::Abs { value } => {
            eval_numeric(value, context, &format!("{path}:value"), trace)?.abs()
        }
        NumericExpr::Clamp { value, min, max } => {
            eval_numeric_clamp(value, min, max, context, path, trace)?
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => eval_numeric_if(condition, then_value, else_value, context, path, trace)?,
    };
    finite(value, "policy numeric expression")?;
    Ok(value)
}

fn eval_accounting_operand(
    expr: &NumericExpr,
    context: &EvalContext<'_>,
    path: &str,
) -> Result<f64, LabError> {
    if context.actual_state == PositionState::Cash {
        return Ok(0.0);
    }
    let acc = context.accounting.ok_or_else(|| {
        LabError::InvalidConfig(format!(
            "policy accounting operand at {path} requires PositionAccountingSnapshot when Long"
        ))
    })?;
    Ok(match expr {
        NumericExpr::AvgEntryPrice => acc.avg_entry_price,
        NumericExpr::AvgCostPrice => acc.avg_cost_price,
        NumericExpr::CostBasisKrw => acc.cost_basis_krw,
        NumericExpr::AllocatedEntryFeeKrw => acc.allocated_entry_fee_krw,
        NumericExpr::TotalCostBasisKrw => acc.total_cost_basis_krw,
        NumericExpr::CostReturnBps => acc.cost_return_bps,
        NumericExpr::GrossUnrealizedPnlKrw => acc.gross_unrealized_pnl_krw,
        NumericExpr::NetUnrealizedPnlKrw => acc.net_unrealized_pnl_krw,
        NumericExpr::NetUnrealizedReturnBps => acc.net_unrealized_return_bps,
        NumericExpr::LiquidationNetPnlKrw => acc.liquidation_net_pnl_krw,
        NumericExpr::LiquidationNetReturnBps => acc.liquidation_net_return_bps,
        NumericExpr::RoundTripCostKrw => acc.round_trip_cost_krw,
        NumericExpr::RoundTripCostBps => acc.round_trip_cost_bps,
        NumericExpr::EpisodePeakClose => acc.episode_peak_close,
        NumericExpr::EpisodeTroughClose => acc.episode_trough_close,
        NumericExpr::PeakCostReturnBps => acc.peak_cost_return_bps,
        NumericExpr::CostTrailingDrawdownBps => acc.cost_trailing_drawdown_bps,
        NumericExpr::PeakLiquidationNetPnlKrw => acc.peak_liquidation_net_pnl_krw,
        NumericExpr::PeakLiquidationReturnBps => acc.peak_liquidation_return_bps,
        _ => unreachable!("guarded by outer accounting operand match"),
    })
}

fn eval_execution_operand(
    expr: &NumericExpr,
    context: &EvalContext<'_>,
    path: &str,
) -> Result<f64, LabError> {
    if context.actual_state == PositionState::Cash {
        return Ok(0.0);
    }
    let exec = context.execution.ok_or_else(|| {
        LabError::InvalidConfig(format!(
            "policy execution operand at {path} requires ExecutionContextSnapshot when Long"
        ))
    })?;
    Ok(match expr {
        NumericExpr::EpisodeFillCount => exec.episode_fill_count,
        NumericExpr::LastFillPrice => exec.last_fill_price,
        NumericExpr::SecondsSinceLastFill => exec.seconds_since_last_fill,
        NumericExpr::MoveSinceLastFillBps => exec.move_since_last_fill_bps,
        _ => unreachable!("guarded by outer execution operand match"),
    })
}

fn eval_numeric_binary(
    expr: &NumericExpr,
    context: &EvalContext<'_>,
    path: &str,
    mut trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<f64, LabError> {
    let (NumericExpr::Add { left, right }
    | NumericExpr::Sub { left, right }
    | NumericExpr::Mul { left, right }
    | NumericExpr::Div { left, right }
    | NumericExpr::Min { left, right }
    | NumericExpr::Max { left, right }) = expr
    else {
        return Err(LabError::Internal(
            "non-binary policy expression reached binary evaluator".into(),
        ));
    };
    let left_value = eval_numeric(left, context, &format!("{path}:left"), trace.as_deref_mut())?;
    let right_value = eval_numeric(right, context, &format!("{path}:right"), trace)?;
    match expr {
        NumericExpr::Add { .. } => Ok(left_value + right_value),
        NumericExpr::Sub { .. } => Ok(left_value - right_value),
        NumericExpr::Mul { .. } => Ok(left_value * right_value),
        NumericExpr::Div { .. } => {
            if right_value == 0.0 {
                return Err(LabError::InvalidConfig("policy division by zero".into()));
            }
            Ok(left_value / right_value)
        }
        NumericExpr::Min { .. } => Ok(left_value.min(right_value)),
        NumericExpr::Max { .. } => Ok(left_value.max(right_value)),
        _ => Err(LabError::Internal(
            "non-binary policy expression reached binary evaluator".into(),
        )),
    }
}

fn eval_numeric_clamp(
    value: &NumericExpr,
    min: &NumericExpr,
    max: &NumericExpr,
    context: &EvalContext<'_>,
    path: &str,
    mut trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<f64, LabError> {
    let value = eval_numeric(
        value,
        context,
        &format!("{path}:value"),
        trace.as_deref_mut(),
    )?;
    let min = eval_numeric(min, context, &format!("{path}:min"), trace.as_deref_mut())?;
    let max = eval_numeric(max, context, &format!("{path}:max"), trace)?;
    if min > max {
        return Err(LabError::InvalidConfig(
            "policy clamp min exceeds max".into(),
        ));
    }
    Ok(value.clamp(min, max))
}

fn eval_numeric_if(
    condition: &BoolExpr,
    then_value: &NumericExpr,
    else_value: &NumericExpr,
    context: &EvalContext<'_>,
    path: &str,
    mut trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<f64, LabError> {
    let selected = eval_bool(
        condition,
        context,
        &format!("{path}:if"),
        trace.as_deref_mut(),
    )?;
    if selected {
        if let Some(collector) = trace.as_deref_mut() {
            collector.mark_numeric_conditions_not_evaluated(
                else_value,
                &format!("{path}:else"),
                PolicyConditionReason::IfBranchNotSelected,
            );
        }
        eval_numeric(then_value, context, &format!("{path}:then"), trace)
    } else {
        if let Some(collector) = trace.as_deref_mut() {
            collector.mark_numeric_conditions_not_evaluated(
                then_value,
                &format!("{path}:then"),
                PolicyConditionReason::IfBranchNotSelected,
            );
        }
        eval_numeric(else_value, context, &format!("{path}:else"), trace)
    }
}

pub(super) fn eval_bool(
    expr: &BoolExpr,
    context: &EvalContext<'_>,
    path: &str,
    mut trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<bool, LabError> {
    let mut evidence = None;
    let result = match expr {
        BoolExpr::Compare {
            comparison,
            left,
            right,
        } => {
            let (result, captured) = eval_bool_comparison(
                *comparison,
                left,
                right,
                context,
                path,
                trace.as_deref_mut(),
            )?;
            evidence = captured;
            result
        }
        BoolExpr::And { conditions } => {
            eval_bool_and(conditions, context, path, trace.as_deref_mut())?
        }
        BoolExpr::Or { conditions } => {
            eval_bool_or(conditions, context, path, trace.as_deref_mut())?
        }
        BoolExpr::Not { condition } => !eval_bool(
            condition,
            context,
            &format!("{path}:not"),
            trace.as_deref_mut(),
        )?,
        BoolExpr::CrossesAbove { .. } | BoolExpr::CrossesBelow { .. } => {
            return eval_bool_cross(expr, context, path, trace);
        }
        BoolExpr::PositionIs { state } => {
            let actual = context.actual_state;
            let result = actual == *state;
            if trace.is_some() {
                evidence = Some(PolicyConditionEvidence::Position {
                    expected: *state,
                    actual,
                });
            }
            result
        }
    };
    let unknown_reason = trace
        .as_ref()
        .and_then(|collector| collector.unknown_reason(expr, path));
    if let Some(collector) = trace {
        collector.record_evaluated(path, result, unknown_reason, evidence);
    }
    Ok(result)
}

#[expect(
    clippy::float_cmp,
    reason = "EQ is the explicit exact numeric DSL operation; adding an epsilon changes user policy"
)]
fn eval_bool_comparison(
    comparison: CompareOp,
    left_expr: &NumericExpr,
    right_expr: &NumericExpr,
    context: &EvalContext<'_>,
    path: &str,
    mut trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<(bool, Option<PolicyConditionEvidence>), LabError> {
    let left = eval_numeric(
        left_expr,
        context,
        &format!("{path}:left"),
        trace.as_deref_mut(),
    )?;
    let right = eval_numeric(
        right_expr,
        context,
        &format!("{path}:right"),
        trace.as_deref_mut(),
    )?;
    let result = match comparison {
        CompareOp::Gt => left > right,
        CompareOp::Gte => left >= right,
        CompareOp::Lt => left < right,
        CompareOp::Lte => left <= right,
        CompareOp::Eq => left == right,
    };
    let evidence = if trace.is_some() {
        Some(PolicyConditionEvidence::Comparison {
            left: FinitePolicyNumber::new(left)?,
            comparison,
            right: FinitePolicyNumber::new(right)?,
        })
    } else {
        None
    };
    Ok((result, evidence))
}

fn eval_bool_and(
    conditions: &[BoolExpr],
    context: &EvalContext<'_>,
    path: &str,
    mut trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<bool, LabError> {
    for (index, condition) in conditions.iter().enumerate() {
        let condition_path = format!("{path}:and:{index}");
        if !eval_bool(condition, context, &condition_path, trace.as_deref_mut())? {
            if let Some(collector) = trace.as_deref_mut() {
                for (skipped_index, skipped) in conditions.iter().enumerate().skip(index + 1) {
                    collector.mark_not_evaluated(
                        skipped,
                        &format!("{path}:and:{skipped_index}"),
                        PolicyConditionReason::AndShortCircuit,
                    );
                }
            }
            return Ok(false);
        }
    }
    Ok(true)
}

fn eval_bool_or(
    conditions: &[BoolExpr],
    context: &EvalContext<'_>,
    path: &str,
    mut trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<bool, LabError> {
    for (index, condition) in conditions.iter().enumerate() {
        let condition_path = format!("{path}:or:{index}");
        if eval_bool(condition, context, &condition_path, trace.as_deref_mut())? {
            if let Some(collector) = trace.as_deref_mut() {
                for (skipped_index, skipped) in conditions.iter().enumerate().skip(index + 1) {
                    collector.mark_not_evaluated(
                        skipped,
                        &format!("{path}:or:{skipped_index}"),
                        PolicyConditionReason::OrShortCircuit,
                    );
                }
            }
            return Ok(true);
        }
    }
    Ok(false)
}
