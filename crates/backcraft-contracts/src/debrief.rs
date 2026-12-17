//! Exact persisted account and valuation evidence used by operational debriefs.

use super::{
    AssetQuantity, AutomationSessionId, AutomationSessionMode, ContentHash, LabError, MarketId,
    ObservationId, PriceKrw, QuoteAmount, SignedAmount, UtcTimestamp,
};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION: &str = "spot-lab-automation-daily-debrief-v1";
pub const AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION: &str =
    "spot-lab-automation-account-daily-settlement-v1";

/// Version boundary for daily debrief and settlement `source_digest` calculations.
///
/// Migration `0031` persisted `receipt_sequence` and `receipt_order_inferred` on fills,
/// changing the canonical fill projection for dates that contain fills. This version
/// boundary lets readers distinguish pre-0031 historical receipts without rewriting them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DebriefSourceDigestVersion {
    /// Legacy pre-migration-0031 fill projection (no `receipt_sequence` / `receipt_order_inferred`,
    /// sorted by `(stored_trade_time_utc, trade_uuid)`).
    PreV31FillOrder,
    /// Post-migration-0031 per-session fill projection ordered by `execution_order()`.
    V31ReceiptSequence,
    /// Bounded streaming per-session KST-day projection for sessions exceeding snapshot caps.
    BoundedV1,
    /// Account-level composite settlement binding all sessions, equity observations, and external flows.
    AccountCompositeV1,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde's skip_serializing_if predicate requires a borrowed argument"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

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
    /// A saved receipt for this `(account_identity, mode, kst_date)` matches the legacy
    /// pre-migration-0031 fill projection (without `receipt_sequence`) rather than the
    /// post-0031 digest. The historical receipt is preserved untouched and fails closed.
    AlexandriaReceiptPreV31DigestBoundary,
    /// A saved receipt for this `(account_identity, mode, kst_date)` does not bind every
    /// session on the account for that day, so it cannot verify this debrief or settlement.
    AlexandriaReceiptPartialSessionCoverage,
    /// Non-strategy valuation could not be computed independently because a held or flowed
    /// non-KRW currency lacked a verified opening or closing mark.
    NonStrategyAssetMarkMissing,
    /// Opening account asset balance is smaller than the sum of session opening holdings or
    /// would underflow after acknowledged external flows.
    NonStrategyPositionUnderflow,
    /// Acknowledged external flow evidence for `(opening_snapshot_sequence, observed_snapshot_sequence]`
    /// is missing or unverifiable.
    ExternalFlowEvidenceUnavailable,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_digest_version: Option<DebriefSourceDigestVersion>,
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
    #[serde(default, skip_serializing_if = "is_false")]
    pub amendment_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_verified_source_digest: Option<ContentHash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_alexandria_receipt: Option<AlexandriaDebriefReceipt>,
}

/// Per-session source digest entry bound inside a composite Alexandria receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlexandriaSessionDigest {
    pub session_id: AutomationSessionId,
    pub source_digest: ContentHash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_digest_version: Option<DebriefSourceDigestVersion>,
}

