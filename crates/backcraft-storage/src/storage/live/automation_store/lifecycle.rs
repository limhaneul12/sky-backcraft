//! Session lifecycle commands applied by the write dispatch: start, pause/resume/stop
//! transitions, the active window, account-day baseline recording, and source-gap fencing.

use super::{
    MAX_AUTOMATION_SESSIONS, Store, account_day_baseline_exists, account_day_has_recorded_activity,
    account_flow, account_has_nonterminal_orders, adoption_approval,
    ensure_live_account_identity_history, evaluate_and_persist_baseline, from_sql_u64,
    insert_event, insert_request, interval_name, json_error, load_view_with_policy,
    missing_exit_guarantee, mode_name, next_event_sequence, reject_reserved_orders_for_session,
    set_automation_recovery, sql_error, state_name, to_sql_u64, validate_account_identity,
};
use backcraft_contracts::{
    AutomationAccountDayBaselineInput, AutomationAccountDayBaselineView, AutomationAction,
    AutomationBaselineSource, AutomationCommandOutcome, AutomationEventKind, AutomationFreshness,
    AutomationRiskPolicy, AutomationSessionCommandResponse, AutomationSessionMode,
    AutomationSessionReceipt, AutomationSessionState, AutomationSessionView, ContentHash,
    FrozenPolicyRevision, LabError, MarketId, PolicyRevisionRef, RequestId, UtcTimestamp,
    parse_day_start_utc, validate_frozen_policy,
};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use rust_decimal::Decimal;

