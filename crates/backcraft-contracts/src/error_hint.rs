//! Structured, agent-actionable recovery hints derived from [`LabError`].

use super::{LabError, LimitItem, LimitReport};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Every saved-review compute permit is held; the same request may succeed shortly.
pub const SAVED_REVIEW_CAPACITY_FULL_MESSAGE: &str = "saved review compute capacity is full";
/// A non-desktop caller without a local trading token asked for a private tool.
pub const TRADING_ACCESS_DENIED_MESSAGE: &str = "private Upbit account, order and control tools require the native desktop capability or a local trading bearer token";
/// A non-desktop caller asked for a private exchange read that only the desktop serves.
pub const PRIVATE_EXCHANGE_DESKTOP_ONLY_MESSAGE: &str =
    "private Upbit account, order and control tools require the native desktop capability";

/// Machine-readable error remediation payload for CLI, MCP, and agent callers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionableErrorHint {
    /// Stable domain error code matching [`LabError`] taxonomy.
    pub error_code: String,
    /// Whether retrying without mutating request parameters may succeed after backoff.
    pub retryable: bool,
    /// Best-effort offending request field or resource axis when identifiable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offending_field: Option<String>,
    /// Requested value or size that violated a constraint, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<String>,
    /// Allowed ceiling or valid shape for the violated constraint, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed: Option<String>,
    /// Concrete minimal remediation step an operator or agent can execute next.
    pub minimal_fix_hint: String,
    /// Stable cause of a refused command, when the refusal is one of the
    /// classified causes. Absent means the cause is not classified, not that
    /// there was none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<RefusalReasonCode>,
}

/// Stable machine-readable cause of a refused command. A classified refusal's
/// message starts with the code (`"CODE: detail"`, or just `"CODE"`), so the
/// message text and `reason_code` cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RefusalReasonCode {
    /// `confirmation` is not the literal the command requires.
    ConfirmationRequired,
    /// The named automation session does not exist.
    UnknownSession,
    /// The command applies only to LIVE sessions.
    NotLiveSession,
    /// LIVE trading is not enabled on this server.
    LiveTradingDisabled,
    /// The selected venue adapter does not serve the session's mode.
    VenueModeMismatch,
    /// The account adapter is not the account the session is scoped to.
    AccountIdentityMismatch,
    /// `expected_sequence` is not the session's current sequence; re-read it.
    SessionSequenceConflict,
    /// The trading emergency latch is set.
    EmergencyLatched,
    /// The session's state does not accept the command.
    SessionStateNotAcknowledgeable,
    /// The account has open, unresolved or reserved orders.
    OpenOrReservedOrders,
    /// The account has no LIVE activation reference.
    LiveActivationReferenceMissing,
    /// The account's LIVE activation reference is not VERIFIED yet.
    LiveActivationReferenceMarksPending,
    /// A currency other than KRW differs from the ledger and the request
    /// names no asset difference.
    NonKrwCurrencyDiffers,
    /// The fresh account read reconciles; there is no flow to acknowledge.
    NoKrwDifference,
    /// A named difference (`expected_delta_krw` or `expected_asset_deltas`)
    /// differs from the fresh read's difference.
    AccountFlowDeltaMismatch,
    /// A session on the account changed while the command was applied.
    SessionChanged,
    /// The exchange holds less of an asset than the sessions' ledger
    /// positions in it; stop the named sessions' positions first.
    NonKrwPositionShortfall,
    /// No fresh finalized mark values an acknowledged asset.
    AssetMarkUnavailable,
    /// The emergency latch is not set; there is nothing to clear.
    EmergencyNotLatched,
    /// `expected_sequence` is not the trading control's current sequence.
    TradingControlSequenceConflict,
    /// A position release needs a STOPPED session.
    SessionNotStopped,
    /// The session holds no position to release.
    NoPositionToRelease,
    /// `expected_quantity` is not the session's remaining position.
    PositionReleaseQuantityMismatch,
    /// Another session on the market already sold coins this session's
    /// fills bought, so the account's books no longer hold that much.
    ReleaseExceedsAccountPosition,
    /// A LIVE approval's locally stored backtest evidence is older than the
    /// freshness limit; re-run the evidence and register again.
    ApprovalEvidenceStale,
    /// The request exceeds the non-desktop autonomous money boundary and
    /// requires confirmation in the native desktop app.
    DesktopApprovalRequired,
    /// The durable trading-control grant is not active (stopped, admission
    /// blocked, or emergency latched).
    LiveGrantInactive,
    /// No account capital ceiling has been configured for the account and mode.
    AccountCapitalCapNotConfigured,
    /// LIVE session start requires a registered strategy adoption approval
    /// under `ENFORCE_LIVE_APPROVAL`.
    ApprovalRequiredByPolicy,
    /// Account balance snapshot or finalized candle feed is not fresh.
    BalanceOrFeedNotFresh,
}

impl RefusalReasonCode {
    const ALL: [Self; 30] = [
        Self::ConfirmationRequired,
        Self::UnknownSession,
        Self::NotLiveSession,
        Self::LiveTradingDisabled,
        Self::VenueModeMismatch,
        Self::AccountIdentityMismatch,
        Self::SessionSequenceConflict,
        Self::EmergencyLatched,
        Self::SessionStateNotAcknowledgeable,
        Self::OpenOrReservedOrders,
        Self::LiveActivationReferenceMissing,
        Self::LiveActivationReferenceMarksPending,
        Self::NonKrwCurrencyDiffers,
        Self::NoKrwDifference,
        Self::AccountFlowDeltaMismatch,
        Self::SessionChanged,
        Self::NonKrwPositionShortfall,
        Self::AssetMarkUnavailable,
        Self::EmergencyNotLatched,
        Self::TradingControlSequenceConflict,
        Self::SessionNotStopped,
        Self::NoPositionToRelease,
        Self::PositionReleaseQuantityMismatch,
        Self::ReleaseExceedsAccountPosition,
        Self::ApprovalEvidenceStale,
        Self::DesktopApprovalRequired,
        Self::LiveGrantInactive,
        Self::AccountCapitalCapNotConfigured,
        Self::ApprovalRequiredByPolicy,
        Self::BalanceOrFeedNotFresh,
    ];

