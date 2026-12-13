//! Bounded-memory SQLite carry-forward period review and bounded daily debrief readers.
//!
//! Never loads whole-session snapshots or enforces whole-session 50k-fact / 32MiB ceilings.
//! Instead streams prior history strictly in SQLite execution order inside one `Deferred`
//! read transaction, reuses single-authority `allocate_order_fees` and `PeriodAccountingFold`,
//! and pins pagination to immutable durable watermarks.

use super::{
    Store, decode_review_candle, decode_review_decision, find_opening_snapshot,
    load_opening_balances, load_position_releases, load_review_session, opening_base_quantity,
    parse_decimal, parse_event_kind, parse_side, read_review_decision_row, validate_signal_event,
};
use crate::storage::{json_error, sql_error};
use backcraft_contracts::{
    AUTOMATION_PERIOD_REVIEW_SCHEMA_VERSION, AssetQuantity, AutomationEvent, AutomationFillView,
    AutomationIntentId, AutomationOrderIdentifier, AutomationOrderState,
    AutomationPeriodCarryForwardState, AutomationPeriodCompleteness, AutomationPeriodDecisionItem,
    AutomationPeriodFillItem, AutomationPeriodReviewPage, AutomationPeriodSummary,
    AutomationReviewAction, AutomationReviewLedgerVersion, AutomationReviewOpeningInventory,
    AutomationReviewPositionRelease, AutomationReviewSession, AutomationSessionId,
    AutomationSessionView, CandleObservation, ContentHash, DebriefEquityMarkBasis,
    DebriefEquityObservation, FrozenPolicyRevision, LabError, MAX_AUTOMATION_REVIEW_BYTES,
    MarketId, PriceKrw, QuoteAmount, UtcTimestamp, validate_period_review_window,
};
use backcraft_reporting::reporting::automation_review::{
    PeriodAccountingFold, PeriodBoundaryFlags, PeriodFillStep, PeriodFoldCompletion,
    PeriodFoldOutcome, allocate_order_fees,
};
use backcraft_reporting::reporting::debrief::{
    BoundedDailyDebriefSource, is_valid_debrief_equity_observation,
};
use backcraft_reporting::reporting::metrics::utc_to_kst_date_string;
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, params_from_iter,
    types::Value as SqlValue,
};
use rust_decimal::Decimal;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const MAX_EVENT_DETAIL_PROBE_BYTES: i64 = 1_048_576;
const MAX_MISSING_FEE_ACCRUAL_WARNINGS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LedgerFence {
    as_of_recorded_at_utc: UtcTimestamp,
    max_receipt_sequence: u64,
    max_event_sequence: u64,
}

#[derive(Debug, Clone)]
struct OrderScanSummary {
    period_order_count: u64,
    before_start: PeriodBoundaryFlags,
    by_end: PeriodBoundaryFlags,
    warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
struct ResolvedOrderAtFence {
    paid_fee_krw: Decimal,
    unresolved: bool,
}

#[derive(Debug, Clone, Copy)]
struct PeriodDecisionCounts {
    total: u64,
    warmup_records: u64,
    buy_signals: u64,
    sell_signals: u64,
    hold_signals: u64,
    rejected_intents: u64,
}

struct FencedPeriodEvaluation {
    opening_inventory: Option<AutomationReviewOpeningInventory>,
    position_releases: Vec<AutomationReviewPositionRelease>,
    opening_state: AutomationPeriodCarryForwardState,
    closing_state: AutomationPeriodCarryForwardState,
    summary: AutomationPeriodSummary,
    completeness: AutomationPeriodCompleteness,
    insufficient_evidence_reasons: Vec<String>,
    warnings: Vec<String>,
    decisions_total_count: u64,
    fills_total_count: u64,
    decisions: Vec<AutomationPeriodDecisionItem>,
    fills: Vec<AutomationPeriodFillItem>,
    version: AutomationReviewLedgerVersion,
}

#[derive(Serialize)]
struct PeriodVersionDigestInput<'a> {
    schema_version: &'static str,
    session_id: &'a AutomationSessionId,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    as_of_recorded_at_utc: UtcTimestamp,
    max_receipt_sequence: u64,
    max_event_sequence: u64,
    completeness: AutomationPeriodCompleteness,
    insufficient_evidence_reasons: &'a [String],
    opening_state: &'a AutomationPeriodCarryForwardState,
    closing_state: &'a AutomationPeriodCarryForwardState,
    summary: &'a AutomationPeriodSummary,
    decisions_total_count: u64,
    fills_total_count: u64,
    opening_inventory: Option<&'a AutomationReviewOpeningInventory>,
    position_releases: &'a [AutomationReviewPositionRelease],
    facts_digest: &'a ContentHash,
}

#[derive(Debug, Clone, Copy)]
struct FoldRunOptions {
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    include_end: bool,
    fence: LedgerFence,
    head_max_event_sequence: u64,
    collect_page: bool,
    offset: u32,
    limit: u32,
}

struct StreamedFoldResult {
    fold: PeriodAccountingFold,
    order_scan: OrderScanSummary,
    opening_inventory: Option<AutomationReviewOpeningInventory>,
    releases_before_start: Vec<AutomationReviewPositionRelease>,
    releases_in_period: Vec<AutomationReviewPositionRelease>,
    facts_digest: ContentHash,
    fills_page: Vec<AutomationPeriodFillItem>,
}

impl Store {
    /// Read a bounded, version-pinned period ledger and decision review for a long session.
    ///
    /// Streams prior history inside one `Deferred` read transaction without materializing the
    /// whole session snapshot or hitting whole-session 50k-fact / 32MiB ceilings.
    ///
    /// # Errors
    /// Returns [`LabError::InvalidConfig`] for invalid session/bounds/pagination/watermarks,
    /// [`LabError::InputHashMismatch`] when a pinned `ledger_version.version_digest` mismatches,
    /// [`LabError::DataCorrupt`] for corrupt stored facts, or SQLite/overflow errors.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the PeriodReview query fields directly without inventing a duplicate request wrapper"
    )]
    pub fn automation_review_period(
        &mut self,
        session_id: &AutomationSessionId,
        kst_date: Option<&str>,
        period_start_utc: Option<UtcTimestamp>,
        period_end_utc: Option<UtcTimestamp>,
        pinned_version: Option<&AutomationReviewLedgerVersion>,
        offset: u32,
        limit: Option<u32>,
    ) -> Result<AutomationPeriodReviewPage, LabError> {
        let validated = validate_period_review_window(
            kst_date,
            period_start_utc,
            period_end_utc,
            offset,
            limit,
        )?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(sql_error)?;
        let (session, frozen_policy) = load_review_session(&transaction, session_id)?;
        let head = load_head_watermarks(&transaction, session_id, &session)?;

        let (active_fence, is_pinned) = if let Some(pinned) = pinned_version {
            validate_pinned_watermarks(pinned, &session, head)?;
            (
                LedgerFence {
                    as_of_recorded_at_utc: pinned.as_of_recorded_at_utc,
                    max_receipt_sequence: pinned.max_receipt_sequence,
                    max_event_sequence: pinned.max_event_sequence,
                },
                true,
            )
        } else {
            (head, false)
        };

        let evaluation = evaluate_fenced_period(
            &transaction,
            &session,
            &frozen_policy,
            FoldRunOptions {
                period_start_utc: validated.period_start_utc,
                period_end_utc: validated.period_end_utc,
                include_end: false,
                fence: active_fence,
                head_max_event_sequence: head.max_event_sequence,
                collect_page: true,
                offset: validated.offset,
                limit: validated.limit,
            },
        )?;

        if let Some(pinned) = pinned_version
            && evaluation.version.version_digest != pinned.version_digest
        {
            return Err(LabError::InputHashMismatch(
                "pinned ledger_version digest does not match durable session history".into(),
            ));
        }

        let (latest_ledger_version, correction_available, late_fill_count_after_version) =
            if is_pinned {
                resolve_pinned_correction(
                    &transaction,
                    &session,
                    &frozen_policy,
                    validated.period_start_utc,
                    validated.period_end_utc,
                    active_fence,
                    head,
                    &evaluation,
                )?
            } else {
                (evaluation.version.clone(), false, 0)
            };

        let next_offset = compute_next_page_offset(
            validated.offset,
            validated.limit,
            evaluation
                .decisions_total_count
                .max(evaluation.fills_total_count),
        )?;

        let page = AutomationPeriodReviewPage {
            schema_version: AUTOMATION_PERIOD_REVIEW_SCHEMA_VERSION.into(),
            session,
            kst_date: validated.kst_date,
            period_start_utc: validated.period_start_utc,
            period_end_utc: validated.period_end_utc,
            ledger_version: evaluation.version,
            latest_ledger_version,
            correction_available,
            late_fill_count_after_version,
            completeness: evaluation.completeness,
            insufficient_evidence_reasons: evaluation.insufficient_evidence_reasons,
            opening_state: evaluation.opening_state,
            closing_state: evaluation.closing_state,
            summary: evaluation.summary,
            opening_inventory: evaluation.opening_inventory,
            position_releases: evaluation.position_releases,
            offset: validated.offset,
            limit: validated.limit,
            decisions: evaluation.decisions,
            decisions_total_count: evaluation.decisions_total_count,
            fills: evaluation.fills,
            fills_total_count: evaluation.fills_total_count,
            next_offset,
            warnings: evaluation.warnings,
        };
        transaction.commit().map_err(sql_error)?;
        Ok(page)
    }

    /// Collect bounded KST-day debrief inputs via streaming carry-forward when the whole-session
    /// review snapshot hits its 50k-fact or 32MiB cap.
    ///
    /// # Errors
    /// Propagates SQLite, stored-row decoding, and decimal overflow errors.
    #[expect(
        clippy::too_many_arguments,
        reason = "binds the dashboard session, KST day bounds, observation clock, and pre-loaded boundary equity observations"
    )]
    pub fn automation_bounded_daily_debrief_inputs(
        &mut self,
        session_view: &AutomationSessionView,
        kst_date: &str,
        kst_start: UtcTimestamp,
        kst_end: UtcTimestamp,
        observed_at: UtcTimestamp,
        opening_equity: Option<&DebriefEquityObservation>,
        current_equity: Option<&DebriefEquityObservation>,
    ) -> Result<BoundedDailyDebriefSource, LabError> {
        let current_kst_date = utc_to_kst_date_string(observed_at)?;
        let historical_day = kst_date != current_kst_date;
        let (opening_valid, current_valid) = filter_valid_debrief_equities(
            session_view,
            kst_start,
            kst_end,
            observed_at,
            historical_day,
            opening_equity,
            current_equity,
        );

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(sql_error)?;
        let (session, _) = load_review_session(&transaction, &session_view.session_id)?;
        let head = load_head_watermarks(&transaction, &session.session_id, &session)?;
        let receipt_fence = load_watermarks_as_of(&transaction, &session.session_id, observed_at)?;

        let accounting_cutoff_utc = resolve_debrief_accounting_cutoff(
            &transaction,
            &session.session_id,
            kst_start,
            kst_end,
            observed_at,
            historical_day,
            current_valid,
            receipt_fence,
        )?;
        let include_end = !historical_day;

        let (start_mark, end_mark) = select_debrief_boundary_marks(
            &transaction,
            &session,
            opening_valid,
            current_valid,
            kst_start,
            accounting_cutoff_utc,
            historical_day,
        )?;

        let streamed = run_streamed_accounting_fold(
            &transaction,
            &session,
            &FoldRunOptions {
                period_start_utc: kst_start,
                period_end_utc: accounting_cutoff_utc,
                include_end,
                fence: receipt_fence,
                head_max_event_sequence: head.max_event_sequence,
                collect_page: false,
                offset: 0,
                limit: 1,
            },
        )?;
        let completion = PeriodFoldCompletion {
            before_start: streamed.order_scan.before_start,
            by_end: streamed.order_scan.by_end,
            releases_before_start: &streamed.releases_before_start,
            releases_in_period: &streamed.releases_in_period,
            start_mark: start_mark.as_ref(),
            end_mark: end_mark.as_ref(),
        };
        let opening_strategy_quantity = streamed
            .fold
            .clone()
            .finish_period_review(completion)?
            .opening_state
            .quantity;
        let accounting = streamed.fold.finish_daily_projection(completion)?;

        let BoundedDebriefActivity {
            executed_fill_count,
            late_received_fill_count,
            latest_late_fill_recorded_at_utc,
            observed_until_utc,
            has_daily_evidence,
        } = collect_bounded_debrief_activity(
            &transaction,
            &session.session_id,
            kst_start,
            kst_end,
            accounting_cutoff_utc,
            observed_at,
            receipt_fence.max_event_sequence,
        )?;

        transaction.commit().map_err(sql_error)?;
        Ok(BoundedDailyDebriefSource {
            session_id: session.session_id,
            mode: session.mode,
            market: session.market,
            accounting_cutoff_utc,
            accounting,
            opening_strategy_quantity,
            executed_fill_count,
            late_received_fill_count,
            latest_late_fill_recorded_at_utc,
            observed_until_utc,
            has_daily_evidence,
            facts_digest: streamed.facts_digest,
            opening_inventory: streamed.opening_inventory,
            start_mark,
            end_mark,
        })
    }
}

