//! Strategy validation freeze, review approval, and live adoption gate contracts.
//!
//! Research freezes exact strategy, dataset, cost, capital, warmup, window,
//! stop-loss, and cooldown assumptions alongside pre-registered acceptance
//! criteria (`criteria_frozen_at_utc <= evaluation_completed_at_utc`). Review
//! links evaluation evidence (`in_sample_run_id`, optional out-of-sample,
//! research suite, and paper session) and risk ceilings (`approved_risk`) to a
//! bounded validity window `[valid_from_utc, valid_until_utc)`.
//!
//! The single pure comparator [`compare_session_against_approval`] is shared by
//! observe-first inspection (`ApprovalCheck`), pre-start gating (`Start`),
//! explicit legacy binding (`BindApproval`), `Resume`, and `SetWindow`.

use super::{
    AutomationRiskPolicy, AutomationSessionId, AutomationSessionMode, AutomationSessionView,
    CandleInterval, ContentHash, DatasetId, FrozenPolicyRevision, LabError, MarketId,
    PaperSessionId, PolicyRevisionRef, QuoteAmount, RequestId, RunId, UtcTimestamp,
    validate_automation_account_identity,
};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Bounded opaque identity for a durable strategy adoption approval record.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String", into = "String")]
#[schemars(with = "String")]
pub struct AutomationApprovalId(String);

