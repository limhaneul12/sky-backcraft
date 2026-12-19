//! Account-wide shared capital caps, strategy-specific capital allocations,
//! append-only allocation/recall ledger events, and 5-way cash/asset segregation contracts.
//!
//! Governance invariants:
//! - The account capital cap (`max_account_capital_krw` and account-level notional,
//!   exposure, and daily loss caps) is the hard upper bound.
//! - Sum of active strategy `allocated_amount_krw` plus `account_held_funds_krw`
//!   must never exceed `max_account_capital_krw`.
//! - Every strategy capital allocation binds to a verified Stage D Item `08`
//!   [`AutomationApprovalId`], policy revision, validity interval `[valid_from_utc, valid_until_utc)`,
//!   and monotonic CAS `version`.
//! - Historical/legacy sessions without an explicit allocation record always report
//!   `capital_allocation: None` (`unattributed_legacy_session: true`) and are never
//!   backfilled by guessing.

use super::{
    AssetQuantity, AutomationApprovalId, AutomationSessionId, AutomationSessionMode, ContentHash,
    LabError, PolicyRevisionRef, QuoteAmount, RequestId, SignedAmount, UtcTimestamp,
    validate_automation_account_identity,
};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Bounded opaque identity for a durable strategy capital allocation record.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String", into = "String")]
#[schemars(with = "String")]
pub struct AutomationCapitalAllocationId(String);

impl AutomationCapitalAllocationId {
    /// Construct a bounded opaque strategy capital allocation identity.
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
                "AutomationCapitalAllocationId must contain 1..96 ASCII letters, digits, hyphens or underscores"
                    .into(),
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn from_seed(seed: &str) -> Self {
        Self(format!("alloc-{}", ContentHash::of_bytes(seed.as_bytes())))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AutomationCapitalAllocationId {
    type Error = LabError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AutomationCapitalAllocationId> for String {
    fn from(value: AutomationCapitalAllocationId) -> Self {
        value.0
    }
}

impl fmt::Display for AutomationCapitalAllocationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Lifecycle state of one strategy capital allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationCapitalAllocationState {
    Active,
    Recalled,
}

/// Strategy-specific risk limits separated from the account-wide cap.
/// Every limit must remain at or below the corresponding account cap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationStrategyRiskLimits {
    pub max_order_notional_krw: QuoteAmount,
    pub max_asset_exposure_krw: QuoteAmount,
    pub max_loss_krw: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop_loss_bps: Option<u32>,
}

impl AutomationStrategyRiskLimits {
    /// Validate strictly positive strategy risk bounds and optional stop-loss range.
    ///
    /// # Errors
    /// Rejects non-positive KRW limits or out-of-range `hard_stop_loss_bps`.
    pub fn validate(&self) -> Result<(), LabError> {
        if self.max_order_notional_krw.get() <= Decimal::ZERO
            || self.max_asset_exposure_krw.get() <= Decimal::ZERO
            || self.max_loss_krw.get() <= Decimal::ZERO
        {
            return Err(LabError::InvalidConfig(
                "STRATEGY_RISK_LIMIT_INVALID: max_order_notional_krw, max_asset_exposure_krw, and max_loss_krw must be strictly positive"
                    .into(),
            ));
        }
        if self
            .hard_stop_loss_bps
            .is_some_and(|bps| !(1..=10_000).contains(&bps))
        {
            return Err(LabError::InvalidConfig(
                "STRATEGY_HARD_STOP_LOSS_INVALID: hard_stop_loss_bps must be in 1..=10000".into(),
            ));
        }
        Ok(())
    }
}

/// Effective runtime limits computed as `min(strategy_limit, account_cap, session_risk)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationEffectiveRiskLimits {
    pub max_order_notional_krw: QuoteAmount,
    pub max_daily_notional_krw: QuoteAmount,
    pub max_asset_exposure_krw: QuoteAmount,
    pub max_strategy_loss_krw: QuoteAmount,
    pub max_account_daily_loss_krw: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop_loss_bps: Option<u32>,
}

/// Durable account-wide shared capital cap and held-funds configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountCapitalCapView {
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub max_account_capital_krw: QuoteAmount,
    pub max_account_order_notional_krw: QuoteAmount,
    pub max_account_daily_notional_krw: QuoteAmount,
    pub max_account_asset_exposure_krw: QuoteAmount,
    pub max_account_daily_loss_krw: QuoteAmount,
    pub account_held_funds_krw: QuoteAmount,
    pub version: u64,
    pub updated_at_utc: UtcTimestamp,
    pub request_id: RequestId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_note: Option<String>,
}

