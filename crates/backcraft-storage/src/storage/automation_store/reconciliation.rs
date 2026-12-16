//! Restart and order reconciliation: recovery-cause clearing, venue readback and fill facts.

use super::{
    Store, checked_sum, from_sql_u64, insert_event, json_error, load_order_view, load_view,
    load_view_with_policy, next_event_sequence, order_state_name, parse_decimal, parse_mode,
    parse_order_state, side_name, sql_error, to_sql_u64,
};
use backcraft_contracts::{
    AutomationEventKind, AutomationFreshness, AutomationOrderIdentifier, AutomationOrderRequest,
    AutomationOrderState, AutomationOrderView, AutomationRiskPolicy, AutomationSessionMode,
    AutomationSessionView, ContentHash, LabError, MarketId, UtcTimestamp,
};
use backcraft_engine::automation::validate_order_update;
use backcraft_upbit::upbit::client::UpbitOrderDetail;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{OptionalExtension, Transaction, params};
use rust_decimal::Decimal;

fn read_order_fill_facts(
    transaction: &Transaction<'_>,
    identifier: &AutomationOrderIdentifier,
) -> Result<(u64, Decimal), LabError> {
    let mut statement = transaction
        .prepare(
            "SELECT volume FROM automation_fills WHERE client_identifier=?1 ORDER BY trade_time_utc,receipt_sequence",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([identifier.as_str()], |row| row.get::<_, String>(0))
        .map_err(sql_error)?;
    let mut count = 0_u64;
    let mut volume = Decimal::ZERO;
    for row in rows {
        let row = row.map_err(sql_error)?;
        count = count
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("automation fill count overflow".into()))?;
        volume = checked_sum(volume, parse_decimal(&row)?)?;
    }
    Ok((count, volume))
}

fn merge_order_state(
    previous: AutomationOrderState,
    observed: AutomationOrderState,
    previous_volume: Decimal,
    observed_volume: Decimal,
) -> Result<AutomationOrderState, LabError> {
    match previous {
        AutomationOrderState::Filled => {
            if observed_volume != previous_volume {
                return Err(LabError::DataCorrupt(
                    "filled order cumulative execution changed after terminal proof".into(),
                ));
            }
            Ok(AutomationOrderState::Filled)
        }
        AutomationOrderState::Cancelled => match observed {
            AutomationOrderState::Filled => Ok(AutomationOrderState::Filled),
            AutomationOrderState::Cancelled => Ok(AutomationOrderState::Cancelled),
            AutomationOrderState::Open | AutomationOrderState::PartiallyFilled
                if observed_volume == previous_volume =>
            {
                Ok(AutomationOrderState::Cancelled)
            }
            AutomationOrderState::Open | AutomationOrderState::PartiallyFilled => {
                Ok(AutomationOrderState::NeedsReconciliation)
            }
            _ => Err(LabError::DataCorrupt(
                "cancelled order received an incompatible terminal state".into(),
            )),
        },
        AutomationOrderState::Rejected => Err(LabError::DataCorrupt(
            "rejected order cannot receive later venue state".into(),
        )),
        AutomationOrderState::Reserved
        | AutomationOrderState::SubmittedUnknown
        | AutomationOrderState::Open
        | AutomationOrderState::PartiallyFilled
        | AutomationOrderState::NeedsReconciliation => Ok(observed),
    }
}

