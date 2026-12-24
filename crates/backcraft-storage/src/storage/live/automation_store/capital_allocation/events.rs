//! Append-only capital ledger events and capital request rows: event insert/decode,
//! applied/rejected request persistence, and their stored names.

use super::{
    from_sql_u64, json_error, mode_name, parse_decimal, parse_mode, sql_error, to_sql_u64,
};
use backcraft_contracts::{
    AutomationApprovalId, AutomationCapitalAllocationId, AutomationCapitalEventKind,
    AutomationCapitalLedgerEvent, AutomationCapitalWrite, AutomationCapitalWriteAction,
    AutomationCapitalWriteResponse, AutomationSessionId, AutomationSessionMode, ContentHash,
    LabError, QuoteAmount, RequestId, SignedAmount, UtcTimestamp,
};
use rusqlite::{Connection, TransactionBehavior, params};
use rust_decimal::Decimal;

pub(super) struct CapitalEventInsert<'a> {
    pub(super) event_kind: AutomationCapitalEventKind,
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) allocation_id: Option<&'a AutomationCapitalAllocationId>,
    pub(super) session_id: Option<&'a AutomationSessionId>,
    pub(super) approval_id: Option<&'a AutomationApprovalId>,
    pub(super) request_id: &'a RequestId,
    pub(super) version: u64,
    pub(super) delta_allocated_krw: Decimal,
    pub(super) allocated_after_krw: Decimal,
    pub(super) held_funds_after_krw: Decimal,
    pub(super) valid_from_utc: Option<UtcTimestamp>,
    pub(super) valid_until_utc: Option<UtcTimestamp>,
    pub(super) detail_json: serde_json::Value,
    pub(super) observed_at_utc: UtcTimestamp,
}

