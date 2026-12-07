//! Deterministic views of recorded decisions; never another strategy evaluator.

use super::{
    PolicyConditionOutcome, PolicyConditionTrace, PolicyRevisionRef, QuoteAmount,
    SavedFactCaptureStatus, UtcTimestamp, Weight,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecordedDecisionAction {
    Buy,
    Sell,
    Hold,
    NotEvaluated,
    NotCaptured,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecordedDecisionStage {
    DataReadiness,
    Strategy,
    Constraints,
    Admission,
    Execution,
    Lifecycle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecordedExecutionState {
    NotEvaluated,
    NoOrder,
    Rejected,
    Pending,
    Filled,
    PartiallyFilled,
    Cancelled,
    Expired,
    NotCaptured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordedDecisionReason {
    pub stage: RecordedDecisionStage,
    /// The original engine/storage reason, not a model-generated diagnosis.
    pub code: String,
    /// A fixed label for the code; values remain in the accompanying facts.
    pub label_ko: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordedDecisionOrder {
    pub order_id: String,
    pub state: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordedDecisionFill {
    pub fill_id: String,
    pub order_id: String,
}

/// A projection of saved engine and linked lifecycle facts. No policy is replayed.
/// Parent responses own session/intent/signal identities and the selected cutoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordedDecisionExplanation {
    pub schema_version: String,
    pub policy_ref: Option<PolicyRevisionRef>,
    pub decision_time: Option<UtcTimestamp>,
    pub strategy_action: RecordedDecisionAction,
    pub constrained_action: RecordedDecisionAction,
    pub execution_state: RecordedExecutionState,
    pub actual_weight_at_decision: Option<Weight>,
    pub raw_target_weight: Option<Weight>,
    pub constrained_target_weight: Option<Weight>,
    pub matched_rule_id: Option<String>,
    pub condition_trace_capture: SavedFactCaptureStatus,
    /// Rows preserve `TRUE`, `FALSE`, `UNKNOWN`, `NOT_EVALUATED` and `NOT_CAPTURED`.
    /// Missing operands stay absent.
    pub condition_trace: Vec<PolicyConditionTrace>,
    pub reasons: Vec<RecordedDecisionReason>,
    pub orders: Vec<RecordedDecisionOrder>,
    pub fills: Vec<RecordedDecisionFill>,
}

/// Specific root cause blocking a new position entry even when a session appears `RUNNING` or `READY`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EntryBlockCategory {
    /// The selected automation session is not running.
    ExecutionNotRunning,
    /// Server trading control does not currently permit new entries.
    TradingControlPaused,
    /// Outbound order transmission gate (`live_order_control`) is disabled.
    TransmissionBlocked,
    /// Session is running, but cumulative entry quota (e.g. 12 entries on XRP M1) is exhausted.
    PolicyEntryLimitExhausted { used: u32, limit: u32 },
    /// Session and data are ready, but strategy market entry conditions evaluated to `FALSE`.
    MarketConditionUnmet,
    /// The current decision cutoff has no conclusive entry evidence.
    EntryEvidenceUnavailable,
    /// The latest complete saved decision did not request a buy.
    NoRecordedEntryRequest,
    /// The automation owner reported an admission block.
    AdmissionBlocked { reason: String },
    /// Feed or dataset has missing/stale bars or `BLOCKED_DATA`.
    DataBlockedOrStale { detail: String },
    /// Account risk budget or daily loss ceiling is exhausted.
    InsufficientRiskBudget { reason: String },
    /// Unconfirmed orders or balance divergence require reconciliation first.
    ReconciliationRequired,
}

/// Explicit 6-dimension tradable readiness breakdown (Requirement 1.1).
///
/// Separates execution state, data readiness, trading control, transmission permission,
/// order capability, and active holding risk so `RUNNING` or `READY` never hides entry blocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "Requirement 1.1 explicitly mandates independent boolean readiness axes"
)]
pub struct TradableReadinessBreakdown {
    pub execution_state: super::AutomationSessionState,
    pub data_ready: bool,
    pub trading_control_active: bool,
    pub transmission_permitted: bool,
    pub order_capable: bool,
    pub active_holding_risk_krw: Option<QuoteAmount>,
    pub can_enter_new_position: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_condition_satisfied: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_decision_at_utc: Option<UtcTimestamp>,
    pub entry_block_reasons: Vec<EntryBlockCategory>,
    pub cumulative_entries_used: Option<u32>,
    pub cumulative_entry_limit: Option<u32>,
}

impl TradableReadinessBreakdown {
    /// Deterministically evaluate tradable readiness and classify exact entry block reasons.
    #[must_use]
    #[allow(
        clippy::fn_params_excessive_bools,
        clippy::too_many_arguments,
        reason = "evaluates the independent operational readiness gates explicitly"
    )]
    pub fn evaluate(
        execution_state: super::AutomationSessionState,
        data_ready: bool,
        data_failure_detail: Option<String>,
        trading_control_active: bool,
        transmission_permitted: bool,
        market_condition_satisfied: Option<bool>,
        cumulative_entries_used: Option<u32>,
        cumulative_entry_limit: Option<u32>,
        active_holding_risk_krw: Option<QuoteAmount>,
        risk_budget_exhausted_reason: Option<String>,
        reconciliation_required: bool,
    ) -> Self {
        let mut reasons = Vec::new();

        if execution_state != super::AutomationSessionState::Running {
            reasons.push(EntryBlockCategory::ExecutionNotRunning);
        }
        if !trading_control_active {
            reasons.push(EntryBlockCategory::TradingControlPaused);
        }
        if !transmission_permitted {
            reasons.push(EntryBlockCategory::TransmissionBlocked);
        }
        if !data_ready {
            reasons.push(EntryBlockCategory::DataBlockedOrStale {
                detail: data_failure_detail.unwrap_or_else(|| "DATA_NOT_READY".into()),
            });
        }
        if reconciliation_required {
            reasons.push(EntryBlockCategory::ReconciliationRequired);
        }
        if let (Some(used), Some(limit)) = (cumulative_entries_used, cumulative_entry_limit)
            && used >= limit
        {
            reasons.push(EntryBlockCategory::PolicyEntryLimitExhausted { used, limit });
        }
        if let Some(reason) = risk_budget_exhausted_reason {
            reasons.push(EntryBlockCategory::InsufficientRiskBudget { reason });
        }
        if data_ready {
            match market_condition_satisfied {
                Some(false) => reasons.push(EntryBlockCategory::MarketConditionUnmet),
                None => reasons.push(EntryBlockCategory::EntryEvidenceUnavailable),
                Some(true) => {}
            }
        }

        let order_capable = execution_state == super::AutomationSessionState::Running
            && data_ready
            && trading_control_active
            && transmission_permitted
            && !reconciliation_required;
        let can_enter_new_position = order_capable && reasons.is_empty();

        Self {
            execution_state,
            data_ready,
            trading_control_active,
            transmission_permitted,
            order_capable,
            active_holding_risk_krw,
            can_enter_new_position,
            market_condition_satisfied,
            recorded_decision_at_utc: None,
            entry_block_reasons: reasons,
            cumulative_entries_used,
            cumulative_entry_limit,
        }
    }
}