    /// The code as it leads a refusal message.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConfirmationRequired => "CONFIRMATION_REQUIRED",
            Self::UnknownSession => "UNKNOWN_SESSION",
            Self::NotLiveSession => "NOT_LIVE_SESSION",
            Self::LiveTradingDisabled => "LIVE_TRADING_DISABLED",
            Self::VenueModeMismatch => "VENUE_MODE_MISMATCH",
            Self::AccountIdentityMismatch => "ACCOUNT_IDENTITY_MISMATCH",
            Self::SessionSequenceConflict => "SESSION_SEQUENCE_CONFLICT",
            Self::EmergencyLatched => "EMERGENCY_LATCHED",
            Self::SessionStateNotAcknowledgeable => "SESSION_STATE_NOT_ACKNOWLEDGEABLE",
            Self::OpenOrReservedOrders => "OPEN_OR_RESERVED_ORDERS",
            Self::LiveActivationReferenceMissing => "LIVE_ACTIVATION_REFERENCE_MISSING",
            Self::LiveActivationReferenceMarksPending => "LIVE_ACTIVATION_REFERENCE_MARKS_PENDING",
            Self::NonKrwCurrencyDiffers => "NON_KRW_CURRENCY_DIFFERS",
            Self::NoKrwDifference => "NO_KRW_DIFFERENCE",
            Self::AccountFlowDeltaMismatch => "ACCOUNT_FLOW_DELTA_MISMATCH",
            Self::SessionChanged => "SESSION_CHANGED",
            Self::NonKrwPositionShortfall => "NON_KRW_POSITION_SHORTFALL",
            Self::AssetMarkUnavailable => "ASSET_MARK_UNAVAILABLE",
            Self::EmergencyNotLatched => "EMERGENCY_NOT_LATCHED",
            Self::TradingControlSequenceConflict => "TRADING_CONTROL_SEQUENCE_CONFLICT",
            Self::SessionNotStopped => "SESSION_NOT_STOPPED",
            Self::NoPositionToRelease => "NO_POSITION_TO_RELEASE",
            Self::PositionReleaseQuantityMismatch => "POSITION_RELEASE_QUANTITY_MISMATCH",
            Self::ReleaseExceedsAccountPosition => "RELEASE_EXCEEDS_ACCOUNT_POSITION",
            Self::ApprovalEvidenceStale => "APPROVAL_EVIDENCE_STALE",
            Self::DesktopApprovalRequired => "DESKTOP_APPROVAL_REQUIRED",
            Self::LiveGrantInactive => "LIVE_GRANT_INACTIVE",
            Self::AccountCapitalCapNotConfigured => "ACCOUNT_CAPITAL_CAP_NOT_CONFIGURED",
            Self::ApprovalRequiredByPolicy => "APPROVAL_REQUIRED_BY_POLICY",
            Self::BalanceOrFeedNotFresh => "BALANCE_OR_FEED_NOT_FRESH",
        }
    }

    /// An `INVALID_CONFIG` refusal for this cause: `"CODE: detail"`.
    #[must_use]
    pub fn invalid_config(self, detail: impl std::fmt::Display) -> LabError {
        self.refusal(RefusalCategory::InvalidConfig, detail)
    }

    /// A `BLOCKED_EVIDENCE` refusal for this cause: `"CODE: detail"`.
    #[must_use]
    pub fn blocked(self, detail: impl std::fmt::Display) -> LabError {
        self.refusal(RefusalCategory::BlockedEvidence, detail)
    }

    /// A `CONFLICT` refusal for this cause: `"CODE: detail"`.
    #[must_use]
    pub fn conflict(self, detail: impl std::fmt::Display) -> LabError {
        self.refusal(RefusalCategory::Conflict, detail)
    }

    /// A `BLOCKED_EVIDENCE` refusal whose whole message is the code.
    #[must_use]
    pub fn blocked_bare(self) -> LabError {
        LabError::Refused(Box::new(Refusal {
            category: RefusalCategory::BlockedEvidence,
            code: self,
            message: self.as_str().to_owned(),
        }))
    }

    fn refusal(self, category: RefusalCategory, detail: impl std::fmt::Display) -> LabError {
        LabError::Refused(Box::new(Refusal {
            category,
            code: self,
            message: format!("{}: {detail}", self.as_str()),
        }))
    }

    fn from_token(token: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.as_str() == token)
    }
}

/// The plain [`LabError`] category a classified refusal is reported under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalCategory {
    /// Reported as `INVALID_CONFIG`.
    InvalidConfig,
    /// Reported as `BLOCKED_EVIDENCE`.
    BlockedEvidence,
    /// Reported as `CONFLICT`.
    Conflict,
}

impl RefusalCategory {
    /// The category label, as the plain variant displays it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::InvalidConfig => "INVALID_CONFIG",
            Self::BlockedEvidence => "BLOCKED_EVIDENCE",
            Self::Conflict => "CONFLICT",
        }
    }
}

/// A refused command whose classified cause travels as a field from the
/// refusal site to the hint. It displays exactly as the plain variant of its
/// category with the same message, so logged and stored text is unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    category: RefusalCategory,
    code: RefusalReasonCode,
    message: String,
}

impl Refusal {
    /// The category the refusal is reported under.
    #[must_use]
    pub const fn category(&self) -> RefusalCategory {
        self.category
    }

    /// The classified cause.
    #[must_use]
    pub const fn code(&self) -> RefusalReasonCode {
        self.code
    }

    /// The same refusal as the plain variant of its category, without a code.
    #[must_use]
    pub fn as_category_error(&self) -> LabError {
        let message = self.message.clone();
        match self.category {
            RefusalCategory::InvalidConfig => LabError::InvalidConfig(message),
            RefusalCategory::BlockedEvidence => LabError::BlockedEvidence(message),
            RefusalCategory::Conflict => LabError::Conflict(message),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.category.label(), self.message)
    }
}

impl LabError {
    /// The classified refusal this error is, if any.
    #[must_use]
    pub fn refusal(&self) -> Option<&Refusal> {
        match self {
            Self::Refused(refusal) => Some(refusal),
            _ => None,
        }
    }

    /// A rejection read back from its durable record, replayed as a conflict
    /// with the text unchanged. The record is the display text of the
    /// original error; when that was a refusal (`"CATEGORY: CODE[: detail]"`)
    /// its category label and code token are read back exactly so the replay
    /// keeps the code. Any other text replays as a plain conflict.
    #[must_use]
    pub fn replayed_rejection(stored: String) -> Self {
        let code = stored.split_once(": ").and_then(|(label, rest)| {
            let category_label = [
                RefusalCategory::InvalidConfig,
                RefusalCategory::BlockedEvidence,
                RefusalCategory::Conflict,
            ]
            .into_iter()
            .any(|category| category.label() == label);
            let token = rest.split_once(": ").map_or(rest, |(token, _)| token);
            category_label
                .then(|| RefusalReasonCode::from_token(token))
                .flatten()
        });
        match code {
            Some(code) => Self::Refused(Box::new(Refusal {
                category: RefusalCategory::Conflict,
                code,
                message: stored,
            })),
            None => Self::Conflict(stored),
        }
    }
}