impl Store {
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // One lifecycle transaction validates frozen identity, claims capacity, and writes the start receipt/event atomically.
    pub(super) fn automation_start(
        &mut self,
        request_id: &RequestId,
        action: AutomationAction,
        request_digest: &ContentHash,
        policy_ref: &PolicyRevisionRef,
        market: &MarketId,
        decision_interval: backcraft_contracts::CandleInterval,
        mode: AutomationSessionMode,
        risk: &backcraft_contracts::AutomationRiskPolicy,
        (active_from, active_until): (Option<UtcTimestamp>, Option<UtcTimestamp>),
        approval_id: Option<&backcraft_contracts::AutomationApprovalId>,
        frozen_policy: Option<FrozenPolicyRevision>,
        account_identity: Option<&str>,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        risk.validate_for_mode(mode)?;
        if mode == AutomationSessionMode::Live {
            ensure_live_exit_guarantee(risk)?;
        }
        let frozen_policy = frozen_policy.ok_or_else(|| {
            LabError::InvalidConfig("automation start requires the exact frozen policy".into())
        })?;
        validate_frozen_policy(&frozen_policy)?;
        if frozen_policy.reference != *policy_ref {
            return Err(LabError::InputHashMismatch(
                "automation frozen policy differs from requested revision".into(),
            ));
        }
        let account_identity = account_identity.ok_or_else(|| {
            LabError::InvalidConfig(
                "automation start requires a backend-owned account scope".into(),
            )
        })?;
        validate_account_identity(mode, account_identity)?;
        let verified_approval = match adoption_approval::verify_start_approval(
            &self.connection,
            adoption_approval::StartApprovalCheckInput {
                request_id,
                account_identity,
                mode,
                approval_id,
                policy_ref,
                frozen_policy: &frozen_policy,
                market,
                decision_interval,
                risk,
                active_from,
                active_until,
                now,
            },
        ) {
            Ok(approval) => approval,
            Err(refusal) => {
                adoption_approval::persist_refusal_audit(&mut self.connection, &refusal, now)?;
                return Err(refusal.error);
            }
        };
        backcraft_contracts::validate_active_window(
            active_from,
            active_until,
            risk.hard_stop_loss_bps,
            now,
        )?;
        let _ = MarketId::parse_upbit(&market.code())?;
        let risk_json = serde_json::to_string(risk).map_err(json_error)?;
        let policy_ref_json = serde_json::to_string(policy_ref).map_err(json_error)?;
        let frozen_policy_json = serde_json::to_string(&frozen_policy).map_err(json_error)?;
        let checkpoint_json = "{}";
        let session_id = backcraft_contracts::AutomationSessionId::from_seed(&format!(
            "automation-session:{}:{}",
            request_id.as_str(),
            request_digest.as_str()
        ));
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let conflicting_profile: Option<String> = transaction
            .query_row(
                "SELECT session_id FROM automation_sessions WHERE account_identity=?1 \
                 AND state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION') AND risk_json!=?2 \
                 ORDER BY session_id LIMIT 1",
                params![account_identity, risk_json],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        if let Some(blocking) = conflicting_profile {
            return Err(LabError::Conflict(format!(
                "all active sessions on one automation account must share one frozen risk policy; active session {blocking} has a different one (stop it to start this one)"
            )));
        }

        let conflicting_market = transaction
            .query_row(
                "SELECT 1 FROM automation_sessions WHERE account_identity=?1 AND market=?2 \
                 AND state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION') LIMIT 1",
                params![account_identity, market.code()],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?
            .is_some();
        if conflicting_market {
            return Err(LabError::Conflict(format!(
                "automation account already has an active session for {}",
                market.code()
            )));
        }

        let active_count_raw: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM automation_sessions WHERE state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION')",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let active_count = u32::try_from(active_count_raw).map_err(|_| {
            LabError::DataCorrupt(
                "automation active session count is negative or out of u32 range".into(),
            )
        })?;
        if active_count >= MAX_AUTOMATION_SESSIONS {
            return Err(LabError::CapacityExceeded(format!(
                "automation session limit {MAX_AUTOMATION_SESSIONS} reached"
            )));
        }

        let live_approval_active =
            if mode == AutomationSessionMode::Live && live_execution_policy.is_enabled() {
                transaction
                .query_row(
                    "SELECT state='RUNNING' AND order_admission_blocked=0 AND emergency_latched=0 \
                         FROM trading_control_state WHERE singleton=1",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(sql_error)?
            } else {
                false
            };
        let live_denial_reason = if mode != AutomationSessionMode::Live {
            None
        } else if !live_execution_policy.is_enabled() {
            Some("LIVE_TRADING_DISABLED")
        } else if !live_approval_active {
            // Refused before any row: a denied start leaves no session that
            // could later run, and the request is finalized REJECTED by the
            // caller, so it is never replayed.
            return Err(
                backcraft_contracts::RefusalReasonCode::LiveGrantInactive.blocked(
                    "the trading-control grant is not active (stopped, order admission blocked or emergency latched); no session was created",
                ),
            );
        } else {
            None
        };
        if mode == AutomationSessionMode::Live {
            ensure_market_not_held_by_stopped_session(&transaction, account_identity, market)?;
        }
        let (state, outcome, reason) = if let Some(reason) = live_denial_reason {
            (
                AutomationSessionState::BlockedApproval,
                AutomationCommandOutcome::Denied,
                Some(reason.to_owned()),
            )
        } else {
            (
                AutomationSessionState::Running,
                AutomationCommandOutcome::Applied,
                None,
            )
        };
        let sequence = 1_u64;
        if mode == AutomationSessionMode::Live {
            ensure_live_account_identity_history(&transaction, account_identity)?;
        }
        transaction
            .execute(
                "INSERT INTO automation_sessions(
                    session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,
                    frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,
                    created_at_utc,updated_at_utc,recovery_reason
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13,?14)",
                params![
                    session_id.as_str(),
                    request_id.as_str(),
                    account_identity,
                    mode_name(mode),
                    state_name(state),
                    to_sql_u64(sequence)?,
                    policy_ref_json,
                    frozen_policy_json,
                    market.code(),
                    interval_name(decision_interval),
                    risk_json,
                    checkpoint_json,
                    now.to_rfc3339(),
                    reason,
                ],
            )
            .map_err(sql_error)?;
        if active_from.is_some() || active_until.is_some() {
            upsert_window(&transaction, &session_id, active_from, active_until)?;
        }
        if let Some(approval) = verified_approval.as_ref() {
            adoption_approval::bind_session_approval_in_tx(
                &transaction,
                &session_id,
                approval,
                "START",
                request_id,
                now,
            )?;
            adoption_approval::record_audit_event_in_tx(
                &transaction,
                adoption_approval::AuditEventInsert {
                    event_kind:
                        backcraft_contracts::AutomationAdoptionAuditKind::SessionApprovalBound,
                    account_identity: Some(account_identity),
                    mode: Some(mode),
                    session_id: Some(&session_id),
                    approval_id: Some(&approval.approval_id),
                    request_id: Some(request_id),
                    reason_code: "SESSION_APPROVAL_BOUND",
                    reason_detail: &format!(
                        "started session {} bound to approval {} (digest={})",
                        session_id, approval.approval_id, approval.approval_digest
                    ),
                    mismatches: &[],
                    observed_at_utc: now,
                },
            )?;
        }
        let event_kind = if state == AutomationSessionState::BlockedApproval {
            AutomationEventKind::RecoveryBlocked
        } else {
            AutomationEventKind::Started
        };
        insert_event(
            &transaction,
            &session_id,
            sequence,
            event_kind,
            now,
            serde_json::json!({"mode": mode, "reason": reason}),
        )?;
        let view = load_view_with_policy(&transaction, &session_id, now, live_execution_policy)?
            .ok_or_else(|| {
                LabError::DataCorrupt("new automation session cannot be read back".into())
            })?;
        let receipt = AutomationSessionReceipt {
            request_id: request_id.clone(),
            action,
            outcome,
            sequence,
            observed_at_utc: now,
            reason,
        };
        let response = AutomationSessionCommandResponse {
            session: view,
            receipt,
            order: None,
            baseline: None,
            stop_report: None,
            account_flow_acknowledgement: None,
        };
        insert_request(
            &transaction,
            request_id,
            &session_id,
            action,
            request_digest,
            &response,
            now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // The action, sequence, target and event are one compare-and-swap command committed with its receipt.
    pub(super) fn automation_transition(
        &mut self,
        request_id: &RequestId,
        action: AutomationAction,
        request_digest: &ContentHash,
        session_id: &backcraft_contracts::AutomationSessionId,
        expected_sequence: u64,
        target: AutomationSessionState,
        event_kind: AutomationEventKind,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let view = load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session: {session_id}"))
            })?;
        if view.sequence != expected_sequence {
            return Err(LabError::Conflict(format!(
                "automation session sequence conflict for {session_id}: expected {expected_sequence}, current {}",
                view.sequence
            )));
        }
        let allowed = match (action, view.state) {
            (
                AutomationAction::Pause,
                AutomationSessionState::Running | AutomationSessionState::NeedsReconciliation,
            )
            | (
                AutomationAction::Stop,
                AutomationSessionState::Running
                | AutomationSessionState::Paused
                | AutomationSessionState::NeedsReconciliation
                | AutomationSessionState::BlockedApproval
                | AutomationSessionState::Faulted,
            ) => true,
            (AutomationAction::Resume, AutomationSessionState::Paused) => {
                if view.unresolved_order_count != 0 || view.recovery_reason.is_some() {
                    return Err(LabError::Conflict(
                        "automation resume requires resolved orders and account reconciliation"
                            .into(),
                    ));
                }
                if view.mode == AutomationSessionMode::Live {
                    let risk = view.account_risk.as_ref().ok_or_else(|| {
                        LabError::BlockedEvidence(
                            "live resume requires an account risk projection".into(),
                        )
                    })?;
                    if !live_execution_policy.is_enabled()
                        || !risk.risk.live_grant_active
                        || risk.risk.emergency_latched
                        || risk.balance.freshness != AutomationFreshness::Fresh
                        || risk.feed.freshness != AutomationFreshness::Fresh
                        || risk.effective_loss.admission_blocked
                    {
                        return Err(LabError::BlockedEvidence(
                            "live resume requires the operator policy, active owner grant, fresh account/feed, and verified loss reference".into(),
                        ));
                    }
                }
                true
            }
            (AutomationAction::Pause, AutomationSessionState::Paused)
            | (AutomationAction::Resume, AutomationSessionState::Running)
            | (AutomationAction::Stop, AutomationSessionState::Stopped) => false,
            _ => {
                return Err(LabError::Conflict(format!(
                    "cannot apply {action:?} to automation session {session_id} in state {:?}",
                    view.state
                )));
            }
        };
        if !allowed {
            let receipt = AutomationSessionReceipt {
                request_id: request_id.clone(),
                action,
                outcome: AutomationCommandOutcome::NoOp,
                sequence: view.sequence,
                observed_at_utc: now,
                reason: None,
            };
            return commit_command(transaction, session_id, request_digest, view, receipt, None);
        }

        if action == AutomationAction::Resume
            && let Err(refusal) = adoption_approval::verify_bound_session_approval(
                &transaction,
                session_id,
                request_id,
                backcraft_contracts::AutomationAdoptionAuditKind::ResumeRefused,
                None,
                now,
            )
        {
            drop(transaction);
            adoption_approval::persist_refusal_audit(&mut self.connection, &refusal, now)?;
            return Err(refusal.error);
        }

        let next_sequence = view.sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation session sequence exhausted".into())
        })?;
        let updated = transaction
            .execute(
                "UPDATE automation_sessions SET state=?1,sequence=?2,updated_at_utc=?3 \
                 WHERE session_id=?4 AND sequence=?5",
                params![
                    state_name(target),
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    to_sql_u64(expected_sequence)?,
                ],
            )
            .map_err(sql_error)?;
        if updated != 1 {
            return Err(LabError::Conflict(
                "automation session changed during compare-and-swap".into(),
            ));
        }
        if matches!(
            target,
            AutomationSessionState::Paused | AutomationSessionState::Stopped
        ) {
            let reason = if target == AutomationSessionState::Paused {
                "SESSION_PAUSED_BEFORE_SEND"
            } else {
                "SESSION_STOPPED_BEFORE_SEND"
            };
            reject_reserved_orders_for_session(&transaction, session_id, reason, now)?;
        }
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            event_kind,
            now,
            serde_json::json!({"action": action}),
        )?;
        let view = load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
            .ok_or_else(|| {
                LabError::DataCorrupt("transitioned automation session cannot be read back".into())
            })?;
        let receipt = AutomationSessionReceipt {
            request_id: request_id.clone(),
            action,
            outcome: AutomationCommandOutcome::Applied,
            sequence: next_sequence,
            observed_at_utc: now,
            reason: None,
        };
        commit_command(transaction, session_id, request_digest, view, receipt, None)
    }

    /// Replace the active window of a non-terminal session under sequence CAS.
    /// The state is untouched: nothing starts, resumes or stops here.
    #[allow(clippy::too_many_arguments)] // One CAS command commits the window with its receipt.
    pub(super) fn automation_set_window(
        &mut self,
        request_id: &RequestId,
        request_digest: &ContentHash,
        session_id: &backcraft_contracts::AutomationSessionId,
        expected_sequence: u64,
        (active_from, active_until): (Option<UtcTimestamp>, Option<UtcTimestamp>),
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let action = AutomationAction::SetWindow;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let view = load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session: {session_id}"))
            })?;
        backcraft_contracts::validate_active_window(
            active_from,
            active_until,
            view.risk.hard_stop_loss_bps,
            now,
        )?;
        if view.sequence != expected_sequence {
            return Err(LabError::Conflict(format!(
                "automation session sequence conflict for {session_id}: expected {expected_sequence}, current {}",
                view.sequence
            )));
        }
        if view.state == AutomationSessionState::Stopped {
            return Err(LabError::Conflict(format!(
                "cannot set the window of stopped automation session {session_id}"
            )));
        }
        if let Err(refusal) = adoption_approval::verify_bound_session_approval(
            &transaction,
            session_id,
            request_id,
            backcraft_contracts::AutomationAdoptionAuditKind::SetWindowRefused,
            Some((active_from, active_until)),
            now,
        ) {
            drop(transaction);
            adoption_approval::persist_refusal_audit(&mut self.connection, &refusal, now)?;
            return Err(refusal.error);
        }
        let next_sequence = view.sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation session sequence exhausted".into())
        })?;
        let updated = transaction
            .execute(
                "UPDATE automation_sessions SET sequence=?1,updated_at_utc=?2 \
                 WHERE session_id=?3 AND sequence=?4",
                params![
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    to_sql_u64(expected_sequence)?,
                ],
            )
            .map_err(sql_error)?;
        if updated != 1 {
            return Err(LabError::Conflict(
                "automation session changed during compare-and-swap".into(),
            ));
        }
        upsert_window(&transaction, session_id, active_from, active_until)?;
        let view = load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
            .ok_or_else(|| {
                LabError::DataCorrupt("windowed automation session cannot be read back".into())
            })?;
        let receipt = AutomationSessionReceipt {
            request_id: request_id.clone(),
            action,
            outcome: AutomationCommandOutcome::Applied,
            sequence: next_sequence,
            observed_at_utc: now,
            reason: None,
        };
        commit_command(transaction, session_id, request_digest, view, receipt, None)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // Baseline validation, evidence classification, sequence CAS, and receipt commit atomically.
    pub(super) fn automation_record_baseline(
        &mut self,
        request_id: &RequestId,
        action: AutomationAction,
        request_digest: &ContentHash,
        session_id: &backcraft_contracts::AutomationSessionId,
        expected_sequence: u64,
        baseline: &AutomationAccountDayBaselineInput,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        baseline.validate()?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let view = load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session: {session_id}"))
            })?;
        if view.sequence != expected_sequence {
            return Err(LabError::Conflict(format!(
                "automation session sequence conflict for {session_id}: expected {expected_sequence}, current {}",
                view.sequence
            )));
        }
        if view.state == AutomationSessionState::Faulted {
            return Err(LabError::Conflict(format!(
                "cannot record baseline for faulted automation session {session_id}"
            )));
        }
        if baseline.account_identity != view.account_identity {
            return Err(LabError::Conflict(
                "baseline account_identity does not match the session's bound account".into(),
            ));
        }
        validate_account_identity(view.mode, &baseline.account_identity)?;
        if baseline.source == AutomationBaselineSource::DurableMockVenueSeed
            && view.mode != AutomationSessionMode::Mock
        {
            return Err(LabError::InvalidConfig(
                "DURABLE_MOCK_VENUE_SEED baseline source is only valid for MOCK sessions".into(),
            ));
        }
        if baseline.reference_time_utc > now {
            return Err(LabError::InvalidConfig(
                "baseline reference_time_utc is in the future".into(),
            ));
        }
        let current_day = now.0.format("%Y-%m-%d").to_string();
        if baseline.day_utc != current_day {
            return Err(LabError::Conflict(format!(
                "baseline day_utc {} does not match current UTC day {current_day}",
                baseline.day_utc
            )));
        }
        let day_start = parse_day_start_utc(&baseline.day_utc)?;
        if account_day_baseline_exists(&transaction, &view.account_identity, &baseline.day_utc)? {
            return Err(LabError::Conflict(format!(
                "account {} already has a recorded baseline for UTC day {}",
                view.account_identity, baseline.day_utc
            )));
        }
        if account_has_nonterminal_orders(&transaction, &view.account_identity)? {
            return Err(LabError::Conflict(
                "cannot record a daily starting baseline while the account has unresolved or open orders".into(),
            ));
        }
        if account_day_has_recorded_activity(
            &transaction,
            &view.account_identity,
            view.mode,
            day_start,
            now,
        )? {
            return Err(LabError::Conflict(
                "cannot record a daily starting baseline after same-day trade activity or with unresolved orders".into(),
            ));
        }

        let evaluated = evaluate_and_persist_baseline(
            &transaction,
            request_id,
            &view.account_identity,
            view.mode,
            baseline,
            day_start,
            now,
        )?;

        let next_sequence = view.sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation session sequence exhausted".into())
        })?;
        let updated = transaction
            .execute(
                "UPDATE automation_sessions SET sequence=?1,updated_at_utc=?2 \
                 WHERE session_id=?3 AND sequence=?4",
                params![
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    to_sql_u64(expected_sequence)?,
                ],
            )
            .map_err(sql_error)?;
        if updated != 1 {
            return Err(LabError::Conflict(
                "automation session changed during baseline compare-and-swap".into(),
            ));
        }
        let event_kind = if evaluated.sufficient_for_risk_admission {
            AutomationEventKind::BaselineRecorded
        } else {
            AutomationEventKind::BaselineBlocked
        };
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            event_kind,
            now,
            serde_json::json!({
                "baseline_id": evaluated.baseline_id,
                "day_utc": evaluated.day_utc,
                "source": evaluated.source,
                "verification_state": evaluated.verification_state,
                "sufficient_for_risk_admission": evaluated.sufficient_for_risk_admission,
                "baseline_digest": evaluated.baseline_digest,
                "block_reasons": evaluated.block_reasons,
            }),
        )?;
        let refreshed =
            load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
                .ok_or_else(|| {
                    LabError::DataCorrupt(
                        "automation session disappeared after baseline write".into(),
                    )
                })?;
        let reason = (!evaluated.block_reasons.is_empty()).then(|| {
            format!(
                "baseline recorded in blocked state: {}",
                evaluated.block_reasons.join("; ")
            )
        });
        let receipt = AutomationSessionReceipt {
            request_id: request_id.clone(),
            action,
            outcome: AutomationCommandOutcome::Applied,
            sequence: next_sequence,
            observed_at_utc: now,
            reason,
        };
        commit_command(
            transaction,
            session_id,
            request_digest,
            refreshed,
            receipt,
            Some(evaluated),
        )
    }

    /// Fence a session's new intents when its frozen cross-source coverage is incomplete.
    /// Existing orders and reservations remain available for ordinary reconciliation.
    /// # Errors
    /// Rejects a changed session sequence or persistence failure.
    pub fn automation_hold_source_gap(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        expected_sequence: u64,
        reason: &str,
        now: UtcTimestamp,
    ) -> Result<(), LabError> {
        let tx = self.connection.transaction().map_err(sql_error)?;
        let sequence: i64 = tx
            .query_row(
                "SELECT sequence FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        if from_sql_u64(sequence)? != expected_sequence {
            return Err(LabError::Conflict(
                "automation source-gap sequence changed".into(),
            ));
        }
        // Which sessions a source gap may fence is decided by the write itself.
        set_automation_recovery(&tx, session_id, reason, now)?;
        tx.commit().map_err(sql_error)
    }
}