impl Store {
    /// Mark process-owned running sessions for restart reconciliation before the coordinator
    /// can evaluate another candle or submit another order.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_require_restart_reconciliation(
        &mut self,
        now: UtcTimestamp,
    ) -> Result<u32, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let ids = {
            let mut statement = transaction
                .prepare("SELECT session_id FROM automation_sessions WHERE state='RUNNING' ORDER BY session_id ASC")
                .map_err(sql_error)?;
            statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?
        };
        for raw in &ids {
            let id = backcraft_contracts::AutomationSessionId::new(raw.clone())?;
            let view = load_view(&transaction, &id, now)?.ok_or_else(|| {
                LabError::DataCorrupt("automation session vanished during recovery".into())
            })?;
            let sequence = view.sequence.checked_add(1).ok_or_else(|| {
                LabError::ResourceLimit("automation sequence exhausted during recovery".into())
            })?;
            transaction
                .execute(
                    "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION',sequence=?1, \
                     recovery_reason='PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',updated_at_utc=?2 \
                     WHERE session_id=?3 AND sequence=?4",
                    params![to_sql_u64(sequence)?, now.to_rfc3339(), id.as_str(), to_sql_u64(view.sequence)?],
                )
                .map_err(sql_error)?;
            insert_event(
                &transaction,
                &id,
                next_event_sequence(&transaction, &id)?,
                AutomationEventKind::NeedsReconciliation,
                now,
                serde_json::json!({"reason":"PROCESS_RESTART"}),
            )?;
        }
        transaction.commit().map_err(sql_error)?;
        u32::try_from(ids.len())
            .map_err(|_| LabError::ResourceLimit("automation restart count overflow".into()))
    }

    /// Complete only the process-restart recovery reason after exact account and
    /// order reconciliation. Candle decisions may be replayed under that reason,
    /// but no adapter admission or send is allowed until this CAS succeeds.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_lines)] // Recovery evidence, sequence CAS and audit receipt form one durable state transition.
    pub fn automation_complete_restart_reconciliation_with_policy(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionView, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT account_identity,mode,state,sequence,market,risk_json,recovery_reason \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown automation session".into()))?;
        if row.2 != "NEEDS_RECONCILIATION"
            || row.6.as_deref() != Some("PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK")
        {
            return Err(LabError::Conflict(
                "only the process-restart reconciliation reason can be automatically completed"
                    .into(),
            ));
        }
        let mode = parse_mode(&row.1)?;
        if mode == AutomationSessionMode::Live && !live_execution_policy.is_enabled() {
            return Err(LabError::BlockedEvidence(
                "live automation remains fail-closed during restart recovery".into(),
            ));
        }
        let risk: AutomationRiskPolicy = serde_json::from_str(&row.5).map_err(json_error)?;
        risk.validate_for_mode(mode)?;
        let market = MarketId::parse_upbit(&row.4)?;
        let mark =
            self.latest_account_market_mark(&row.0, &market, now, risk.max_feed_age_seconds)?;
        let position = self.automation_account_position(
            session_id,
            backcraft_contracts::PriceKrw::new(mark)?,
            now,
        )?;
        if position.equity_krw.get() <= Decimal::ZERO {
            return Err(LabError::BlockedEvidence(
                "restart reconciliation requires positive valued account equity".into(),
            ));
        }
        let view =
            self.automation_get_session_with_policy(session_id, now, live_execution_policy)?;
        let account_risk = view.account_risk.as_ref().ok_or_else(|| {
            LabError::BlockedEvidence("restart reconciliation account projection is missing".into())
        })?;
        if account_risk.balance.freshness != AutomationFreshness::Fresh
            || account_risk.feed.freshness != AutomationFreshness::Fresh
        {
            return Err(LabError::BlockedEvidence(
                "restart reconciliation requires fresh account and completed-feed observations"
                    .into(),
            ));
        }
        if mode == AutomationSessionMode::Live && !account_risk.risk.live_grant_active {
            return Err(LabError::BlockedEvidence(
                "live restart recovery requires an active durable live grant".into(),
            ));
        }
        if mode == AutomationSessionMode::Live && account_risk.effective_loss.admission_blocked {
            return Err(LabError::BlockedEvidence(
                "live restart recovery requires a verified effective loss reference".into(),
            ));
        }
        let blocking_orders: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1 \
                 AND state IN ('SUBMITTED_UNKNOWN','OPEN','PARTIALLY_FILLED','NEEDS_RECONCILIATION')",
                [session_id.as_str()],
                |query| query.get(0),
            )
            .map_err(sql_error)?;
        if blocking_orders != 0 {
            return Err(LabError::Conflict(
                "restart reconciliation still has orders requiring identifier readback or terminal resolution".into(),
            ));
        }
        let unknown_account_orders: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_orders WHERE account_identity=?1 \
                 AND state IN ('SUBMITTED_UNKNOWN','NEEDS_RECONCILIATION')",
                [&row.0],
                |query| query.get(0),
            )
            .map_err(sql_error)?;
        if unknown_account_orders != 0 {
            return Err(LabError::Conflict(
                "another order on the shared account still requires identifier readback".into(),
            ));
        }
        let emergency: bool = self
            .connection
            .query_row(
                if mode == AutomationSessionMode::Live {
                    "SELECT emergency_latched OR order_admission_blocked FROM trading_control_state WHERE singleton=1"
                } else {
                    "SELECT emergency_latched FROM trading_control_state WHERE singleton=1"
                },
                [],
                |query| query.get(0),
            )
            .map_err(sql_error)?;
        if emergency {
            return Err(LabError::BlockedEvidence(
                "durable emergency/order-admission latch blocks restart recovery".into(),
            ));
        }

        let expected_sequence = from_sql_u64(row.3)?;
        let next_sequence = expected_sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation session sequence exhausted".into())
        })?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let changed = transaction
            .execute(
                "UPDATE automation_sessions SET state='RUNNING',sequence=?1,recovery_reason=NULL,updated_at_utc=?2 \
                 WHERE session_id=?3 AND state='NEEDS_RECONCILIATION' \
                   AND recovery_reason='PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' AND sequence=?4",
                params![to_sql_u64(next_sequence)?,now.to_rfc3339(),session_id.as_str(),to_sql_u64(expected_sequence)?],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "restart recovery session compare-and-swap failed".into(),
            ));
        }
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::Resumed,
            now,
            serde_json::json!({"reason":"PROCESS_RESTART_RECONCILIATION_COMPLETE","sequence":next_sequence}),
        )?;
        let view = load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
            .ok_or_else(|| {
                LabError::DataCorrupt("recovered automation session cannot be read back".into())
            })?;
        transaction.commit().map_err(sql_error)?;
        Ok(view)
    }

    /// Clear the recoverable order-readback cause, or a restart cause preserved
    /// by user pause/stop, after every account order is terminal and fresh
    /// account/feed/position evidence agrees. The sequence
    /// CAS restores RUNNING only from the automation overlay state; PAUSED,
    /// STOPPED, and approval/fault control states remain unchanged.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_lines)] // Clearing a recovery cause and its CAS/event must share one evidence-gated transition.
    pub fn automation_complete_order_reconciliation_with_policy(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        expected_sequence: u64,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionView, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT account_identity,mode,state,sequence,market,risk_json,recovery_reason \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown automation session".into()))?;
        let sequence = from_sql_u64(row.3)?;
        if sequence != expected_sequence {
            return Err(LabError::Conflict(format!(
                "automation recovery sequence conflict for {session_id}: expected {expected_sequence}, current {sequence}"
            )));
        }
        let recovery_reason = row.6.as_deref().ok_or_else(|| {
            LabError::Conflict("automation session has no recoverable order-readback cause".into())
        })?;
        let order_readback_reason = recovery_reason == "ORDER_READBACK_REQUIRED";
        let process_restart_reason =
            recovery_reason == "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";
        let user_controlled_state = matches!(row.2.as_str(), "PAUSED" | "STOPPED");
        if !(order_readback_reason || process_restart_reason && user_controlled_state) {
            return Err(LabError::Conflict(
                "only an order-readback cause or a user-controlled restart cause can be cleared"
                    .into(),
            ));
        }
        if !matches!(
            row.2.as_str(),
            "NEEDS_RECONCILIATION" | "PAUSED" | "STOPPED" | "BLOCKED_APPROVAL" | "FAULTED"
        ) {
            return Err(LabError::Conflict(
                "automation session control state does not permit recovery completion".into(),
            ));
        }
        let mode = parse_mode(&row.1)?;
        if mode == AutomationSessionMode::Live && !live_execution_policy.is_enabled() {
            return Err(LabError::BlockedEvidence(
                "live automation remains fail-closed during order recovery".into(),
            ));
        }
        let risk: AutomationRiskPolicy = serde_json::from_str(&row.5).map_err(json_error)?;
        risk.validate_for_mode(mode)?;
        let market = MarketId::parse_upbit(&row.4)?;
        let mark =
            self.latest_account_market_mark(&row.0, &market, now, risk.max_feed_age_seconds)?;
        let position = self.automation_account_position(
            session_id,
            backcraft_contracts::PriceKrw::new(mark)?,
            now,
        )?;
        if position.equity_krw.get() <= Decimal::ZERO {
            return Err(LabError::BlockedEvidence(
                "order recovery requires positive valued account equity".into(),
            ));
        }
        let view =
            self.automation_get_session_with_policy(session_id, now, live_execution_policy)?;
        let projection = view.account_risk.as_ref().ok_or_else(|| {
            LabError::BlockedEvidence("order recovery account projection is missing".into())
        })?;
        if projection.balance.freshness != AutomationFreshness::Fresh
            || projection.feed.freshness != AutomationFreshness::Fresh
        {
            return Err(LabError::BlockedEvidence(
                "order recovery requires fresh account and completed-feed observations".into(),
            ));
        }
        if mode == AutomationSessionMode::Live && !projection.risk.live_grant_active {
            return Err(LabError::BlockedEvidence(
                "live order recovery requires an active durable live grant".into(),
            ));
        }
        if mode == AutomationSessionMode::Live && projection.effective_loss.admission_blocked {
            return Err(LabError::BlockedEvidence(
                "live order recovery requires a verified effective loss reference".into(),
            ));
        }
        let unresolved_account_orders: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_orders WHERE account_identity=?1 \
                 AND state NOT IN ('FILLED','CANCELLED','REJECTED')",
                [&row.0],
                |query| query.get(0),
            )
            .map_err(sql_error)?;
        let pending_cancel_requests: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_session_requests WHERE session_id=?1 \
                 AND action='CANCEL_ORDER' AND state='PENDING'",
                [session_id.as_str()],
                |query| query.get(0),
            )
            .map_err(sql_error)?;
        if unresolved_account_orders != 0 || pending_cancel_requests != 0 {
            return Err(LabError::Conflict(
                "account order/cancel readback remains unresolved".into(),
            ));
        }
        let admission_blocked: bool = self
            .connection
            .query_row(
                if mode == AutomationSessionMode::Live {
                    "SELECT emergency_latched OR order_admission_blocked FROM trading_control_state WHERE singleton=1"
                } else {
                    "SELECT emergency_latched FROM trading_control_state WHERE singleton=1"
                },
                [],
                |query| query.get(0),
            )
            .map_err(sql_error)?;
        if admission_blocked {
            return Err(LabError::BlockedEvidence(
                "durable emergency/order-admission latch blocks order recovery".into(),
            ));
        }

        let next_sequence = sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation session sequence exhausted".into())
        })?;
        let restored_state = if row.2 == "NEEDS_RECONCILIATION" && order_readback_reason {
            "RUNNING"
        } else {
            row.2.as_str()
        };
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let changed = transaction
            .execute(
                "UPDATE automation_sessions SET state=?1,sequence=?2,recovery_reason=NULL,updated_at_utc=?3 \
                 WHERE session_id=?4 AND state=?5 AND sequence=?6 AND recovery_reason=?7",
                params![restored_state,to_sql_u64(next_sequence)?,now.to_rfc3339(),session_id.as_str(),row.2,to_sql_u64(expected_sequence)?,recovery_reason],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "order recovery compare-and-swap failed".into(),
            ));
        }
        if restored_state == "RUNNING" {
            insert_event(
                &transaction,
                session_id,
                next_event_sequence(&transaction, session_id)?,
                AutomationEventKind::Resumed,
                now,
                serde_json::json!({"reason":"ORDER_READBACK_AND_ACCOUNT_RECONCILIATION_COMPLETE","sequence":next_sequence}),
            )?;
        } else {
            insert_event(
                &transaction,
                session_id,
                next_event_sequence(&transaction, session_id)?,
                AutomationEventKind::OrderReconciled,
                now,
                serde_json::json!({
                    "recovery_reason_cleared": recovery_reason,
                    "state_preserved": restored_state,
                    "sequence": next_sequence,
                }),
            )?;
        }
        let view = load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
            .ok_or_else(|| {
                LabError::DataCorrupt("recovered automation session cannot be read back".into())
            })?;
        transaction.commit().map_err(sql_error)?;
        Ok(view)
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_mark_order_needs_reconciliation(
        &mut self,
        identifier: &AutomationOrderIdentifier,
        reason: &str,
        now: UtcTimestamp,
    ) -> Result<(), LabError> {
        if reason.is_empty() || reason.len() > 2_048 {
            return Err(LabError::InvalidConfig(
                "reconciliation reason exceeds bounds".into(),
            ));
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let order = transaction
            .query_row(
                "SELECT o.session_id,o.state,s.state,s.recovery_reason FROM automation_orders o \
                 JOIN automation_sessions s USING(session_id) WHERE o.client_identifier=?1",
                [identifier.as_str()],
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
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown automation order identifier".into()))?;
        transaction
            .execute(
                "UPDATE automation_orders SET state='NEEDS_RECONCILIATION',updated_at_utc=?1 \
                 WHERE client_identifier=?2 AND state NOT IN ('FILLED','CANCELLED','REJECTED','NEEDS_RECONCILIATION')",
                params![now.to_rfc3339(), identifier.as_str()],
            )
            .map_err(sql_error)?;
        let changed: u32 = transaction
            .query_row("SELECT changes()", [], |row| row.get(0))
            .map_err(sql_error)?;
        if changed == 1 {
            let session_id = backcraft_contracts::AutomationSessionId::new(order.0)?;
            // Order read failures get one typed recoverable cause. Preserve any
            // existing restart/gap/manual cause, and never turn user-paused,
            // stopped, or blocked control state back into RUNNING implicitly.
            if order.2 == "RUNNING" {
                transaction
                    .execute(
                        "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION',recovery_reason=?1,updated_at_utc=?2 \
                         WHERE session_id=?3 AND state='RUNNING'",
                        params!["ORDER_READBACK_REQUIRED", now.to_rfc3339(), session_id.as_str()],
                    )
                    .map_err(sql_error)?;
            } else if order.2 == "NEEDS_RECONCILIATION" && order.3.is_none() {
                transaction
                    .execute(
                        "UPDATE automation_sessions SET recovery_reason=?1,updated_at_utc=?2 \
                         WHERE session_id=?3 AND state='NEEDS_RECONCILIATION' AND recovery_reason IS NULL",
                        params!["ORDER_READBACK_REQUIRED", now.to_rfc3339(), session_id.as_str()],
                    )
                    .map_err(sql_error)?;
            } else if matches!(
                order.2.as_str(),
                "PAUSED" | "STOPPED" | "BLOCKED_APPROVAL" | "FAULTED"
            ) {
                transaction
                    .execute(
                        "UPDATE automation_sessions SET recovery_reason=COALESCE(recovery_reason,?1),updated_at_utc=?2 \
                         WHERE session_id=?3 AND state=?4",
                        params!["ORDER_READBACK_REQUIRED", now.to_rfc3339(), session_id.as_str(), order.2],
                    )
                    .map_err(sql_error)?;
            }
            insert_event(
                &transaction,
                &session_id,
                next_event_sequence(&transaction, &session_id)?,
                AutomationEventKind::NeedsReconciliation,
                now,
                serde_json::json!({
                    "client_identifier":identifier,
                    "reason":reason,
                    "recovery_cause":"ORDER_READBACK_REQUIRED",
                    "previous_recovery_reason":order.3
                }),
            )?;
        }
        transaction.commit().map_err(sql_error)
    }

    /// Apply one strict identifier readback, append unique trades and book only the
    /// positive cumulative paid-fee delta. A reservation is released only on terminal proof.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_lines)] // Unique fills, cumulative fee deltas, state and reservation settlement commit together.
    pub fn automation_reconcile_order(
        &mut self,
        detail: &UpbitOrderDetail,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderView, LabError> {
        let identifier = detail.identifier.as_deref().ok_or_else(|| {
            LabError::DataCorrupt("order readback omitted client identifier".into())
        })?;
        let identifier = AutomationOrderIdentifier::new(identifier.to_owned())?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let row = transaction
            .query_row(
                "SELECT o.session_id,o.order_request_json,o.state,o.venue_order_uuid, \
                        o.executed_volume,o.paid_fee_krw,o.trades_count,o.detail_json,o.intent_id, \
                        o.remaining_volume,o.reserved_fee_krw,o.remaining_fee_krw,o.locked_amount,o.locked_currency \
                 FROM automation_orders o WHERE o.client_identifier=?1",
                [identifier.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, Option<String>>(9)?,
                        row.get::<_, String>(10)?,
                        row.get::<_, String>(11)?,
                        row.get::<_, String>(12)?,
                        row.get::<_, String>(13)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig("order readback has no durable local intent".into())
            })?;
        let request: AutomationOrderRequest = serde_json::from_str(&row.1).map_err(json_error)?;
        if request.client_identifier != identifier {
            return Err(LabError::DataCorrupt(
                "stored order request identifier mismatch".into(),
            ));
        }
        let update = validate_order_update(&request, detail, now)?;
        if row.3.as_ref().is_some_and(|uuid| uuid != &detail.uuid) {
            return Err(LabError::DataCorrupt(
                "venue UUID changed for one client identifier".into(),
            ));
        }
        let previous_volume = parse_decimal(&row.4)?;
        let previous_fee = parse_decimal(&row.5)?;
        let previous_count = from_sql_u64(row.6)?;
        let executed = update.executed_volume.get();
        let paid_fee = update.paid_fee.get();
        if executed < previous_volume
            || paid_fee < previous_fee
            || update.trade_count < previous_count
        {
            return Err(LabError::DataCorrupt(
                "venue order readback regressed cumulative volume, fee, or trade count".into(),
            ));
        }
        let previous_state = parse_order_state(&row.2)?;
        if previous_state == AutomationOrderState::Rejected {
            return Err(LabError::DataCorrupt(
                "venue returned an order for an intent already durably rejected".into(),
            ));
        }
        let session_id = backcraft_contracts::AutomationSessionId::new(row.0)?;
        let mut inserted_fills = 0_u64;
        for fill in &update.fills {
            let source_digest = ContentHash::of_value(fill)?.to_string();
            let existing = transaction
                .query_row(
                    "SELECT client_identifier,market,side,price_krw,volume,funds_krw,trade_time_utc \
                     FROM automation_fills WHERE trade_uuid=?1",
                    [&fill.trade_uuid],
                    |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,
                        row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,String>(5)?,
                        row.get::<_,String>(6)?)),
                )
                .optional()
                .map_err(sql_error)?;
            if let Some(existing) = existing {
                // The source digest is not compared: it holds sub-second time, which
                // the venue drops from the same trade on a later read.
                if existing.0 != identifier.as_str()
                    || existing.1 != fill.market.code()
                    || existing.2 != side_name(fill.side)
                    || existing.3 != fill.price_krw.get().to_string()
                    || existing.4 != fill.volume.get().to_string()
                    || existing.5 != fill.funds_krw.get().to_string()
                    || existing.6 != fill.observed_at_utc.to_rfc3339()
                {
                    return Err(LabError::DataCorrupt(
                        "venue trade UUID conflicts with an existing durable fill".into(),
                    ));
                }
                continue;
            }
            transaction
                .execute(
                    "INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side, \
                         price_krw,volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                    params![
                        fill.trade_uuid,
                        identifier.as_str(),
                        session_id.as_str(),
                        fill.market.code(),
                        side_name(fill.side),
                        fill.price_krw.get().to_string(),
                        fill.volume.get().to_string(),
                        fill.funds_krw.get().to_string(),
                        fill.observed_at_utc.to_rfc3339(),
                        source_digest,
                        now.to_rfc3339(),
                    ],
                )
                .map_err(sql_error)?;
            inserted_fills = inserted_fills
                .checked_add(1)
                .ok_or_else(|| LabError::ResourceLimit("automation fill count overflow".into()))?;
        }
        let stored_fill_facts = read_order_fill_facts(&transaction, &identifier)?;
        if stored_fill_facts.0 != update.trade_count || stored_fill_facts.1 != executed {
            return Err(LabError::DataCorrupt(
                "durable unique fill ledger differs from venue cumulative count/volume".into(),
            ));
        }
        let fee_delta = paid_fee - previous_fee;
        if fee_delta > Decimal::ZERO {
            let previous_sequence: Option<i64> = transaction
                .query_row(
                    "SELECT MAX(sequence) FROM automation_fee_accruals WHERE client_identifier=?1",
                    [identifier.as_str()],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            let sequence = previous_sequence
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| {
                    LabError::ResourceLimit("automation fee sequence overflow".into())
                })?;
            transaction
                .execute(
                    "INSERT INTO automation_fee_accruals(client_identifier,sequence,delta_paid_fee_krw, \
                         cumulative_paid_fee_krw,observed_at_utc) VALUES (?1,?2,?3,?4,?5)",
                    params![identifier.as_str(),sequence,fee_delta.to_string(),paid_fee.to_string(),now.to_rfc3339()],
                )
                .map_err(sql_error)?;
        }
        let merged_state =
            merge_order_state(previous_state, update.state, previous_volume, executed)?;
        let state_text = order_state_name(merged_state);
        let detail_json = serde_json::to_string(detail).map_err(json_error)?;
        let observed_remaining = update
            .remaining_volume
            .map(backcraft_contracts::AssetQuantity::get);
        let previous_remaining = row.9.as_deref().map(parse_decimal).transpose()?;
        let readback_changed = merged_state != previous_state
            || row.3.as_deref() != Some(update.venue_uuid.as_str())
            || previous_volume != executed
            || previous_fee != paid_fee
            || previous_count != update.trade_count
            || previous_remaining != observed_remaining
            || parse_decimal(&row.10)? != update.reserved_fee.get()
            || parse_decimal(&row.11)? != update.remaining_fee.get()
            || parse_decimal(&row.12)? != update.locked_amount
            || row.13 != update.locked_currency;
        if !readback_changed && inserted_fills == 0 && fee_delta == Decimal::ZERO {
            let view = load_order_view(&transaction, &identifier)?
                .ok_or_else(|| LabError::DataCorrupt("reconciled order is missing".into()))?;
            transaction.commit().map_err(sql_error)?;
            return Ok(view);
        }
        transaction
            .execute(
                "UPDATE automation_orders SET state=?1,venue_order_uuid=COALESCE(venue_order_uuid,?2), \
                     executed_volume=?3,remaining_volume=?4,reserved_fee_krw=?5,remaining_fee_krw=?6, \
                     paid_fee_krw=?7,locked_amount=?8,locked_currency=?9,trades_count=?10, \
                     venue_created_at_utc=COALESCE(venue_created_at_utc,?11),updated_at_utc=?12,detail_json=?13 \
                 WHERE client_identifier=?14",
                params![
                    state_text,
                    detail.uuid,
                    executed.to_string(),
                    observed_remaining.map(|volume| volume.to_string()),
                    update.reserved_fee.get().to_string(),
                    update.remaining_fee.get().to_string(),
                    paid_fee.to_string(),
                    update.locked_amount.to_string(),
                    update.locked_currency,
                    to_sql_u64(update.trade_count)?,
                    detail.created_at,
                    now.to_rfc3339(),
                    detail_json,
                    identifier.as_str(),
                ],
            )
            .map_err(sql_error)?;
        if matches!(
            merged_state,
            AutomationOrderState::Filled
                | AutomationOrderState::Cancelled
                | AutomationOrderState::Rejected
        ) {
            transaction
                .execute(
                    "UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc=?1 \
                     WHERE client_identifier=?2 AND state='ACTIVE'",
                    params![now.to_rfc3339(), identifier.as_str()],
                )
                .map_err(sql_error)?;
            transaction
                .execute(
                    "UPDATE automation_intents SET state='ORDER_RECONCILED' WHERE intent_id=?1",
                    [row.8.as_str()],
                )
                .map_err(sql_error)?;
        }
        insert_event(
            &transaction,
            &session_id,
            next_event_sequence(&transaction, &session_id)?,
            AutomationEventKind::OrderReconciled,
            now,
            serde_json::json!({"client_identifier":identifier,"state":state_text,
                "executed_volume":update.executed_volume,"paid_fee_krw":update.paid_fee,"fee_delta_krw":fee_delta}),
        )?;
        if inserted_fills > 0 {
            insert_event(
                &transaction,
                &session_id,
                next_event_sequence(&transaction, &session_id)?,
                AutomationEventKind::FillRecorded,
                now,
                serde_json::json!({"client_identifier":identifier,"new_trade_count":inserted_fills}),
            )?;
        }
        let view = load_order_view(&transaction, &identifier)?
            .ok_or_else(|| LabError::DataCorrupt("reconciled order is missing".into()))?;
        transaction.commit().map_err(sql_error)?;
        Ok(view)
    }
}