impl AutomationApprovalId {
    /// Construct a bounded opaque strategy adoption approval identity.
    ///
    /// # Errors
    /// Rejects empty, oversized, or unsafe identities.
    pub fn new(value: impl Into<String>) -> Result<Self, LabError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 96
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(LabError::InvalidConfig(
                "AutomationApprovalId must contain 1..96 ASCII letters, digits, hyphens or underscores"
                    .into(),
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn from_seed(seed: &str) -> Self {
        Self(format!(
            "approval-{}",
            ContentHash::of_bytes(seed.as_bytes())
        ))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AutomationApprovalId {
    type Error = LabError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AutomationApprovalId> for String {
    fn from(value: AutomationApprovalId) -> Self {
        value.0
    }
}

impl fmt::Display for AutomationApprovalId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Durable per-account enforcement mode for pre-start strategy adoption approvals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationAdoptionEnforcementMode {
    /// Default on existing/unconfigured accounts: legacy unbound starts remain
    /// permitted while explicitly supplied `approval_id`s are strictly verified
    /// and existing sessions can inspect comparisons before transitioning.
    #[default]
    ObserveLegacy,
    /// Every `LIVE` start on this account requires a valid, matching
    /// `approval_id`; unapproved starts are refused before session creation.
    EnforceLiveApproval,
}

/// Honest provenance of a local SQLite check performed at approval registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationApprovalEvidenceStatus {
    /// Referenced artifact existed in the local SQLite store and matched its frozen identity.
    VerifiedLocal,
    /// Referenced artifact was not stored in this local SQLite database; retained as an
    /// unverified external reference rather than falsely promoted to verified.
    ExternalReference,
    /// Optional reference was omitted from the approval record.
    NotProvided,
}

/// Verification summary of research and evaluation artifacts linked at registration time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationApprovalLocalEvidenceVerification {
    pub policy_revision: AutomationApprovalEvidenceStatus,
    pub dataset: AutomationApprovalEvidenceStatus,
    pub in_sample_run: AutomationApprovalEvidenceStatus,
    pub out_of_sample_run: AutomationApprovalEvidenceStatus,
    pub research_suite: AutomationApprovalEvidenceStatus,
    pub paper_session: AutomationApprovalEvidenceStatus,
}

/// Frozen strategy research specification and review approval input submitted for registration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAdoptionApprovalInput {
    pub approval_id: AutomationApprovalId,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub policy_ref: PolicyRevisionRef,
    pub dataset_id: DatasetId,
    pub dataset_semantic_digest: ContentHash,
    pub market: MarketId,
    pub decision_interval: CandleInterval,
    pub cost_assumptions_digest: ContentHash,
    pub fee_bps: u32,
    pub slippage_bps: u32,
    pub approved_capital_krw: QuoteAmount,
    pub warmup_bars: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_active_from: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_active_until: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop_loss_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reentry_cooldown_bars: Option<u32>,
    pub approved_risk: AutomationRiskPolicy,
    pub acceptance_criteria_digest: ContentHash,
    pub criteria_frozen_at_utc: UtcTimestamp,
    pub evaluation_completed_at_utc: UtcTimestamp,
    pub in_sample_run_id: RunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_sample_run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub research_suite_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_session_id: Option<PaperSessionId>,
    pub valid_from_utc: UtcTimestamp,
    pub valid_until_utc: UtcTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_note: Option<String>,
}

impl AutomationAdoptionApprovalInput {
    /// Validate pre-result causality, validity range, cost/capital bounds,
    /// risk consistency, and whole-second UTC timestamps fail-closed.
    ///
    /// # Errors
    /// Rejects post-result acceptance criteria, invalid validity ranges,
    /// mismatched risk/stop-loss settings, or out-of-range numeric bounds.
    pub fn validate(&self) -> Result<(), LabError> {
        validate_automation_account_identity(self.mode, &self.account_identity)?;
        self.approved_risk.validate_for_mode(self.mode)?;
        if self.approved_capital_krw.get() <= Decimal::ZERO {
            return Err(LabError::InvalidConfig(
                "APPROVAL_CAPITAL_INVALID: approved_capital_krw must be strictly positive".into(),
            ));
        }
        if self.fee_bps > 10_000 || self.slippage_bps > 10_000 {
            return Err(LabError::InvalidConfig(
                "APPROVAL_COST_ASSUMPTION_INVALID: fee_bps and slippage_bps must be in 0..=10000"
                    .into(),
            ));
        }
        if self.approved_risk.hard_stop_loss_bps != self.hard_stop_loss_bps {
            return Err(LabError::InvalidConfig(
                "APPROVAL_HARD_STOP_LOSS_INCONSISTENT: hard_stop_loss_bps must match approved_risk.hard_stop_loss_bps"
                    .into(),
            ));
        }
        if self.approved_risk.reentry_cooldown_bars != self.reentry_cooldown_bars {
            return Err(LabError::InvalidConfig(
                "APPROVAL_REENTRY_COOLDOWN_INCONSISTENT: reentry_cooldown_bars must match approved_risk.reentry_cooldown_bars"
                    .into(),
            ));
        }
        for (name, timestamp) in [
            ("criteria_frozen_at_utc", self.criteria_frozen_at_utc),
            (
                "evaluation_completed_at_utc",
                self.evaluation_completed_at_utc,
            ),
            ("valid_from_utc", self.valid_from_utc),
            ("valid_until_utc", self.valid_until_utc),
        ] {
            if timestamp.0.timestamp_subsec_nanos() != 0 {
                return Err(LabError::InvalidConfig(format!(
                    "APPROVAL_TIMESTAMP_PRECISION: {name} must be whole seconds"
                )));
            }
        }
        if self.criteria_frozen_at_utc > self.evaluation_completed_at_utc {
            return Err(LabError::InvalidConfig(
                "ACCEPTANCE_CRITERIA_POST_RESULT: criteria_frozen_at_utc must be at or before evaluation_completed_at_utc"
                    .into(),
            ));
        }
        if self.valid_from_utc >= self.valid_until_utc {
            return Err(LabError::InvalidConfig(
                "APPROVAL_VALIDITY_RANGE_INVALID: valid_from_utc must be strictly before valid_until_utc"
                    .into(),
            ));
        }
        if self.approved_active_from.is_some() || self.approved_active_until.is_some() {
            if self.hard_stop_loss_bps.is_none() {
                return Err(LabError::InvalidConfig(
                    "APPROVAL_ACTIVE_WINDOW_REQUIRES_STOP_LOSS: approved_active_from/until require hard_stop_loss_bps"
                        .into(),
                ));
            }
            if [self.approved_active_from, self.approved_active_until]
                .into_iter()
                .flatten()
                .any(|bound| bound.0.timestamp_subsec_nanos() != 0)
            {
                return Err(LabError::InvalidConfig(
                    "APPROVAL_ACTIVE_WINDOW_PRECISION: approved_active_from and approved_active_until must be whole seconds"
                        .into(),
                ));
            }
            if let (Some(from), Some(until)) =
                (self.approved_active_from, self.approved_active_until)
                && from >= until
            {
                return Err(LabError::InvalidConfig(
                    "APPROVAL_ACTIVE_WINDOW_INVALID: approved_active_from must be before approved_active_until"
                        .into(),
                ));
            }
        }
        if let Some(suite_id) = &self.research_suite_id
            && (suite_id.is_empty()
                || suite_id.len() > 96
                || !suite_id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'))
        {
            return Err(LabError::InvalidConfig(
                "APPROVAL_RESEARCH_SUITE_ID_INVALID: research_suite_id must contain 1..96 ASCII letters, digits, hyphens or underscores"
                    .into(),
            ));
        }
        if let Some(note) = &self.review_note
            && note.len() > 512
        {
            return Err(LabError::InvalidConfig(
                "APPROVAL_REVIEW_NOTE_TOO_LONG: review_note must not exceed 512 bytes".into(),
            ));
        }
        Ok(())
    }

    /// Compute the deterministic canonical SHA-256 digest of the approval specification.
    ///
    /// # Errors
    /// Propagates contract validation or serialization failures.
    pub fn canonical_digest(&self) -> Result<ContentHash, LabError> {
        self.validate()?;
        ContentHash::of_value(self)
    }
}

/// Durable immutable strategy adoption approval record persisted in SQLite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAdoptionApproval {
    pub approval_id: AutomationApprovalId,
    pub approval_digest: ContentHash,
    pub request_id: RequestId,
    pub registered_at_utc: UtcTimestamp,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub policy_ref: PolicyRevisionRef,
    pub dataset_id: DatasetId,
    pub dataset_semantic_digest: ContentHash,
    pub market: MarketId,
    pub decision_interval: CandleInterval,
    pub cost_assumptions_digest: ContentHash,
    pub fee_bps: u32,
    pub slippage_bps: u32,
    pub approved_capital_krw: QuoteAmount,
    pub warmup_bars: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_active_from: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_active_until: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop_loss_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reentry_cooldown_bars: Option<u32>,
    pub approved_risk: AutomationRiskPolicy,
    pub acceptance_criteria_digest: ContentHash,
    pub criteria_frozen_at_utc: UtcTimestamp,
    pub evaluation_completed_at_utc: UtcTimestamp,
    pub in_sample_run_id: RunId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_sample_run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub research_suite_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_session_id: Option<PaperSessionId>,
    pub valid_from_utc: UtcTimestamp,
    pub valid_until_utc: UtcTimestamp,
    pub local_policy_verified: bool,
    pub local_evidence: AutomationApprovalLocalEvidenceVerification,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_note: Option<String>,
}

impl AutomationAdoptionApproval {
    /// Reconstruct the canonical specification input projection for digest re-verification.
    #[must_use]
    pub fn to_input(&self) -> AutomationAdoptionApprovalInput {
        AutomationAdoptionApprovalInput {
            approval_id: self.approval_id.clone(),
            account_identity: self.account_identity.clone(),
            mode: self.mode,
            policy_ref: self.policy_ref.clone(),
            dataset_id: self.dataset_id.clone(),
            dataset_semantic_digest: self.dataset_semantic_digest.clone(),
            market: self.market.clone(),
            decision_interval: self.decision_interval,
            cost_assumptions_digest: self.cost_assumptions_digest.clone(),
            fee_bps: self.fee_bps,
            slippage_bps: self.slippage_bps,
            approved_capital_krw: self.approved_capital_krw,
            warmup_bars: self.warmup_bars,
            approved_active_from: self.approved_active_from,
            approved_active_until: self.approved_active_until,
            hard_stop_loss_bps: self.hard_stop_loss_bps,
            reentry_cooldown_bars: self.reentry_cooldown_bars,
            approved_risk: self.approved_risk.clone(),
            acceptance_criteria_digest: self.acceptance_criteria_digest.clone(),
            criteria_frozen_at_utc: self.criteria_frozen_at_utc,
            evaluation_completed_at_utc: self.evaluation_completed_at_utc,
            in_sample_run_id: self.in_sample_run_id.clone(),
            out_of_sample_run_id: self.out_of_sample_run_id.clone(),
            research_suite_id: self.research_suite_id.clone(),
            paper_session_id: self.paper_session_id.clone(),
            valid_from_utc: self.valid_from_utc,
            valid_until_utc: self.valid_until_utc,
            review_note: self.review_note.clone(),
        }
    }

    /// Verify that persisted approval invariants and `approval_digest` remain intact.
    ///
    /// # Errors
    /// Returns [`LabError::DataCorrupt`] if stored fields fail validation or
    /// disagree with `approval_digest`.
    pub fn verify_integrity(&self) -> Result<(), LabError> {
        let computed = self
            .to_input()
            .canonical_digest()
            .map_err(|error| LabError::DataCorrupt(format!("stored approval invalid: {error}")))?;
        if computed != self.approval_digest {
            return Err(LabError::DataCorrupt(format!(
                "stored approval {} digest mismatch: expected {}, computed {}",
                self.approval_id, self.approval_digest, computed
            )));
        }
        Ok(())
    }
}

/// Durable read projection for one account's adoption enforcement policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAdoptionPolicyView {
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub enforcement: AutomationAdoptionEnforcementMode,
    pub sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_utc: Option<UtcTimestamp>,
}

/// Exact single-field discrepancy between an approval record and a session request/state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationApprovalMismatch {
    pub field: String,
    pub code: String,
    pub approved: String,
    pub requested: String,
}