impl LabError {
    /// Convert this error into a structured, agent-actionable recovery hint.
    #[must_use]
    pub fn actionable_hint(&self) -> ActionableErrorHint {
        actionable_error_hint(self)
    }
}

/// The prefix of `LabError::Conflict` messages for a re-plan whose inputs match a
/// stored plan the current planner would resolve differently; the hint keys on it.
const STORED_PLAN_SUPERSEDED_PREFIX: &str = "stored plan was produced by an earlier planner: ";

/// Marks the start of the current planner's verdict in a
/// [`LabError::stored_plan_superseded`] message.
const CURRENT_VERDICT_MARKER: &str = "; current verdict: ";

/// How the current planner's plan differs from the stored plan of the same
/// inputs, as far as the caller can act on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredPlanChange {
    /// Some model the stored plan admits is now blocked, or carries a new
    /// blocking reason: a run of the stored plan fails with that reason.
    Stricter,
    /// No model is stricter, but some model the stored plan blocks is now
    /// admitted or less blocked; the stored plan keeps its verdict.
    Looser,
    /// Every model's verdict and blocking reasons are unchanged; only
    /// non-blocking details (warnings, estimates) differ.
    DetailsOnly,
    /// The stored plan cannot be compared model by model.
    Incomparable,
}

impl StoredPlanChange {
    /// What the difference means for the stored plan, and what to do.
    fn consequence_and_remedy(self) -> (&'static str, &'static str) {
        match self {
            Self::Stricter => (
                "the current planner blocks a model the stored plan admits, so a run of the \
                 stored plan fails with the current reason",
                "change range or dataset_ids to plan again",
            ),
            Self::Looser => (
                "the current planner blocks less than the stored plan, which keeps its own \
                 stricter verdict",
                "change range or dataset_ids to get a plan with the current verdict",
            ),
            Self::DetailsOnly => (
                "every model's verdict is unchanged and only non-blocking details (warnings or \
                 estimates) differ, so the stored plan runs as stored",
                "run the stored plan by plan_id",
            ),
            Self::Incomparable => (
                "the stored plan cannot be compared model by model with the current one",
                "run the stored plan by plan_id, or change range or dataset_ids to plan again",
            ),
        }
    }
}

impl LabError {
    /// A re-plan of inputs whose stored plan `plan_id` an earlier planner
    /// resolved differently. Plan identity comes from the inputs alone, so the
    /// stored plan stays as it is; the message and hint say how it differs
    /// (`change`), carry the current planner's `current_verdict` and say
    /// what the caller can do.
    #[must_use]
    pub fn stored_plan_superseded(
        plan_id: &str,
        change: StoredPlanChange,
        current_verdict: &str,
    ) -> Self {
        let (consequence, remedy) = change.consequence_and_remedy();
        Self::Conflict(format!(
            "{STORED_PLAN_SUPERSEDED_PREFIX}plan {plan_id}: {consequence}; {remedy}\
             {CURRENT_VERDICT_MARKER}{current_verdict}"
        ))
    }
}

/// The plan id, consequence, remedy and current verdict of a
/// [`LabError::stored_plan_superseded`] message.
fn stored_plan_superseded_parts(message: &str) -> Option<(&str, &str, &str, &str)> {
    let rest = message.strip_prefix(STORED_PLAN_SUPERSEDED_PREFIX)?;
    let (plan_id, rest) = rest.strip_prefix("plan ")?.split_once(": ")?;
    let (explanation, verdict) = rest.split_once(CURRENT_VERDICT_MARKER)?;
    let (consequence, remedy) = explanation.split_once("; ")?;
    Some((plan_id, consequence, remedy, verdict))
}

/// The prefix of `LabError::InsufficientWarmup` messages for a candidate the saved PAPER
/// session's pre-start history cannot warm; the actionable hint keys on it.
pub(crate) const CANDIDATE_WARMUP_PREFIX: &str = "candidate policy ";

impl LabError {
    /// A shadow candidate that a session running it could not have warmed by its start.
    #[must_use]
    pub fn paper_shadow_candidate_warmup(detail: &str) -> Self {
        Self::InsufficientWarmup(format!("{CANDIDATE_WARMUP_PREFIX}{detail}"))
    }

    /// Whether this is [`Self::paper_shadow_candidate_warmup`].
    pub(crate) fn is_paper_shadow_candidate_warmup(&self) -> bool {
        matches!(self, Self::InsufficientWarmup(message) if message.starts_with(CANDIDATE_WARMUP_PREFIX))
    }
}

/// The prefix of `LabError::InvalidConfig` messages for a request list whose
/// length is outside its bounds; the actionable hint keys on it.
const CARDINALITY_LIMIT_PREFIX: &str = "cardinality limit exceeded: ";

/// A request list `field` holding `count` entries outside `1..=max`. The text
/// names the field, the count and the bound; the hint carries them as
/// `offending_field`, `requested` and `allowed`.
pub(crate) fn cardinality_limit_error(field: &str, count: usize, max: usize) -> LabError {
    LabError::InvalidConfig(format!(
        "{CARDINALITY_LIMIT_PREFIX}{field} has {count} entries, allowed 1..={max}"
    ))
}

/// The field, count and bound of a [`cardinality_limit_error`] message.
fn cardinality_limit_parts(message: &str) -> Option<(&str, &str, &str)> {
    let (field, rest) = message
        .strip_prefix(CARDINALITY_LIMIT_PREFIX)?
        .split_once(" has ")?;
    let (count, allowed) = rest.split_once(" entries, allowed ")?;
    Some((field, count, allowed))
}

struct HintTemplate {
    error_code: &'static str,
    retryable: bool,
    offending_field: Option<&'static str>,
    guidance: &'static str,
}

impl HintTemplate {
    fn instantiate(self, detail: &str) -> ActionableErrorHint {
        ActionableErrorHint {
            error_code: self.error_code.to_owned(),
            retryable: self.retryable,
            offending_field: self.offending_field.map(str::to_owned),
            requested: None,
            allowed: None,
            minimal_fix_hint: format!("{} ({detail}).", self.guidance),
            reason_code: None,
        }
    }
}

