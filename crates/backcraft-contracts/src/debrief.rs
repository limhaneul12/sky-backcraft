//! Exact persisted account and valuation evidence used by operational debriefs.

use super::{
    AssetQuantity, AutomationSessionId, AutomationSessionMode, ContentHash, LabError,
    ObservationId, PriceKrw, QuoteAmount, SignedAmount, UtcTimestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION: &str = "spot-lab-automation-daily-debrief-v1";

/// Why account equity could not be verified from a saved balance and its price evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DebriefEquityUnavailableReason {
    NoExactBoundaryObservation,
    StaleBalanceObservation,
    UnreconciledBalanceSnapshot,
    UnsupportedCurrencyUnit,
    MissingMark,
    StaleMark,
    NonBoundaryMark,
    AssetValuationMismatch,
}

/// The saved source used to value one currency balance in KRW.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DebriefEquityMarkBasis {
    QuoteCurrencyParity,
    ZeroBalance,
    FinalizedCandleClose,
}

/// Exact KRW valuation evidence for one currency in a persisted account snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DebriefEquityAssetEvidence {
    pub currency: String,
    /// Total free plus exchange-locked quantity, in `currency` units.
    pub quantity: AssetQuantity,
    pub mark_basis: Option<DebriefEquityMarkBasis>,
    pub mark_price_krw: Option<PriceKrw>,
    pub mark_close_at_utc: Option<UtcTimestamp>,
    pub mark_observation_id: Option<ObservationId>,
    pub mark_content_digest: Option<ContentHash>,
    pub value_krw: Option<QuoteAmount>,
    pub unavailable_reason: Option<DebriefEquityUnavailableReason>,
}

/// One immutable, account-scoped balance snapshot and its verified KRW valuation.
///
/// `equity_krw` is present only when the balance digest, every asset valuation, and the
/// exact Decimal sum have been verified by the storage owner. A missing value must carry
/// `unavailable_reason`; individual asset evidence remains available for diagnosis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DebriefEquityObservation {
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub snapshot_sequence: u64,
    pub observed_at_utc: UtcTimestamp,
    pub recorded_at_utc: UtcTimestamp,
    pub balances_digest: ContentHash,
    pub equity_krw: Option<QuoteAmount>,
    pub unavailable_reason: Option<DebriefEquityUnavailableReason>,
    pub assets: Vec<DebriefEquityAssetEvidence>,
}

/// Capture state for an operational KST daily debrief.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationDailyDebriefCompleteness {
    CompleteWithTrades,
    CompleteZeroTrades,
    PartialCutoff,
    NotCaptured,
}

/// Specific reason an operational debrief metric could not be supported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationDailyDebriefUnavailableReason {
    MissingOpeningEquityObservation,
    MissingCurrentEquityObservation,
    OpeningEquityObservationNotAtKstBoundary,
    EquityObservationIdentityMismatch,
    EquityObservationModeMismatch,
    EquityObservationAfterCutoff,
    EquityObservationUnverified,
    SessionAttributionUnavailable,
    SessionAttributionHasInheritedInventory,
    SessionAttributionHasUnresolvedOrdersOrFees,
    SessionFillAtKstBoundary,
    SessionBoundaryMarkMissing,
    SessionBoundaryMarkMismatch,
    AssetValuationMismatch,
    NoMatchingAlexandriaReceipt,
    /// The operator released part of the session's position: the app never
    /// sold it, so the day's P&L for that quantity has no exit price.
    PositionReleasedUnpriced,
}

/// Dashboard-ready operational daily debrief built only from persisted evidence.
///
/// Account equity change and session-attributed `PnL` are separate by design: account
/// deposits, manual trading, or assets outside the automation session can make them
/// differ. `source_digest` binds the immutable source facts represented by this report,
/// excluding the optional Alexandria receipt itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationDailyDebrief {
    pub schema_version: String,
    pub session_id: AutomationSessionId,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub kst_date: String,
    pub kst_day_start_utc: UtcTimestamp,
    pub kst_day_end_utc: UtcTimestamp,
    pub observed_until_utc: Option<UtcTimestamp>,
    pub missing_from_utc: Option<UtcTimestamp>,
    pub completeness: AutomationDailyDebriefCompleteness,
    pub source_digest: ContentHash,
    pub opening_equity_krw: Option<QuoteAmount>,
    pub observed_equity_krw: Option<QuoteAmount>,
    pub observed_equity_at_utc: Option<UtcTimestamp>,
    pub account_equity_change_krw: Option<SignedAmount>,
    pub intraday_realized_pnl_krw: Option<SignedAmount>,
    pub intraday_net_pnl_krw: Option<SignedAmount>,
    pub cumulative_session_net_pnl_krw: Option<SignedAmount>,
    pub session_mark_at_utc: Option<UtcTimestamp>,
    pub intraday_fees_krw: Option<QuoteAmount>,
    pub executed_fill_count: u64,
    pub late_received_fill_count: u64,
    pub balance_reconciliation_delta_krw: Option<SignedAmount>,
    pub balance_reconciled: Option<bool>,
    pub unavailable_reasons: Vec<AutomationDailyDebriefUnavailableReason>,
    pub alexandria_receipt: Option<AlexandriaDebriefReceipt>,
}

