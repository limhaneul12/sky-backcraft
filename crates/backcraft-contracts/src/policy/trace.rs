//! Deterministic policy evaluation traces, condition evidence, and source provenance.

use super::ast::{CompareOp, PolicyConditionRole};
use crate::experiment::finite_statistic;
use crate::{LabError, PositionState, Weight};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NamedPolicyValue {
    pub id: String,
    #[serde(deserialize_with = "finite_statistic")]
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyTrace {
    pub matched_rule_id: Option<String>,
    pub state_before: Vec<NamedPolicyValue>,
    pub state_after: Vec<NamedPolicyValue>,
    /// Actual Boolean guards visited by a new Rules evaluation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition_trace: Option<Vec<PolicyConditionTrace>>,
    /// Bounded provenance for the actual indicator source observations supplied
    /// to this evaluator. A missing value means it was not captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_provenance: Option<Vec<PolicyIndicatorSourceTrace>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "status",
    content = "reason",
    rename_all = "SCREAMING_SNAKE_CASE",
    deny_unknown_fields
)]
pub enum PolicyConditionOutcome {
    True,
    False,
    Unknown(PolicyConditionReason),
    NotEvaluated(PolicyConditionReason),
    NotCaptured(PolicyConditionReason),
}

impl PolicyConditionOutcome {
    /// Returns true only when the condition was evaluated and satisfied.
    #[must_use]
    pub const fn is_true(&self) -> bool {
        matches!(self, Self::True)
    }

    /// Returns true only when the condition was evaluated and failed.
    #[must_use]
    pub const fn is_false(&self) -> bool {
        matches!(self, Self::False)
    }

