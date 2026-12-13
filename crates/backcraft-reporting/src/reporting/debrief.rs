//! Pure operational debrief and account-level composite daily settlement projections.

use super::automation_review;
use super::metrics::{kst_day_utc_bounds, utc_to_kst_date_string};
use backcraft_contracts::{
    AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION, AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION,
    AccountExternalFlowEvidence, AlexandriaDebriefReceipt, AlexandriaSessionDigest, AssetQuantity,
    AutomationAccountDailySettlement, AutomationDailyDebrief, AutomationDailyDebriefCompleteness,
    AutomationDailyDebriefUnavailableReason as Unavailable, AutomationReviewFee,
    AutomationReviewFill, AutomationReviewOrder, AutomationReviewSnapshot,
    AutomationSessionDailySettlementItem, AutomationSessionId, AutomationSessionMode,
    AutomationSide, CandleObservation, ContentHash, DebriefEquityAssetEvidence,
    DebriefEquityMarkBasis, DebriefEquityObservation, DebriefEquityUnavailableReason,
    DebriefSourceDigestVersion, LabError, MarketId, QuoteAmount, SignedAmount, UtcTimestamp,
    alexandria_daily_debrief_logical_key,
};
use rust_decimal::Decimal;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

struct DailySourceDigestInput<'a> {
    snapshot: &'a AutomationReviewSnapshot,
    account_identity: &'a str,
    kst_date: &'a str,
    start: UtcTimestamp,
    end: UtcTimestamp,
    economic_cutoff: UtcTimestamp,
    receipt_cutoff: UtcTimestamp,
    include_end: bool,
    opening: Option<&'a DebriefEquityObservation>,
    current: Option<&'a DebriefEquityObservation>,
    start_mark: Option<&'a CandleObservation>,
    end_mark: Option<&'a CandleObservation>,
}

struct ObservedUntilInput<'a> {
    snapshot: &'a AutomationReviewSnapshot,
    fills: &'a [&'a AutomationReviewFill],
    opening: Option<&'a DebriefEquityObservation>,
    current: Option<&'a DebriefEquityObservation>,
    start_utc: UtcTimestamp,
    end_utc: UtcTimestamp,
    receipt_cutoff_utc: UtcTimestamp,
    economic_cutoff_utc: UtcTimestamp,
}

#[derive(Serialize)]
struct DailySourceProjection<'a> {
    schema_version: &'static str,
    session_id: &'a backcraft_contracts::AutomationSessionId,
    mode: AutomationSessionMode,
    account_identity: &'a str,
    kst_date: &'a str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    economic_cutoff_utc: UtcTimestamp,
    orders: Vec<&'a AutomationReviewOrder>,
    fills: Vec<&'a AutomationReviewFill>,
    fee_accruals: Vec<&'a AutomationReviewFee>,
    opening_inventory: &'a Option<backcraft_contracts::AutomationReviewOpeningInventory>,
    start_mark: Option<&'a CandleObservation>,
    end_mark: Option<&'a CandleObservation>,
    opening_equity: Option<&'a DebriefEquityObservation>,
    current_equity: Option<&'a DebriefEquityObservation>,
}

const BOUNDED_AUTOMATION_DAILY_DEBRIEF_DIGEST_VERSION: &str =
    "spot-lab-automation-daily-debrief-bounded-v1";

/// Bounded, pre-folded KST-day inputs used when a long session exceeds whole-session snapshot caps.
#[derive(Debug, Clone)]
pub struct BoundedDailyDebriefSource {
    pub session_id: AutomationSessionId,
    pub mode: AutomationSessionMode,
    pub market: MarketId,
    pub accounting_cutoff_utc: UtcTimestamp,
    pub accounting: automation_review::DailyAccountingProjection,
    pub opening_strategy_quantity: Option<AssetQuantity>,
    pub executed_fill_count: u64,
    pub late_received_fill_count: u64,
    pub latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    pub observed_until_utc: Option<UtcTimestamp>,
    pub has_daily_evidence: bool,
    pub facts_digest: ContentHash,
    pub opening_inventory: Option<backcraft_contracts::AutomationReviewOpeningInventory>,
    pub start_mark: Option<CandleObservation>,
    pub end_mark: Option<CandleObservation>,
}

/// Account-wide sibling context passed into per-session debriefs so composite receipts
/// never mask uncovered sibling sessions.
#[derive(Debug, Clone, Copy)]
pub struct AccountReceiptMatchContext<'a> {
    pub account_settlement_digest: &'a ContentHash,
    pub account_session_digests: &'a [AlexandriaSessionDigest],
}

/// One session's persisted evidence for account-level KST daily settlement.
#[derive(Debug, Clone, Copy)]
pub enum AccountDailySettlementSessionInput<'a> {
    Full(&'a AutomationReviewSnapshot),
    Bounded(&'a BoundedDailyDebriefSource),
}

impl AccountDailySettlementSessionInput<'_> {
    fn session_id(&self) -> &AutomationSessionId {
        match self {
            Self::Full(snapshot) => &snapshot.session.session_id,
            Self::Bounded(bounded) => &bounded.session_id,
        }
    }

    fn mode(&self) -> AutomationSessionMode {
        match self {
            Self::Full(snapshot) => snapshot.session.mode,
            Self::Bounded(bounded) => bounded.mode,
        }
    }
}

/// Owned per-session daily evidence loaded from storage before pure reporting projection.
#[derive(Debug, Clone)]
pub enum OwnedDailySettlementSession {
    Full(Box<AutomationReviewSnapshot>),
    Bounded(Box<BoundedDailyDebriefSource>),
}

impl OwnedDailySettlementSession {
    #[must_use]
    pub fn as_input(&self) -> AccountDailySettlementSessionInput<'_> {
        match self {
            Self::Full(snapshot) => AccountDailySettlementSessionInput::Full(snapshot),
            Self::Bounded(bounded) => AccountDailySettlementSessionInput::Bounded(bounded),
        }
    }
}

/// Owned account-level daily settlement inputs loaded on the storage owner thread and
/// projected purely on the bounded review worker.
#[derive(Debug, Clone)]
pub struct OwnedAccountDailySettlementInputs {
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub kst_date: String,
    pub observed_at_utc: UtcTimestamp,
    pub opening_equity: Option<DebriefEquityObservation>,
    pub observed_equity: Option<DebriefEquityObservation>,
    pub external_flows: Option<AccountExternalFlowEvidence>,
    pub sessions: Vec<OwnedDailySettlementSession>,
    pub day_receipt: Option<AlexandriaDebriefReceipt>,
    pub has_persisted_account_activity: bool,
}

impl OwnedAccountDailySettlementInputs {
    /// Project these loaded inputs into an [`AutomationAccountDailySettlement`].
    ///
    /// When `override_receipt` is `Some(receipt)`, evaluates receipt matching against that
    /// candidate instead of `self.day_receipt`.
    ///
    /// # Errors
    /// Propagates validation and exact-decimal accounting errors from [`project_account_daily_settlement`].
    pub fn project(
        &self,
        override_receipt: Option<Option<&AlexandriaDebriefReceipt>>,
    ) -> Result<AutomationAccountDailySettlement, LabError> {
        let session_refs = self
            .sessions
            .iter()
            .map(OwnedDailySettlementSession::as_input)
            .collect::<Vec<_>>();
        let receipt = match override_receipt {
            Some(candidate) => candidate,
            None => self.day_receipt.as_ref(),
        };
        project_account_daily_settlement(&AccountDailySettlementInput {
            account_identity: &self.account_identity,
            mode: self.mode,
            kst_date: &self.kst_date,
            observed_at_utc: self.observed_at_utc,
            opening_equity: self.opening_equity.as_ref(),
            observed_equity: self.observed_equity.as_ref(),
            external_flows: self.external_flows.as_ref(),
            sessions: &session_refs,
            alexandria_receipt: receipt,
        })
    }
}

/// Persisted inputs for building one account-level composite KST daily settlement.
#[derive(Debug, Clone, Copy)]
pub struct AccountDailySettlementInput<'a> {
    pub account_identity: &'a str,
    pub mode: AutomationSessionMode,
    pub kst_date: &'a str,
    pub observed_at_utc: UtcTimestamp,
    pub opening_equity: Option<&'a DebriefEquityObservation>,
    pub observed_equity: Option<&'a DebriefEquityObservation>,
    pub external_flows: Option<&'a AccountExternalFlowEvidence>,
    pub sessions: &'a [AccountDailySettlementSessionInput<'a>],
    pub alexandria_receipt: Option<&'a AlexandriaDebriefReceipt>,
}

#[derive(Serialize)]
struct BoundedDailySourceProjection<'a> {
    schema_version: &'static str,
    session_id: &'a AutomationSessionId,
    mode: AutomationSessionMode,
    account_identity: &'a str,
    kst_date: &'a str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    economic_cutoff_utc: UtcTimestamp,
    facts_digest: &'a ContentHash,
    opening_inventory: &'a Option<backcraft_contracts::AutomationReviewOpeningInventory>,
    start_mark: Option<&'a CandleObservation>,
    end_mark: Option<&'a CandleObservation>,
    opening_equity: Option<&'a DebriefEquityObservation>,
    current_equity: Option<&'a DebriefEquityObservation>,
}

#[derive(Serialize)]
struct AccountDailySettlementSourceProjection<'a> {
    schema_version: &'static str,
    source_digest_version: DebriefSourceDigestVersion,
    mode: AutomationSessionMode,
    account_identity: &'a str,
    kst_date: &'a str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    opening_equity: Option<&'a DebriefEquityObservation>,
    observed_equity: Option<&'a DebriefEquityObservation>,
    external_flows: Option<&'a AccountExternalFlowEvidence>,
    session_digests: &'a [AlexandriaSessionDigest],
}