fn validate_pinned_watermarks(
    pinned: &AutomationReviewLedgerVersion,
    session: &AutomationReviewSession,
    head: LedgerFence,
) -> Result<(), LabError> {
    if pinned.max_receipt_sequence > head.max_receipt_sequence {
        return Err(LabError::InvalidConfig(
            "pinned ledger_version max_receipt_sequence exceeds stored session fills".into(),
        ));
    }
    if pinned.max_event_sequence > head.max_event_sequence {
        return Err(LabError::InvalidConfig(
            "pinned ledger_version max_event_sequence exceeds stored session events".into(),
        ));
    }
    if pinned.as_of_recorded_at_utc < session.created_at_utc {
        return Err(LabError::InvalidConfig(
            "pinned ledger_version predates session creation".into(),
        ));
    }
    if pinned.as_of_recorded_at_utc > head.as_of_recorded_at_utc {
        return Err(LabError::InvalidConfig(
            "pinned ledger_version as_of_recorded_at_utc exceeds durable session history".into(),
        ));
    }
    Ok(())
}

fn load_head_watermarks(
    connection: &Connection,
    session_id: &AutomationSessionId,
    session: &AutomationReviewSession,
) -> Result<LedgerFence, LabError> {
    let max_receipt: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(receipt_sequence),0) FROM automation_fills WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let max_event: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM automation_session_events WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let max_receipt_sequence = u64::try_from(max_receipt)
        .map_err(|_| LabError::DataCorrupt("negative fill receipt sequence watermark".into()))?;
    let max_event_sequence = u64::try_from(max_event)
        .map_err(|_| LabError::DataCorrupt("negative session event sequence watermark".into()))?;

    let raw_timestamps: [Option<String>; 7] = [
        query_optional_text(
            connection,
            "SELECT MAX(created_at_utc) FROM automation_intents WHERE session_id=?1",
            [session_id.as_str()],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(created_at_utc) FROM automation_orders WHERE session_id=?1",
            [session_id.as_str()],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(updated_at_utc) FROM automation_orders WHERE session_id=?1",
            [session_id.as_str()],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(created_at_utc) FROM automation_fills WHERE session_id=?1",
            [session_id.as_str()],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(f.observed_at_utc) FROM automation_fee_accruals f \
             JOIN automation_orders o USING(client_identifier) WHERE o.session_id=?1",
            [session_id.as_str()],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(at_utc) FROM automation_session_events WHERE session_id=?1",
            [session_id.as_str()],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(released_at_utc) FROM automation_position_releases WHERE session_id=?1",
            [session_id.as_str()],
        )?,
    ];
    let mut as_of = session.created_at_utc.max(session.updated_at_utc);
    for raw in raw_timestamps.into_iter().flatten() {
        let parsed = UtcTimestamp::parse_rfc3339(&raw)?;
        if parsed > as_of {
            as_of = parsed;
        }
    }
    Ok(LedgerFence {
        as_of_recorded_at_utc: as_of,
        max_receipt_sequence,
        max_event_sequence,
    })
}

fn load_watermarks_as_of(
    connection: &Connection,
    session_id: &AutomationSessionId,
    as_of_utc: UtcTimestamp,
) -> Result<LedgerFence, LabError> {
    let as_of_text = as_of_utc.to_rfc3339();
    let max_receipt: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(receipt_sequence),0) FROM automation_fills \
             WHERE session_id=?1 AND created_at_utc<=?2",
            params![session_id.as_str(), as_of_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let max_event: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM automation_session_events \
             WHERE session_id=?1 AND at_utc<=?2",
            params![session_id.as_str(), as_of_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    Ok(LedgerFence {
        as_of_recorded_at_utc: as_of_utc,
        max_receipt_sequence: u64::try_from(max_receipt)
            .map_err(|_| LabError::DataCorrupt("negative fill receipt sequence".into()))?,
        max_event_sequence: u64::try_from(max_event)
            .map_err(|_| LabError::DataCorrupt("negative session event sequence".into()))?,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "checks pinned watermark against head to surface late-fill corrections without altering the pinned page"
)]
fn resolve_pinned_correction(
    connection: &Connection,
    session: &AutomationReviewSession,
    frozen_policy: &FrozenPolicyRevision,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    active_fence: LedgerFence,
    head: LedgerFence,
    evaluation: &FencedPeriodEvaluation,
) -> Result<(AutomationReviewLedgerVersion, bool, u64), LabError> {
    let late_fills = count_late_fills_after_fence(
        connection,
        &session.session_id,
        active_fence.max_receipt_sequence,
        period_end_utc,
    )?;
    let other_change = late_fills > 0
        || (evaluation.completeness == AutomationPeriodCompleteness::PartialWindow
            && head.as_of_recorded_at_utc >= period_end_utc)
        || has_other_period_changes_after_fence(
            connection,
            &session.session_id,
            period_start_utc,
            period_end_utc,
            active_fence,
            head,
        )?;
    if !other_change {
        return Ok((evaluation.version.clone(), false, 0));
    }
    let head_eval = evaluate_fenced_period(
        connection,
        session,
        frozen_policy,
        FoldRunOptions {
            period_start_utc,
            period_end_utc,
            include_end: false,
            fence: head,
            head_max_event_sequence: head.max_event_sequence,
            collect_page: false,
            offset: 0,
            limit: 1,
        },
    )?;
    let available = head_eval.version != evaluation.version || late_fills > 0;
    Ok((head_eval.version, available, late_fills))
}

fn compute_next_page_offset(
    offset: u32,
    limit: u32,
    max_total: u64,
) -> Result<Option<u32>, LabError> {
    let page_end = u64::from(offset)
        .checked_add(u64::from(limit))
        .ok_or_else(|| {
            LabError::ResourceLimit("automation period review page offset overflow".into())
        })?;
    if page_end < max_total {
        Ok(Some(offset.checked_add(limit).ok_or_else(|| {
            LabError::ResourceLimit("automation period review next_offset overflow".into())
        })?))
    } else {
        Ok(None)
    }
}

fn filter_valid_debrief_equities<'a>(
    session_view: &AutomationSessionView,
    kst_start: UtcTimestamp,
    kst_end: UtcTimestamp,
    observed_at: UtcTimestamp,
    historical_day: bool,
    opening_equity: Option<&'a DebriefEquityObservation>,
    current_equity: Option<&'a DebriefEquityObservation>,
) -> (
    Option<&'a DebriefEquityObservation>,
    Option<&'a DebriefEquityObservation>,
) {
    let opening_valid = opening_equity.filter(|obs| {
        is_valid_debrief_equity_observation(
            obs,
            &session_view.account_identity,
            session_view.mode,
            observed_at,
            Some(kst_start),
            None,
        )
    });
    let current_valid = current_equity.filter(|obs| {
        is_valid_debrief_equity_observation(
            obs,
            &session_view.account_identity,
            session_view.mode,
            observed_at,
            historical_day.then_some(kst_end),
            Some(kst_start),
        )
    });
    (opening_valid, current_valid)
}

#[expect(
    clippy::too_many_arguments,
    reason = "resolves debrief economic cutoff for historical or in-progress KST day from bounded storage queries"
)]
fn resolve_debrief_accounting_cutoff(
    connection: &Connection,
    session_id: &AutomationSessionId,
    kst_start: UtcTimestamp,
    kst_end: UtcTimestamp,
    observed_at: UtcTimestamp,
    historical_day: bool,
    current_valid: Option<&DebriefEquityObservation>,
    receipt_fence: LedgerFence,
) -> Result<UtcTimestamp, LabError> {
    if historical_day {
        Ok(kst_end)
    } else if let Some(valid) = current_valid {
        Ok(valid.observed_at_utc)
    } else {
        latest_economic_cutoff_bounded(
            connection,
            session_id,
            kst_start,
            kst_end,
            observed_at,
            receipt_fence.max_receipt_sequence,
            receipt_fence.max_event_sequence,
        )
    }
}

fn select_debrief_boundary_marks(
    connection: &Connection,
    session: &AutomationReviewSession,
    opening_valid: Option<&DebriefEquityObservation>,
    current_valid: Option<&DebriefEquityObservation>,
    kst_start: UtcTimestamp,
    accounting_cutoff_utc: UtcTimestamp,
    historical_day: bool,
) -> Result<(Option<CandleObservation>, Option<CandleObservation>), LabError> {
    let base_currency = session.market.base.code();
    let start_mark = select_bounded_equity_mark(
        connection,
        session,
        opening_valid,
        base_currency,
        kst_start,
        true,
    )?;
    let end_mark = select_bounded_equity_mark(
        connection,
        session,
        current_valid,
        base_currency,
        accounting_cutoff_utc,
        historical_day,
    )?;
    Ok((start_mark, end_mark))
}