/// Deterministic field-by-field comparison of a session or start request against an approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationApprovalComparison {
    pub approval_id: AutomationApprovalId,
    pub approval_digest: ContentHash,
    pub checked_at_utc: UtcTimestamp,
    pub matched: bool,
    pub expired: bool,
    pub not_yet_valid: bool,
    pub mismatches: Vec<AutomationApprovalMismatch>,
}

impl AutomationApprovalComparison {
    /// Build a compact deterministic mismatch summary naming every mismatched field.
    #[must_use]
    pub fn refusal_summary(&self) -> String {
        if self.mismatches.is_empty() {
            return "APPROVAL_MATCHED".into();
        }
        let parts = self
            .mismatches
            .iter()
            .map(|item| {
                format!(
                    "{}({}) [approved={}, requested={}]",
                    item.field, item.code, item.approved, item.requested
                )
            })
            .collect::<Vec<_>>();
        format!(
            "APPROVAL_MISMATCH for {}: {}",
            self.approval_id,
            parts.join("; ")
        )
    }

    /// Return the primary machine-readable refusal reason code for audit indexing.
    #[must_use]
    pub fn primary_reason_code(&self) -> String {
        if let Some(first) = self.mismatches.first() {
            if self.mismatches.len() == 1 {
                return first.code.clone();
            }
            return "APPROVAL_MISMATCH".into();
        }
        "APPROVAL_MATCHED".into()
    }
}

/// Readback response for `AutomationSessionQuery::ApprovalCheck`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionApprovalCheckView {
    pub session_id: AutomationSessionId,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub session_sequence: u64,
    pub enforcement: AutomationAdoptionEnforcementMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_approval_id: Option<AutomationApprovalId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluated_approval_id: Option<AutomationApprovalId>,
    /// True when the session has no bound `approval_id` yet (observe-first legacy session).
    pub legacy_unbound_session: bool,
    pub checked_at_utc: UtcTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<AutomationApprovalComparison>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Paginated list of registered strategy adoption approvals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAdoptionApprovalPage {
    pub items: Vec<AutomationAdoptionApproval>,
    pub returned_count: u64,
    pub total_count: u64,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u32>,
    /// Deprecated: the same value as `next_cursor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
}

/// Kind of durable adoption gate audit event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationAdoptionAuditKind {
    ApprovalRegistered,
    AdoptionPolicyUpdated,
    SessionApprovalBound,
    StartRefused,
    ResumeRefused,
    SetWindowRefused,
    BindRefused,
    OrderExpiredEntryBlocked,
}

/// One append-only durable adoption gate audit record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAdoptionAuditEvent {
    pub event_sequence: u64,
    pub event_kind: AutomationAdoptionAuditKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<AutomationSessionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<AutomationSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<AutomationApprovalId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    pub reason_code: String,
    pub reason_detail: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mismatches: Vec<AutomationApprovalMismatch>,
    pub observed_at_utc: UtcTimestamp,
}

/// Paginated list of durable adoption gate audit events (newest first).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAdoptionAuditPage {
    pub items: Vec<AutomationAdoptionAuditEvent>,
    pub returned_count: u64,
    pub total_count: u64,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u32>,
    /// Deprecated: the same value as `next_cursor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
}