struct FinalizeDebriefInput<'a> {
    session_id: &'a AutomationSessionId,
    account_identity: &'a str,
    mode: AutomationSessionMode,
    kst_date: &'a str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    logical_key: &'a str,
    historical_day: bool,
    opening_valid: Option<&'a DebriefEquityObservation>,
    current_valid: Option<&'a DebriefEquityObservation>,
    accounting: automation_review::DailyAccountingProjection,
    executed_fill_count: u64,
    late_received_fill_count: u64,
    latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    source_digest: ContentHash,
    source_digest_version: DebriefSourceDigestVersion,
    legacy_pre_v31_digest: Option<ContentHash>,
    observed_until_utc: Option<UtcTimestamp>,
    has_daily_evidence: bool,
    alexandria_receipt: Option<&'a AlexandriaDebriefReceipt>,
    account_context: Option<AccountReceiptMatchContext<'a>>,
    unavailable_reasons: Vec<Unavailable>,
}

/// Validate one equity observation against the debrief boundary contract without mutating state.
#[must_use]
pub fn is_valid_debrief_equity_observation(
    observation: &DebriefEquityObservation,
    account_identity: &str,
    mode: AutomationSessionMode,
    cutoff_utc: UtcTimestamp,
    exact_at: Option<UtcTimestamp>,
    min_observed_at: Option<UtcTimestamp>,
) -> bool {
    validate_equity_observation(observation, account_identity, mode, cutoff_utc, exact_at).is_ok()
        && min_observed_at.is_none_or(|min_time| observation.observed_at_utc >= min_time)
}

/// Build the latest operational KST-day debrief using only caller-supplied snapshot facts.
///
/// The current report window ends at the latest valid account-equity observation when one
/// exists, otherwise at `observed_at_utc`. The KST date is the local day containing that
/// explicit cutoff. Fill membership uses economic trade time in `[day_start, day_end)`;
/// a receipt exactly at the cutoff is included.
///
/// # Errors
/// Rejects a malformed account identity/date, invalid saved review snapshot, or exact
/// decimal overflow. Missing or unverifiable evidence is returned as explicit null metrics.
pub fn project_automation_debrief(
    snapshot: &AutomationReviewSnapshot,
    account_identity: &str,
    kst_date: &str,
    observed_at_utc: UtcTimestamp,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
) -> Result<AutomationDailyDebrief, LabError> {
    project_automation_debrief_with_context(
        snapshot,
        account_identity,
        kst_date,
        observed_at_utc,
        opening_equity,
        current_equity,
        alexandria_receipt,
        None,
    )
}

/// Build an operational KST-day debrief while enforcing multi-session composite receipt
/// completeness against sibling sessions on `(account_identity, mode, kst_date)`.
///
/// # Errors
/// Rejects malformed identity/date, invalid saved review snapshot, invalid receipt metadata,
/// or exact decimal overflow.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors project_automation_debrief with optional account-wide sibling receipt context"
)]
pub fn project_automation_debrief_with_context(
    snapshot: &AutomationReviewSnapshot,
    account_identity: &str,
    kst_date: &str,
    observed_at_utc: UtcTimestamp,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
    account_context: Option<AccountReceiptMatchContext<'_>>,
) -> Result<AutomationDailyDebrief, LabError> {
    let current_kst_date = utc_to_kst_date_string(observed_at_utc)?;
    let (kst_day_start_utc, kst_day_end_utc) = kst_day_utc_bounds(kst_date)?;
    let logical_key = alexandria_daily_debrief_logical_key(account_identity, kst_date)?;
    let historical_day = kst_date != current_kst_date;
    let (opening_valid, current_valid, unavailable_reasons) = validate_debrief_equity_pair(
        account_identity,
        snapshot.session.mode,
        kst_day_start_utc,
        kst_day_end_utc,
        observed_at_utc,
        historical_day,
        opening_equity,
        current_equity,
    );
    let projected = project_snapshot_session_slice(
        snapshot,
        account_identity,
        kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        observed_at_utc,
        historical_day,
        opening_equity,
        current_equity,
        opening_valid,
        current_valid,
    )?;
    finalize_daily_debrief(FinalizeDebriefInput {
        session_id: &snapshot.session.session_id,
        account_identity,
        mode: snapshot.session.mode,
        kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        logical_key: &logical_key,
        historical_day,
        opening_valid,
        current_valid,
        accounting: projected.accounting,
        executed_fill_count: projected.executed_fill_count,
        late_received_fill_count: projected.late_received_fill_count,
        latest_late_fill_recorded_at_utc: projected.latest_late_fill_recorded_at_utc,
        source_digest: projected.source_digest,
        source_digest_version: projected.source_digest_version,
        legacy_pre_v31_digest: projected.legacy_pre_v31_digest,
        observed_until_utc: projected.observed_until_utc,
        has_daily_evidence: projected.has_daily_evidence,
        alexandria_receipt,
        account_context,
        unavailable_reasons,
    })
}

/// Build an operational KST-day debrief from bounded, pre-folded KST-day facts when the
/// whole-session snapshot exceeds its fact or byte ceiling.
///
/// Shares exact equity validation, reconciliation, completeness, and unavailable-reason
/// rules with [`project_automation_debrief`], never turning a resource limit into a
/// synthetic zero-trade day.
///
/// # Errors
/// Rejects malformed identity/date, invalid receipt metadata, or exact decimal overflow.
pub fn project_bounded_automation_debrief(
    bounded: &BoundedDailyDebriefSource,
    account_identity: &str,
    kst_date: &str,
    observed_at_utc: UtcTimestamp,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
) -> Result<AutomationDailyDebrief, LabError> {
    project_bounded_automation_debrief_with_context(
        bounded,
        account_identity,
        kst_date,
        observed_at_utc,
        opening_equity,
        current_equity,
        alexandria_receipt,
        None,
    )
}

/// Build a bounded operational KST-day debrief while enforcing multi-session composite receipt
/// completeness against sibling sessions on `(account_identity, mode, kst_date)`.
///
/// # Errors
/// Rejects malformed identity/date, invalid receipt metadata, or exact decimal overflow.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors project_bounded_automation_debrief with optional account-wide sibling receipt context"
)]
pub fn project_bounded_automation_debrief_with_context(
    bounded: &BoundedDailyDebriefSource,
    account_identity: &str,
    kst_date: &str,
    observed_at_utc: UtcTimestamp,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
    account_context: Option<AccountReceiptMatchContext<'_>>,
) -> Result<AutomationDailyDebrief, LabError> {
    let current_kst_date = utc_to_kst_date_string(observed_at_utc)?;
    let (kst_day_start_utc, kst_day_end_utc) = kst_day_utc_bounds(kst_date)?;
    let logical_key = alexandria_daily_debrief_logical_key(account_identity, kst_date)?;
    let historical_day = kst_date != current_kst_date;
    let (opening_valid, current_valid, unavailable_reasons) = validate_debrief_equity_pair(
        account_identity,
        bounded.mode,
        kst_day_start_utc,
        kst_day_end_utc,
        observed_at_utc,
        historical_day,
        opening_equity,
        current_equity,
    );
    let projected = project_bounded_session_slice(
        bounded,
        account_identity,
        kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        observed_at_utc,
        opening_equity,
        current_equity,
        opening_valid,
        current_valid,
    )?;
    finalize_daily_debrief(FinalizeDebriefInput {
        session_id: &bounded.session_id,
        account_identity,
        mode: bounded.mode,
        kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        logical_key: &logical_key,
        historical_day,
        opening_valid,
        current_valid,
        accounting: projected.accounting,
        executed_fill_count: projected.executed_fill_count,
        late_received_fill_count: projected.late_received_fill_count,
        latest_late_fill_recorded_at_utc: projected.latest_late_fill_recorded_at_utc,
        source_digest: projected.source_digest,
        source_digest_version: projected.source_digest_version,
        legacy_pre_v31_digest: projected.legacy_pre_v31_digest,
        observed_until_utc: projected.observed_until_utc,
        has_daily_evidence: projected.has_daily_evidence,
        alexandria_receipt,
        account_context,
        unavailable_reasons,
    })
}