fn evaluate_fenced_period(
    connection: &Connection,
    session: &AutomationReviewSession,
    frozen_policy: &FrozenPolicyRevision,
    options: FoldRunOptions,
) -> Result<FencedPeriodEvaluation, LabError> {
    let streamed = run_streamed_accounting_fold(connection, session, &options)?;
    let end_mark = if streamed.fold.current_quantity() > Decimal::ZERO {
        load_period_closing_mark(
            connection,
            session,
            options.period_end_utc,
            options.fence.as_of_recorded_at_utc,
            streamed.fold.last_fill_at_utc(),
        )?
    } else {
        None
    };

    let outcome: PeriodFoldOutcome = streamed.fold.finish_period_review(PeriodFoldCompletion {
        before_start: streamed.order_scan.before_start,
        by_end: streamed.order_scan.by_end,
        releases_before_start: &streamed.releases_before_start,
        releases_in_period: &streamed.releases_in_period,
        start_mark: None,
        end_mark: end_mark.as_ref(),
    })?;

    let decision_counts = count_period_decisions(
        connection,
        &session.session_id,
        options.period_start_utc,
        options.period_end_utc,
        options.fence,
        options.head_max_event_sequence,
    )?;

    let decisions = if options.collect_page {
        load_period_decision_page(connection, session, frozen_policy, options)?
    } else {
        Vec::new()
    };

    let has_period_evidence = outcome.period_fill_count > 0
        || decision_counts.total > 0
        || streamed.order_scan.period_order_count > 0
        || has_period_candle_or_event_evidence(
            connection,
            &session.session_id,
            options.period_start_utc,
            options.period_end_utc,
            options.fence,
        )?;

    let (completeness, insufficient_evidence_reasons) = classify_period_completeness(
        session.created_at_utc,
        options.period_end_utc,
        options.fence.as_of_recorded_at_utc,
        has_period_evidence,
        &outcome,
    );

    let mut warnings = streamed.order_scan.warnings;
    for warning in &outcome.warnings {
        if !warnings.contains(warning) {
            warnings.push(warning.clone());
        }
    }

    let summary = build_period_summary(
        decision_counts,
        streamed.order_scan.period_order_count,
        &outcome,
    );

    let mut position_releases = streamed.releases_before_start;
    position_releases.extend(streamed.releases_in_period);

    let version_digest = compute_period_version_digest(
        &session.session_id,
        options,
        completeness,
        &insufficient_evidence_reasons,
        &outcome,
        &summary,
        decision_counts.total,
        streamed.opening_inventory.as_ref(),
        &position_releases,
        &streamed.facts_digest,
    )?;

    Ok(FencedPeriodEvaluation {
        opening_inventory: streamed.opening_inventory,
        position_releases,
        opening_state: outcome.opening_state,
        closing_state: outcome.closing_state,
        summary,
        completeness,
        insufficient_evidence_reasons,
        warnings,
        decisions_total_count: decision_counts.total,
        fills_total_count: outcome.period_fill_count,
        decisions,
        fills: streamed.fills_page,
        version: AutomationReviewLedgerVersion {
            as_of_recorded_at_utc: options.fence.as_of_recorded_at_utc,
            max_receipt_sequence: options.fence.max_receipt_sequence,
            max_event_sequence: options.fence.max_event_sequence,
            version_digest,
        },
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "binds every deterministic watermark, carry-forward checkpoint, summary, and facts hash into one canonical digest"
)]
fn compute_period_version_digest(
    session_id: &AutomationSessionId,
    options: FoldRunOptions,
    completeness: AutomationPeriodCompleteness,
    insufficient_evidence_reasons: &[String],
    outcome: &PeriodFoldOutcome,
    summary: &AutomationPeriodSummary,
    decisions_total_count: u64,
    opening_inventory: Option<&AutomationReviewOpeningInventory>,
    position_releases: &[AutomationReviewPositionRelease],
    facts_digest: &ContentHash,
) -> Result<ContentHash, LabError> {
    ContentHash::of_value(&PeriodVersionDigestInput {
        schema_version: AUTOMATION_PERIOD_REVIEW_SCHEMA_VERSION,
        session_id,
        period_start_utc: options.period_start_utc,
        period_end_utc: options.period_end_utc,
        as_of_recorded_at_utc: options.fence.as_of_recorded_at_utc,
        max_receipt_sequence: options.fence.max_receipt_sequence,
        max_event_sequence: options.fence.max_event_sequence,
        completeness,
        insufficient_evidence_reasons,
        opening_state: &outcome.opening_state,
        closing_state: &outcome.closing_state,
        summary,
        decisions_total_count,
        fills_total_count: outcome.period_fill_count,
        opening_inventory,
        position_releases,
        facts_digest,
    })
}

fn classify_period_completeness(
    session_created_at_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    as_of_recorded_at_utc: UtcTimestamp,
    has_period_evidence: bool,
    outcome: &PeriodFoldOutcome,
) -> (AutomationPeriodCompleteness, Vec<String>) {
    let mut reasons = Vec::new();
    if period_end_utc <= session_created_at_utc {
        push_unique(&mut reasons, "PERIOD_BEFORE_SESSION_START");
    }
    if let Some(reason) = outcome.opening_state.unavailable_reason.as_deref() {
        push_unique(&mut reasons, reason);
    }
    if let Some(reason) = outcome.closing_state.unavailable_reason.as_deref() {
        push_unique(&mut reasons, reason);
    }
    if !has_period_evidence {
        push_unique(&mut reasons, "NO_PERIOD_EVIDENCE_CAPTURED");
    }
    let completeness = if !reasons.is_empty() {
        AutomationPeriodCompleteness::InsufficientEvidence
    } else if as_of_recorded_at_utc < period_end_utc {
        AutomationPeriodCompleteness::PartialWindow
    } else if outcome.period_fill_count == 0 {
        AutomationPeriodCompleteness::CompleteZeroTrades
    } else {
        AutomationPeriodCompleteness::CompleteWithTrades
    };
    (completeness, reasons)
}

fn build_period_summary(
    decision_counts: PeriodDecisionCounts,
    period_order_count: u64,
    outcome: &PeriodFoldOutcome,
) -> AutomationPeriodSummary {
    AutomationPeriodSummary {
        decision_count: decision_counts
            .total
            .saturating_sub(decision_counts.warmup_records),
        warmup_record_count: decision_counts.warmup_records,
        buy_signal_count: decision_counts.buy_signals,
        sell_signal_count: decision_counts.sell_signals,
        hold_signal_count: decision_counts
            .hold_signals
            .saturating_sub(decision_counts.warmup_records),
        rejected_intent_count: decision_counts.rejected_intents,
        order_count: period_order_count,
        fill_count: outcome.period_fill_count,
        late_received_fill_count: outcome.late_received_fill_count,
        buy_funds_krw: outcome.buy_funds_krw,
        sell_funds_krw: outcome.sell_funds_krw,
        paid_fees_krw: outcome.paid_fees_krw,
        net_quote_cashflow_krw: outcome.net_quote_cashflow_krw,
        realized_pnl_krw: outcome.realized_pnl_krw.clone(),
        remaining_volume: outcome.remaining_volume,
        remaining_cost_krw: outcome.remaining_cost_krw,
        mark_price_krw: outcome.mark_price_krw,
        mark_at_utc: outcome.mark_at_utc,
        mark_observation_id: outcome.mark_observation_id.clone(),
        mark_content_digest: outcome.mark_content_digest.clone(),
        unrealized_pnl_krw: outcome.unrealized_pnl_krw.clone(),
    }
}

fn run_streamed_accounting_fold(
    connection: &Connection,
    session: &AutomationReviewSession,
    options: &FoldRunOptions,
) -> Result<StreamedFoldResult, LabError> {
    let opening_inventory = load_opening_inventory_fenced(connection, session, options.fence)?;
    let (releases_before_start, releases_in_period) = load_fenced_position_releases(
        connection,
        &session.session_id,
        options.period_start_utc,
        options.period_end_utc,
        options.include_end,
        options.fence,
    )?;

    let (order_scan, historical_paid_overrides) = scan_relevant_orders(
        connection,
        session,
        options.period_start_utc,
        options.period_end_utc,
        options.include_end,
        options.fence,
    )?;

    let mut fold = PeriodAccountingFold::new(
        opening_inventory.as_ref(),
        options.period_start_utc,
        options.period_end_utc,
        options.include_end,
    )?;

    let (facts_digest, fills_page) = stream_fills_into_fold(
        connection,
        session,
        options,
        &order_scan,
        &historical_paid_overrides,
        &mut fold,
    )?;

    Ok(StreamedFoldResult {
        fold,
        order_scan,
        opening_inventory,
        releases_before_start,
        releases_in_period,
        facts_digest,
        fills_page,
    })
}

fn load_opening_inventory_fenced(
    connection: &Connection,
    session: &AutomationReviewSession,
    fence: LedgerFence,
) -> Result<Option<AutomationReviewOpeningInventory>, LabError> {
    let first_order_raw = query_optional_text(
        connection,
        "SELECT MIN(created_at_utc) FROM automation_orders \
         WHERE session_id=?1 AND created_at_utc<=?2",
        params![
            session.session_id.as_str(),
            fence.as_of_recorded_at_utc.to_rfc3339()
        ],
    )?;
    let Some(first_order_raw) = first_order_raw else {
        return Ok(None);
    };
    let first_order_at = UtcTimestamp::parse_rfc3339(&first_order_raw)?;
    let account_identity: String = connection
        .query_row(
            "SELECT account_identity FROM automation_sessions WHERE session_id=?1",
            [session.session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let Some(metadata) =
        find_opening_snapshot(connection, session, &account_identity, first_order_at)?
    else {
        return Ok(None);
    };
    let balances = load_opening_balances(connection, &metadata)?;
    let base_quantity = opening_base_quantity(&balances, session.market.base.code())?;
    Ok(Some(AutomationReviewOpeningInventory {
        snapshot_sequence: metadata.sequence,
        source_mode: session.mode,
        observed_at_utc: metadata.observed_at_utc,
        base_quantity,
        balances_digest: metadata.balances_digest,
    }))
}

fn load_fenced_position_releases(
    connection: &Connection,
    session_id: &AutomationSessionId,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    include_end: bool,
    fence: LedgerFence,
) -> Result<
    (
        Vec<AutomationReviewPositionRelease>,
        Vec<AutomationReviewPositionRelease>,
    ),
    LabError,
> {
    let all = load_position_releases(connection, session_id)?;
    let fenced = all
        .into_iter()
        .filter(|release| release.released_at_utc <= fence.as_of_recorded_at_utc)
        .collect::<Vec<_>>();
    if fenced.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let last_fill_recorded = query_optional_text(
        connection,
        "SELECT MAX(created_at_utc) FROM automation_fills \
         WHERE session_id=?1 AND receipt_sequence<=?2",
        params![session_id.as_str(), to_sql_i64(fence.max_receipt_sequence)?],
    )?
    .map(|raw| UtcTimestamp::parse_rfc3339(&raw))
    .transpose()?;
    let mut before_start = Vec::new();
    let mut in_period = Vec::new();
    for release in fenced {
        if release.quantity.get() <= Decimal::ZERO
            || last_fill_recorded.is_some_and(|time| release.released_at_utc < time)
        {
            return Err(LabError::DataCorrupt(
                "position release is empty or precedes a session fill".into(),
            ));
        }
        if release.released_at_utc < period_start_utc {
            before_start.push(release);
        } else if release.released_at_utc < period_end_utc
            || (include_end && release.released_at_utc == period_end_utc)
        {
            in_period.push(release);
        }
    }
    Ok((before_start, in_period))
}

#[expect(
    clippy::too_many_lines,
    reason = "single streaming SQLite scan validates order metadata, fee accruals, and historical order reconstruction in O(1) memory"
)]
fn scan_relevant_orders(
    connection: &Connection,
    session: &AutomationReviewSession,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    include_end: bool,
    fence: LedgerFence,
) -> Result<(OrderScanSummary, BTreeMap<String, Decimal>), LabError> {
    let comparator = if include_end { "<=" } else { "<" };
    let sql = format!(
        "SELECT o.client_identifier, o.market, o.side, o.state, \
                o.executed_volume, o.paid_fee_krw, o.trades_count, \
                o.decision_mark_krw, o.created_at_utc, o.updated_at_utc, \
                (SELECT COUNT(*) FROM automation_fills f \
                  WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                    AND f.receipt_sequence<=?3), \
                (SELECT COUNT(*) FROM automation_fills f \
                  WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                    AND f.receipt_sequence>?3), \
                (SELECT MIN(f.trade_time_utc) FROM automation_fills f \
                  WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                    AND f.receipt_sequence<=?3) \
         FROM automation_orders o \
         WHERE o.session_id=?1 \
           AND o.created_at_utc<=?2 \
           AND ( \
             o.created_at_utc {comparator} ?4 \
             OR EXISTS ( \
               SELECT 1 FROM automation_fills f \
               WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                 AND f.receipt_sequence<=?3 AND f.trade_time_utc {comparator} ?4 \
             ) \
           ) \
         ORDER BY o.created_at_utc, o.client_identifier"
    );
    let mut statement = connection.prepare(&sql).map_err(sql_error)?;
    let mut accrual_stmt = connection
        .prepare(
            "SELECT sequence, delta_paid_fee_krw, cumulative_paid_fee_krw, observed_at_utc \
             FROM automation_fee_accruals \
             WHERE client_identifier=?1 AND observed_at_utc<=?2 \
             ORDER BY sequence",
        )
        .map_err(sql_error)?;
    let mut fill_vol_stmt = connection
        .prepare(
            "SELECT volume FROM automation_fills \
             WHERE session_id=?1 AND client_identifier=?2 AND receipt_sequence<=?3",
        )
        .map_err(sql_error)?;
    let mut reconciled_stmt = connection
        .prepare(
            "SELECT CASE WHEN length(CAST(detail_json AS BLOB))<=?4 THEN detail_json END \
             FROM automation_session_events \
             WHERE session_id=?1 AND sequence<=?2 AND kind='ORDER_RECONCILED' \
               AND CASE WHEN kind='ORDER_RECONCILED' AND length(CAST(detail_json AS BLOB))<=?4 \
                        THEN json_extract(detail_json, '$.client_identifier') END = ?3 \
             ORDER BY sequence DESC LIMIT 1",
        )
        .map_err(sql_error)?;

    let as_of_text = fence.as_of_recorded_at_utc.to_rfc3339();
    let max_receipt_i64 = to_sql_i64(fence.max_receipt_sequence)?;
    let max_event_i64 = to_sql_i64(fence.max_event_sequence)?;
    let end_text = period_end_utc.to_rfc3339();

    let mut rows = statement
        .query(params![
            session.session_id.as_str(),
            as_of_text,
            max_receipt_i64,
            end_text,
        ])
        .map_err(sql_error)?;

    let mut summary = OrderScanSummary {
        period_order_count: 0,
        before_start: PeriodBoundaryFlags::default(),
        by_end: PeriodBoundaryFlags::default(),
        warnings: Vec::new(),
    };
    let mut missing_accrual_warning_count = 0_usize;
    let mut historical_paid_overrides = BTreeMap::new();

    while let Some(row) = rows.next().map_err(sql_error)? {
        let raw_identifier: String = row.get(0).map_err(sql_error)?;
        let raw_market: String = row.get(1).map_err(sql_error)?;
        let raw_side: String = row.get(2).map_err(sql_error)?;
        let raw_state: String = row.get(3).map_err(sql_error)?;
        let raw_executed_volume: String = row.get(4).map_err(sql_error)?;
        let raw_paid_fee: String = row.get(5).map_err(sql_error)?;
        let raw_trades_count: i64 = row.get(6).map_err(sql_error)?;
        let raw_decision_mark: String = row.get(7).map_err(sql_error)?;
        let raw_created_at: String = row.get(8).map_err(sql_error)?;
        let raw_updated_at: String = row.get(9).map_err(sql_error)?;
        let raw_fenced_fills: i64 = row.get(10).map_err(sql_error)?;
        let raw_post_fence_fills: i64 = row.get(11).map_err(sql_error)?;
        let raw_min_fill_time: Option<String> = row.get(12).map_err(sql_error)?;

        let identifier = AutomationOrderIdentifier::new(raw_identifier)?;
        let market = MarketId::parse_upbit(&raw_market)?;
        let _side = parse_side(&raw_side)?;
        let state = parse_order_state(&raw_state)?;
        let executed_volume = parse_decimal(&raw_executed_volume)?;
        let paid_fee = parse_decimal(&raw_paid_fee)?;
        let trades_count = u64::try_from(raw_trades_count)
            .map_err(|_| LabError::DataCorrupt("negative order trade count".into()))?;
        let decision_mark = parse_decimal(&raw_decision_mark)?;
        let created_at = UtcTimestamp::parse_rfc3339(&raw_created_at)?;
        let updated_at = UtcTimestamp::parse_rfc3339(&raw_updated_at)?;
        let fenced_fills = u64::try_from(raw_fenced_fills)
            .map_err(|_| LabError::DataCorrupt("negative fenced fill count".into()))?;
        let post_fence_fills = u64::try_from(raw_post_fence_fills)
            .map_err(|_| LabError::DataCorrupt("negative post-fence fill count".into()))?;
        let min_fill_time = raw_min_fill_time
            .as_deref()
            .map(UtcTimestamp::parse_rfc3339)
            .transpose()?;

        if market != session.market || decision_mark <= Decimal::ZERO || updated_at < created_at {
            return Err(LabError::DataCorrupt(
                "automation order differs from its session identity or timestamps".into(),
            ));
        }

        if created_at == fence.as_of_recorded_at_utc
            && fenced_fills == 0
            && order_created_after_event_fence(
                connection,
                &session.session_id,
                identifier.as_str(),
                fence.max_event_sequence,
            )?
        {
            continue;
        }

        if created_at >= period_start_utc
            && (created_at < period_end_utc || (include_end && created_at == period_end_utc))
        {
            summary.period_order_count =
                summary.period_order_count.checked_add(1).ok_or_else(|| {
                    LabError::ResourceLimit("automation period order count overflow".into())
                })?;
        }

        let (accrual_count, accrual_cumulative) =
            validate_order_fee_accruals(&mut accrual_stmt, identifier.as_str(), &as_of_text)?;

        let fenced_fill_volume = if fenced_fills > 0 {
            sum_order_fenced_fill_volume(
                &mut fill_vol_stmt,
                session.session_id.as_str(),
                identifier.as_str(),
                max_receipt_i64,
            )?
        } else {
            Decimal::ZERO
        };

        let mutated_after_fence = updated_at > fence.as_of_recorded_at_utc || post_fence_fills > 0;
        let resolved = if mutated_after_fence {
            let historical = resolve_historical_order_state(
                &mut reconciled_stmt,
                session.session_id.as_str(),
                max_event_i64,
                identifier.as_str(),
                accrual_cumulative,
                fenced_fill_volume,
                post_fence_fills,
            )?;
            historical_paid_overrides.insert(identifier.to_string(), historical.paid_fee_krw);
            historical
        } else {
            let terminal = is_terminal_order_state(state);
            let coverage_matches =
                fenced_fill_volume == executed_volume && fenced_fills == trades_count;
            ResolvedOrderAtFence {
                paid_fee_krw: paid_fee,
                unresolved: !terminal || !coverage_matches,
            }
        };

        if accrual_cumulative > resolved.paid_fee_krw {
            return Err(LabError::DataCorrupt(
                "automation fee accrual cumulative amount exceeds order paid fee".into(),
            ));
        }

        let mut order_unresolved = resolved.unresolved;
        if accrual_count > 0 && accrual_cumulative != resolved.paid_fee_krw {
            order_unresolved = true;
        }
        if accrual_count == 0 && !resolved.paid_fee_krw.is_zero() {
            missing_accrual_warning_count += 1;
            if missing_accrual_warning_count <= MAX_MISSING_FEE_ACCRUAL_WARNINGS {
                summary
                    .warnings
                    .push(format!("FEE_ACCRUAL_HISTORY_MISSING:{identifier}"));
            } else if missing_accrual_warning_count == MAX_MISSING_FEE_ACCRUAL_WARNINGS + 1 {
                summary
                    .warnings
                    .push("FEE_ACCRUAL_HISTORY_MISSING_TRUNCATED".into());
            }
        }
        if fenced_fills == 0 && !resolved.paid_fee_krw.is_zero() {
            order_unresolved = true;
        }

        let affects_before_start = created_at < period_start_utc
            || min_fill_time.is_some_and(|time| time < period_start_utc);
        if order_unresolved {
            summary.by_end.unresolved = true;
            if affects_before_start {
                summary.before_start.unresolved = true;
            }
        }
        if !resolved.paid_fee_krw.is_zero() {
            summary.by_end.nonzero_fee = true;
            if affects_before_start {
                summary.before_start.nonzero_fee = true;
            }
        }
    }

    Ok((summary, historical_paid_overrides))
}

fn validate_order_fee_accruals(
    statement: &mut rusqlite::Statement<'_>,
    client_identifier: &str,
    as_of_text: &str,
) -> Result<(u64, Decimal), LabError> {
    let mut rows = statement
        .query(params![client_identifier, as_of_text])
        .map_err(sql_error)?;
    let mut expected_sequence = 0_u64;
    let mut running_cumulative = Decimal::ZERO;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let raw_seq: i64 = row.get(0).map_err(sql_error)?;
        let raw_delta: String = row.get(1).map_err(sql_error)?;
        let raw_cumulative: String = row.get(2).map_err(sql_error)?;
        let raw_observed: String = row.get(3).map_err(sql_error)?;
        let _observed = UtcTimestamp::parse_rfc3339(&raw_observed)?;
        let seq = u64::try_from(raw_seq)
            .map_err(|_| LabError::DataCorrupt("negative automation fee sequence".into()))?;
        let delta = parse_decimal(&raw_delta)?;
        let cumulative = parse_decimal(&raw_cumulative)?;
        expected_sequence = expected_sequence
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("automation fee sequence overflow".into()))?;
        running_cumulative = running_cumulative.checked_add(delta).ok_or_else(|| {
            LabError::DataCorrupt("automation cumulative fee exceeds Decimal".into())
        })?;
        if seq != expected_sequence || delta < Decimal::ZERO || cumulative != running_cumulative {
            return Err(LabError::DataCorrupt(
                "automation fee accrual sequence or cumulative amount is inconsistent".into(),
            ));
        }
    }
    Ok((expected_sequence, running_cumulative))
}

