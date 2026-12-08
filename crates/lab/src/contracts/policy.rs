//! Immutable policy definitions, revisions and deterministic evaluation traces.

use super::experiment::finite_statistic;
use super::{
    ContentHash, EligibleEvidence, EvidenceSnapshotId, LabError, PitPolicy, PolicyId,
    PolicyRevisionId, PositionState, RequestId, StrategyKind, StrategySpec, UtcTimestamp, Weight,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const POLICY_SCHEMA_VERSION: &str = "1.0";
const MAX_DEFINITION_BYTES: usize = 64 * 1024;
const MAX_AST_NODES: usize = 128;
const MAX_AST_DEPTH: usize = 12;
const MAX_INDICATORS: usize = 16;
const MAX_RULES: usize = 16;
const MAX_STATES: usize = 8;
const MAX_WINDOW: usize = 5_000;
const MAX_WINDOW_SLOTS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyOrigin {
    Builtin,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyRevisionRef {
    pub policy_id: PolicyId,
    pub revision_id: PolicyRevisionId,
    pub definition_digest: ContentHash,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrozenPolicyRevision {
    pub reference: PolicyRevisionRef,
    pub revision_number: u32,
    pub parent_revision_id: Option<PolicyRevisionId>,
    pub family: StrategyKind,
    pub origin: PolicyOrigin,
    pub definition: PolicyDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyRevision {
    pub snapshot: FrozenPolicyRevision,
    pub request_id: RequestId,
    pub created_at: UtcTimestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyDefinition {
    pub schema_version: String,
    pub name: String,
    pub description: String,
    pub program: PolicyProgram,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyProgram {
    Builtin { strategy: StrategySpec },
    Rules { program: RulesProgram },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RulesProgram {
    pub indicators: Vec<PolicyIndicator>,
    pub states: Vec<PolicyState>,
    pub rules: Vec<PolicyRule>,
    pub fallback: PolicyTarget,
    pub signal_expiry: PolicySignalExpiry,
    /// Explicit semantic roles for rule-condition nodes. Empty preserves the
    /// original policy definition bytes and leaves observed roles unspecified.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub condition_roles: Vec<PolicyConditionRoleDeclaration>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyIndicator {
    pub id: String,
    pub indicator: PolicyIndicatorKind,
    /// Source candle interval for this indicator. Absent (or equal to the
    /// decision interval) uses the decision stream; a different interval
    /// declares a multi-timeframe source fed from completed bars of that
    /// interval whose close time is at or before each decision time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_interval: Option<super::CandleInterval>,
    /// Source market for this indicator. Absent (or equal to the evaluated
    /// market) uses the evaluated market's stream; a different market declares
    /// a cross-market reference feed fed from completed bars of that market
    /// whose close time is at or before each decision time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market: Option<super::MarketId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyIndicatorKind {
    Open,
    High,
    Low,
    Close,
    Volume,
    QuoteTurnover,
    Sma {
        window: usize,
    },
    Ema {
        window: usize,
    },
    Rsi {
        window: usize,
    },
    SampleVol {
        window: usize,
    },
    AnnualVol {
        window: usize,
    },
    PriorHigh {
        window: usize,
    },
    PriorLow {
        window: usize,
    },
    Atr {
        window: usize,
    },
    BollingerUpper {
        window: usize,
        #[serde(deserialize_with = "finite_statistic")]
        multiplier: f64,
    },
    BollingerLower {
        window: usize,
        #[serde(deserialize_with = "finite_statistic")]
        multiplier: f64,
    },
    BollingerBandwidth {
        window: usize,
        #[serde(deserialize_with = "finite_statistic")]
        multiplier: f64,
    },
    BollingerPercentB {
        window: usize,
        #[serde(deserialize_with = "finite_statistic")]
        multiplier: f64,
    },
    MacdLine {
        fast_window: usize,
        slow_window: usize,
    },
    MacdSignal {
        fast_window: usize,
        slow_window: usize,
        signal_window: usize,
    },
    MacdHistogram {
        fast_window: usize,
        slow_window: usize,
        signal_window: usize,
    },
    ZScore {
        window: usize,
    },
    Roc {
        window: usize,
    },
    DrawdownFromHigh {
        window: usize,
    },
}

/// Lifecycle scope for a policy state slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyStateScope {
    /// Persistent across bars and holding episodes (legacy default).
    #[default]
    Global,
    /// Scoped to the active holding episode: automatically resets to `initial`
    /// while `PositionState::Cash` or when a new episode opens, and evaluates
    /// sequentially on `PositionState::Long` bars so subsequent `Episode` states
    /// and rules on the same bar observe updated values.
    Episode,
}

impl PolicyStateScope {
    /// True when the scope is the default [`Self::Global`], used to omit the field
    /// when serializing legacy policy definitions so their canonical digests remain identical.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Global)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyState {
    pub id: String,
    #[serde(deserialize_with = "finite_statistic")]
    pub initial: f64,
    #[serde(default, skip_serializing_if = "PolicyStateScope::is_default")]
    pub scope: PolicyStateScope,
    pub next: NumericExpr,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum NumericExpr {
    Constant {
        #[serde(deserialize_with = "finite_statistic")]
        value: f64,
    },
    Indicator {
        id: String,
    },
    State {
        id: String,
    },
    ActualWeight,
    ActualQty,
    HeldBars,
    HeldSeconds,
    EntryPrice,
    UnrealizedReturnBps,
    TrailingDrawdownBps,
    AvgEntryPrice,
    AvgCostPrice,
    CostBasisKrw,
    AllocatedEntryFeeKrw,
    TotalCostBasisKrw,
    CostReturnBps,
    GrossUnrealizedPnlKrw,
    NetUnrealizedPnlKrw,
    NetUnrealizedReturnBps,
    LiquidationNetPnlKrw,
    LiquidationNetReturnBps,
    RoundTripCostKrw,
    RoundTripCostBps,
    EpisodePeakClose,
    EpisodeTroughClose,
    PeakCostReturnBps,
    CostTrailingDrawdownBps,
    PeakLiquidationNetPnlKrw,
    PeakLiquidationReturnBps,
    BarRangeBps,
    BarBodyBps,
    CloseLocation,
    EpisodeFillCount,
    LastFillPrice,
    SecondsSinceLastFill,
    MoveSinceLastFillBps,
    UtcHour,
    UtcMinute,
    EvidenceMultiplier,
    EvidenceCoverage,
    Add {
        left: Box<Self>,
        right: Box<Self>,
    },
    Sub {
        left: Box<Self>,
        right: Box<Self>,
    },
    Mul {
        left: Box<Self>,
        right: Box<Self>,
    },
    Div {
        left: Box<Self>,
        right: Box<Self>,
    },
    Min {
        left: Box<Self>,
        right: Box<Self>,
    },
    Max {
        left: Box<Self>,
        right: Box<Self>,
    },
    Abs {
        value: Box<Self>,
    },
    Clamp {
        value: Box<Self>,
        min: Box<Self>,
        max: Box<Self>,
    },
    If {
        condition: Box<BoolExpr>,
        then_value: Box<Self>,
        else_value: Box<Self>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CompareOp {
    Gt,
    Gte,
    Lt,
    Lte,
    Eq,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum BoolExpr {
    Compare {
        comparison: CompareOp,
        left: NumericExpr,
        right: NumericExpr,
    },
    And {
        conditions: Vec<Self>,
    },
    Or {
        conditions: Vec<Self>,
    },
    Not {
        condition: Box<Self>,
    },
    CrossesAbove {
        left: NumericExpr,
        right: NumericExpr,
    },
    CrossesBelow {
        left: NumericExpr,
        right: NumericExpr,
    },
    PositionIs {
        state: PositionState,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyRule {
    pub id: String,
    pub condition: BoolExpr,
    pub target: PolicyTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyConditionRole {
    /// No explicit role metadata was supplied for this AST node.
    Unspecified,
    Entry,
    /// A declared exclusive entry-count ceiling evaluated as `used < limit`.
    EntryQuota,
    Filter,
    Exit,
    Classification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyConditionRoleDeclaration {
    /// Stable evaluator AST path, rooted at `rule:{id}:when`.
    pub ast_path: String,
    /// Role labels are metadata only; the evaluator never branches on them.
    pub role: PolicyConditionRole,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyTarget {
    Hold,
    Weight { value: NumericExpr },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicySignalExpiry {
    EndOfRange,
    DecisionBars { bars: u32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NamedPolicyValue {
    pub id: String,
    #[serde(deserialize_with = "finite_statistic")]
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyEvidenceTrace {
    pub policy: PitPolicy,
    pub snapshot_id: Option<EvidenceSnapshotId>,
    pub used_at: UtcTimestamp,
    pub eligible: Vec<EligibleEvidence>,
    pub coverage_available: bool,
    pub multiplier: Weight,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyTrace {
    pub matched_rule_id: Option<String>,
    pub state_before: Vec<NamedPolicyValue>,
    pub state_after: Vec<NamedPolicyValue>,
    pub evidence: Option<PolicyEvidenceTrace>,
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

    /// Returns true when the condition outcome is unknown (e.g. missing cross history).
    #[must_use]
    pub const fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown(_))
    }

    /// Returns true when short-circuited or skipped by prior rule match.
    #[must_use]
    pub const fn is_not_evaluated(&self) -> bool {
        matches!(self, Self::NotEvaluated(_))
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

/// Rules AST or builtin strategy context in which an evaluator guard ran.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyConditionScope {
    RuleCondition { rule_id: String },
    StateTransition { state_id: String },
    RuleTarget { rule_id: String },
    FallbackTarget,
    BuiltinStrategy { strategy: StrategyKind },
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
    pub(crate) fn new(value: f64) -> Result<Self, LabError> {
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
    pub(crate) fn captured_entry_quota(&self) -> Option<(u32, u32)> {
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

fn exact_entry_count(value: f64) -> Option<u32> {
    use rust_decimal::prelude::ToPrimitive;
    let integer = value.to_u32()?;
    (f64::from(integer).to_bits() == value.to_bits()).then_some(integer)
}

/// Classify whether a saved condition trace is complete, partial, or absent.
///
/// A trace containing an explicit `NOT_CAPTURED` condition retains partial path
/// information, but must not be reported as a complete condition evaluation.
pub(crate) fn condition_trace_capture_status(
    trace: Option<&[PolicyConditionTrace]>,
) -> Result<super::SavedFactCaptureStatus, LabError> {
    let Some(entries) = trace else {
        return Ok(super::SavedFactCaptureStatus::NotCaptured);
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
            super::SavedFactCaptureStatus::PartialCapture
        } else {
            super::SavedFactCaptureStatus::Captured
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
    pub observation_id: super::ObservationId,
    pub content_digest: super::ContentHash,
    pub open_time: super::UtcTimestamp,
    pub close_time: super::UtcTimestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyIndicatorSourceTrace {
    pub indicator_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market: Option<super::MarketId>,
    pub source_interval: super::CandleInterval,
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
    pub rolling_digest: Option<super::ContentHash>,
}

impl PolicyDefinition {
    /// Validate the complete persisted policy definition and all bounded references.
    ///
    /// # Errors
    /// Rejects invalid schemas, names, programs, references, finite values or resource bounds.
    pub fn validate(&self) -> Result<(), LabError> {
        if self.schema_version != POLICY_SCHEMA_VERSION
            || !(1..=64).contains(&self.name.chars().count())
            || self.description.len() > 512
        {
            return Err(LabError::InvalidConfig(
                "policy requires schema 1.0, a 1..=64 character name and <=512 byte description"
                    .into(),
            ));
        }

        match &self.program {
            PolicyProgram::Builtin { strategy } => strategy.validate()?,
            PolicyProgram::Rules { program } => program.validate()?,
        }

        let serialized = serde_json::to_vec(self)?;
        if serialized.len() > MAX_DEFINITION_BYTES {
            return Err(LabError::ResourceLimit(
                "serialized policy definition exceeds 64 KiB".into(),
            ));
        }
        Ok(())
    }

    /// Every declared cross-interval indicator source of this definition.
    #[must_use]
    pub fn declared_source_intervals(&self) -> Vec<crate::contracts::CandleInterval> {
        match &self.program {
            PolicyProgram::Builtin { .. } => Vec::new(),
            PolicyProgram::Rules { program } => program
                .indicators
                .iter()
                .filter_map(|indicator| indicator.source_interval)
                .collect(),
        }
    }

    /// True when any indicator explicitly targets a market other than `evaluated_market`.
    #[must_use]
    pub fn has_external_market_sources(&self, evaluated_market: &super::MarketId) -> bool {
        match &self.program {
            PolicyProgram::Builtin { .. } => false,
            PolicyProgram::Rules { program } => {
                program.has_external_market_sources(evaluated_market)
            }
        }
    }

    /// Every declared `(source_market, source_interval)` feed for indicators that
    /// specify a `source_interval`, falling back to `default_market` when
    /// `source_market` is absent. Returned deduplicated and sorted deterministically.
    #[must_use]
    pub fn declared_source_feeds(
        &self,
        default_market: &super::MarketId,
    ) -> Vec<(super::MarketId, super::CandleInterval)> {
        match &self.program {
            PolicyProgram::Builtin { .. } => Vec::new(),
            PolicyProgram::Rules { program } => program.declared_source_feeds(default_market),
        }
    }

    /// Exact causal source requirements for indicators whose stream differs
    /// from `decision_interval`. Duplicate interval declarations collapse to
    /// the largest indicator warmup and the result is stably ordered by width.
    #[must_use]
    pub fn source_requirements(
        &self,
        decision_interval: crate::contracts::CandleInterval,
    ) -> Vec<(crate::contracts::CandleInterval, usize)> {
        let PolicyProgram::Rules { program } = &self.program else {
            return Vec::new();
        };
        program.source_requirements(decision_interval)
    }

    /// Exact causal external source requirements for one target `evaluated_market`
    /// and `decision_interval`. Includes both cross-interval and cross-market
    /// feeds, collapses duplicate `(market, interval)` keys to the maximum warmup,
    /// and sorts deterministically by `(market.code(), interval duration)`.
    #[must_use]
    pub fn source_requirements_for_market(
        &self,
        evaluated_market: &super::MarketId,
        decision_interval: super::CandleInterval,
    ) -> Vec<(super::MarketId, super::CandleInterval, usize)> {
        let PolicyProgram::Rules { program } = &self.program else {
            return Vec::new();
        };
        program.source_requirements_for_market(evaluated_market, decision_interval)
    }

    /// Required completed decision-stream bars before policy evaluation.
    /// Indicators with an explicit `source_market` or a `source_interval`
    /// different from `decision_interval` are warmed on their own streams and
    /// therefore do not inflate this count.
    ///
    /// # Errors
    /// Rejects an invalid definition or warmup arithmetic overflow.
    pub(crate) fn decision_warmup_bars(
        &self,
        decision_interval: crate::contracts::CandleInterval,
    ) -> Result<usize, LabError> {
        self.validate()?;
        match &self.program {
            PolicyProgram::Builtin { strategy } => strategy.warmup_bars(),
            PolicyProgram::Rules { program } => program.decision_warmup_bars(decision_interval),
        }
    }

    /// Required completed decision-stream bars for a known `evaluated_market`.
    /// An indicator sits on the decision stream iff its effective interval
    /// matches `decision_interval` AND its `source_market` is absent or equals
    /// `evaluated_market`.
    ///
    /// # Errors
    /// Rejects an invalid definition or warmup arithmetic overflow.
    pub fn decision_warmup_bars_for_market(
        &self,
        evaluated_market: &super::MarketId,
        decision_interval: super::CandleInterval,
    ) -> Result<usize, LabError> {
        self.validate()?;
        match &self.program {
            PolicyProgram::Builtin { strategy } => strategy.warmup_bars(),
            PolicyProgram::Rules { program } => {
                program.decision_warmup_bars_for_market(evaluated_market, decision_interval)
            }
        }
    }

    /// Required completed decision bars before evaluating this policy.
    ///
    /// # Errors
    /// Rejects invalid policy definitions or a warmup calculation overflow.
    pub fn warmup_bars(&self) -> Result<usize, LabError> {
        self.validate()?;
        match &self.program {
            PolicyProgram::Builtin { strategy } => strategy.warmup_bars(),
            PolicyProgram::Rules { program } => program.warmup_bars(),
        }
    }

    #[must_use]
    pub fn requires_evidence(&self) -> bool {
        match &self.program {
            PolicyProgram::Builtin { strategy } => matches!(
                strategy,
                StrategySpec::S5 { .. } | StrategySpec::S1CoverageControl { .. }
            ),
            PolicyProgram::Rules { program } => program.requires_evidence(),
        }
    }
}

impl RulesProgram {
    fn validate(&self) -> Result<(), LabError> {
        if self.indicators.len() > MAX_INDICATORS
            || self.rules.len() > MAX_RULES
            || self.states.len() > MAX_STATES
        {
            return Err(LabError::ResourceLimit(
                "policy exceeds 16 indicators, 16 rules or 8 states".into(),
            ));
        }
        if let PolicySignalExpiry::DecisionBars { bars } = self.signal_expiry
            && !(1..=MAX_WINDOW).contains(
                &usize::try_from(bars).map_err(|_| {
                    LabError::InvalidConfig("expiry exceeds platform capacity".into())
                })?,
            )
        {
            return Err(LabError::InvalidConfig(
                "decision-bar expiry must be in 1..=5000".into(),
            ));
        }

        let indicator_ids = unique_ids(self.indicators.iter().map(|item| item.id.as_str()))?;
        let state_ids = unique_ids(self.states.iter().map(|item| item.id.as_str()))?;
        unique_ids(self.rules.iter().map(|item| item.id.as_str()))?;

        let mut window_slots = 0_usize;
        for indicator in &self.indicators {
            let slots = indicator.indicator.validate_and_window_slots()?;
            window_slots = window_slots.checked_add(slots).ok_or_else(|| {
                LabError::ResourceLimit("aggregate policy window slots overflow".into())
            })?;
        }
        if window_slots > MAX_WINDOW_SLOTS {
            return Err(LabError::ResourceLimit(
                "aggregate policy window slots exceed 20000".into(),
            ));
        }

        let mut limits = AstLimits::default();
        for state in &self.states {
            if !state.initial.is_finite() {
                return Err(LabError::InvalidConfig(
                    "policy state initial value must be finite".into(),
                ));
            }
            state
                .next
                .validate(&indicator_ids, &state_ids, &mut limits, 1)?;
        }
        for rule in &self.rules {
            rule.condition
                .validate(&indicator_ids, &state_ids, &mut limits, 1)?;
            rule.target
                .validate(&indicator_ids, &state_ids, &mut limits, 1)?;
        }
        self.fallback
            .validate(&indicator_ids, &state_ids, &mut limits, 1)?;
        validate_condition_roles(self)
    }

    fn warmup_bars(&self) -> Result<usize, LabError> {
        let base = self
            .indicators
            .iter()
            .map(|indicator| indicator.indicator.warmup_bars())
            .max()
            .unwrap_or(1);
        base.checked_add(usize::from(self.has_cross()))
            .ok_or_else(|| LabError::ResourceLimit("policy warmup calculation overflow".into()))
    }

    fn decision_warmup_bars(
        &self,
        decision_interval: crate::contracts::CandleInterval,
    ) -> Result<usize, LabError> {
        let base = self
            .indicators
            .iter()
            .filter(|indicator| {
                indicator.source_interval.unwrap_or(decision_interval) == decision_interval
                    && indicator.source_market.is_none()
            })
            .map(|indicator| indicator.indicator.warmup_bars())
            .max()
            .unwrap_or(1);
        base.checked_add(usize::from(self.has_cross()))
            .ok_or_else(|| LabError::ResourceLimit("policy warmup calculation overflow".into()))
    }

    fn decision_warmup_bars_for_market(
        &self,
        evaluated_market: &super::MarketId,
        decision_interval: super::CandleInterval,
    ) -> Result<usize, LabError> {
        let base = self
            .indicators
            .iter()
            .filter(|indicator| {
                indicator.source_interval.unwrap_or(decision_interval) == decision_interval
                    && indicator
                        .source_market
                        .as_ref()
                        .is_none_or(|market| market == evaluated_market)
            })
            .map(|indicator| indicator.indicator.warmup_bars())
            .max()
            .unwrap_or(1);
        base.checked_add(usize::from(self.has_cross()))
            .ok_or_else(|| LabError::ResourceLimit("policy warmup calculation overflow".into()))
    }

    fn has_external_market_sources(&self, evaluated_market: &super::MarketId) -> bool {
        self.indicators.iter().any(|indicator| {
            indicator
                .source_market
                .as_ref()
                .is_some_and(|market| market != evaluated_market)
        })
    }

    fn declared_source_feeds(
        &self,
        default_market: &super::MarketId,
    ) -> Vec<(super::MarketId, super::CandleInterval)> {
        let mut feeds = Vec::<(super::MarketId, super::CandleInterval)>::new();
        for indicator in &self.indicators {
            let Some(interval) = indicator.source_interval else {
                continue;
            };
            let market = indicator
                .source_market
                .clone()
                .unwrap_or_else(|| default_market.clone());
            if !feeds.contains(&(market.clone(), interval)) {
                feeds.push((market, interval));
            }
        }
        feeds.sort_by(|(m1, i1), (m2, i2)| {
            m1.code().cmp(&m2.code()).then_with(|| {
                i1.duration()
                    .num_seconds()
                    .cmp(&i2.duration().num_seconds())
            })
        });
        feeds
    }

    fn source_requirements(
        &self,
        decision_interval: crate::contracts::CandleInterval,
    ) -> Vec<(crate::contracts::CandleInterval, usize)> {
        let mut requirements = Vec::<(crate::contracts::CandleInterval, usize)>::new();
        for indicator in &self.indicators {
            let source = indicator.source_interval.unwrap_or(decision_interval);
            if source == decision_interval {
                continue;
            }
            let warmup = indicator.indicator.warmup_bars();
            if let Some((_, current)) = requirements
                .iter_mut()
                .find(|(interval, _)| *interval == source)
            {
                *current = (*current).max(warmup);
            } else {
                requirements.push((source, warmup));
            }
        }
        requirements.sort_by_key(|(interval, _)| interval.duration().num_seconds());
        requirements
    }

    fn source_requirements_for_market(
        &self,
        evaluated_market: &super::MarketId,
        decision_interval: super::CandleInterval,
    ) -> Vec<(super::MarketId, super::CandleInterval, usize)> {
        let mut requirements = Vec::<(super::MarketId, super::CandleInterval, usize)>::new();
        for indicator in &self.indicators {
            let source_market = indicator.source_market.as_ref().unwrap_or(evaluated_market);
            let source_interval = indicator.source_interval.unwrap_or(decision_interval);
            if source_market == evaluated_market && source_interval == decision_interval {
                continue;
            }
            let warmup = indicator.indicator.warmup_bars();
            if let Some((_, _, current)) = requirements.iter_mut().find(|(market, interval, _)| {
                market == source_market && *interval == source_interval
            }) {
                *current = (*current).max(warmup);
            } else {
                requirements.push((source_market.clone(), source_interval, warmup));
            }
        }
        requirements.sort_by(|(m1, i1, _), (m2, i2, _)| {
            m1.code().cmp(&m2.code()).then_with(|| {
                i1.duration()
                    .num_seconds()
                    .cmp(&i2.duration().num_seconds())
            })
        });
        requirements
    }

    fn any_expr(
        &self,
        num_pred: fn(&NumericExpr) -> bool,
        bool_pred: fn(&BoolExpr) -> bool,
    ) -> bool {
        self.states
            .iter()
            .any(|state| state.next.any_expr(num_pred, bool_pred))
            || self.rules.iter().any(|rule| {
                rule.condition.any_expr(num_pred, bool_pred)
                    || rule.target.any_expr(num_pred, bool_pred)
            })
            || self.fallback.any_expr(num_pred, bool_pred)
    }

    fn has_cross(&self) -> bool {
        self.any_expr(|_| false, BoolExpr::is_cross_op)
    }

    fn requires_evidence(&self) -> bool {
        self.any_expr(NumericExpr::is_evidence_operand, |_| false)
    }

    /// True when any expression in this rules program references cost-basis, fee,
    /// liquidation `PnL`, or episode accounting watermark operands.
    #[must_use]
    pub fn uses_accounting_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_accounting_operand, |_| false)
    }

    /// True when any expression in this rules program references own-execution
    /// event context operands (`EPISODE_FILL_COUNT`, `LAST_FILL_PRICE`,
    /// `SECONDS_SINCE_LAST_FILL`, or `MOVE_SINCE_LAST_FILL_BPS`).
    #[must_use]
    pub fn uses_execution_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_execution_operand, |_| false)
    }
}

fn validate_condition_roles(program: &RulesProgram) -> Result<(), LabError> {
    if program.condition_roles.len() > MAX_AST_NODES {
        return Err(LabError::ResourceLimit(
            "policy condition role declarations exceed 128 entries".into(),
        ));
    }

    let mut valid_paths = BTreeMap::new();
    for rule in &program.rules {
        collect_condition_paths(
            &rule.condition,
            &format!("rule:{}:when", rule.id),
            &mut valid_paths,
        );
    }

    let mut declared_paths = BTreeSet::new();
    for declaration in &program.condition_roles {
        if declaration.ast_path.len() > 512 {
            return Err(LabError::ResourceLimit(
                "policy condition role AST path exceeds 512 bytes".into(),
            ));
        }
        if declaration.role == PolicyConditionRole::Unspecified {
            return Err(LabError::InvalidConfig(
                "UNSPECIFIED is implicit and cannot be declared as a policy condition role".into(),
            ));
        }
        if !declared_paths.insert(declaration.ast_path.as_str()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate policy condition role path: {}",
                declaration.ast_path
            )));
        }
        let Some(valid_quota) = valid_paths.get(declaration.ast_path.as_str()) else {
            return Err(LabError::InvalidConfig(format!(
                "policy condition role path does not identify a rule condition: {}",
                declaration.ast_path
            )));
        };
        if declaration.role == PolicyConditionRole::EntryQuota && !*valid_quota {
            return Err(LabError::InvalidConfig(
                "ENTRY_QUOTA must identify a state count strictly below a positive integer constant".into(),
            ));
        }
    }
    Ok(())
}

fn collect_condition_paths(expr: &BoolExpr, path: &str, output: &mut BTreeMap<String, bool>) {
    let entry_quota = matches!(expr, BoolExpr::Compare {
        comparison: CompareOp::Lt,
        left: NumericExpr::State { .. },
        right: NumericExpr::Constant { value },
    } if exact_entry_count(*value).is_some_and(|limit| limit > 0));
    output.insert(path.to_owned(), entry_quota);
    match expr {
        BoolExpr::Compare { left, right, .. }
        | BoolExpr::CrossesAbove { left, right }
        | BoolExpr::CrossesBelow { left, right } => {
            collect_numeric_condition_paths(left, &format!("{path}:left"), output);
            collect_numeric_condition_paths(right, &format!("{path}:right"), output);
        }
        BoolExpr::And { conditions } => {
            for (index, condition) in conditions.iter().enumerate() {
                collect_condition_paths(condition, &format!("{path}:and:{index}"), output);
            }
        }
        BoolExpr::Or { conditions } => {
            for (index, condition) in conditions.iter().enumerate() {
                collect_condition_paths(condition, &format!("{path}:or:{index}"), output);
            }
        }
        BoolExpr::Not { condition } => {
            collect_condition_paths(condition, &format!("{path}:not"), output);
        }
        BoolExpr::PositionIs { .. } => {}
    }
}

fn collect_numeric_condition_paths(
    expr: &NumericExpr,
    path: &str,
    output: &mut BTreeMap<String, bool>,
) {
    match expr {
        NumericExpr::Add { left, right }
        | NumericExpr::Sub { left, right }
        | NumericExpr::Mul { left, right }
        | NumericExpr::Div { left, right }
        | NumericExpr::Min { left, right }
        | NumericExpr::Max { left, right } => {
            collect_numeric_condition_paths(left, &format!("{path}:left"), output);
            collect_numeric_condition_paths(right, &format!("{path}:right"), output);
        }
        NumericExpr::Abs { value } => {
            collect_numeric_condition_paths(value, &format!("{path}:value"), output);
        }
        NumericExpr::Clamp { value, min, max } => {
            collect_numeric_condition_paths(value, &format!("{path}:value"), output);
            collect_numeric_condition_paths(min, &format!("{path}:min"), output);
            collect_numeric_condition_paths(max, &format!("{path}:max"), output);
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            collect_condition_paths(condition, &format!("{path}:if"), output);
            collect_numeric_condition_paths(then_value, &format!("{path}:then"), output);
            collect_numeric_condition_paths(else_value, &format!("{path}:else"), output);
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

impl PolicyIndicatorKind {
    fn validate_and_window_slots(&self) -> Result<usize, LabError> {
        let check_window = |window: usize| -> Result<usize, LabError> {
            if (1..=MAX_WINDOW).contains(&window) {
                Ok(window)
            } else {
                Err(LabError::InvalidConfig(
                    "indicator window must be in 1..=5000".into(),
                ))
            }
        };
        match self {
            Self::Sma { window }
            | Self::Ema { window }
            | Self::Rsi { window }
            | Self::SampleVol { window }
            | Self::AnnualVol { window }
            | Self::PriorHigh { window }
            | Self::PriorLow { window }
            | Self::Atr { window }
            | Self::Roc { window }
            | Self::DrawdownFromHigh { window } => check_window(*window),
            Self::ZScore { window } => {
                if (2..=MAX_WINDOW).contains(window) {
                    Ok(*window)
                } else {
                    Err(LabError::InvalidConfig(
                        "z_score indicator window must be in 2..=5000".into(),
                    ))
                }
            }
            Self::BollingerUpper { window, multiplier }
            | Self::BollingerLower { window, multiplier }
            | Self::BollingerBandwidth { window, multiplier }
            | Self::BollingerPercentB { window, multiplier } => {
                let slots = check_window(*window)?;
                if !multiplier.is_finite() || *multiplier <= 0.0 || *multiplier > 100.0 {
                    return Err(LabError::InvalidConfig(
                        "bollinger multiplier must be in (0, 100]".into(),
                    ));
                }
                Ok(slots)
            }
            Self::MacdLine {
                fast_window,
                slow_window,
            } => {
                let fast = check_window(*fast_window)?;
                let slow = check_window(*slow_window)?;
                if fast >= slow {
                    return Err(LabError::InvalidConfig(
                        "macd fast_window must be strictly less than slow_window".into(),
                    ));
                }
                fast.checked_add(slow).ok_or_else(|| {
                    LabError::ResourceLimit("aggregate policy window slots overflow".into())
                })
            }
            Self::MacdSignal {
                fast_window,
                slow_window,
                signal_window,
            }
            | Self::MacdHistogram {
                fast_window,
                slow_window,
                signal_window,
            } => {
                let fast = check_window(*fast_window)?;
                let slow = check_window(*slow_window)?;
                let signal = check_window(*signal_window)?;
                if fast >= slow {
                    return Err(LabError::InvalidConfig(
                        "macd fast_window must be strictly less than slow_window".into(),
                    ));
                }
                fast.checked_add(slow)
                    .and_then(|sum| sum.checked_add(signal))
                    .ok_or_else(|| {
                        LabError::ResourceLimit("aggregate policy window slots overflow".into())
                    })
            }
            Self::Open
            | Self::High
            | Self::Low
            | Self::Close
            | Self::Volume
            | Self::QuoteTurnover => Ok(0),
        }
    }

    pub(crate) fn warmup_bars(&self) -> usize {
        match self {
            Self::Sma { window }
            | Self::Ema { window }
            | Self::BollingerUpper { window, .. }
            | Self::BollingerLower { window, .. }
            | Self::BollingerBandwidth { window, .. }
            | Self::BollingerPercentB { window, .. }
            | Self::ZScore { window }
            | Self::DrawdownFromHigh { window } => *window,
            Self::Rsi { window }
            | Self::SampleVol { window }
            | Self::AnnualVol { window }
            | Self::PriorHigh { window }
            | Self::PriorLow { window }
            | Self::Atr { window }
            | Self::Roc { window } => window.saturating_add(1),
            Self::MacdLine { slow_window, .. } => *slow_window,
            Self::MacdSignal {
                slow_window,
                signal_window,
                ..
            }
            | Self::MacdHistogram {
                slow_window,
                signal_window,
                ..
            } => slow_window.saturating_add(signal_window.saturating_sub(1)),
            Self::Open
            | Self::High
            | Self::Low
            | Self::Close
            | Self::Volume
            | Self::QuoteTurnover => 1,
        }
    }
}

#[derive(Default)]
struct AstLimits {
    nodes: usize,
}

impl AstLimits {
    fn admit(&mut self, depth: usize) -> Result<(), LabError> {
        self.nodes = self
            .nodes
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("policy AST node count overflow".into()))?;
        if self.nodes > MAX_AST_NODES || depth > MAX_AST_DEPTH {
            return Err(LabError::ResourceLimit(
                "policy AST exceeds 128 nodes or depth 12".into(),
            ));
        }
        Ok(())
    }
}

impl NumericExpr {
    fn validate(
        &self,
        indicators: &BTreeSet<String>,
        states: &BTreeSet<String>,
        limits: &mut AstLimits,
        depth: usize,
    ) -> Result<(), LabError> {
        limits.admit(depth)?;
        match self {
            Self::Constant { value } if !value.is_finite() => Err(LabError::InvalidConfig(
                "policy numeric constants must be finite".into(),
            )),
            Self::Indicator { id } if !indicators.contains(id) => Err(LabError::InvalidConfig(
                format!("unknown policy indicator reference: {id}"),
            )),
            Self::State { id } if !states.contains(id) => Err(LabError::InvalidConfig(format!(
                "unknown policy state reference: {id}"
            ))),
            Self::Add { left, right }
            | Self::Sub { left, right }
            | Self::Mul { left, right }
            | Self::Div { left, right }
            | Self::Min { left, right }
            | Self::Max { left, right } => {
                left.validate(indicators, states, limits, depth + 1)?;
                right.validate(indicators, states, limits, depth + 1)
            }
            Self::Abs { value } => value.validate(indicators, states, limits, depth + 1),
            Self::Clamp { value, min, max } => {
                value.validate(indicators, states, limits, depth + 1)?;
                min.validate(indicators, states, limits, depth + 1)?;
                max.validate(indicators, states, limits, depth + 1)
            }
            Self::If {
                condition,
                then_value,
                else_value,
            } => {
                condition.validate(indicators, states, limits, depth + 1)?;
                then_value.validate(indicators, states, limits, depth + 1)?;
                else_value.validate(indicators, states, limits, depth + 1)
            }
            Self::Constant { .. }
            | Self::Indicator { .. }
            | Self::State { .. }
            | Self::ActualWeight
            | Self::ActualQty
            | Self::HeldBars
            | Self::HeldSeconds
            | Self::EntryPrice
            | Self::UnrealizedReturnBps
            | Self::TrailingDrawdownBps
            | Self::AvgEntryPrice
            | Self::AvgCostPrice
            | Self::CostBasisKrw
            | Self::AllocatedEntryFeeKrw
            | Self::TotalCostBasisKrw
            | Self::CostReturnBps
            | Self::GrossUnrealizedPnlKrw
            | Self::NetUnrealizedPnlKrw
            | Self::NetUnrealizedReturnBps
            | Self::LiquidationNetPnlKrw
            | Self::LiquidationNetReturnBps
            | Self::RoundTripCostKrw
            | Self::RoundTripCostBps
            | Self::EpisodePeakClose
            | Self::EpisodeTroughClose
            | Self::PeakCostReturnBps
            | Self::CostTrailingDrawdownBps
            | Self::PeakLiquidationNetPnlKrw
            | Self::PeakLiquidationReturnBps
            | Self::BarRangeBps
            | Self::BarBodyBps
            | Self::CloseLocation
            | Self::EpisodeFillCount
            | Self::LastFillPrice
            | Self::SecondsSinceLastFill
            | Self::MoveSinceLastFillBps
            | Self::UtcHour
            | Self::UtcMinute
            | Self::EvidenceMultiplier
            | Self::EvidenceCoverage => Ok(()),
        }
    }

    fn is_evidence_operand(&self) -> bool {
        matches!(self, Self::EvidenceMultiplier | Self::EvidenceCoverage)
    }

    fn is_accounting_operand(&self) -> bool {
        matches!(
            self,
            Self::AvgEntryPrice
                | Self::AvgCostPrice
                | Self::CostBasisKrw
                | Self::AllocatedEntryFeeKrw
                | Self::TotalCostBasisKrw
                | Self::CostReturnBps
                | Self::GrossUnrealizedPnlKrw
                | Self::NetUnrealizedPnlKrw
                | Self::NetUnrealizedReturnBps
                | Self::LiquidationNetPnlKrw
                | Self::LiquidationNetReturnBps
                | Self::RoundTripCostKrw
                | Self::RoundTripCostBps
                | Self::EpisodePeakClose
                | Self::EpisodeTroughClose
                | Self::PeakCostReturnBps
                | Self::CostTrailingDrawdownBps
                | Self::PeakLiquidationNetPnlKrw
                | Self::PeakLiquidationReturnBps
        )
    }

    fn is_execution_operand(&self) -> bool {
        matches!(
            self,
            Self::EpisodeFillCount
                | Self::LastFillPrice
                | Self::SecondsSinceLastFill
                | Self::MoveSinceLastFillBps
        )
    }

    fn any_expr(&self, num_pred: fn(&Self) -> bool, bool_pred: fn(&BoolExpr) -> bool) -> bool {
        if num_pred(self) {
            return true;
        }
        match self {
            Self::Add { left, right }
            | Self::Sub { left, right }
            | Self::Mul { left, right }
            | Self::Div { left, right }
            | Self::Min { left, right }
            | Self::Max { left, right } => {
                left.any_expr(num_pred, bool_pred) || right.any_expr(num_pred, bool_pred)
            }
            Self::Abs { value } => value.any_expr(num_pred, bool_pred),
            Self::Clamp { value, min, max } => {
                value.any_expr(num_pred, bool_pred)
                    || min.any_expr(num_pred, bool_pred)
                    || max.any_expr(num_pred, bool_pred)
            }
            Self::If {
                condition,
                then_value,
                else_value,
            } => {
                condition.any_expr(num_pred, bool_pred)
                    || then_value.any_expr(num_pred, bool_pred)
                    || else_value.any_expr(num_pred, bool_pred)
            }
            Self::Constant { .. }
            | Self::Indicator { .. }
            | Self::State { .. }
            | Self::ActualWeight
            | Self::ActualQty
            | Self::HeldBars
            | Self::HeldSeconds
            | Self::EntryPrice
            | Self::UnrealizedReturnBps
            | Self::TrailingDrawdownBps
            | Self::AvgEntryPrice
            | Self::AvgCostPrice
            | Self::CostBasisKrw
            | Self::AllocatedEntryFeeKrw
            | Self::TotalCostBasisKrw
            | Self::CostReturnBps
            | Self::GrossUnrealizedPnlKrw
            | Self::NetUnrealizedPnlKrw
            | Self::NetUnrealizedReturnBps
            | Self::LiquidationNetPnlKrw
            | Self::LiquidationNetReturnBps
            | Self::RoundTripCostKrw
            | Self::RoundTripCostBps
            | Self::EpisodePeakClose
            | Self::EpisodeTroughClose
            | Self::PeakCostReturnBps
            | Self::CostTrailingDrawdownBps
            | Self::PeakLiquidationNetPnlKrw
            | Self::PeakLiquidationReturnBps
            | Self::BarRangeBps
            | Self::BarBodyBps
            | Self::CloseLocation
            | Self::EpisodeFillCount
            | Self::LastFillPrice
            | Self::SecondsSinceLastFill
            | Self::MoveSinceLastFillBps
            | Self::UtcHour
            | Self::UtcMinute
            | Self::EvidenceMultiplier
            | Self::EvidenceCoverage => false,
        }
    }

    /// True when this expression uses any cost-basis, fee, liquidation `PnL`, or
    /// episode accounting watermark operand.
    #[must_use]
    pub fn uses_accounting_operands(&self) -> bool {
        self.any_expr(Self::is_accounting_operand, |_| false)
    }

    /// True when this expression uses any own-execution event context operand.
    #[must_use]
    pub fn uses_execution_operands(&self) -> bool {
        self.any_expr(Self::is_execution_operand, |_| false)
    }
}

impl BoolExpr {
    fn validate(
        &self,
        indicators: &BTreeSet<String>,
        states: &BTreeSet<String>,
        limits: &mut AstLimits,
        depth: usize,
    ) -> Result<(), LabError> {
        limits.admit(depth)?;
        match self {
            Self::Compare { left, right, .. }
            | Self::CrossesAbove { left, right }
            | Self::CrossesBelow { left, right } => {
                left.validate(indicators, states, limits, depth + 1)?;
                right.validate(indicators, states, limits, depth + 1)
            }
            Self::And { conditions } | Self::Or { conditions } => {
                for condition in conditions {
                    condition.validate(indicators, states, limits, depth + 1)?;
                }
                Ok(())
            }
            Self::Not { condition } => condition.validate(indicators, states, limits, depth + 1),
            Self::PositionIs { .. } => Ok(()),
        }
    }

    fn is_cross_op(&self) -> bool {
        matches!(self, Self::CrossesAbove { .. } | Self::CrossesBelow { .. })
    }

    fn any_expr(&self, num_pred: fn(&NumericExpr) -> bool, bool_pred: fn(&Self) -> bool) -> bool {
        if bool_pred(self) {
            return true;
        }
        match self {
            Self::Compare { left, right, .. }
            | Self::CrossesAbove { left, right }
            | Self::CrossesBelow { left, right } => {
                left.any_expr(num_pred, bool_pred) || right.any_expr(num_pred, bool_pred)
            }
            Self::And { conditions } | Self::Or { conditions } => conditions
                .iter()
                .any(|condition| condition.any_expr(num_pred, bool_pred)),
            Self::Not { condition } => condition.any_expr(num_pred, bool_pred),
            Self::PositionIs { .. } => false,
        }
    }

    /// True when this boolean condition uses any cost-basis or episode accounting operand.
    #[must_use]
    pub fn uses_accounting_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_accounting_operand, |_| false)
    }

    /// True when this boolean condition uses any own-execution event context operand.
    #[must_use]
    pub fn uses_execution_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_execution_operand, |_| false)
    }
}

impl PolicyTarget {
    fn validate(
        &self,
        indicators: &BTreeSet<String>,
        states: &BTreeSet<String>,
        limits: &mut AstLimits,
        depth: usize,
    ) -> Result<(), LabError> {
        match self {
            Self::Hold => Ok(()),
            Self::Weight { value } => value.validate(indicators, states, limits, depth),
        }
    }

    fn any_expr(
        &self,
        num_pred: fn(&NumericExpr) -> bool,
        bool_pred: fn(&BoolExpr) -> bool,
    ) -> bool {
        match self {
            Self::Hold => false,
            Self::Weight { value } => value.any_expr(num_pred, bool_pred),
        }
    }

    /// True when this target expression uses any cost-basis or episode accounting operand.
    #[must_use]
    pub fn uses_accounting_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_accounting_operand, |_| false)
    }

    /// True when this target expression uses any own-execution event context operand.
    #[must_use]
    pub fn uses_execution_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_execution_operand, |_| false)
    }
}

fn unique_ids<'a>(ids: impl Iterator<Item = &'a str>) -> Result<BTreeSet<String>, LabError> {
    let mut unique = BTreeSet::new();
    for id in ids {
        if !valid_local_id(id) || !unique.insert(id.to_owned()) {
            return Err(LabError::InvalidConfig(
                "policy IDs must be unique 1..=64 character ASCII alphanumeric, hyphen or underscore names"
                    .into(),
            ));
        }
    }
    Ok(unique)
}

fn valid_local_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constant(value: f64) -> NumericExpr {
        NumericExpr::Constant { value }
    }

    fn definition(program: RulesProgram) -> PolicyDefinition {
        PolicyDefinition {
            schema_version: POLICY_SCHEMA_VERSION.into(),
            name: "custom_policy".into(),
            description: String::new(),
            program: PolicyProgram::Rules { program },
        }
    }

    fn valid_program() -> RulesProgram {
        RulesProgram {
            indicators: vec![PolicyIndicator {
                id: "close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: None,
                source_market: None,
            }],
            states: vec![PolicyState {
                id: "memory".into(),
                initial: 0.0,
                scope: PolicyStateScope::Global,
                next: NumericExpr::State {
                    id: "memory".into(),
                },
            }],
            rules: vec![PolicyRule {
                id: "enter".into(),
                condition: BoolExpr::Compare {
                    comparison: CompareOp::Gt,
                    left: NumericExpr::Indicator { id: "close".into() },
                    right: constant(0.0),
                },
                target: PolicyTarget::Weight {
                    value: constant(1.0),
                },
            }],
            fallback: PolicyTarget::Hold,
            signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
            condition_roles: Vec::new(),
        }
    }

    #[test]
    fn quota_role_requires_an_integer_state_limit() {
        let mut program = valid_program();
        program
            .condition_roles
            .push(PolicyConditionRoleDeclaration {
                ast_path: "rule:enter:when".into(),
                role: PolicyConditionRole::EntryQuota,
            });
        assert!(definition(program.clone()).validate().is_err());
        program.rules[0].condition = BoolExpr::Compare {
            comparison: CompareOp::Lt,
            left: NumericExpr::State {
                id: "memory".into(),
            },
            right: constant(12.0),
        };
        assert!(definition(program).validate().is_ok());
    }

    #[test]
    fn validator_enforces_limits_references_and_finite_values() {
        assert!(definition(valid_program()).validate().is_ok());

        let mut invalid_reference = valid_program();
        invalid_reference.rules[0].condition = BoolExpr::PositionIs {
            state: PositionState::Cash,
        };
        invalid_reference.states[0].next = NumericExpr::Indicator {
            id: "missing".into(),
        };
        assert!(definition(invalid_reference).validate().is_err());

        let mut invalid_window = valid_program();
        invalid_window.indicators[0].indicator = PolicyIndicatorKind::Sma { window: 5_001 };
        assert!(definition(invalid_window).validate().is_err());

        let mut nonfinite = valid_program();
        nonfinite.states[0].initial = f64::NAN;
        assert!(definition(nonfinite).validate().is_err());

        let mut oversized_ast = constant(0.0);
        for _ in 0..MAX_AST_DEPTH {
            oversized_ast = NumericExpr::Abs {
                value: Box::new(oversized_ast),
            };
        }
        let mut excessive_depth = valid_program();
        excessive_depth.rules[0].target = PolicyTarget::Weight {
            value: oversized_ast,
        };
        assert!(definition(excessive_depth).validate().is_err());
    }

    #[test]
    fn source_market_none_preserves_legacy_json_and_definition_digest() -> Result<(), LabError> {
        let def = definition(valid_program());
        let serialized = serde_json::to_string(&def)?;
        assert!(
            !serialized.contains("source_market"),
            "None source_market must be omitted from canonical JSON: {serialized}"
        );
        let legacy_json = r#"{"schema_version":"1.0","name":"custom_policy","description":"","program":{"kind":"RULES","program":{"indicators":[{"id":"close","indicator":{"kind":"CLOSE"}}],"states":[{"id":"memory","initial":0.0,"next":{"op":"STATE","id":"memory"}}],"rules":[{"id":"enter","condition":{"op":"COMPARE","comparison":"GT","left":{"op":"INDICATOR","id":"close"},"right":{"op":"CONSTANT","value":0.0}},"target":{"kind":"WEIGHT","value":{"op":"CONSTANT","value":1.0}}}],"fallback":{"kind":"HOLD"},"signal_expiry":{"kind":"DECISION_BARS","bars":1}}}}"#;
        assert_eq!(serialized, legacy_json);
        let round_trip: PolicyDefinition = serde_json::from_str(legacy_json)?;
        assert_eq!(
            ContentHash::of_value(&def)?,
            ContentHash::of_value(&round_trip)?
        );
        Ok(())
    }

    #[test]
    fn cross_market_source_requirements_and_warmup_depend_on_evaluated_market()
    -> Result<(), LabError> {
        let btc = super::super::MarketId::parse_upbit("KRW-BTC")?;
        let eth = super::super::MarketId::parse_upbit("KRW-ETH")?;
        let xrp = super::super::MarketId::parse_upbit("KRW-XRP")?;
        let program = RulesProgram {
            indicators: vec![
                PolicyIndicator {
                    id: "local_sma".into(),
                    indicator: PolicyIndicatorKind::Sma { window: 3 },
                    source_interval: None,
                    source_market: None,
                },
                PolicyIndicator {
                    id: "btc_m15_sma".into(),
                    indicator: PolicyIndicatorKind::Sma { window: 12 },
                    source_interval: None,
                    source_market: Some(btc.clone()),
                },
                PolicyIndicator {
                    id: "btc_h1_ema_fast".into(),
                    indicator: PolicyIndicatorKind::Ema { window: 5 },
                    source_interval: Some(super::super::CandleInterval::H1),
                    source_market: Some(btc.clone()),
                },
                PolicyIndicator {
                    id: "btc_h1_ema_slow".into(),
                    indicator: PolicyIndicatorKind::Ema { window: 20 },
                    source_interval: Some(super::super::CandleInterval::H1),
                    source_market: Some(btc.clone()),
                },
                PolicyIndicator {
                    id: "eth_h4_close".into(),
                    indicator: PolicyIndicatorKind::Close,
                    source_interval: Some(super::super::CandleInterval::H4),
                    source_market: Some(eth.clone()),
                },
            ],
            states: Vec::new(),
            rules: Vec::new(),
            fallback: PolicyTarget::Hold,
            signal_expiry: PolicySignalExpiry::EndOfRange,
            condition_roles: Vec::new(),
        };
        let def = definition(program);
        def.validate()?;

        // Unknown market: only source_market.is_none() indicators warm the decision stream.
        assert_eq!(
            def.decision_warmup_bars(super::super::CandleInterval::M15)?,
            3
        );
        // Evaluated on KRW-XRP: btc_m15_sma is external, so decision warmup stays 3.
        assert_eq!(
            def.decision_warmup_bars_for_market(&xrp, super::super::CandleInterval::M15)?,
            3
        );
        assert!(def.has_external_market_sources(&xrp));
        assert_eq!(
            def.source_requirements_for_market(&xrp, super::super::CandleInterval::M15),
            vec![
                (btc.clone(), super::super::CandleInterval::M15, 12),
                (btc.clone(), super::super::CandleInterval::H1, 20),
                (eth.clone(), super::super::CandleInterval::H4, 1),
            ]
        );

        // Evaluated on KRW-BTC: btc_m15_sma sits on the decision stream (warmup 12),
        // while BTC H1 and ETH H4 remain external.
        assert_eq!(
            def.decision_warmup_bars_for_market(&btc, super::super::CandleInterval::M15)?,
            12
        );
        assert!(def.has_external_market_sources(&btc));
        assert_eq!(
            def.source_requirements_for_market(&btc, super::super::CandleInterval::M15),
            vec![
                (btc.clone(), super::super::CandleInterval::H1, 20),
                (eth.clone(), super::super::CandleInterval::H4, 1),
            ]
        );

        assert_eq!(
            def.declared_source_feeds(&xrp),
            vec![
                (btc, super::super::CandleInterval::H1),
                (eth, super::super::CandleInterval::H4),
            ]
        );
        Ok(())
    }
}