/// Build an account-level composite KST `[00:00, next 00:00)` daily settlement across all
/// sessions of `(account_identity, mode)` with independent 4-way equity decomposition and
/// composite Alexandria receipt binding.
///
/// # Errors
/// Rejects malformed identity/date, duplicate or wrong-mode sessions, invalid external flows,
/// invalid receipt metadata, or exact decimal overflow.
#[expect(
    clippy::too_many_lines,
    reason = "binds KST boundary equity, every session slice, independent 4-way decomposition, and composite receipt verification atomically"
)]
pub fn project_account_daily_settlement(
    input: &AccountDailySettlementInput<'_>,
) -> Result<AutomationAccountDailySettlement, LabError> {
    let current_kst_date = utc_to_kst_date_string(input.observed_at_utc)?;
    let (kst_day_start_utc, kst_day_end_utc) = kst_day_utc_bounds(input.kst_date)?;
    let logical_key = alexandria_daily_debrief_logical_key(input.account_identity, input.kst_date)?;
    let historical_day = input.kst_date != current_kst_date;

    let (opening_valid, current_valid, mut unavailable_reasons) = validate_debrief_equity_pair(
        input.account_identity,
        input.mode,
        kst_day_start_utc,
        kst_day_end_utc,
        input.observed_at_utc,
        historical_day,
        input.opening_equity,
        input.observed_equity,
    );

    let mut ordered_sessions = input.sessions.to_vec();
    ordered_sessions
        .sort_by(|left, right| left.session_id().as_str().cmp(right.session_id().as_str()));
    for pair in ordered_sessions.windows(2) {
        if pair[0].session_id() == pair[1].session_id() {
            return Err(LabError::InvalidConfig(
                "duplicate session_id in account daily settlement input".into(),
            ));
        }
    }
    for session in &ordered_sessions {
        if session.mode() != input.mode {
            return Err(LabError::InvalidConfig(
                "account daily settlement session mode does not match account mode".into(),
            ));
        }
    }

    let mut items = Vec::with_capacity(ordered_sessions.len());
    let mut session_digests = Vec::with_capacity(ordered_sessions.len());
    let mut legacy_session_digests = Vec::with_capacity(ordered_sessions.len());
    let mut any_legacy_diff = false;
    let mut executed_fill_count = 0_u64;
    let mut late_received_fill_count = 0_u64;
    let mut latest_late_fill_recorded_at_utc: Option<UtcTimestamp> = None;
    let mut observed_until_utc = opening_valid
        .into_iter()
        .chain(current_valid)
        .map(|obs| obs.observed_at_utc)
        .filter(|time| *time <= input.observed_at_utc)
        .max();
    let mut has_daily_evidence = opening_valid.is_some() || current_valid.is_some();
    let mut all_sessions_boundary_exact = true;

    for session in ordered_sessions {
        let (projected, market, bounded_fallback_used, session_id) = match session {
            AccountDailySettlementSessionInput::Full(snapshot) => (
                project_snapshot_session_slice(
                    snapshot,
                    input.account_identity,
                    input.kst_date,
                    kst_day_start_utc,
                    kst_day_end_utc,
                    input.observed_at_utc,
                    historical_day,
                    input.opening_equity,
                    input.observed_equity,
                    opening_valid,
                    current_valid,
                )?,
                snapshot.session.market.clone(),
                false,
                snapshot.session.session_id.clone(),
            ),
            AccountDailySettlementSessionInput::Bounded(bounded) => (
                project_bounded_session_slice(
                    bounded,
                    input.account_identity,
                    input.kst_date,
                    kst_day_start_utc,
                    kst_day_end_utc,
                    input.observed_at_utc,
                    input.opening_equity,
                    input.observed_equity,
                    opening_valid,
                    current_valid,
                )?,
                bounded.market.clone(),
                true,
                bounded.session_id.clone(),
            ),
        };

        let metrics = derive_session_accounting_metrics(projected.accounting)?;
        for reason in &metrics.unavailable_reasons {
            push_reason(&mut unavailable_reasons, *reason);
        }
        all_sessions_boundary_exact &= !matches!(
            projected.accounting.unavailable_reason,
            Some("UNRECONCILED_ORDER_OR_FILL_COVERAGE" | "FILL_RECEIPT_ORDER_UNCERTAIN")
        ) && !projected.accounting.fill_at_start_boundary;
        executed_fill_count = executed_fill_count
            .checked_add(projected.executed_fill_count)
            .ok_or_else(|| {
                LabError::ResourceLimit("account settlement executed fill count overflow".into())
            })?;
        late_received_fill_count = late_received_fill_count
            .checked_add(projected.late_received_fill_count)
            .ok_or_else(|| {
                LabError::ResourceLimit("account settlement late fill count overflow".into())
            })?;
        latest_late_fill_recorded_at_utc = max_timestamp(
            latest_late_fill_recorded_at_utc,
            projected.latest_late_fill_recorded_at_utc,
        );
        observed_until_utc = max_timestamp(observed_until_utc, projected.observed_until_utc);
        has_daily_evidence |= projected.has_daily_evidence;

        session_digests.push(AlexandriaSessionDigest {
            session_id: session_id.clone(),
            source_digest: projected.source_digest.clone(),
            source_digest_version: Some(projected.source_digest_version),
        });
        if let Some(legacy_digest) = projected.legacy_pre_v31_digest {
            any_legacy_diff = true;
            legacy_session_digests.push(AlexandriaSessionDigest {
                session_id: session_id.clone(),
                source_digest: legacy_digest,
                source_digest_version: Some(DebriefSourceDigestVersion::PreV31FillOrder),
            });
        } else {
            legacy_session_digests.push(AlexandriaSessionDigest {
                session_id: session_id.clone(),
                source_digest: projected.source_digest.clone(),
                source_digest_version: Some(projected.source_digest_version),
            });
        }
        items.push(AutomationSessionDailySettlementItem {
            session_id,
            market,
            source_digest: projected.source_digest,
            source_digest_version: projected.source_digest_version,
            bounded_fallback_used,
            opening_strategy_quantity: projected.opening_strategy_quantity,
            intraday_realized_pnl_krw: metrics.intraday_realized_pnl_krw,
            intraday_net_pnl_krw: metrics.intraday_net_pnl_krw,
            cumulative_session_net_pnl_krw: metrics.cumulative_session_net_pnl_krw,
            session_mark_at_utc: projected.accounting.end_mark_at_utc,
            intraday_fees_krw: metrics.intraday_fees_krw,
            executed_fill_count: projected.executed_fill_count,
            late_received_fill_count: projected.late_received_fill_count,
            unavailable_reasons: metrics.unavailable_reasons,
        });
    }

    let StrategyTotals {
        net: strategy_net_pnl_total_krw,
        realized: strategy_realized_pnl_total_krw,
        fees: strategy_fees_total_krw,
    } = sum_strategy_totals(&items)?;

    let opening_equity_krw = opening_valid.and_then(|value| value.equity_krw);
    let observed_equity_krw = current_valid.and_then(|value| value.equity_krw);
    let observed_equity_at_utc = current_valid.map(|value| value.observed_at_utc);
    let account_equity_change_krw = match (opening_equity_krw, observed_equity_krw) {
        (Some(opening), Some(observed)) => Some(SignedAmount::new(
            observed.get().checked_sub(opening.get()).ok_or_else(|| {
                LabError::AccountingInvariant("account equity change overflow".into())
            })?,
        )?),
        _ => None,
    };

    let normalized_flows = resolve_external_flows(
        input.mode,
        input.external_flows,
        opening_valid.is_some() && current_valid.is_some(),
        &mut unavailable_reasons,
    )?;
    let net_external_flows_krw = normalized_flows
        .as_ref()
        .map(|flows| flows.net_external_flows_krw);

    let non_strategy_valuation_delta_krw = compute_independent_non_strategy_valuation_delta(
        opening_valid,
        current_valid,
        normalized_flows.as_ref(),
        &items,
        &mut unavailable_reasons,
    )?;

    let reconciliation_residual_krw = match (
        account_equity_change_krw,
        strategy_net_pnl_total_krw,
        net_external_flows_krw,
        non_strategy_valuation_delta_krw,
    ) {
        (Some(change), Some(strategy), Some(flows), Some(non_strategy)) => {
            let explained = strategy
                .get()
                .checked_add(flows.get())
                .and_then(|sum| sum.checked_add(non_strategy.get()))
                .ok_or_else(|| {
                    LabError::AccountingInvariant(
                        "account settlement explained sum overflow".into(),
                    )
                })?;
            let residual = change.get().checked_sub(explained).ok_or_else(|| {
                LabError::AccountingInvariant("account settlement residual overflow".into())
            })?;
            Some(SignedAmount::new(residual)?)
        }
        _ => None,
    };
    let balance_reconciled = reconciliation_residual_krw.map(|delta| delta.get() == Decimal::ZERO);

    let source_digest = ContentHash::of_value(&AccountDailySettlementSourceProjection {
        schema_version: AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION,
        source_digest_version: DebriefSourceDigestVersion::AccountCompositeV1,
        mode: input.mode,
        account_identity: input.account_identity,
        kst_date: input.kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        opening_equity: input.opening_equity,
        observed_equity: input.observed_equity,
        external_flows: normalized_flows.as_ref(),
        session_digests: &session_digests,
    })?;
    let legacy_composite_digest = if any_legacy_diff {
        let legacy_hash = ContentHash::of_value(&AccountDailySettlementSourceProjection {
            schema_version: AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION,
            source_digest_version: DebriefSourceDigestVersion::AccountCompositeV1,
            mode: input.mode,
            account_identity: input.account_identity,
            kst_date: input.kst_date,
            kst_day_start_utc,
            kst_day_end_utc,
            opening_equity: input.opening_equity,
            observed_equity: input.observed_equity,
            external_flows: normalized_flows.as_ref(),
            session_digests: &legacy_session_digests,
        })?;
        (legacy_hash != source_digest).then_some(legacy_hash)
    } else {
        None
    };

    let receipt_outcome = match_composite_alexandria_receipt(
        input.alexandria_receipt,
        input.mode,
        input.account_identity,
        input.kst_date,
        &logical_key,
        &source_digest,
        &session_digests,
        any_legacy_diff.then_some(legacy_session_digests.as_slice()),
        legacy_composite_digest.as_ref(),
        late_received_fill_count,
        latest_late_fill_recorded_at_utc,
        &mut unavailable_reasons,
    )?;

    let exact_boundary_coverage = historical_day
        && opening_valid.is_some()
        && current_valid.is_some_and(|obs| obs.observed_at_utc == kst_day_end_utc)
        && all_sessions_boundary_exact;
    let (completeness, missing_from_utc) = classify_completeness(
        has_daily_evidence,
        exact_boundary_coverage,
        executed_fill_count,
        opening_valid,
        current_valid,
        kst_day_start_utc,
        kst_day_end_utc,
        observed_until_utc,
    );

    Ok(AutomationAccountDailySettlement {
        schema_version: AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION.into(),
        account_identity: input.account_identity.to_owned(),
        mode: input.mode,
        kst_date: input.kst_date.to_owned(),
        kst_day_start_utc,
        kst_day_end_utc,
        observed_until_utc,
        missing_from_utc,
        completeness,
        source_digest,
        source_digest_version: DebriefSourceDigestVersion::AccountCompositeV1,
        opening_equity_krw,
        observed_equity_krw,
        observed_equity_at_utc,
        account_equity_change_krw,
        strategy_net_pnl_total_krw,
        strategy_realized_pnl_total_krw,
        strategy_fees_total_krw,
        net_external_flows_krw,
        non_strategy_valuation_delta_krw,
        reconciliation_residual_krw,
        balance_reconciled,
        executed_fill_count,
        late_received_fill_count,
        sessions: items,
        unavailable_reasons,
        alexandria_receipt: receipt_outcome.matched,
        amendment_required: receipt_outcome.amendment_required,
        prior_verified_source_digest: receipt_outcome.prior_verified_source_digest,
        superseded_alexandria_receipt: receipt_outcome.superseded_receipt,
    })
}

