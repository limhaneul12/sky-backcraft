//! Fenced decision counting and decision-page loading for a review period.

use super::{
    FoldRunOptions, LedgerFence, MAX_EVENT_DETAIL_PROBE_BYTES, PeriodDecisionCounts,
    is_terminal_order_state, parse_order_state, query_optional_text, to_sql_i64, to_u64_nonneg,
};
use crate::storage::live::automation_review::{
    decode_review_decision, parse_event_kind, read_review_decision_row, validate_signal_event,
};
use crate::storage::{json_error, sql_error};
use backcraft_contracts::{
    AutomationEvent, AutomationIntentId, AutomationOrderIdentifier, AutomationPeriodDecisionItem,
    AutomationReviewAction, AutomationReviewSession, AutomationSessionId, FrozenPolicyRevision,
    LabError, MAX_AUTOMATION_REVIEW_BYTES, UtcTimestamp,
};
use rusqlite::{Connection, params, params_from_iter, types::Value as SqlValue};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn count_period_decisions(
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

pub(super) fn load_period_decision_page(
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

fn is_warmup_decision(action: AutomationReviewAction, evaluation: &serde_json::Value) -> bool {
    if action != AutomationReviewAction::Hold {
        return false;
    }
    let scope = evaluation.get("policy_evaluation").unwrap_or(evaluation);
    ["phase", "kind"]
        .iter()
        .any(|key| scope.get(key).and_then(serde_json::Value::as_str) == Some("POLICY_WARMUP"))
}