/// Operator-imported Alexandria receipt bound to one exact daily debrief snapshot.
///
/// Provider flags are independent observations. `None` means the provider did not
/// supply that evidence; it must not be interpreted as `false` or inferred from
/// another flag. `source_digest` identifies the local debrief facts, while
/// `note_content_hash` identifies the bytes stored by Alexandria.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlexandriaDebriefReceipt {
    pub mode: AutomationSessionMode,
    pub account_identity: String,
    pub kst_date: String,
    pub logical_key: String,
    pub source_digest: ContentHash,
    pub note_id: String,
    pub note_content_hash: ContentHash,
    pub canonical_identity_resolved: Option<bool>,
    pub source_readable: Option<bool>,
    pub indexed: Option<bool>,
    pub duplicate_safe: Option<bool>,
    pub vector_indexed: Option<bool>,
    pub graph_linked: Option<bool>,
    pub temporal_linked: Option<bool>,
    pub provider_verified_at_utc: Option<UtcTimestamp>,
    /// Time at which this receipt was read/imported into the local projection.
    pub observed_at_utc: UtcTimestamp,
}

impl AlexandriaDebriefReceipt {
    /// Validate the receipt's canonical key, scope syntax and observed times.
    ///
    /// # Errors
    /// Returns a configuration error for malformed identity/date/key or a provider
    /// verification timestamp that is later than the local readback time.
    pub fn validate(&self) -> Result<(), LabError> {
        let expected_key =
            alexandria_daily_debrief_logical_key(&self.account_identity, &self.kst_date)?;
        if self.logical_key != expected_key {
            return Err(LabError::InvalidConfig(
                "Alexandria debrief receipt logical_key does not match its account/date".into(),
            ));
        }
        if self.note_id.trim().is_empty()
            || self.note_id.trim() != self.note_id
            || self.note_id.len() > 256
        {
            return Err(LabError::InvalidConfig(
                "Alexandria debrief receipt note_id must be a non-empty canonical identifier"
                    .into(),
            ));
        }
        if self
            .provider_verified_at_utc
            .is_some_and(|verified_at| verified_at > self.observed_at_utc)
        {
            return Err(LabError::InvalidConfig(
                "Alexandria provider verification time is later than local receipt readback".into(),
            ));
        }
        Ok(())
    }
}

/// Build the deterministic logical note key shared by daily debrief producers and readers.
///
/// # Errors
/// Rejects a non-canonical account path segment or malformed KST date.
pub fn alexandria_daily_debrief_logical_key(
    account_identity: &str,
    kst_date: &str,
) -> Result<String, LabError> {
    if account_identity.trim().is_empty()
        || account_identity.trim() != account_identity
        || account_identity.len() > 128
        || !account_identity
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
        || matches!(account_identity, "." | "..")
    {
        return Err(LabError::InvalidConfig(
            "account_identity for Alexandria debrief key must be a canonical path segment of at most 128 bytes".into(),
        ));
    }

    let date = chrono::NaiveDate::parse_from_str(kst_date, "%Y-%m-%d").map_err(|error| {
        LabError::InvalidConfig(format!("kst_date '{kst_date}' must be YYYY-MM-DD: {error}"))
    })?;
    if date.format("%Y-%m-%d").to_string() != kst_date {
        return Err(LabError::InvalidConfig(
            "kst_date must use canonical zero-padded YYYY-MM-DD".into(),
        ));
    }
    Ok(format!(
        "backcraft/daily-debrief/{account_identity}/{kst_date}"
    ))
}