const HINT_INSUFFICIENT_WARMUP: HintTemplate = HintTemplate {
    error_code: "INSUFFICIENT_WARMUP",
    retryable: false,
    offending_field: Some("range"),
    guidance: "Collect earlier completed candles via `collect_data` before the evaluation start or shorten indicator windows",
};
/// Paper shadow replay: the session's saved pre-start history cannot warm the candidate.
const HINT_SHADOW_CANDIDATE_WARMUP: HintTemplate = HintTemplate {
    error_code: "INSUFFICIENT_WARMUP",
    retryable: false,
    offending_field: Some("candidate_policy_ref"),
    guidance: "Compare a candidate whose warm-up fits the session's saved pre-start history, or run it in its own paper session",
};
const HINT_DATA_GAP: HintTemplate = HintTemplate {
    error_code: "DATA_GAP",
    retryable: false,
    offending_field: Some("dataset_ids"),
    guidance: "Inspect dataset continuity with `dataset_query(get)`, backfill missing candles via `collect_data`, or narrow `range` to contiguous completed bars",
};
const HINT_INPUT_HASH_MISMATCH: HintTemplate = HintTemplate {
    error_code: "INPUT_HASH_MISMATCH",
    retryable: false,
    offending_field: Some("input_digest"),
    guidance: "Re-read the canonical digest via `dataset_query` or `policy_query(get)` and resubmit referencing the exact immutable digest",
};
const HINT_NETWORK_UNAVAILABLE: HintTemplate = HintTemplate {
    error_code: "NETWORK_UNAVAILABLE",
    retryable: true,
    offending_field: None,
    guidance: "Upstream network is unreachable; retry after exponential backoff, reusing the same idempotent `request_id` if no durable outcome was recorded",
};
const HINT_RATE_LIMITED: HintTemplate = HintTemplate {
    error_code: "RATE_LIMITED",
    retryable: true,
    offending_field: None,
    guidance: "Wait for the upstream rate-limit window to reset, then retry with lower concurrency or smaller batch sizes",
};
const HINT_TEMPORARILY_BLOCKED: HintTemplate = HintTemplate {
    error_code: "TEMPORARILY_BLOCKED",
    retryable: true,
    offending_field: None,
    guidance: "Wait for the temporary cooldown to expire and verify readiness via `lab_status` or `realtime_status` before retrying",
};
const HINT_CAPACITY_EXCEEDED: HintTemplate = HintTemplate {
    error_code: "CAPACITY_EXCEEDED",
    retryable: true,
    offending_field: None,
    guidance: "Wait for running jobs to finish (`history_query(jobs)`), cancel unneeded queued jobs with `job_control(cancel)`, or reduce concurrent submissions",
};
const HINT_DATA_CORRUPT: HintTemplate = HintTemplate {
    error_code: "DATA_CORRUPT",
    retryable: false,
    offending_field: None,
    guidance: "Do not retry blindly; audit persisted records with `verify_run` or `storage_maintenance` (run with `backcraft call storage_maintenance` on the server's machine or from the desktop app) and re-collect or restore from a verified backup",
};
const HINT_CANCELLED: HintTemplate = HintTemplate {
    error_code: "CANCELLED",
    retryable: true,
    offending_field: None,
    guidance: "Inspect final job state via `job_control(get)` and resubmit with a fresh `request_id` if execution is still required",
};
const HINT_UNVERIFIED_MARKET_RULES: HintTemplate = HintTemplate {
    error_code: "UNVERIFIED_MARKET_RULES",
    retryable: false,
    offending_field: Some("market"),
    guidance: "Refresh verified exchange market rules via `probe_upbit` or `collect_data` before planning or submitting orders",
};
const HINT_ACCOUNTING_INVARIANT: HintTemplate = HintTemplate {
    error_code: "ACCOUNTING_INVARIANT_FAILURE",
    retryable: false,
    offending_field: None,
    guidance: "Stop further mutations and audit ledger consistency via `verify_run` or `upbit_order_reconcile`",
};
const HINT_OUTCOME_UNKNOWN: HintTemplate = HintTemplate {
    error_code: "OUTCOME_UNKNOWN",
    retryable: false,
    offending_field: Some("request_id"),
    guidance: "Do not blindly re-submit; reconcile the existing `request_id`/`job_id` or exchange order via `job_control(get)`, `history_query(jobs)`, or `upbit_order_reconcile` before retrying",
};
const HINT_CONTRACT_PARSE: HintTemplate = HintTemplate {
    error_code: "CONTRACT_PARSE",
    retryable: false,
    offending_field: None,
    guidance: "Fix the JSON payload shape, remove unknown fields, and ensure timestamps (RFC 3339), decimal strings, and digests match the tool schema",
};
const HINT_INTERNAL: HintTemplate = HintTemplate {
    error_code: "INTERNAL",
    retryable: false,
    offending_field: None,
    guidance: "Check daemon health via `lab_status` and reconcile any in-flight job before repeating side-effecting calls",
};

/// Map every [`LabError`] variant exhaustively to an [`ActionableErrorHint`].
#[must_use]
pub fn actionable_error_hint(error: &LabError) -> ActionableErrorHint {
    match error {
        // The code comes from the refusal itself; no message is read for it.
        LabError::Refused(refusal) => {
            let mut hint = actionable_error_hint(&refusal.as_category_error());
            hint.reason_code = Some(refusal.code());
            hint
        }
        LabError::InvalidConfig(m) => invalid_config_hint(m),
        LabError::InsufficientWarmup(m) if error.is_paper_shadow_candidate_warmup() => {
            HINT_SHADOW_CANDIDATE_WARMUP.instantiate(m)
        }
        LabError::InsufficientWarmup(m) => HINT_INSUFFICIENT_WARMUP.instantiate(m),
        LabError::DataGap(m) => HINT_DATA_GAP.instantiate(m),
        LabError::InputHashMismatch(m) => HINT_INPUT_HASH_MISMATCH.instantiate(m),
        LabError::BlockedEvidence(m) => blocked_evidence_hint(m),
        LabError::NetworkUnavailable(m) => HINT_NETWORK_UNAVAILABLE.instantiate(m),
        LabError::RateLimited(m) => HINT_RATE_LIMITED.instantiate(m),
        LabError::TemporarilyBlocked(m) => HINT_TEMPORARILY_BLOCKED.instantiate(m),
        LabError::CapacityExceeded(m) => HINT_CAPACITY_EXCEEDED.instantiate(m),
        LabError::Conflict(m) => conflict_hint(m),
        LabError::DataCorrupt(m) => HINT_DATA_CORRUPT.instantiate(m),
        LabError::ResourceLimit(m) => resource_limit_hint(m),
        LabError::StoragePressure(m) => storage_pressure_hint(m),
        LabError::RequestLimit(report) => request_limit_hint(report),
        LabError::Cancelled(m) => HINT_CANCELLED.instantiate(m),
        LabError::UnverifiedMarketRules(m) => HINT_UNVERIFIED_MARKET_RULES.instantiate(m),
        LabError::AccountingInvariant(m) => HINT_ACCOUNTING_INVARIANT.instantiate(m),
        LabError::OutcomeUnknown(m) => HINT_OUTCOME_UNKNOWN.instantiate(m),
        LabError::ContractParse(m) => HINT_CONTRACT_PARSE.instantiate(m),
        LabError::Internal(m) => HINT_INTERNAL.instantiate(m),
    }
}