/// Governance write action kind recorded on adoption command receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationAdoptionWriteAction {
    RegisterApproval,
    SetAdoptionPolicy,
    BindApproval,
}

/// Outcome of an adoption governance write request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationAdoptionWriteOutcome {
    Applied,
    Replayed,
    NoOp,
}

/// Receipt returned by every `AutomationAdoptionWrite` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAdoptionWriteReceipt {
    pub request_id: RequestId,
    pub action: AutomationAdoptionWriteAction,
    pub outcome: AutomationAdoptionWriteOutcome,
    pub observed_at_utc: UtcTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Durable governance commands for strategy adoption approvals and account enforcement policy.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationAdoptionWrite {
    /// Register an immutable frozen research & review approval record.
    RegisterApproval {
        request_id: RequestId,
        approval: Box<AutomationAdoptionApprovalInput>,
        /// When true, require referenced `policy_ref`, `dataset_id`, `in_sample_run_id`,
        /// and any supplied `out_of_sample_run_id`/`research_suite_id`/`paper_session_id`
        /// to exist in this local SQLite database and pass digest/status verification.
        /// When false (default), any reference that exists locally is still verified fail-closed,
        /// while absent external references are recorded as `EXTERNAL_REFERENCE`.
        #[serde(default)]
        require_local_evidence: bool,
    },
    /// Update the durable per-account adoption enforcement mode (`OBSERVE_LEGACY` or
    /// `ENFORCE_LIVE_APPROVAL`).
    SetAdoptionPolicy {
        request_id: RequestId,
        account_identity: String,
        mode: AutomationSessionMode,
        enforcement: AutomationAdoptionEnforcementMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_note: Option<String>,
    },
    /// Explicitly bind an existing non-stopped automation session to a matching valid approval
    /// under session `expected_sequence` CAS (the second step after observe-first `approval_check`).
    BindApproval {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
        approval_id: AutomationApprovalId,
    },
}

impl AutomationAdoptionWrite {
    #[must_use]
    pub const fn request_id(&self) -> &RequestId {
        match self {
            Self::RegisterApproval { request_id, .. }
            | Self::SetAdoptionPolicy { request_id, .. }
            | Self::BindApproval { request_id, .. } => request_id,
        }
    }

    #[must_use]
    pub const fn action(&self) -> AutomationAdoptionWriteAction {
        match self {
            Self::RegisterApproval { .. } => AutomationAdoptionWriteAction::RegisterApproval,
            Self::SetAdoptionPolicy { .. } => AutomationAdoptionWriteAction::SetAdoptionPolicy,
            Self::BindApproval { .. } => AutomationAdoptionWriteAction::BindApproval,
        }
    }
}

/// Typed response returned by `AutomationAdoptionWrite`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAdoptionWriteResponse {
    pub receipt: AutomationAdoptionWriteReceipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<AutomationAdoptionApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<AutomationAdoptionPolicyView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<AutomationSessionView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<AutomationApprovalComparison>,
}

/// Borrowed session or start-request parameters compared against a frozen approval.
#[derive(Debug, Clone, Copy)]
pub struct AutomationApprovalComparisonTarget<'a> {
    pub account_identity: &'a str,
    pub mode: AutomationSessionMode,
    pub policy_ref: &'a PolicyRevisionRef,
    pub warmup_bars: u32,
    pub market: &'a MarketId,
    pub decision_interval: CandleInterval,
    pub risk: &'a AutomationRiskPolicy,
    pub active_from: Option<UtcTimestamp>,
    pub active_until: Option<UtcTimestamp>,
}

/// Compute the canonical decision-stream warmup bar count for a frozen policy revision,
/// market, and decision interval. Shared by registration, start gating, and observe-first checks.
///
/// # Errors
/// Rejects invalid policy definitions or warmup counts exceeding `u32::MAX`.
pub fn frozen_policy_warmup_bars(
    policy: &FrozenPolicyRevision,
    market: &MarketId,
    decision_interval: CandleInterval,
) -> Result<u32, LabError> {
    let bars = policy
        .definition
        .decision_warmup_bars_for_market(market, decision_interval)?;
    u32::try_from(bars).map_err(|_| {
        LabError::InvalidConfig("policy warmup_bars exceeds supported u32 range".into())
    })
}

