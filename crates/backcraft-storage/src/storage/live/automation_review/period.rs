//! Bounded-memory SQLite carry-forward period review and bounded daily debrief readers.
//!
//! Never loads whole-session snapshots or enforces whole-session 50k-fact / 32MiB ceilings.
//! Instead streams prior history strictly in SQLite execution order inside one `Deferred`
//! read transaction, reuses single-authority `allocate_order_fees` and `PeriodAccountingFold`,
//! and pins pagination to immutable durable watermarks.

use super::{Store, decode_review_candle, load_review_session};
use crate::storage::sql_error;
use backcraft_contracts::{
    AUTOMATION_PERIOD_REVIEW_SCHEMA_VERSION, AutomationOrderState,
    AutomationPeriodCarryForwardState, AutomationPeriodCompleteness, AutomationPeriodDecisionItem,
    AutomationPeriodFillItem, AutomationPeriodReviewPage, AutomationPeriodSummary,
    AutomationReviewLedgerVersion, AutomationReviewOpeningInventory,
    AutomationReviewPositionRelease, AutomationReviewSession, AutomationSessionId,
    AutomationSessionView, CandleObservation, ContentHash, DebriefEquityObservation,
    FrozenPolicyRevision, LabError, MAX_AUTOMATION_REVIEW_BYTES, UtcTimestamp,
    validate_period_review_window,
};
use backcraft_reporting::reporting::automation_review::{
    PeriodAccountingFold, PeriodBoundaryFlags, PeriodFoldCompletion, PeriodFoldOutcome,
};
use backcraft_reporting::reporting::debrief::BoundedDailyDebriefSource;
use backcraft_reporting::reporting::metrics::utc_to_kst_date_string;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rust_decimal::Decimal;
use serde::Serialize;

mod debrief_bounds;
mod decisions;
mod fence;
mod fold;

use debrief_bounds::{
    collect_bounded_debrief_activity, filter_valid_debrief_equities,
    resolve_debrief_accounting_cutoff, select_debrief_boundary_marks,
};
use decisions::{count_period_decisions, load_period_decision_page};
use fence::{
    count_late_fills_after_fence, has_other_period_changes_after_fence, load_head_watermarks,
    load_watermarks_as_of, validate_pinned_watermarks,
};
use fold::run_streamed_accounting_fold;

const MAX_EVENT_DETAIL_PROBE_BYTES: i64 = 1_048_576;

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
             FROM automation_candles c \
             WHERE c.session_id=?1 AND c.close_time_utc<=?2 \
               AND (?3 IS NULL OR c.close_time_utc>?3) \
               AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                               WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) \
             ORDER BY c.close_time_utc DESC LIMIT 1",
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
               SELECT 1 FROM automation_candles c \
               WHERE c.session_id=?1 AND c.close_time_utc>=?2 AND c.close_time_utc<?3 \
                 AND c.close_time_utc<=?4 \
                 AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                                 WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) \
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

struct BoundedDebriefActivity {
    executed_fill_count: u64,
    late_received_fill_count: u64,
    latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    observed_until_utc: Option<UtcTimestamp>,
    has_daily_evidence: bool,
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