/// Hint for tool arguments that do not deserialize: the field the parser
/// names, and the command that prints the request schema of `tool` (and of
/// its `action`, when the request names one).
#[must_use]
pub fn argument_parse_hint(
    parse_message: &str,
    tool: &str,
    action: Option<&str>,
) -> ActionableErrorHint {
    let offending_field = ["missing field `", "unknown field `", "duplicate field `"]
        .iter()
        .find_map(|marker| {
            let (_, rest) = parse_message.split_once(marker)?;
            rest.split_once('`').map(|(field, _)| field.to_owned())
        });
    let schema = action.map_or_else(
        || format!("backcraft tool-schema {tool}"),
        |action| format!("backcraft tool-schema {tool} --action {action}"),
    );
    let mut hint = HINT_CONTRACT_PARSE.instantiate(parse_message);
    hint.offending_field = offending_field;
    hint.minimal_fix_hint =
        format!("Read the request shape with `{schema}` and fix the arguments ({parse_message}).");
    hint
}

fn storage_pressure_hint(message: &str) -> ActionableErrorHint {
    let field = if message.contains("WAL") {
        "wal_storage"
    } else {
        "db_storage"
    };
    HintTemplate {
        error_code: "STORAGE_PRESSURE",
        retryable: false,
        offending_field: Some(field),
        guidance: "Run explicit `storage_maintenance` (WAL checkpoint or bounded cleanup; `backcraft call storage_maintenance` on the server's machine or from the desktop app) to relieve storage pressure before submitting further writes",
    }
    .instantiate(message)
}

fn invalid_config_hint(message: &str) -> ActionableErrorHint {
    if let Some((field, count, allowed)) = cardinality_limit_parts(message) {
        return ActionableErrorHint {
            error_code: "INVALID_CONFIG".into(),
            retryable: false,
            offending_field: Some(field.into()),
            requested: Some(count.into()),
            allowed: Some(allowed.into()),
            minimal_fix_hint: format!(
                "Give {field} between {allowed} entries (it has {count}); split the work into \
                 several plans if needed, then resubmit ({message})."
            ),
            reason_code: None,
        };
    }
    if let Some((requested, allowed)) = crate::envelope::page_limit_parts(message) {
        return ActionableErrorHint {
            error_code: "INVALID_CONFIG".into(),
            retryable: false,
            offending_field: Some("limit".into()),
            requested: Some(requested.into()),
            allowed: Some(allowed.into()),
            minimal_fix_hint: format!(
                "Send limit in {allowed}, or leave it out for the default page size ({message})."
            ),
            reason_code: None,
        };
    }
    let lower = message.to_ascii_lowercase();
    let (offending_field, allowed) =
        if message.contains(crate::TERMINAL_LIQUIDATION_LATENCY_MESSAGE) {
            (
                Some("latency_ms".into()),
                Some("0 with LIQUIDATE_SCENARIO, or terminal_policy MARK_TO_MARKET".into()),
            )
        } else if lower.contains("candle interval") {
            (Some("interval".into()), Some("m1|m5|m15|h1|h4|d1".into()))
        } else if lower.contains("market code") || lower.contains("asset symbol") {
            (Some("market".into()), Some("KRW-<ASSET>".into()))
        } else if lower.contains("indicator window") {
            (Some("indicators".into()), Some("1..=5000".into()))
        } else if lower.contains("z_score") {
            (Some("indicators".into()), Some("2..=5000".into()))
        } else if lower.contains("bollinger multiplier") {
            (Some("indicators".into()), Some("(0, 100]".into()))
        } else if lower.contains("condition role") || lower.contains("entry_quota") {
            (Some("condition_roles".into()), None)
        } else if lower.contains("expiry") {
            (Some("signal_expiry".into()), Some("1..=5000".into()))
        } else if lower.contains("count must be in 1..=199") {
            (Some("count".into()), Some("1..=199".into()))
        } else if lower.contains("policy") {
            (Some("definition".into()), None)
        } else {
            (None, None)
        };

    ActionableErrorHint {
        error_code: "INVALID_CONFIG".into(),
        retryable: false,
        offending_field,
        requested: None,
        allowed,
        minimal_fix_hint: format!(
            "Correct the invalid parameter according to the schema constraints and resubmit ({message})."
        ),
        reason_code: None,
    }
}

fn blocked_evidence_hint(message: &str) -> ActionableErrorHint {
    let lower = message.to_ascii_lowercase();
    let (offending_field, guidance) = if message.starts_with("LIVE_GRANT_INACTIVE") {
        (
            Some("trading_control"),
            "Inspect global trading state via `live_status` or `trading_control(action=\"status\")` and resume via `trading_control(action=\"resume\")` (or start/clear any emergency latch in the native Sky Backcraft desktop app) before calling `automation_session_write(action=\"start\")`",
        )
    } else if message.starts_with("ACCOUNT_CAPITAL_CAP_NOT_CONFIGURED") {
        (
            Some("account_identity"),
            "Configure the account capital cap in the native Sky Backcraft desktop app (Account workspace) or via `automation_capital_write(action=\"set_account_cap\")` from Desktop before calling `automation_capital_write(action=\"allocate_capital\")`",
        )
    } else if message.starts_with("APPROVAL_REQUIRED_BY_POLICY") {
        (
            Some("approval_id"),
            "Register a strategy adoption approval via `automation_adoption_write(action=\"register_approval\")` (confirming in the native Desktop Account workspace if above autonomous limits), then pass its `approval_id` to `automation_session_write(action=\"start\")`",
        )
    } else if message.starts_with("APPROVAL_") {
        (
            Some("approval_id"),
            "Inspect registered approvals and field alignment via `automation_session_query(action=\"approvals\")` or `automation_session_query(action=\"approval_check\")`, then register or align a valid, non-expired approval backed by fresh completed evaluation evidence via `automation_adoption_write(action=\"register_approval\")` before retrying",
        )
    } else if message.starts_with("BALANCE_OR_FEED_NOT_FRESH")
        || message.starts_with("BALANCE_SNAPSHOT_NOT_FRESH")
        || message.starts_with("FINALIZED_FEED_NOT_FRESH")
        || lower.contains("fresh account balance")
        || lower.contains("fresh account snapshot")
        || lower.contains("finalized feed")
    {
        (
            None,
            "Check `live_status` and `realtime_status` until both the private account balance snapshot and finalized candle feed report `FRESH`, then retry once readiness recovers",
        )
    } else if message.starts_with("LIVE_TRADING_DISABLED")
        || message.starts_with("LIVE_ORDER_SENDING_DISABLED")
    {
        (
            Some("live_send"),
            "Inspect `live_status` and enable live order sending (`LIVE SEND`) in the native Sky Backcraft desktop app (human-only control) before executing LIVE orders",
        )
    } else {
        (
            None,
            "Inspect `live_status`, `realtime_status`, or `lab_status` to resolve the active readiness or safety gate named in the message before retrying",
        )
    };
    ActionableErrorHint {
        error_code: "BLOCKED_EVIDENCE".into(),
        retryable: false,
        offending_field: offending_field.map(str::to_owned),
        requested: None,
        allowed: None,
        minimal_fix_hint: format!("{guidance} ({message})."),
        reason_code: None,
    }
}