/// Single-authority deterministic comparison of a session or start request against a frozen
/// strategy adoption approval at `now`.
///
/// Every approved field is checked independently so changing even one single field produces
/// an exact named mismatch (`field`, `code`, `approved`, `requested`).
#[must_use]
#[expect(
    clippy::too_many_lines,
    reason = "one exhaustive field-by-field comparison table keeps all invariants in a single authority"
)]
pub fn compare_session_against_approval(
    approval: &AutomationAdoptionApproval,
    target: AutomationApprovalComparisonTarget<'_>,
    now: UtcTimestamp,
) -> AutomationApprovalComparison {
    let mut mismatches = Vec::new();
    let mut push = |field: &str, code: &str, approved: String, requested: String| {
        mismatches.push(AutomationApprovalMismatch {
            field: field.to_owned(),
            code: code.to_owned(),
            approved,
            requested,
        });
    };

    if target.account_identity != approval.account_identity {
        push(
            "account_identity",
            "APPROVAL_ACCOUNT_MISMATCH",
            approval.account_identity.clone(),
            target.account_identity.to_owned(),
        );
    }
    if target.mode != approval.mode {
        push(
            "mode",
            "APPROVAL_MODE_MISMATCH",
            format!("{:?}", approval.mode),
            format!("{:?}", target.mode),
        );
    }
    if target.policy_ref.policy_id != approval.policy_ref.policy_id {
        push(
            "policy_ref.policy_id",
            "APPROVAL_POLICY_ID_MISMATCH",
            approval.policy_ref.policy_id.to_string(),
            target.policy_ref.policy_id.to_string(),
        );
    }
    if target.policy_ref.revision_id != approval.policy_ref.revision_id {
        push(
            "policy_ref.revision_id",
            "APPROVAL_POLICY_REVISION_MISMATCH",
            approval.policy_ref.revision_id.to_string(),
            target.policy_ref.revision_id.to_string(),
        );
    }
    if target.policy_ref.definition_digest != approval.policy_ref.definition_digest {
        push(
            "policy_ref.definition_digest",
            "APPROVAL_POLICY_DIGEST_MISMATCH",
            approval.policy_ref.definition_digest.to_string(),
            target.policy_ref.definition_digest.to_string(),
        );
    }
    if target.warmup_bars != approval.warmup_bars {
        push(
            "warmup_bars",
            "APPROVAL_WARMUP_MISMATCH",
            approval.warmup_bars.to_string(),
            target.warmup_bars.to_string(),
        );
    }
    if target.market != &approval.market {
        push(
            "market",
            "APPROVAL_MARKET_MISMATCH",
            approval.market.code(),
            target.market.code(),
        );
    }
    if target.decision_interval != approval.decision_interval {
        push(
            "decision_interval",
            "APPROVAL_INTERVAL_MISMATCH",
            format!("{:?}", approval.decision_interval),
            format!("{:?}", target.decision_interval),
        );
    }
    if target.risk.hard_stop_loss_bps != approval.hard_stop_loss_bps {
        push(
            "hard_stop_loss_bps",
            "APPROVAL_HARD_STOP_LOSS_MISMATCH",
            format_opt_u32(approval.hard_stop_loss_bps),
            format_opt_u32(target.risk.hard_stop_loss_bps),
        );
    }
    if target.risk.reentry_cooldown_bars != approval.reentry_cooldown_bars {
        push(
            "reentry_cooldown_bars",
            "APPROVAL_REENTRY_COOLDOWN_MISMATCH",
            format_opt_u32(approval.reentry_cooldown_bars),
            format_opt_u32(target.risk.reentry_cooldown_bars),
        );
    }

    if let Some(approved_from) = approval.approved_active_from
        && target
            .active_from
            .is_none_or(|requested_from| requested_from < approved_from)
    {
        push(
            "active_from",
            "APPROVAL_ACTIVE_WINDOW_EXPANDED",
            approved_from.to_rfc3339(),
            format_opt_ts(target.active_from),
        );
    }
    if let Some(approved_until) = approval.approved_active_until
        && target
            .active_until
            .is_none_or(|requested_until| requested_until > approved_until)
    {
        push(
            "active_until",
            "APPROVAL_ACTIVE_WINDOW_EXPANDED",
            approved_until.to_rfc3339(),
            format_opt_ts(target.active_until),
        );
    }

    let not_yet_valid = now < approval.valid_from_utc;
    if not_yet_valid {
        push(
            "valid_from_utc",
            "APPROVAL_NOT_YET_VALID",
            approval.valid_from_utc.to_rfc3339(),
            now.to_rfc3339(),
        );
    }
    let expired = now >= approval.valid_until_utc;
    if expired {
        push(
            "valid_until_utc",
            "APPROVAL_EXPIRED",
            approval.valid_until_utc.to_rfc3339(),
            now.to_rfc3339(),
        );
    }

    let approved_risk = &approval.approved_risk;
    let req_risk = target.risk;
    if req_risk.max_order_notional_krw > approved_risk.max_order_notional_krw {
        push(
            "risk.max_order_notional_krw",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_risk.max_order_notional_krw.get().to_string(),
            req_risk.max_order_notional_krw.get().to_string(),
        );
    }
    if req_risk.max_daily_notional_krw > approved_risk.max_daily_notional_krw {
        push(
            "risk.max_daily_notional_krw",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_risk.max_daily_notional_krw.get().to_string(),
            req_risk.max_daily_notional_krw.get().to_string(),
        );
    }
    if req_risk.max_asset_exposure_krw > approved_risk.max_asset_exposure_krw {
        push(
            "risk.max_asset_exposure_krw",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_risk.max_asset_exposure_krw.get().to_string(),
            req_risk.max_asset_exposure_krw.get().to_string(),
        );
    }
    if req_risk.max_daily_loss_krw > approved_risk.max_daily_loss_krw {
        push(
            "risk.max_daily_loss_krw",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_risk.max_daily_loss_krw.get().to_string(),
            req_risk.max_daily_loss_krw.get().to_string(),
        );
    }
    if let Some(approved_activation) = approved_risk.activation_loss_limit_krw
        && req_risk
            .activation_loss_limit_krw
            .is_none_or(|requested_activation| requested_activation > approved_activation)
    {
        push(
            "risk.activation_loss_limit_krw",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_activation.get().to_string(),
            req_risk
                .activation_loss_limit_krw
                .map_or_else(|| "none".into(), |value| value.get().to_string()),
        );
    }
    if req_risk.max_open_orders > approved_risk.max_open_orders {
        push(
            "risk.max_open_orders",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_risk.max_open_orders.to_string(),
            req_risk.max_open_orders.to_string(),
        );
    }
    if req_risk.max_orders_per_interval > approved_risk.max_orders_per_interval {
        push(
            "risk.max_orders_per_interval",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_risk.max_orders_per_interval.to_string(),
            req_risk.max_orders_per_interval.to_string(),
        );
    }
    if req_risk.max_balance_age_seconds > approved_risk.max_balance_age_seconds {
        push(
            "risk.max_balance_age_seconds",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_risk.max_balance_age_seconds.to_string(),
            req_risk.max_balance_age_seconds.to_string(),
        );
    }
    if req_risk.max_feed_age_seconds > approved_risk.max_feed_age_seconds {
        push(
            "risk.max_feed_age_seconds",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_risk.max_feed_age_seconds.to_string(),
            req_risk.max_feed_age_seconds.to_string(),
        );
    }
    if let Some(approved_spread_bps) = approved_risk.max_spread_bps
        && req_risk
            .max_spread_bps
            .is_none_or(|requested| requested > approved_spread_bps)
    {
        push(
            "risk.max_spread_bps",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_spread_bps.to_string(),
            format_opt_u32(req_risk.max_spread_bps),
        );
    }
    if let Some(approved_slippage_bps) = approved_risk.max_estimated_slippage_bps
        && req_risk
            .max_estimated_slippage_bps
            .is_none_or(|requested| requested > approved_slippage_bps)
    {
        push(
            "risk.max_estimated_slippage_bps",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_slippage_bps.to_string(),
            format_opt_u32(req_risk.max_estimated_slippage_bps),
        );
    }
    if let Some(approved_orderbook_age) = approved_risk.max_orderbook_age_seconds
        && req_risk
            .max_orderbook_age_seconds
            .is_none_or(|requested| requested > approved_orderbook_age)
    {
        push(
            "risk.max_orderbook_age_seconds",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            approved_orderbook_age.to_string(),
            format_opt_u32(req_risk.max_orderbook_age_seconds),
        );
    }
    if approved_risk.block_warning_market_entries && !req_risk.block_warning_market_entries {
        push(
            "risk.block_warning_market_entries",
            "APPROVAL_RISK_LIMIT_EXPANDED",
            "true".into(),
            "false".into(),
        );
    }

    AutomationApprovalComparison {
        approval_id: approval.approval_id.clone(),
        approval_digest: approval.approval_digest.clone(),
        checked_at_utc: now,
        matched: mismatches.is_empty(),
        expired,
        not_yet_valid,
        mismatches,
    }
}

