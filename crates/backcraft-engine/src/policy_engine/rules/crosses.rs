//! Crossing samples: one-bar history per crossing AST path.

use super::condition_trace::ConditionTraceCollector;
use super::expr::eval_numeric;
use super::{CrossSample, EvalContext};
use backcraft_contracts::LabError;
use backcraft_contracts::policy::{
    BoolExpr, FinitePolicyNumber, NumericExpr, PolicyConditionEvidence, PolicyConditionReason,
    PolicyOperandPair, PolicyTarget, RulesProgram,
};
use std::collections::BTreeMap;

struct CrossEvaluation {
    engine_result: bool,
    history_available: bool,
    previous: Option<(f64, f64)>,
    current: (f64, f64),
}

pub(super) fn eval_bool_cross(
    expr: &BoolExpr,
    context: &EvalContext<'_>,
    path: &str,
    trace: Option<&mut ConditionTraceCollector<'_>>,
) -> Result<bool, LabError> {
    let above = matches!(expr, BoolExpr::CrossesAbove { .. });
    let evaluation = cross_value(context, path, above)?;
    if let Some(collector) = trace {
        let unknown_reason = (!evaluation.history_available)
            .then_some(PolicyConditionReason::CrossHistoryUnavailable);
        let evidence = PolicyConditionEvidence::Crossing {
            previous: evaluation.previous.map(policy_operand_pair).transpose()?,
            current: policy_operand_pair(evaluation.current)?,
        };
        collector.record_evaluated(
            path,
            evaluation.engine_result,
            unknown_reason,
            Some(evidence),
        );
    }
    Ok(evaluation.engine_result)
}

fn policy_operand_pair(values: (f64, f64)) -> Result<PolicyOperandPair, LabError> {
    Ok(PolicyOperandPair {
        left: FinitePolicyNumber::new(values.0)?,
        right: FinitePolicyNumber::new(values.1)?,
    })
}

fn cross_value(
    context: &EvalContext<'_>,
    path: &str,
    above: bool,
) -> Result<CrossEvaluation, LabError> {
    let sample = context
        .crosses
        .get(path)
        .ok_or_else(|| LabError::Internal(format!("policy cross sample absent: {path}")))?;
    let Some(previous) = sample.previous else {
        return Ok(CrossEvaluation {
            engine_result: false,
            history_available: false,
            previous: None,
            current: sample.current,
        });
    };
    Ok(CrossEvaluation {
        engine_result: if above {
            previous.0 <= previous.1 && sample.current.0 > sample.current.1
        } else {
            previous.0 >= previous.1 && sample.current.0 < sample.current.1
        },
        history_available: true,
        previous: Some(previous),
        current: sample.current,
    })
}

pub(super) fn collect_all_crosses(
    program: &RulesProgram,
    context: &EvalContext<'_>,
    prior: &BTreeMap<String, CrossSample>,
) -> Result<BTreeMap<String, CrossSample>, LabError> {
    let mut output = prior.clone();
    for state in &program.states {
        collect_crosses_numeric(
            &state.next,
            context,
            &format!("state:{}:next", state.id),
            &mut output,
        )?;
    }
    for rule in &program.rules {
        let root = format!("rule:{}", rule.id);
        collect_crosses_bool(
            &rule.condition,
            context,
            &format!("{root}:when"),
            &mut output,
        )?;
        collect_crosses_target(
            &rule.target,
            context,
            &format!("{root}:target"),
            &mut output,
        )?;
    }
    collect_crosses_target(&program.fallback, context, "fallback", &mut output)?;
    Ok(output)
}

fn collect_crosses_target(
    target: &PolicyTarget,
    context: &EvalContext<'_>,
    path: &str,
    output: &mut BTreeMap<String, CrossSample>,
) -> Result<(), LabError> {
    if let PolicyTarget::Weight { value } = target {
        collect_crosses_numeric(value, context, path, output)?;
    }
    Ok(())
}

fn collect_crosses_bool(
    expr: &BoolExpr,
    context: &EvalContext<'_>,
    path: &str,
    output: &mut BTreeMap<String, CrossSample>,
) -> Result<(), LabError> {
    match expr {
        BoolExpr::Compare { left, right, .. } => {
            collect_crosses_numeric(left, context, &format!("{path}:left"), output)?;
            collect_crosses_numeric(right, context, &format!("{path}:right"), output)?;
        }
        BoolExpr::And { conditions } => {
            for (index, condition) in conditions.iter().enumerate() {
                collect_crosses_bool(condition, context, &format!("{path}:and:{index}"), output)?;
            }
        }
        BoolExpr::Or { conditions } => {
            for (index, condition) in conditions.iter().enumerate() {
                collect_crosses_bool(condition, context, &format!("{path}:or:{index}"), output)?;
            }
        }
        BoolExpr::Not { condition } => {
            collect_crosses_bool(condition, context, &format!("{path}:not"), output)?;
        }
        BoolExpr::CrossesAbove { left, right } | BoolExpr::CrossesBelow { left, right } => {
            collect_crosses_numeric(left, context, &format!("{path}:left"), output)?;
            collect_crosses_numeric(right, context, &format!("{path}:right"), output)?;
            let current = {
                let current_context = EvalContext {
                    crosses: output,
                    ..context.clone()
                };
                (
                    eval_numeric(left, &current_context, &format!("{path}:left"), None)?,
                    eval_numeric(right, &current_context, &format!("{path}:right"), None)?,
                )
            };
            let previous = output.get(path).map(|sample| sample.current);
            output.insert(path.into(), CrossSample { previous, current });
        }
        BoolExpr::PositionIs { .. } => {}
    }
    Ok(())
}

fn collect_crosses_numeric(
    expr: &NumericExpr,
    context: &EvalContext<'_>,
    path: &str,
    output: &mut BTreeMap<String, CrossSample>,
) -> Result<(), LabError> {
    match expr {
        NumericExpr::Add { left, right }
        | NumericExpr::Sub { left, right }
        | NumericExpr::Mul { left, right }
        | NumericExpr::Div { left, right }
        | NumericExpr::Min { left, right }
        | NumericExpr::Max { left, right } => {
            collect_crosses_numeric(left, context, &format!("{path}:left"), output)?;
            collect_crosses_numeric(right, context, &format!("{path}:right"), output)?;
        }
        NumericExpr::Abs { value } => {
            collect_crosses_numeric(value, context, &format!("{path}:value"), output)?;
        }
        NumericExpr::Clamp { value, min, max } => {
            collect_crosses_numeric(value, context, &format!("{path}:value"), output)?;
            collect_crosses_numeric(min, context, &format!("{path}:min"), output)?;
            collect_crosses_numeric(max, context, &format!("{path}:max"), output)?;
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            collect_crosses_bool(condition, context, &format!("{path}:if"), output)?;
            collect_crosses_numeric(then_value, context, &format!("{path}:then"), output)?;
            collect_crosses_numeric(else_value, context, &format!("{path}:else"), output)?;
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
    Ok(())
}