fn sum_order_fenced_fill_volume(
    statement: &mut rusqlite::Statement<'_>,
    session_id: &str,
    client_identifier: &str,
    max_receipt_i64: i64,
) -> Result<Decimal, LabError> {
    let mut rows = statement
        .query(params![session_id, client_identifier, max_receipt_i64])
        .map_err(sql_error)?;
    let mut total = Decimal::ZERO;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let raw_vol: String = row.get(0).map_err(sql_error)?;
        let vol = parse_decimal(&raw_vol)?;
        total = total.checked_add(vol).ok_or_else(|| {
            LabError::ResourceLimit("automation order fill volume exceeds Decimal".into())
        })?;
    }
    Ok(total)
}

fn resolve_historical_order_state(
    reconciled_stmt: &mut rusqlite::Statement<'_>,
    session_id: &str,
    max_event_i64: i64,
    client_identifier: &str,
    accrual_cumulative: Decimal,
    fenced_fill_volume: Decimal,
    post_fence_fills: u64,
) -> Result<ResolvedOrderAtFence, LabError> {
    let detail_json: Option<Option<String>> = reconciled_stmt
        .query_row(
            params![
                session_id,
                max_event_i64,
                client_identifier,
                MAX_EVENT_DETAIL_PROBE_BYTES
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    let Some(Some(detail_json)) = detail_json else {
        return Ok(ResolvedOrderAtFence {
            paid_fee_krw: accrual_cumulative,
            unresolved: true,
        });
    };
    let detail: serde_json::Value = serde_json::from_str(&detail_json).map_err(json_error)?;
    let event_state = detail
        .get("state")
        .and_then(serde_json::Value::as_str)
        .map(parse_order_state)
        .transpose()?;
    let event_paid = parse_json_decimal(detail.get("paid_fee_krw"))?;
    let event_executed = parse_json_decimal(detail.get("executed_volume"))?;
    let paid_fee_krw = event_paid.unwrap_or(accrual_cumulative);
    let terminal = event_state.is_some_and(is_terminal_order_state);
    let volume_matches = event_executed.is_some_and(|vol| vol == fenced_fill_volume);
    Ok(ResolvedOrderAtFence {
        paid_fee_krw,
        unresolved: !terminal || post_fence_fills > 0 || !volume_matches,
    })
}

fn parse_json_decimal(value: Option<&serde_json::Value>) -> Result<Option<Decimal>, LabError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    if let Some(text) = value.as_str() {
        return Ok(Some(parse_decimal(text)?));
    }
    if let Some(number) = value.as_number() {
        return Ok(Some(backcraft_contracts::decimal_from_json_number(number)?));
    }
    Err(LabError::DataCorrupt(
        "order reconciliation event has non-decimal numeric field".into(),
    ))
}

#[expect(
    clippy::too_many_lines,
    reason = "single execution-order fill stream allocates fees via single authority, folds carry-forward state, and slices the requested page"
)]
fn stream_fills_into_fold(
    connection: &Connection,
    session: &AutomationReviewSession,
    options: &FoldRunOptions,
    order_scan: &OrderScanSummary,
    historical_paid_overrides: &BTreeMap<String, Decimal>,
    fold: &mut PeriodAccountingFold,
) -> Result<(ContentHash, Vec<AutomationPeriodFillItem>), LabError> {
    let comparator = if options.include_end { "<=" } else { "<" };
    let sql = format!(
        "SELECT f.trade_uuid, f.client_identifier, f.market, f.side, f.price_krw, \
                f.volume, f.funds_krw, f.trade_time_utc, f.source_digest, f.created_at_utc, \
                f.receipt_sequence, f.receipt_order_inferred, \
                o.market, o.side, o.paid_fee_krw, o.created_at_utc \
         FROM automation_fills f \
         LEFT JOIN automation_orders o \
           ON o.client_identifier = f.client_identifier AND o.session_id = f.session_id \
         WHERE f.session_id = ?1 \
           AND f.receipt_sequence <= ?2 \
           AND f.trade_time_utc {comparator} ?3 \
         ORDER BY f.trade_time_utc, f.receipt_sequence"
    );
    let mut fill_stmt = connection.prepare(&sql).map_err(sql_error)?;
    let mut order_fills_stmt = connection
        .prepare(
            "SELECT trade_uuid, funds_krw FROM automation_fills \
             WHERE session_id=?1 AND client_identifier=?2 AND receipt_sequence<=?3 \
             ORDER BY trade_time_utc, receipt_sequence",
        )
        .map_err(sql_error)?;

    let max_receipt_i64 = to_sql_i64(options.fence.max_receipt_sequence)?;
    let end_text = options.period_end_utc.to_rfc3339();
    let mut rows = fill_stmt
        .query(params![
            session.session_id.as_str(),
            max_receipt_i64,
            end_text
        ])
        .map_err(sql_error)?;

    let mut fee_cache = BTreeMap::<String, BTreeMap<String, Decimal>>::new();
    let mut hasher = Sha256::new();
    hasher.update(b"automation-period-fills-v1\n");
    let mut period_fill_index = 0_u64;
    let page_offset = u64::from(options.offset);
    let page_limit = usize::try_from(options.limit)
        .map_err(|_| LabError::ResourceLimit("automation period fill limit overflow".into()))?;
    let mut fills_page = Vec::new();

    while let Some(row) = rows.next().map_err(sql_error)? {
        let trade_uuid: String = row.get(0).map_err(sql_error)?;
        let raw_client_id: String = row.get(1).map_err(sql_error)?;
        let raw_market: String = row.get(2).map_err(sql_error)?;
        let raw_side: String = row.get(3).map_err(sql_error)?;
        let raw_price: String = row.get(4).map_err(sql_error)?;
        let raw_volume: String = row.get(5).map_err(sql_error)?;
        let raw_funds: String = row.get(6).map_err(sql_error)?;
        let raw_trade_time: String = row.get(7).map_err(sql_error)?;
        let raw_source_digest: String = row.get(8).map_err(sql_error)?;
        let raw_recorded_at: String = row.get(9).map_err(sql_error)?;
        let raw_receipt_seq: i64 = row.get(10).map_err(sql_error)?;
        let receipt_order_inferred: bool = row.get(11).map_err(sql_error)?;
        let order_market: Option<String> = row.get(12).map_err(sql_error)?;
        let order_side: Option<String> = row.get(13).map_err(sql_error)?;
        let order_paid_fee: Option<String> = row.get(14).map_err(sql_error)?;
        let order_created_at: Option<String> = row.get(15).map_err(sql_error)?;

        let (Some(order_market), Some(order_side), Some(order_paid_fee), Some(order_created_at)) =
            (order_market, order_side, order_paid_fee, order_created_at)
        else {
            return Err(LabError::DataCorrupt(
                "automation fill has no owned order".into(),
            ));
        };

        let client_identifier = AutomationOrderIdentifier::new(raw_client_id)?;
        let market = MarketId::parse_upbit(&raw_market)?;
        let side = parse_side(&raw_side)?;
        let price = PriceKrw::new(parse_decimal(&raw_price)?)?;
        let volume = AssetQuantity::new(parse_decimal(&raw_volume)?)?;
        let funds = QuoteAmount::new(parse_decimal(&raw_funds)?)?;
        let stored_trade_time_utc = UtcTimestamp::parse_rfc3339(&raw_trade_time)?;
        let recorded_at_utc = UtcTimestamp::parse_rfc3339(&raw_recorded_at)?;
        let source_digest = ContentHash::try_from(raw_source_digest)?;
        let receipt_sequence = u64::try_from(raw_receipt_seq)
            .map_err(|_| LabError::DataCorrupt("negative fill receipt sequence".into()))?;
        let order_created_at_utc = UtcTimestamp::parse_rfc3339(&order_created_at)?;

        if market != session.market
            || MarketId::parse_upbit(&order_market)? != market
            || parse_side(&order_side)? != side
            || receipt_sequence == 0
            || volume.get() <= Decimal::ZERO
            || funds.get() <= Decimal::ZERO
            || recorded_at_utc < stored_trade_time_utc
            || order_created_at_utc > options.fence.as_of_recorded_at_utc
        {
            return Err(LabError::DataCorrupt(
                "automation fill identity, order link, amounts, or clocks are invalid".into(),
            ));
        }

        let paid_fee = historical_paid_overrides
            .get(client_identifier.as_str())
            .copied()
            .map_or_else(|| parse_decimal(&order_paid_fee), Ok)?;
        let allocated_fee = resolve_fill_allocated_fee(
            &mut order_fills_stmt,
            &mut fee_cache,
            session.session_id.as_str(),
            client_identifier.as_str(),
            &trade_uuid,
            paid_fee,
            max_receipt_i64,
        )?;

        hasher.update(trade_uuid.as_bytes());
        hasher.update(b"|");
        hasher.update(client_identifier.as_str().as_bytes());
        hasher.update(b"|");
        hasher.update(receipt_sequence.to_le_bytes());
        hasher.update(b"|");
        hasher.update(stored_trade_time_utc.to_rfc3339().as_bytes());
        hasher.update(b"|");
        hasher.update(recorded_at_utc.to_rfc3339().as_bytes());
        hasher.update(b"|");
        hasher.update(raw_side.as_bytes());
        hasher.update(b"|");
        hasher.update(volume.get().to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(funds.get().to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(allocated_fee.to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(source_digest.as_str().as_bytes());
        hasher.update(b"\n");

        fold.push_fill(PeriodFillStep {
            side,
            volume: volume.get(),
            funds_krw: funds.get(),
            allocated_fee_krw: allocated_fee,
            stored_trade_time_utc,
            recorded_at_utc,
            receipt_sequence: Some(receipt_sequence),
            receipt_order_inferred,
        })?;

        if stored_trade_time_utc >= options.period_start_utc {
            if options.collect_page
                && period_fill_index >= page_offset
                && fills_page.len() < page_limit
            {
                let allocated_fee_krw = if order_scan.by_end.unresolved {
                    None
                } else {
                    Some(QuoteAmount::new(allocated_fee)?)
                };
                fills_page.push(AutomationPeriodFillItem {
                    fill: AutomationFillView {
                        trade_uuid,
                        client_identifier,
                        market,
                        side,
                        price_krw: price,
                        volume,
                        funds_krw: funds,
                        observed_at_utc: stored_trade_time_utc,
                    },
                    stored_trade_time_utc,
                    recorded_at_utc,
                    source_digest,
                    receipt_sequence,
                    receipt_order_inferred,
                    allocated_fee_krw,
                    late_received: recorded_at_utc >= options.period_end_utc,
                });
            }
            period_fill_index = period_fill_index.checked_add(1).ok_or_else(|| {
                LabError::ResourceLimit("automation period fill count overflow".into())
            })?;
        }
    }

    let facts_digest = ContentHash::try_from(format!("{:x}", hasher.finalize()))?;
    Ok((facts_digest, fills_page))
}

fn resolve_fill_allocated_fee(
    order_fills_stmt: &mut rusqlite::Statement<'_>,
    fee_cache: &mut BTreeMap<String, BTreeMap<String, Decimal>>,
    session_id: &str,
    client_identifier: &str,
    trade_uuid: &str,
    paid_fee: Decimal,
    max_receipt_i64: i64,
) -> Result<Decimal, LabError> {
    if let Some(entries) = fee_cache.get_mut(client_identifier)
        && let Some(fee) = entries.remove(trade_uuid)
    {
        if entries.is_empty() {
            fee_cache.remove(client_identifier);
        }
        return Ok(fee);
    }

    let mut rows = order_fills_stmt
        .query(params![session_id, client_identifier, max_receipt_i64])
        .map_err(sql_error)?;
    let mut order_fills = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let uuid: String = row.get(0).map_err(sql_error)?;
        let raw_funds: String = row.get(1).map_err(sql_error)?;
        order_fills.push((uuid, parse_decimal(&raw_funds)?));
    }
    let funds = order_fills.iter().map(|(_, f)| *f).collect::<Vec<_>>();
    let shares = allocate_order_fees(paid_fee, &funds)?;
    let mut selected = None;
    let mut remaining = BTreeMap::new();
    for ((uuid, _), fee) in order_fills.into_iter().zip(shares) {
        if uuid == trade_uuid {
            selected = Some(fee);
        } else {
            remaining.insert(uuid, fee);
        }
    }
    if !remaining.is_empty() {
        fee_cache.insert(client_identifier.to_owned(), remaining);
    }
    selected.ok_or_else(|| {
        LabError::DataCorrupt("streamed fill missing from its order fill index".into())
    })
}

fn count_period_decisions(
    connection: &Connection,
    session_id: &AutomationSessionId,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    fence: LedgerFence,
    head_max_event_sequence: u64,
) -> Result<PeriodDecisionCounts, LabError> {
    let start_text = period_start_utc.to_rfc3339();
    let end_text = period_end_utc.to_rfc3339();
    let as_of_text = fence.as_of_recorded_at_utc.to_rfc3339();

    let missing_candles: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_intents i \
             LEFT JOIN automation_candles c \
               ON c.session_id=i.session_id AND c.observation_id=i.observation_id \
             WHERE i.session_id=?1 AND i.decision_time_utc>=?2 AND i.decision_time_utc<?3 \
               AND i.created_at_utc<=?4 AND c.observation_id IS NULL",
            params![session_id.as_str(), start_text, end_text, as_of_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if missing_candles != 0 {
        return Err(LabError::DataCorrupt(
            "automation decision has no linked persisted candle".into(),
        ));
    }

    let (total, warmup, buy, sell, hold, mut rejected): (i64, i64, i64, i64, i64, i64) = connection
        .query_row(
            "SELECT \
               COUNT(*), \
               COALESCE(SUM(CASE \
                 WHEN action='HOLD' AND ( \
                   (json_type(evaluation_json, '$.policy_evaluation') IS NOT NULL \
                     AND (json_extract(evaluation_json, '$.policy_evaluation.phase')='POLICY_WARMUP' \
                       OR json_extract(evaluation_json, '$.policy_evaluation.kind')='POLICY_WARMUP')) \
                   OR (json_type(evaluation_json, '$.policy_evaluation') IS NULL \
                     AND (json_extract(evaluation_json, '$.phase')='POLICY_WARMUP' \
                       OR json_extract(evaluation_json, '$.kind')='POLICY_WARMUP')) \
                 ) THEN 1 ELSE 0 END), 0), \
               COALESCE(SUM(CASE WHEN action='BUY' THEN 1 ELSE 0 END), 0), \
               COALESCE(SUM(CASE WHEN action='SELL' THEN 1 ELSE 0 END), 0), \
               COALESCE(SUM(CASE WHEN action='HOLD' THEN 1 ELSE 0 END), 0), \
               COALESCE(SUM(CASE WHEN state='REJECTED' THEN 1 ELSE 0 END), 0) \
             FROM automation_intents \
             WHERE session_id=?1 AND decision_time_utc>=?2 AND decision_time_utc<?3 \
               AND created_at_utc<=?4",
            params![session_id.as_str(), start_text, end_text, as_of_text],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .map_err(sql_error)?;

    if fence.max_event_sequence < head_max_event_sequence && rejected > 0 {
        let post_fence_rejected: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM automation_intents i \
                 WHERE i.session_id=?1 AND i.decision_time_utc>=?2 AND i.decision_time_utc<?3 \
                   AND i.created_at_utc<=?4 AND i.state='REJECTED' \
                   AND EXISTS ( \
                     SELECT 1 FROM automation_session_events e \
                     WHERE e.session_id=i.session_id AND e.kind='INTENT_REJECTED' \
                       AND e.sequence>?5 \
                       AND CASE WHEN e.kind='INTENT_REJECTED' \
                                 AND length(CAST(e.detail_json AS BLOB))<=?6 \
                                THEN json_extract(e.detail_json, '$.intent_id') END = i.intent_id \
                   )",
                params![
                    session_id.as_str(),
                    start_text,
                    end_text,
                    as_of_text,
                    to_sql_i64(fence.max_event_sequence)?,
                    MAX_EVENT_DETAIL_PROBE_BYTES,
                ],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        rejected = rejected.saturating_sub(post_fence_rejected);
    }

    Ok(PeriodDecisionCounts {
        total: to_u64_nonneg(total)?,
        warmup_records: to_u64_nonneg(warmup)?,
        buy_signals: to_u64_nonneg(buy)?,
        sell_signals: to_u64_nonneg(sell)?,
        hold_signals: to_u64_nonneg(hold)?,
        rejected_intents: to_u64_nonneg(rejected)?,
    })
}

fn check_period_decision_page_bytes(
    connection: &Connection,
    session_id: &AutomationSessionId,
    start_text: &str,
    end_text: &str,
    as_of_text: &str,
    offset: u32,
    limit: u32,
) -> Result<(), LabError> {
    let page_bytes: i64 = connection
        .query_row(
            "SELECT COALESCE(SUM(payload_bytes), 0) FROM ( \
               SELECT length(CAST(i.evaluation_json AS BLOB)) + length(CAST(c.candle_json AS BLOB)) AS payload_bytes \
               FROM automation_intents i JOIN automation_candles c \
                 ON c.session_id=i.session_id AND c.observation_id=i.observation_id \
               WHERE i.session_id=?1 AND i.decision_time_utc>=?2 AND i.decision_time_utc<?3 \
                 AND i.created_at_utc<=?4 \
               ORDER BY i.decision_time_utc, i.intent_id LIMIT ?5 OFFSET ?6 \
             )",
            params![
                session_id.as_str(),
                start_text,
                end_text,
                as_of_text,
                i64::from(limit),
                i64::from(offset),
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let page_bytes = usize::try_from(page_bytes)
        .map_err(|_| LabError::DataCorrupt("negative period decision page byte size".into()))?;
    if page_bytes > MAX_AUTOMATION_REVIEW_BYTES {
        return Err(LabError::ResourceLimit(format!(
            "automation period decision page source is {page_bytes} bytes; limit is {MAX_AUTOMATION_REVIEW_BYTES}"
        )));
    }
    Ok(())
}

fn load_period_decision_page(
    connection: &Connection,
    session: &AutomationReviewSession,
    frozen_policy: &FrozenPolicyRevision,
    options: FoldRunOptions,
) -> Result<Vec<AutomationPeriodDecisionItem>, LabError> {
    let start_text = options.period_start_utc.to_rfc3339();
    let end_text = options.period_end_utc.to_rfc3339();
    let as_of_text = options.fence.as_of_recorded_at_utc.to_rfc3339();

    check_period_decision_page_bytes(
        connection,
        &session.session_id,
        &start_text,
        &end_text,
        &as_of_text,
        options.offset,
        options.limit,
    )?;

    let mut statement = connection
        .prepare(
            "SELECT i.intent_id,i.observation_id,i.decision_time_utc,i.action,i.state,i.evaluation_json,\
                    i.created_at_utc,c.observation_id,c.close_time_utc,c.content_digest,c.candle_json \
             FROM automation_intents i LEFT JOIN automation_candles c \
               ON c.session_id=i.session_id AND c.observation_id=i.observation_id \
             WHERE i.session_id=?1 AND i.decision_time_utc>=?2 AND i.decision_time_utc<?3 \
               AND i.created_at_utc<=?4 \
             ORDER BY i.decision_time_utc,i.intent_id LIMIT ?5 OFFSET ?6",
        )
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![
            session.session_id.as_str(),
            start_text,
            end_text,
            as_of_text,
            i64::from(options.limit),
            i64::from(options.offset),
        ])
        .map_err(sql_error)?;

    let mut records = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        records.push(decode_review_decision(
            read_review_decision_row(row).map_err(sql_error)?,
            session,
            frozen_policy,
            &session.session_id,
        )?);
    }

    if records.is_empty() {
        return Ok(Vec::new());
    }

    let intent_ids = records
        .iter()
        .map(|decision| decision.intent_id.clone())
        .collect::<Vec<_>>();
    let signal_events = load_signal_events_for_intents_fenced(
        connection,
        &session.session_id,
        &intent_ids,
        options.fence.max_event_sequence,
    )?;
    let is_historical_pin = options.fence.max_event_sequence < options.head_max_event_sequence;
    let mut items = Vec::with_capacity(records.len());
    for decision in records {
        validate_signal_event(
            &decision,
            signal_events
                .get(&decision.intent_id)
                .map_or(&[], Vec::as_slice),
        )?;
        let state = if is_historical_pin && decision.state != "NO_ACTION" {
            resolve_pinned_intent_state(
                connection,
                &session.session_id,
                &decision.intent_id,
                &decision.state,
                options.fence.max_event_sequence,
            )?
        } else {
            decision.state
        };
        let is_warmup = is_warmup_decision(decision.action, &decision.evaluation);
        items.push(AutomationPeriodDecisionItem {
            intent_id: decision.intent_id,
            observation_id: decision.observation_id,
            decision_time_utc: decision.decision_time_utc,
            recorded_at_utc: decision.recorded_at_utc,
            action: decision.action,
            state,
            is_warmup,
            evaluation_digest: decision.evaluation_digest,
        });
    }
    Ok(items)
}

fn load_signal_events_for_intents_fenced(
    connection: &Connection,
    session_id: &AutomationSessionId,
    intent_ids: &[AutomationIntentId],
    max_event_sequence: u64,
) -> Result<BTreeMap<AutomationIntentId, Vec<AutomationEvent>>, LabError> {
    if intent_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let selected_ids = intent_ids.iter().cloned().collect::<BTreeSet<_>>();
    let placeholders = (4..=intent_ids.len() + 3)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let query = format!(
        "SELECT sequence, kind, at_utc, detail_json, \
                json_extract(detail_json, '$.intent_id') \
         FROM automation_session_events \
         WHERE session_id=?1 AND sequence<=?2 AND kind='SIGNAL_OBSERVED' \
           AND CASE WHEN kind='SIGNAL_OBSERVED' AND length(CAST(detail_json AS BLOB))<=?3 \
                    THEN json_extract(detail_json, '$.intent_id') END IN ({placeholders}) \
         ORDER BY sequence"
    );
    let mut values = Vec::with_capacity(intent_ids.len() + 3);
    values.push(SqlValue::Text(session_id.to_string()));
    values.push(SqlValue::Integer(to_sql_i64(max_event_sequence)?));
    values.push(SqlValue::Integer(MAX_EVENT_DETAIL_PROBE_BYTES));
    values.extend(
        intent_ids
            .iter()
            .map(|intent_id| SqlValue::Text(intent_id.to_string())),
    );
    let mut statement = connection.prepare(&query).map_err(sql_error)?;
    let mut rows = statement
        .query(params_from_iter(values.iter()))
        .map_err(sql_error)?;
    let mut grouped = BTreeMap::<AutomationIntentId, Vec<AutomationEvent>>::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let sequence = row.get::<_, i64>(0).map_err(sql_error)?;
        let kind = row.get::<_, String>(1).map_err(sql_error)?;
        let at = row.get::<_, String>(2).map_err(sql_error)?;
        let detail_json = row.get::<_, String>(3).map_err(sql_error)?;
        let raw_intent_id = row.get::<_, String>(4).map_err(sql_error)?;
        let intent_id = AutomationIntentId::new(raw_intent_id)?;
        if !selected_ids.contains(&intent_id) {
            return Err(LabError::DataCorrupt(
                "signal event query returned an unselected decision".into(),
            ));
        }
        let event = AutomationEvent {
            session_id: session_id.clone(),
            sequence: u64::try_from(sequence)
                .map_err(|_| LabError::DataCorrupt("negative automation signal sequence".into()))?,
            kind: parse_event_kind(&kind)?,
            at_utc: UtcTimestamp::parse_rfc3339(&at)?,
            detail: serde_json::from_str(&detail_json).map_err(json_error)?,
        };
        grouped.entry(intent_id).or_default().push(event);
    }
    Ok(grouped)
}

fn resolve_pinned_intent_state(
    connection: &Connection,
    session_id: &AutomationSessionId,
    intent_id: &AutomationIntentId,
    current_state: &str,
    max_event_sequence: u64,
) -> Result<String, LabError> {
    let stored_client_id = query_optional_text(
        connection,
        "SELECT client_identifier FROM automation_orders WHERE intent_id=?1",
        [intent_id.as_str()],
    )?;
    let fallback_client_id = AutomationOrderIdentifier::from_intent(intent_id);
    let client_id_str = stored_client_id
        .as_deref()
        .unwrap_or_else(|| fallback_client_id.as_str());
    let max_seq_i64 = to_sql_i64(max_event_sequence)?;
    let has_post_fence_transition: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_session_events \
               WHERE session_id=?1 AND sequence>?2 \
                 AND kind IN ('INTENT_REJECTED','ORDER_ADMITTED','ORDER_SEND_CLAIMED',\
                              'ORDER_ACKNOWLEDGED','ORDER_RECONCILED') \
                 AND length(CAST(detail_json AS BLOB))<=?5 \
                 AND (json_extract(detail_json, '$.intent_id')=?3 \
                   OR json_extract(detail_json, '$.client_identifier')=?4) \
             )",
            params![
                session_id.as_str(),
                max_seq_i64,
                intent_id.as_str(),
                client_id_str,
                MAX_EVENT_DETAIL_PROBE_BYTES,
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if !has_post_fence_transition {
        return Ok(current_state.to_owned());
    }
    let mut stmt = connection
        .prepare(
            "SELECT kind, detail_json FROM automation_session_events \
             WHERE session_id=?1 AND sequence<=?2 \
               AND kind IN ('INTENT_REJECTED','ORDER_ADMITTED','ORDER_SEND_CLAIMED',\
                            'ORDER_ACKNOWLEDGED','ORDER_RECONCILED') \
               AND length(CAST(detail_json AS BLOB))<=?5 \
               AND (json_extract(detail_json, '$.intent_id')=?3 \
                 OR json_extract(detail_json, '$.client_identifier')=?4) \
             ORDER BY sequence DESC",
        )
        .map_err(sql_error)?;
    let mut rows = stmt
        .query(params![
            session_id.as_str(),
            max_seq_i64,
            intent_id.as_str(),
            client_id_str,
            MAX_EVENT_DETAIL_PROBE_BYTES,
        ])
        .map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let kind: String = row.get(0).map_err(sql_error)?;
        let detail_json: String = row.get(1).map_err(sql_error)?;
        match kind.as_str() {
            "INTENT_REJECTED" => return Ok("REJECTED".into()),
            "ORDER_ADMITTED" => return Ok("ORDER_RESERVED".into()),
            "ORDER_SEND_CLAIMED" | "ORDER_ACKNOWLEDGED" => return Ok("ORDER_SUBMITTED".into()),
            "ORDER_RECONCILED" => {
                let detail: serde_json::Value =
                    serde_json::from_str(&detail_json).map_err(json_error)?;
                let terminal = detail
                    .get("state")
                    .and_then(serde_json::Value::as_str)
                    .map(parse_order_state)
                    .transpose()?
                    .is_some_and(is_terminal_order_state);
                return Ok(if terminal {
                    "ORDER_RECONCILED".into()
                } else {
                    "ORDER_SUBMITTED".into()
                });
            }
            _ => {}
        }
    }
    Ok("PENDING".into())
}

fn load_period_closing_mark(
    connection: &Connection,
    session: &AutomationReviewSession,
    period_end_utc: UtcTimestamp,
    as_of_utc: UtcTimestamp,
    last_fill_at: Option<UtcTimestamp>,
) -> Result<Option<CandleObservation>, LabError> {
    let max_bytes = i64::try_from(MAX_AUTOMATION_REVIEW_BYTES).unwrap_or(i64::MAX);
    let upper = period_end_utc.min(as_of_utc).to_rfc3339();
    let lower = last_fill_at.map(UtcTimestamp::to_rfc3339);
    let row = connection
        .query_row(
            "SELECT observation_id, close_time_utc, content_digest, \
                    CASE WHEN length(CAST(candle_json AS BLOB))<=?4 THEN candle_json END \
             FROM automation_candles \
             WHERE session_id=?1 AND close_time_utc<=?2 \
               AND (?3 IS NULL OR close_time_utc>?3) \
             ORDER BY close_time_utc DESC LIMIT 1",
            params![session.session_id.as_str(), upper, lower, max_bytes],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some((id, close, digest, json)) = row else {
        return Ok(None);
    };
    let json = json.ok_or_else(|| {
        LabError::ResourceLimit("automation closing mark candle exceeds review budget".into())
    })?;
    decode_review_candle(
        (id, close, digest, json),
        &session.market,
        session.decision_interval,
        session.updated_at_utc,
    )
    .map(Some)
}

fn select_bounded_equity_mark(
    connection: &Connection,
    session: &AutomationReviewSession,
    equity: Option<&DebriefEquityObservation>,
    base_currency: &str,
    boundary_utc: UtcTimestamp,
    exact: bool,
) -> Result<Option<CandleObservation>, LabError> {
    let max_bytes = i64::try_from(MAX_AUTOMATION_REVIEW_BYTES).unwrap_or(i64::MAX);
    if let Some(equity) = equity {
        let Some(asset) = equity.assets.iter().find(|asset| {
            asset.currency == base_currency
                && asset.mark_basis == Some(DebriefEquityMarkBasis::FinalizedCandleClose)
        }) else {
            return Ok(None);
        };
        let (Some(mark_at), Some(mark_id), Some(mark_digest), Some(mark_price)) = (
            asset.mark_close_at_utc,
            asset.mark_observation_id.as_ref(),
            asset.mark_content_digest.as_ref(),
            asset.mark_price_krw,
        ) else {
            return Ok(None);
        };
        let row = connection
            .query_row(
                "SELECT observation_id, close_time_utc, content_digest, \
                        CASE WHEN length(CAST(candle_json AS BLOB))<=?4 THEN candle_json END \
                 FROM automation_candles \
                 WHERE session_id=?1 AND observation_id=?2 AND close_time_utc=?3",
                params![
                    session.session_id.as_str(),
                    mark_id.as_str(),
                    mark_at.to_rfc3339(),
                    max_bytes
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        let Some((id, close, digest, json)) = row else {
            return Ok(None);
        };
        let json = json.ok_or_else(|| {
            LabError::ResourceLimit("automation debrief mark candle exceeds review budget".into())
        })?;
        let candle = decode_review_candle(
            (id, close, digest, json),
            &session.market,
            session.decision_interval,
            session.updated_at_utc,
        )?;
        if &candle.content_digest == mark_digest && candle.candle.close == mark_price {
            return Ok(Some(candle));
        }
        return Ok(None);
    }

    let sql = if exact {
        "SELECT observation_id, close_time_utc, content_digest, \
                CASE WHEN length(CAST(candle_json AS BLOB))<=?3 THEN candle_json END \
         FROM automation_candles \
         WHERE session_id=?1 AND close_time_utc=?2 LIMIT 1"
    } else {
        "SELECT observation_id, close_time_utc, content_digest, \
                CASE WHEN length(CAST(candle_json AS BLOB))<=?3 THEN candle_json END \
         FROM automation_candles \
         WHERE session_id=?1 AND close_time_utc<=?2 \
         ORDER BY close_time_utc DESC LIMIT 1"
    };
    let row = connection
        .query_row(
            sql,
            params![
                session.session_id.as_str(),
                boundary_utc.to_rfc3339(),
                max_bytes
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some((id, close, digest, json)) = row else {
        return Ok(None);
    };
    let json = json.ok_or_else(|| {
        LabError::ResourceLimit("automation debrief boundary candle exceeds review budget".into())
    })?;
    decode_review_candle(
        (id, close, digest, json),
        &session.market,
        session.decision_interval,
        session.updated_at_utc,
    )
    .map(Some)
}

fn has_period_candle_or_event_evidence(
    connection: &Connection,
    session_id: &AutomationSessionId,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    fence: LedgerFence,
) -> Result<bool, LabError> {
    let start_text = period_start_utc.to_rfc3339();
    let end_text = period_end_utc.to_rfc3339();
    let as_of_text = fence.as_of_recorded_at_utc.to_rfc3339();
    let has_candle: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_candles \
               WHERE session_id=?1 AND close_time_utc>=?2 AND close_time_utc<?3 \
                 AND close_time_utc<=?4 \
             )",
            params![session_id.as_str(), start_text, end_text, as_of_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if has_candle {
        return Ok(true);
    }
    let has_event: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_session_events \
               WHERE session_id=?1 AND sequence<=?2 \
                 AND at_utc>=?3 AND at_utc<?4 AND at_utc<=?5 \
             )",
            params![
                session_id.as_str(),
                to_sql_i64(fence.max_event_sequence)?,
                start_text,
                end_text,
                as_of_text,
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    Ok(has_event)
}

fn count_late_fills_after_fence(
    connection: &Connection,
    session_id: &AutomationSessionId,
    pinned_max_receipt_sequence: u64,
    period_end_utc: UtcTimestamp,
) -> Result<u64, LabError> {
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_fills \
             WHERE session_id=?1 AND receipt_sequence>?2 AND trade_time_utc<?3",
            params![
                session_id.as_str(),
                to_sql_i64(pinned_max_receipt_sequence)?,
                period_end_utc.to_rfc3339(),
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    to_u64_nonneg(count)
}

fn has_other_period_changes_after_fence(
    connection: &Connection,
    session_id: &AutomationSessionId,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    pinned: LedgerFence,
    head: LedgerFence,
) -> Result<bool, LabError> {
    if head == pinned {
        return Ok(false);
    }
    let start_text = period_start_utc.to_rfc3339();
    let end_text = period_end_utc.to_rfc3339();
    let as_of_text = pinned.as_of_recorded_at_utc.to_rfc3339();

    let new_decision: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_intents \
               WHERE session_id=?1 AND decision_time_utc>=?2 AND decision_time_utc<?3 \
                 AND created_at_utc>?4 \
             )",
            params![session_id.as_str(), start_text, end_text, as_of_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if new_decision {
        return Ok(true);
    }

    let order_changed: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_orders o \
               WHERE o.session_id=?1 AND o.updated_at_utc>?2 \
                 AND (o.created_at_utc<?3 OR EXISTS ( \
                   SELECT 1 FROM automation_fills f \
                   WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                     AND f.trade_time_utc<?3 \
                 )) \
             )",
            params![session_id.as_str(), as_of_text, end_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if order_changed {
        return Ok(true);
    }

    let fee_changed: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_fee_accruals fa \
               JOIN automation_orders o USING(client_identifier) \
               WHERE o.session_id=?1 AND fa.observed_at_utc>?2 \
                 AND (o.created_at_utc<?3 OR EXISTS ( \
                   SELECT 1 FROM automation_fills f \
                   WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                     AND f.trade_time_utc<?3 \
                 )) \
             )",
            params![session_id.as_str(), as_of_text, end_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if fee_changed {
        return Ok(true);
    }

    let release_changed: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_position_releases \
               WHERE session_id=?1 AND released_at_utc>?2 AND released_at_utc<?3 \
             )",
            params![session_id.as_str(), as_of_text, end_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if release_changed {
        return Ok(true);
    }

    let event_in_period: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_session_events \
               WHERE session_id=?1 AND sequence>?2 \
                 AND at_utc>=?3 AND at_utc<?4 \
             )",
            params![
                session_id.as_str(),
                to_sql_i64(pinned.max_event_sequence)?,
                start_text,
                end_text,
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    Ok(event_in_period)
}

fn latest_economic_cutoff_bounded(
    connection: &Connection,
    session_id: &AutomationSessionId,
    kst_start: UtcTimestamp,
    kst_end: UtcTimestamp,
    observed_at: UtcTimestamp,
    max_receipt_sequence: u64,
    max_event_sequence: u64,
) -> Result<UtcTimestamp, LabError> {
    let start_text = kst_start.to_rfc3339();
    let end_text = kst_end.to_rfc3339();
    let observed_text = observed_at.to_rfc3339();
    let candidates: [Option<String>; 5] = [
        query_optional_text(
            connection,
            "SELECT MAX(trade_time_utc) FROM automation_fills \
             WHERE session_id=?1 AND receipt_sequence<=?2 \
               AND trade_time_utc>=?3 AND trade_time_utc<?4 AND trade_time_utc<=?5",
            params![
                session_id.as_str(),
                to_sql_i64(max_receipt_sequence)?,
                start_text,
                end_text,
                observed_text,
            ],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(updated_at_utc) FROM automation_orders \
             WHERE session_id=?1 AND updated_at_utc>=?2 AND updated_at_utc<?3 AND updated_at_utc<=?4",
            params![session_id.as_str(), start_text, end_text, observed_text],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(decision_time_utc) FROM automation_intents \
             WHERE session_id=?1 AND decision_time_utc>=?2 AND decision_time_utc<?3 \
               AND decision_time_utc<=?4 AND created_at_utc<=?4",
            params![session_id.as_str(), start_text, end_text, observed_text],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(at_utc) FROM automation_session_events \
             WHERE session_id=?1 AND sequence<=?2 AND at_utc>=?3 AND at_utc<?4 AND at_utc<=?5",
            params![
                session_id.as_str(),
                to_sql_i64(max_event_sequence)?,
                start_text,
                end_text,
                observed_text,
            ],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(close_time_utc) FROM automation_candles \
             WHERE session_id=?1 AND close_time_utc>=?2 AND close_time_utc<?3 AND close_time_utc<=?4",
            params![session_id.as_str(), start_text, end_text, observed_text],
        )?,
    ];
    let mut best = kst_start;
    for raw in candidates.into_iter().flatten() {
        let parsed = UtcTimestamp::parse_rfc3339(&raw)?;
        if parsed > best && parsed <= observed_at {
            best = parsed;
        }
    }
    Ok(best)
}

struct BoundedDebriefActivity {
    executed_fill_count: u64,
    late_received_fill_count: u64,
    latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    observed_until_utc: Option<UtcTimestamp>,
    has_daily_evidence: bool,
}

fn collect_bounded_debrief_activity(
    connection: &Connection,
    session_id: &AutomationSessionId,
    kst_start: UtcTimestamp,
    kst_end: UtcTimestamp,
    accounting_cutoff: UtcTimestamp,
    observed_at: UtcTimestamp,
    max_event_sequence: u64,
) -> Result<BoundedDebriefActivity, LabError> {
    let (executed_fill_count, late_received_fill_count, latest_late_fill_recorded_at_utc) =
        count_debrief_day_fills(connection, session_id, kst_start, kst_end, observed_at)?;
    let observed_until_utc = bounded_debrief_observed_until(
        connection,
        session_id,
        kst_start,
        kst_end,
        accounting_cutoff,
        observed_at,
        max_event_sequence,
    )?;
    let has_daily_evidence = executed_fill_count > 0
        || has_bounded_daily_evidence(
            connection,
            session_id,
            kst_start,
            accounting_cutoff,
            observed_at,
            max_event_sequence,
        )?;
    Ok(BoundedDebriefActivity {
        executed_fill_count,
        late_received_fill_count,
        latest_late_fill_recorded_at_utc,
        observed_until_utc,
        has_daily_evidence,
    })
}

fn count_debrief_day_fills(
    connection: &Connection,
    session_id: &AutomationSessionId,
    kst_start: UtcTimestamp,
    kst_end: UtcTimestamp,
    observed_at: UtcTimestamp,
) -> Result<(u64, u64, Option<UtcTimestamp>), LabError> {
    let (executed, late, latest_late_raw): (i64, i64, Option<String>) = connection
        .query_row(
            "SELECT COUNT(*), \
                    COALESCE(SUM(CASE WHEN created_at_utc>=?3 THEN 1 ELSE 0 END), 0), \
                    MAX(CASE WHEN created_at_utc>=?3 THEN created_at_utc END) \
             FROM automation_fills \
             WHERE session_id=?1 AND trade_time_utc>=?2 AND trade_time_utc<?3 \
               AND trade_time_utc<=?4 AND created_at_utc<=?4",
            params![
                session_id.as_str(),
                kst_start.to_rfc3339(),
                kst_end.to_rfc3339(),
                observed_at.to_rfc3339(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(sql_error)?;
    let latest_late = latest_late_raw
        .as_deref()
        .map(UtcTimestamp::parse_rfc3339)
        .transpose()?;
    Ok((to_u64_nonneg(executed)?, to_u64_nonneg(late)?, latest_late))
}

fn bounded_debrief_observed_until(
    connection: &Connection,
    session_id: &AutomationSessionId,
    kst_start: UtcTimestamp,
    kst_end: UtcTimestamp,
    accounting_cutoff: UtcTimestamp,
    observed_at: UtcTimestamp,
    max_event_sequence: u64,
) -> Result<Option<UtcTimestamp>, LabError> {
    let start_text = kst_start.to_rfc3339();
    let end_text = kst_end.to_rfc3339();
    let observed_text = observed_at.to_rfc3339();
    let cutoff_text = accounting_cutoff.to_rfc3339();
    let candidates: [Option<String>; 3] = [
        query_optional_text(
            connection,
            "SELECT MAX(created_at_utc) FROM automation_fills \
             WHERE session_id=?1 AND trade_time_utc>=?2 AND trade_time_utc<?3 \
               AND trade_time_utc<=?4 AND created_at_utc<=?4",
            params![session_id.as_str(), start_text, end_text, observed_text],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(at_utc) FROM automation_session_events \
             WHERE session_id=?1 AND sequence<=?2 AND at_utc>=?3 AND at_utc<=?4 AND at_utc<=?5",
            params![
                session_id.as_str(),
                to_sql_i64(max_event_sequence)?,
                start_text,
                end_text,
                observed_text,
            ],
        )?,
        query_optional_text(
            connection,
            "SELECT MAX(close_time_utc) FROM automation_candles \
             WHERE session_id=?1 AND close_time_utc>=?2 AND close_time_utc<=?3 AND close_time_utc<=?4",
            params![session_id.as_str(), start_text, end_text, cutoff_text],
        )?,
    ];
    let mut best: Option<UtcTimestamp> = None;
    for raw in candidates.into_iter().flatten() {
        let parsed = UtcTimestamp::parse_rfc3339(&raw)?;
        if parsed <= observed_at && best.is_none_or(|current| parsed > current) {
            best = Some(parsed);
        }
    }
    Ok(best)
}

fn has_bounded_daily_evidence(
    connection: &Connection,
    session_id: &AutomationSessionId,
    kst_start: UtcTimestamp,
    accounting_cutoff: UtcTimestamp,
    observed_at: UtcTimestamp,
    max_event_sequence: u64,
) -> Result<bool, LabError> {
    let start_text = kst_start.to_rfc3339();
    let cutoff_text = accounting_cutoff.to_rfc3339();
    let observed_text = observed_at.to_rfc3339();
    let has_event: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_session_events \
               WHERE session_id=?1 AND sequence<=?2 AND at_utc>=?3 AND at_utc<=?4 AND at_utc<=?5 \
             )",
            params![
                session_id.as_str(),
                to_sql_i64(max_event_sequence)?,
                start_text,
                cutoff_text,
                observed_text,
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if has_event {
        return Ok(true);
    }
    let has_candle: bool = connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_candles \
               WHERE session_id=?1 AND close_time_utc>=?2 AND close_time_utc<=?3 \
             )",
            params![session_id.as_str(), start_text, cutoff_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    Ok(has_candle)
}

fn order_created_after_event_fence(
    connection: &Connection,
    session_id: &AutomationSessionId,
    client_identifier: &str,
    max_event_sequence: u64,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_session_events \
               WHERE session_id=?1 AND sequence>?2 AND kind='ORDER_ADMITTED' \
                 AND CASE WHEN kind='ORDER_ADMITTED' AND length(CAST(detail_json AS BLOB))<=?4 \
                          THEN json_extract(detail_json, '$.client_identifier') END = ?3 \
             )",
            params![
                session_id.as_str(),
                to_sql_i64(max_event_sequence)?,
                client_identifier,
                MAX_EVENT_DETAIL_PROBE_BYTES,
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

fn query_optional_text<P: rusqlite::Params>(
    connection: &Connection,
    sql: &str,
    params: P,
) -> Result<Option<String>, LabError> {
    connection
        .query_row(sql, params, |row| row.get::<_, Option<String>>(0))
        .map_err(sql_error)
}

fn is_warmup_decision(action: AutomationReviewAction, evaluation: &serde_json::Value) -> bool {
    if action != AutomationReviewAction::Hold {
        return false;
    }
    let scope = evaluation.get("policy_evaluation").unwrap_or(evaluation);
    ["phase", "kind"]
        .iter()
        .any(|key| scope.get(key).and_then(serde_json::Value::as_str) == Some("POLICY_WARMUP"))
}

fn is_terminal_order_state(state: AutomationOrderState) -> bool {
    matches!(
        state,
        AutomationOrderState::Filled
            | AutomationOrderState::Cancelled
            | AutomationOrderState::Rejected
    )
}

fn parse_order_state(raw: &str) -> Result<AutomationOrderState, LabError> {
    match raw {
        "RESERVED" => Ok(AutomationOrderState::Reserved),
        "SUBMITTED_UNKNOWN" => Ok(AutomationOrderState::SubmittedUnknown),
        "OPEN" => Ok(AutomationOrderState::Open),
        "PARTIALLY_FILLED" => Ok(AutomationOrderState::PartiallyFilled),
        "FILLED" => Ok(AutomationOrderState::Filled),
        "CANCELLED" => Ok(AutomationOrderState::Cancelled),
        "REJECTED" => Ok(AutomationOrderState::Rejected),
        "NEEDS_RECONCILIATION" => Ok(AutomationOrderState::NeedsReconciliation),
        _ => Err(LabError::DataCorrupt(
            "unknown automation order state".into(),
        )),
    }
}

fn to_sql_i64(value: u64) -> Result<i64, LabError> {
    i64::try_from(value)
        .map_err(|_| LabError::ResourceLimit("automation review integer exceeds SQLite".into()))
}

fn to_u64_nonneg(value: i64) -> Result<u64, LabError> {
    u64::try_from(value)
        .map_err(|_| LabError::DataCorrupt("negative automation review count".into()))
}

fn push_unique(target: &mut Vec<String>, reason: &str) {
    if !target.iter().any(|existing| existing == reason) {
        target.push(reason.to_owned());
    }
}