/// Unified single-call buy/no-buy rationale summary (Requirement 3.1).
///
/// Strictly partitions conditions into `TRUE`, `FALSE`, `NOT_EVALUATED`, `NOT_CAPTURED`,
/// and `UNKNOWN` while surfacing risk limit constraints and order/fill outcomes together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnifiedDecisionRationale {
    pub policy_ref: Option<PolicyRevisionRef>,
    pub decision_time: Option<UtcTimestamp>,
    pub condition_trace_capture: SavedFactCaptureStatus,
    pub satisfied_conditions: Vec<String>,
    pub failed_conditions: Vec<String>,
    pub short_circuited_conditions: Vec<String>,
    pub not_captured_conditions: Vec<String>,
    pub unknown_conditions: Vec<String>,
    pub risk_limit_reasons: Vec<RecordedDecisionReason>,
    pub all_reasons: Vec<RecordedDecisionReason>,
    pub strategy_action: RecordedDecisionAction,
    pub constrained_action: RecordedDecisionAction,
    pub execution_state: RecordedExecutionState,
    pub actual_weight_at_decision: Option<Weight>,
    pub raw_target_weight: Option<Weight>,
    pub constrained_target_weight: Option<Weight>,
    pub orders: Vec<RecordedDecisionOrder>,
    pub fills: Vec<RecordedDecisionFill>,
}