/// Durable read projection for one strategy capital allocation record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationStrategyCapitalAllocationView {
    pub allocation_id: AutomationCapitalAllocationId,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub policy_ref: PolicyRevisionRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<AutomationSessionId>,
    pub approval_id: AutomationApprovalId,
    pub approval_digest: ContentHash,
    pub allocated_amount_krw: QuoteAmount,
    pub strategy_held_funds_krw: QuoteAmount,
    pub risk_limits: AutomationStrategyRiskLimits,
    pub valid_from_utc: UtcTimestamp,
    pub valid_until_utc: UtcTimestamp,
    pub version: u64,
    pub state: AutomationCapitalAllocationState,
    pub created_at_utc: UtcTimestamp,
    pub updated_at_utc: UtcTimestamp,
    pub last_request_id: RequestId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Bucket 1: Non-strategy manual base asset holding (`UserHeld`), excluded from
/// strategy inventory, exposure, and liquidation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationManualHoldingView {
    pub currency: String,
    pub observed_total_quantity: AssetQuantity,
    pub strategy_owned_quantity: AssetQuantity,
    pub user_held_quantity: AssetQuantity,
}

/// Bucket 2: External deposits and withdrawals tracked separately from trading `PnL`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationExternalFlowBucketView {
    pub acknowledged_net_krw: SignedAmount,
    pub acknowledged_deposits_krw: QuoteAmount,
    pub acknowledged_withdrawals_krw: QuoteAmount,
    pub acknowledgement_count: u32,
    pub has_unexplained_divergence: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unexplained_delta_krw: Option<SignedAmount>,
}

/// Bucket 3: Unresolved orders (`SUBMITTED_UNKNOWN`, `NEEDS_RECONCILIATION`) locking funds
/// and blocking new risk admission until reconciled by exact venue identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationUnresolvedOrdersBucketView {
    pub account_unresolved_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_unresolved_count: Option<u32>,
    pub account_unresolved_reserved_quote_krw: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_unresolved_reserved_quote_krw: Option<QuoteAmount>,
    pub blocking_new_risk: bool,
}

/// Bucket 4: Explicitly set-aside held funds excluded from tradable free cash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationHeldFundsBucketView {
    pub account_held_funds_krw: QuoteAmount,
    pub strategy_held_funds_krw: QuoteAmount,
    pub other_strategies_held_funds_krw: QuoteAmount,
    pub total_held_funds_krw: QuoteAmount,
}

/// Bucket 5: Strategy-level settled cashflow, active upfront order+fee reservations,
/// and exact available cash for new buy orders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationStrategyCashBucketView {
    pub allocated_amount_krw: QuoteAmount,
    pub settled_buy_funds_krw: QuoteAmount,
    pub settled_sell_funds_krw: QuoteAmount,
    pub settled_paid_fees_krw: QuoteAmount,
    pub settled_net_quote_cashflow_krw: SignedAmount,
    pub active_reserved_quote_krw: QuoteAmount,
    pub strategy_unreserved_krw: SignedAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_tradable_free_quote_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_available_for_buy_krw: Option<QuoteAmount>,
}

/// Unified 5-way segregation breakdown across manual holdings, external flows,
/// unresolved orders, held funds, and strategy cash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCapitalSegregationView {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub manual_holdings: Vec<AutomationManualHoldingView>,
    pub external_flows: AutomationExternalFlowBucketView,
    pub unresolved_orders: AutomationUnresolvedOrdersBucketView,
    pub held_funds: AutomationHeldFundsBucketView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_cash: Option<AutomationStrategyCashBucketView>,
}