/// Operator-imported Alexandria receipt bound to one exact daily debrief or composite settlement.
///
/// Provider flags are independent observations. `None` means the provider did not
/// supply that evidence; it must not be interpreted as `false` or inferred from
/// another flag. `source_digest` identifies the local debrief or composite settlement
/// facts, while `note_content_hash` identifies the bytes stored by Alexandria.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AlexandriaDebriefReceipt {
    pub mode: AutomationSessionMode,
    pub account_identity: String,
    pub kst_date: String,
    pub logical_key: String,
    pub source_digest: ContentHash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_digest_version: Option<DebriefSourceDigestVersion>,
    /// Canonical ascending `(session_id, source_digest)` bindings covering every session
    /// of `(mode, account_identity, kst_date)` for composite settlement receipts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_digests: Vec<AlexandriaSessionDigest>,
    /// Optional prior `source_digest` superseded when a late fill produces an amended revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_source_digest: Option<ContentHash>,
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
    /// Validate the receipt's canonical key, scope syntax, session digest ordering, and clocks.
    ///
    /// # Errors
    /// Returns a configuration error for malformed identity/date/key, non-canonical or duplicate
    /// `session_digests`, self-superseding `supersedes_source_digest`, or a provider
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
        for pair in self.session_digests.windows(2) {
            if pair[0].session_id.as_str() >= pair[1].session_id.as_str() {
                return Err(LabError::InvalidConfig(
                    "Alexandria debrief receipt session_digests must have unique session_ids in canonical ascending order".into(),
                ));
            }
        }
        if self.supersedes_source_digest.as_ref() == Some(&self.source_digest) {
            return Err(LabError::InvalidConfig(
                "Alexandria debrief receipt supersedes_source_digest must differ from source_digest"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// Net acknowledged external non-KRW coin flow for one currency in a KST settlement window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AccountExternalAssetFlow {
    pub currency: String,
    pub quantity: SignedAmount,
    /// KRW value summed at each acknowledgement's finalized mark (`V_ext_asset(c)`).
    pub value_krw: SignedAmount,
}

/// Net acknowledged external KRW and coin flows over `(opening_snapshot_sequence, observed_snapshot_sequence]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AccountExternalFlowEvidence {
    pub krw_flow_krw: SignedAmount,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asset_flows: Vec<AccountExternalAssetFlow>,
    pub net_external_flows_krw: SignedAmount,
    pub acknowledgement_count: u32,
}

impl AccountExternalFlowEvidence {
    /// Zero external flows (canonical for `MOCK` or a `LIVE` window with no acknowledgements).
    ///
    /// # Errors
    /// Infallible in practice; returns `LabError` only if `SignedAmount::new(0)` fails.
    pub fn zero() -> Result<Self, LabError> {
        let zero = SignedAmount::new(Decimal::ZERO)?;
        Ok(Self {
            krw_flow_krw: zero,
            asset_flows: Vec::new(),
            net_external_flows_krw: zero,
            acknowledgement_count: 0,
        })
    }

    /// Validate canonical non-KRW currency sorting, uniqueness, and exact KRW sum conservation.
    ///
    /// # Errors
    /// Rejects KRW inside `asset_flows`, unsorted/duplicate currencies, or a mismatched net total.
    pub fn validate(&self) -> Result<(), LabError> {
        let mut expected_net = self.krw_flow_krw.get();
        let mut previous: Option<&str> = None;
        for asset in &self.asset_flows {
            if asset.currency.trim().is_empty()
                || asset.currency.trim() != asset.currency
                || asset.currency == "KRW"
            {
                return Err(LabError::InvalidConfig(
                    "external asset flow currency must be a canonical non-KRW code".into(),
                ));
            }
            if previous.is_some_and(|prev| prev >= asset.currency.as_str()) {
                return Err(LabError::InvalidConfig(
                    "external asset flows must be unique and sorted by currency".into(),
                ));
            }
            previous = Some(asset.currency.as_str());
            expected_net = expected_net
                .checked_add(asset.value_krw.get())
                .ok_or_else(|| {
                    LabError::AccountingInvariant("external flow sum overflow".into())
                })?;
        }
        if expected_net != self.net_external_flows_krw.get() {
            return Err(LabError::AccountingInvariant(
                "external flow net_external_flows_krw does not equal KRW plus asset flow values"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// Per-session attributed daily settlement slice inside [`AutomationAccountDailySettlement`].
///
/// Contains only this session's own attributed `PnL`, fees, fill counts, and `source_digest` —
/// whole-account equity changes and sibling `PnL` are never copied onto individual sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionDailySettlementItem {
    pub session_id: AutomationSessionId,
    pub market: MarketId,
    pub source_digest: ContentHash,
    pub source_digest_version: DebriefSourceDigestVersion,
    pub bounded_fallback_used: bool,
    pub opening_strategy_quantity: Option<AssetQuantity>,
    pub intraday_realized_pnl_krw: Option<SignedAmount>,
    pub intraday_net_pnl_krw: Option<SignedAmount>,
    pub cumulative_session_net_pnl_krw: Option<SignedAmount>,
    pub session_mark_at_utc: Option<UtcTimestamp>,
    pub intraday_fees_krw: Option<QuoteAmount>,
    pub executed_fill_count: u64,
    pub late_received_fill_count: u64,
    pub unavailable_reasons: Vec<AutomationDailyDebriefUnavailableReason>,
}

/// Account-level composite KST `[00:00, next 00:00)` daily settlement with independent
/// 4-way equity decomposition and multi-session Alexandria receipt verification.
///
/// `account_equity_change_krw` is decomposed into four independently computed components:
/// 1. `strategy_net_pnl_total_krw`: exact sum of session-attributed `intraday_net_pnl_krw`.
/// 2. `net_external_flows_krw`: exact net acknowledged external KRW + coin flows.
/// 3. `non_strategy_valuation_delta_krw`: opening user-held quantities plus acknowledged external
///    coin flows re-marked to closing prices (never derived by subtracting from closing equity).
/// 4. `reconciliation_residual_krw`: `account_equity_change - (1 + 2 + 3)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountDailySettlement {
    pub schema_version: String,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub kst_date: String,
    pub kst_day_start_utc: UtcTimestamp,
    pub kst_day_end_utc: UtcTimestamp,
    pub observed_until_utc: Option<UtcTimestamp>,
    pub missing_from_utc: Option<UtcTimestamp>,
    pub completeness: AutomationDailyDebriefCompleteness,
    pub source_digest: ContentHash,
    pub source_digest_version: DebriefSourceDigestVersion,
    pub opening_equity_krw: Option<QuoteAmount>,
    pub observed_equity_krw: Option<QuoteAmount>,
    pub observed_equity_at_utc: Option<UtcTimestamp>,
    pub account_equity_change_krw: Option<SignedAmount>,
    pub strategy_net_pnl_total_krw: Option<SignedAmount>,
    pub strategy_realized_pnl_total_krw: Option<SignedAmount>,
    pub strategy_fees_total_krw: Option<QuoteAmount>,
    pub net_external_flows_krw: Option<SignedAmount>,
    pub non_strategy_valuation_delta_krw: Option<SignedAmount>,
    pub reconciliation_residual_krw: Option<SignedAmount>,
    pub balance_reconciled: Option<bool>,
    pub executed_fill_count: u64,
    pub late_received_fill_count: u64,
    pub sessions: Vec<AutomationSessionDailySettlementItem>,
    pub unavailable_reasons: Vec<AutomationDailyDebriefUnavailableReason>,
    pub alexandria_receipt: Option<AlexandriaDebriefReceipt>,
    pub amendment_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_verified_source_digest: Option<ContentHash>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_alexandria_receipt: Option<AlexandriaDebriefReceipt>,
}

/// Result returned after verifying and importing an Alexandria daily debrief receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DebriefReceiptImportResult {
    pub stored: bool,
    pub logical_key: String,
    pub source_digest: ContentHash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_digest_version: Option<DebriefSourceDigestVersion>,
    pub session_count: u64,
}

/// Validate that an automation `account_identity` matches its declared `mode`.
///
/// # Errors
/// Returns `InvalidConfig` if a `MOCK` identity is not `"mock:upbit-default"` or a `LIVE`
/// identity is not `"live:upbit:<64 lowercase hex>"`.
pub fn validate_automation_account_identity(
    mode: AutomationSessionMode,
    identity: &str,
) -> Result<(), LabError> {
    let valid = match mode {
        AutomationSessionMode::Mock => identity == "mock:upbit-default",
        AutomationSessionMode::Live => {
            identity
                .strip_prefix("live:upbit:")
                .is_some_and(|fingerprint| {
                    fingerprint.len() == 64
                        && fingerprint
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                })
        }
    };
    if valid {
        Ok(())
    } else {
        Err(LabError::InvalidConfig(
            "automation account identity does not match the selected venue mode: MOCK is \
             \"mock:upbit-default\", LIVE is \"live:upbit:<64 lowercase hex>\" (read it from \
             an existing session's account_identity via automation_session_query get)"
                .into(),
        ))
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
