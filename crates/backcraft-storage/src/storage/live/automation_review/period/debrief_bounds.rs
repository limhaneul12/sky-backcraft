//! Bounded daily-debrief inputs: valid equity filtering, the accounting cutoff,
//! boundary equity-mark selection, and the debrief day's bounded activity.

use super::{BoundedDebriefActivity, LedgerFence, query_optional_text, to_sql_i64, to_u64_nonneg};
use crate::storage::live::automation_review::decode_review_candle;
use crate::storage::sql_error;
use backcraft_contracts::{
    AutomationReviewSession, AutomationSessionId, AutomationSessionView, CandleObservation,
    DebriefEquityMarkBasis, DebriefEquityObservation, LabError, MAX_AUTOMATION_REVIEW_BYTES,
    UtcTimestamp,
};
use backcraft_reporting::reporting::debrief::is_valid_debrief_equity_observation;
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn filter_valid_debrief_equities<'a>(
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
pub(super) fn resolve_debrief_accounting_cutoff(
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

pub(super) fn select_debrief_boundary_marks(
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

fn read_bounded_candle_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<(String, String, String, Option<String>)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

fn decode_bounded_candle_row(
    row: Option<(String, String, String, Option<String>)>,
    session: &AutomationReviewSession,
    budget_error: &'static str,
) -> Result<Option<CandleObservation>, LabError> {
    let Some((id, close, digest, json)) = row else {
        return Ok(None);
    };
    let json = json.ok_or_else(|| LabError::ResourceLimit(budget_error.into()))?;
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
                 FROM automation_candles c \
                 WHERE c.session_id=?1 AND c.observation_id=?2 AND c.close_time_utc=?3 \
                   AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                                   WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id)",
                params![
                    session.session_id.as_str(),
                    mark_id.as_str(),
                    mark_at.to_rfc3339(),
                    max_bytes
                ],
                read_bounded_candle_row,
            )
            .optional()
            .map_err(sql_error)?;
        let Some(candle) = decode_bounded_candle_row(
            row,
            session,
            "automation debrief mark candle exceeds review budget",
        )?
        else {
            return Ok(None);
        };
        if &candle.content_digest == mark_digest && candle.candle.close == mark_price {
            return Ok(Some(candle));
        }
        return Ok(None);
    }

    let sql = if exact {
        "SELECT observation_id, close_time_utc, content_digest, \
                CASE WHEN length(CAST(candle_json AS BLOB))<=?3 THEN candle_json END \
         FROM automation_candles c \
         WHERE c.session_id=?1 AND c.close_time_utc=?2 \
           AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                           WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) LIMIT 1"
    } else {
        "SELECT observation_id, close_time_utc, content_digest, \
                CASE WHEN length(CAST(candle_json AS BLOB))<=?3 THEN candle_json END \
         FROM automation_candles c \
         WHERE c.session_id=?1 AND c.close_time_utc<=?2 \
           AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                           WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) \
         ORDER BY c.close_time_utc DESC LIMIT 1"
    };
    let row = connection
        .query_row(
            sql,
            params![
                session.session_id.as_str(),
                boundary_utc.to_rfc3339(),
                max_bytes
            ],
            read_bounded_candle_row,
        )
        .optional()
        .map_err(sql_error)?;
    decode_bounded_candle_row(
        row,
        session,
        "automation debrief boundary candle exceeds review budget",
    )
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
            "SELECT MAX(c.close_time_utc) FROM automation_candles c \
             WHERE c.session_id=?1 AND c.close_time_utc>=?2 AND c.close_time_utc<?3 AND c.close_time_utc<=?4 \
               AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                               WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id)",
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

pub(super) fn collect_bounded_debrief_activity(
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
            "SELECT MAX(c.close_time_utc) FROM automation_candles c \
             WHERE c.session_id=?1 AND c.close_time_utc>=?2 AND c.close_time_utc<=?3 AND c.close_time_utc<=?4 \
               AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                               WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id)",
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
               SELECT 1 FROM automation_candles c \
               WHERE c.session_id=?1 AND c.close_time_utc>=?2 AND c.close_time_utc<=?3 \
                 AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                                 WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) \
             )",
            params![session_id.as_str(), start_text, cutoff_text],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    Ok(has_candle)
}