fn conflict_hint(message: &str) -> ActionableErrorHint {
    if message.starts_with("DESKTOP_APPROVAL_REQUIRED") {
        return ActionableErrorHint {
            error_code: "CONFLICT".into(),
            retryable: false,
            offending_field: None,
            requested: None,
            allowed: None,
            minimal_fix_hint: format!(
                "Have the human operator review and confirm this request in the native Sky \
                 Backcraft desktop app (Account workspace); retrying from an autonomous MCP or \
                 CLI caller will not bypass the money boundary ({message})."
            ),
            reason_code: None,
        };
    }
    if let Some((plan_id, consequence, remedy, verdict)) = stored_plan_superseded_parts(message) {
        return ActionableErrorHint {
            error_code: "CONFLICT".into(),
            retryable: false,
            offending_field: Some("plan_id".into()),
            requested: Some(verdict.into()),
            allowed: None,
            minimal_fix_hint: format!(
                "The stored plan {plan_id} still exists as an earlier planner wrote it: \
                 {consequence}. Next: {remedy}. The current verdict is in `requested`."
            ),
            reason_code: None,
        };
    }
    let trading_grant = message == TRADING_ACCESS_DENIED_MESSAGE;
    if trading_grant || message == PRIVATE_EXCHANGE_DESKTOP_ONLY_MESSAGE {
        let (field, allowed, route) = if trading_grant {
            (
                "trading_grant",
                "native desktop capability or local trading bearer token",
                "a loopback MCP connection with a local trading role token (`backcraft mcp-stdio --role read|control`) or the desktop app",
            )
        } else {
            ("exposure", "native desktop capability", "the desktop app")
        };
        return ActionableErrorHint {
            error_code: "CONFLICT".into(),
            retryable: false,
            offending_field: Some(field.into()),
            requested: None,
            allowed: Some(allowed.into()),
            minimal_fix_hint: format!(
                "This connection lacks the {allowed}; retrying or a new `request_id` will not \
                 help. Use {route} ({message})."
            ),
            reason_code: None,
        };
    }
    let lower = message.to_ascii_lowercase();
    // Only a stale policy parent revision is answered with policy wording; every
    // other conflict (delete, paper session, research suite, ...) gets the
    // generic re-read instruction.
    let stale_policy_parent = lower.contains("policy head")
        || lower.contains("policy revision cas")
        || lower.contains("parent revision")
        || lower.contains("parent_revision");
    let (offending_field, minimal_fix_hint) = if stale_policy_parent {
        (
            Some("expected_parent_revision_id".into()),
            format!(
                "Re-read the latest head revision via `policy_query(get)`, update `expected_parent_revision_id`, and retry with a new `request_id` ({message})."
            ),
        )
    } else {
        let field = (lower.contains("request_id") || lower.contains("idempot"))
            .then(|| "request_id".into());
        (
            field,
            format!(
                "Re-read the current state of the resource named in the message, then retry with a new `request_id` if the request changed ({message})."
            ),
        )
    };

    ActionableErrorHint {
        error_code: "CONFLICT".into(),
        retryable: false,
        offending_field,
        requested: None,
        allowed: None,
        minimal_fix_hint,
        reason_code: None,
    }
}

fn resource_limit_hint(message: &str) -> ActionableErrorHint {
    if message == SAVED_REVIEW_CAPACITY_FULL_MESSAGE {
        return ActionableErrorHint {
            error_code: "RESOURCE_LIMIT".into(),
            retryable: true,
            offending_field: None,
            requested: None,
            allowed: None,
            minimal_fix_hint: format!(
                "Saved-review compute is busy with other reviews; retry the same request \
                 unchanged after a short wait ({message})."
            ),
            reason_code: None,
        };
    }
    let lower = message.to_ascii_lowercase();
    let (offending_field, allowed) = if lower.contains("ast") || lower.contains("depth") {
        (Some("rules".into()), Some("nodes<=512, depth<=20".into()))
    } else if lower.contains("window slots") {
        (
            Some("indicators".into()),
            Some("window_slots<=60000".into()),
        )
    } else if lower.contains("48 indicators") || lower.contains("16 indicators") {
        (
            Some("program".into()),
            Some("indicators<=48, rules<=48, states<=24".into()),
        )
    } else if lower.contains("256 kib") || lower.contains("64 kib") {
        (Some("definition".into()), Some("bytes<=262144".into()))
    } else if lower.contains("token") {
        (Some("expression".into()), Some("tokens<=512".into()))
    } else {
        (None, None)
    };

    ActionableErrorHint {
        error_code: "RESOURCE_LIMIT".into(),
        retryable: false,
        offending_field,
        requested: None,
        allowed,
        minimal_fix_hint: format!(
            "Reduce expression size, indicator windows, rule count, or request scope below the documented ceiling ({message})."
        ),
        reason_code: None,
    }
}

