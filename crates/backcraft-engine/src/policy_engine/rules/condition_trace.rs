//! Per-scope condition trace capture, including not-evaluated and unknown outcomes.

use backcraft_contracts::policy::{
    BoolExpr, NumericExpr, PolicyConditionEvidence, PolicyConditionOutcome, PolicyConditionReason,
    PolicyConditionRole, PolicyConditionRoleDeclaration, PolicyConditionScope,
    PolicyConditionTrace, PolicyTarget,
};

pub(super) struct ConditionTraceCollector<'a> {
    scope: PolicyConditionScope,
    roles: &'a [PolicyConditionRoleDeclaration],
    pub(super) entries: Vec<PolicyConditionTrace>,
}

impl<'a> ConditionTraceCollector<'a> {
    pub(super) fn new(
        scope: PolicyConditionScope,
        roles: &'a [PolicyConditionRoleDeclaration],
    ) -> Self {
        Self {
            scope,
            roles,
            entries: Vec::new(),
        }
    }

    pub(super) fn record_evaluated(
        &mut self,
        ast_path: &str,
        engine_result: bool,
        unknown_reason: Option<PolicyConditionReason>,
        evidence: Option<PolicyConditionEvidence>,
    ) {
        let outcome = match unknown_reason {
            Some(reason) => PolicyConditionOutcome::Unknown(reason),
            None if engine_result => PolicyConditionOutcome::True,
            None => PolicyConditionOutcome::False,
        };
        self.record(ast_path, outcome, Some(engine_result), evidence);
    }

    pub(super) fn mark_not_evaluated(
        &mut self,
        expr: &BoolExpr,
        ast_path: &str,
        reason: PolicyConditionReason,
    ) {
        match expr {
            BoolExpr::Compare { left, right, .. }
            | BoolExpr::CrossesAbove { left, right }
            | BoolExpr::CrossesBelow { left, right } => {
                self.mark_numeric_conditions_not_evaluated(
                    left,
                    &format!("{ast_path}:left"),
                    reason,
                );
                self.mark_numeric_conditions_not_evaluated(
                    right,
                    &format!("{ast_path}:right"),
                    reason,
                );
            }
            BoolExpr::And { conditions } => {
                for (index, condition) in conditions.iter().enumerate() {
                    self.mark_not_evaluated(condition, &format!("{ast_path}:and:{index}"), reason);
                }
            }
            BoolExpr::Or { conditions } => {
                for (index, condition) in conditions.iter().enumerate() {
                    self.mark_not_evaluated(condition, &format!("{ast_path}:or:{index}"), reason);
                }
            }
            BoolExpr::Not { condition } => {
                self.mark_not_evaluated(condition, &format!("{ast_path}:not"), reason);
            }
            BoolExpr::PositionIs { .. } => {}
        }
        self.record(
            ast_path,
            PolicyConditionOutcome::NotEvaluated(reason),
            None,
            None,
        );
    }

