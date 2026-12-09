//! Read-only PAPER shadow-evaluation request and result contracts.

use super::{
    AssetQuantity, ContentHash, LabError, MarketId, PaperSessionId, PolicyRevisionRef,
    PriceCostAttributionUnit, QuoteAmount, ReasonCode, Side, SignalOutcome, SignedAmount,
    UtcTimestamp, Weight,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Maximum decision-divergence examples included in one bounded response.
pub const MAX_PAPER_SHADOW_DIFFERENCES: usize = 100;

/// Read-only evaluation against one fixed, persisted PAPER session snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperShadowRequest {
    pub session_id: PaperSessionId,
    pub market: MarketId,
    /// Session CAS fence captured by the caller before submission.
    pub expected_session_sequence: u64,
    /// The persisted PAPER session's immutable policy identity.
    pub expected_baseline_policy_ref: PolicyRevisionRef,
    /// Immutable candidate policy identity; the definition is resolved by Rust.
    pub candidate_policy_ref: PolicyRevisionRef,
    /// Exact finalized close shared by observed baseline and candidate replay.
    pub cutoff: UtcTimestamp,
}

impl PaperShadowRequest {
    /// Reject a session fence that cannot identify a processed PAPER snapshot.
    ///
    /// # Errors
    /// Returns an invalid-configuration error when the requested sequence is zero.
    pub fn validate(&self) -> Result<(), LabError> {
        if self.expected_session_sequence == 0 {
            return Err(LabError::InvalidConfig(
                "paper shadow requires a nonzero persisted session sequence".into(),
            ));
        }
        Ok(())
    }
}

/// Provenance distinguishes recorded active behavior from candidate simulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperShadowModelSource {
    ObservedPersistedPaper,
    IndependentCandidateReplay,
}

/// Exact account and execution totals for one shadow side.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperShadowModelSummary {
    pub source: PaperShadowModelSource,
    pub policy_ref: PolicyRevisionRef,
    pub decision_count: u64,
    pub order_count: u64,
    pub fill_count: u64,
    pub initial_cash: QuoteAmount,
    pub cash_total: QuoteAmount,
    pub cash_free: QuoteAmount,
    pub cash_reserved: QuoteAmount,
    pub quantity: AssetQuantity,
    pub equity: Option<QuoteAmount>,
    pub cumulative_fees: QuoteAmount,
    pub price_cost_schema_version: String,
    pub price_cost_attribution_unit: PriceCostAttributionUnit,
    pub price_cost_attribution: SignedAmount,
}

/// Aggregate decision, risk, execution, and economic differences.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperShadowDifferenceSummary {
    pub baseline_decisions: u64,
    pub candidate_decisions: u64,
    pub paired_decisions: u64,
    pub decision_disagreements: u64,
    pub risk_disagreements: u64,
    pub execution_disagreements: u64,
    /// Candidate minus observed baseline, in KRW.
    pub cumulative_fee_delta: SignedAmount,
    /// Candidate minus observed baseline, quantity-weighted KRW attribution.
    pub price_cost_attribution_delta: SignedAmount,
    /// `None` when either side has no captured mark at the shared cutoff.
    pub equity_delta: Option<SignedAmount>,
}

/// One bounded example of a differing decision at a shared candle close.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperShadowDecisionDifference {
    pub decision_cutoff: UtcTimestamp,
    pub baseline_target: Option<Weight>,
    pub candidate_target: Option<Weight>,
    pub baseline_constrained_target: Option<Weight>,
    pub candidate_constrained_target: Option<Weight>,
    pub baseline_side: Option<Side>,
    pub candidate_side: Option<Side>,
    pub baseline_outcome: Option<SignalOutcome>,
    pub candidate_outcome: Option<SignalOutcome>,
    pub baseline_risk_limited: Option<bool>,
    pub candidate_risk_limited: Option<bool>,
    pub baseline_risk_reasons: Vec<ReasonCode>,
    pub candidate_risk_reasons: Vec<ReasonCode>,
    pub decision_differs: bool,
    pub risk_differs: bool,
    pub execution_differs: bool,
}

/// Immutable result from observed PAPER history and an independent virtual replay.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperShadowReport {
    pub schema_version: String,
    pub session_id: PaperSessionId,
    pub market: MarketId,
    pub baseline_policy_ref: PolicyRevisionRef,
    pub candidate_policy_ref: PolicyRevisionRef,
    pub as_of_sequence: u64,
    pub cutoff: UtcTimestamp,
    pub input_digest: ContentHash,
    pub baseline: PaperShadowModelSummary,
    pub candidate: PaperShadowModelSummary,
    pub differences: PaperShadowDifferenceSummary,
    /// Always zero; the shadow path has no provider or order-admission capability.
    pub real_orders_emitted: u64,
    /// Always false; shadow results never promote a policy.
    pub promotion_applied: bool,
    /// Earliest divergent decision examples, capped at [`MAX_PAPER_SHADOW_DIFFERENCES`].
    pub decision_differences: Vec<PaperShadowDecisionDifference>,
}