/// Embedded capital allocation and segregation projection attached to
/// [`crate::AutomationAccountRiskProjection`] ONLY for sessions with an explicit
/// capital allocation record. Legacy/unallocated sessions report `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCapitalAllocationProjection {
    pub allocation: AutomationStrategyCapitalAllocationView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_cap: Option<AutomationAccountCapitalCapView>,
    pub effective_limits: AutomationEffectiveRiskLimits,
    pub currently_valid_for_new_risk: bool,
    pub total_active_allocated_krw: QuoteAmount,
    pub strategy_base_qty: AssetQuantity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_position_value_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_pnl_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_loss_used_krw: Option<QuoteAmount>,
    pub strategy_loss_limit_reached: bool,
    pub segregation: AutomationCapitalSegregationView,
}

/// Readback response for `AutomationSessionQuery::SessionCapital`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionCapitalStatusView {
    pub session_id: AutomationSessionId,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    /// True when the session has no explicit durable capital allocation record.
    /// Historical sessions are never guessed or backfilled.
    pub unattributed_legacy_session: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattributed_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_cap: Option<AutomationAccountCapitalCapView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capital_allocation: Option<AutomationCapitalAllocationProjection>,
    pub segregation: AutomationCapitalSegregationView,
    pub observed_at_utc: UtcTimestamp,
}

/// Account-wide capital cap and multi-strategy allocation reconciliation summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountCapitalSummaryView {
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_cap: Option<AutomationAccountCapitalCapView>,
    pub total_active_allocated_krw: QuoteAmount,
    pub total_active_strategy_held_funds_krw: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_allocatable_cap_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_quote_free_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_quote_exchange_locked_krw: Option<QuoteAmount>,
    pub account_local_reserved_quote_krw: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_tradable_free_quote_krw: Option<QuoteAmount>,
    pub active_allocations: Vec<AutomationStrategyCapitalAllocationView>,
    pub segregation: AutomationCapitalSegregationView,
    pub observed_at_utc: UtcTimestamp,
}

/// Kind of append-only capital ledger event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationCapitalEventKind {
    AccountCapSet,
    CapitalAllocated,
    CapitalUpdated,
    CapitalRecalled,
    AllocationSessionBound,
}

/// One append-only durable capital allocation or recall ledger entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCapitalLedgerEvent {
    pub event_sequence: u64,
    pub event_kind: AutomationCapitalEventKind,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allocation_id: Option<AutomationCapitalAllocationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<AutomationSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<AutomationApprovalId>,
    pub request_id: RequestId,
    pub version: u64,
    pub delta_allocated_krw: SignedAmount,
    pub allocated_after_krw: QuoteAmount,
    pub held_funds_after_krw: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until_utc: Option<UtcTimestamp>,
    pub detail_json: serde_json::Value,
    pub observed_at_utc: UtcTimestamp,
}

/// Paginated list of strategy capital allocations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCapitalAllocationPage {
    pub items: Vec<AutomationStrategyCapitalAllocationView>,
    pub returned_count: u64,
    pub total_count: u64,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u32>,
    /// Deprecated: the same value as `next_cursor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
}

/// Paginated list of append-only capital ledger events (newest first).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCapitalEventPage {
    pub items: Vec<AutomationCapitalLedgerEvent>,
    pub returned_count: u64,
    pub total_count: u64,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u32>,
    /// Deprecated: the same value as `next_cursor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
}

/// Governance write action kind recorded on capital command receipts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationCapitalWriteAction {
    SetAccountCap,
    AllocateCapital,
    UpdateAllocation,
    RecallCapital,
    BindAllocationSession,
}

/// Outcome of a capital governance write request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationCapitalWriteOutcome {
    Applied,
    Replayed,
    NoOp,
}