impl RecordedDecisionExplanation {
    /// Project a unified buy/no-buy rationale view that strictly separates
    /// `FALSE`, `NOT_EVALUATED`, `NOT_CAPTURED`, and `UNKNOWN` conditions alongside risk limits.
    #[must_use]
    pub fn unified_rationale(&self) -> UnifiedDecisionRationale {
        let mut satisfied = Vec::new();
        let mut failed = Vec::new();
        let mut short_circuited = Vec::new();
        let mut not_captured = Vec::new();
        let mut unknown = Vec::new();

        for trace in &self.condition_trace {
            match &trace.outcome {
                PolicyConditionOutcome::True => satisfied.push(trace.ast_path.clone()),
                PolicyConditionOutcome::False => failed.push(trace.ast_path.clone()),
                PolicyConditionOutcome::NotEvaluated(_) => {
                    short_circuited.push(trace.ast_path.clone());
                }
                PolicyConditionOutcome::NotCaptured(_) => {
                    not_captured.push(trace.ast_path.clone());
                }
                PolicyConditionOutcome::Unknown(_) => unknown.push(trace.ast_path.clone()),
            }
        }

        let mut all_reasons = self.reasons.clone();
        if self.strategy_action != RecordedDecisionAction::Buy
            && let Some((used, limit)) = self
                .condition_trace
                .iter()
                .filter_map(PolicyConditionTrace::captured_entry_quota)
                .find(|(used, limit)| used >= limit)
        {
            all_reasons.push(RecordedDecisionReason {
                stage: RecordedDecisionStage::Constraints,
                code: "POLICY_ENTRY_LIMIT_EXHAUSTED".into(),
                label_ko: format!("저장된 진입 한도 조건 실패 ({used}/{limit})"),
            });
        }
        let risk_limit_reasons = all_reasons
            .iter()
            .filter(|reason| {
                matches!(
                    reason.stage,
                    RecordedDecisionStage::Constraints | RecordedDecisionStage::Admission
                )
            })
            .cloned()
            .collect();

        UnifiedDecisionRationale {
            policy_ref: self.policy_ref.clone(),
            decision_time: self.decision_time,
            condition_trace_capture: self.condition_trace_capture,
            satisfied_conditions: satisfied,
            failed_conditions: failed,
            short_circuited_conditions: short_circuited,
            not_captured_conditions: not_captured,
            unknown_conditions: unknown,
            risk_limit_reasons,
            all_reasons,
            strategy_action: self.strategy_action,
            constrained_action: self.constrained_action,
            execution_state: self.execution_state,
            actual_weight_at_decision: self.actual_weight_at_decision,
            raw_target_weight: self.raw_target_weight,
            constrained_target_weight: self.constrained_target_weight,
            orders: self.orders.clone(),
            fills: self.fills.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EntryBlockCategory, TradableReadinessBreakdown};
    use crate::contracts::AutomationSessionState;

    #[test]
    fn readiness_reports_session_and_control_blocks_on_separate_axes() {
        let stopped = TradableReadinessBreakdown::evaluate(
            AutomationSessionState::Stopped,
            true,
            None,
            true,
            true,
            Some(true),
            None,
            None,
            None,
            None,
            false,
        );
        assert!(!stopped.order_capable);
        assert!(!stopped.can_enter_new_position);
        assert_eq!(
            stopped.entry_block_reasons,
            vec![EntryBlockCategory::ExecutionNotRunning]
        );

        let control_paused = TradableReadinessBreakdown::evaluate(
            AutomationSessionState::Running,
            true,
            None,
            false,
            true,
            Some(true),
            None,
            None,
            None,
            None,
            false,
        );
        assert!(!control_paused.order_capable);
        assert!(!control_paused.can_enter_new_position);
        assert_eq!(
            control_paused.entry_block_reasons,
            vec![EntryBlockCategory::TradingControlPaused]
        );
    }
}
