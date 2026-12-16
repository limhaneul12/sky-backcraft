//! Order cancel flow: pending cancel requests, cancel preparation and finalization.

use super::{
    MAX_AUTOMATION_PAGE, Store, from_sql_u64, insert_event, json_error, load_order_view, load_view,
    next_event_sequence, parse_mode, request_digest, sql_error, to_sql_u64,
};
use backcraft_contracts::{
    AutomationAction, AutomationCommandOutcome, AutomationEventKind, AutomationOrderState,
    AutomationSessionCommandResponse, AutomationSessionMode, AutomationSessionReceipt,
    AutomationSessionWrite, LabError, RequestId, UtcTimestamp,
};
use backcraft_engine::automation::{AutomationCancelPreparation, AutomationPendingCancelRequest};
use backcraft_upbit::upbit::client::UpbitOrderDetail;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{OptionalExtension, params};

impl Store {
    /// Recover durable cancellation requests without implying a resend. A claimed
    /// request must only be resolved by identifier lookup; an unclaimed request may
    /// enter `automation_prepare_cancel`, whose CAS returns the sole send permit.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_pending_cancel_requests(
        &self,
        limit: u32,
    ) -> Result<Vec<AutomationPendingCancelRequest>, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(
                "invalid pending automation cancellation request limit".into(),
            ));
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT request_json,response_json FROM automation_session_requests \
                 WHERE state='PENDING' AND action='CANCEL_ORDER' \
                 ORDER BY CASE WHEN response_json IS NOT NULL THEN 0 ELSE 1 END, \
                          created_at_utc,request_id LIMIT ?1",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([i64::from(limit)], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (write_json, response_json) = row.map_err(sql_error)?;
            let write: AutomationSessionWrite =
                serde_json::from_str(&write_json).map_err(json_error)?;
            if !matches!(write, AutomationSessionWrite::CancelOrder { .. }) {
                return Err(LabError::DataCorrupt(
                    "non-cancel appeared in cancellation recovery".into(),
                ));
            }
            if let Some(response_json) = response_json.as_deref() {
                let response: AutomationSessionCommandResponse =
                    serde_json::from_str(response_json).map_err(json_error)?;
                if response.receipt.outcome != AutomationCommandOutcome::Pending {
                    return Err(LabError::DataCorrupt(
                        "pending cancellation request has a non-pending claim response".into(),
                    ));
                }
            }
            Ok(AutomationPendingCancelRequest {
                write,
                claimed: response_json.is_some(),
            })
        })
        .collect()
    }

    /// Durably claim one explicit mock cancellation. The order enters readback-only
    /// reconciliation before DELETE; later calls return `should_send=false`.
    #[cfg(test)]
    pub(crate) fn automation_prepare_cancel(
        &mut self,
        write: &AutomationSessionWrite,
        now: UtcTimestamp,
    ) -> Result<AutomationCancelPreparation, LabError> {
        self.automation_prepare_cancel_with_policy(write, now, LiveExecutionPolicy::Disabled)
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[expect(
        clippy::too_many_lines,
        reason = "cancel CAS, request claim and reservation state form one durable pre-effect transaction"
    )]
    pub fn automation_prepare_cancel_with_policy(
        &mut self,
        write: &AutomationSessionWrite,
        now: UtcTimestamp,
        _live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationCancelPreparation, LabError> {
        let (request_id, session_id, expected_sequence, identifier) = match write {
            AutomationSessionWrite::CancelOrder {
                request_id,
                session_id,
                expected_sequence,
                client_identifier,
            } => (
                request_id,
                session_id,
                *expected_sequence,
                client_identifier,
            ),
            _ => {
                return Err(LabError::InvalidConfig(
                    "cancel preparation requires cancel_order".into(),
                ));
            }
        };
        let digest = request_digest(write, None)?;
        let prior = self.automation_readback_request(request_id)?;
        match prior.state {
            backcraft_contracts::AutomationRequestReadbackState::Applied => {
                let response = prior.response.ok_or_else(|| {
                    LabError::DataCorrupt("applied cancel request omitted its response".into())
                })?;
                let venue_uuid = response
                    .order
                    .as_ref()
                    .and_then(|order| order.venue_order_uuid.clone());
                return Ok(AutomationCancelPreparation {
                    response,
                    venue_uuid,
                    should_send: false,
                });
            }
            backcraft_contracts::AutomationRequestReadbackState::Rejected => {
                return Err(LabError::Conflict(prior.reason.unwrap_or_else(|| {
                    "cancel request was previously rejected".into()
                })));
            }
            backcraft_contracts::AutomationRequestReadbackState::NotRecorded => {
                return Err(LabError::OutcomeUnknown(
                    "cancel request is not durably recorded; do not infer that no cancel was sent"
                        .into(),
                ));
            }
            backcraft_contracts::AutomationRequestReadbackState::Pending => {
                if let Some(response) = prior.response {
                    let venue_uuid = response
                        .order
                        .as_ref()
                        .and_then(|order| order.venue_order_uuid.clone());
                    return Ok(AutomationCancelPreparation {
                        response,
                        venue_uuid,
                        should_send: false,
                    });
                }
            }
        }

        let transaction = self.connection.transaction().map_err(sql_error)?;
        let request_row = transaction
            .query_row(
                "SELECT payload_digest,action,state FROM automation_session_requests WHERE request_id=?1",
                [request_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::OutcomeUnknown("cancel request disappeared before claim".into()))?;
        if request_row.0 != digest.as_str()
            || request_row.1 != "CANCEL_ORDER"
            || request_row.2 != "PENDING"
        {
            return Err(LabError::Conflict(
                "cancel request identity or state changed before claim".into(),
            ));
        }
        let session_row = transaction
            .query_row(
                "SELECT mode,state,sequence FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig("unknown automation session for cancellation".into())
            })?;
        let mode = parse_mode(&session_row.0)?;
        if mode == AutomationSessionMode::Live {
            return Err(LabError::BlockedEvidence(
                "LIVE_CANCELLATION_UNSUPPORTED".into(),
            ));
        }
        let sequence = from_sql_u64(session_row.2)?;
        if sequence != expected_sequence {
            return Err(LabError::Conflict(format!(
                "automation session sequence conflict for {session_id}: expected {expected_sequence}, current {sequence}"
            )));
        }
        if !matches!(session_row.1.as_str(), "RUNNING" | "PAUSED" | "STOPPED") {
            return Err(LabError::Conflict(
                "cancel requires a running, paused, or stopped approved session with reconciled account state".into(),
            ));
        }
        let order_row = transaction
            .query_row(
                "SELECT session_id,state,venue_order_uuid FROM automation_orders WHERE client_identifier=?1",
                [identifier.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown owned automation order".into()))?;
        if order_row.0 != session_id.as_str() {
            return Err(LabError::Conflict(
                "automation order is not owned by this session".into(),
            ));
        }
        if !matches!(order_row.1.as_str(), "OPEN" | "PARTIALLY_FILLED") {
            return Err(LabError::Conflict(
                "only an owned OPEN or PARTIALLY_FILLED mock order can be cancelled".into(),
            ));
        }
        let venue_uuid = order_row.2.ok_or_else(|| {
            LabError::BlockedEvidence(
                "owned order has no durable venue UUID for cancellation".into(),
            )
        })?;
        let next_sequence = sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation session sequence exhausted".into())
        })?;
        let next_session_state = if session_row.1 == "RUNNING" {
            "PAUSED"
        } else {
            &session_row.1
        };
        let changed = transaction
            .execute(
                "UPDATE automation_orders SET state='NEEDS_RECONCILIATION',updated_at_utc=?1 \
                 WHERE client_identifier=?2 AND state IN ('OPEN','PARTIALLY_FILLED')",
                params![now.to_rfc3339(), identifier.as_str()],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "cancel order claim lost its compare-and-swap".into(),
            ));
        }
        let changed = transaction
            .execute(
                "UPDATE automation_sessions SET state=?1,sequence=?2,updated_at_utc=?3 \
                 WHERE session_id=?4 AND sequence=?5",
                params![
                    next_session_state,
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    to_sql_u64(expected_sequence)?
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "cancel session sequence compare-and-swap failed".into(),
            ));
        }
        if session_row.1 == "RUNNING" {
            insert_event(
                &transaction,
                session_id,
                next_event_sequence(&transaction, session_id)?,
                AutomationEventKind::Paused,
                now,
                serde_json::json!({"reason":"EXPLICIT_CANCEL_AWAITING_READBACK","client_identifier":identifier}),
            )?;
        }
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::OrderCancelRequested,
            now,
            serde_json::json!({"client_identifier":identifier,"outcome":"PENDING_IDENTIFIER_READBACK"}),
        )?;
        let session = load_view(&transaction, session_id, now)?.ok_or_else(|| {
            LabError::DataCorrupt("cancelled session disappeared before readback".into())
        })?;
        let order = load_order_view(&transaction, identifier)?.ok_or_else(|| {
            LabError::DataCorrupt("cancelled order disappeared before readback".into())
        })?;
        let response = AutomationSessionCommandResponse {
            session,
            receipt: AutomationSessionReceipt {
                request_id: request_id.clone(),
                action: AutomationAction::CancelOrder,
                outcome: AutomationCommandOutcome::Pending,
                sequence: next_sequence,
                observed_at_utc: now,
                reason: Some("cancellation outcome requires order-identifier readback".into()),
            },
            order: Some(order),
            baseline: None,
            stop_report: None,
            account_flow_acknowledgement: None,
        };
        let updated = transaction
            .execute(
                "UPDATE automation_session_requests SET session_id=?1,response_json=?2,reason=?3 \
                 WHERE request_id=?4 AND payload_digest=?5 AND state='PENDING' AND response_json IS NULL",
                params![session_id.as_str(), serde_json::to_string(&response).map_err(json_error)?,
                    "cancel send outcome is pending; read back by client identifier", request_id.as_str(), digest.as_str()],
            )
            .map_err(sql_error)?;
        if updated != 1 {
            return Err(LabError::Conflict(
                "cancel request claim already has a durable outcome".into(),
            ));
        }
        transaction.commit().map_err(sql_error)?;
        Ok(AutomationCancelPreparation {
            response,
            venue_uuid: Some(venue_uuid),
            should_send: true,
        })
    }

    /// Reconcile the identifier after DELETE and finalize the request only when
    /// terminal venue state proves that cancellation or a competing fill won.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_lines)] // Terminal order reconciliation, cancellation receipt and reservation release are one transaction.
    pub fn automation_finalize_cancel(
        &mut self,
        request_id: &RequestId,
        detail: &UpbitOrderDetail,
        now: UtcTimestamp,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let readback = self.automation_readback_request(request_id)?;
        if readback.state == backcraft_contracts::AutomationRequestReadbackState::Applied {
            return readback.response.ok_or_else(|| {
                LabError::DataCorrupt("applied cancel request omitted its response".into())
            });
        }
        if readback.state != backcraft_contracts::AutomationRequestReadbackState::Pending
            || readback.response.is_none()
        {
            return Err(LabError::Conflict(
                "cancel request has no durable cancel claim to finalize".into(),
            ));
        }
        let request_json: String = self
            .connection
            .query_row(
                "SELECT request_json FROM automation_session_requests WHERE request_id=?1",
                [request_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let write: AutomationSessionWrite =
            serde_json::from_str(&request_json).map_err(json_error)?;
        let AutomationSessionWrite::CancelOrder {
            session_id,
            client_identifier: identifier,
            ..
        } = &write
        else {
            return Err(LabError::DataCorrupt(
                "cancel request payload has a different action".into(),
            ));
        };
        if detail.identifier.as_deref() != Some(identifier.as_str()) {
            return Err(LabError::DataCorrupt(
                "cancel readback identifier does not match the durable request".into(),
            ));
        }
        let order = self.automation_reconcile_order(detail, now)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let session = load_view(&transaction, session_id, now)?.ok_or_else(|| {
            LabError::DataCorrupt("cancel session missing during finalization".into())
        })?;
        let terminal = matches!(
            order.state,
            AutomationOrderState::Cancelled
                | AutomationOrderState::Filled
                | AutomationOrderState::Rejected
        );
        let outcome = match order.state {
            AutomationOrderState::Cancelled => AutomationCommandOutcome::Applied,
            AutomationOrderState::Filled | AutomationOrderState::Rejected => {
                AutomationCommandOutcome::NoOp
            }
            _ => AutomationCommandOutcome::Pending,
        };
        let reason = if terminal {
            match order.state {
                AutomationOrderState::Filled => {
                    Some("order filled before cancellation was confirmed".into())
                }
                AutomationOrderState::Rejected => Some("venue reports the order rejected".into()),
                _ => None,
            }
        } else {
            Some("venue order remains nonterminal; continue readback without another DELETE".into())
        };
        let response = AutomationSessionCommandResponse {
            receipt: AutomationSessionReceipt {
                request_id: request_id.clone(),
                action: AutomationAction::CancelOrder,
                outcome,
                sequence: session.sequence,
                observed_at_utc: now,
                reason: reason.clone(),
            },
            session: session.clone(),
            order: Some(order),
            baseline: None,
            stop_report: None,
            account_flow_acknowledgement: None,
        };
        let changed = if terminal {
            transaction.execute(
                "UPDATE automation_session_requests SET state='APPLIED',response_json=?1,reason=NULL \
                 WHERE request_id=?2 AND state='PENDING'",
                params![serde_json::to_string(&response).map_err(json_error)?, request_id.as_str()],
            )
        } else {
            transaction.execute(
                "UPDATE automation_session_requests SET response_json=?1,reason=?2 \
                 WHERE request_id=?3 AND state='PENDING'",
                params![serde_json::to_string(&response).map_err(json_error)?, reason, request_id.as_str()],
            )
        }
        .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::OutcomeUnknown(
                "cancel finalization lost durable request state".into(),
            ));
        }
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }
}