fn request_limit_hint(report: &LimitReport) -> ActionableErrorHint {
    let exceeded = &report.exceeded;
    let offending_field = match exceeded.item {
        LimitItem::CollectionEvaluationSeconds => "range",
        LimitItem::CollectionRows => "collection_rows",
        LimitItem::ModelEvents => "model_events",
        LimitItem::RunEvents => "run_events",
    };
    let item_code = exceeded.item.as_str();
    let reductions = if exceeded.reduction_conditions.is_empty() {
        "shorten the evaluation range, choose a coarser interval, or reduce model count".to_owned()
    } else {
        exceeded.reduction_conditions.join("; ")
    };

    ActionableErrorHint {
        error_code: "RESOURCE_LIMIT".into(),
        retryable: false,
        offending_field: Some(offending_field.into()),
        requested: Some(format!("{item_code}={}", exceeded.requested)),
        allowed: Some(format!("{item_code}={}", exceeded.allowed)),
        minimal_fix_hint: format!(
            "{item_code} exceeded by {} (requested {}, allowed {}). Reduce via: {reductions}; validate sizing with `preflight_backtest` (`backcraft call preflight_backtest` on the server's machine or from the desktop app) before submitting.",
            exceeded.excess, exceeded.requested, exceeded.allowed
        ),
        reason_code: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RequestSize, active_limits};

    #[test]
    fn request_limit_extracts_exact_bounds_and_reductions() {
        let limits = active_limits();
        let report = LimitReport::exceeded(
            RequestSize {
                run_events: Some(limits.run_events + 50_000),
                ..RequestSize::default()
            },
            LimitItem::RunEvents,
            limits.run_events + 50_000,
            limits.run_events,
            &["split markets across separate runs", "shorten date range"],
        );
        let error = LabError::RequestLimit(Box::new(report));
        let hint = error.actionable_hint();

        assert_eq!(hint.error_code, "RESOURCE_LIMIT");
        assert!(!hint.retryable);
        assert_eq!(hint.offending_field.as_deref(), Some("run_events"));
        assert_eq!(hint.requested.as_deref(), Some("RUN_EVENTS=450000"));
        assert_eq!(hint.allowed.as_deref(), Some("RUN_EVENTS=400000"));
        assert!(hint.minimal_fix_hint.contains("exceeded by 50000"));
        assert!(
            hint.minimal_fix_hint
                .contains("split markets across separate runs")
        );
        assert!(
            hint.minimal_fix_hint
                .contains("`backcraft call preflight_backtest` on the server's machine")
        );
    }

    #[test]
    fn conflict_and_outcome_unknown_give_concrete_recovery_instructions() {
        let cas =
            LabError::Conflict("expected_parent_revision_id does not match current head".into());
        let cas_hint = actionable_error_hint(&cas);
        assert_eq!(cas_hint.error_code, "CONFLICT");
        assert!(!cas_hint.retryable);
        assert_eq!(
            cas_hint.offending_field.as_deref(),
            Some("expected_parent_revision_id")
        );
        assert!(cas_hint.minimal_fix_hint.contains("policy_query(get)"));
        assert!(cas_hint.minimal_fix_hint.contains("new `request_id`"));
        for stale in [
            "policy head changed before revision",
            "policy revision CAS failed",
        ] {
            let hint = actionable_error_hint(&LabError::Conflict(stale.into()));
            assert_eq!(
                hint.offending_field.as_deref(),
                Some("expected_parent_revision_id")
            );
            assert!(hint.minimal_fix_hint.contains("policy_query(get)"));
        }
        for other in [
            "request_id abc was already used for a different paper_session_write payload",
            "paper session sequence conflict for s1: expected 3, current 4",
            "research suite is not running",
            "Evidence revision id already has different content",
            "schedule cannot be deleted: active",
        ] {
            let hint = actionable_error_hint(&LabError::Conflict(other.into()));
            assert!(!hint.minimal_fix_hint.contains("policy_query"), "{other}");
            assert!(
                !hint
                    .minimal_fix_hint
                    .contains("expected_parent_revision_id"),
                "{other}"
            );
            assert!(
                hint.minimal_fix_hint
                    .starts_with("Re-read the current state")
            );
            assert_ne!(
                hint.offending_field.as_deref(),
                Some("expected_parent_revision_id")
            );
        }
        let reused = actionable_error_hint(&LabError::Conflict(
            "trading control request_id was already used for a different command".into(),
        ));
        assert_eq!(reused.offending_field.as_deref(), Some("request_id"));

        let unknown = LabError::OutcomeUnknown("transport closed after order submission".into());
        let unknown_hint = unknown.actionable_hint();
        assert_eq!(unknown_hint.error_code, "OUTCOME_UNKNOWN");
        assert!(!unknown_hint.retryable);
        assert_eq!(unknown_hint.offending_field.as_deref(), Some("request_id"));
        assert!(unknown_hint.minimal_fix_hint.contains("reconcile"));
        assert!(unknown_hint.minimal_fix_hint.contains("job_control(get)"));
    }

    #[test]
    fn busy_saved_review_capacity_is_retryable_without_changing_the_request() {
        let hint =
            LabError::ResourceLimit(SAVED_REVIEW_CAPACITY_FULL_MESSAGE.into()).actionable_hint();
        assert_eq!(hint.error_code, "RESOURCE_LIMIT");
        assert!(hint.retryable);
        assert!(
            hint.minimal_fix_hint
                .contains("retry the same request unchanged")
        );
        assert!(!hint.minimal_fix_hint.starts_with("Reduce"));
    }

    #[test]
    fn missing_trading_access_is_not_answered_with_a_new_request_id() {
        for (message, field) in [
            (TRADING_ACCESS_DENIED_MESSAGE, "trading_grant"),
            (PRIVATE_EXCHANGE_DESKTOP_ONLY_MESSAGE, "exposure"),
        ] {
            let hint = LabError::Conflict(message.into()).actionable_hint();
            assert_eq!(hint.error_code, "CONFLICT");
            assert!(!hint.retryable);
            assert_eq!(hint.offending_field.as_deref(), Some(field));
            assert!(hint.minimal_fix_hint.contains("will not help"), "{message}");
            assert!(!hint.minimal_fix_hint.starts_with("Re-read"), "{message}");
        }
        let desktop_only =
            LabError::Conflict(PRIVATE_EXCHANGE_DESKTOP_ONLY_MESSAGE.into()).actionable_hint();
        assert!(!desktop_only.minimal_fix_hint.contains("OAuth"));
    }

    #[test]
    fn transient_errors_mark_retryable_and_all_variants_have_non_empty_hints() {
        let transient = [
            LabError::NetworkUnavailable("dns failed".into()),
            LabError::RateLimited("429".into()),
            LabError::TemporarilyBlocked("cooldown".into()),
            LabError::CapacityExceeded("queue full".into()),
            LabError::Cancelled("user requested".into()),
        ];
        for error in transient {
            let hint = error.actionable_hint();
            assert!(hint.retryable, "expected retryable for {error}");
            assert!(!hint.error_code.is_empty());
            assert!(!hint.minimal_fix_hint.is_empty());
        }

        let non_retryable = [
            LabError::InvalidConfig("unsupported candle interval: s1".into()),
            LabError::InsufficientWarmup("need 200 bars".into()),
            LabError::DataGap("gap at 12:00Z".into()),
            LabError::InputHashMismatch("digest mismatch".into()),
            LabError::BlockedEvidence("missing snapshot".into()),
            LabError::DataCorrupt("checksum mismatch".into()),
            LabError::ResourceLimit("policy AST exceeds 512 nodes or depth 20".into()),
            LabError::StoragePressure("WAL_STORAGE_PRESSURE".into()),
            LabError::UnverifiedMarketRules("missing tick size".into()),
            LabError::AccountingInvariant("cash negative".into()),
            LabError::ContractParse("unknown field `foo`".into()),
            LabError::Internal("unexpected state".into()),
        ];
        for error in non_retryable {
            let hint = error.actionable_hint();
            assert!(!hint.retryable, "expected non-retryable for {error}");
            assert!(!hint.error_code.is_empty());
            assert!(!hint.minimal_fix_hint.is_empty());
        }
    }

    #[test]
    fn a_code_in_message_text_is_never_read_as_a_reason_code() {
        for error in [
            LabError::InvalidConfig("unknown automation session: EMERGENCY_LATCHED".into()),
            LabError::Conflict("SESSION_CHANGED: written as text, not refused".into()),
            LabError::BlockedEvidence("LIVE_TRADING_DISABLED".into()),
        ] {
            assert_eq!(error.actionable_hint().reason_code, None, "{error}");
        }
    }

    #[test]
    fn a_refusal_carries_its_code_and_reads_as_its_category() {
        let cases = [
            (
                RefusalReasonCode::UnknownSession
                    .invalid_config("unknown session: EMERGENCY_LATCHED"),
                LabError::InvalidConfig(
                    "UNKNOWN_SESSION: unknown session: EMERGENCY_LATCHED".into(),
                ),
            ),
            (
                RefusalReasonCode::LiveTradingDisabled.blocked_bare(),
                LabError::BlockedEvidence("LIVE_TRADING_DISABLED".into()),
            ),
            (
                RefusalReasonCode::SessionChanged.conflict("changed"),
                LabError::Conflict("SESSION_CHANGED: changed".into()),
            ),
        ];
        for (refusal, plain) in cases {
            assert_eq!(refusal.to_string(), plain.to_string());
            let code = refusal.refusal().map(Refusal::code);
            let mut expected = plain.actionable_hint();
            expected.reason_code = code;
            assert!(code.is_some());
            assert_eq!(refusal.actionable_hint(), expected);
        }
    }

    #[test]
    fn a_replayed_rejection_keeps_the_text_and_only_a_stored_refusal_code() {
        for refusal in [
            RefusalReasonCode::EmergencyLatched.blocked("clear the latch"),
            RefusalReasonCode::LiveTradingDisabled.blocked_bare(),
            RefusalReasonCode::UnknownSession.invalid_config("unknown session: SESSION_CHANGED"),
        ] {
            let replayed = LabError::replayed_rejection(refusal.to_string());
            assert_eq!(
                replayed.to_string(),
                LabError::Conflict(refusal.to_string()).to_string()
            );
            assert_eq!(
                replayed.actionable_hint().reason_code,
                refusal.refusal().map(Refusal::code)
            );
            assert_eq!(replayed.actionable_hint().error_code, "CONFLICT");
        }
        for stored in [
            "INVALID_CONFIG: unknown automation session: EMERGENCY_LATCHED",
            "CONFLICT: request id reused with another command: SESSION_CHANGED",
            "SESSION_CHANGED: no category label",
            "automation command was previously rejected",
        ] {
            let replayed = LabError::replayed_rejection(stored.to_owned());
            assert!(
                matches!(&replayed, LabError::Conflict(message) if message == stored),
                "{stored}: {replayed:?}"
            );
        }
    }

    #[test]
    fn blocked_evidence_and_desktop_approval_hints_give_concrete_actions_and_reason_codes() {
        let blocked_cases = [
            (
                RefusalReasonCode::LiveGrantInactive,
                "the trading-control grant is not active",
                Some("trading_control"),
                &["trading_control", "live_status"][..],
            ),
            (
                RefusalReasonCode::AccountCapitalCapNotConfigured,
                "account capital cap is missing",
                Some("account_identity"),
                &["automation_capital_write", "set_account_cap"][..],
            ),
            (
                RefusalReasonCode::ApprovalRequiredByPolicy,
                "LIVE automation start requires approval_id",
                Some("approval_id"),
                &["automation_adoption_write", "register_approval"][..],
            ),
            (
                RefusalReasonCode::BalanceOrFeedNotFresh,
                "fresh account balance and finalized feed are required for order admission",
                None,
                &["live_status", "realtime_status"][..],
            ),
        ];
        for (code, detail, field, required_tokens) in blocked_cases {
            let hint = code.blocked(detail).actionable_hint();
            assert_eq!(hint.reason_code, Some(code), "{hint:?}");
            assert_eq!(hint.offending_field.as_deref(), field, "{hint:?}");
            assert!(
                !hint.minimal_fix_hint.contains("evidence_snapshot"),
                "{hint:?}"
            );
            for token in required_tokens {
                assert!(
                    hint.minimal_fix_hint.contains(token),
                    "missing {token} in {hint:?}"
                );
            }
        }

        for approval_message in [
            "APPROVAL_NOT_FOUND: approval appr-missing is not registered",
            "APPROVAL_MISMATCH: market differs from approved strategy",
            "APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED: validity window ended",
            "APPROVAL_EVIDENCE_STALE: in_sample_run_id exceeds freshness window",
        ] {
            let hint = LabError::BlockedEvidence(approval_message.into()).actionable_hint();
            assert_eq!(hint.error_code, "BLOCKED_EVIDENCE");
            assert_eq!(hint.offending_field.as_deref(), Some("approval_id"));
            assert!(
                hint.minimal_fix_hint.contains("automation_adoption_write")
                    && hint.minimal_fix_hint.contains("register_approval"),
                "{approval_message}: {hint:?}"
            );
        }

        let desktop = RefusalReasonCode::DesktopApprovalRequired
            .conflict(
                "creating an initial account capital cap requires native Desktop confirmation",
            )
            .actionable_hint();
        assert_eq!(
            desktop.reason_code,
            Some(RefusalReasonCode::DesktopApprovalRequired)
        );
        assert!(
            !desktop
                .minimal_fix_hint
                .starts_with("Re-read the current state")
                && desktop
                    .minimal_fix_hint
                    .to_ascii_lowercase()
                    .contains("desktop"),
            "{desktop:?}"
        );
    }
}