struct SessionSliceProjection {
    accounting: automation_review::DailyAccountingProjection,
    opening_strategy_quantity: Option<AssetQuantity>,
    executed_fill_count: u64,
    late_received_fill_count: u64,
    latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    source_digest: ContentHash,
    source_digest_version: DebriefSourceDigestVersion,
    legacy_pre_v31_digest: Option<ContentHash>,
    observed_until_utc: Option<UtcTimestamp>,
    has_daily_evidence: bool,
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "single session-slice projection shared identically between AutomationDailyDebrief and AutomationAccountDailySettlement"
)]
fn project_snapshot_session_slice(
    snapshot: &AutomationReviewSnapshot,
    account_identity: &str,
    kst_date: &str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    observed_at_utc: UtcTimestamp,
    historical_day: bool,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    opening_valid: Option<&DebriefEquityObservation>,
    current_valid: Option<&DebriefEquityObservation>,
) -> Result<SessionSliceProjection, LabError> {
    let _full_review = automation_review::build_performance(snapshot)?;
    let accounting_cutoff_utc = if historical_day {
        kst_day_end_utc
    } else {
        current_valid.map_or_else(
            || {
                latest_economic_cutoff(
                    snapshot,
                    kst_day_start_utc,
                    kst_day_end_utc,
                    observed_at_utc,
                )
            },
            |observation| observation.observed_at_utc,
        )
    };
    let fills = snapshot
        .fills
        .iter()
        .filter(|row| {
            row.stored_trade_time_utc >= kst_day_start_utc
                && row.stored_trade_time_utc < kst_day_end_utc
                && row.stored_trade_time_utc <= observed_at_utc
                && row.recorded_at_utc <= observed_at_utc
        })
        .collect::<Vec<_>>();
    let executed_fill_count = checked_count(fills.len(), "daily debrief fill count overflow")?;
    let late_fills = fills
        .iter()
        .copied()
        .filter(|row| row.recorded_at_utc >= kst_day_end_utc)
        .collect::<Vec<_>>();
    let late_received_fill_count =
        checked_count(late_fills.len(), "late debrief fill count overflow")?;
    let latest_late_fill_recorded_at_utc = late_fills.iter().map(|row| row.recorded_at_utc).max();

    let base_currency = snapshot.session.market.base.code();
    let start_mark = selected_equity_mark(
        snapshot,
        opening_valid,
        base_currency,
        kst_day_start_utc,
        true,
    );
    let end_mark = selected_equity_mark(
        snapshot,
        current_valid,
        base_currency,
        accounting_cutoff_utc,
        historical_day,
    );
    let include_end = !historical_day;
    let accounting = automation_review::daily_accounting_projection(
        snapshot,
        kst_day_start_utc,
        accounting_cutoff_utc,
        observed_at_utc,
        include_end,
        start_mark,
        end_mark,
    )?;
    let opening_strategy_quantity = opening_strategy_quantity_for_snapshot(
        snapshot,
        kst_day_start_utc,
        accounting_cutoff_utc,
        observed_at_utc,
        include_end,
        accounting,
    )?;
    let (source_digest, source_digest_version, legacy_pre_v31_digest) =
        debrief_source_digest_with_legacy(&DailySourceDigestInput {
            snapshot,
            account_identity,
            kst_date,
            start: kst_day_start_utc,
            end: kst_day_end_utc,
            economic_cutoff: accounting_cutoff_utc,
            receipt_cutoff: observed_at_utc,
            include_end,
            opening: opening_equity,
            current: current_equity,
            start_mark,
            end_mark,
        })?;
    let observed_until_utc = observed_until(&ObservedUntilInput {
        snapshot,
        fills: &fills,
        opening: opening_valid,
        current: current_valid,
        start_utc: kst_day_start_utc,
        end_utc: kst_day_end_utc,
        receipt_cutoff_utc: observed_at_utc,
        economic_cutoff_utc: accounting_cutoff_utc,
    });
    let daily_evidence = has_daily_evidence(
        snapshot,
        &fills,
        opening_valid.is_some(),
        current_valid.is_some(),
        kst_day_start_utc,
        accounting_cutoff_utc,
    );
    Ok(SessionSliceProjection {
        accounting,
        opening_strategy_quantity,
        executed_fill_count,
        late_received_fill_count,
        latest_late_fill_recorded_at_utc,
        source_digest,
        source_digest_version,
        legacy_pre_v31_digest,
        observed_until_utc,
        has_daily_evidence: daily_evidence,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "single bounded session-slice projection shared identically between AutomationDailyDebrief and AutomationAccountDailySettlement"
)]
fn project_bounded_session_slice(
    bounded: &BoundedDailyDebriefSource,
    account_identity: &str,
    kst_date: &str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    observed_at_utc: UtcTimestamp,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    opening_valid: Option<&DebriefEquityObservation>,
    current_valid: Option<&DebriefEquityObservation>,
) -> Result<SessionSliceProjection, LabError> {
    let source_digest = ContentHash::of_value(&BoundedDailySourceProjection {
        schema_version: BOUNDED_AUTOMATION_DAILY_DEBRIEF_DIGEST_VERSION,
        session_id: &bounded.session_id,
        mode: bounded.mode,
        account_identity,
        kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        economic_cutoff_utc: bounded.accounting_cutoff_utc,
        facts_digest: &bounded.facts_digest,
        opening_inventory: &bounded.opening_inventory,
        start_mark: bounded.start_mark.as_ref(),
        end_mark: bounded.end_mark.as_ref(),
        opening_equity,
        current_equity,
    })?;
    let observed_until_utc = bounded
        .observed_until_utc
        .into_iter()
        .chain(opening_valid.map(|obs| obs.observed_at_utc))
        .chain(current_valid.map(|obs| obs.observed_at_utc))
        .filter(|time| *time <= observed_at_utc)
        .max();
    let daily_evidence =
        bounded.has_daily_evidence || opening_valid.is_some() || current_valid.is_some();
    let opening_strategy_quantity = if bounded.accounting.unavailable_reason.is_some()
        || bounded.accounting.fill_at_start_boundary
    {
        None
    } else {
        bounded.opening_strategy_quantity
    };
    Ok(SessionSliceProjection {
        accounting: bounded.accounting,
        opening_strategy_quantity,
        executed_fill_count: bounded.executed_fill_count,
        late_received_fill_count: bounded.late_received_fill_count,
        latest_late_fill_recorded_at_utc: bounded.latest_late_fill_recorded_at_utc,
        source_digest,
        source_digest_version: DebriefSourceDigestVersion::BoundedV1,
        legacy_pre_v31_digest: None,
        observed_until_utc,
        has_daily_evidence: daily_evidence,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "validating both KST boundary observations shares exact clock, identity, and mode checks"
)]
fn validate_debrief_equity_pair<'a>(
    account_identity: &str,
    mode: AutomationSessionMode,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    observed_at_utc: UtcTimestamp,
    historical_day: bool,
    opening_equity: Option<&'a DebriefEquityObservation>,
    current_equity: Option<&'a DebriefEquityObservation>,
) -> (
    Option<&'a DebriefEquityObservation>,
    Option<&'a DebriefEquityObservation>,
    Vec<Unavailable>,
) {
    let mut unavailable_reasons = Vec::new();
    let opening_valid = if let Some(observation) = opening_equity {
        match validate_equity_observation(
            observation,
            account_identity,
            mode,
            observed_at_utc,
            Some(kst_day_start_utc),
        ) {
            Ok(()) => Some(observation),
            Err(reason) => {
                push_reason(&mut unavailable_reasons, reason);
                None
            }
        }
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::MissingOpeningEquityObservation,
        );
        None
    };
    let current_valid = if let Some(observation) = current_equity {
        match validate_equity_observation(
            observation,
            account_identity,
            mode,
            observed_at_utc,
            historical_day.then_some(kst_day_end_utc),
        ) {
            Ok(())
                if observation.observed_at_utc >= kst_day_start_utc
                    && opening_valid.is_none_or(|open| {
                        observation.snapshot_sequence >= open.snapshot_sequence
                    }) =>
            {
                Some(observation)
            }
            Ok(()) => {
                push_reason(
                    &mut unavailable_reasons,
                    Unavailable::EquityObservationUnverified,
                );
                None
            }
            Err(reason) => {
                push_reason(&mut unavailable_reasons, reason);
                None
            }
        }
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::MissingCurrentEquityObservation,
        );
        None
    };
    (opening_valid, current_valid, unavailable_reasons)
}

#[expect(
    clippy::too_many_lines,
    reason = "single shared finalizer keeps whole-snapshot and bounded KST debrief projections identical in reconciliation and completeness rules"
)]
fn finalize_daily_debrief(
    input: FinalizeDebriefInput<'_>,
) -> Result<AutomationDailyDebrief, LabError> {
    let FinalizeDebriefInput {
        session_id,
        account_identity,
        mode,
        kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        logical_key,
        historical_day,
        opening_valid,
        current_valid,
        accounting,
        executed_fill_count,
        late_received_fill_count,
        latest_late_fill_recorded_at_utc,
        source_digest,
        source_digest_version,
        legacy_pre_v31_digest,
        observed_until_utc,
        has_daily_evidence,
        alexandria_receipt,
        account_context,
        mut unavailable_reasons,
    } = input;
    let metrics = derive_session_accounting_metrics(accounting)?;
    for reason in metrics.unavailable_reasons {
        push_reason(&mut unavailable_reasons, reason);
    }
    let intraday_realized_pnl_krw = metrics.intraday_realized_pnl_krw;
    let intraday_fees_krw = metrics.intraday_fees_krw;
    let intraday_net_pnl_krw = metrics.intraday_net_pnl_krw;
    let cumulative_session_net_pnl_krw = metrics.cumulative_session_net_pnl_krw;

    let opening_equity_krw = opening_valid.and_then(|value| value.equity_krw);
    let observed_equity_krw = current_valid.and_then(|value| value.equity_krw);
    let observed_equity_at_utc = current_valid.map(|value| value.observed_at_utc);
    let account_equity_change_krw = match (opening_equity_krw, observed_equity_krw) {
        (Some(opening), Some(observed)) => Some(SignedAmount::new(
            observed.get().checked_sub(opening.get()).ok_or_else(|| {
                LabError::AccountingInvariant("account equity change overflow".into())
            })?,
        )?),
        _ => None,
    };
    let balance_reconciliation_delta_krw = match (account_equity_change_krw, intraday_net_pnl_krw) {
        (Some(change), Some(pnl)) => Some(SignedAmount::new(
            change.get().checked_sub(pnl.get()).ok_or_else(|| {
                LabError::AccountingInvariant("debrief reconciliation delta overflow".into())
            })?,
        )?),
        _ => None,
    };
    let balance_reconciled =
        balance_reconciliation_delta_krw.map(|delta| delta.get() == Decimal::ZERO);

    let receipt_outcome = match_single_session_alexandria_receipt(
        alexandria_receipt,
        session_id,
        mode,
        account_identity,
        kst_date,
        logical_key,
        &source_digest,
        source_digest_version,
        legacy_pre_v31_digest.as_ref(),
        late_received_fill_count,
        latest_late_fill_recorded_at_utc,
        account_context,
        &mut unavailable_reasons,
    )?;

    let exact_boundary_coverage = historical_day
        && opening_valid.is_some()
        && current_valid.is_some_and(|observation| observation.observed_at_utc == kst_day_end_utc)
        && !matches!(
            accounting.unavailable_reason,
            Some("UNRECONCILED_ORDER_OR_FILL_COVERAGE" | "FILL_RECEIPT_ORDER_UNCERTAIN")
        )
        && !accounting.fill_at_start_boundary;
    let (completeness, missing_from_utc) = classify_completeness(
        has_daily_evidence,
        exact_boundary_coverage,
        executed_fill_count,
        opening_valid,
        current_valid,
        kst_day_start_utc,
        kst_day_end_utc,
        observed_until_utc,
    );

    Ok(AutomationDailyDebrief {
        schema_version: AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION.into(),
        session_id: session_id.clone(),
        account_identity: account_identity.to_owned(),
        mode,
        kst_date: kst_date.to_owned(),
        kst_day_start_utc,
        kst_day_end_utc,
        observed_until_utc,
        missing_from_utc,
        completeness,
        source_digest,
        source_digest_version: Some(source_digest_version),
        opening_equity_krw,
        observed_equity_krw,
        observed_equity_at_utc,
        account_equity_change_krw,
        intraday_realized_pnl_krw,
        intraday_net_pnl_krw,
        cumulative_session_net_pnl_krw,
        session_mark_at_utc: accounting.end_mark_at_utc,
        intraday_fees_krw,
        executed_fill_count,
        late_received_fill_count,
        balance_reconciliation_delta_krw,
        balance_reconciled,
        unavailable_reasons,
        alexandria_receipt: receipt_outcome.matched,
        amendment_required: receipt_outcome.amendment_required,
        prior_verified_source_digest: receipt_outcome.prior_verified_source_digest,
        superseded_alexandria_receipt: receipt_outcome.superseded_receipt,
    })
}