pub(super) fn insert_capital_event_in_tx(
    connection: &Connection,
    insert: CapitalEventInsert<'_>,
) -> Result<AutomationCapitalLedgerEvent, LabError> {
    let detail_raw = serde_json::to_string(&insert.detail_json).map_err(json_error)?;
    connection
        .execute(
            "INSERT INTO automation_strategy_capital_events(\
                 event_kind, account_identity, mode, allocation_id, session_id, approval_id, \
                 request_id, version, delta_allocated_krw, allocated_after_krw, \
                 held_funds_after_krw, valid_from_utc, valid_until_utc, detail_json, observed_at_utc\
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                capital_event_kind_name(insert.event_kind),
                insert.account_identity,
                mode_name(insert.mode),
                insert.allocation_id.map(AutomationCapitalAllocationId::as_str),
                insert.session_id.map(AutomationSessionId::as_str),
                insert.approval_id.map(AutomationApprovalId::as_str),
                insert.request_id.as_str(),
                to_sql_u64(insert.version)?,
                insert.delta_allocated_krw.to_string(),
                insert.allocated_after_krw.to_string(),
                insert.held_funds_after_krw.to_string(),
                insert.valid_from_utc.map(UtcTimestamp::to_rfc3339),
                insert.valid_until_utc.map(UtcTimestamp::to_rfc3339),
                detail_raw,
                insert.observed_at_utc.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    let event_sequence = from_sql_u64(connection.last_insert_rowid())?;
    Ok(AutomationCapitalLedgerEvent {
        event_sequence,
        event_kind: insert.event_kind,
        account_identity: insert.account_identity.to_owned(),
        mode: insert.mode,
        allocation_id: insert.allocation_id.cloned(),
        session_id: insert.session_id.cloned(),
        approval_id: insert.approval_id.cloned(),
        request_id: insert.request_id.clone(),
        version: insert.version,
        delta_allocated_krw: SignedAmount::new(insert.delta_allocated_krw)?,
        allocated_after_krw: QuoteAmount::new(insert.allocated_after_krw)?,
        held_funds_after_krw: QuoteAmount::new(insert.held_funds_after_krw)?,
        valid_from_utc: insert.valid_from_utc,
        valid_until_utc: insert.valid_until_utc,
        detail_json: insert.detail_json,
        observed_at_utc: insert.observed_at_utc,
    })
}

pub(super) fn decode_event_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<AutomationCapitalLedgerEvent, LabError>> {
    let event_sequence: i64 = row.get(0)?;
    let event_kind_raw: String = row.get(1)?;
    let account_identity: String = row.get(2)?;
    let mode_raw: String = row.get(3)?;
    let allocation_id: Option<String> = row.get(4)?;
    let session_id: Option<String> = row.get(5)?;
    let approval_id: Option<String> = row.get(6)?;
    let request_id: String = row.get(7)?;
    let version: i64 = row.get(8)?;
    let delta_allocated_krw: String = row.get(9)?;
    let allocated_after_krw: String = row.get(10)?;
    let held_funds_after_krw: String = row.get(11)?;
    let valid_from_utc: Option<String> = row.get(12)?;
    let valid_until_utc: Option<String> = row.get(13)?;
    let detail_raw: String = row.get(14)?;
    let observed_at_utc: String = row.get(15)?;

    Ok((|| {
        Ok(AutomationCapitalLedgerEvent {
            event_sequence: from_sql_u64(event_sequence)?,
            event_kind: parse_capital_event_kind(&event_kind_raw)?,
            account_identity,
            mode: parse_mode(&mode_raw)?,
            allocation_id: allocation_id
                .map(AutomationCapitalAllocationId::new)
                .transpose()?,
            session_id: session_id.map(AutomationSessionId::new).transpose()?,
            approval_id: approval_id.map(AutomationApprovalId::new).transpose()?,
            request_id: RequestId::new(request_id)?,
            version: from_sql_u64(version)?,
            delta_allocated_krw: SignedAmount::new(parse_decimal(&delta_allocated_krw)?)?,
            allocated_after_krw: QuoteAmount::new(parse_decimal(&allocated_after_krw)?)?,
            held_funds_after_krw: QuoteAmount::new(parse_decimal(&held_funds_after_krw)?)?,
            valid_from_utc: valid_from_utc
                .as_deref()
                .map(UtcTimestamp::parse_rfc3339)
                .transpose()?,
            valid_until_utc: valid_until_utc
                .as_deref()
                .map(UtcTimestamp::parse_rfc3339)
                .transpose()?,
            detail_json: serde_json::from_str(&detail_raw).map_err(json_error)?,
            observed_at_utc: UtcTimestamp::parse_rfc3339(&observed_at_utc)?,
        })
    })())
}

pub(super) fn persist_applied_capital_request_in_tx(
    connection: &Connection,
    write: &AutomationCapitalWrite,
    payload_digest: &ContentHash,
    response: &AutomationCapitalWriteResponse,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let (account_identity, allocation_id, session_id, approval_id) = capital_write_metadata(write);
    let request_json = serde_json::to_string(write).map_err(json_error)?;
    let response_json = serde_json::to_string(response).map_err(json_error)?;
    connection
        .execute(
            "INSERT INTO automation_capital_requests(\
                 request_id, action, account_identity, allocation_id, session_id, approval_id, \
                 payload_digest, request_json, state, response_json, reason, created_at_utc\
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'APPLIED',?9,NULL,?10)",
            params![
                write.request_id().as_str(),
                capital_write_action_name(write.action()),
                account_identity,
                allocation_id,
                session_id,
                approval_id,
                payload_digest.as_str(),
                request_json,
                response_json,
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(super) fn persist_rejected_capital_request(
    connection: &mut Connection,
    write: &AutomationCapitalWrite,
    payload_digest: &ContentHash,
    reason: &str,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let (account_identity, allocation_id, session_id, approval_id) = capital_write_metadata(write);
    let request_json = serde_json::to_string(write).map_err(json_error)?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_error)?;
    tx.execute(
        "INSERT OR IGNORE INTO automation_capital_requests(\
             request_id, action, account_identity, allocation_id, session_id, approval_id, \
             payload_digest, request_json, state, response_json, reason, created_at_utc\
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'REJECTED',NULL,?9,?10)",
        params![
            write.request_id().as_str(),
            capital_write_action_name(write.action()),
            account_identity,
            allocation_id,
            session_id,
            approval_id,
            payload_digest.as_str(),
            request_json,
            reason,
            now.to_rfc3339(),
        ],
    )
    .map_err(sql_error)?;
    tx.commit().map_err(sql_error)
}

fn capital_write_metadata(
    write: &AutomationCapitalWrite,
) -> (Option<&str>, Option<&str>, Option<&str>, Option<&str>) {
    match write {
        AutomationCapitalWrite::SetAccountCap {
            account_identity, ..
        } => (Some(account_identity.as_str()), None, None, None),
        AutomationCapitalWrite::AllocateCapital {
            account_identity,
            allocation_id,
            session_id,
            approval_id,
            ..
        } => (
            Some(account_identity.as_str()),
            Some(allocation_id.as_str()),
            session_id.as_ref().map(AutomationSessionId::as_str),
            Some(approval_id.as_str()),
        ),
        AutomationCapitalWrite::UpdateAllocation { allocation_id, .. }
        | AutomationCapitalWrite::RecallCapital { allocation_id, .. } => {
            (None, Some(allocation_id.as_str()), None, None)
        }
        AutomationCapitalWrite::BindAllocationSession {
            allocation_id,
            session_id,
            ..
        } => (
            None,
            Some(allocation_id.as_str()),
            Some(session_id.as_str()),
            None,
        ),
    }
}

const fn capital_write_action_name(action: AutomationCapitalWriteAction) -> &'static str {
    match action {
        AutomationCapitalWriteAction::SetAccountCap => "SET_ACCOUNT_CAP",
        AutomationCapitalWriteAction::AllocateCapital => "ALLOCATE_CAPITAL",
        AutomationCapitalWriteAction::UpdateAllocation => "UPDATE_ALLOCATION",
        AutomationCapitalWriteAction::RecallCapital => "RECALL_CAPITAL",
        AutomationCapitalWriteAction::BindAllocationSession => "BIND_ALLOCATION_SESSION",
    }
}

const fn capital_event_kind_name(kind: AutomationCapitalEventKind) -> &'static str {
    match kind {
        AutomationCapitalEventKind::AccountCapSet => "ACCOUNT_CAP_SET",
        AutomationCapitalEventKind::CapitalAllocated => "CAPITAL_ALLOCATED",
        AutomationCapitalEventKind::CapitalUpdated => "CAPITAL_UPDATED",
        AutomationCapitalEventKind::CapitalRecalled => "CAPITAL_RECALLED",
        AutomationCapitalEventKind::AllocationSessionBound => "ALLOCATION_SESSION_BOUND",
    }
}

fn parse_capital_event_kind(raw: &str) -> Result<AutomationCapitalEventKind, LabError> {
    match raw {
        "ACCOUNT_CAP_SET" => Ok(AutomationCapitalEventKind::AccountCapSet),
        "CAPITAL_ALLOCATED" => Ok(AutomationCapitalEventKind::CapitalAllocated),
        "CAPITAL_UPDATED" => Ok(AutomationCapitalEventKind::CapitalUpdated),
        "CAPITAL_RECALLED" => Ok(AutomationCapitalEventKind::CapitalRecalled),
        "ALLOCATION_SESSION_BOUND" => Ok(AutomationCapitalEventKind::AllocationSessionBound),
        other => Err(LabError::DataCorrupt(format!(
            "unknown capital ledger event kind {other}"
        ))),
    }
}
