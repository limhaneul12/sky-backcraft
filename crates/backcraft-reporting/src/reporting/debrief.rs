//! Pure operational debrief and account-level composite daily settlement projections.

use super::automation_review;
use super::metrics::{kst_day_utc_bounds, utc_to_kst_date_string};
use backcraft_contracts::{
    AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION, AlexandriaDebriefReceipt, AlexandriaSessionDigest,
    AssetQuantity, AutomationDailyDebrief, AutomationDailyDebriefCompleteness,
    AutomationDailyDebriefUnavailableReason as Unavailable, AutomationReviewSnapshot,
    AutomationSessionId, AutomationSessionMode, CandleObservation, ContentHash,
    DebriefEquityObservation, DebriefSourceDigestVersion, LabError, MarketId, QuoteAmount,
    SignedAmount, UtcTimestamp, alexandria_daily_debrief_logical_key,
};
use rust_decimal::Decimal;

mod receipts;
mod session_metrics;
mod session_slice;
mod settlement;
mod validation;

pub use settlement::{
    AccountDailySettlementInput, AccountDailySettlementSessionInput,
    OwnedAccountDailySettlementInputs, OwnedDailySettlementSession,
    project_account_daily_settlement,
};
pub use validation::is_valid_debrief_equity_observation;

use receipts::match_single_session_alexandria_receipt;
use session_metrics::derive_session_accounting_metrics;
use session_slice::{project_bounded_session_slice, project_snapshot_session_slice};
use validation::validate_debrief_equity_pair;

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

struct SessionAccountingMetrics {
    intraday_realized_pnl_krw: Option<SignedAmount>,
    intraday_net_pnl_krw: Option<SignedAmount>,
    cumulative_session_net_pnl_krw: Option<SignedAmount>,
    intraday_fees_krw: Option<QuoteAmount>,
    unavailable_reasons: Vec<Unavailable>,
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

fn push_reason(reasons: &mut Vec<Unavailable>, reason: Unavailable) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}