fn selected_equity_mark<'a>(
    snapshot: &'a AutomationReviewSnapshot,
    equity: Option<&DebriefEquityObservation>,
    base_currency: &str,
    boundary_utc: UtcTimestamp,
    exact: bool,
) -> Option<&'a CandleObservation> {
    if let Some(equity) = equity {
        let asset = equity.assets.iter().find(|asset| {
            asset.currency == base_currency
                && asset.mark_basis == Some(DebriefEquityMarkBasis::FinalizedCandleClose)
        })?;
        let (Some(mark_at), Some(mark_id), Some(mark_digest), Some(mark_price)) = (
            asset.mark_close_at_utc,
            asset.mark_observation_id.as_ref(),
            asset.mark_content_digest.as_ref(),
            asset.mark_price_krw,
        ) else {
            return None;
        };
        return snapshot.candles.iter().find(|candle| {
            candle.candle.close_time_utc == mark_at
                && &candle.id == mark_id
                && &candle.content_digest == mark_digest
                && candle.candle.close == mark_price
        });
    }
    if exact {
        snapshot
            .candles
            .iter()
            .find(|candle| candle.candle.close_time_utc == boundary_utc)
    } else {
        snapshot
            .candles
            .iter()
            .filter(|candle| candle.candle.close_time_utc <= boundary_utc)
            .max_by_key(|candle| candle.candle.close_time_utc)
    }
}

fn validate_equity_observation(
    observation: &DebriefEquityObservation,
    account_identity: &str,
    mode: AutomationSessionMode,
    cutoff_utc: UtcTimestamp,
    exact_at: Option<UtcTimestamp>,
) -> Result<(), Unavailable> {
    if observation.account_identity != account_identity {
        return Err(Unavailable::EquityObservationIdentityMismatch);
    }
    if observation.mode != mode {
        return Err(Unavailable::EquityObservationModeMismatch);
    }
    if observation.observed_at_utc > cutoff_utc || observation.recorded_at_utc > cutoff_utc {
        return Err(Unavailable::EquityObservationAfterCutoff);
    }
    if observation.recorded_at_utc < observation.observed_at_utc
        || observation.snapshot_sequence == 0
    {
        return Err(Unavailable::EquityObservationUnverified);
    }
    if exact_at.is_some_and(|boundary| observation.observed_at_utc != boundary) {
        return Err(Unavailable::OpeningEquityObservationNotAtKstBoundary);
    }
    let Some(equity) = observation.equity_krw else {
        return Err(observation
            .unavailable_reason
            .map_or(Unavailable::EquityObservationUnverified, map_equity_reason));
    };
    if observation.unavailable_reason.is_some() {
        return Err(observation
            .unavailable_reason
            .map_or(Unavailable::EquityObservationUnverified, map_equity_reason));
    }

    let mut seen = BTreeSet::new();
    let mut total = Decimal::ZERO;
    for asset in &observation.assets {
        if asset.currency.trim().is_empty()
            || asset.currency.trim() != asset.currency
            || !seen.insert(asset.currency.as_str())
        {
            return Err(Unavailable::EquityObservationUnverified);
        }
        validate_asset_evidence(asset, observation.observed_at_utc, exact_at)
            .map_err(map_equity_reason)?;
        let Some(value) = asset.value_krw else {
            return Err(Unavailable::EquityObservationUnverified);
        };
        total = total
            .checked_add(value.get())
            .ok_or(Unavailable::AssetValuationMismatch)?;
    }
    if total != equity.get() {
        return Err(Unavailable::AssetValuationMismatch);
    }
    Ok(())
}

fn validate_asset_evidence(
    asset: &DebriefEquityAssetEvidence,
    observed_at_utc: UtcTimestamp,
    exact_boundary: Option<UtcTimestamp>,
) -> Result<(), DebriefEquityUnavailableReason> {
    let Some(basis) = asset.mark_basis else {
        return Err(DebriefEquityUnavailableReason::MissingMark);
    };
    let Some(value) = asset.value_krw else {
        return Err(asset
            .unavailable_reason
            .unwrap_or(DebriefEquityUnavailableReason::MissingMark));
    };
    if asset.unavailable_reason.is_some() {
        return Err(asset
            .unavailable_reason
            .unwrap_or(DebriefEquityUnavailableReason::AssetValuationMismatch));
    }
    let expected = match basis {
        DebriefEquityMarkBasis::QuoteCurrencyParity => {
            if asset.currency != "KRW"
                || asset
                    .mark_price_krw
                    .is_none_or(|price| price.get() != Decimal::ONE)
                || asset.mark_close_at_utc.is_some()
                || asset.mark_observation_id.is_some()
                || asset.mark_content_digest.is_some()
            {
                return Err(DebriefEquityUnavailableReason::UnsupportedCurrencyUnit);
            }
            asset.quantity.get()
        }
        DebriefEquityMarkBasis::ZeroBalance => {
            if !asset.quantity.get().is_zero()
                || asset.mark_price_krw.is_some()
                || asset.mark_close_at_utc.is_some()
                || asset.mark_observation_id.is_some()
                || asset.mark_content_digest.is_some()
            {
                return Err(DebriefEquityUnavailableReason::AssetValuationMismatch);
            }
            Decimal::ZERO
        }
        DebriefEquityMarkBasis::FinalizedCandleClose => {
            let (Some(price), Some(mark_at), Some(observation_id), Some(content_digest)) = (
                asset.mark_price_krw,
                asset.mark_close_at_utc,
                asset.mark_observation_id.as_ref(),
                asset.mark_content_digest.as_ref(),
            ) else {
                return Err(DebriefEquityUnavailableReason::MissingMark);
            };
            if mark_at > observed_at_utc {
                return Err(DebriefEquityUnavailableReason::StaleMark);
            }
            if exact_boundary.is_some_and(|boundary| mark_at != boundary) {
                return Err(DebriefEquityUnavailableReason::NonBoundaryMark);
            }
            let _ = (observation_id, content_digest);
            asset
                .quantity
                .get()
                .checked_mul(price.get())
                .ok_or(DebriefEquityUnavailableReason::AssetValuationMismatch)?
        }
    };
    if expected != value.get() {
        return Err(DebriefEquityUnavailableReason::AssetValuationMismatch);
    }
    Ok(())
}

/// Compute both the canonical post-migration-0031 `source_digest` and, when fills carry
/// post-0031 receipt sequence metadata, the exact pre-migration-0031 fill projection digest
/// (fills with `receipt_sequence: None, receipt_order_inferred: false`, sorted by
/// `(stored_trade_time_utc, trade_uuid)`).
fn debrief_source_digest_with_legacy(
    input: &DailySourceDigestInput<'_>,
) -> Result<(ContentHash, DebriefSourceDigestVersion, Option<ContentHash>), LabError> {
    let mut included_orders = input
        .snapshot
        .orders
        .iter()
        .filter(|row| {
            row.order.created_at_utc < input.economic_cutoff
                || (input.include_end && row.order.created_at_utc == input.economic_cutoff)
        })
        .collect::<Vec<_>>();
    included_orders.sort_by(|left, right| {
        (left.order.created_at_utc, &left.order.client_identifier)
            .cmp(&(right.order.created_at_utc, &right.order.client_identifier))
    });
    let included_order_ids = included_orders
        .iter()
        .map(|row| row.order.client_identifier.clone())
        .collect::<BTreeSet<_>>();
    let mut fills = input
        .snapshot
        .fills
        .iter()
        .filter(|row| {
            included_order_ids.contains(&row.fill.client_identifier)
                && row.recorded_at_utc <= input.receipt_cutoff
        })
        .collect::<Vec<_>>();
    fills.sort_by_key(|row| row.execution_order());
    let mut fees = input
        .snapshot
        .fee_accruals
        .iter()
        .filter(|row| {
            included_order_ids.contains(&row.client_identifier)
                && row.observed_at_utc <= input.receipt_cutoff
        })
        .collect::<Vec<_>>();
    fees.sort_by(|left, right| {
        (&left.client_identifier, left.sequence).cmp(&(&right.client_identifier, right.sequence))
    });
    let has_v31_receipt_order = fills
        .iter()
        .any(|row| row.receipt_sequence.is_some() || row.receipt_order_inferred);
    let version = if has_v31_receipt_order || fills.is_empty() {
        DebriefSourceDigestVersion::V31ReceiptSequence
    } else {
        DebriefSourceDigestVersion::PreV31FillOrder
    };
    let current_digest = hash_daily_source_projection(input, &included_orders, &fills, &fees)?;
    let legacy_pre_v31_digest = if fills.is_empty() {
        None
    } else {
        let legacy_fills_owned = legacy_pre_v31_fills(&fills);
        let legacy_fill_refs = legacy_fills_owned.iter().collect::<Vec<_>>();
        let legacy_digest =
            hash_daily_source_projection(input, &included_orders, &legacy_fill_refs, &fees)?;
        (legacy_digest != current_digest).then_some(legacy_digest)
    };
    Ok((current_digest, version, legacy_pre_v31_digest))
}

