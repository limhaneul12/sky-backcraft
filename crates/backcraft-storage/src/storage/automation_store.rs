//! Durable strategy-automation lifecycle, risk reservations, and venue ledger.

use super::{Store, json_error, sql_error};
use backcraft_contracts::{
    AssetQuantity, AutomationAccountDayBaselineInput, AutomationAccountDayBaselineStatus,
    AutomationAction, AutomationActivationValuationState, AutomationBaselineSource,
    AutomationCommandOutcome, AutomationEffectiveLossProjection, AutomationEvent,
    AutomationEventKind, AutomationEventPage, AutomationFreshness, AutomationIntentId,
    AutomationLedgerPage, AutomationOrderIdentifier, AutomationOrderKind, AutomationOrderRequest,
    AutomationOrderView, AutomationRiskPolicy, AutomationSessionCommandResponse,
    AutomationSessionMode, AutomationSessionPage, AutomationSessionQuery, AutomationSessionReceipt,
    AutomationSessionRequestReadback, AutomationSessionState, AutomationSessionView,
    AutomationSessionWrite, CandleObservation, ContentHash, FrozenPolicyRevision, LabError,
    MarketId, ObservationId, PolicyRevisionRef, QuoteAmount, RequestId, UtcTimestamp,
    observation_digest, page_cursor, parse_day_start_utc, validate_frozen_policy,
};
#[cfg(test)]
use backcraft_contracts::{
    AutomationActivationReferenceSource, AutomationBaselineVerificationState,
    AutomationLossReferenceBasis, AutomationOrderState,
};
use backcraft_engine::automation::{
    AutomationDueSessionCursor, AutomationDueSessionPage, AutomationOrderAdmission,
    AutomationOrderDispatch, AutomationPendingIntent, AutomationPendingLifecycleRequest,
    AutomationPendingOrder, AutomationRuntimeRecord, VerifiedMarketRules,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
#[cfg(test)]
use backcraft_upbit::upbit::client::UpbitOrderDetail;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use rust_decimal::Decimal;

mod account_flow;
mod account_position;
mod account_risk;
mod account_snapshot;
pub(crate) mod adoption_approval;
mod balance_ledger;
pub(crate) mod capital_allocation;
#[cfg(test)]
mod capital_allocation_tests;
mod codec;
mod day_baseline;
mod debrief_equity;
mod debrief_receipts;
mod live_activation;
mod mock_venue;
mod order_cancel;
mod order_view;
mod protection;
mod protective_exit;
mod reconciliation;
mod session_position;

use account_position::{
    account_market_episode, account_market_strategy_quantity,
    releases_after_fills_recorded_before_them,
};
use account_risk::{
    AccountRiskProjectionInput, latest_mark_price, load_account_risk_projection, local_reservations,
};
#[cfg(test)]
use account_risk::{
    CurrentAccountRiskBalance, daily_loss_used, daily_notional_used, sum_decimal_strings,
};
pub use account_snapshot::{AccountReadOutcome, AccountReadRequest};
use account_snapshot::{
    AccountSnapshotRead, AccountSnapshotSettlement, insert_account_snapshot,
    settle_account_snapshot,
};
use balance_ledger::{
    AccountLedgerComparison, HistoricalLedgerRead, compare_account_balance_ledger,
    validate_account_balance_ledger, validate_account_balance_ledger_at,
};
use codec::{
    action_name, event_name, from_sql_u64, interval_name, mode_name, order_state_name,
    parse_decimal, parse_event_kind, parse_interval, parse_mode, parse_order_state,
    parse_request_state, parse_side, parse_state, side_name, state_name, to_sql_u64,
};
use day_baseline::{
    AutomaticMockDayBaseline, account_day_baseline_exists, account_day_baseline_if_trustworthy,
    account_day_exists, account_day_has_recorded_activity, account_has_any_day_baseline,
    account_has_nonterminal_orders, evaluate_and_persist_baseline,
    insert_automatic_mock_day_baseline, load_account_day_baseline_view,
    load_legacy_mock_baseline_view,
};
#[cfg(test)]
use live_activation::StoredLiveActivationValuation;
use live_activation::{
    StoredLiveActivationReference, activation_reference_exists, capture_live_activation_reference,
    complete_pending_live_activation_valuation, load_live_activation_reference,
    value_live_activation_balances,
};
use mock_venue::{
    load_mock_venue_balances, mock_account_snapshot_matches, mock_venue_has_any_trade,
    mock_wallet_matches_genesis,
};
#[cfg(test)]
use mock_venue::{read_mock_account, write_mock_account};
pub(super) use order_view::{load_fills, load_orders};
use order_view::{load_order_view, load_session_orders};
use protective_exit::AdmissionClass;
pub use protective_exit::{AutomationProtectiveExitFacts, PROTECTIVE_EXIT_MARKER};

const MAX_AUTOMATION_SESSIONS: u32 = 20;
const MAX_AUTOMATION_PAGE: u32 = 100;

pub(crate) type AutomationSessionStopFacts =
    (Vec<AutomationOrderView>, Option<Decimal>, Option<Decimal>);

struct AutomationAdmissionSessionRow {
    account_identity: String,
    mode: String,
    state: String,
    market: String,
    risk_json: String,
    last_finalized_candle_at: Option<String>,
}

struct AutomationAdmissionContext {
    class: AdmissionClass,
    account_identity: String,
    mode: AutomationSessionMode,
    state: AutomationSessionState,
    market: MarketId,
    risk: AutomationRiskPolicy,
    last_finalized_candle_at: Option<UtcTimestamp>,
}

struct AutomationAdmissionTerms {
    request_digest: ContentHash,
    side: backcraft_contracts::AutomationSide,
    expected_asset_currency: String,
}

struct AutomationAccountReservationFacts {
    reserved_bid_exposure: Decimal,
    /// See `exit_risk`: the only orders exempt from loss, notional and
    /// exposure caps.
    risk_reducing: bool,
}

impl Store {
    /// Persist a valid command identity before policy resolution or any external effect.
    /// A missing readback later is explicitly `NOT_RECORDED`, never permission to retry.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_begin_request(
        &mut self,
        write: &AutomationSessionWrite,
        account_identity: Option<&str>,
        now: UtcTimestamp,
    ) -> Result<AutomationSessionRequestReadback, LabError> {
        let (request_id, action) = request_action(write);
        let identity = if matches!(write, AutomationSessionWrite::Start { .. }) {
            let mode = match write {
                AutomationSessionWrite::Start { mode, .. } => *mode,
                _ => return Err(LabError::Internal("start mode disappeared".into())),
            };
            let identity = account_identity.ok_or_else(|| {
                LabError::InvalidConfig(
                    "automation start requires a backend-owned account scope".into(),
                )
            })?;
            validate_account_identity(mode, identity)?;
            Some(identity)
        } else {
            None
        };
        let digest = request_digest(write, identity)?;
        if let Some((existing_digest, existing_identity)) = self
            .connection
            .query_row(
                "SELECT payload_digest,account_identity FROM automation_session_requests WHERE request_id=?1",
                [request_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(sql_error)?
        {
            if existing_digest != digest.as_str()
                || identity.is_some_and(|expected| existing_identity.as_deref() != Some(expected))
            {
                return Err(LabError::Conflict(format!(
                    "automation request_id {} was reused with a different payload or account",
                    request_id.as_str()
                )));
            }
            return self.automation_readback_request(request_id);
        }

        let (session_id, known_account) = lifecycle_session_and_account(&self.connection, write)?;
        let account_identity = identity.or(known_account.as_deref());
        let request_json = serde_json::to_string(write).map_err(json_error)?;
        self.connection
            .execute(
                "INSERT INTO automation_session_requests(\
                     request_id,session_id,account_identity,action,payload_digest,request_json,state,created_at_utc\
                 ) VALUES (?1,?2,?3,?4,?5,?6,'PENDING',?7)",
                params![
                    request_id.as_str(),
                    session_id
                        .as_ref()
                        .map(backcraft_contracts::AutomationSessionId::as_str),
                    account_identity,
                    action_name(action),
                    digest.as_str(),
                    request_json,
                    now.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        Ok(AutomationSessionRequestReadback {
            request_id: request_id.clone(),
            state: backcraft_contracts::AutomationRequestReadbackState::Pending,
            response: None,
            reason: Some("command identity is durably admitted".into()),
        })
    }

    /// As [`Self::automation_reject_request`], deriving the digest the request
    /// was admitted with: a start's digest also binds its account.
    ///
    /// # Errors
    /// As [`Self::automation_reject_request`].
    pub fn automation_reject_lifecycle_request(
        &mut self,
        write: &AutomationSessionWrite,
        account_identity: Option<&str>,
        reason: &str,
    ) -> Result<(), LabError> {
        let (request_id, _) = request_action(write);
        let digest = request_digest(write, account_identity)?;
        self.automation_reject_request(request_id, &digest, reason)
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_reject_request(
        &mut self,
        request_id: &RequestId,
        digest: &ContentHash,
        reason: &str,
    ) -> Result<(), LabError> {
        if reason.is_empty() || reason.len() > 2_048 {
            return Err(LabError::InvalidConfig(
                "automation rejection reason exceeds bounds".into(),
            ));
        }
        let changed = self
            .connection
            .execute(
                "UPDATE automation_session_requests SET state='REJECTED',reason=?1 \
                 WHERE request_id=?2 AND payload_digest=?3 AND state='PENDING'",
                params![reason, request_id.as_str(), digest.as_str()],
            )
            .map_err(sql_error)?;
        if changed == 0 {
            let readback = self.automation_readback_request(request_id)?;
            if readback.state == backcraft_contracts::AutomationRequestReadbackState::Rejected {
                return Ok(());
            }
            return Err(LabError::OutcomeUnknown(
                "automation request rejection was not durably confirmed".into(),
            ));
        }
        Ok(())
    }

    /// Apply a durable automation lifecycle request with payload idempotency and sequence CAS.
    ///
    /// For `Start`, the immutable revision is resolved before this call and must match the
    /// request reference exactly. This compatibility entry point uses the safe default
    /// execution policy; the process owner supplies its immutable policy explicitly.
    ///
    /// # Errors
    /// Rejects invalid limits, policy identity mismatch, stale sequence, or conflicting
    /// reuse of a request id.
    #[allow(clippy::needless_pass_by_value)]
    // The owner command receives the selected account scope by value, then borrows it only while applying this request.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_write(
        &mut self,
        write: &AutomationSessionWrite,
        frozen_policy: Option<FrozenPolicyRevision>,
        account_identity: Option<String>,
        now: UtcTimestamp,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        self.automation_write_with_policy(
            write,
            frozen_policy,
            account_identity,
            now,
            LiveExecutionPolicy::Disabled,
        )
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::needless_pass_by_value)] // The owner command transfers the selected account scope and immutable policy into this synchronous transaction.
    pub fn automation_write_with_policy(
        &mut self,
        write: &AutomationSessionWrite,
        frozen_policy: Option<FrozenPolicyRevision>,
        account_identity: Option<String>,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let (request_id, _) = request_action(write);
        let account_scope = if matches!(write, AutomationSessionWrite::Start { .. }) {
            account_identity.as_deref()
        } else {
            None
        };
        let initial = self.automation_begin_request(write, account_scope, now)?;
        match initial.state {
            backcraft_contracts::AutomationRequestReadbackState::Applied => {
                let mut response = initial.response.ok_or_else(|| {
                    LabError::DataCorrupt("applied automation request omitted its response".into())
                })?;
                response.receipt.outcome = AutomationCommandOutcome::Replayed;
                return Ok(response);
            }
            backcraft_contracts::AutomationRequestReadbackState::Rejected => {
                return Err(LabError::Conflict(initial.reason.unwrap_or_else(|| {
                    "automation command was previously rejected".into()
                })));
            }
            backcraft_contracts::AutomationRequestReadbackState::Pending
            | backcraft_contracts::AutomationRequestReadbackState::NotRecorded => {}
        }
        let request_digest = request_digest(write, account_scope)?;
        let result = self.automation_apply_write(
            write,
            frozen_policy,
            account_identity.as_deref(),
            &request_digest,
            now,
            live_execution_policy,
        );
        if let Err(error) = &result
            && is_terminal_automation_rejection(error)
        {
            self.automation_reject_request(request_id, &request_digest, &error.to_string())?;
        }
        result
    }

    #[allow(clippy::too_many_lines)] // One exhaustive dispatch over every lifecycle command.
    fn automation_apply_write(
        &mut self,
        write: &AutomationSessionWrite,
        frozen_policy: Option<FrozenPolicyRevision>,
        account_identity: Option<&str>,
        request_digest: &ContentHash,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let (_, action) = request_action(write);
        match write {
            AutomationSessionWrite::Start {
                request_id,
                policy_ref,
                market,
                decision_interval,
                mode,
                risk,
                active_from,
                active_until,
                approval_id,
            } => self.automation_start(
                request_id,
                action,
                request_digest,
                policy_ref,
                market,
                *decision_interval,
                *mode,
                risk,
                (*active_from, *active_until),
                approval_id.as_ref(),
                frozen_policy,
                account_identity,
                now,
                live_execution_policy,
            ),
            AutomationSessionWrite::Pause {
                request_id,
                session_id,
                expected_sequence,
            } => self.automation_transition(
                request_id,
                action,
                request_digest,
                session_id,
                *expected_sequence,
                AutomationSessionState::Paused,
                AutomationEventKind::Paused,
                now,
                live_execution_policy,
            ),
            AutomationSessionWrite::Resume {
                request_id,
                session_id,
                expected_sequence,
            } => self.automation_transition(
                request_id,
                action,
                request_digest,
                session_id,
                *expected_sequence,
                AutomationSessionState::Running,
                AutomationEventKind::Resumed,
                now,
                live_execution_policy,
            ),
            AutomationSessionWrite::Stop {
                request_id,
                session_id,
                expected_sequence,
            } => self.automation_transition(
                request_id,
                action,
                request_digest,
                session_id,
                *expected_sequence,
                AutomationSessionState::Stopped,
                AutomationEventKind::Stopped,
                now,
                live_execution_policy,
            ),
            AutomationSessionWrite::RecordBaseline {
                request_id,
                session_id,
                expected_sequence,
                baseline,
            } => self.automation_record_baseline(
                request_id,
                action,
                request_digest,
                session_id,
                *expected_sequence,
                baseline,
                now,
                live_execution_policy,
            ),
            AutomationSessionWrite::SetWindow {
                request_id,
                session_id,
                expected_sequence,
                active_from,
                active_until,
            } => self.automation_set_window(
                request_id,
                request_digest,
                session_id,
                *expected_sequence,
                (*active_from, *active_until),
                now,
                live_execution_policy,
            ),
            AutomationSessionWrite::CancelOrder { .. } => Err(LabError::Internal(
                "automation cancel_order must use the durable effect workflow".into(),
            )),
            AutomationSessionWrite::AcknowledgeAccountFlow { .. } => Err(LabError::Internal(
                "account-flow acknowledgement requires a fresh account read".into(),
            )),
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // One lifecycle transaction validates frozen identity, claims capacity, and writes the start receipt/event atomically.
    fn automation_start(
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
            return Err(LabError::BlockedEvidence(
                "LIVE_GRANT_INACTIVE: the trading-control grant is not active (stopped, order admission blocked or emergency latched); no session was created".into(),
            ));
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
    fn automation_transition(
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
                session_id,
                action,
                request_digest,
                &response,
                now,
            )?;
            transaction.commit().map_err(sql_error)?;
            return Ok(response);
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
            session_id,
            action,
            request_digest,
            &response,
            now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    /// Replace the active window of a non-terminal session under sequence CAS.
    /// The state is untouched: nothing starts, resumes or stops here.
    #[allow(clippy::too_many_arguments)] // One CAS command commits the window with its receipt.
    fn automation_set_window(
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
        let response = AutomationSessionCommandResponse {
            session: view,
            receipt: AutomationSessionReceipt {
                request_id: request_id.clone(),
                action,
                outcome: AutomationCommandOutcome::Applied,
                sequence: next_sequence,
                observed_at_utc: now,
                reason: None,
            },
            order: None,
            baseline: None,
            stop_report: None,
            account_flow_acknowledgement: None,
        };
        insert_request(
            &transaction,
            request_id,
            session_id,
            action,
            request_digest,
            &response,
            now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // Baseline validation, evidence classification, sequence CAS, and receipt commit atomically.
    fn automation_record_baseline(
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
        let response = AutomationSessionCommandResponse {
            session: refreshed,
            receipt,
            order: None,
            baseline: Some(evaluated),
            stop_report: None,
            account_flow_acknowledgement: None,
        };
        insert_request(
            &transaction,
            request_id,
            session_id,
            action,
            request_digest,
            &response,
            now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[cfg(test)]
    pub(crate) fn automation_baseline_status(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        day_utc: Option<&str>,
        now: UtcTimestamp,
    ) -> Result<AutomationAccountDayBaselineStatus, LabError> {
        self.automation_baseline_status_with_policy(
            session_id,
            day_utc,
            now,
            LiveExecutionPolicy::Disabled,
        )
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_baseline_status_with_policy(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        day_utc: Option<&str>,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationAccountDayBaselineStatus, LabError> {
        let view =
            self.automation_get_session_with_policy(session_id, now, live_execution_policy)?;
        let current_day = now.0.format("%Y-%m-%d").to_string();
        let target_day = match day_utc {
            Some(day) => {
                parse_day_start_utc(day)?;
                day.to_owned()
            }
            None => current_day.clone(),
        };
        let baseline =
            load_account_day_baseline_view(&self.connection, &view.account_identity, &target_day)?;
        let legacy_mock_baseline = if baseline.is_none() {
            if target_day == current_day {
                view.account_risk
                    .as_ref()
                    .and_then(|risk| risk.legacy_mock_baseline.clone())
            } else {
                load_legacy_mock_baseline_view(
                    &self.connection,
                    &view.account_identity,
                    view.mode,
                    &target_day,
                    now,
                )?
            }
        } else {
            None
        };
        let mut block_reasons = Vec::new();
        if target_day == current_day
            && let Some(risk) = &view.account_risk
        {
            block_reasons.extend(risk.admission_block_reasons.clone());
        }
        match &baseline {
            None => {
                if legacy_mock_baseline.is_none()
                    && !block_reasons
                        .iter()
                        .any(|r| r == "DAILY_START_BASELINE_MISSING")
                {
                    block_reasons.push("DAILY_START_BASELINE_MISSING".into());
                }
            }
            Some(record)
                if view.mode == AutomationSessionMode::Live
                    && record.sufficient_for_risk_admission =>
            {
                if !block_reasons
                    .iter()
                    .any(|r| r == "DAILY_START_BASELINE_BLOCKED")
                {
                    block_reasons.push("DAILY_START_BASELINE_BLOCKED".into());
                }
                let reason = "BASELINE:LIVE_PROVIDER_AS_OF_UNAVAILABLE";
                if !block_reasons.iter().any(|r| r == reason) {
                    block_reasons.push(reason.into());
                }
            }
            Some(record) if !record.sufficient_for_risk_admission => {
                if !block_reasons
                    .iter()
                    .any(|r| r == "DAILY_START_BASELINE_BLOCKED")
                {
                    block_reasons.push("DAILY_START_BASELINE_BLOCKED".into());
                }
                for reason in &record.block_reasons {
                    let prefixed = format!("BASELINE:{reason}");
                    if !block_reasons.contains(&prefixed) {
                        block_reasons.push(prefixed);
                    }
                }
            }
            Some(_) => {}
        }
        let has_risk_baseline = baseline
            .as_ref()
            .is_some_and(|record| record.sufficient_for_risk_admission)
            || legacy_mock_baseline.is_some();
        let admission_blocked = !block_reasons.is_empty() || !has_risk_baseline;
        Ok(AutomationAccountDayBaselineStatus {
            session_id: view.session_id,
            account_identity: view.account_identity,
            mode: view.mode,
            day_utc: target_day,
            admission_blocked,
            block_reasons,
            baseline,
            legacy_mock_baseline,
        })
    }

    /// Read the exact persisted response for a lifecycle request after an unknown reply.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_readback_request(
        &self,
        request_id: &RequestId,
    ) -> Result<AutomationSessionRequestReadback, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT state,response_json,reason FROM automation_session_requests WHERE request_id=?1",
                [request_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,Option<String>>(2)?)),
            )
            .optional()
            .map_err(sql_error)?;
        let Some((state, response_json, reason)) = row else {
            return Ok(AutomationSessionRequestReadback {
                request_id: request_id.clone(),
                state: backcraft_contracts::AutomationRequestReadbackState::NotRecorded,
                response: None,
                reason: Some("request is not durably recorded; outcome is unconfirmed".into()),
            });
        };
        let state = parse_request_state(&state)?;
        let response = response_json
            .map(|json| serde_json::from_str(&json).map_err(json_error))
            .transpose()?;
        Ok(AutomationSessionRequestReadback {
            request_id: request_id.clone(),
            state,
            response,
            reason,
        })
    }

    /// Recover bounded, locally applied lifecycle commands by their exact stored
    /// payload. Cancellation requests are deliberately excluded from this replay path,
    /// and so are account-flow acknowledgements: an operator-confirmed amount is never
    /// applied later on its own. A PENDING acknowledgement stays retryable by its
    /// request id and re-reads the account when retried.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_pending_lifecycle_requests(
        &self,
        limit: u32,
    ) -> Result<Vec<AutomationPendingLifecycleRequest>, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(
                "invalid pending automation lifecycle request limit".into(),
            ));
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT request_json,account_identity FROM automation_session_requests \
                 WHERE state='PENDING' AND action NOT IN ('CANCEL_ORDER','ACKNOWLEDGE_ACCOUNT_FLOW') \
                 ORDER BY created_at_utc,request_id LIMIT ?1",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([i64::from(limit)], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (write_json, account_identity) = row.map_err(sql_error)?;
            let write: AutomationSessionWrite =
                serde_json::from_str(&write_json).map_err(json_error)?;
            if matches!(
                write,
                AutomationSessionWrite::CancelOrder { .. }
                    | AutomationSessionWrite::AcknowledgeAccountFlow { .. }
            ) {
                return Err(LabError::DataCorrupt(
                    "cancel or account-flow acknowledgement appeared in local lifecycle request recovery"
                        .into(),
                ));
            }
            Ok(AutomationPendingLifecycleRequest {
                write,
                account_identity,
            })
        })
        .collect()
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_get_session(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationSessionView, LabError> {
        self.automation_get_session_with_policy(session_id, now, LiveExecutionPolicy::Disabled)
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

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_session_mode(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
    ) -> Result<Option<AutomationSessionMode>, LabError> {
        let mode: Option<String> = self
            .connection
            .query_row(
                "SELECT mode FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        mode.as_deref().map(parse_mode).transpose()
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_get_session_with_policy(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionView, LabError> {
        load_view_with_policy(&self.connection, session_id, now, live_execution_policy)?.ok_or_else(
            || LabError::InvalidConfig(format!("unknown automation session: {session_id}")),
        )
    }

    /// LIVE sessions only, at most `limit` of them, with the flag true when
    /// more LIVE sessions exist. Sessions that are not terminal come first
    /// (see [`is_terminal_session_state`]), then newest first, so newer
    /// stopped sessions never push a running one past the bound. The ids are
    /// selected by `automation_sessions.mode` and the views built in one read
    /// transaction, so the roster is one snapshot and no MOCK session costs a
    /// view build.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_live_session_views(
        &self,
        limit: usize,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<(Vec<AutomationSessionView>, bool), LabError> {
        let fetch = i64::try_from(limit)
            .ok()
            .and_then(|limit| limit.checked_add(1))
            .ok_or_else(|| LabError::ResourceLimit("live session bound overflow".into()))?;
        let snapshot = self.connection.unchecked_transaction().map_err(sql_error)?;
        let mut ids = {
            let mut statement = snapshot
                .prepare(
                    "SELECT session_id FROM automation_sessions WHERE mode='LIVE' \
                     ORDER BY state IN (SELECT value FROM json_each(?2)), \
                     created_at_utc DESC, session_id ASC LIMIT ?1",
                )
                .map_err(sql_error)?;
            statement
                .query_map(params![fetch, terminal_state_names_json()?], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?
        };
        let truncated = ids.len() > limit;
        ids.truncate(limit);
        let views = ids
            .into_iter()
            .map(|id| {
                let id = backcraft_contracts::AutomationSessionId::new(id)?;
                load_view_with_policy(&snapshot, &id, now, live_execution_policy)?.ok_or_else(
                    || LabError::DataCorrupt(format!("automation session {id} vanished")),
                )
            })
            .collect::<Result<Vec<_>, LabError>>()?;
        snapshot.commit().map_err(sql_error)?;
        Ok((views, truncated))
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_list_sessions_with_policy(
        &self,
        offset: u32,
        limit: u32,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionPage, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(format!(
                "automation session page limit must be 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let total_i64: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM automation_sessions", [], |row| {
                row.get(0)
            })
            .map_err(sql_error)?;
        let total_count = u64::try_from(total_i64)
            .map_err(|_| LabError::DataCorrupt("negative automation session count".into()))?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT session_id FROM automation_sessions \
                 ORDER BY created_at_utc DESC, session_id ASC LIMIT ?1 OFFSET ?2",
            )
            .map_err(sql_error)?;
        let ids = statement
            .query_map(params![i64::from(limit) + 1, i64::from(offset)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        drop(statement);
        let has_more = ids.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        let mut ids = ids;
        if has_more {
            ids.truncate(usize::try_from(limit).map_err(|_| {
                LabError::ResourceLimit("automation page limit exceeds usize".into())
            })?);
        }
        let items = ids
            .into_iter()
            .map(|id| {
                let id = backcraft_contracts::AutomationSessionId::new(id)?;
                self.automation_get_session_with_policy(&id, now, live_execution_policy)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let returned_count = u64::try_from(items.len())
            .map_err(|_| LabError::ResourceLimit("automation page count overflow".into()))?;
        let next_offset =
            if has_more {
                Some(offset.checked_add(limit).ok_or_else(|| {
                    LabError::ResourceLimit("automation page offset overflow".into())
                })?)
            } else {
                None
            };
        Ok(AutomationSessionPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }

    pub(crate) fn automation_events(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        after_sequence: Option<u64>,
        limit: u32,
        tail: bool,
    ) -> Result<AutomationEventPage, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(format!(
                "automation event page limit must be 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        if !session_exists(&self.connection, session_id)? {
            return Err(LabError::InvalidConfig(format!(
                "unknown automation session: {session_id}"
            )));
        }
        let after = to_sql_u64(after_sequence.unwrap_or(0))?;
        let mut statement = self
            .connection
            .prepare(if tail {
                // The last `limit` events, still oldest first; never a further page.
                "SELECT sequence,kind,at_utc,detail_json FROM (SELECT * FROM \
                 automation_session_events WHERE session_id=?1 AND sequence>?2 \
                 ORDER BY sequence DESC LIMIT ?3) ORDER BY sequence ASC"
            } else {
                "SELECT sequence,kind,at_utc,detail_json FROM automation_session_events \
                 WHERE session_id=?1 AND sequence>?2 ORDER BY sequence ASC LIMIT ?3"
            })
            .map_err(sql_error)?;
        let fetch = i64::from(limit) + i64::from(!tail);
        let rows = statement
            .query_map(params![session_id.as_str(), after, fetch], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(sql_error)?;
        let rows = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
        drop(statement);
        let has_more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        let mut events = rows
            .into_iter()
            .take(usize::try_from(limit).map_err(|_| {
                LabError::ResourceLimit("automation event limit exceeds usize".into())
            })?)
            .map(|(sequence, kind, at, detail)| {
                Ok(AutomationEvent {
                    session_id: session_id.clone(),
                    sequence: from_sql_u64(sequence)?,
                    kind: parse_event_kind(&kind)?,
                    at_utc: UtcTimestamp::parse_rfc3339(&at)?,
                    detail: serde_json::from_str(&detail).map_err(json_error)?,
                })
            })
            .collect::<Result<Vec<_>, LabError>>()?;
        let next_sequence = if has_more {
            events.last().map(|event| event.sequence)
        } else {
            None
        };
        Ok(AutomationEventPage {
            returned_count: u64::try_from(events.len())
                .map_err(|_| LabError::ResourceLimit("automation event count overflow".into()))?,
            total_count: None,
            items: std::mem::take(&mut events),
            next_cursor: next_sequence,
            next_sequence,
        })
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_runtime_record(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationRuntimeRecord, LabError> {
        self.automation_runtime_record_with_policy(session_id, now, LiveExecutionPolicy::Disabled)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_runtime_record_with_policy(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationRuntimeRecord, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT account_identity,frozen_policy_json,checkpoint_json \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session: {session_id}"))
            })?;
        let frozen_policy: FrozenPolicyRevision =
            serde_json::from_str(&row.1).map_err(json_error)?;
        validate_frozen_policy(&frozen_policy)?;
        Ok(AutomationRuntimeRecord {
            view: self.automation_get_session_with_policy(
                session_id,
                now,
                live_execution_policy,
            )?,
            frozen_policy,
            account_identity: row.0,
            checkpoint_json: row.2,
        })
    }

    /// Return sessions requiring processing or venue reconciliation in stable order.
    #[cfg(test)]
    pub(crate) fn automation_due_sessions(
        &self,
        now: UtcTimestamp,
        limit: u32,
        after: Option<&AutomationDueSessionCursor>,
    ) -> Result<AutomationDueSessionPage, LabError> {
        self.automation_due_sessions_with_policy(now, limit, after, LiveExecutionPolicy::Disabled)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_due_sessions_with_policy(
        &self,
        now: UtcTimestamp,
        limit: u32,
        after: Option<&AutomationDueSessionCursor>,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationDueSessionPage, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(
                "invalid automation due-session limit".into(),
            ));
        }
        // A PAUSED session (also one paused under the account-flow fence) is
        // due for its hard stop only: it records no other trade decision.
        let due_predicate = "s.state IN ('RUNNING','NEEDS_RECONCILIATION') \
            OR (s.state='PAUSED' AND (s.recovery_reason IS NULL \
                OR s.recovery_reason='LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION')) \
            OR (s.state IN ('PAUSED','STOPPED') AND s.recovery_reason IN ( \
                'ORDER_READBACK_REQUIRED','PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK')) \
            OR EXISTS (SELECT 1 FROM automation_orders o WHERE o.session_id=s.session_id \
                       AND o.state NOT IN ('FILLED','CANCELLED','REJECTED'))";
        let count_sql = format!("SELECT COUNT(*) FROM automation_sessions s WHERE {due_predicate}");
        let total_count = self
            .connection
            .query_row(&count_sql, [], |row| row.get::<_, i64>(0))
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_count)?;
        let (query, params) = if let Some(cursor) = after {
            (
                format!(
                    "SELECT s.session_id FROM automation_sessions s WHERE ({due_predicate}) \
                     AND (s.updated_at_utc>?1 OR (s.updated_at_utc=?1 AND s.session_id>?2)) \
                     ORDER BY s.updated_at_utc ASC,s.session_id ASC LIMIT ?3"
                ),
                Some((
                    cursor.updated_at_utc.to_rfc3339(),
                    cursor.session_id.as_str().to_owned(),
                )),
            )
        } else {
            (
                format!(
                    "SELECT s.session_id FROM automation_sessions s WHERE ({due_predicate}) \
                     ORDER BY s.updated_at_utc ASC,s.session_id ASC LIMIT ?1"
                ),
                None,
            )
        };
        let mut statement = self.connection.prepare(&query).map_err(sql_error)?;
        let ids = match params {
            Some((timestamp, session_id)) => statement
                .query_map(params![timestamp, session_id, i64::from(limit)], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?,
            None => statement
                .query_map([i64::from(limit)], |row| row.get::<_, String>(0))
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?,
        };
        drop(statement);
        let sessions = ids
            .into_iter()
            .map(|raw| {
                let id = backcraft_contracts::AutomationSessionId::new(raw)?;
                self.automation_runtime_record_with_policy(&id, now, live_execution_policy)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let next_cursor = sessions.last().map(|record| AutomationDueSessionCursor {
            updated_at_utc: record.view.updated_at_utc,
            session_id: record.view.session_id.clone(),
        });
        Ok(AutomationDueSessionPage {
            sessions,
            total_count,
            next_cursor,
        })
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_ledger(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        after_sequence: Option<u64>,
        limit: u32,
    ) -> Result<AutomationLedgerPage, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(format!(
                "automation ledger page limit must be 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        if !session_exists(&self.connection, session_id)? {
            return Err(LabError::InvalidConfig(format!(
                "unknown automation session: {session_id}"
            )));
        }
        let offset = i64::try_from(after_sequence.unwrap_or(0))
            .map_err(|_| LabError::InvalidConfig("automation ledger offset is too large".into()))?;
        let orders = load_orders(&self.connection, session_id, limit, offset)?;
        let fills = load_fills(&self.connection, session_id, limit, offset)?;
        let next_sequence = if orders.len() == usize::try_from(limit).unwrap_or(usize::MAX)
            || fills.len() == usize::try_from(limit).unwrap_or(usize::MAX)
        {
            Some(after_sequence.unwrap_or(0).saturating_add(u64::from(limit)))
        } else {
            None
        };
        Ok(AutomationLedgerPage {
            orders,
            fills,
            next_cursor: next_sequence,
            next_sequence,
        })
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_query(
        &mut self,
        query: AutomationSessionQuery,
        now: UtcTimestamp,
    ) -> Result<serde_json::Value, LabError> {
        self.automation_query_with_policy(query, now, LiveExecutionPolicy::Disabled)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[allow(clippy::too_many_lines)] // One exhaustive dispatch over every AutomationSessionQuery action.
    pub fn automation_query_with_policy(
        &mut self,
        query: AutomationSessionQuery,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<serde_json::Value, LabError> {
        let value = match query {
            AutomationSessionQuery::List {
                cursor,
                offset,
                limit,
            } => serde_json::to_value(self.automation_list_sessions_with_policy(
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
                now,
                live_execution_policy,
            )?)?,
            AutomationSessionQuery::Get { session_id } => serde_json::to_value(
                self.automation_get_session_with_policy(&session_id, now, live_execution_policy)?,
            )?,
            AutomationSessionQuery::Request { request_id } => {
                serde_json::to_value(self.automation_readback_request(&request_id)?)?
            }
            AutomationSessionQuery::Events {
                session_id,
                cursor,
                after_sequence,
                limit,
                tail,
            } => serde_json::to_value(self.automation_events(
                &session_id,
                page_cursor(cursor, after_sequence, "after_sequence")?,
                limit,
                tail,
            )?)?,
            AutomationSessionQuery::Ledger {
                session_id,
                cursor,
                after_sequence,
                limit,
            } => serde_json::to_value(self.automation_ledger(
                &session_id,
                page_cursor(cursor, after_sequence, "after_sequence")?,
                limit,
            )?)?,
            AutomationSessionQuery::Baseline {
                session_id,
                day_utc,
            } => serde_json::to_value(self.automation_baseline_status_with_policy(
                &session_id,
                day_utc.as_deref(),
                now,
                live_execution_policy,
            )?)?,
            AutomationSessionQuery::Decisions {
                session_id,
                cursor,
                offset,
                limit,
            } => serde_json::to_value(self.automation_review_decisions(
                &session_id,
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::Decision {
                session_id,
                intent_id,
            } => serde_json::to_value(self.automation_review_detail(&session_id, &intent_id)?)?,
            AutomationSessionQuery::PeriodReview {
                session_id,
                kst_date,
                period_start_utc,
                period_end_utc,
                ledger_version,
                offset,
                limit,
            } => serde_json::to_value(self.automation_review_period(
                &session_id,
                kst_date.as_deref(),
                period_start_utc,
                period_end_utc,
                ledger_version.as_ref(),
                offset,
                limit,
            )?)?,
            AutomationSessionQuery::ApprovalCheck {
                session_id,
                approval_id,
            } => serde_json::to_value(self.automation_approval_check(
                &session_id,
                approval_id.as_ref(),
                now,
            )?)?,
            AutomationSessionQuery::ApprovalGet { approval_id } => serde_json::to_value(
                self.automation_get_approval(&approval_id)?.ok_or_else(|| {
                    LabError::InvalidConfig(format!(
                        "unknown strategy adoption approval: {approval_id}"
                    ))
                })?,
            )?,
            AutomationSessionQuery::Approvals {
                account_identity,
                mode,
                cursor,
                offset,
                limit,
            } => serde_json::to_value(self.automation_list_approvals(
                account_identity.as_deref(),
                mode,
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::AdoptionPolicy {
                account_identity,
                mode,
            } => serde_json::to_value(self.automation_adoption_policy(&account_identity, mode)?)?,
            AutomationSessionQuery::AdoptionAudit {
                account_identity,
                session_id,
                cursor,
                offset,
                limit,
            } => serde_json::to_value(self.automation_list_adoption_audit(
                account_identity.as_deref(),
                session_id.as_ref(),
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::AccountCapitalCap {
                account_identity,
                mode,
            } => serde_json::to_value(self.automation_account_capital_summary(
                &account_identity,
                mode,
                now,
            )?)?,
            AutomationSessionQuery::SessionCapital { session_id } => {
                serde_json::to_value(self.automation_session_capital_status(&session_id, now)?)?
            }
            AutomationSessionQuery::CapitalAllocations {
                account_identity,
                mode,
                include_recalled,
                cursor,
                offset,
                limit,
            } => serde_json::to_value(self.automation_list_capital_allocations(
                account_identity.as_deref(),
                mode,
                include_recalled,
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::CapitalEvents {
                account_identity,
                allocation_id,
                session_id,
                cursor,
                offset,
                limit,
            } => serde_json::to_value(self.automation_list_capital_events(
                account_identity.as_deref(),
                allocation_id.as_ref(),
                session_id.as_ref(),
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::Performance { .. }
            | AutomationSessionQuery::TradeEpisodes { .. }
            | AutomationSessionQuery::Dashboard { .. }
            | AutomationSessionQuery::DailySettlement { .. }
            | AutomationSessionQuery::ExportManifest { .. }
            | AutomationSessionQuery::ExportRead { .. } => {
                return Err(LabError::Internal(
                    "automation review reporting must run through JobService".into(),
                ));
            }
        };
        Ok(value)
    }

    fn latest_account_market_mark(
        &self,
        account_identity: &str,
        market: &MarketId,
        now: UtcTimestamp,
        max_age_seconds: u32,
    ) -> Result<Decimal, LabError> {
        latest_account_market_mark_with_time(
            &self.connection,
            account_identity,
            market,
            now,
            max_age_seconds,
        )
        .map(|observation| observation.candle.close.get())
    }

    /// Persist a preparation fact without creating a candle, intent or cursor.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_record_preparation(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        preparation: &backcraft_contracts::DecisionPreparation,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        decision_preparation::record(self, session_id, preparation, now)
    }

    /// Persist an original gate deferral without changing intent, order, or session state.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_record_admission_deferral(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        target: &backcraft_contracts::AdmissionDeferredTarget,
        reason: backcraft_contracts::AdmissionDeferredReason,
        reason_detail: Option<&str>,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        admission_deferred::record(self, session_id, target, reason, reason_detail, now)
    }

    /// Persist one causal completed candle and its evaluator checkpoint atomically.
    /// Identical replay is a no-op; conflicting identity or a gap blocks the session.
    #[cfg(test)]
    #[allow(clippy::too_many_lines)] // Candle identity, checkpoint, cursor and event commit in one SQLite transaction.
    pub(crate) fn automation_record_candle(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint_json: &str,
        received_at: UtcTimestamp,
    ) -> Result<bool, LabError> {
        self.automation_record_candle_with_preparation(
            session_id,
            observation,
            checkpoint_json,
            received_at,
            None,
        )
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_lines)] // The preparation is frozen with the same original candle.
    pub fn automation_record_candle_with_preparation(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint_json: &str,
        received_at: UtcTimestamp,
        preparation: Option<&backcraft_contracts::DecisionPreparation>,
    ) -> Result<bool, LabError> {
        if preparation.is_some_and(|fact| {
            fact.observation_id != observation.id
                || fact.market.code() != observation.candle.market
                || fact.interval != observation.candle.interval
                || fact.decision_time != observation.candle.close_time_utc
        }) {
            return Err(LabError::DataCorrupt(
                "warmup preparation differs from its candle".into(),
            ));
        }
        if checkpoint_json.len() > 2_000_000 {
            return Err(LabError::ResourceLimit(
                "automation evaluator checkpoint exceeds 2 MiB".into(),
            ));
        }
        let _: serde_json::Value = serde_json::from_str(checkpoint_json).map_err(json_error)?;
        if !observation.candle.completed
            || observation.candle.close_time_utc > received_at
            || observation.content_digest != observation_digest(&observation.candle)?
            || observation.id != ObservationId::from_seed(observation.content_digest.as_str())
        {
            return Err(LabError::DataCorrupt(
                "automation candle is incomplete, future-dated, or has mismatched identity".into(),
            ));
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let session = transaction
            .query_row(
                "SELECT state,market,decision_interval,last_finalized_candle_at_utc,created_at_utc,recovery_reason \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session {session_id}"))
            })?;
        if !records_candles_while_fenced(&session.0, session.5.as_deref()) {
            return Err(LabError::Conflict(
                "automation session is not running; no candle was processed".into(),
            ));
        }
        let market = MarketId::parse_upbit(&session.1)?;
        let interval = parse_interval(&session.2)?;
        if observation.candle.market != market.code()
            || observation.candle.interval != interval
            || observation.candle.open_time_utc >= observation.candle.close_time_utc
            || observation.candle.close_time_utc.0 - observation.candle.open_time_utc.0
                != interval.duration()
        {
            return Err(LabError::DataCorrupt(
                "automation candle market or interval differs from frozen session".into(),
            ));
        }
        if let Some(existing_digest) = transaction
            .query_row(
                "SELECT content_digest,checkpoint_json FROM automation_candles \
                 WHERE session_id=?1 AND close_time_utc=?2",
                params![
                    session_id.as_str(),
                    observation.candle.close_time_utc.to_rfc3339()
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?
        {
            if existing_digest.0 == observation.content_digest.as_str()
                && existing_digest.1 == checkpoint_json
            {
                return Ok(false);
            }
            set_automation_recovery(
                &transaction,
                session_id,
                "CONFLICTING_CANDLE_AT_SAME_CLOSE_TIME",
                received_at,
            )?;
            transaction.commit().map_err(sql_error)?;
            return Ok(false);
        }
        let last_close = session
            .3
            .as_deref()
            .map(UtcTimestamp::parse_rfc3339)
            .transpose()?;
        if last_close.is_some_and(|close| observation.candle.close_time_utc <= close) {
            return Err(LabError::Conflict(
                "automation candle is older than the durable close cursor".into(),
            ));
        }
        let boundary = candle_gap::CursorBoundary {
            session_id,
            market: &market,
            interval,
            last_close,
            started_at: UtcTimestamp::parse_rfc3339(&session.4)?,
        };
        let absence_spans = match candle_gap::admit_candle(
            &transaction,
            &self.raw,
            &boundary,
            observation,
            received_at,
        )? {
            candle_gap::CandleAdmission::Accept(spans) => spans,
            candle_gap::CandleAdmission::Await => {
                return Err(candle_gap::awaiting_confirmation(&market, interval));
            }
            candle_gap::CandleAdmission::Recover(reason) => {
                set_automation_recovery(&transaction, session_id, reason, received_at)?;
                transaction.commit().map_err(sql_error)?;
                return Ok(false);
            }
        };
        transaction
            .execute(
                "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    session_id.as_str(),
                    observation.id.as_str(),
                    observation.candle.close_time_utc.to_rfc3339(),
                    observation.content_digest.as_str(),
                    serde_json::to_string(&observation).map_err(json_error)?,
                    checkpoint_json,
                ],
            )
            .map_err(sql_error)?;
        transaction
            .execute(
                "UPDATE automation_sessions SET checkpoint_json=?1,last_finalized_candle_at_utc=?2, \
                 last_feed_received_at_utc=?3,updated_at_utc=?3 WHERE session_id=?4 \
                 AND (state='RUNNING' OR (state='PAUSED' AND (recovery_reason IS NULL OR recovery_reason IN ('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK','LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION'))) OR (state='NEEDS_RECONCILIATION' AND recovery_reason IN ('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK','LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION','ORDER_READBACK_REQUIRED')))",
                params![
                    checkpoint_json,
                    observation.candle.close_time_utc.to_rfc3339(),
                    received_at.to_rfc3339(),
                    session_id.as_str(),
                ],
            )
            .map_err(sql_error)?;
        let mut candle_detail = serde_json::json!({
            "observation_id": observation.id,
            "close_time_utc": observation.candle.close_time_utc,
            "content_digest": observation.content_digest
        });
        if let Some(preparation) = preparation {
            candle_detail["preparation"] = serde_json::to_value(preparation)?;
        }
        if !absence_spans.is_empty() {
            candle_detail["provider_absence_proof_ids"] =
                serde_json::to_value(candle_gap::proof_ids(&absence_spans)?)?;
        }
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::CandleObserved,
            received_at,
            candle_detail,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(true)
    }

    /// Commit the completed candle, post-evaluation checkpoint, and resulting
    /// signal/intent in one transaction. A restart can therefore never advance
    /// the causal cursor while losing the decision that belongs to that candle.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // The full causal decision tuple must be validated and committed atomically.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_record_decision(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint_json: &str,
        intent_id: &AutomationIntentId,
        action: &str,
        evaluation_json: &serde_json::Value,
        received_at: UtcTimestamp,
    ) -> Result<bool, LabError> {
        self.automation_record_decision_with_rejection(
            session_id,
            observation,
            checkpoint_json,
            intent_id,
            action,
            evaluation_json,
            received_at,
            None,
        )
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // The causal snapshot and terminal disposition share one transaction.
    pub fn automation_record_decision_with_rejection(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint_json: &str,
        intent_id: &AutomationIntentId,
        action: &str,
        evaluation_json: &serde_json::Value,
        received_at: UtcTimestamp,
        rejection_reason: Option<&str>,
    ) -> Result<bool, LabError> {
        if rejection_reason.is_some_and(|reason| reason.is_empty() || reason.len() > 2_048) {
            return Err(LabError::InvalidConfig(
                "automation decision rejection reason exceeds bounds".into(),
            ));
        }
        if checkpoint_json.len() > 2_000_000 {
            return Err(LabError::ResourceLimit(
                "automation evaluator checkpoint exceeds 2 MiB".into(),
            ));
        }
        let _: serde_json::Value = serde_json::from_str(checkpoint_json).map_err(json_error)?;
        if !matches!(action, "BUY" | "SELL" | "HOLD") {
            return Err(LabError::InvalidConfig(
                "invalid automation intent action".into(),
            ));
        }
        if !observation.candle.completed
            || observation.candle.close_time_utc > received_at
            || observation.content_digest != observation_digest(&observation.candle)?
            || observation.id != ObservationId::from_seed(observation.content_digest.as_str())
        {
            return Err(LabError::DataCorrupt(
                "automation candle is incomplete, future-dated, or has mismatched identity".into(),
            ));
        }
        let evaluation_digest = ContentHash::of_value(evaluation_json)?;
        let evaluation_text = serde_json::to_string(evaluation_json).map_err(json_error)?;
        let candle_text = serde_json::to_string(observation).map_err(json_error)?;
        let close_text = observation.candle.close_time_utc.to_rfc3339();
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let session = transaction
            .query_row(
                "SELECT state,market,decision_interval,last_finalized_candle_at_utc,created_at_utc,recovery_reason,mode \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session {session_id}"))
            })?;
        if !records_candles_while_fenced(&session.0, session.5.as_deref()) {
            return Err(LabError::Conflict(
                "automation session is not running; no decision was processed".into(),
            ));
        }
        // A paused or fenced session only keeps its candle cursor current: it
        // never records a trade intent, except a hard-stop sell under the
        // account-flow fence or an unreasoned pause (see `protective_exit`).
        if protective_exit::is_protective_evaluation(evaluation_json) {
            if action != "SELL" {
                return Err(LabError::Conflict(
                    "a protective stop decision is a SELL only".into(),
                ));
            }
            protective_exit::ensure_protective_scope(&transaction, session_id)?;
        } else if (session.0 == "PAUSED"
            || matches!(
                session.5.as_deref(),
                Some(ACCOUNT_FLOW_RECONCILIATION_REASON | "ORDER_READBACK_REQUIRED")
            ) && session.0 != "RUNNING")
            && action != "HOLD"
        {
            return Err(LabError::Conflict(
                "a fenced session records no trade decision".into(),
            ));
        }
        let market = MarketId::parse_upbit(&session.1)?;
        let interval = parse_interval(&session.2)?;
        if observation.candle.market != market.code()
            || observation.candle.interval != interval
            || observation.candle.open_time_utc >= observation.candle.close_time_utc
            || observation.candle.close_time_utc.0 - observation.candle.open_time_utc.0
                != interval.duration()
        {
            return Err(LabError::DataCorrupt(
                "automation candle market or interval differs from frozen session".into(),
            ));
        }

        let existing_candle = transaction
            .query_row(
                "SELECT observation_id,close_time_utc,content_digest,checkpoint_json FROM automation_candles \
                 WHERE session_id=?1 AND (observation_id=?2 OR close_time_utc=?3)",
                params![session_id.as_str(), observation.id.as_str(), close_text],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        let mut inserted_candle = false;
        if let Some((existing_id, existing_close, existing_digest, existing_checkpoint)) =
            existing_candle
        {
            if existing_id != observation.id.as_str()
                || existing_close != close_text
                || existing_digest != observation.content_digest.as_str()
                || existing_checkpoint != checkpoint_json
            {
                set_automation_recovery(
                    &transaction,
                    session_id,
                    "CONFLICTING_CANDLE_AT_SAME_CLOSE_TIME",
                    received_at,
                )?;
                transaction.commit().map_err(sql_error)?;
                return Ok(false);
            }
        } else {
            let last_close = session
                .3
                .as_deref()
                .map(UtcTimestamp::parse_rfc3339)
                .transpose()?;
            if last_close.is_some_and(|close| observation.candle.close_time_utc <= close) {
                return Err(LabError::Conflict(
                    "automation candle is older than the durable close cursor".into(),
                ));
            }
            let boundary = candle_gap::CursorBoundary {
                session_id,
                market: &market,
                interval,
                last_close,
                started_at: UtcTimestamp::parse_rfc3339(&session.4)?,
            };
            let absence_spans = match candle_gap::admit_candle(
                &transaction,
                &self.raw,
                &boundary,
                observation,
                received_at,
            )? {
                candle_gap::CandleAdmission::Accept(spans) => spans,
                candle_gap::CandleAdmission::Await => {
                    return Err(candle_gap::awaiting_confirmation(&market, interval));
                }
                candle_gap::CandleAdmission::Recover(reason) => {
                    set_automation_recovery(&transaction, session_id, reason, received_at)?;
                    transaction.commit().map_err(sql_error)?;
                    return Ok(false);
                }
            };
            transaction
                .execute(
                    "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                     VALUES (?1,?2,?3,?4,?5,?6)",
                    params![
                        session_id.as_str(),
                        observation.id.as_str(),
                        close_text,
                        observation.content_digest.as_str(),
                        candle_text,
                        checkpoint_json,
                    ],
                )
                .map_err(sql_error)?;
            transaction
                .execute(
                    "UPDATE automation_sessions SET checkpoint_json=?1,last_finalized_candle_at_utc=?2, \
                     last_feed_received_at_utc=?3,updated_at_utc=?3 WHERE session_id=?4 \
                     AND (state='RUNNING' OR (state='PAUSED' AND (recovery_reason IS NULL OR recovery_reason IN ('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK','LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION'))) OR (state='NEEDS_RECONCILIATION' AND recovery_reason IN ('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK','LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION','ORDER_READBACK_REQUIRED')))",
                    params![
                        checkpoint_json,
                        observation.candle.close_time_utc.to_rfc3339(),
                        received_at.to_rfc3339(),
                        session_id.as_str(),
                    ],
                )
                .map_err(sql_error)?;
            let mut candle_detail = serde_json::json!({"observation_id":observation.id,"close_time_utc":observation.candle.close_time_utc,
                "content_digest":observation.content_digest});
            if !absence_spans.is_empty() {
                candle_detail["provider_absence_proof_ids"] =
                    serde_json::to_value(candle_gap::proof_ids(&absence_spans)?)?;
            }
            insert_event(
                &transaction,
                session_id,
                next_event_sequence(&transaction, session_id)?,
                AutomationEventKind::CandleObserved,
                received_at,
                candle_detail,
            )?;
            inserted_candle = true;
        }

        let prior_for_observation = transaction
            .query_row(
                "SELECT intent_id,action,evaluation_json FROM automation_intents \
                 WHERE session_id=?1 AND observation_id=?2",
                params![session_id.as_str(), observation.id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        if let Some((prior_id, prior_action, prior_evaluation)) = prior_for_observation {
            let prior_value: serde_json::Value =
                serde_json::from_str(&prior_evaluation).map_err(json_error)?;
            if prior_id != intent_id.as_str()
                || prior_action != action
                || ContentHash::of_value(&prior_value)? != evaluation_digest
            {
                return Err(LabError::Conflict(
                    "automation observation already has a different durable decision".into(),
                ));
            }
            if inserted_candle {
                return Err(LabError::DataCorrupt(
                    "new candle unexpectedly already had a durable intent".into(),
                ));
            }
            transaction.commit().map_err(sql_error)?;
            return Ok(false);
        }
        let outstanding_intents: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM automation_intents WHERE session_id=?1 AND state='PENDING'",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        if outstanding_intents != 0 {
            return Err(LabError::Conflict(
                "resolve the exact pending strategy intent before advancing this session's candle cursor".into(),
            ));
        }
        let intent_id_exists = transaction
            .query_row(
                "SELECT 1 FROM automation_intents WHERE intent_id=?1",
                [intent_id.as_str()],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?
            .is_some();
        if intent_id_exists {
            return Err(LabError::Conflict(
                "automation intent identifier is already bound to another decision".into(),
            ));
        }
        let rejection_reason = rejection_reason.filter(|_| session.6 == "LIVE");
        let state = if action == "HOLD" {
            "NO_ACTION"
        } else if rejection_reason.is_some() {
            "REJECTED"
        } else {
            "PENDING"
        };
        transaction
            .execute(
                "INSERT INTO automation_intents(intent_id,session_id,observation_id,decision_time_utc,action,state,evaluation_json,created_at_utc) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    intent_id.as_str(),
                    session_id.as_str(),
                    observation.id.as_str(),
                    close_text,
                    action,
                    state,
                    evaluation_text,
                    received_at.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::SignalObserved,
            received_at,
            serde_json::json!({"intent_id":intent_id,"action":action,"decision_time_utc":observation.candle.close_time_utc,
                "evaluation_digest":evaluation_digest}),
        )?;
        if state == "REJECTED" {
            insert_event(
                &transaction,
                session_id,
                next_event_sequence(&transaction, session_id)?,
                AutomationEventKind::IntentRejected,
                received_at,
                serde_json::json!({"intent_id":intent_id,"reason":rejection_reason,"pre_send":true}),
            )?;
        }
        transaction.commit().map_err(sql_error)?;
        Ok(true)
    }

    /// Return bounded, exact durable intents that still need risk admission.
    /// The caller must fetch fresh account/rules evidence before reserving them.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_pending_intents(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
    ) -> Result<Vec<AutomationPendingIntent>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT i.session_id,i.observation_id,i.intent_id,i.action,i.decision_time_utc, \
                        i.evaluation_json,c.candle_json \
                 FROM automation_intents i JOIN automation_candles c \
                   ON c.session_id=i.session_id AND c.observation_id=i.observation_id \
                 WHERE i.session_id=?1 AND i.state='PENDING' \
                 ORDER BY i.decision_time_utc,i.intent_id LIMIT 100",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([session_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (
                session,
                observation_id,
                intent_id,
                action,
                decision_time,
                evaluation_json,
                candle_json,
            ) = row.map_err(sql_error)?;
            if !matches!(action.as_str(), "BUY" | "SELL") {
                return Err(LabError::DataCorrupt(
                    "pending automation intent has a non-order action".into(),
                ));
            }
            let observation: CandleObservation =
                serde_json::from_str(&candle_json).map_err(json_error)?;
            let observation_id = ObservationId::new(observation_id)?;
            if observation.id != observation_id {
                return Err(LabError::DataCorrupt(
                    "pending intent source candle identity does not match".into(),
                ));
            }
            let decision_time = UtcTimestamp::parse_rfc3339(&decision_time)?;
            if decision_time != observation.candle.close_time_utc {
                return Err(LabError::DataCorrupt(
                    "pending intent decision time differs from source candle close".into(),
                ));
            }
            Ok(AutomationPendingIntent {
                session_id: backcraft_contracts::AutomationSessionId::new(session)?,
                observation_id,
                intent_id: AutomationIntentId::new(intent_id)?,
                action,
                decision_time,
                evaluation_json: serde_json::from_str(&evaluation_json).map_err(json_error)?,
                decision_mark: backcraft_contracts::PriceKrw::new(observation.candle.close.get())?,
                observation,
            })
        })
        .collect()
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_reject_intent(
        &mut self,
        intent_id: &backcraft_contracts::AutomationIntentId,
        reason: &str,
        now: UtcTimestamp,
    ) -> Result<(), LabError> {
        if reason.is_empty() || reason.len() > 2_048 {
            return Err(LabError::InvalidConfig(
                "automation rejection reason exceeds bounds".into(),
            ));
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        reject_pending_intent_in_transaction(&transaction, intent_id, reason, now)?;
        transaction.commit().map_err(sql_error)
    }

    /// Atomically enforce the shared account risk policy and reserve its cash/asset
    /// before an order can be claimed for any venue send.
    #[allow(clippy::needless_pass_by_value)]
    // The database-owner command transfers a complete admission snapshot into this synchronous transaction.
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_admit_order(
        &mut self,
        admission: AutomationOrderAdmission,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderView, LabError> {
        self.automation_admit_order_with_policy(admission, now, LiveExecutionPolicy::Disabled)
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_admit_order_with_policy(
        &mut self,
        admission: AutomationOrderAdmission,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationOrderView, LabError> {
        self.admit_order_in_class(
            admission,
            now,
            live_execution_policy,
            AdmissionClass::Strategy,
        )
    }

    /// Admit a hard-stop sell under the account-flow fence or while PAUSED
    /// with no recovery reason: the `protective_exit` class, held to every
    /// shared check except the RUNNING state and the full-account ledger
    /// match.
    ///
    /// # Errors
    /// As [`Self::automation_admit_order_with_policy`], and `CONFLICT` for a
    /// session or order outside the class.
    pub fn automation_admit_protective_exit_with_policy(
        &mut self,
        admission: AutomationOrderAdmission,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationOrderView, LabError> {
        self.admit_order_in_class(
            admission,
            now,
            live_execution_policy,
            AdmissionClass::ProtectiveExitUnderFence,
        )
    }

    #[allow(clippy::needless_pass_by_value)] // The owner command transfers a complete admission snapshot and immutable process policy into this synchronous transaction.
    fn admit_order_in_class(
        &mut self,
        admission: AutomationOrderAdmission,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
        class: AdmissionClass,
    ) -> Result<AutomationOrderView, LabError> {
        admission.request.validate()?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let session_row = load_automation_admission_session(&transaction, &admission.session_id)?;
        let request_digest = ContentHash::of_value(&(
            &admission.request,
            admission.decision_mark,
            admission.requested_notional,
            admission.quote_reserve,
            admission.asset_currency.as_str(),
            admission.asset_reserve,
            admission.fee_reserve,
            &admission.rules,
            &admission.evaluation_json,
        ))?;
        if let Some(existing) = transaction
            .query_row(
                "SELECT request_digest FROM automation_orders WHERE client_identifier=?1",
                [admission.request.client_identifier.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?
        {
            if existing != request_digest.as_str() {
                return Err(LabError::Conflict(
                    "automation order identifier was reused with different economics".into(),
                ));
            }
            return load_order_view(&transaction, &admission.request.client_identifier)?
                .ok_or_else(|| LabError::DataCorrupt("automation order readback missing".into()));
        }

        let context = automation_admission_context(session_row, class)?;
        if context.mode == AutomationSessionMode::Live {
            ensure_live_order_control_enabled(&transaction)?;
        }
        if class == AdmissionClass::ProtectiveExitUnderFence {
            protective_exit::ensure_admissible(
                &transaction,
                &admission,
                &context.account_identity,
                &context.market,
            )?;
        }
        let side = validate_admission_market_rules(&admission, &context, now)?;
        if context.mode == AutomationSessionMode::Live
            && side == backcraft_contracts::AutomationSide::Bid
        {
            ensure_live_entry_has_exit_guarantee(&context.risk)?;
        }
        let expected_asset_currency = validate_admission_order_amounts(&admission, &context, side)?;
        let terms = AutomationAdmissionTerms {
            request_digest,
            side,
            expected_asset_currency,
        };
        validate_pending_admission_intent(&transaction, &admission, &context, &terms)?;
        let reservations =
            load_account_reservation_facts(&transaction, &admission, &context, &terms, now)?;
        let projection = load_admission_risk_projection(
            &transaction,
            &admission,
            &context,
            &reservations,
            now,
            live_execution_policy,
        )?;
        if let Err(refusal) = adoption_approval::check_order_admission_approval(
            &transaction,
            &admission.session_id,
            &context.account_identity,
            context.mode,
            terms.side,
            reservations.risk_reducing,
            now,
        ) {
            drop(transaction);
            adoption_approval::persist_refusal_audit(&mut self.connection, &refusal, now)?;
            return Err(refusal.error);
        }
        validate_shared_order_risk(
            &transaction,
            &admission,
            &context,
            &terms,
            &reservations,
            &projection,
        )?;
        persist_order_reservation(&transaction, &admission, &context, &terms, now)?;

        let view = load_order_view(&transaction, &admission.request.client_identifier)?
            .ok_or_else(|| LabError::DataCorrupt("new order is missing after admission".into()))?;
        transaction.commit().map_err(sql_error)?;
        Ok(view)
    }

    /// Load every nonterminal owned order for one session in durable creation order.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_pending_orders(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
    ) -> Result<Vec<AutomationPendingOrder>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT session_id,account_identity,state,order_request_json,decision_mark_krw \
                 FROM automation_orders WHERE session_id=?1 \
                 AND state NOT IN ('FILLED','CANCELLED','REJECTED') \
                 ORDER BY created_at_utc,client_identifier",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([session_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (session, account, state, request, mark) = row.map_err(sql_error)?;
            Ok(AutomationPendingOrder {
                session_id: backcraft_contracts::AutomationSessionId::new(session)?,
                account_identity: account,
                state: parse_order_state(&state)?,
                request: serde_json::from_str(&request).map_err(json_error)?,
                decision_mark: backcraft_contracts::PriceKrw::new(parse_decimal(&mark)?)?,
            })
        })
        .collect()
    }

    /// Exact idempotent readback by the durable Upbit client identifier.
    /// This includes terminal orders and is the recovery path when a mutation
    /// reply was lost; a missing row does not authorize a new venue identifier.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_order_readback(
        &self,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<Option<AutomationOrderView>, LabError> {
        load_order_view(&self.connection, identifier)
    }

    /// Resolve a streamed identifier against durable local account/session scope
    /// before the runtime is permitted to issue an exact private REST readback.
    /// Terminal orders remain resolvable for duplicate and late provider events.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_order_readback_target(
        &self,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<Option<AutomationPendingOrder>, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT session_id,account_identity,state,order_request_json,decision_mark_krw \
             FROM automation_orders WHERE client_identifier=?1",
                [identifier.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        row.map(|(session, account, state, request, mark)| {
            let request: AutomationOrderRequest =
                serde_json::from_str(&request).map_err(json_error)?;
            if &request.client_identifier != identifier {
                return Err(LabError::DataCorrupt(
                    "durable order identifier mismatch".into(),
                ));
            }
            Ok(AutomationPendingOrder {
                session_id: backcraft_contracts::AutomationSessionId::new(session)?,
                account_identity: account,
                state: parse_order_state(&state)?,
                request,
                decision_mark: backcraft_contracts::PriceKrw::new(parse_decimal(&mark)?)?,
            })
        })
        .transpose()
    }

    /// Bounded account recovery targets include uncertain orders in every session.
    /// RESERVED intents have no provider effect and remain on the admission path.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_account_order_readback_targets(
        &self,
        account_identity: &str,
    ) -> Result<Vec<AutomationPendingOrder>, LabError> {
        const LIMIT: usize = 1_000;
        if account_identity.is_empty() || account_identity.len() > 256 {
            return Err(LabError::InvalidConfig(
                "invalid private order recovery account".into(),
            ));
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT client_identifier FROM automation_orders WHERE account_identity=?1 \
             AND state IN ('SUBMITTED_UNKNOWN','OPEN','PARTIALLY_FILLED','NEEDS_RECONCILIATION') \
             ORDER BY client_identifier LIMIT 1001",
            )
            .map_err(sql_error)?;
        let identifiers = statement
            .query_map([account_identity], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        if identifiers.len() > LIMIT {
            return Err(LabError::ResourceLimit(
                "private order recovery target limit exceeded".into(),
            ));
        }
        identifiers
            .into_iter()
            .map(|raw| {
                let identifier = AutomationOrderIdentifier::new(raw)?;
                let target = self
                    .automation_order_readback_target(&identifier)?
                    .ok_or_else(|| {
                        LabError::DataCorrupt("private order recovery target disappeared".into())
                    })?;
                if target.account_identity != account_identity {
                    return Err(LabError::DataCorrupt(
                        "private order recovery account mismatch".into(),
                    ));
                }
                Ok(target)
            })
            .collect()
    }

    /// Release a reservation only after a definitive pre-send denial. A durable
    /// send claim changes the state to `SUBMITTED_UNKNOWN`, which this CAS refuses.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_reject_reserved_order(
        &mut self,
        identifier: &AutomationOrderIdentifier,
        reason: &str,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderView, LabError> {
        if reason.is_empty() || reason.len() > 2_048 {
            return Err(LabError::InvalidConfig(
                "pre-send rejection reason exceeds bounds".into(),
            ));
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let (session_raw, state) = transaction
            .query_row(
                "SELECT session_id,state FROM automation_orders WHERE client_identifier=?1",
                [identifier.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown automation order".into()))?;
        let session_id = backcraft_contracts::AutomationSessionId::new(session_raw)?;
        if state == "REJECTED" {
            let view = load_order_view(&transaction, identifier)?
                .ok_or_else(|| LabError::DataCorrupt("rejected order readback missing".into()))?;
            transaction.commit().map_err(sql_error)?;
            return Ok(view);
        }
        if state != "RESERVED" {
            return Err(LabError::Conflict(
                "only a provably pre-send RESERVED order may release its reservation".into(),
            ));
        }
        if !reject_reserved_order_in_transaction(
            &transaction,
            &session_id,
            identifier,
            reason,
            now,
        )? {
            return Err(LabError::Conflict(
                "reserved order changed before its pre-send rejection CAS".into(),
            ));
        }
        let view = load_order_view(&transaction, identifier)?
            .ok_or_else(|| LabError::DataCorrupt("rejected order readback missing".into()))?;
        transaction.commit().map_err(sql_error)?;
        Ok(view)
    }

    /// Release a claim only for one of the definitive local pre-send gates.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_reject_claimed_order_before_send_with_reason(
        &mut self,
        identifier: &AutomationOrderIdentifier,
        now: UtcTimestamp,
        reason: &str,
    ) -> Result<(), LabError> {
        if !matches!(
            reason,
            "LIVE_ORDER_SENDING_DISABLED" | "PRIVATE_ACCOUNT_RECOVERY_REQUIRED"
        ) {
            return Err(LabError::InvalidConfig(
                "invalid pre-send rejection reason".into(),
            ));
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let row = transaction
            .query_row(
                "SELECT session_id,intent_id,state,venue_order_uuid FROM automation_orders WHERE client_identifier=?1",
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
        if row.2 != "SUBMITTED_UNKNOWN" || row.3.is_some() {
            return Err(LabError::Conflict(
                "only a claimed order with a definitive pre-send gate denial may release its reservation".into(),
            ));
        }
        let session_id = backcraft_contracts::AutomationSessionId::new(row.0)?;
        let detail_json = serde_json::to_string(&serde_json::json!({
            "reason": reason,
            "pre_send": true,
        }))
        .map_err(json_error)?;
        let changed = transaction
            .execute(
                "UPDATE automation_orders SET state='REJECTED',detail_json=?1,updated_at_utc=?2 \
                 WHERE client_identifier=?3 AND state='SUBMITTED_UNKNOWN' AND venue_order_uuid IS NULL",
                params![detail_json, now.to_rfc3339(), identifier.as_str()],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "claimed order changed before its definitive pre-send rejection".into(),
            ));
        }
        let released = transaction
            .execute(
                "UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc=?1 \
                 WHERE client_identifier=?2 AND state='ACTIVE'",
                params![now.to_rfc3339(), identifier.as_str()],
            )
            .map_err(sql_error)?;
        if released != 1 {
            return Err(LabError::DataCorrupt(
                "pre-send gate denial has no unique active risk reservation".into(),
            ));
        }
        let intent_changed = transaction
            .execute(
                "UPDATE automation_intents SET state='REJECTED' WHERE intent_id=?1 AND state='ORDER_SUBMITTED'",
                [&row.1],
            )
            .map_err(sql_error)?;
        if intent_changed != 1 {
            return Err(LabError::DataCorrupt(
                "pre-send gate denial has no submitted strategy intent".into(),
            ));
        }
        insert_event(
            &transaction,
            &session_id,
            next_event_sequence(&transaction, &session_id)?,
            AutomationEventKind::IntentRejected,
            now,
            serde_json::json!({
                "intent_id": row.1,
                "client_identifier": identifier,
                "reason": reason,
                "pre_send": true,
            }),
        )?;
        transaction.commit().map_err(sql_error)
    }

    /// Persist the send claim before invoking POST. Only a RESERVED order can claim;
    /// all later states require readback and cannot be resent.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_claim_order_for_send(
        &mut self,
        identifier: &AutomationOrderIdentifier,
        fresh_rules: &VerifiedMarketRules,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderDispatch, LabError> {
        self.automation_claim_order_for_send_with_policy(
            identifier,
            fresh_rules,
            now,
            LiveExecutionPolicy::Disabled,
        )
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[expect(
        clippy::too_many_lines,
        reason = "one claim transaction rechecks rules, scope, reservations and recovery before marking the send unknown"
    )]
    pub fn automation_claim_order_for_send_with_policy(
        &mut self,
        identifier: &AutomationOrderIdentifier,
        fresh_rules: &VerifiedMarketRules,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationOrderDispatch, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let row = transaction
            .query_row(
                "SELECT o.session_id,o.account_identity,o.state,o.order_request_json,o.decision_mark_krw, \
                        s.mode,s.state,s.risk_json,s.last_finalized_candle_at_utc,o.rules_snapshot_json, \
                        o.requested_notional_krw,o.reserved_fee_krw,o.side,o.market \
                 FROM automation_orders o JOIN automation_sessions s USING(session_id) \
                 WHERE o.client_identifier=?1",
                [identifier.as_str()],
                |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,
                    row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,String>(5)?,
                    row.get::<_,String>(6)?,row.get::<_,String>(7)?,row.get::<_,Option<String>>(8)?,
                    row.get::<_,String>(9)?,row.get::<_,String>(10)?,row.get::<_,String>(11)?,
                    row.get::<_,String>(12)?,row.get::<_,String>(13)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown automation order identifier".into()))?;
        if row.2 != "RESERVED" {
            return Err(LabError::Conflict(
                "order is already claimed or requires identifier readback; resend is forbidden"
                    .into(),
            ));
        }
        let mode = parse_mode(&row.5)?;
        if mode == AutomationSessionMode::Live {
            ensure_live_order_control_enabled(&transaction)?;
        }
        // Off RUNNING only a protective exit still in its scope is claimed.
        let class = if row.6 == "RUNNING" {
            AdmissionClass::Strategy
        } else {
            protective_exit::ensure_claimable_under_fence(
                &transaction,
                identifier,
                &backcraft_contracts::AutomationSessionId::new(row.0.clone())?,
            )?;
            AdmissionClass::ProtectiveExitUnderFence
        };
        if mode == AutomationSessionMode::Live && !live_execution_policy.is_enabled() {
            return Err(LabError::BlockedEvidence("LIVE_TRADING_DISABLED".into()));
        }
        let risk: AutomationRiskPolicy = serde_json::from_str(&row.7).map_err(json_error)?;
        let request: AutomationOrderRequest = serde_json::from_str(&row.3).map_err(json_error)?;
        request.validate()?;
        let _: VerifiedMarketRules = serde_json::from_str(&row.9).map_err(json_error)?;
        let side = parse_side(&row.12)?;
        if side == backcraft_contracts::AutomationSide::Bid {
            // Same transaction as the move to SUBMITTED_UNKNOWN: a proof the
            // session stepped across that was contradicted after the tick's
            // check still stops the entry. Exits are never held back by it.
            let session_id = backcraft_contracts::AutomationSessionId::new(row.0.clone())?;
            if let Some(reason) =
                candle_gap::entry_evidence_failure(&transaction, &self.raw, &session_id)?
            {
                if !reject_reserved_order_in_transaction(
                    &transaction,
                    &session_id,
                    identifier,
                    reason,
                    now,
                )? {
                    return Err(LabError::Conflict(
                        "reserved entry changed before its evidence rejection".into(),
                    ));
                }
                transaction.commit().map_err(sql_error)?;
                return Err(LabError::BlockedEvidence(reason.into()));
            }
            // A reserved entry whose window has closed by now is released,
            // never sent. Exits are never held back by the window.
            let (from, until) = session_window(&transaction, &session_id)?;
            if !backcraft_contracts::inside_active_window(from, until, now) {
                let reason = "OUTSIDE_ACTIVE_WINDOW";
                if !reject_reserved_order_in_transaction(
                    &transaction,
                    &session_id,
                    identifier,
                    reason,
                    now,
                )? {
                    return Err(LabError::Conflict(
                        "reserved entry changed before its window rejection".into(),
                    ));
                }
                transaction.commit().map_err(sql_error)?;
                return Err(LabError::BlockedEvidence(reason.into()));
            }
            // A reserved entry whose bound approval expired before send is
            // released, never sent. Risk-reducing exits follow normal gates.
            if let Some((approval_id, code, detail)) =
                adoption_approval::bound_entry_approval_expiry_reason(
                    &transaction,
                    &session_id,
                    now,
                )?
            {
                if !reject_reserved_order_in_transaction(
                    &transaction,
                    &session_id,
                    identifier,
                    code,
                    now,
                )? {
                    return Err(LabError::Conflict(
                        "reserved entry changed before its approval expiry rejection".into(),
                    ));
                }
                adoption_approval::record_audit_event_in_tx(
                    &transaction,
                    adoption_approval::AuditEventInsert {
                        event_kind:
                            backcraft_contracts::AutomationAdoptionAuditKind::OrderExpiredEntryBlocked,
                        account_identity: Some(&row.1),
                        mode: Some(mode),
                        session_id: Some(&session_id),
                        approval_id: Some(&approval_id),
                        request_id: None,
                        reason_code: code,
                        reason_detail: &detail,
                        mismatches: &[],
                        observed_at_utc: now,
                    },
                )?;
                transaction.commit().map_err(sql_error)?;
                return Err(LabError::BlockedEvidence(detail));
            }
            // A reserved entry whose bound capital allocation was recalled or
            // expired before send is released, never sent.
            if let Some((code, detail)) = capital_allocation::bound_entry_allocation_block_reason(
                &transaction,
                &session_id,
                now,
            )? {
                if !reject_reserved_order_in_transaction(
                    &transaction,
                    &session_id,
                    identifier,
                    code,
                    now,
                )? {
                    return Err(LabError::Conflict(
                        "reserved entry changed before its capital allocation rejection".into(),
                    ));
                }
                transaction.commit().map_err(sql_error)?;
                return Err(LabError::BlockedEvidence(detail));
            }
            // A LIVE entry reserved before the exit guarantee was required is
            // released, never sent: its session is exit-only.
            if mode == AutomationSessionMode::Live
                && let Err(refusal) = ensure_live_entry_has_exit_guarantee(&risk)
            {
                if !reject_reserved_order_in_transaction(
                    &transaction,
                    &session_id,
                    identifier,
                    "LIVE_ENTRY_EXIT_GUARANTEE_MISSING",
                    now,
                )? {
                    return Err(LabError::Conflict(
                        "reserved entry changed before its exit guarantee rejection".into(),
                    ));
                }
                transaction.commit().map_err(sql_error)?;
                return Err(refusal);
            }
        }
        let requested_notional = parse_decimal(&row.10)?;
        let reserved_fee = parse_decimal(&row.11)?;
        let current_rule_fee = match side {
            backcraft_contracts::AutomationSide::Bid => fresh_rules.bid_fee,
            backcraft_contracts::AutomationSide::Ask => fresh_rules.ask_fee,
        };
        let required_fee = requested_notional
            .checked_mul(current_rule_fee)
            .ok_or_else(|| {
                LabError::AccountingInvariant("fresh order fee calculation overflow".into())
            })?;
        let supported = match (&request.side, &request.order) {
            (backcraft_contracts::AutomationSide::Bid, AutomationOrderKind::MarketBuy { .. }) => {
                fresh_rules.bid_types.iter().any(|kind| kind == "price")
            }
            (backcraft_contracts::AutomationSide::Ask, AutomationOrderKind::MarketSell { .. }) => {
                fresh_rules.ask_types.iter().any(|kind| kind == "market")
            }
            (backcraft_contracts::AutomationSide::Bid, AutomationOrderKind::Limit { .. }) => {
                fresh_rules.bid_types.iter().any(|kind| kind == "limit")
            }
            (backcraft_contracts::AutomationSide::Ask, AutomationOrderKind::Limit { .. }) => {
                fresh_rules.ask_types.iter().any(|kind| kind == "limit")
            }
            _ => false,
        };
        let minimum = min_total_for(fresh_rules, side);
        if fresh_rules.market != row.13
            || fresh_rules.source_mode != mode
            || fresh_rules.state != "active"
            || fresh_rules.observed_at_utc > now
            || (now.0 - fresh_rules.observed_at_utc.0).num_seconds()
                > i64::from(risk.max_balance_age_seconds)
            || fresh_rules.max_total <= Decimal::ZERO
            || fresh_rules.bid_fee < Decimal::ZERO
            || fresh_rules.ask_fee < Decimal::ZERO
            || fresh_rules.bid_fee > Decimal::new(1, 1)
            || fresh_rules.ask_fee > Decimal::new(1, 1)
            || !supported
            || request.market.code() != fresh_rules.market
            || request.side != side
            || requested_notional < minimum
            || requested_notional > fresh_rules.max_total
            || required_fee > reserved_fee
        {
            return Err(LabError::UnverifiedMarketRules(
                "fresh exchange rules no longer admit the reserved order or its upfront fee".into(),
            ));
        }
        if let AutomationOrderKind::Limit { price, .. } = &request.order {
            let price_unit = match side {
                backcraft_contracts::AutomationSide::Bid => fresh_rules.bid_price_unit,
                backcraft_contracts::AutomationSide::Ask => fresh_rules.ask_price_unit,
            }
            .filter(|unit| *unit > Decimal::ZERO)
            .ok_or_else(|| {
                LabError::UnverifiedMarketRules(
                    "fresh venue response has no verified limit price unit".into(),
                )
            })?;
            if price.get() % price_unit != Decimal::ZERO {
                return Err(LabError::UnverifiedMarketRules(
                    "reserved limit price no longer aligns to the current venue tick".into(),
                ));
            }
        }
        let account = transaction
            .query_row(
                "SELECT observed_at_utc,source_mode,balances_json FROM automation_account_snapshots \
                 WHERE account_identity=?1 ORDER BY snapshot_sequence DESC LIMIT 1",
                [&row.1],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::BlockedEvidence("fresh account snapshot is unavailable".into())
            })?;
        let account_at = UtcTimestamp::parse_rfc3339(&account.0)?;
        if parse_mode(&account.1)? != mode
            || account_at > now
            || (now.0 - account_at.0).num_seconds() > i64::from(risk.max_balance_age_seconds)
        {
            return Err(LabError::BlockedEvidence(
                "account snapshot became stale before send".into(),
            ));
        }
        let balances: Vec<UpbitAccountBalance> =
            serde_json::from_str(&account.2).map_err(json_error)?;
        match class {
            AdmissionClass::Strategy => {
                validate_account_balance_ledger(&transaction, &row.1, account_at, &balances)?;
            }
            AdmissionClass::ProtectiveExitUnderFence => {
                protective_exit::ensure_base_reconciles(
                    &transaction,
                    &row.1,
                    &request.market,
                    account_at,
                    &balances,
                )?;
                protective_exit::ensure_protective_order(
                    &transaction,
                    &row.1,
                    &request.market,
                    &backcraft_contracts::AutomationSessionId::new(row.0.clone())?,
                    request.side,
                    &request.order,
                )?;
            }
        }
        // Admission bound the immutable request market to the session market.
        let risk_reducing = exit_risk::is_risk_reducing_order(
            &transaction,
            &row.1,
            &request.market,
            &request,
            &balances,
        )?;
        if class == AdmissionClass::ProtectiveExitUnderFence && !risk_reducing {
            return Err(LabError::BlockedEvidence(
                "a protective exit no longer only moves the position toward flat".into(),
            ));
        }
        if !risk_reducing && requested_notional > risk.max_order_notional_krw.get() {
            return Err(LabError::UnverifiedMarketRules(
                "reserved order notional exceeds the session per-order cap (max_order_notional_krw)"
                    .into(),
            ));
        }
        let feed_at = row
            .8
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?
            .ok_or_else(|| {
                LabError::BlockedEvidence("finalized feed timestamp is unavailable".into())
            })?;
        if feed_at > now || (now.0 - feed_at.0).num_seconds() > i64::from(risk.max_feed_age_seconds)
        {
            return Err(LabError::BlockedEvidence(
                "finalized feed became stale before send".into(),
            ));
        }
        if mode == AutomationSessionMode::Live {
            let session_id = backcraft_contracts::AutomationSessionId::new(row.0.clone())?;
            let view =
                load_view_with_policy(&transaction, &session_id, now, live_execution_policy)?
                    .ok_or_else(|| {
                        LabError::DataCorrupt("LIVE send claim lost its session projection".into())
                    })?;
            let projection = view.account_risk.as_ref().ok_or_else(|| {
                LabError::BlockedEvidence("LIVE send claim has no account risk projection".into())
            })?;
            if !projection.risk.live_grant_active
                || (projection.effective_loss.admission_blocked
                    && !(risk_reducing
                        && protective_exit::loss_block_waived(
                            class,
                            &projection.effective_loss.block_reasons,
                        )))
            {
                return Err(LabError::BlockedEvidence(
                    "LIVE send claim requires an active durable grant and verified activation loss reference".into(),
                ));
            }
        }
        let emergency: bool = transaction
            .query_row(
                if mode == AutomationSessionMode::Live {
                    "SELECT emergency_latched OR order_admission_blocked FROM trading_control_state WHERE singleton=1"
                } else {
                    "SELECT emergency_latched FROM trading_control_state WHERE singleton=1"
                },
                [],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        if emergency {
            return Err(LabError::BlockedEvidence(
                "durable emergency/order-admission latch is active".into(),
            ));
        }
        let unresolved_account_orders: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM automation_orders WHERE account_identity=?1 AND client_identifier!=?2 \
                 AND state IN ('SUBMITTED_UNKNOWN','NEEDS_RECONCILIATION')",
                params![row.1, identifier.as_str()],
                |query| query.get(0),
            )
            .map_err(sql_error)?;
        if unresolved_account_orders != 0 {
            return Err(LabError::BlockedEvidence(
                "another order on the shared account still requires identifier readback".into(),
            ));
        }
        let session_id = backcraft_contracts::AutomationSessionId::new(row.0.clone())?;
        let live_view =
            load_view_with_policy(&transaction, &session_id, now, live_execution_policy)?
                .ok_or_else(|| LabError::DataCorrupt("claimed session disappeared".into()))?;
        let live_risk = live_view.account_risk.ok_or_else(|| {
            LabError::BlockedEvidence("account risk projection is incomplete before send".into())
        })?;
        let activation_loss_selected =
            mode == AutomationSessionMode::Live && risk.activation_loss_limit_krw.is_some();
        // A risk-reducing exit keeps the freshness and order-loop guards but
        // is not refused by the loss or daily notional caps (see `exit_risk`).
        let loss_and_notional_waived = risk_reducing
            && (!live_risk.effective_loss.admission_blocked
                || protective_exit::loss_block_waived(
                    class,
                    &live_risk.effective_loss.block_reasons,
                ));
        if live_risk.balance.freshness != AutomationFreshness::Fresh
            || live_risk.feed.freshness != AutomationFreshness::Fresh
            || (!loss_and_notional_waived
                && live_risk
                    .risk
                    .daily_notional_used_krw
                    .is_none_or(|used| used > risk.max_daily_notional_krw))
            || live_risk.risk.open_order_count > risk.max_open_orders
            || live_risk
                .risk
                .orders_in_interval
                .is_none_or(|count| count > risk.max_orders_per_interval)
            || (!activation_loss_selected
                && !loss_and_notional_waived
                && live_risk
                    .risk
                    .daily_loss_used_krw
                    .is_none_or(|loss| !daily_loss_is_below_limit(loss, risk.max_daily_loss_krw)))
        {
            return Err(LabError::BlockedEvidence(
                "shared account risk limits or freshness changed before the order send claim"
                    .into(),
            ));
        }
        // The exposure cap never refuses a risk-reducing exit (see `exit_risk`).
        if !risk_reducing {
            let (_, _, reserved_bid_exposure) =
                reservation_totals_for_admission(&transaction, &row.1, request.market.base.code())?;
            let current_exposure = live_risk.risk.asset_exposure_krw.ok_or_else(|| {
                LabError::BlockedEvidence(
                    "current per-asset exposure is unknown before send".into(),
                )
            })?;
            let projected_exposure = match side {
                backcraft_contracts::AutomationSide::Bid => current_exposure
                    .get()
                    .checked_add(reserved_bid_exposure)
                    .ok_or_else(|| {
                        LabError::AccountingInvariant("reserved buy exposure overflow".into())
                    })?,
                backcraft_contracts::AutomationSide::Ask => {
                    let volume = match &request.order {
                        AutomationOrderKind::MarketSell { volume }
                        | AutomationOrderKind::Limit { volume, .. } => volume.get(),
                        AutomationOrderKind::MarketBuy { .. } => Decimal::ZERO,
                    };
                    let reduction =
                        volume.checked_mul(parse_decimal(&row.4)?).ok_or_else(|| {
                            LabError::AccountingInvariant("reserved sell exposure overflow".into())
                        })?;
                    current_exposure
                        .get()
                        .checked_sub(reduction.min(current_exposure.get()))
                        .and_then(|value| value.checked_add(reserved_bid_exposure))
                        .ok_or_else(|| {
                            LabError::AccountingInvariant("reserved sell exposure underflow".into())
                        })?
                }
            };
            if projected_exposure > risk.max_asset_exposure_krw.get() {
                return Err(LabError::BlockedEvidence(
                    "shared account asset exposure exceeds the frozen limit before send".into(),
                ));
            }
        }
        let fresh_rules_json = serde_json::to_string(fresh_rules).map_err(json_error)?;
        let changed = transaction
            .execute(
                "UPDATE automation_orders SET state='SUBMITTED_UNKNOWN',rules_snapshot_json=?1,updated_at_utc=?2 \
                 WHERE client_identifier=?3 AND state='RESERVED'",
                params![fresh_rules_json,now.to_rfc3339(), identifier.as_str()],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "order send claim lost its compare-and-swap".into(),
            ));
        }
        transaction
            .execute(
                "UPDATE automation_intents SET state='ORDER_SUBMITTED' WHERE intent_id=( \
                    SELECT intent_id FROM automation_orders WHERE client_identifier=?1) \
                 AND state='ORDER_RESERVED'",
                [identifier.as_str()],
            )
            .map_err(sql_error)?;
        insert_event(
            &transaction,
            &session_id,
            next_event_sequence(&transaction, &session_id)?,
            AutomationEventKind::OrderSendClaimed,
            now,
            serde_json::json!({"client_identifier":identifier,"outcome":"UNKNOWN_UNTIL_READBACK",
                "current_rules_digest":ContentHash::of_value(fresh_rules)?}),
        )?;
        let decision_mark = backcraft_contracts::PriceKrw::new(parse_decimal(&row.4)?)?;
        transaction.commit().map_err(sql_error)?;
        Ok(AutomationOrderDispatch {
            request,
            decision_mark,
        })
    }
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

fn session_window(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<(Option<UtcTimestamp>, Option<UtcTimestamp>), LabError> {
    let row = connection
        .query_row(
            "SELECT active_from_utc,active_until_utc FROM automation_session_windows \
             WHERE session_id=?1",
            [session_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?
        .unwrap_or_default();
    Ok((
        row.0
            .map(|at| UtcTimestamp::parse_rfc3339(&at))
            .transpose()?,
        row.1
            .map(|at| UtcTimestamp::parse_rfc3339(&at))
            .transpose()?,
    ))
}

fn request_action(write: &AutomationSessionWrite) -> (&RequestId, AutomationAction) {
    match write {
        AutomationSessionWrite::Start { request_id, .. } => (request_id, AutomationAction::Start),
        AutomationSessionWrite::Pause { request_id, .. } => (request_id, AutomationAction::Pause),
        AutomationSessionWrite::Resume { request_id, .. } => (request_id, AutomationAction::Resume),
        AutomationSessionWrite::Stop { request_id, .. } => (request_id, AutomationAction::Stop),
        AutomationSessionWrite::CancelOrder { request_id, .. } => {
            (request_id, AutomationAction::CancelOrder)
        }
        AutomationSessionWrite::RecordBaseline { request_id, .. } => {
            (request_id, AutomationAction::RecordBaseline)
        }
        AutomationSessionWrite::AcknowledgeAccountFlow { request_id, .. } => {
            (request_id, AutomationAction::AcknowledgeAccountFlow)
        }
        AutomationSessionWrite::SetWindow { request_id, .. } => {
            (request_id, AutomationAction::SetWindow)
        }
    }
}

fn request_digest(
    write: &AutomationSessionWrite,
    account_identity: Option<&str>,
) -> Result<ContentHash, LabError> {
    if matches!(write, AutomationSessionWrite::Start { .. }) {
        ContentHash::of_value(&(write, account_identity))
    } else {
        ContentHash::of_value(write)
    }
}

fn lifecycle_session_and_account(
    connection: &Connection,
    write: &AutomationSessionWrite,
) -> Result<
    (
        Option<backcraft_contracts::AutomationSessionId>,
        Option<String>,
    ),
    LabError,
> {
    let session_id = match write {
        AutomationSessionWrite::Start { .. } => return Ok((None, None)),
        AutomationSessionWrite::Pause { session_id, .. }
        | AutomationSessionWrite::Resume { session_id, .. }
        | AutomationSessionWrite::Stop { session_id, .. }
        | AutomationSessionWrite::CancelOrder { session_id, .. }
        | AutomationSessionWrite::RecordBaseline { session_id, .. }
        | AutomationSessionWrite::AcknowledgeAccountFlow { session_id, .. }
        | AutomationSessionWrite::SetWindow { session_id, .. } => session_id,
    };
    let account_identity = connection
        .query_row(
            "SELECT account_identity FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    Ok((
        account_identity.as_ref().map(|_| session_id.clone()),
        account_identity,
    ))
}

fn is_terminal_automation_rejection(error: &LabError) -> bool {
    matches!(
        error,
        LabError::InvalidConfig(_)
            | LabError::InsufficientWarmup(_)
            | LabError::DataGap(_)
            | LabError::InputHashMismatch(_)
            | LabError::BlockedEvidence(_)
            | LabError::CapacityExceeded(_)
            | LabError::Conflict(_)
            | LabError::UnverifiedMarketRules(_)
            | LabError::AccountingInvariant(_)
            | LabError::ContractParse(_)
            | LabError::Refused(_)
    )
}

fn validate_account_identity(mode: AutomationSessionMode, identity: &str) -> Result<(), LabError> {
    backcraft_contracts::validate_automation_account_identity(mode, identity)
}

fn load_automation_admission_session(
    transaction: &Transaction<'_>,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<AutomationAdmissionSessionRow, LabError> {
    transaction
        .query_row(
            "SELECT account_identity,mode,state,market,risk_json,last_finalized_candle_at_utc \
             FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |row| {
                Ok(AutomationAdmissionSessionRow {
                    account_identity: row.get(0)?,
                    mode: row.get(1)?,
                    state: row.get(2)?,
                    market: row.get(3)?,
                    risk_json: row.get(4)?,
                    last_finalized_candle_at: row.get(5)?,
                })
            },
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::InvalidConfig("unknown automation session".into()))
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

/// A LIVE session started before the exit guarantee was required is
/// exit-only: every BUY is refused, while its strategy exits and the
/// protective stop are still admitted. Checked at each BUY admission, so a
/// session admitted earlier never loses its way out.
fn ensure_live_entry_has_exit_guarantee(risk: &AutomationRiskPolicy) -> Result<(), LabError> {
    match missing_exit_guarantee(risk) {
        None => Ok(()),
        Some(detail) => Err(LabError::BlockedEvidence(format!(
            "LIVE_ENTRY_EXIT_GUARANTEE_MISSING: this LIVE session is exit-only; an entry {detail}"
        ))),
    }
}

/// `requires risk <missing fields>; approved values: ...`, or `None` when the
/// frozen risk has the hard stop and every entry book guard.
fn missing_exit_guarantee(risk: &AutomationRiskPolicy) -> Option<String> {
    let missing: Vec<&str> = [
        ("hard_stop_loss_bps", risk.hard_stop_loss_bps.is_none()),
        (
            "max_orderbook_age_seconds",
            risk.max_orderbook_age_seconds.is_none(),
        ),
        ("max_spread_bps", risk.max_spread_bps.is_none()),
        (
            "max_estimated_slippage_bps",
            risk.max_estimated_slippage_bps.is_none(),
        ),
    ]
    .into_iter()
    .filter_map(|(field, absent)| absent.then_some(field))
    .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "requires risk {}; approved values: hard_stop_loss_bps as the strategy's stop, max_orderbook_age_seconds 5, max_spread_bps 30, max_estimated_slippage_bps 30",
            missing.join(", ")
        )
    })
}

fn automation_admission_context(
    row: AutomationAdmissionSessionRow,
    class: AdmissionClass,
) -> Result<AutomationAdmissionContext, LabError> {
    let risk: AutomationRiskPolicy = serde_json::from_str(&row.risk_json).map_err(json_error)?;
    let mode = parse_mode(&row.mode)?;
    risk.validate_for_mode(mode)?;
    Ok(AutomationAdmissionContext {
        class,
        account_identity: row.account_identity,
        mode,
        state: parse_state(&row.state)?,
        market: MarketId::parse_upbit(&row.market)?,
        risk,
        last_finalized_candle_at: row
            .last_finalized_candle_at
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?,
    })
}

const ORDER_BOUNDS_REJECTION: &str =
    "order amount, fee reserve, or current venue minimum/maximum exceeds risk bounds";

fn validate_admission_market_rules(
    admission: &AutomationOrderAdmission,
    context: &AutomationAdmissionContext,
    now: UtcTimestamp,
) -> Result<backcraft_contracts::AutomationSide, LabError> {
    if admission.request.client_identifier
        != AutomationOrderIdentifier::from_intent(&admission.intent_id)
    {
        return Err(LabError::InputHashMismatch(
            "venue identifier is not derived from the durable strategy intent".into(),
        ));
    }
    // The protective class's exact scope (state and recovery reason) is
    // checked by `protective_exit`.
    let admitted = match context.class {
        AdmissionClass::Strategy => context.state == AutomationSessionState::Running,
        AdmissionClass::ProtectiveExitUnderFence => matches!(
            context.state,
            AutomationSessionState::NeedsReconciliation | AutomationSessionState::Paused
        ),
    };
    if !admitted {
        return Err(LabError::Conflict(
            "automation session is not running; no order was admitted".into(),
        ));
    }
    if admission.request.market != context.market || admission.rules.market != context.market.code()
    {
        return Err(LabError::InputHashMismatch(
            "order, rules, and frozen session market differ".into(),
        ));
    }
    if admission.rules.source_mode != context.mode
        || admission.rules.state != "active"
        || admission.rules.observed_at_utc > now
        || (now.0 - admission.rules.observed_at_utc.0).num_seconds()
            > i64::from(context.risk.max_balance_age_seconds)
    {
        return Err(LabError::UnverifiedMarketRules(
            "market rules are not current for this automation account".into(),
        ));
    }
    if admission.decision_time > now {
        return Err(LabError::DataCorrupt(
            "automation decision is future-dated".into(),
        ));
    }
    let side = admission.request.side;
    let fee_rate = match side {
        backcraft_contracts::AutomationSide::Bid => admission.rules.bid_fee,
        backcraft_contracts::AutomationSide::Ask => admission.rules.ask_fee,
    };
    if fee_rate < Decimal::ZERO || fee_rate > Decimal::new(1, 1) {
        return Err(LabError::UnverifiedMarketRules(
            "invalid current fee rate".into(),
        ));
    }
    let expected_fee = admission
        .requested_notional
        .get()
        .checked_mul(fee_rate)
        .ok_or_else(|| {
            LabError::AccountingInvariant("automation fee reserve exceeds decimal capacity".into())
        })?;
    if admission.fee_reserve.get() < expected_fee
        || admission.requested_notional.get() < min_total_for(&admission.rules, side)
        || admission.requested_notional.get() > admission.rules.max_total
    {
        return Err(LabError::Conflict(ORDER_BOUNDS_REJECTION.into()));
    }
    let order_type_supported = match (&admission.request.side, &admission.request.order) {
        (backcraft_contracts::AutomationSide::Bid, AutomationOrderKind::MarketBuy { .. }) => {
            admission
                .rules
                .bid_types
                .iter()
                .any(|value| value == "price")
        }
        (backcraft_contracts::AutomationSide::Ask, AutomationOrderKind::MarketSell { .. }) => {
            admission
                .rules
                .ask_types
                .iter()
                .any(|value| value == "market")
        }
        (backcraft_contracts::AutomationSide::Bid, AutomationOrderKind::Limit { .. }) => admission
            .rules
            .bid_types
            .iter()
            .any(|value| value == "limit"),
        (backcraft_contracts::AutomationSide::Ask, AutomationOrderKind::Limit { .. }) => admission
            .rules
            .ask_types
            .iter()
            .any(|value| value == "limit"),
        _ => false,
    };
    if !order_type_supported {
        return Err(LabError::UnverifiedMarketRules(
            "current market rule response does not support the requested order shape".into(),
        ));
    }
    Ok(side)
}

fn validate_admission_order_amounts(
    admission: &AutomationOrderAdmission,
    context: &AutomationAdmissionContext,
    side: backcraft_contracts::AutomationSide,
) -> Result<String, LabError> {
    let request_notional = match &admission.request.order {
        AutomationOrderKind::MarketBuy { budget } => budget.get(),
        AutomationOrderKind::MarketSell { volume } => volume
            .get()
            .checked_mul(admission.decision_mark.get())
            .ok_or_else(|| LabError::AccountingInvariant("market-sell notional overflow".into()))?,
        AutomationOrderKind::Limit { volume, price } => volume
            .get()
            .checked_mul(price.get())
            .ok_or_else(|| LabError::AccountingInvariant("limit-order notional overflow".into()))?,
    };
    if request_notional != admission.requested_notional.get()
        || (side == backcraft_contracts::AutomationSide::Bid
            && admission.quote_reserve.get()
                < admission
                    .requested_notional
                    .get()
                    .checked_add(admission.fee_reserve.get())
                    .ok_or_else(|| {
                        LabError::AccountingInvariant("quote reserve overflow".into())
                    })?)
        || (side == backcraft_contracts::AutomationSide::Ask
            && admission.quote_reserve.get() != Decimal::ZERO)
    {
        return Err(LabError::AccountingInvariant(
            "order notional or quote reservation differs from the typed order".into(),
        ));
    }
    if let AutomationOrderKind::Limit { price, .. } = &admission.request.order {
        let price_unit = match side {
            backcraft_contracts::AutomationSide::Bid => admission.rules.bid_price_unit,
            backcraft_contracts::AutomationSide::Ask => admission.rules.ask_price_unit,
        }
        .filter(|unit| *unit > Decimal::ZERO)
        .ok_or_else(|| {
            LabError::UnverifiedMarketRules(
                "current market rules have no verified limit price unit".into(),
            )
        })?;
        if price.get() % price_unit != Decimal::ZERO {
            return Err(LabError::UnverifiedMarketRules(
                "limit price does not align to the current verified price unit".into(),
            ));
        }
    }
    let expected_asset_currency = context.market.base.code().to_owned();
    if admission.asset_currency != expected_asset_currency
        || (side == backcraft_contracts::AutomationSide::Ask
            && match &admission.request.order {
                AutomationOrderKind::MarketSell { volume }
                | AutomationOrderKind::Limit { volume, .. } => *volume != admission.asset_reserve,
                AutomationOrderKind::MarketBuy { .. } => true,
            })
        || (side == backcraft_contracts::AutomationSide::Bid
            && admission.asset_reserve.get() != Decimal::ZERO)
    {
        return Err(LabError::AccountingInvariant(
            "reserved asset amount differs from the typed venue request".into(),
        ));
    }
    Ok(expected_asset_currency)
}

fn validate_pending_admission_intent(
    transaction: &Transaction<'_>,
    admission: &AutomationOrderAdmission,
    context: &AutomationAdmissionContext,
    terms: &AutomationAdmissionTerms,
) -> Result<(), LabError> {
    let intent_state = transaction
        .query_row(
            "SELECT state,session_id,action,decision_time_utc,evaluation_json,observation_id \
             FROM automation_intents WHERE intent_id=?1",
            [admission.intent_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::InvalidConfig("automation intent is not durable".into()))?;
    let expected_action = match terms.side {
        backcraft_contracts::AutomationSide::Bid => "BUY",
        backcraft_contracts::AutomationSide::Ask => "SELL",
    };
    let stored_evaluation: serde_json::Value =
        serde_json::from_str(&intent_state.4).map_err(json_error)?;
    if intent_state.0 != "PENDING"
        || intent_state.1 != admission.session_id.as_str()
        || intent_state.2 != expected_action
        || UtcTimestamp::parse_rfc3339(&intent_state.3)? != admission.decision_time
        || ContentHash::of_value(&stored_evaluation)?
            != ContentHash::of_value(&admission.evaluation_json)?
    {
        return Err(LabError::Conflict(
            "order economics do not match the exact pending strategy intent".into(),
        ));
    }
    let source = transaction
        .query_row(
            "SELECT close_time_utc,content_digest,candle_json FROM automation_candles \
             WHERE session_id=?1 AND observation_id=?2",
            params![admission.session_id.as_str(), intent_state.5],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::DataCorrupt("pending intent source candle is missing".into()))?;
    let source_close = UtcTimestamp::parse_rfc3339(&source.0)?;
    let source_observation: CandleObservation =
        serde_json::from_str(&source.2).map_err(json_error)?;
    if source_close != admission.decision_time
        || source_observation.id.as_str() != intent_state.5
        || source_observation.content_digest.as_str() != source.1
        || observation_digest(&source_observation.candle)? != source_observation.content_digest
        || source_observation.candle.close != admission.decision_mark
        || context.last_finalized_candle_at != Some(source_close)
    {
        return Err(LabError::DataCorrupt(
            "order decision mark or time differs from the latest durable source candle".into(),
        ));
    }
    Ok(())
}

fn load_account_reservation_facts(
    transaction: &Transaction<'_>,
    admission: &AutomationOrderAdmission,
    context: &AutomationAdmissionContext,
    terms: &AutomationAdmissionTerms,
    now: UtcTimestamp,
) -> Result<AutomationAccountReservationFacts, LabError> {
    let snapshot = transaction
        .query_row(
            "SELECT observed_at_utc,source_mode,balances_json FROM automation_account_snapshots \
             WHERE account_identity=?1 ORDER BY snapshot_sequence DESC LIMIT 1",
            [&context.account_identity],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::BlockedEvidence("fresh account snapshot is unavailable".into()))?;
    let observed_at = UtcTimestamp::parse_rfc3339(&snapshot.0)?;
    if parse_mode(&snapshot.1)? != context.mode
        || observed_at > now
        || (now.0 - observed_at.0).num_seconds() > i64::from(context.risk.max_balance_age_seconds)
    {
        return Err(LabError::BlockedEvidence(
            "account snapshot is stale or belongs to another venue mode".into(),
        ));
    }
    let balances: Vec<UpbitAccountBalance> =
        serde_json::from_str(&snapshot.2).map_err(json_error)?;
    match context.class {
        AdmissionClass::Strategy => validate_account_balance_ledger(
            transaction,
            &context.account_identity,
            observed_at,
            &balances,
        )?,
        AdmissionClass::ProtectiveExitUnderFence => protective_exit::ensure_base_reconciles(
            transaction,
            &context.account_identity,
            &context.market,
            observed_at,
            &balances,
        )?,
    }
    let quote_free = balances
        .iter()
        .find(|row| row.currency == "KRW")
        .map_or(Decimal::ZERO, |row| row.balance);
    let base_free = balances
        .iter()
        .find(|row| row.currency == terms.expected_asset_currency)
        .map_or(Decimal::ZERO, |row| row.balance);
    let (reserved_quote, reserved_base, reserved_bid_exposure) = reservation_totals_for_admission(
        transaction,
        &context.account_identity,
        &terms.expected_asset_currency,
    )?;
    if terms.side == backcraft_contracts::AutomationSide::Ask
        && base_free - reserved_base < admission.asset_reserve.get()
    {
        return Err(LabError::Conflict(
            "insufficient unreserved base asset for order".into(),
        ));
    }
    capital_allocation::verify_order_cash_and_inventory_in_tx(
        transaction,
        capital_allocation::OrderCashCheckInput {
            admission,
            account_identity: &context.account_identity,
            mode: context.mode,
            side: terms.side,
            snapshot_quote_free: quote_free,
            local_reserved_quote: reserved_quote,
            now,
        },
    )?;
    let risk_reducing = exit_risk::is_risk_reducing_order(
        transaction,
        &context.account_identity,
        &context.market,
        &admission.request,
        &balances,
    )?;
    if context.class == AdmissionClass::ProtectiveExitUnderFence && !risk_reducing {
        return Err(LabError::Conflict(
            "a protective exit must only move the position toward flat".into(),
        ));
    }
    Ok(AutomationAccountReservationFacts {
        reserved_bid_exposure,
        risk_reducing,
    })
}

fn load_admission_risk_projection(
    transaction: &Transaction<'_>,
    admission: &AutomationOrderAdmission,
    context: &AutomationAdmissionContext,
    reservations: &AutomationAccountReservationFacts,
    now: UtcTimestamp,
    live_execution_policy: LiveExecutionPolicy,
) -> Result<backcraft_contracts::AutomationAccountRiskProjection, LabError> {
    let view = load_view_with_policy(
        transaction,
        &admission.session_id,
        now,
        live_execution_policy,
    )?
    .ok_or_else(|| {
        LabError::DataCorrupt("automation session vanished during risk admission".into())
    })?;
    let projection = view
        .account_risk
        .ok_or_else(|| LabError::BlockedEvidence("account risk projection is incomplete".into()))?;
    if projection.risk.emergency_latched
        || (context.mode == AutomationSessionMode::Live
            && (!live_execution_policy.is_enabled() || !projection.risk.live_grant_active))
        || (projection.effective_loss.admission_blocked
            && !is_legacy_mock_daily_loss_block(context.mode, &projection)
            && !(reservations.risk_reducing
                && protective_exit::loss_block_waived(
                    context.class,
                    &projection.effective_loss.block_reasons,
                )))
    {
        return Err(LabError::BlockedEvidence(
            "durable emergency latch, live grant, or production effect gate blocks order admission"
                .into(),
        ));
    }
    let admission_blocked: bool = transaction
        .query_row(
            "SELECT order_admission_blocked FROM trading_control_state WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if context.mode == AutomationSessionMode::Live && admission_blocked {
        return Err(LabError::BlockedEvidence(
            "durable order-admission block is active".into(),
        ));
    }
    if projection.balance.freshness != AutomationFreshness::Fresh
        || projection.feed.freshness != AutomationFreshness::Fresh
    {
        return Err(LabError::BlockedEvidence(
            "fresh account balance and finalized feed are required for order admission".into(),
        ));
    }
    let unresolved: i64 = transaction
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE account_identity=?1 \
             AND state IN ('SUBMITTED_UNKNOWN','NEEDS_RECONCILIATION')",
            [&context.account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if unresolved != 0 {
        return Err(LabError::BlockedEvidence(
            "shared account has an order requiring identifier readback".into(),
        ));
    }
    Ok(projection)
}

#[allow(clippy::too_many_lines)] // Enforces account and strategy risk limits in one ordered non-reducing risk check.
fn validate_shared_order_risk(
    transaction: &Transaction<'_>,
    admission: &AutomationOrderAdmission,
    context: &AutomationAdmissionContext,
    terms: &AutomationAdmissionTerms,
    reservations: &AutomationAccountReservationFacts,
    projection: &backcraft_contracts::AutomationAccountRiskProjection,
) -> Result<(), LabError> {
    let risk = &context.risk;
    // Order-loop guards apply to every order, exits included.
    if projection.risk.open_order_count >= risk.max_open_orders
        || projection
            .risk
            .orders_in_interval
            .is_none_or(|count| count >= risk.max_orders_per_interval)
    {
        return Err(LabError::Conflict(
            "shared account open-order or interval limit exceeded".into(),
        ));
    }
    if reservations.risk_reducing {
        // Loss, notional and exposure caps never refuse an order that can only
        // move the position toward flat. Non-loss reference blocks were
        // already applied by `load_admission_risk_projection`.
        return Ok(());
    }
    if admission.requested_notional > risk.max_order_notional_krw {
        return Err(LabError::Conflict(ORDER_BOUNDS_REJECTION.into()));
    }
    let used_daily = projection
        .risk
        .daily_notional_used_krw
        .ok_or_else(|| LabError::BlockedEvidence("daily risk usage is unknown".into()))?;
    if used_daily
        .get()
        .checked_add(admission.requested_notional.get())
        .is_none_or(|value| value > risk.max_daily_notional_krw.get())
    {
        return Err(LabError::Conflict(
            "shared account daily notional limit exceeded".into(),
        ));
    }
    let effective_loss = &projection.effective_loss;
    if effective_loss.admission_blocked {
        if is_legacy_mock_daily_loss_block(context.mode, projection) {
            return Err(LabError::Conflict(
                "shared account daily-loss limit reached".into(),
            ));
        }
        return Err(LabError::BlockedEvidence(format!(
            "effective loss reference blocks order admission: {}",
            effective_loss.block_reasons.join("; ")
        )));
    }
    let loss_used = effective_loss.used_krw.ok_or_else(|| {
        LabError::BlockedEvidence("effective account loss usage is unknown".into())
    })?;
    let loss_limit = effective_loss.limit_krw.ok_or_else(|| {
        LabError::BlockedEvidence("effective account loss limit is unknown".into())
    })?;
    if !daily_loss_is_below_limit(loss_used, loss_limit) {
        return Err(LabError::Conflict(
            "shared account effective loss limit reached".into(),
        ));
    }
    let current_exposure = projection
        .risk
        .asset_exposure_krw
        .ok_or_else(|| LabError::BlockedEvidence("current per-asset exposure is unknown".into()))?;
    let projected_exposure = match terms.side {
        backcraft_contracts::AutomationSide::Bid => current_exposure
            .get()
            .checked_add(reservations.reserved_bid_exposure)
            .and_then(|value| value.checked_add(admission.requested_notional.get()))
            .ok_or_else(|| LabError::AccountingInvariant("asset exposure overflow".into()))?,
        backcraft_contracts::AutomationSide::Ask => {
            let sell_volume = match &admission.request.order {
                AutomationOrderKind::MarketSell { volume }
                | AutomationOrderKind::Limit { volume, .. } => volume.get(),
                AutomationOrderKind::MarketBuy { .. } => {
                    return Err(LabError::AccountingInvariant(
                        "ask exposure reduction has a buy request shape".into(),
                    ));
                }
            };
            let reducible = sell_volume
                .checked_mul(admission.decision_mark.get())
                .ok_or_else(|| LabError::AccountingInvariant("sell exposure overflow".into()))?;
            current_exposure
                .get()
                .checked_sub(reducible.min(current_exposure.get()))
                .and_then(|value| value.checked_add(reservations.reserved_bid_exposure))
                .ok_or_else(|| {
                    LabError::AccountingInvariant("sell exposure reduction underflow".into())
                })?
        }
    };
    if projected_exposure > risk.max_asset_exposure_krw.get() {
        return Err(LabError::Conflict(
            "shared account asset-exposure limit exceeded".into(),
        ));
    }
    capital_allocation::validate_capital_risk_limits_in_tx(
        transaction,
        capital_allocation::OrderCapitalLimitCheckInput {
            session_id: &admission.session_id,
            account_identity: &context.account_identity,
            mode: context.mode,
            risk,
            admission,
            used_daily_notional: used_daily.get(),
            account_loss_used: loss_used.get(),
            projected_account_exposure: projected_exposure,
        },
    )?;
    Ok(())
}

fn daily_loss_is_below_limit(loss: QuoteAmount, limit: QuoteAmount) -> bool {
    loss < limit
}

fn persist_order_reservation(
    transaction: &Transaction<'_>,
    admission: &AutomationOrderAdmission,
    context: &AutomationAdmissionContext,
    terms: &AutomationAdmissionTerms,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let order_json = serde_json::to_string(&admission.request).map_err(json_error)?;
    let rules_json = serde_json::to_string(&admission.rules).map_err(json_error)?;
    let zero = Decimal::ZERO.to_string();
    let reservation_asset_volume = admission.asset_reserve.get().to_string();
    let locked_currency = if terms.side == backcraft_contracts::AutomationSide::Bid {
        "KRW"
    } else {
        terms.expected_asset_currency.as_str()
    };
    transaction
        .execute(
            "INSERT INTO automation_orders(\
                 client_identifier,intent_id,session_id,account_identity,order_request_json,rules_snapshot_json,request_digest, \
                 market,side,state,requested_notional_krw,decision_mark_krw,reserve_quote_krw,reserve_asset, \
                 reserved_asset_volume,reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume, \
                 paid_fee_krw,locked_amount,locked_currency,trades_count,created_at_utc,updated_at_utc \
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'RESERVED',?10,?11,?12,?13,?14,?15,?15,?16,?16,?16,?16,?17,0,?18,?18)",
            params![
                admission.request.client_identifier.as_str(),
                admission.intent_id.as_str(),
                admission.session_id.as_str(),
                context.account_identity,
                order_json,
                rules_json,
                terms.request_digest.as_str(),
                context.market.code(),
                match terms.side {
                    backcraft_contracts::AutomationSide::Bid => "BID",
                    backcraft_contracts::AutomationSide::Ask => "ASK",
                },
                admission.requested_notional.get().to_string(),
                admission.decision_mark.get().to_string(),
                admission.quote_reserve.get().to_string(),
                terms.expected_asset_currency,
                reservation_asset_volume,
                admission.fee_reserve.get().to_string(),
                zero,
                locked_currency,
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    transaction
        .execute(
            "INSERT INTO automation_risk_reservations(\
                 client_identifier,account_identity,market,quote_reserved_krw,asset_reserved,asset_reserved_volume, \
                 order_notional_krw,order_day_utc,state,created_at_utc \
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'ACTIVE',?9)",
            params![
                admission.request.client_identifier.as_str(),
                context.account_identity,
                context.market.code(),
                admission.quote_reserve.get().to_string(),
                terms.expected_asset_currency,
                reservation_asset_volume,
                admission.requested_notional.get().to_string(),
                now.0.format("%Y-%m-%d").to_string(),
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    let intent_updated = transaction
        .execute(
            "UPDATE automation_intents SET state='ORDER_RESERVED' WHERE intent_id=?1 AND state='PENDING'",
            [admission.intent_id.as_str()],
        )
        .map_err(sql_error)?;
    if intent_updated != 1 {
        return Err(LabError::Conflict(
            "strategy intent changed during order reservation".into(),
        ));
    }
    let mut detail = serde_json::json!({
        "intent_id": admission.intent_id,
        "client_identifier": admission.request.client_identifier,
        "notional_krw": admission.requested_notional,
        "fee_reserve_krw": admission.fee_reserve,
        "rules_observed_at_utc": admission.rules.observed_at_utc,
        "rules_digest": ContentHash::of_value(&admission.rules)?,
    });
    if context.class == AdmissionClass::ProtectiveExitUnderFence {
        detail["admission_class"] = serde_json::json!("PROTECTIVE_EXIT_UNDER_FENCE");
    }
    insert_event(
        transaction,
        &admission.session_id,
        next_event_sequence(transaction, &admission.session_id)?,
        AutomationEventKind::OrderAdmitted,
        now,
        detail,
    )?;
    Ok(())
}

/// Whether a session has ended: no action applies to it any more, so it is
/// the only state that cannot be stopped.
const fn is_terminal_session_state(state: AutomationSessionState) -> bool {
    match state {
        AutomationSessionState::Stopped => true,
        AutomationSessionState::Running
        | AutomationSessionState::Paused
        | AutomationSessionState::NeedsReconciliation
        | AutomationSessionState::BlockedApproval
        | AutomationSessionState::Faulted => false,
    }
}

/// Stored names of the terminal session states, as a JSON array for SQL.
fn terminal_state_names_json() -> Result<String, LabError> {
    let names = [
        AutomationSessionState::Running,
        AutomationSessionState::Paused,
        AutomationSessionState::Stopped,
        AutomationSessionState::NeedsReconciliation,
        AutomationSessionState::BlockedApproval,
        AutomationSessionState::Faulted,
    ]
    .into_iter()
    .filter(|state| is_terminal_session_state(*state))
    .map(state_name)
    .collect::<Vec<_>>();
    serde_json::to_string(&names).map_err(json_error)
}

fn session_exists(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT 1 FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
        .map_err(sql_error)
}

fn next_event_sequence(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<u64, LabError> {
    let maximum: Option<i64> = connection
        .query_row(
            "SELECT MAX(sequence) FROM automation_session_events WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    from_sql_u64(maximum.unwrap_or(0))?
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("automation event sequence exhausted".into()))
}

#[allow(clippy::needless_pass_by_value)] // Call sites build an owned JSON event which this transaction serializes synchronously.
fn insert_event(
    transaction: &Transaction<'_>,
    session_id: &backcraft_contracts::AutomationSessionId,
    sequence: u64,
    kind: AutomationEventKind,
    at: UtcTimestamp,
    detail: serde_json::Value,
) -> Result<(), LabError> {
    transaction
        .execute(
            "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
             VALUES (?1,?2,?3,?4,?5)",
            params![
                session_id.as_str(),
                to_sql_u64(sequence)?,
                event_name(kind),
                at.to_rfc3339(),
                serde_json::to_string(&detail).map_err(json_error)?,
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

/// Fence a RUNNING session, or one in restart replay, for `reason`; any other
/// session is left as it is. The restart cause is kept after the new one
/// (`"NEW: after OLD"`) until the session is resolved. Release and restart
/// replay match the whole reason exactly, and none of them names a cause
/// passed here, so a combined reason is released exactly when the new cause
/// alone would have been; leading with the new cause keeps the
/// `RECOVERY:HEAD` an operator sees the same. A session held for another
/// reason (an account flow, an order readback) keeps it: combining onto it
/// would leave a reason no release path matches.
fn set_automation_recovery(
    transaction: &Transaction<'_>,
    session_id: &backcraft_contracts::AutomationSessionId,
    reason: &str,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let changed = transaction
        .execute(
            "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION',\
             recovery_reason=CASE WHEN state='NEEDS_RECONCILIATION' AND recovery_reason<>?1 \
               THEN ?1 || ': after ' || recovery_reason ELSE ?1 END,\
             updated_at_utc=?2 \
             WHERE session_id=?3 AND (state='RUNNING' OR (state='PAUSED' AND recovery_reason IS NULL) \
               OR (state='NEEDS_RECONCILIATION' \
               AND recovery_reason='PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK'))",
            params![reason, now.to_rfc3339(), session_id.as_str()],
        )
        .map_err(sql_error)?;
    if changed > 0 {
        insert_event(
            transaction,
            session_id,
            next_event_sequence(transaction, session_id)?,
            AutomationEventKind::NeedsReconciliation,
            now,
            serde_json::json!({"reason":reason}),
        )?;
    }
    Ok(())
}

fn insert_request(
    transaction: &Transaction<'_>,
    request_id: &RequestId,
    session_id: &backcraft_contracts::AutomationSessionId,
    action: AutomationAction,
    digest: &ContentHash,
    response: &AutomationSessionCommandResponse,
    _now: UtcTimestamp,
) -> Result<(), LabError> {
    let changed = transaction
        .execute(
            "UPDATE automation_session_requests SET session_id=?1,state='APPLIED', \
                 response_json=?2,reason=NULL WHERE request_id=?3 AND action=?4 \
                 AND payload_digest=?5 AND state='PENDING'",
            params![
                session_id.as_str(),
                serde_json::to_string(response).map_err(json_error)?,
                request_id.as_str(),
                action_name(action),
                digest.as_str(),
            ],
        )
        .map_err(sql_error)?;
    if changed != 1 {
        return Err(LabError::OutcomeUnknown(
            "automation command response did not finalize its durable request".into(),
        ));
    }
    Ok(())
}

fn latest_account_market_mark_with_time(
    connection: &Connection,
    account_identity: &str,
    market: &MarketId,
    now: UtcTimestamp,
    max_age_seconds: u32,
) -> Result<CandleObservation, LabError> {
    let (raw_id, raw_digest, raw_close, json) = connection
        .query_row(
            "SELECT c.observation_id,c.content_digest,c.close_time_utc,c.candle_json FROM automation_candles c \
             JOIN automation_sessions s USING(session_id) \
             WHERE s.account_identity=?1 AND s.market=?2 AND c.close_time_utc<=?3 \
             ORDER BY c.close_time_utc DESC,s.session_id ASC LIMIT 1",
            params![account_identity, market.code(), now.to_rfc3339()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                       row.get::<_, String>(2)?, row.get::<_, String>(3)?)),
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| {
            LabError::BlockedEvidence(format!("no current mark for {}", market.code()))
        })?;
    let observation: CandleObservation = serde_json::from_str(&json).map_err(json_error)?;
    if observation.id.as_str() != raw_id
        || observation.content_digest.as_str() != raw_digest
        || observation.content_digest != observation_digest(&observation.candle)?
        || observation.candle.market != market.code()
        || observation.candle.close_time_utc != UtcTimestamp::parse_rfc3339(&raw_close)?
        || !observation.candle.completed
    {
        return Err(LabError::DataCorrupt(
            "automation account mark identity mismatch".into(),
        ));
    }
    let age = (now.0 - observation.candle.close_time_utc.0).num_seconds();
    if observation.candle.close_time_utc > now || age < 0 || age > i64::from(max_age_seconds) {
        return Err(LabError::BlockedEvidence(format!(
            "stale mark for {}",
            market.code()
        )));
    }
    Ok(observation)
}

fn load_view(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    now: UtcTimestamp,
) -> Result<Option<AutomationSessionView>, LabError> {
    load_view_with_policy(connection, session_id, now, LiveExecutionPolicy::Disabled)
}

#[allow(clippy::too_many_lines)] // This read projection assembles one coherent session snapshot from durable sources.
fn load_view_with_policy(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    now: UtcTimestamp,
    live_execution_policy: LiveExecutionPolicy,
) -> Result<Option<AutomationSessionView>, LabError> {
    let row = connection
        .query_row(
            "SELECT mode,account_identity,state,sequence,policy_ref_json,market,decision_interval,risk_json, \
                    created_at_utc,updated_at_utc,last_finalized_candle_at_utc, \
                    last_feed_received_at_utc,last_balance_observed_at_utc,recovery_reason, \
                    active_from_utc,active_until_utc \
             FROM automation_sessions LEFT JOIN automation_session_windows USING(session_id) \
             WHERE session_id=?1",
            [session_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, Option<String>>(12)?,
                    row.get::<_, Option<String>>(13)?,
                    row.get::<_, Option<String>>(14)?,
                    row.get::<_, Option<String>>(15)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mode = parse_mode(&row.0)?;
    let projection_live_execution_policy = if mode == AutomationSessionMode::Live
        && live_execution_policy.is_enabled()
    {
        let runtime_control: Option<(bool, bool)> = connection
            .query_row(
                "SELECT available,live_trading_enabled FROM live_order_control_state WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        if runtime_control.is_some_and(|(available, enabled)| available && !enabled) {
            LiveExecutionPolicy::Disabled
        } else {
            live_execution_policy
        }
    } else {
        live_execution_policy
    };
    let account_identity = row.1.clone();
    let state = parse_state(&row.2)?;
    let policy_ref: PolicyRevisionRef = serde_json::from_str(&row.4).map_err(json_error)?;
    let market = MarketId::parse_upbit(&row.5)?;
    let decision_interval = parse_interval(&row.6)?;
    let risk: AutomationRiskPolicy = serde_json::from_str(&row.7).map_err(json_error)?;
    risk.validate_for_mode(mode)?;
    let unresolved = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1 \
             AND state NOT IN ('FILLED','CANCELLED','REJECTED')",
            [session_id.as_str()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(sql_error)?;
    let fills = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_fills WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(sql_error)?;
    let last_finalized = row
        .10
        .map(|value| UtcTimestamp::parse_rfc3339(&value))
        .transpose()?;
    let feed_received = row
        .11
        .map(|value| UtcTimestamp::parse_rfc3339(&value))
        .transpose()?;
    let last_balance = latest_balance_times(connection, &account_identity)?
        .map(|(observed, _)| observed)
        .or(row
            .12
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?);
    let unresolved_order_count = u32::try_from(unresolved)
        .map_err(|_| LabError::DataCorrupt("negative automation unresolved order count".into()))?;
    let fill_count = u64::try_from(fills)
        .map_err(|_| LabError::DataCorrupt("negative automation fill count".into()))?;
    let created_at_utc = UtcTimestamp::parse_rfc3339(&row.8)?;
    let updated_at_utc = UtcTimestamp::parse_rfc3339(&row.9)?;
    let account_risk = load_account_risk_projection(
        connection,
        AccountRiskProjectionInput {
            session_id,
            account_identity: &account_identity,
            mode,
            session_state: state,
            recovery_reason: row.13.as_deref(),
            market: &market,
            interval: decision_interval,
            risk: &risk,
            feed_close: last_finalized,
            feed_received,
            now,
            live_execution_policy: projection_live_execution_policy,
        },
    )?;
    let protection = if let Some(base_qty) = account_risk.balance.base_total
        && base_qty.get() > Decimal::ZERO
    {
        match account_market_episode(connection, &account_identity, &market, base_qty.get()) {
            Ok(episode) => {
                let mark = latest_account_market_mark_with_time(
                    connection,
                    &account_identity,
                    &market,
                    now,
                    risk.max_feed_age_seconds,
                )
                .ok()
                .map(|bar| bar.candle.close);
                let mut protection = episode.protection(risk.hard_stop_loss_bps, mark)?;
                // Active while the stop is judged: RUNNING, or held with the
                // protective exit still in scope (`protective_exit`). Entry
                // eligibility is read from the session state, never from this.
                protection.protection_active &= state == AutomationSessionState::Running
                    || protective_exit::in_protective_scope(mode, &row.2, row.13.as_deref());
                Some(protection)
            }
            Err(LabError::Conflict(_)) => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let releasable_quantity = if mode == AutomationSessionMode::Live {
        Some(AssetQuantity::new(
            account_flow::session_releasable_quantity(
                connection,
                &account_identity,
                &market,
                session_id.as_str(),
            )?,
        )?)
    } else {
        None
    };
    let approval_id = adoption_approval::load_session_approval_id_in_tx(connection, session_id)?;
    Ok(Some(AutomationSessionView {
        session_id: session_id.clone(),
        mode,
        state,
        account_identity,
        sequence: from_sql_u64(row.3)?,
        policy_ref,
        market,
        decision_interval,
        risk,
        created_at_utc,
        updated_at_utc,
        last_finalized_candle_at: last_finalized,
        last_balance_observed_at: last_balance,
        unresolved_order_count,
        fill_count,
        recovery_reason: row.13,
        account_risk: Some(account_risk),
        protection,
        releasable_quantity,
        active_from: row
            .14
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?,
        active_until: row
            .15
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?,
        approval_id,
    }))
}

/// Reconcile every current currency total against the durable account reference
/// plus unique fills and cumulative fees. This catches manual deposits,
/// withdrawals, or trades before either policy evaluation or order admission.
const ACCOUNT_FLOW_RECONCILIATION_REASON: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";

/// Fenced states that still save finalized candles, never trading on them: a
/// user pause (so the session can be resumed and its hard stop can arm, also
/// when paused under the account-flow fence), restart readback replay, an
/// unexplained account flow (so the acknowledgement finds a fresh mark for
/// the coins it values), and an order readback (which clears only against a
/// fresh mark).
fn records_candles_while_fenced(state: &str, recovery_reason: Option<&str>) -> bool {
    state == "RUNNING"
        || (state == "PAUSED"
            && matches!(
                recovery_reason,
                None | Some(
                    "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK"
                        | ACCOUNT_FLOW_RECONCILIATION_REASON
                )
            ))
        || (state == "NEEDS_RECONCILIATION"
            && matches!(
                recovery_reason,
                Some(
                    "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK"
                        | "ORDER_READBACK_REQUIRED"
                        | ACCOUNT_FLOW_RECONCILIATION_REASON
                )
            ))
}

fn is_legacy_mock_daily_loss_block(
    mode: AutomationSessionMode,
    projection: &backcraft_contracts::AutomationAccountRiskProjection,
) -> bool {
    mode == AutomationSessionMode::Mock
        && projection.effective_loss.block_reasons.len() == 1
        && projection.effective_loss.block_reasons[0] == "DAILY_LOSS_LIMIT_REACHED"
}

fn freshness(
    observed: Option<UtcTimestamp>,
    max_age_seconds: u32,
    now: UtcTimestamp,
) -> AutomationFreshness {
    let Some(observed) = observed else {
        return AutomationFreshness::Unavailable;
    };
    let age_seconds = (now.0 - observed.0).num_seconds();
    if age_seconds < 0 {
        return AutomationFreshness::Unavailable;
    }
    if age_seconds > i64::from(max_age_seconds) {
        AutomationFreshness::Stale
    } else if age_seconds.saturating_mul(2) > i64::from(max_age_seconds) {
        AutomationFreshness::Delayed
    } else {
        AutomationFreshness::Fresh
    }
}

fn latest_balance_times(
    connection: &Connection,
    account_identity: &str,
) -> Result<Option<(UtcTimestamp, UtcTimestamp)>, LabError> {
    let row = connection
        .query_row(
            "SELECT observed_at_utc,created_at_utc FROM automation_account_snapshots \
             WHERE account_identity=?1 ORDER BY snapshot_sequence DESC LIMIT 1",
            [account_identity],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_error)?;
    row.map(|(observed, received)| {
        Ok((
            UtcTimestamp::parse_rfc3339(&observed)?,
            UtcTimestamp::parse_rfc3339(&received)?,
        ))
    })
    .transpose()
}

fn min_total_for(
    rules: &VerifiedMarketRules,
    side: backcraft_contracts::AutomationSide,
) -> Decimal {
    match side {
        backcraft_contracts::AutomationSide::Bid => rules.bid_min_total,
        backcraft_contracts::AutomationSide::Ask => rules.ask_min_total,
    }
}

fn reservation_totals_for_admission(
    transaction: &Connection,
    account_identity: &str,
    base_currency: &str,
) -> Result<(Decimal, Decimal, Decimal), LabError> {
    let mut statement = transaction
        .prepare(
            "SELECT o.side,o.state,o.market,o.requested_notional_krw, \
                    r.quote_reserved_krw,r.asset_reserved,r.asset_reserved_volume \
             FROM automation_risk_reservations r JOIN automation_orders o USING(client_identifier) \
             WHERE r.account_identity=?1 AND r.state='ACTIVE'",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([account_identity], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
            ))
        })
        .map_err(sql_error)?;
    let rows = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
    let mut unsubmitted_quote = Decimal::ZERO;
    let mut unsubmitted_asset = Decimal::ZERO;
    let mut pending_bid_exposure = Decimal::ZERO;
    for (side, state, market, notional, quote, asset, asset_volume) in rows {
        if side == "BID" {
            unsubmitted_quote = checked_sum(unsubmitted_quote, parse_decimal(&quote)?)?;
        }
        if state == "RESERVED" && side == "ASK" && asset == base_currency {
            unsubmitted_asset = checked_sum(unsubmitted_asset, parse_decimal(&asset_volume)?)?;
        }
        if side == "BID" && market == format!("KRW-{base_currency}") {
            pending_bid_exposure = checked_sum(pending_bid_exposure, parse_decimal(&notional)?)?;
        }
    }
    Ok((unsubmitted_quote, unsubmitted_asset, pending_bid_exposure))
}

fn checked_sum(left: Decimal, right: Decimal) -> Result<Decimal, LabError> {
    left.checked_add(right)
        .ok_or_else(|| LabError::AccountingInvariant("automation risk sum overflow".into()))
}

#[cfg(test)]
mod account_flow_tests;
mod admission_deferred;
#[cfg(test)]
mod admission_deferred_tests;
mod candle_gap;
#[cfg(test)]
mod candle_gap_tests;
mod decision_preparation;
mod exit_risk;
#[cfg(test)]
mod exit_risk_tests;
#[cfg(test)]
mod live_entry_guarantee_tests;
#[cfg(test)]
mod protective_exit_tests;
#[cfg(test)]
mod terminal_state_tests;

#[cfg(test)]
mod tests;

fn reject_reserved_orders_for_session(
    transaction: &Transaction<'_>,
    session_id: &backcraft_contracts::AutomationSessionId,
    reason: &str,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let mut statement = transaction
        .prepare(
            "SELECT client_identifier FROM automation_orders \
             WHERE session_id=?1 AND state='RESERVED' ORDER BY created_at_utc,client_identifier",
        )
        .map_err(sql_error)?;
    let identifiers = statement
        .query_map([session_id.as_str()], |row| row.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    drop(statement);
    for raw_identifier in identifiers {
        let identifier = AutomationOrderIdentifier::new(raw_identifier)?;
        reject_reserved_order_in_transaction(transaction, session_id, &identifier, reason, now)?;
    }
    Ok(())
}

fn reject_pending_intent_in_transaction(
    transaction: &Transaction<'_>,
    intent_id: &backcraft_contracts::AutomationIntentId,
    reason: &str,
    now: UtcTimestamp,
) -> Result<bool, LabError> {
    let session_id: String = transaction
        .query_row(
            "SELECT session_id FROM automation_intents WHERE intent_id=?1",
            [intent_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::InvalidConfig("unknown automation intent".into()))?;
    let changed = transaction
        .execute(
            "UPDATE automation_intents SET state='REJECTED' WHERE intent_id=?1 AND state='PENDING'",
            [intent_id.as_str()],
        )
        .map_err(sql_error)?;
    if changed == 1 {
        let session_id = backcraft_contracts::AutomationSessionId::new(session_id)?;
        let sequence = next_event_sequence(transaction, &session_id)?;
        insert_event(
            transaction,
            &session_id,
            sequence,
            AutomationEventKind::IntentRejected,
            now,
            serde_json::json!({"intent_id":intent_id,"reason":reason}),
        )?;
    }
    Ok(changed == 1)
}

pub(super) fn reject_unsent_live_work_in_control_transaction(
    transaction: &Transaction<'_>,
    reason: &str,
    now: UtcTimestamp,
    limit: usize,
) -> Result<usize, LabError> {
    if reason.is_empty() || reason.len() > 2_048 || !(1..=64).contains(&limit) {
        return Err(LabError::InvalidConfig(
            "live-order reserved rejection exceeds bounds".into(),
        ));
    }
    let limit = i64::try_from(limit).map_err(|_| {
        LabError::InvalidConfig("order rejection batch exceeds SQLite bounds".into())
    })?;
    let mut statement = transaction
        .prepare(
            "SELECT o.session_id,o.client_identifier FROM automation_orders o \
             JOIN automation_sessions s USING(session_id) \
             WHERE o.state='RESERVED' AND s.mode='LIVE' \
             ORDER BY o.created_at_utc,o.client_identifier LIMIT ?1",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([limit], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    drop(statement);
    let mut rejected = 0;
    for (session, raw_identifier) in rows {
        let session_id = backcraft_contracts::AutomationSessionId::new(session)?;
        let identifier = AutomationOrderIdentifier::new(raw_identifier)?;
        if reject_reserved_order_in_transaction(transaction, &session_id, &identifier, reason, now)?
        {
            rejected += 1;
        }
    }
    let remaining = limit
        - i64::try_from(rejected)
            .map_err(|_| LabError::Internal("rejection batch count overflow".into()))?;
    if remaining > 0 {
        let mut statement = transaction.prepare(
            "SELECT i.intent_id FROM automation_intents i JOIN automation_sessions s USING(session_id) \
             WHERE i.state='PENDING' AND s.mode='LIVE' ORDER BY i.created_at_utc,i.intent_id LIMIT ?1"
        ).map_err(sql_error)?;
        let pending = statement
            .query_map([remaining], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        drop(statement);
        for raw_intent in pending {
            let intent_id = backcraft_contracts::AutomationIntentId::new(raw_intent)?;
            if reject_pending_intent_in_transaction(transaction, &intent_id, reason, now)? {
                rejected += 1;
            }
        }
    }
    Ok(rejected)
}

fn reject_reserved_order_in_transaction(
    transaction: &Transaction<'_>,
    session_id: &backcraft_contracts::AutomationSessionId,
    identifier: &AutomationOrderIdentifier,
    reason: &str,
    now: UtcTimestamp,
) -> Result<bool, LabError> {
    let intent_id = transaction
        .query_row(
            "SELECT intent_id FROM automation_orders \
             WHERE client_identifier=?1 AND session_id=?2 AND state='RESERVED'",
            params![identifier.as_str(), session_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    let Some(intent_id) = intent_id else {
        return Ok(false);
    };
    let detail_json = serde_json::to_string(&serde_json::json!({
        "reason": reason,
        "pre_send": true,
    }))
    .map_err(json_error)?;
    let rejected = transaction
        .execute(
            "UPDATE automation_orders SET state='REJECTED',detail_json=?1,updated_at_utc=?2 \
             WHERE client_identifier=?3 AND session_id=?4 AND state='RESERVED'",
            params![
                detail_json,
                now.to_rfc3339(),
                identifier.as_str(),
                session_id.as_str()
            ],
        )
        .map_err(sql_error)?;
    if rejected != 1 {
        return Ok(false);
    }
    let released = transaction
        .execute(
            "UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc=?1 \
             WHERE client_identifier=?2 AND state='ACTIVE'",
            params![now.to_rfc3339(), identifier.as_str()],
        )
        .map_err(sql_error)?;
    if released != 1 {
        return Err(LabError::DataCorrupt(
            "pre-send rejected order has no unique active risk reservation".into(),
        ));
    }
    let intent_rejected = transaction
        .execute(
            "UPDATE automation_intents SET state='REJECTED' \
             WHERE intent_id=?1 AND state='ORDER_RESERVED'",
            [&intent_id],
        )
        .map_err(sql_error)?;
    if intent_rejected != 1 {
        return Err(LabError::DataCorrupt(
            "pre-send rejected order has no reserved strategy intent".into(),
        ));
    }
    insert_event(
        transaction,
        session_id,
        next_event_sequence(transaction, session_id)?,
        AutomationEventKind::IntentRejected,
        now,
        serde_json::json!({
            "intent_id": intent_id,
            "client_identifier": identifier,
            "reason": reason,
            "pre_send": true,
        }),
    )?;
    Ok(true)
}

fn ensure_live_order_control_enabled(connection: &Connection) -> Result<(), LabError> {
    let (available, enabled): (bool, bool) = connection
        .query_row(
            "SELECT available,live_trading_enabled FROM live_order_control_state WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sql_error)?;
    if available && !enabled {
        return Err(LabError::BlockedEvidence(
            "LIVE_ORDER_SENDING_DISABLED".into(),
        ));
    }
    Ok(())
}

fn ensure_live_account_identity_history(
    transaction: &Transaction<'_>,
    account_identity: &str,
) -> Result<(), LabError> {
    let rotated: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_sessions \
             WHERE mode='LIVE' AND account_identity!=?1)",
            [account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if rotated {
        return Err(LabError::BlockedEvidence(
            "live credential fingerprint changed; explicit account rebind is required".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct AdmissionBlockCheckInput<'a> {
    account_identity: &'a str,
    mode: AutomationSessionMode,
    session_state: AutomationSessionState,
    recovery_reason: Option<&'a str>,
    emergency_latched: bool,
    order_admission_blocked: bool,
    live_grant_active: bool,
    live_execution_policy: LiveExecutionPolicy,
    balance_freshness: AutomationFreshness,
    feed_freshness: AutomationFreshness,
    effective_loss: &'a AutomationEffectiveLossProjection,
    asset_exposure: Option<QuoteAmount>,
}

fn compute_admission_block_reasons(
    connection: &Connection,
    input: AdmissionBlockCheckInput<'_>,
) -> Result<Vec<String>, LabError> {
    let mut reasons = Vec::new();
    if input.session_state != AutomationSessionState::Running {
        reasons.push("SESSION_NOT_RUNNING".into());
    }
    if let Some(reason) = input.recovery_reason {
        reasons.push(format!("RECOVERY:{reason}"));
    }
    if input.emergency_latched {
        reasons.push("EMERGENCY_STOP_LATCHED".into());
    }
    if input.mode == AutomationSessionMode::Live && input.order_admission_blocked {
        reasons.push("ORDER_ADMISSION_BLOCKED".into());
    }
    if input.mode == AutomationSessionMode::Live {
        if !input.live_execution_policy.is_enabled() {
            reasons.push("LIVE_TRADING_DISABLED".into());
        }
        if !input.live_grant_active {
            reasons.push("LIVE_GRANT_INACTIVE".into());
        }
    }
    reasons.extend(input.effective_loss.block_reasons.iter().cloned());
    let unresolved: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE account_identity=?1 \
             AND state IN ('SUBMITTED_UNKNOWN','NEEDS_RECONCILIATION')",
            [input.account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if unresolved > 0 {
        reasons.push("UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED".into());
    }
    if input.balance_freshness != AutomationFreshness::Fresh {
        reasons.push(format!(
            "BALANCE_SNAPSHOT_NOT_FRESH:{:?}",
            input.balance_freshness
        ));
    }
    if input.feed_freshness != AutomationFreshness::Fresh {
        reasons.push(format!(
            "FINALIZED_FEED_NOT_FRESH:{:?}",
            input.feed_freshness
        ));
    }
    if input.asset_exposure.is_none() {
        reasons.push("ASSET_EXPOSURE_UNKNOWN".into());
    }
    Ok(reasons)
}