    pub(super) fn mark_numeric_conditions_not_evaluated(
        &mut self,
        expr: &NumericExpr,
        ast_path: &str,
        reason: PolicyConditionReason,
    ) {
        match expr {
            NumericExpr::Add { left, right }
            | NumericExpr::Sub { left, right }
            | NumericExpr::Mul { left, right }
            | NumericExpr::Div { left, right }
            | NumericExpr::Min { left, right }
            | NumericExpr::Max { left, right } => {
                self.mark_numeric_conditions_not_evaluated(
                    left,
                    &format!("{ast_path}:left"),
                    reason,
                );
                self.mark_numeric_conditions_not_evaluated(
                    right,
                    &format!("{ast_path}:right"),
                    reason,
                );
            }
            NumericExpr::Abs { value } => self.mark_numeric_conditions_not_evaluated(
                value,
                &format!("{ast_path}:value"),
                reason,
            ),
            NumericExpr::Clamp { value, min, max } => {
                self.mark_numeric_conditions_not_evaluated(
                    value,
                    &format!("{ast_path}:value"),
                    reason,
                );
                self.mark_numeric_conditions_not_evaluated(min, &format!("{ast_path}:min"), reason);
                self.mark_numeric_conditions_not_evaluated(max, &format!("{ast_path}:max"), reason);
            }
            NumericExpr::If {
                condition,
                then_value,
                else_value,
            } => {
                self.mark_not_evaluated(condition, &format!("{ast_path}:if"), reason);
                self.mark_numeric_conditions_not_evaluated(
                    then_value,
                    &format!("{ast_path}:then"),
                    reason,
                );
                self.mark_numeric_conditions_not_evaluated(
                    else_value,
                    &format!("{ast_path}:else"),
                    reason,
                );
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

    pub(super) fn mark_target_not_evaluated(
        &mut self,
        target: &PolicyTarget,
        ast_path: &str,
        reason: PolicyConditionReason,
    ) {
        if let PolicyTarget::Weight { value } = target {
            self.mark_numeric_conditions_not_evaluated(value, ast_path, reason);
        }
    }

    fn outcome_at(&self, ast_path: &str) -> Option<&PolicyConditionOutcome> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.ast_path == ast_path)
            .map(|entry| &entry.outcome)
    }

    fn engine_result_at(&self, ast_path: &str) -> Option<bool> {
        self.entries
            .iter()
            .rev()
            .find(|entry| entry.ast_path == ast_path)
            .and_then(|entry| entry.engine_result)
    }

    fn bool_is_unknown(&self, expr: &BoolExpr, ast_path: &str) -> bool {
        match expr {
            BoolExpr::Compare { left, right, .. } => {
                self.numeric_is_unknown(left, &format!("{ast_path}:left"))
                    || self.numeric_is_unknown(right, &format!("{ast_path}:right"))
            }
            BoolExpr::And { conditions } => {
                let mut saw_unknown = false;
                for index in 0..conditions.len() {
                    let child_path = format!("{ast_path}:and:{index}");
                    match self.outcome_at(&child_path) {
                        Some(PolicyConditionOutcome::False) => return false,
                        Some(PolicyConditionOutcome::Unknown(_)) => saw_unknown = true,
                        _ => {}
                    }
                }
                saw_unknown
            }
            BoolExpr::Or { conditions } => {
                let mut saw_unknown = false;
                for index in 0..conditions.len() {
                    let child_path = format!("{ast_path}:or:{index}");
                    match self.outcome_at(&child_path) {
                        Some(PolicyConditionOutcome::True) => return false,
                        Some(PolicyConditionOutcome::Unknown(_)) => saw_unknown = true,
                        _ => {}
                    }
                }
                saw_unknown
            }
            BoolExpr::Not { .. } => matches!(
                self.outcome_at(&format!("{ast_path}:not")),
                Some(PolicyConditionOutcome::Unknown(_))
            ),
            BoolExpr::CrossesAbove { .. } | BoolExpr::CrossesBelow { .. } => matches!(
                self.outcome_at(ast_path),
                Some(PolicyConditionOutcome::Unknown(_))
            ),
            BoolExpr::PositionIs { .. } => false,
        }
    }

    fn numeric_is_unknown(&self, expr: &NumericExpr, ast_path: &str) -> bool {
        match expr {
            NumericExpr::Add { left, right }
            | NumericExpr::Sub { left, right }
            | NumericExpr::Mul { left, right }
            | NumericExpr::Div { left, right }
            | NumericExpr::Min { left, right }
            | NumericExpr::Max { left, right } => {
                self.numeric_is_unknown(left, &format!("{ast_path}:left"))
                    || self.numeric_is_unknown(right, &format!("{ast_path}:right"))
            }
            NumericExpr::Abs { value } => {
                self.numeric_is_unknown(value, &format!("{ast_path}:value"))
            }
            NumericExpr::Clamp { value, min, max } => {
                self.numeric_is_unknown(value, &format!("{ast_path}:value"))
                    || self.numeric_is_unknown(min, &format!("{ast_path}:min"))
                    || self.numeric_is_unknown(max, &format!("{ast_path}:max"))
            }
            NumericExpr::If {
                then_value,
                else_value,
                ..
            } => {
                let condition_path = format!("{ast_path}:if");
                if matches!(
                    self.outcome_at(&condition_path),
                    Some(PolicyConditionOutcome::Unknown(_))
                ) {
                    return true;
                }
                self.engine_result_at(&condition_path)
                    .is_some_and(|selected| {
                        if selected {
                            self.numeric_is_unknown(then_value, &format!("{ast_path}:then"))
                        } else {
                            self.numeric_is_unknown(else_value, &format!("{ast_path}:else"))
                        }
                    })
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
            | NumericExpr::EvidenceCoverage => false,
        }
    }

    pub(super) fn unknown_reason(
        &self,
        expr: &BoolExpr,
        ast_path: &str,
    ) -> Option<PolicyConditionReason> {
        self.bool_is_unknown(expr, ast_path)
            .then_some(PolicyConditionReason::CrossHistoryUnavailable)
    }

    fn record(
        &mut self,
        ast_path: &str,
        outcome: PolicyConditionOutcome,
        engine_result: Option<bool>,
        evidence: Option<PolicyConditionEvidence>,
    ) {
        let role = if matches!(&self.scope, PolicyConditionScope::RuleCondition { .. }) {
            self.roles
                .iter()
                .find(|declaration| declaration.ast_path == ast_path)
                .map_or(PolicyConditionRole::Unspecified, |declaration| {
                    declaration.role
                })
        } else {
            PolicyConditionRole::Unspecified
        };
        self.entries.push(PolicyConditionTrace {
            scope: self.scope.clone(),
            ast_path: ast_path.to_owned(),
            role,
            outcome,
            engine_result,
            evidence,
        });
    }
}