/// Persist the request receipt beside the writes it describes, then commit them together.
fn commit_command(
    transaction: Transaction<'_>,
    session_id: &backcraft_contracts::AutomationSessionId,
    request_digest: &ContentHash,
    session: AutomationSessionView,
    receipt: AutomationSessionReceipt,
    baseline: Option<AutomationAccountDayBaselineView>,
) -> Result<AutomationSessionCommandResponse, LabError> {
    let response = AutomationSessionCommandResponse {
        session,
        receipt,
        order: None,
        baseline,
        stop_report: None,
        account_flow_acknowledgement: None,
    };
    insert_request(
        &transaction,
        &response.receipt.request_id,
        session_id,
        response.receipt.action,
        request_digest,
        &response,
        response.receipt.observed_at_utc,
    )?;
    transaction.commit().map_err(sql_error)?;
    Ok(response)
}

fn upsert_window(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    active_from: Option<UtcTimestamp>,
    active_until: Option<UtcTimestamp>,
) -> Result<(), LabError> {
    connection
        .execute(
            "INSERT INTO automation_session_windows(session_id,active_from_utc,active_until_utc) \
             VALUES (?1,?2,?3) ON CONFLICT(session_id) DO UPDATE SET \
             active_from_utc=excluded.active_from_utc,active_until_utc=excluded.active_until_utc",
            params![
                session_id.as_str(),
                active_from.map(UtcTimestamp::to_rfc3339),
                active_until.map(UtcTimestamp::to_rfc3339),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

/// A LIVE session does not start on a market where a STOPPED, FAULTED or
/// `BLOCKED_APPROVAL` LIVE session of the account still holds coins: their
/// fills share one account-market episode, so the new session's stop would
/// judge a blended cost basis while it may sell only its own coins, and the
/// held coins would still have no stop. A release (or a sale on Upbit that
/// is then released) clears it; a holder with nothing left never blocks.
fn ensure_market_not_held_by_stopped_session(
    transaction: &Transaction<'_>,
    account_identity: &str,
    market: &MarketId,
) -> Result<(), LabError> {
    let holders = transaction
        .prepare(
            "SELECT session_id FROM automation_sessions WHERE account_identity=?1 AND market=?2 \
             AND mode='LIVE' AND state IN ('STOPPED','FAULTED','BLOCKED_APPROVAL') \
             ORDER BY session_id",
        )
        .map_err(sql_error)?
        .query_map(params![account_identity, market.code()], |row| {
            row.get::<_, String>(0)
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    for holder in holders {
        let held = account_flow::session_releasable_quantity(
            transaction,
            account_identity,
            market,
            &holder,
        )?;
        if held > Decimal::ZERO {
            return Err(LabError::Conflict(format!(
                "LIVE_MARKET_HELD_BY_STOPPED_SESSION: session {holder} still holds {} {} on {}; release the stopped session's position record (desktop, 보유 기록 해제) or sell the coins on Upbit first",
                held.normalize(),
                market.base.code(),
                market.code()
            )));
        }
    }
    Ok(())
}

/// A LIVE session starts only with a hard stop and the entry orderbook guard,
/// so every entry it makes has a stop and enters on a fresh, tight book.
/// Owner-approved values for authoring a policy (never filled in silently):
/// book age 5 s, spread 30 bps, slippage 30 bps.
fn ensure_live_exit_guarantee(risk: &AutomationRiskPolicy) -> Result<(), LabError> {
    match missing_exit_guarantee(risk) {
        None => Ok(()),
        Some(detail) => Err(LabError::InvalidConfig(format!(
            "LIVE_EXIT_GUARANTEE_MISSING: a LIVE session {detail}"
        ))),
    }
}