/// Receipt returned by every [`AutomationCapitalWrite`] command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCapitalWriteReceipt {
    pub request_id: RequestId,
    pub action: AutomationCapitalWriteAction,
    pub outcome: AutomationCapitalWriteOutcome,
    pub version: u64,
    pub observed_at_utc: UtcTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Durable governance commands for account-wide capital caps and per-strategy capital allocations.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationCapitalWrite {
    /// Create (`expected_version = 0`) or update (`expected_version = current`) the
    /// account-wide shared capital cap and account held-funds buffer.
    SetAccountCap {
        request_id: RequestId,
        account_identity: String,
        mode: AutomationSessionMode,
        expected_version: u64,
        max_account_capital_krw: QuoteAmount,
        max_account_order_notional_krw: QuoteAmount,
        max_account_daily_notional_krw: QuoteAmount,
        max_account_asset_exposure_krw: QuoteAmount,
        max_account_daily_loss_krw: QuoteAmount,
        account_held_funds_krw: QuoteAmount,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        operator_note: Option<String>,
    },
    /// Allocate strategy-specific capital backed by a verified Stage D Item `08`
    /// `approval_id`, bounded by both the account cap and `approval.approved_capital_krw`.
    AllocateCapital {
        request_id: RequestId,
        allocation_id: AutomationCapitalAllocationId,
        account_identity: String,
        mode: AutomationSessionMode,
        policy_ref: PolicyRevisionRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<AutomationSessionId>,
        approval_id: AutomationApprovalId,
        allocated_amount_krw: QuoteAmount,
        strategy_held_funds_krw: QuoteAmount,
        risk_limits: AutomationStrategyRiskLimits,
        valid_from_utc: UtcTimestamp,
        valid_until_utc: UtcTimestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Update an `ACTIVE` strategy capital allocation under monotonic `expected_version` CAS.
    UpdateAllocation {
        request_id: RequestId,
        allocation_id: AutomationCapitalAllocationId,
        expected_version: u64,
        allocated_amount_krw: QuoteAmount,
        strategy_held_funds_krw: QuoteAmount,
        risk_limits: AutomationStrategyRiskLimits,
        valid_from_utc: UtcTimestamp,
        valid_until_utc: UtcTimestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Recall unreserved strategy capital under monotonic `expected_version` CAS.
    /// Refused atomically if `recall_amount_krw` exceeds unreserved strategy cash or if
    /// the session has unresolved orders. Transitions to `RECALLED` when `allocated_after == 0`
    /// and the strategy has zero open inventory and zero active orders.
    RecallCapital {
        request_id: RequestId,
        allocation_id: AutomationCapitalAllocationId,
        expected_version: u64,
        recall_amount_krw: QuoteAmount,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Bind an unassigned `ACTIVE` allocation (`session_id = None`) to a matching
    /// non-stopped automation session that has no prior unattributed order/fill history.
    BindAllocationSession {
        request_id: RequestId,
        allocation_id: AutomationCapitalAllocationId,
        expected_version: u64,
        session_id: AutomationSessionId,
    },
}

impl AutomationCapitalWrite {
    #[must_use]
    pub const fn request_id(&self) -> &RequestId {
        match self {
            Self::SetAccountCap { request_id, .. }
            | Self::AllocateCapital { request_id, .. }
            | Self::UpdateAllocation { request_id, .. }
            | Self::RecallCapital { request_id, .. }
            | Self::BindAllocationSession { request_id, .. } => request_id,
        }
    }

    #[must_use]
    pub const fn action(&self) -> AutomationCapitalWriteAction {
        match self {
            Self::SetAccountCap { .. } => AutomationCapitalWriteAction::SetAccountCap,
            Self::AllocateCapital { .. } => AutomationCapitalWriteAction::AllocateCapital,
            Self::UpdateAllocation { .. } => AutomationCapitalWriteAction::UpdateAllocation,
            Self::RecallCapital { .. } => AutomationCapitalWriteAction::RecallCapital,
            Self::BindAllocationSession { .. } => {
                AutomationCapitalWriteAction::BindAllocationSession
            }
        }
    }

    /// Validate stateless contract bounds (positive amounts, whole-second timestamps,
    /// note length, account identity format) fail-closed before touching SQLite.
    ///
    /// # Errors
    /// Rejects malformed account identities, non-positive caps, inverted windows,
    /// sub-second timestamps, or oversized operator notes.
    pub fn validate(&self) -> Result<(), LabError> {
        match self {
            Self::SetAccountCap {
                account_identity,
                mode,
                max_account_capital_krw,
                max_account_order_notional_krw,
                max_account_daily_notional_krw,
                max_account_asset_exposure_krw,
                max_account_daily_loss_krw,
                account_held_funds_krw,
                operator_note,
                ..
            } => validate_account_cap_bounds(
                account_identity,
                *mode,
                *max_account_capital_krw,
                *max_account_order_notional_krw,
                *max_account_daily_notional_krw,
                *max_account_asset_exposure_krw,
                *max_account_daily_loss_krw,
                *account_held_funds_krw,
                operator_note.as_deref(),
            ),
            Self::AllocateCapital {
                account_identity,
                mode,
                allocated_amount_krw,
                strategy_held_funds_krw,
                risk_limits,
                valid_from_utc,
                valid_until_utc,
                note,
                ..
            } => {
                validate_automation_account_identity(*mode, account_identity)?;
                validate_allocation_economics(
                    *allocated_amount_krw,
                    *strategy_held_funds_krw,
                    risk_limits,
                    *valid_from_utc,
                    *valid_until_utc,
                    note.as_deref(),
                )
            }
            Self::UpdateAllocation {
                expected_version,
                allocated_amount_krw,
                strategy_held_funds_krw,
                risk_limits,
                valid_from_utc,
                valid_until_utc,
                note,
                ..
            } => {
                require_nonzero_version(*expected_version, "updates")?;
                validate_allocation_economics(
                    *allocated_amount_krw,
                    *strategy_held_funds_krw,
                    risk_limits,
                    *valid_from_utc,
                    *valid_until_utc,
                    note.as_deref(),
                )
            }
            Self::RecallCapital {
                expected_version,
                recall_amount_krw,
                note,
                ..
            } => {
                require_nonzero_version(*expected_version, "recalls")?;
                if recall_amount_krw.get() <= Decimal::ZERO {
                    return Err(LabError::InvalidConfig(
                        "RECALL_AMOUNT_INVALID: recall_amount_krw must be strictly positive".into(),
                    ));
                }
                validate_optional_note(note.as_deref())
            }
            Self::BindAllocationSession {
                expected_version, ..
            } => require_nonzero_version(*expected_version, "binding"),
        }
    }
}

fn require_nonzero_version(expected_version: u64, context: &str) -> Result<(), LabError> {
    if expected_version == 0 {
        return Err(LabError::InvalidConfig(format!(
            "ALLOCATION_VERSION_INVALID: expected_version must be >= 1 for {context}"
        )));
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "validates all account-cap fields directly from the unpacked SetAccountCap variant"
)]
fn validate_account_cap_bounds(
    account_identity: &str,
    mode: AutomationSessionMode,
    max_account_capital_krw: QuoteAmount,
    max_account_order_notional_krw: QuoteAmount,
    max_account_daily_notional_krw: QuoteAmount,
    max_account_asset_exposure_krw: QuoteAmount,
    max_account_daily_loss_krw: QuoteAmount,
    account_held_funds_krw: QuoteAmount,
    operator_note: Option<&str>,
) -> Result<(), LabError> {
    validate_automation_account_identity(mode, account_identity)?;
    let positive = [
        max_account_capital_krw.get(),
        max_account_order_notional_krw.get(),
        max_account_daily_notional_krw.get(),
        max_account_asset_exposure_krw.get(),
        max_account_daily_loss_krw.get(),
    ];
    if positive.iter().any(|value| *value <= Decimal::ZERO) {
        return Err(LabError::InvalidConfig(
            "ACCOUNT_CAPITAL_CAP_INVALID: all account cap limits must be strictly positive".into(),
        ));
    }
    if max_account_order_notional_krw > max_account_daily_notional_krw {
        return Err(LabError::InvalidConfig(
            "ACCOUNT_CAPITAL_CAP_INVALID: max_account_order_notional_krw must not exceed max_account_daily_notional_krw"
                .into(),
        ));
    }
    if account_held_funds_krw.get() > max_account_capital_krw.get() {
        return Err(LabError::InvalidConfig(
            "ACCOUNT_HELD_FUNDS_EXCEEDS_CAP: account_held_funds_krw must not exceed max_account_capital_krw"
                .into(),
        ));
    }
    validate_optional_note(operator_note)
}

fn validate_allocation_economics(
    allocated_amount_krw: QuoteAmount,
    strategy_held_funds_krw: QuoteAmount,
    risk_limits: &AutomationStrategyRiskLimits,
    valid_from_utc: UtcTimestamp,
    valid_until_utc: UtcTimestamp,
    note: Option<&str>,
) -> Result<(), LabError> {
    if allocated_amount_krw.get() <= Decimal::ZERO {
        return Err(LabError::InvalidConfig(
            "ALLOCATION_AMOUNT_INVALID: allocated_amount_krw must be strictly positive".into(),
        ));
    }
    if strategy_held_funds_krw.get() > allocated_amount_krw.get() {
        return Err(LabError::InvalidConfig(
            "STRATEGY_HELD_FUNDS_EXCEEDS_ALLOCATION: strategy_held_funds_krw must not exceed allocated_amount_krw"
                .into(),
        ));
    }
    risk_limits.validate()?;
    for (name, timestamp) in [
        ("valid_from_utc", valid_from_utc),
        ("valid_until_utc", valid_until_utc),
    ] {
        if timestamp.0.timestamp_subsec_nanos() != 0 {
            return Err(LabError::InvalidConfig(format!(
                "ALLOCATION_TIMESTAMP_PRECISION: {name} must be whole seconds"
            )));
        }
    }
    if valid_from_utc >= valid_until_utc {
        return Err(LabError::InvalidConfig(
            "ALLOCATION_VALIDITY_RANGE_INVALID: valid_from_utc must be strictly before valid_until_utc"
                .into(),
        ));
    }
    validate_optional_note(note)?;
    Ok(())
}

fn validate_optional_note(note: Option<&str>) -> Result<(), LabError> {
    if let Some(note) = note
        && note.len() > 512
    {
        return Err(LabError::InvalidConfig(
            "CAPITAL_NOTE_TOO_LONG: note must not exceed 512 bytes".into(),
        ));
    }
    Ok(())
}

/// Typed response returned by [`AutomationCapitalWrite`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCapitalWriteResponse {
    pub receipt: AutomationCapitalWriteReceipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_cap: Option<AutomationAccountCapitalCapView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allocation: Option<AutomationStrategyCapitalAllocationView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<AutomationCapitalLedgerEvent>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn krw(value: i64) -> QuoteAmount {
        QuoteAmount::new(Decimal::from(value)).expect("valid krw")
    }

    #[test]
    fn capital_allocation_id_rejects_empty_and_unsafe_characters() {
        assert!(AutomationCapitalAllocationId::new("").is_err());
        assert!(AutomationCapitalAllocationId::new("alloc/bad").is_err());
        assert!(AutomationCapitalAllocationId::new("alloc_ok-1").is_ok());
    }

    #[test]
    fn set_account_cap_rejects_held_funds_above_cap_and_inverted_notional() {
        let valid_account = format!("live:upbit:{}", ContentHash::of_bytes(b"acct"));
        let bad_held = AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new("req-cap-1").expect("req"),
            account_identity: valid_account.clone(),
            mode: AutomationSessionMode::Live,
            expected_version: 0,
            max_account_capital_krw: krw(1_000_000),
            max_account_order_notional_krw: krw(200_000),
            max_account_daily_notional_krw: krw(500_000),
            max_account_asset_exposure_krw: krw(500_000),
            max_account_daily_loss_krw: krw(50_000),
            account_held_funds_krw: krw(1_000_001),
            operator_note: None,
        };
        assert!(bad_held.validate().is_err());

        let bad_notional = AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new("req-cap-2").expect("req"),
            account_identity: valid_account,
            mode: AutomationSessionMode::Live,
            expected_version: 0,
            max_account_capital_krw: krw(1_000_000),
            max_account_order_notional_krw: krw(600_000),
            max_account_daily_notional_krw: krw(500_000),
            max_account_asset_exposure_krw: krw(500_000),
            max_account_daily_loss_krw: krw(50_000),
            account_held_funds_krw: krw(100_000),
            operator_note: None,
        };
        assert!(bad_notional.validate().is_err());
    }
}