fn hash_daily_source_projection(
    input: &DailySourceDigestInput<'_>,
    orders: &[&AutomationReviewOrder],
    fills: &[&AutomationReviewFill],
    fee_accruals: &[&AutomationReviewFee],
) -> Result<ContentHash, LabError> {
    ContentHash::of_value(&DailySourceProjection {
        schema_version: AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION,
        session_id: &input.snapshot.session.session_id,
        mode: input.snapshot.session.mode,
        account_identity: input.account_identity,
        kst_date: input.kst_date,
        kst_day_start_utc: input.start,
        kst_day_end_utc: input.end,
        economic_cutoff_utc: input.economic_cutoff,
        orders: orders.to_vec(),
        fills: fills.to_vec(),
        fee_accruals: fee_accruals.to_vec(),
        opening_inventory: &input.snapshot.opening_inventory,
        start_mark: input.start_mark,
        end_mark: input.end_mark,
        opening_equity: input.opening,
        current_equity: input.current,
    })
}

fn legacy_pre_v31_fills(fills: &[&AutomationReviewFill]) -> Vec<AutomationReviewFill> {
    let mut legacy = fills
        .iter()
        .map(|row| {
            let mut cloned = (*row).clone();
            cloned.receipt_sequence = None;
            cloned.receipt_order_inferred = false;
            cloned
        })
        .collect::<Vec<_>>();
    legacy.sort_by(|left, right| {
        (left.stored_trade_time_utc, &left.fill.trade_uuid)
            .cmp(&(right.stored_trade_time_utc, &right.fill.trade_uuid))
    });
    legacy
}

struct SessionAccountingMetrics {
    intraday_realized_pnl_krw: Option<SignedAmount>,
    intraday_net_pnl_krw: Option<SignedAmount>,
    cumulative_session_net_pnl_krw: Option<SignedAmount>,
    intraday_fees_krw: Option<QuoteAmount>,
    unavailable_reasons: Vec<Unavailable>,
}

fn derive_session_accounting_metrics(
    accounting: automation_review::DailyAccountingProjection,
) -> Result<SessionAccountingMetrics, LabError> {
    let mut unavailable_reasons = Vec::new();
    if accounting.fill_at_start_boundary {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::SessionFillAtKstBoundary,
        );
    }
    if let Some(reason) = accounting.unavailable_reason {
        push_reason(&mut unavailable_reasons, map_accounting_reason(reason));
    }
    let attribution_boundary_ambiguous = accounting.fill_at_start_boundary;
    let intraday_realized_pnl_krw = if attribution_boundary_ambiguous {
        None
    } else {
        decimal_difference(accounting.realized_at_end, accounting.realized_before_start)?
    };
    let intraday_fees_krw =
        decimal_amount_difference(accounting.fees_at_end, accounting.fees_before_start)?;
    let intraday_net_pnl_krw = if attribution_boundary_ambiguous {
        None
    } else if let (Some(end), Some(start)) = (accounting.net_at_end, accounting.net_before_start) {
        Some(SignedAmount::new(end.checked_sub(start).ok_or_else(
            || LabError::AccountingInvariant("daily session PnL overflow".into()),
        )?)?)
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::SessionBoundaryMarkMissing,
        );
        None
    };
    let cumulative_session_net_pnl_krw =
        accounting.net_at_end.map(SignedAmount::new).transpose()?;
    Ok(SessionAccountingMetrics {
        intraday_realized_pnl_krw,
        intraday_net_pnl_krw,
        cumulative_session_net_pnl_krw,
        intraday_fees_krw,
        unavailable_reasons,
    })
}

fn opening_strategy_quantity_for_snapshot(
    snapshot: &AutomationReviewSnapshot,
    kst_day_start_utc: UtcTimestamp,
    accounting_cutoff_utc: UtcTimestamp,
    receipt_cutoff_utc: UtcTimestamp,
    include_end: bool,
    accounting: automation_review::DailyAccountingProjection,
) -> Result<Option<AssetQuantity>, LabError> {
    if accounting.unavailable_reason.is_some() || accounting.fill_at_start_boundary {
        return Ok(None);
    }
    let mut qty = snapshot
        .opening_inventory
        .as_ref()
        .map_or(Decimal::ZERO, |opening| opening.base_quantity.get());
    if qty > Decimal::ZERO {
        return Ok(None);
    }
    let released_before_start = snapshot.position_releases.iter().any(|release| {
        release.released_at_utc <= receipt_cutoff_utc && release.released_at_utc < kst_day_start_utc
    });
    if released_before_start {
        return Ok(None);
    }
    let relevant_orders = snapshot
        .orders
        .iter()
        .filter(|row| {
            row.order.created_at_utc < accounting_cutoff_utc
                || (include_end && row.order.created_at_utc == accounting_cutoff_utc)
        })
        .map(|row| row.order.client_identifier.clone())
        .collect::<BTreeSet<_>>();
    let mut prior_fills = snapshot
        .fills
        .iter()
        .filter(|row| {
            relevant_orders.contains(&row.fill.client_identifier)
                && row.recorded_at_utc <= receipt_cutoff_utc
                && row.stored_trade_time_utc < kst_day_start_utc
        })
        .collect::<Vec<_>>();
    prior_fills.sort_by_key(|row| row.execution_order());
    if !prior_fills.is_empty() && snapshot.opening_inventory.is_none() {
        return Ok(None);
    }
    for row in prior_fills {
        match row.fill.side {
            AutomationSide::Bid => {
                qty = qty.checked_add(row.fill.volume.get()).ok_or_else(|| {
                    LabError::AccountingInvariant("opening strategy quantity overflow".into())
                })?;
            }
            AutomationSide::Ask => {
                if row.fill.volume.get() > qty {
                    return Ok(None);
                }
                qty = qty.checked_sub(row.fill.volume.get()).ok_or_else(|| {
                    LabError::AccountingInvariant("opening strategy quantity underflow".into())
                })?;
            }
        }
    }
    Ok(Some(AssetQuantity::new(qty)?))
}

struct StrategyTotals {
    net: Option<SignedAmount>,
    realized: Option<SignedAmount>,
    fees: Option<QuoteAmount>,
}

fn sum_strategy_totals(
    items: &[AutomationSessionDailySettlementItem],
) -> Result<StrategyTotals, LabError> {
    let mut net = Some(Decimal::ZERO);
    let mut realized = Some(Decimal::ZERO);
    let mut fees = Some(Decimal::ZERO);
    for item in items {
        net = match (net, item.intraday_net_pnl_krw) {
            (Some(acc), Some(value)) => Some(acc.checked_add(value.get()).ok_or_else(|| {
                LabError::AccountingInvariant("strategy net PnL total overflow".into())
            })?),
            _ => None,
        };
        realized = match (realized, item.intraday_realized_pnl_krw) {
            (Some(acc), Some(value)) => Some(acc.checked_add(value.get()).ok_or_else(|| {
                LabError::AccountingInvariant("strategy realized PnL total overflow".into())
            })?),
            _ => None,
        };
        fees = match (fees, item.intraday_fees_krw) {
            (Some(acc), Some(value)) => Some(acc.checked_add(value.get()).ok_or_else(|| {
                LabError::AccountingInvariant("strategy fees total overflow".into())
            })?),
            _ => None,
        };
    }
    Ok(StrategyTotals {
        net: net.map(SignedAmount::new).transpose()?,
        realized: realized.map(SignedAmount::new).transpose()?,
        fees: fees.map(QuoteAmount::new).transpose()?,
    })
}

