//! Durable strategy-automation lifecycle, risk reservations, and venue ledger.

use super::super::{Store, json_error, sql_error};
#[cfg(test)]
use backcraft_contracts::{
    AssetQuantity, AutomationAccountDayBaselineInput, AutomationAccountDayBaselineStatus,
    AutomationActivationReferenceSource, AutomationBaselineSource,
    AutomationBaselineVerificationState, AutomationIntentId, AutomationLossReferenceBasis,
    AutomationOrderKind, AutomationOrderRequest, AutomationOrderState, CandleObservation, MarketId,
    ObservationId, PolicyRevisionRef, observation_digest,
};
use backcraft_contracts::{
    AutomationAction, AutomationActivationValuationState, AutomationCommandOutcome,
    AutomationEffectiveLossProjection, AutomationEventKind, AutomationFreshness,
    AutomationOrderIdentifier, AutomationOrderView, AutomationRiskPolicy,
    AutomationSessionCommandResponse, AutomationSessionMode, AutomationSessionReceipt,
    AutomationSessionRequestReadback, AutomationSessionState, AutomationSessionView,
    AutomationSessionWrite, ContentHash, FrozenPolicyRevision, LabError, QuoteAmount, RequestId,
    UtcTimestamp,
};
use backcraft_engine::automation::VerifiedMarketRules;
#[cfg(test)]
use backcraft_engine::automation::{
    AutomationDueSessionCursor, AutomationDueSessionPage, AutomationOrderAdmission,
    AutomationOrderDispatch,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
#[cfg(test)]
use backcraft_upbit::upbit::client::UpbitOrderDetail;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use rust_decimal::Decimal;

mod account_flow;
mod account_position;
mod account_risk;
mod account_snapshot;
mod admission;
pub(crate) mod adoption_approval;
mod balance_ledger;
pub(crate) mod capital_allocation;
#[cfg(test)]
mod capital_allocation_tests;
mod codec;
mod day_baseline;
mod debrief_equity;
mod debrief_receipts;
mod decision;
mod lifecycle;
mod live_activation;
mod mock_venue;
mod order_cancel;
mod order_view;
mod protection;
mod protective_exit;
mod query;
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
use account_risk::{daily_notional_used, sum_decimal_strings};
pub use account_snapshot::{AccountReadOutcome, AccountReadRequest};
use account_snapshot::{
    AccountSnapshotRead, AccountSnapshotSettlement, insert_account_snapshot,
    settle_account_snapshot,
};
pub use admission::{ACCOUNT_ORDER_UNRESOLVED_REASON, ClaimedOrderRejection};
pub use balance_ledger::{
    ACCOUNT_SNAPSHOT_PREDATES_FEE_REASON, ACCOUNT_SNAPSHOT_PREDATES_FILL_REASON,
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
    AutomaticMockDayBaseline, LiveDayBaselineCapture, account_day_baseline_exists,
    account_day_baseline_if_trustworthy, account_day_exists, account_day_has_recorded_activity,
    account_has_any_day_baseline, account_has_nonterminal_orders, evaluate_and_persist_baseline,
    insert_automatic_mock_day_baseline, load_account_day_baseline_view,
    load_legacy_mock_baseline_view, try_capture_live_day_baseline,
};
pub use decision::{
    INTRABAR_PROTECTION_MARKER, TACTICAL_ORDER_MARKER, is_intrabar_or_tactical_evaluation,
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
use query::{latest_account_market_mark_with_time, load_view, load_view_with_policy};

const MAX_AUTOMATION_SESSIONS: u32 = 20;
const MAX_AUTOMATION_PAGE: u32 = 100;

pub(crate) type AutomationSessionStopFacts =
    (Vec<AutomationOrderView>, Option<Decimal>, Option<Decimal>);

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
            AutomationSessionWrite::TacticalOrder { .. } => Err(LabError::Internal(
                "automation tactical_order requires fresh account and orderbook reads".into(),
            )),
        }
    }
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
        AutomationSessionWrite::TacticalOrder { request_id, .. } => {
            (request_id, AutomationAction::TacticalOrder)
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
        | AutomationSessionWrite::SetWindow { session_id, .. }
        | AutomationSessionWrite::TacticalOrder { session_id, .. } => session_id,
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

fn daily_loss_is_below_limit(loss: QuoteAmount, limit: QuoteAmount) -> bool {
    loss < limit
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

/// Reconcile every current currency total against the durable account reference
/// plus unique fills and cumulative fees. This catches manual deposits,
/// withdrawals, or trades before either policy evaluation or order admission.
const ACCOUNT_FLOW_RECONCILIATION_REASON: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";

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
