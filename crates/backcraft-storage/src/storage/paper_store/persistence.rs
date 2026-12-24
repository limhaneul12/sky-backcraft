//! Row writes for paper sessions, market checkpoints, events and request receipts,
//! including aged idle event-trace compaction.

use super::{
    ContentHash, ENGINE_VERSION, LabError, MarketId, PaperEventKind, PaperMarketCheckpoint,
    PaperRecoveryCause, PaperSessionEvent, PaperSessionId, PaperSessionReceipt, PaperSessionState,
    PaperSessionView, Transaction, UtcTimestamp, enum_text, json_error, params, sql_error,
    u64_to_i64, usize_to_i64,
};
use backcraft_contracts::SCHEMA_VERSION;

pub(super) fn insert_session_row(
    transaction: &Transaction<'_>,
    execution: &backcraft_contracts::ExecutionPolicy,
    latency_ms: u64,
    recovery_reason: Option<&str>,
    view: &PaperSessionView,
) -> Result<(), LabError> {
    let policy_ref_json = serde_json::to_string(&view.policy_ref).map_err(json_error)?;
    let execution_json = serde_json::to_string(execution).map_err(json_error)?;
    let markets_json = serde_json::to_string(&view.markets).map_err(json_error)?;
    let view_json = serde_json::to_string(view).map_err(json_error)?;
    transaction
        .execute(
            "INSERT INTO paper_sessions( \
                session_id, origin_request_id, state, sequence, schema_version, engine_version, \
                policy_id, policy_revision_id, policy_ref_json, decision_interval, \
                execution_resolution, latency_ms, execution_json, markets_json, \
                created_at_utc, started_at_utc, paused_at_utc, stopped_at_utc, \
                last_evaluated_at_utc, event_count, recovery_reason, view_json \
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
            params![
                view.session_id.as_str(),
                view.origin_request_id.as_str(),
                enum_text(&view.state)?,
                u64_to_i64(view.sequence)?,
                SCHEMA_VERSION,
                ENGINE_VERSION,
                view.policy_ref.policy_id.as_str(),
                view.policy_ref.revision_id.as_str(),
                policy_ref_json,
                enum_text(&view.decision_interval)?,
                enum_text(&view.execution_resolution)?,
                u64_to_i64(latency_ms)?,
                execution_json,
                markets_json,
                view.created_at.to_string(),
                view.started_at.to_string(),
                view.paused_at.map(|ts| ts.to_string()),
                view.stopped_at.map(|ts| ts.to_string()),
                view.last_evaluated_at.map(|ts| ts.to_string()),
                u64_to_i64(view.event_count)?,
                recovery_reason,
                view_json,
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(super) fn update_session_row(
    transaction: &Transaction<'_>,
    expected_sequence: u64,
    recovery_reason: Option<&str>,
    view: &PaperSessionView,
) -> Result<(), LabError> {
    let markets_json = serde_json::to_string(&view.markets).map_err(json_error)?;
    let view_json = serde_json::to_string(view).map_err(json_error)?;
    let changed = transaction
        .execute(
            "UPDATE paper_sessions SET \
                state = ?1, sequence = ?2, markets_json = ?3, paused_at_utc = ?4, \
                stopped_at_utc = ?5, last_evaluated_at_utc = ?6, event_count = ?7, \
                recovery_reason = ?8, view_json = ?9 \
             WHERE session_id = ?10 AND sequence = ?11",
            params![
                enum_text(&view.state)?,
                u64_to_i64(view.sequence)?,
                markets_json,
                view.paused_at.map(|ts| ts.to_string()),
                view.stopped_at.map(|ts| ts.to_string()),
                view.last_evaluated_at.map(|ts| ts.to_string()),
                u64_to_i64(view.event_count)?,
                recovery_reason,
                view_json,
                view.session_id.as_str(),
                u64_to_i64(expected_sequence)?,
            ],
        )
        .map_err(sql_error)?;
    if changed != 1 {
        return Err(LabError::Conflict(
            "paper session state changed concurrently during compare-and-swap".into(),
        ));
    }
    Ok(())
}

pub(super) fn upsert_checkpoint_row(
    transaction: &Transaction<'_>,
    market_order: usize,
    sequence: u64,
    updated_at: UtcTimestamp,
    checkpoint: &PaperMarketCheckpoint,
) -> Result<(), LabError> {
    let checkpoint_json = serde_json::to_string(checkpoint).map_err(json_error)?;
    let checkpoint_digest = ContentHash::of_bytes(checkpoint_json.as_bytes());
    transaction
        .execute(
            "INSERT INTO paper_market_checkpoints( \
                session_id, market_order, market, sequence, schema_version, engine_version, \
                checkpoint_digest, checkpoint_json, updated_at_utc \
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) \
             ON CONFLICT(session_id, market) DO UPDATE SET \
                market_order = excluded.market_order, \
                sequence = excluded.sequence, \
                schema_version = excluded.schema_version, \
                engine_version = excluded.engine_version, \
                checkpoint_digest = excluded.checkpoint_digest, \
                checkpoint_json = excluded.checkpoint_json, \
                updated_at_utc = excluded.updated_at_utc",
            params![
                checkpoint.session_id.as_str(),
                usize_to_i64(market_order)?,
                checkpoint.market.code(),
                u64_to_i64(sequence)?,
                checkpoint.schema_version,
                checkpoint.engine_version,
                checkpoint_digest.as_str(),
                checkpoint_json,
                updated_at.to_string(),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(super) const PAPER_SESSION_EVENT_INSERT_SQL: &str = "INSERT INTO paper_session_events( \
    session_id, sequence, market, kind, occurred_at_utc, event_json \
 ) VALUES (?1,?2,?3,?4,?5,?6)";

pub(super) fn execute_paper_session_event_row(
    session_id: &PaperSessionId,
    event: &PaperSessionEvent,
    default_now: UtcTimestamp,
    execute: impl FnOnce(&[&dyn rusqlite::ToSql]) -> rusqlite::Result<usize>,
) -> Result<(), LabError> {
    let event_json = serde_json::to_string(event).map_err(json_error)?;
    let occurred_at = event
        .finalized_at
        .or(event.source_event_at)
        .unwrap_or(default_now);
    execute(params![
        session_id.as_str(),
        u64_to_i64(event.sequence)?,
        event.market.as_ref().map(MarketId::code),
        enum_text(&event.kind)?,
        occurred_at.to_string(),
        event_json,
    ])
    .map_err(sql_error)?;
    Ok(())
}

pub(super) fn insert_event_row(
    transaction: &Transaction<'_>,
    session_id: &PaperSessionId,
    event: &PaperSessionEvent,
    default_now: UtcTimestamp,
) -> Result<(), LabError> {
    execute_paper_session_event_row(session_id, event, default_now, |parameters| {
        transaction.execute(PAPER_SESSION_EVENT_INSERT_SQL, parameters)
    })
}

const IDLE_PAPER_EVENT_TRACE_RETENTION_SEQUENCES: u64 = 256;

pub(super) fn compact_aged_session_idle_traces(
    transaction: &Transaction<'_>,
    session_id: &PaperSessionId,
    previous_sequence: u64,
    next_sequence: u64,
) -> Result<(), LabError> {
    if next_sequence <= IDLE_PAPER_EVENT_TRACE_RETENTION_SEQUENCES
        || next_sequence <= previous_sequence
    {
        return Ok(());
    }
    let from_exclusive =
        u64_to_i64(previous_sequence.saturating_sub(IDLE_PAPER_EVENT_TRACE_RETENTION_SEQUENCES))?;
    let to_inclusive =
        u64_to_i64(next_sequence.saturating_sub(IDLE_PAPER_EVENT_TRACE_RETENTION_SEQUENCES))?;
    transaction
        .execute(
            "UPDATE paper_session_events \
             SET event_json = json_remove(event_json, '$.signals[0].policy_trace', '$.signals[0].decision_trace') \
             WHERE session_id = ?1 \
               AND sequence > ?2 \
               AND sequence <= ?3 \
               AND kind = 'CANDLE_PROCESSED' \
               AND json_array_length(event_json, '$.signals') = 1 \
               AND json_extract(event_json, '$.signals[0].outcome') = 'NO_ACTION' \
               AND ( \
                   json_extract(event_json, '$.signals[0].policy_trace') IS NOT NULL \
                   OR json_extract(event_json, '$.signals[0].decision_trace') IS NOT NULL \
               ) \
               AND json_array_length(event_json, '$.orders') = 0 \
               AND json_array_length(event_json, '$.order_events') = 0 \
               AND json_array_length(event_json, '$.fills') = 0 \
               AND json_array_length(event_json, '$.episodes') = 0 \
               AND NOT EXISTS ( \
                   SELECT 1 FROM paper_session_events a \
                   WHERE a.session_id = paper_session_events.session_id \
                     AND a.sequence > paper_session_events.sequence \
                     AND a.sequence <= paper_session_events.sequence + 64 \
                     AND a.kind = 'CANDLE_PROCESSED' \
                     AND ( \
                         json_extract(a.event_json, '$.signals[0].outcome') != 'NO_ACTION' \
                         OR json_array_length(a.event_json, '$.orders') > 0 \
                         OR json_array_length(a.event_json, '$.fills') > 0 \
                     ) \
               )",
            params![session_id.as_str(), from_exclusive, to_inclusive],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(super) fn insert_receipt_row(
    transaction: &Transaction<'_>,
    action: &str,
    payload_digest: &ContentHash,
    receipt: &PaperSessionReceipt,
) -> Result<(), LabError> {
    let receipt_json = serde_json::to_string(receipt).map_err(json_error)?;
    transaction
        .execute(
            "INSERT INTO paper_request_receipts( \
                request_id, action, session_id, payload_digest, recorded_at_utc, receipt_json \
             ) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                receipt.request_id.as_str(),
                action,
                receipt.session_id.as_str(),
                payload_digest.as_str(),
                receipt.created_at.to_string(),
                receipt_json,
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(super) fn mark_session_recovery_required(
    transaction: Transaction<'_>,
    mut session_view: PaperSessionView,
    expected_sequence: u64,
    recovery_cause: Option<PaperRecoveryCause>,
    reason: &str,
    now: UtcTimestamp,
) -> Result<PaperSessionView, LabError> {
    let next_sequence = session_view
        .sequence
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("paper session sequence overflow".into()))?;
    session_view.sequence = next_sequence;
    session_view.state = PaperSessionState::RecoveryRequired;
    session_view.recovery_cause = recovery_cause;
    session_view.recovery_detail = Some(reason.to_owned());
    session_view.event_count = session_view.event_count.saturating_add(1);
    session_view.last_evaluated_at = Some(now);
    for market in &mut session_view.markets {
        market.freshness = backcraft_contracts::PaperFreshness::Offline;
    }
    let event = PaperSessionEvent {
        preparation: None,
        sequence: next_sequence,
        kind: PaperEventKind::RecoveryRequired,
        market: None,
        candle: None,
        source_event_at: Some(now),
        finalized_at: None,
        control: None,
        provider_recovery: None,
        signals: Vec::new(),
        orders: Vec::new(),
        order_events: Vec::new(),
        fills: Vec::new(),
        account_marks: Vec::new(),
        episodes: Vec::new(),
    };
    transaction
        .execute(
            "UPDATE paper_market_checkpoints SET sequence=?1 WHERE session_id=?2",
            params![u64_to_i64(next_sequence)?, session_view.session_id.as_str()],
        )
        .map_err(sql_error)?;
    update_session_row(&transaction, expected_sequence, Some(reason), &session_view)?;
    insert_event_row(&transaction, &session_view.session_id, &event, now)?;
    transaction.commit().map_err(sql_error)?;
    Ok(session_view)
}