fn resolve_external_flows(
    mode: AutomationSessionMode,
    external_flows: Option<&AccountExternalFlowEvidence>,
    has_equity_pair: bool,
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<Option<AccountExternalFlowEvidence>, LabError> {
    if let Some(flows) = external_flows {
        flows.validate()?;
        return Ok(Some(flows.clone()));
    }
    match mode {
        AutomationSessionMode::Mock => Ok(Some(AccountExternalFlowEvidence::zero()?)),
        AutomationSessionMode::Live => {
            if has_equity_pair {
                push_reason(
                    unavailable_reasons,
                    Unavailable::ExternalFlowEvidenceUnavailable,
                );
            }
            Ok(None)
        }
    }
}

/// Independently compute non-strategy valuation delta without reading closing account quantities
/// or closing KRW balances so any unacknowledged manual trade or balance drift surfaces in
/// `reconciliation_residual_krw`.
fn compute_independent_non_strategy_valuation_delta(
    opening_valid: Option<&DebriefEquityObservation>,
    current_valid: Option<&DebriefEquityObservation>,
    external_flows: Option<&AccountExternalFlowEvidence>,
    sessions: &[AutomationSessionDailySettlementItem],
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<Option<SignedAmount>, LabError> {
    let (Some(opening), Some(closing), Some(flows)) =
        (opening_valid, current_valid, external_flows)
    else {
        return Ok(None);
    };

    let mut q_strat_open_by_ccy = BTreeMap::<&str, Decimal>::new();
    for item in sessions {
        let Some(opening_qty) = item.opening_strategy_quantity else {
            return Ok(None);
        };
        let entry = q_strat_open_by_ccy
            .entry(item.market.base.code())
            .or_insert(Decimal::ZERO);
        *entry = entry.checked_add(opening_qty.get()).ok_or_else(|| {
            LabError::AccountingInvariant("opening strategy quantity sum overflow".into())
        })?;
    }

    let mut q_acct_open_by_ccy = BTreeMap::<&str, Decimal>::new();
    let mut p_open_by_ccy = BTreeMap::<&str, Decimal>::new();
    for asset in &opening.assets {
        if asset.currency == "KRW" {
            continue;
        }
        q_acct_open_by_ccy.insert(asset.currency.as_str(), asset.quantity.get());
        if let Some(mark) = asset.mark_price_krw {
            p_open_by_ccy.insert(asset.currency.as_str(), mark.get());
        }
    }

    // Read ONLY verified closing mark prices P(c, t_close) — never Q_acct(c, t_close) or KRW(t_close).
    let mut p_close_by_ccy = BTreeMap::<&str, Decimal>::new();
    for asset in &closing.assets {
        if asset.currency == "KRW" {
            continue;
        }
        if let Some(mark) = asset.mark_price_krw {
            p_close_by_ccy.insert(asset.currency.as_str(), mark.get());
        }
    }

    let mut ext_by_ccy = BTreeMap::<&str, (Decimal, Decimal)>::new();
    for flow in &flows.asset_flows {
        ext_by_ccy.insert(
            flow.currency.as_str(),
            (flow.quantity.get(), flow.value_krw.get()),
        );
    }

    let currencies = q_acct_open_by_ccy
        .keys()
        .chain(q_strat_open_by_ccy.keys())
        .chain(ext_by_ccy.keys())
        .copied()
        .collect::<BTreeSet<_>>();

    let mut total_delta = Decimal::ZERO;
    for currency in currencies {
        let Some(contribution) = compute_non_strategy_currency_delta(
            q_acct_open_by_ccy
                .get(currency)
                .copied()
                .unwrap_or(Decimal::ZERO),
            q_strat_open_by_ccy
                .get(currency)
                .copied()
                .unwrap_or(Decimal::ZERO),
            ext_by_ccy
                .get(currency)
                .copied()
                .unwrap_or((Decimal::ZERO, Decimal::ZERO)),
            p_open_by_ccy.get(currency).copied(),
            p_close_by_ccy.get(currency).copied(),
            unavailable_reasons,
        )?
        else {
            return Ok(None);
        };
        total_delta = total_delta.checked_add(contribution).ok_or_else(|| {
            LabError::AccountingInvariant("total non-strategy valuation delta overflow".into())
        })?;
    }
    Ok(Some(SignedAmount::new(total_delta)?))
}

fn compute_non_strategy_currency_delta(
    q_acct_open: Decimal,
    q_strat_open: Decimal,
    (delta_q_ext, v_ext_asset): (Decimal, Decimal),
    p_open: Option<Decimal>,
    p_close: Option<Decimal>,
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<Option<Decimal>, LabError> {
    let q_user_open = q_acct_open.checked_sub(q_strat_open).ok_or_else(|| {
        LabError::AccountingInvariant("opening non-strategy quantity overflow".into())
    })?;
    if q_user_open < Decimal::ZERO {
        push_reason(
            unavailable_reasons,
            Unavailable::NonStrategyPositionUnderflow,
        );
        return Ok(None);
    }
    let q_user_after_ext = q_user_open.checked_add(delta_q_ext).ok_or_else(|| {
        LabError::AccountingInvariant("external coin flow quantity overflow".into())
    })?;
    if q_user_after_ext < Decimal::ZERO {
        push_reason(
            unavailable_reasons,
            Unavailable::NonStrategyPositionUnderflow,
        );
        return Ok(None);
    }
    let open_value = if q_user_open.is_zero() {
        Decimal::ZERO
    } else {
        let Some(price) = p_open else {
            push_reason(
                unavailable_reasons,
                Unavailable::NonStrategyAssetMarkMissing,
            );
            return Ok(None);
        };
        q_user_open.checked_mul(price).ok_or_else(|| {
            LabError::AccountingInvariant("opening non-strategy valuation overflow".into())
        })?
    };
    let close_value = if q_user_after_ext.is_zero() {
        Decimal::ZERO
    } else {
        let Some(price) = p_close else {
            push_reason(
                unavailable_reasons,
                Unavailable::NonStrategyAssetMarkMissing,
            );
            return Ok(None);
        };
        q_user_after_ext.checked_mul(price).ok_or_else(|| {
            LabError::AccountingInvariant("closing non-strategy valuation overflow".into())
        })?
    };
    let contribution = close_value
        .checked_sub(open_value)
        .and_then(|diff| diff.checked_sub(v_ext_asset))
        .ok_or_else(|| {
            LabError::AccountingInvariant("non-strategy valuation delta overflow".into())
        })?;
    Ok(Some(contribution))
}

struct ReceiptMatchOutcome {
    matched: Option<AlexandriaDebriefReceipt>,
    amendment_required: bool,
    prior_verified_source_digest: Option<ContentHash>,
    superseded_receipt: Option<AlexandriaDebriefReceipt>,
}

impl ReceiptMatchOutcome {
    fn unconfirmed() -> Self {
        Self {
            matched: None,
            amendment_required: false,
            prior_verified_source_digest: None,
            superseded_receipt: None,
        }
    }
}

fn session_digests_match_exact(
    actual: &[AlexandriaSessionDigest],
    expected: &[AlexandriaSessionDigest],
) -> bool {
    actual.len() == expected.len()
        && actual.iter().zip(expected.iter()).all(|(left, right)| {
            left.session_id == right.session_id
                && left.source_digest == right.source_digest
                && left
                    .source_digest_version
                    .is_none_or(|ver| right.source_digest_version.is_none_or(|exp| ver == exp))
        })
}

fn session_ids_match_exact(
    actual: &[AlexandriaSessionDigest],
    expected: &[AlexandriaSessionDigest],
) -> bool {
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected.iter())
            .all(|(left, right)| left.session_id == right.session_id)
}

#[expect(
    clippy::too_many_arguments,
    reason = "single-session receipt matcher enforces scope, multi-session non-masking, pre-v31 boundary, and late-fill supersession"
)]
fn match_single_session_alexandria_receipt(
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
    session_id: &AutomationSessionId,
    mode: AutomationSessionMode,
    account_identity: &str,
    kst_date: &str,
    logical_key: &str,
    source_digest: &ContentHash,
    source_digest_version: DebriefSourceDigestVersion,
    legacy_pre_v31_digest: Option<&ContentHash>,
    late_received_fill_count: u64,
    latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    account_context: Option<AccountReceiptMatchContext<'_>>,
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<ReceiptMatchOutcome, LabError> {
    let Some(receipt) = alexandria_receipt else {
        push_reason(
            unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        return Ok(ReceiptMatchOutcome::unconfirmed());
    };
    receipt.validate()?;
    let scope_matches = receipt.mode == mode
        && receipt.account_identity == account_identity
        && receipt.kst_date == kst_date
        && receipt.logical_key == logical_key;
    if !scope_matches {
        push_reason(
            unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        return Ok(ReceiptMatchOutcome::unconfirmed());
    }

    let mut partial_coverage = false;
    let exact_match = if !receipt.session_digests.is_empty() {
        let covers_self = receipt.session_digests.iter().any(|entry| {
            entry.session_id == *session_id
                && entry.source_digest == *source_digest
                && entry
                    .source_digest_version
                    .is_none_or(|ver| ver == source_digest_version)
        });
        if let Some(ctx) = account_context {
            let covers_all =
                session_digests_match_exact(&receipt.session_digests, ctx.account_session_digests);
            if !session_ids_match_exact(&receipt.session_digests, ctx.account_session_digests) {
                partial_coverage = true;
            }
            covers_self
                && covers_all
                && receipt.source_digest == *ctx.account_settlement_digest
                && receipt
                    .source_digest_version
                    .is_none_or(|ver| ver == DebriefSourceDigestVersion::AccountCompositeV1)
        } else {
            covers_self
        }
    } else if let Some(ctx) = account_context
        && ctx.account_session_digests.len() > 1
    {
        partial_coverage = true;
        false
    } else {
        receipt.source_digest == *source_digest
            && receipt
                .source_digest_version
                .is_none_or(|ver| ver == source_digest_version)
    };

    if exact_match {
        return Ok(ReceiptMatchOutcome {
            matched: Some(receipt.clone()),
            amendment_required: false,
            prior_verified_source_digest: None,
            superseded_receipt: None,
        });
    }

    let is_pre_v31 = legacy_pre_v31_digest.is_some_and(|legacy| {
        receipt.source_digest == *legacy
            || receipt
                .session_digests
                .iter()
                .any(|entry| entry.session_id == *session_id && entry.source_digest == *legacy)
    });
    if is_pre_v31 {
        push_reason(
            unavailable_reasons,
            Unavailable::AlexandriaReceiptPreV31DigestBoundary,
        );
    }
    if partial_coverage {
        push_reason(
            unavailable_reasons,
            Unavailable::AlexandriaReceiptPartialSessionCoverage,
        );
    }
    push_reason(
        unavailable_reasons,
        Unavailable::NoMatchingAlexandriaReceipt,
    );

    let amendment_required = !is_pre_v31
        && !partial_coverage
        && late_received_fill_count > 0
        && latest_late_fill_recorded_at_utc
            .is_some_and(|late_at| late_at > receipt.observed_at_utc);
    Ok(ReceiptMatchOutcome {
        matched: None,
        amendment_required,
        prior_verified_source_digest: amendment_required.then(|| receipt.source_digest.clone()),
        superseded_receipt: amendment_required.then(|| receipt.clone()),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "composite receipt matcher enforces full multi-session coverage, pre-v31 boundary detection, and late-fill amendment tracking"
)]
fn match_composite_alexandria_receipt(
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
    mode: AutomationSessionMode,
    account_identity: &str,
    kst_date: &str,
    logical_key: &str,
    source_digest: &ContentHash,
    session_digests: &[AlexandriaSessionDigest],
    legacy_session_digests: Option<&[AlexandriaSessionDigest]>,
    legacy_composite_digest: Option<&ContentHash>,
    late_received_fill_count: u64,
    latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<ReceiptMatchOutcome, LabError> {
    let Some(receipt) = alexandria_receipt else {
        push_reason(
            unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        return Ok(ReceiptMatchOutcome::unconfirmed());
    };
    receipt.validate()?;
    let scope_matches = receipt.mode == mode
        && receipt.account_identity == account_identity
        && receipt.kst_date == kst_date
        && receipt.logical_key == logical_key;
    if !scope_matches {
        push_reason(
            unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        return Ok(ReceiptMatchOutcome::unconfirmed());
    }

    let exact_composite = receipt.source_digest == *source_digest
        && session_digests_match_exact(&receipt.session_digests, session_digests)
        && receipt
            .source_digest_version
            .is_none_or(|ver| ver == DebriefSourceDigestVersion::AccountCompositeV1);
    if exact_composite {
        return Ok(ReceiptMatchOutcome {
            matched: Some(receipt.clone()),
            amendment_required: false,
            prior_verified_source_digest: None,
            superseded_receipt: None,
        });
    }

    let is_pre_v31 = legacy_composite_digest.is_some_and(|legacy| receipt.source_digest == *legacy)
        || legacy_session_digests.is_some_and(|legacy_sessions| {
            legacy_sessions
                .iter()
                .zip(session_digests.iter())
                .any(|(legacy, current)| {
                    legacy.source_digest != current.source_digest
                        && (receipt.source_digest == legacy.source_digest
                            || receipt.session_digests.iter().any(|entry| {
                                entry.session_id == legacy.session_id
                                    && entry.source_digest == legacy.source_digest
                            }))
                })
        });
    let partial_coverage = !session_ids_match_exact(&receipt.session_digests, session_digests)
        && !session_digests.is_empty();
    if is_pre_v31 {
        push_reason(
            unavailable_reasons,
            Unavailable::AlexandriaReceiptPreV31DigestBoundary,
        );
    }
    if partial_coverage {
        push_reason(
            unavailable_reasons,
            Unavailable::AlexandriaReceiptPartialSessionCoverage,
        );
    }
    push_reason(
        unavailable_reasons,
        Unavailable::NoMatchingAlexandriaReceipt,
    );

    let amendment_required = !is_pre_v31
        && !partial_coverage
        && late_received_fill_count > 0
        && latest_late_fill_recorded_at_utc
            .is_some_and(|late_at| late_at > receipt.observed_at_utc);
    Ok(ReceiptMatchOutcome {
        matched: None,
        amendment_required,
        prior_verified_source_digest: amendment_required.then(|| receipt.source_digest.clone()),
        superseded_receipt: amendment_required.then(|| receipt.clone()),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "single completeness classifier shared between single-session debriefs and account daily settlements"
)]
fn classify_completeness(
    has_daily_evidence: bool,
    exact_boundary_coverage: bool,
    executed_fill_count: u64,
    opening_valid: Option<&DebriefEquityObservation>,
    current_valid: Option<&DebriefEquityObservation>,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    observed_until_utc: Option<UtcTimestamp>,
) -> (AutomationDailyDebriefCompleteness, Option<UtcTimestamp>) {
    let completeness = if !has_daily_evidence {
        AutomationDailyDebriefCompleteness::NotCaptured
    } else if !exact_boundary_coverage {
        AutomationDailyDebriefCompleteness::PartialCutoff
    } else if executed_fill_count == 0 {
        AutomationDailyDebriefCompleteness::CompleteZeroTrades
    } else {
        AutomationDailyDebriefCompleteness::CompleteWithTrades
    };
    let missing_from_utc = if completeness != AutomationDailyDebriefCompleteness::PartialCutoff {
        None
    } else if opening_valid.is_none() {
        Some(kst_day_start_utc)
    } else if current_valid.is_none_or(|observation| observation.observed_at_utc != kst_day_end_utc)
    {
        observed_until_utc.or(Some(kst_day_start_utc))
    } else {
        Some(kst_day_end_utc)
    };
    (completeness, missing_from_utc)
}

fn max_timestamp(left: Option<UtcTimestamp>, right: Option<UtcTimestamp>) -> Option<UtcTimestamp> {
    match (left, right) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn decimal_difference(
    end: Option<Decimal>,
    start: Option<Decimal>,
) -> Result<Option<SignedAmount>, LabError> {
    match (end, start) {
        (Some(end), Some(start)) => Ok(Some(SignedAmount::new(
            end.checked_sub(start).ok_or_else(|| {
                LabError::AccountingInvariant("debrief metric delta overflow".into())
            })?,
        )?)),
        _ => Ok(None),
    }
}

fn decimal_amount_difference(
    end: Option<Decimal>,
    start: Option<Decimal>,
) -> Result<Option<QuoteAmount>, LabError> {
    match (end, start) {
        (Some(end), Some(start)) => {
            let value = end.checked_sub(start).ok_or_else(|| {
                LabError::AccountingInvariant("debrief fee delta overflow".into())
            })?;
            if value < Decimal::ZERO {
                return Err(LabError::AccountingInvariant(
                    "cumulative fees decreased across the debrief boundary".into(),
                ));
            }
            Ok(Some(QuoteAmount::new(value)?))
        }
        _ => Ok(None),
    }
}

fn map_accounting_reason(reason: &str) -> Unavailable {
    match reason {
        "OPENING_INVENTORY_COST_UNKNOWN" | "OPENING_INVENTORY_UNVERIFIED" => {
            Unavailable::SessionAttributionHasInheritedInventory
        }
        "UNRECONCILED_ORDER_OR_FILL_COVERAGE" => {
            Unavailable::SessionAttributionHasUnresolvedOrdersOrFees
        }
        "NO_SAVED_COMPLETED_MARK_STRICTLY_AFTER_LAST_FILL" => {
            Unavailable::SessionBoundaryMarkMissing
        }
        "POSITION_RELEASED_UNPRICED" => Unavailable::PositionReleasedUnpriced,
        _ => Unavailable::SessionAttributionUnavailable,
    }
}

fn map_equity_reason(reason: DebriefEquityUnavailableReason) -> Unavailable {
    match reason {
        DebriefEquityUnavailableReason::NoExactBoundaryObservation => {
            Unavailable::OpeningEquityObservationNotAtKstBoundary
        }
        DebriefEquityUnavailableReason::StaleBalanceObservation => {
            Unavailable::EquityObservationUnverified
        }
        DebriefEquityUnavailableReason::UnreconciledBalanceSnapshot => {
            Unavailable::SessionAttributionHasUnresolvedOrdersOrFees
        }
        DebriefEquityUnavailableReason::UnsupportedCurrencyUnit
        | DebriefEquityUnavailableReason::AssetValuationMismatch => {
            Unavailable::AssetValuationMismatch
        }
        DebriefEquityUnavailableReason::MissingMark | DebriefEquityUnavailableReason::StaleMark => {
            Unavailable::SessionBoundaryMarkMissing
        }
        DebriefEquityUnavailableReason::NonBoundaryMark => Unavailable::SessionBoundaryMarkMismatch,
    }
}

fn observed_until(input: &ObservedUntilInput<'_>) -> Option<UtcTimestamp> {
    let ObservedUntilInput {
        snapshot,
        fills,
        opening,
        current,
        start_utc,
        end_utc,
        receipt_cutoff_utc,
        economic_cutoff_utc,
    } = *input;
    let fill_receipts = fills.iter().map(|row| row.recorded_at_utc);
    let event_times = snapshot
        .events
        .iter()
        .map(|event| event.at_utc)
        .filter(|time| *time >= start_utc && *time <= end_utc && *time <= receipt_cutoff_utc);
    let candle_times = snapshot
        .candles
        .iter()
        .map(|candle| candle.candle.close_time_utc)
        .filter(|time| *time >= start_utc && *time <= end_utc && *time <= economic_cutoff_utc);
    let equity_times = opening
        .into_iter()
        .chain(current)
        .map(|observation| observation.observed_at_utc);
    fill_receipts
        .chain(event_times)
        .chain(candle_times)
        .chain(equity_times)
        .filter(|time| *time <= receipt_cutoff_utc)
        .max()
}

fn latest_economic_cutoff(
    snapshot: &AutomationReviewSnapshot,
    start_utc: UtcTimestamp,
    end_utc: UtcTimestamp,
    receipt_cutoff_utc: UtcTimestamp,
) -> UtcTimestamp {
    snapshot
        .fills
        .iter()
        .filter(|row| {
            row.stored_trade_time_utc >= start_utc
                && row.stored_trade_time_utc < end_utc
                && row.recorded_at_utc <= receipt_cutoff_utc
        })
        .map(|row| row.stored_trade_time_utc)
        .chain(
            snapshot
                .orders
                .iter()
                .map(|row| row.order.updated_at_utc)
                .filter(|time| *time >= start_utc && *time < end_utc),
        )
        .chain(
            snapshot
                .decisions
                .iter()
                .map(|row| row.decision_time_utc)
                .filter(|time| *time >= start_utc && *time < end_utc),
        )
        .chain(
            snapshot
                .events
                .iter()
                .map(|event| event.at_utc)
                .filter(|time| *time >= start_utc && *time < end_utc),
        )
        .chain(
            snapshot
                .candles
                .iter()
                .map(|row| row.candle.close_time_utc)
                .filter(|time| *time >= start_utc && *time < end_utc),
        )
        .filter(|time| *time <= receipt_cutoff_utc)
        .max()
        .unwrap_or(start_utc)
}

fn has_daily_evidence(
    snapshot: &AutomationReviewSnapshot,
    fills: &[&backcraft_contracts::AutomationReviewFill],
    has_opening_equity: bool,
    has_current_equity: bool,
    start: UtcTimestamp,
    cutoff: UtcTimestamp,
) -> bool {
    has_opening_equity
        || has_current_equity
        || !fills.is_empty()
        || snapshot
            .events
            .iter()
            .any(|event| event.at_utc >= start && event.at_utc <= cutoff)
        || snapshot.candles.iter().any(|candle| {
            candle.candle.close_time_utc >= start && candle.candle.close_time_utc <= cutoff
        })
}

fn checked_count(count: usize, message: &'static str) -> Result<u64, LabError> {
    u64::try_from(count).map_err(|_| LabError::ResourceLimit(message.into()))
}

fn push_reason(reasons: &mut Vec<Unavailable>, reason: Unavailable) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}