    /// Returns true when the condition trace was not captured at decision time.
    #[must_use]
    pub const fn is_not_captured(&self) -> bool {
        matches!(self, Self::NotCaptured(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyConditionReason {
    CrossHistoryUnavailable,
    AndShortCircuit,
    OrShortCircuit,
    IfBranchNotSelected,
    PriorRuleMatched,
    RuleNotMatched,
    TraceNotCaptured,
    RiskLimitBlocked,
}

/// Rules AST context in which an evaluator guard ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyConditionScope {
    RuleCondition { rule_id: String },
    StateTransition { state_id: String },
    RuleTarget { rule_id: String },
    FallbackTarget,
}

/// Finite evaluator float preserved as a JSON number.
///
/// This is a statistical/evaluator value, not an economic decimal or a unit
/// declaration. The immutable policy expression at `ast_path` defines meaning.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
#[schemars(transparent)]
pub struct FinitePolicyNumber(#[serde(deserialize_with = "finite_statistic")] f64);

impl FinitePolicyNumber {
    /// Construct from an evaluator value after verifying the finite invariant.
    /// # Errors
    /// Returns `INTERNAL` when a nonfinite value crosses the capture boundary.
    pub fn new(value: f64) -> Result<Self, LabError> {
        if value.is_finite() {
            Ok(Self(value))
        } else {
            Err(LabError::Internal(
                "nonfinite policy condition evidence".into(),
            ))
        }
    }

    /// Return the exact finite float represented by this captured value.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl PartialEq for FinitePolicyNumber {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for FinitePolicyNumber {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyOperandPair {
    pub left: FinitePolicyNumber,
    pub right: FinitePolicyNumber,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyConditionEvidence {
    Comparison {
        left: FinitePolicyNumber,
        comparison: CompareOp,
        right: FinitePolicyNumber,
    },
    /// Captures the cached crossing sample used by the evaluator. `previous`
    /// is absent only when cross history was unavailable for this evaluation.
    Crossing {
        previous: Option<PolicyOperandPair>,
        current: PolicyOperandPair,
    },
    Position {
        expected: PositionState,
        actual: PositionState,
    },
    CountComparison {
        left: u64,
        comparison: CompareOp,
        right: u64,
    },
    WeightBand {
        target: Weight,
        actual: Weight,
        difference: Weight,
        band: Weight,
    },
    WeightComparison {
        left: Weight,
        comparison: CompareOp,
        right: Weight,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyConditionTrace {
    pub scope: PolicyConditionScope,
    /// Stable Rules AST path or builtin guard path.
    pub ast_path: String,
    /// Rule-condition declarations are metadata; all other scopes are UNSPECIFIED.
    pub role: PolicyConditionRole,
    pub outcome: PolicyConditionOutcome,
    /// Exact boolean returned by the legacy evaluator for evaluated nodes.
    /// `UNKNOWN` retains its legacy boolean here; skipped or uncaptured nodes have no result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_result: Option<bool>,
    /// Evidence read from the actual evaluated primitive guard. Definitions
    /// remain in the frozen policy; skipped or uncaptured expressions carry no evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<PolicyConditionEvidence>,
}

impl PolicyConditionTrace {
    #[must_use]
    pub fn captured_entry_quota(&self) -> Option<(u32, u32)> {
        if self.role != PolicyConditionRole::EntryQuota {
            return None;
        }
        let PolicyConditionEvidence::Comparison {
            left,
            comparison: CompareOp::Lt,
            right,
        } = self.evidence.as_ref()?
        else {
            return None;
        };
        let used = exact_entry_count(left.get())?;
        let limit = exact_entry_count(right.get())?;
        (limit > 0
            && ((used < limit && self.outcome.is_true())
                || (used >= limit && self.outcome.is_false())))
        .then_some((used, limit))
    }
}

pub(super) fn exact_entry_count(value: f64) -> Option<u32> {
    use rust_decimal::prelude::ToPrimitive;
    let integer = value.to_u32()?;
    (f64::from(integer).to_bits() == value.to_bits()).then_some(integer)
}

/// Classify whether a saved condition trace is complete, partial, or absent.
///
/// A trace containing an explicit `NOT_CAPTURED` condition retains partial path
/// information, but must not be reported as a complete condition evaluation.
///
/// # Errors
/// Rejects a not-captured condition that carries a result or evidence.
pub fn condition_trace_capture_status(
    trace: Option<&[PolicyConditionTrace]>,
) -> Result<crate::SavedFactCaptureStatus, LabError> {
    let Some(entries) = trace else {
        return Ok(crate::SavedFactCaptureStatus::NotCaptured);
    };
    for entry in entries {
        if let PolicyConditionOutcome::NotCaptured(reason) = &entry.outcome
            && (*reason != PolicyConditionReason::TraceNotCaptured
                || entry.engine_result.is_some()
                || entry.evidence.is_some())
        {
            return Err(LabError::DataCorrupt(
                "not-captured policy condition contains a result or evidence".into(),
            ));
        }
    }
    Ok(
        if entries.iter().any(|entry| entry.outcome.is_not_captured()) {
            crate::SavedFactCaptureStatus::PartialCapture
        } else {
            crate::SavedFactCaptureStatus::Captured
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicySourceCaptureOrigin {
    CapturedFromEvaluatorStart,
    /// A resumed legacy evaluator did not retain its earlier source capture.
    NotCaptured,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicySourceObservationRef {
    pub observation_id: crate::ObservationId,
    pub content_digest: crate::ContentHash,
    pub open_time: crate::UtcTimestamp,
    pub close_time: crate::UtcTimestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyIndicatorSourceTrace {
    pub indicator_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market: Option<crate::MarketId>,
    pub source_interval: crate::CandleInterval,
    pub required_warmup_bars: u64,
    pub capture_origin: PolicySourceCaptureOrigin,
    /// First observation captured by this evaluator state. With `NOT_CAPTURED`
    /// this anchors only the captured suffix, not the prior checkpoint history.
    pub capture_anchor: Option<PolicySourceObservationRef>,
    /// Number of actual source observations included in this capture segment.
    pub captured_count: u64,
    /// Up to the latest eight actual observations, in source order.
    pub recent_refs: Vec<PolicySourceObservationRef>,
    /// Rolling digest over the captured segment, not an uncaptured checkpoint prefix.
    pub rolling_digest: Option<crate::ContentHash>,
}