fn format_opt_u32(value: Option<u32>) -> String {
    value.map_or_else(|| "none".into(), |item| item.to_string())
}

fn format_opt_ts(value: Option<UtcTimestamp>) -> String {
    value.map_or_else(|| "unbounded".into(), UtcTimestamp::to_rfc3339)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PolicyId, PolicyRevisionId};

    fn at(rfc3339: &str) -> UtcTimestamp {
        UtcTimestamp::parse_rfc3339(rfc3339).expect("valid timestamp")
    }

    fn krw(amount: i64) -> QuoteAmount {
        QuoteAmount::new(Decimal::from(amount)).expect("valid quote amount")
    }

    fn base_risk() -> AutomationRiskPolicy {
        AutomationRiskPolicy {
            max_order_notional_krw: krw(100_000),
            max_daily_notional_krw: krw(500_000),
            max_asset_exposure_krw: krw(300_000),
            max_daily_loss_krw: krw(30_000),
            activation_loss_limit_krw: Some(krw(25_000)),
            hard_stop_loss_bps: Some(300),
            reentry_cooldown_bars: Some(4),
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 30,
            max_feed_age_seconds: 120,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        }
    }

    fn sample_input() -> AutomationAdoptionApprovalInput {
        AutomationAdoptionApprovalInput {
            approval_id: AutomationApprovalId::new("approval-live-btc-v1").expect("id"),
            account_identity: format!("live:upbit:{}", ContentHash::of_bytes(b"acct-a")),
            mode: AutomationSessionMode::Live,
            policy_ref: PolicyRevisionRef {
                policy_id: PolicyId::new("policy-alpha").expect("policy id"),
                revision_id: PolicyRevisionId::new("rev-1").expect("rev id"),
                definition_digest: ContentHash::of_bytes(b"policy-def-v1"),
            },
            dataset_id: DatasetId::new("dataset-btc-h1").expect("dataset id"),
            dataset_semantic_digest: ContentHash::of_bytes(b"dataset-semantic"),
            market: MarketId::parse_upbit("KRW-BTC").expect("market"),
            decision_interval: CandleInterval::H1,
            cost_assumptions_digest: ContentHash::of_bytes(b"costs-5bps-2bps"),
            fee_bps: 5,
            slippage_bps: 2,
            approved_capital_krw: krw(1_000_000),
            warmup_bars: 20,
            approved_active_from: Some(at("2026-12-13T00:00:00Z")),
            approved_active_until: Some(at("2026-12-20T00:00:00Z")),
            hard_stop_loss_bps: Some(300),
            reentry_cooldown_bars: Some(4),
            approved_risk: base_risk(),
            acceptance_criteria_digest: ContentHash::of_bytes(b"pre-registered-criteria"),
            criteria_frozen_at_utc: at("2026-12-01T00:00:00Z"),
            evaluation_completed_at_utc: at("2026-12-10T00:00:00Z"),
            in_sample_run_id: RunId::new("run-is-1").expect("is run"),
            out_of_sample_run_id: Some(RunId::new("run-oos-1").expect("oos run")),
            research_suite_id: Some("suite-wf-1".into()),
            paper_session_id: Some(PaperSessionId::new("paper-session-1").expect("paper")),
            valid_from_utc: at("2026-12-13T00:00:00Z"),
            valid_until_utc: at("2026-12-27T00:00:00Z"),
            review_note: Some("approved by risk review".into()),
        }
    }

    #[test]
    fn rejects_post_result_acceptance_criteria_and_inverted_validity() {
        let mut post_result = sample_input();
        post_result.criteria_frozen_at_utc = at("2026-12-10T00:00:01Z");
        let err = post_result
            .validate()
            .expect_err("post-result criteria must be rejected");
        assert!(err.to_string().contains("ACCEPTANCE_CRITERIA_POST_RESULT"));

        let mut inverted = sample_input();
        inverted.valid_until_utc = inverted.valid_from_utc;
        let err = inverted
            .validate()
            .expect_err("empty validity interval must be rejected");
        assert!(err.to_string().contains("APPROVAL_VALIDITY_RANGE_INVALID"));
    }

    #[test]
    fn canonical_digest_is_deterministic_and_sensitive_to_every_field() -> Result<(), LabError> {
        let input = sample_input();
        let digest = input.canonical_digest()?;
        assert_eq!(digest, input.canonical_digest()?);

        let mut altered = input;
        altered.slippage_bps += 1;
        assert_ne!(digest, altered.canonical_digest()?);
        Ok(())
    }

    #[test]
    fn tightening_risk_passes_while_loosening_any_single_limit_fails() -> Result<(), LabError> {
        let input = sample_input();
        let digest = input.canonical_digest()?;
        let approval = AutomationAdoptionApproval {
            approval_id: input.approval_id,
            approval_digest: digest,
            request_id: RequestId::new("req-reg-1")?,
            registered_at_utc: at("2026-12-12T12:00:00Z"),
            account_identity: input.account_identity,
            mode: input.mode,
            policy_ref: input.policy_ref,
            dataset_id: input.dataset_id,
            dataset_semantic_digest: input.dataset_semantic_digest,
            market: input.market,
            decision_interval: input.decision_interval,
            cost_assumptions_digest: input.cost_assumptions_digest,
            fee_bps: input.fee_bps,
            slippage_bps: input.slippage_bps,
            approved_capital_krw: input.approved_capital_krw,
            warmup_bars: input.warmup_bars,
            approved_active_from: input.approved_active_from,
            approved_active_until: input.approved_active_until,
            hard_stop_loss_bps: input.hard_stop_loss_bps,
            reentry_cooldown_bars: input.reentry_cooldown_bars,
            approved_risk: input.approved_risk,
            acceptance_criteria_digest: input.acceptance_criteria_digest,
            criteria_frozen_at_utc: input.criteria_frozen_at_utc,
            evaluation_completed_at_utc: input.evaluation_completed_at_utc,
            in_sample_run_id: input.in_sample_run_id,
            out_of_sample_run_id: input.out_of_sample_run_id,
            research_suite_id: input.research_suite_id,
            paper_session_id: input.paper_session_id,
            valid_from_utc: input.valid_from_utc,
            valid_until_utc: input.valid_until_utc,
            local_policy_verified: true,
            local_evidence: AutomationApprovalLocalEvidenceVerification {
                policy_revision: AutomationApprovalEvidenceStatus::VerifiedLocal,
                dataset: AutomationApprovalEvidenceStatus::ExternalReference,
                in_sample_run: AutomationApprovalEvidenceStatus::ExternalReference,
                out_of_sample_run: AutomationApprovalEvidenceStatus::ExternalReference,
                research_suite: AutomationApprovalEvidenceStatus::ExternalReference,
                paper_session: AutomationApprovalEvidenceStatus::ExternalReference,
            },
            review_note: input.review_note,
        };
        approval.verify_integrity()?;

        let mut tighter = base_risk();
        tighter.max_order_notional_krw = krw(50_000);
        tighter.activation_loss_limit_krw = Some(krw(20_000));
        let ok_cmp = compare_session_against_approval(
            &approval,
            AutomationApprovalComparisonTarget {
                account_identity: &approval.account_identity,
                mode: approval.mode,
                policy_ref: &approval.policy_ref,
                warmup_bars: approval.warmup_bars,
                market: &approval.market,
                decision_interval: approval.decision_interval,
                risk: &tighter,
                active_from: Some(at("2026-12-14T00:00:00Z")),
                active_until: Some(at("2026-12-19T00:00:00Z")),
            },
            at("2026-12-15T00:00:00Z"),
        );
        assert!(ok_cmp.matched, "{ok_cmp:?}");

        // Removing activation_loss_limit_krw loosens risk and must fail.
        let mut loosened = base_risk();
        loosened.activation_loss_limit_krw = None;
        let bad_cmp = compare_session_against_approval(
            &approval,
            AutomationApprovalComparisonTarget {
                account_identity: &approval.account_identity,
                mode: approval.mode,
                policy_ref: &approval.policy_ref,
                warmup_bars: approval.warmup_bars,
                market: &approval.market,
                decision_interval: approval.decision_interval,
                risk: &loosened,
                active_from: approval.approved_active_from,
                active_until: approval.approved_active_until,
            },
            at("2026-12-15T00:00:00Z"),
        );
        assert!(!bad_cmp.matched);
        assert_eq!(bad_cmp.mismatches.len(), 1);
        assert_eq!(
            bad_cmp.mismatches[0].field,
            "risk.activation_loss_limit_krw"
        );
        Ok(())
    }

    #[test]
    fn start_without_approval_id_preserves_legacy_wire_bytes_and_deserializes()
    -> Result<(), LabError> {
        let legacy_json = serde_json::json!({
            "action": "start",
            "request_id": "legacy-req-1",
            "policy_ref": {
                "policy_id": "policy-alpha",
                "revision_id": "rev-1",
                "definition_digest": ContentHash::of_bytes(b"def"),
            },
            "market": "KRW-BTC",
            "decision_interval": "h1",
            "mode": "LIVE",
            "risk": {
                "max_order_notional_krw": "100000",
                "max_daily_notional_krw": "500000",
                "max_asset_exposure_krw": "300000",
                "max_daily_loss_krw": "30000",
                "max_open_orders": 2,
                "max_orders_per_interval": 1,
                "max_balance_age_seconds": 30,
                "max_feed_age_seconds": 120,
            }
        });
        let parsed: crate::AutomationSessionWrite = serde_json::from_value(legacy_json.clone())?;
        let reencoded = serde_json::to_value(&parsed)?;
        assert!(
            reencoded.get("approval_id").is_none(),
            "approval_id: None must be omitted to keep legacy request_digest byte-identical"
        );
        assert_eq!(reencoded, legacy_json);
        Ok(())
    }

    fn approval_from_input(
        input: AutomationAdoptionApprovalInput,
    ) -> Result<AutomationAdoptionApproval, LabError> {
        let digest = input.canonical_digest()?;
        let approval = AutomationAdoptionApproval {
            approval_id: input.approval_id,
            approval_digest: digest,
            request_id: RequestId::new("req-reg-orderbook-guard")?,
            registered_at_utc: at("2026-12-12T00:00:00Z"),
            account_identity: input.account_identity,
            mode: input.mode,
            policy_ref: input.policy_ref,
            dataset_id: input.dataset_id,
            dataset_semantic_digest: input.dataset_semantic_digest,
            market: input.market,
            decision_interval: input.decision_interval,
            cost_assumptions_digest: input.cost_assumptions_digest,
            fee_bps: input.fee_bps,
            slippage_bps: input.slippage_bps,
            approved_capital_krw: input.approved_capital_krw,
            warmup_bars: input.warmup_bars,
            approved_active_from: input.approved_active_from,
            approved_active_until: input.approved_active_until,
            hard_stop_loss_bps: input.hard_stop_loss_bps,
            reentry_cooldown_bars: input.reentry_cooldown_bars,
            approved_risk: input.approved_risk,
            acceptance_criteria_digest: input.acceptance_criteria_digest,
            criteria_frozen_at_utc: input.criteria_frozen_at_utc,
            evaluation_completed_at_utc: input.evaluation_completed_at_utc,
            in_sample_run_id: input.in_sample_run_id,
            out_of_sample_run_id: input.out_of_sample_run_id,
            research_suite_id: input.research_suite_id,
            paper_session_id: input.paper_session_id,
            valid_from_utc: input.valid_from_utc,
            valid_until_utc: input.valid_until_utc,
            local_policy_verified: true,
            local_evidence: AutomationApprovalLocalEvidenceVerification {
                policy_revision: AutomationApprovalEvidenceStatus::VerifiedLocal,
                dataset: AutomationApprovalEvidenceStatus::ExternalReference,
                in_sample_run: AutomationApprovalEvidenceStatus::ExternalReference,
                out_of_sample_run: AutomationApprovalEvidenceStatus::ExternalReference,
                research_suite: AutomationApprovalEvidenceStatus::ExternalReference,
                paper_session: AutomationApprovalEvidenceStatus::ExternalReference,
            },
            review_note: input.review_note,
        };
        approval.verify_integrity()?;
        Ok(approval)
    }

    #[test]
    fn orderbook_guard_approval_ceilings_reject_removal_or_expansion() -> Result<(), LabError> {
        let mut input = sample_input();
        input.approved_risk.max_spread_bps = Some(20);
        input.approved_risk.max_estimated_slippage_bps = Some(15);
        input.approved_risk.max_orderbook_age_seconds = Some(10);
        input.approved_risk.block_warning_market_entries = true;
        let approval = approval_from_input(input)?;

        // Tighter or equal orderbook limits match.
        let mut tighter = base_risk();
        tighter.max_spread_bps = Some(10);
        tighter.max_estimated_slippage_bps = Some(15);
        tighter.max_orderbook_age_seconds = Some(5);
        tighter.block_warning_market_entries = true;
        let ok = compare_session_against_approval(
            &approval,
            AutomationApprovalComparisonTarget {
                account_identity: &approval.account_identity,
                mode: approval.mode,
                policy_ref: &approval.policy_ref,
                warmup_bars: approval.warmup_bars,
                market: &approval.market,
                decision_interval: approval.decision_interval,
                risk: &tighter,
                active_from: approval.approved_active_from,
                active_until: approval.approved_active_until,
            },
            at("2026-12-15T00:00:00Z"),
        );
        assert!(ok.matched, "{ok:?}");

        // Removing or loosening any of the 3 bounds produces its exact mismatch field.
        let mut loosened = base_risk();
        loosened.max_spread_bps = None;
        loosened.max_estimated_slippage_bps = Some(16);
        loosened.max_orderbook_age_seconds = None;
        loosened.block_warning_market_entries = false;
        let bad = compare_session_against_approval(
            &approval,
            AutomationApprovalComparisonTarget {
                account_identity: &approval.account_identity,
                mode: approval.mode,
                policy_ref: &approval.policy_ref,
                warmup_bars: approval.warmup_bars,
                market: &approval.market,
                decision_interval: approval.decision_interval,
                risk: &loosened,
                active_from: approval.approved_active_from,
                active_until: approval.approved_active_until,
            },
            at("2026-12-15T00:00:00Z"),
        );
        assert!(!bad.matched);
        let fields: Vec<&str> = bad.mismatches.iter().map(|m| m.field.as_str()).collect();
        assert_eq!(
            fields,
            vec![
                "risk.max_spread_bps",
                "risk.max_estimated_slippage_bps",
                "risk.max_orderbook_age_seconds",
                "risk.block_warning_market_entries",
            ]
        );
        Ok(())
    }
}
