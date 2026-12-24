//! Ledger watermark fences: pinned-watermark validation, head and as-of watermark
//! resolution, and the late-change probes behind a pinned review version.

use super::{LedgerFence, query_optional_text, to_sql_i64, to_u64_nonneg};
use crate::storage::sql_error;
use backcraft_contracts::{
    AutomationReviewLedgerVersion, AutomationReviewSession, AutomationSessionId, LabError,
    UtcTimestamp,
};
use rusqlite::{Connection, params};

pub(super) fn validate_pinned_watermarks(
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

pub(super) fn load_head_watermarks(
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

pub(super) fn load_watermarks_as_of(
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

pub(super) fn count_late_fills_after_fence(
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

pub(super) fn has_other_period_changes_after_fence(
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
