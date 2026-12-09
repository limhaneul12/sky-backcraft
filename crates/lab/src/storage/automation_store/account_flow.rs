//! Operator acknowledgements of external KRW cash flows on a LIVE account.
//!
//! A deposit or withdrawal makes the account read diverge from the activation
//! reference plus durable fills and fees, which fences every LIVE session on
//! the account. The operator can explain exactly that KRW difference. The
//! activation reference row is never rewritten: the ledger check and the
//! activation loss guard add the append-only acknowledgements to it.
//!
//! Applicability follows recording order: an acknowledgement belongs to the
//! account read it was computed from (`snapshot_sequence`) and to every read
//! recorded after it, never to a read recorded before it.

use super::{
    AccountLedgerComparison, AccountSnapshotRead, AccountSnapshotSettlement,
    AutomationActivationValuationState, AutomationCommandOutcome, AutomationEventKind,
    AutomationSessionCommandResponse, AutomationSessionMode, AutomationSessionReceipt,
    AutomationSessionState, AutomationSessionWrite, Connection, ContentHash, Decimal, LabError,
    LiveExecutionPolicy, RequestId, Store, StoredLiveActivationReference, Transaction,
    UpbitAccountBalance, UtcTimestamp, account_has_nonterminal_orders,
    compare_account_balance_ledger, from_sql_u64, insert_account_snapshot, insert_event,
    insert_request, is_terminal_automation_rejection, load_live_activation_reference,
    load_view_with_policy, next_event_sequence, params, parse_state,
    reject_reserved_orders_for_session, request_action, request_digest, settle_account_snapshot,
    sql_error, to_sql_u64,
};
use crate::contracts::{
    ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION, AutomationAccountFlowAcknowledgementView,
    AutomationAccountFlowAffectedSession, AutomationAccountFlowSessionPreview,
    AutomationExternalAccountFlowProjection, AutomationRequestReadbackState, AutomationSessionId,
    AutomationUnexplainedAccountFlow, MarketId, QuoteAmount, RefusalReasonCode, SignedAmount,
};
use std::collections::BTreeSet;

/// The only currency whose external flow can be acknowledged.
const ACKNOWLEDGEABLE_CURRENCY: &str = "KRW";
const ACKNOWLEDGED_EVENT_REASON: &str = "EXTERNAL_ACCOUNT_FLOW_ACKNOWLEDGED";
const PAUSED_EVENT_REASON: &str = "ACCOUNT_FLOW_ACKNOWLEDGED_EXPLICIT_RESUME_REQUIRED";

/// Acknowledged KRW flows that apply to one account read.
pub(super) struct AcknowledgedAccountFlow {
    /// Net flow: deposits minus withdrawals.
    pub(super) total_krw: Decimal,
    /// Sum of positive flows.
    pub(super) deposits_krw: Decimal,
    /// Magnitude of the sum of negative flows.
    pub(super) withdrawals_krw: Decimal,
    pub(super) count: u32,
}

/// Acknowledged flows recorded at or before `through_snapshot` (all of them
/// when `None`, i.e. for the account's current read).
pub(super) fn acknowledged_account_flow(
    connection: &Connection,
    account_identity: &str,
    through_snapshot: Option<u64>,
    cap: i64,
) -> Result<AcknowledgedAccountFlow, LabError> {
    let through = through_snapshot.map(to_sql_u64).transpose()?;
    let rows = connection
        .prepare(
            "SELECT amount_krw FROM automation_account_flow_acknowledgements \
             WHERE account_identity=?1 AND (?2 IS NULL OR snapshot_sequence<=?2) \
             ORDER BY snapshot_sequence LIMIT ?3",
        )
        .map_err(sql_error)?
        .query_map(
            params![account_identity, through, cap.saturating_add(1)],
            |row| row.get::<_, String>(0),
        )
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    if i64::try_from(rows.len()).unwrap_or(i64::MAX) > cap {
        return Err(LabError::ResourceLimit(
            "account review acknowledged-flow budget exceeded".into(),
        ));
    }
    let mut deposits = Decimal::ZERO;
    let mut withdrawals = Decimal::ZERO;
    for raw in &rows {
        let amount = Decimal::from_str_exact(raw).map_err(|error| {
            LabError::DataCorrupt(format!("invalid acknowledged account flow: {error}"))
        })?;
        if amount.is_zero() {
            return Err(LabError::DataCorrupt(
                "acknowledged account flow is zero".into(),
            ));
        }
        let overflow =
            || LabError::DataCorrupt("acknowledged account flows exceed decimal capacity".into());
        if amount.is_sign_positive() {
            deposits = deposits.checked_add(amount).ok_or_else(overflow)?;
        } else {
            withdrawals = withdrawals.checked_sub(amount).ok_or_else(overflow)?;
        }
    }
    let total = deposits.checked_sub(withdrawals).ok_or_else(|| {
        LabError::DataCorrupt("acknowledged account flows exceed decimal capacity".into())
    })?;
    let count = u32::try_from(rows.len())
        .map_err(|_| LabError::ResourceLimit("acknowledged account flow count overflow".into()))?;
    Ok(AcknowledgedAccountFlow {
        total_krw: total,
        deposits_krw: deposits,
        withdrawals_krw: withdrawals,
        count,
    })
}

/// All acknowledged flows of an account, applied to its current read.
pub(super) fn current_acknowledged_account_flow(
    connection: &Connection,
    account_identity: &str,
) -> Result<AcknowledgedAccountFlow, LabError> {
    acknowledged_account_flow(connection, account_identity, None, i64::MAX - 1)
}

fn has_active_reservations(
    connection: &Connection,
    account_identity: &str,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_risk_reservations \
             WHERE account_identity=?1 AND state='ACTIVE')",
            [account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

fn emergency_latched(connection: &Connection) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT emergency_latched FROM trading_control_state WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

fn reference_is_verified(reference: Option<&StoredLiveActivationReference>) -> bool {
    reference.is_some_and(|reference| {
        reference.view.valuation_state == AutomationActivationValuationState::Verified
    })
}

/// Reasons the current divergence cannot be acknowledged, in a stable order.
fn acknowledgement_block_reasons(
    connection: &Connection,
    account_identity: &str,
    reference: Option<&StoredLiveActivationReference>,
    comparison: &AccountLedgerComparison,
) -> Result<Vec<String>, LabError> {
    let mut reasons = Vec::new();
    if comparison
        .differing_currencies()
        .iter()
        .any(|currency| currency != ACKNOWLEDGEABLE_CURRENCY)
    {
        reasons.push("NON_KRW_CURRENCY_DIFFERS".to_owned());
    }
    if comparison.difference(ACKNOWLEDGEABLE_CURRENCY)?.is_zero() {
        reasons.push("NO_KRW_DIFFERENCE".to_owned());
    }
    if account_has_nonterminal_orders(connection, account_identity)?
        || has_active_reservations(connection, account_identity)?
    {
        reasons.push("OPEN_OR_RESERVED_ORDERS".to_owned());
    }
    if emergency_latched(connection)? {
        reasons.push("EMERGENCY_LATCHED".to_owned());
    }
    if !reference_is_verified(reference) {
        reasons.push("ACTIVATION_REFERENCE_NOT_VERIFIED".to_owned());
    }
    Ok(reasons)
}

/// The latest recorded account read compared once against the ledger, shared
/// by the activation loss guard and the external-flow projection of one view.
pub(super) struct LiveLedgerRead {
    snapshot_sequence: u64,
    observed_at: UtcTimestamp,
    /// `None` when the read cannot be evaluated at all (for example it
    /// predates a durable fill); such a read is not reconciled evidence.
    comparison: Option<AccountLedgerComparison>,
    /// Why the comparison could not be computed, when the cause is neither
    /// missing evidence nor a conflict. The view still renders without it;
    /// only the loss guard of a fresh read returns it, as it did before the
    /// comparison was shared.
    failure: Option<LabError>,
    /// Currencies the read holds (balance plus locked above zero).
    held_currencies: BTreeSet<String>,
}

impl LiveLedgerRead {
    pub(super) fn load(
        connection: &Connection,
        account_identity: &str,
        snapshot_sequence: u64,
        observed_at: UtcTimestamp,
        balances: &[UpbitAccountBalance],
    ) -> Result<Self, LabError> {
        let (comparison, failure) = match compare_account_balance_ledger(
            connection,
            account_identity,
            observed_at,
            balances,
            None,
        ) {
            Ok(comparison) => (Some(comparison), None),
            Err(LabError::BlockedEvidence(_) | LabError::Conflict(_)) => (None, None),
            Err(error @ (LabError::Internal(_) | LabError::StoragePressure(_))) => {
                return Err(error);
            }
            Err(error) => (None, Some(error)),
        };
        let held_currencies = balances
            .iter()
            .filter(|balance| balance_holds_asset(balance))
            .map(|balance| balance.currency.clone())
            .collect();
        Ok(Self {
            snapshot_sequence,
            observed_at,
            comparison,
            failure,
            held_currencies,
        })
    }

    /// Whether the read reconciles with the ledger. A recorded evaluation
    /// failure is returned instead, once.
    pub(super) fn reconciles(&mut self) -> Result<bool, LabError> {
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        Ok(self
            .comparison
            .as_ref()
            .is_some_and(|comparison| comparison.first_divergence().is_none()))
    }
}

/// Read-side view of acknowledged flows and, while the latest read does not
/// reconcile, its unexplained difference. A read whose ledger cannot be
/// evaluated at all has no computable difference and shows none.
pub(super) fn external_account_flow_projection(
    connection: &Connection,
    account_identity: &str,
    reference: &StoredLiveActivationReference,
    acknowledged: &AcknowledgedAccountFlow,
    latest: Option<&LiveLedgerRead>,
) -> Result<AutomationExternalAccountFlowProjection, LabError> {
    let adjusted_reference_equity_krw = if reference_is_verified(Some(reference)) {
        reference
            .view
            .reference_equity_krw
            .map(|equity| {
                equity
                    .get()
                    .checked_add(acknowledged.total_krw)
                    .ok_or_else(|| {
                        LabError::AccountingInvariant(
                            "adjusted activation reference exceeds Decimal".into(),
                        )
                    })
                    .and_then(SignedAmount::new)
            })
            .transpose()?
    } else {
        None
    };
    let mut unexplained = None;
    if let Some(read) = latest
        && let Some(comparison) = read.comparison.as_ref()
        && comparison.first_divergence().is_some()
    {
        let differing_currencies = comparison.differing_currencies();
        let delta_krw = if differing_currencies
            .iter()
            .any(|currency| currency == ACKNOWLEDGEABLE_CURRENCY)
        {
            Some(SignedAmount::new(
                comparison.difference(ACKNOWLEDGEABLE_CURRENCY)?,
            )?)
        } else {
            None
        };
        let blocked_reasons = acknowledgement_block_reasons(
            connection,
            account_identity,
            Some(reference),
            comparison,
        )?;
        unexplained = Some(AutomationUnexplainedAccountFlow {
            snapshot_sequence: read.snapshot_sequence,
            observed_at_utc: read.observed_at,
            differing_currencies,
            delta_krw,
            acknowledgeable: blocked_reasons.is_empty(),
            blocked_reasons,
            affected_sessions: Some(acknowledgement_session_preview(
                connection,
                account_identity,
                &read.held_currencies,
            )?),
        });
    }
    Ok(AutomationExternalAccountFlowProjection {
        acknowledged_flow_krw: SignedAmount::new(acknowledged.total_krw)?,
        acknowledged_deposits_krw: QuoteAmount::new(acknowledged.deposits_krw)?,
        acknowledged_withdrawals_krw: QuoteAmount::new(acknowledged.withdrawals_krw)?,
        acknowledgement_count: acknowledged.count,
        adjusted_reference_equity_krw,
        unexplained,
    })
}

/// The sessions an acknowledgement would settle, read from the same selection
/// it settles, with whether the read holds each market's base asset.
fn acknowledgement_session_preview(
    connection: &Connection,
    account_identity: &str,
    held_currencies: &BTreeSet<String>,
) -> Result<Vec<AutomationAccountFlowSessionPreview>, LabError> {
    let mut statement = connection
        .prepare(&format!(
            "SELECT session_id,state,market FROM automation_sessions {ACKNOWLEDGED_SESSIONS_FILTER}"
        ))
        .map_err(sql_error)?;
    let rows = statement
        .query_map([account_identity], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    rows.into_iter()
        .map(|(raw_id, raw_state, raw_market)| {
            let market = MarketId::parse_upbit(&raw_market)?;
            Ok(AutomationAccountFlowSessionPreview {
                session_id: AutomationSessionId::new(raw_id)?,
                state: parse_state(&raw_state)?,
                holds_position: held_currencies.contains(market.base.code()),
            })
        })
        .collect()
}

/// The LIVE sessions on one account an acknowledgement settles.
const ACKNOWLEDGED_SESSIONS_FILTER: &str = "WHERE account_identity=?1 AND mode='LIVE' \
     AND state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION') ORDER BY session_id";

fn balance_holds_asset(balance: &UpbitAccountBalance) -> bool {
    balance.balance > Decimal::ZERO || balance.locked > Decimal::ZERO
}

struct AcknowledgementRequest<'a> {
    request_id: &'a RequestId,
    session_id: &'a AutomationSessionId,
    expected_sequence: u64,
    expected_delta_krw: Decimal,
}

impl Store {
    /// Acknowledge the exact external KRW flow shown by a fresh account read.
    ///
    /// The read is recorded, compared with the activation reference plus fills,
    /// fees and earlier acknowledgements, and accepted only when KRW is the
    /// only differing currency and its non-zero difference equals
    /// `expected_delta_krw`. Fenced sessions settle to PAUSED; nothing resumes.
    ///
    /// # Errors
    /// Rejections are durable and terminal for the request id; a request id
    /// reused with another payload is a conflict.
    pub(crate) fn automation_acknowledge_account_flow_with_policy(
        &mut self,
        write: &AutomationSessionWrite,
        observed_at: UtcTimestamp,
        balances: &[UpbitAccountBalance],
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let (request_id, _) = request_action(write);
        let initial = self.automation_begin_request(write, None, observed_at)?;
        match initial.state {
            AutomationRequestReadbackState::Applied => {
                let mut response = initial.response.ok_or_else(|| {
                    LabError::DataCorrupt("applied automation request omitted its response".into())
                })?;
                response.receipt.outcome = AutomationCommandOutcome::Replayed;
                return Ok(response);
            }
            AutomationRequestReadbackState::Rejected => {
                return Err(LabError::Conflict(initial.reason.unwrap_or_else(|| {
                    "automation command was previously rejected".into()
                })));
            }
            AutomationRequestReadbackState::Pending
            | AutomationRequestReadbackState::NotRecorded => {}
        }
        let digest = request_digest(write, None)?;
        let result = self.apply_account_flow_acknowledgement(
            write,
            &digest,
            observed_at,
            balances,
            live_execution_policy,
        );
        if let Err(error) = &result
            && is_terminal_automation_rejection(error)
        {
            self.automation_reject_request(request_id, &digest, &error.to_string())?;
        }
        result
    }

    fn apply_account_flow_acknowledgement(
        &mut self,
        write: &AutomationSessionWrite,
        digest: &ContentHash,
        now: UtcTimestamp,
        balances: &[UpbitAccountBalance],
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let AutomationSessionWrite::AcknowledgeAccountFlow {
            request_id,
            session_id,
            expected_sequence,
            expected_delta_krw,
            confirmation,
        } = write
        else {
            return Err(LabError::Internal(
                "account-flow acknowledgement received another command".into(),
            ));
        };
        if confirmation != ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION {
            return Err(LabError::InvalidConfig(
                RefusalReasonCode::ConfirmationRequired.message(format_args!(
                    "acknowledge_account_flow requires confirmation \
                     {ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION}"
                )),
            ));
        }
        let request = AcknowledgementRequest {
            request_id,
            session_id,
            expected_sequence: *expected_sequence,
            expected_delta_krw: expected_delta_krw.get(),
        };
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let response = acknowledge_in_transaction(
            &transaction,
            &request,
            digest,
            now,
            balances,
            live_execution_policy,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "admission checks, the bound account read, the durable fact and session settlement commit as one acknowledgement"
)]
fn acknowledge_in_transaction(
    transaction: &Transaction<'_>,
    request: &AcknowledgementRequest<'_>,
    digest: &ContentHash,
    now: UtcTimestamp,
    balances: &[UpbitAccountBalance],
    live_execution_policy: LiveExecutionPolicy,
) -> Result<AutomationSessionCommandResponse, LabError> {
    let session_id = request.session_id;
    let view = load_view_with_policy(transaction, session_id, now, live_execution_policy)?
        .ok_or_else(|| {
            LabError::InvalidConfig(
                RefusalReasonCode::UnknownSession
                    .message(format_args!("unknown automation session: {session_id}")),
            )
        })?;
    if view.mode != AutomationSessionMode::Live {
        return Err(LabError::InvalidConfig(
            RefusalReasonCode::NotLiveSession.message(
                "acknowledge_account_flow applies only to LIVE sessions; a MOCK account has no \
             external cash flow to acknowledge",
            ),
        ));
    }
    if !live_execution_policy.is_enabled() {
        return Err(LabError::BlockedEvidence(
            RefusalReasonCode::LiveTradingDisabled.as_str().into(),
        ));
    }
    if view.sequence != request.expected_sequence {
        return Err(LabError::Conflict(
            RefusalReasonCode::SessionSequenceConflict.message(format_args!(
                "automation session sequence conflict for {session_id}: expected {}, current {}",
                request.expected_sequence, view.sequence
            )),
        ));
    }
    if emergency_latched(transaction)? {
        return Err(LabError::BlockedEvidence(
            RefusalReasonCode::EmergencyLatched
                .message("clear the emergency latch before acknowledging an account flow"),
        ));
    }
    if !matches!(
        view.state,
        AutomationSessionState::Running
            | AutomationSessionState::Paused
            | AutomationSessionState::NeedsReconciliation
    ) {
        return Err(LabError::Conflict(
            RefusalReasonCode::SessionStateNotAcknowledgeable.message(format_args!(
                "cannot acknowledge an account flow from a {:?} automation session",
                view.state
            )),
        ));
    }
    let account_identity = view.account_identity.as_str();
    if account_has_nonterminal_orders(transaction, account_identity)?
        || has_active_reservations(transaction, account_identity)?
    {
        return Err(LabError::Conflict(
            RefusalReasonCode::OpenOrReservedOrders.message(
                "cannot acknowledge an account flow while the account has open, unresolved or \
             reserved orders",
            ),
        ));
    }
    let reference = load_live_activation_reference(transaction, account_identity)?;
    match reference.as_ref() {
        None => {
            return Err(LabError::BlockedEvidence(
                RefusalReasonCode::LiveActivationReferenceMissing
                    .message("no activation reference to adjust"),
            ));
        }
        Some(reference)
            if reference.view.valuation_state != AutomationActivationValuationState::Verified =>
        {
            return Err(LabError::BlockedEvidence(
                RefusalReasonCode::LiveActivationReferenceMarksPending
                    .message("the activation reference is not VERIFIED"),
            ));
        }
        Some(_) => {}
    }

    let read = AccountSnapshotRead {
        account_identity,
        mode: AutomationSessionMode::Live,
        observed_at: now,
        received_at: now,
        balances,
    };
    let recorded = insert_account_snapshot(transaction, &read)?;
    let comparison =
        compare_account_balance_ledger(transaction, account_identity, now, balances, None)?;
    let differing = comparison.differing_currencies();
    if differing
        .iter()
        .any(|currency| currency != ACKNOWLEDGEABLE_CURRENCY)
    {
        return Err(LabError::Conflict(
            RefusalReasonCode::NonKrwCurrencyDiffers.message(format_args!(
                "only a KRW flow can be acknowledged; differing currencies: {}",
                differing.join(",")
            )),
        ));
    }
    let computed = comparison.difference(ACKNOWLEDGEABLE_CURRENCY)?;
    if computed.is_zero() {
        return Err(LabError::Conflict(
            RefusalReasonCode::NoKrwDifference
                .message("the fresh account read reconciles; nothing to acknowledge"),
        ));
    }
    if computed != request.expected_delta_krw {
        return Err(LabError::Conflict(
            RefusalReasonCode::AccountFlowDeltaMismatch.message(format_args!(
                "expected_delta_krw {} does not equal the computed unexplained KRW difference \
                 {computed}",
                request.expected_delta_krw
            )),
        ));
    }

    let control_sequence: i64 = transaction
        .query_row(
            "SELECT sequence FROM trading_control_state WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let mut acknowledgement = AutomationAccountFlowAcknowledgementView {
        request_id: request.request_id.clone(),
        account_identity: account_identity.to_owned(),
        session_id: session_id.clone(),
        currency: ACKNOWLEDGEABLE_CURRENCY.to_owned(),
        amount_krw: SignedAmount::new(computed)?,
        snapshot_sequence: recorded.sequence,
        control_sequence: from_sql_u64(control_sequence)?,
        acknowledged_at_utc: now,
        affected_sessions: Vec::new(),
    };
    transaction
        .execute(
            "INSERT INTO automation_account_flow_acknowledgements(\
                 request_id,account_identity,session_id,currency,amount_krw,snapshot_sequence,\
                 control_sequence,acknowledged_at_utc\
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                acknowledgement.request_id.as_str(),
                account_identity,
                session_id.as_str(),
                ACKNOWLEDGEABLE_CURRENCY,
                computed.to_string(),
                to_sql_u64(recorded.sequence)?,
                control_sequence,
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;

    let next_sequence = view
        .sequence
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("automation session sequence exhausted".into()))?;
    let updated = transaction
        .execute(
            "UPDATE automation_sessions SET sequence=?1,updated_at_utc=?2 \
             WHERE session_id=?3 AND sequence=?4",
            params![
                to_sql_u64(next_sequence)?,
                now.to_rfc3339(),
                session_id.as_str(),
                to_sql_u64(view.sequence)?,
            ],
        )
        .map_err(sql_error)?;
    if updated != 1 {
        return Err(LabError::Conflict(
            RefusalReasonCode::SessionChanged
                .message("automation session changed during account-flow acknowledgement"),
        ));
    }
    let affected = record_acknowledgement_on_sessions(
        transaction,
        request,
        account_identity,
        computed,
        recorded.sequence,
        now,
    )?;
    // Settlement moves sessions fenced for the account flow to PAUSED.
    match settle_account_snapshot(transaction, &read, &recorded, live_execution_policy)? {
        AccountSnapshotSettlement::Settled => {}
        AccountSnapshotSettlement::FlowFenced(reason) => {
            return Err(LabError::Internal(format!(
                "acknowledged account read did not reconcile: {reason}"
            )));
        }
    }
    // No session trades the explained cash without an explicit resume, even
    // when no account read had fenced it yet. Sessions in NEEDS_RECONCILIATION
    // for another reason keep that state and reason.
    pause_running_live_sessions(transaction, account_identity, request.request_id, now)?;
    acknowledgement.affected_sessions = affected_session_outcomes(transaction, affected, balances)?;
    let refreshed = load_view_with_policy(transaction, session_id, now, live_execution_policy)?
        .ok_or_else(|| {
            LabError::DataCorrupt("automation session disappeared after acknowledgement".into())
        })?;
    let action = crate::contracts::AutomationAction::AcknowledgeAccountFlow;
    let response = AutomationSessionCommandResponse {
        receipt: AutomationSessionReceipt {
            request_id: request.request_id.clone(),
            action,
            outcome: AutomationCommandOutcome::Applied,
            sequence: refreshed.sequence,
            observed_at_utc: now,
            reason: Some(
                "external account flow acknowledged; running and fenced LIVE sessions on the \
                 account are PAUSED and need an explicit resume"
                    .into(),
            ),
        },
        session: refreshed,
        order: None,
        baseline: None,
        stop_report: None,
        account_flow_acknowledgement: Some(acknowledgement),
    };
    insert_request(
        transaction,
        request.request_id,
        session_id,
        action,
        digest,
        &response,
        now,
    )?;
    Ok(response)
}

/// A LIVE session that received the acknowledgement, with its state before
/// settlement.
struct AcknowledgedSession {
    session_id: AutomationSessionId,
    previous_state: AutomationSessionState,
    market: MarketId,
}

/// Records the acknowledgement on every RUNNING, PAUSED or held LIVE session of
/// the account and advances each sequence, so a command prepared before the
/// acknowledgement conflicts instead of acting on the settled session.
fn record_acknowledgement_on_sessions(
    transaction: &Transaction<'_>,
    request: &AcknowledgementRequest<'_>,
    account_identity: &str,
    amount_krw: Decimal,
    snapshot_sequence: u64,
    now: UtcTimestamp,
) -> Result<Vec<AcknowledgedSession>, LabError> {
    let rows = {
        let mut statement = transaction
            .prepare(&format!(
                "SELECT session_id,state,sequence,market FROM automation_sessions \
                 {ACKNOWLEDGED_SESSIONS_FILTER}"
            ))
            .map_err(sql_error)?;
        statement
            .query_map([account_identity], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
    };
    let mut sessions = Vec::with_capacity(rows.len());
    for (raw_id, raw_state, raw_sequence, raw_market) in rows {
        let affected_id = AutomationSessionId::new(raw_id)?;
        // The acting session's sequence already advanced with its own check.
        if &affected_id != request.session_id {
            let sequence = from_sql_u64(raw_sequence)?;
            let next_sequence = sequence.checked_add(1).ok_or_else(|| {
                LabError::ResourceLimit("automation sequence exhausted by acknowledgement".into())
            })?;
            let changed = transaction
                .execute(
                    "UPDATE automation_sessions SET sequence=?1,updated_at_utc=?2 \
                     WHERE session_id=?3 AND sequence=?4",
                    params![
                        to_sql_u64(next_sequence)?,
                        now.to_rfc3339(),
                        affected_id.as_str(),
                        to_sql_u64(sequence)?,
                    ],
                )
                .map_err(sql_error)?;
            if changed != 1 {
                return Err(LabError::Conflict(
                    RefusalReasonCode::SessionChanged
                        .message("automation session changed while recording an acknowledged flow"),
                ));
            }
        }
        insert_event(
            transaction,
            &affected_id,
            next_event_sequence(transaction, &affected_id)?,
            AutomationEventKind::BaselineRecorded,
            now,
            serde_json::json!({
                "reason": ACKNOWLEDGED_EVENT_REASON,
                "request_id": request.request_id.as_str(),
                "acknowledging_session_id": request.session_id.as_str(),
                "currency": ACKNOWLEDGEABLE_CURRENCY,
                "amount_krw": amount_krw.to_string(),
                "snapshot_sequence": snapshot_sequence,
            }),
        )?;
        sessions.push(AcknowledgedSession {
            session_id: affected_id,
            previous_state: parse_state(&raw_state)?,
            market: MarketId::parse_upbit(&raw_market)?,
        });
    }
    Ok(sessions)
}

/// The settled state of each acknowledged session and whether the acknowledged
/// account read holds its market's base asset.
fn affected_session_outcomes(
    transaction: &Transaction<'_>,
    sessions: Vec<AcknowledgedSession>,
    balances: &[UpbitAccountBalance],
) -> Result<Vec<AutomationAccountFlowAffectedSession>, LabError> {
    sessions
        .into_iter()
        .map(|session| {
            let state: String = transaction
                .query_row(
                    "SELECT state FROM automation_sessions WHERE session_id=?1",
                    [session.session_id.as_str()],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            let base = session.market.base.code();
            let holds_position = balances
                .iter()
                .any(|balance| balance.currency == base && balance_holds_asset(balance));
            Ok(AutomationAccountFlowAffectedSession {
                session_id: session.session_id,
                previous_state: session.previous_state,
                state: parse_state(&state)?,
                holds_position,
            })
        })
        .collect()
}

fn pause_running_live_sessions(
    transaction: &Transaction<'_>,
    account_identity: &str,
    request_id: &RequestId,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let running = {
        let mut statement = transaction
            .prepare(
                "SELECT session_id,sequence FROM automation_sessions \
                 WHERE account_identity=?1 AND mode='LIVE' AND state='RUNNING' \
                 ORDER BY session_id",
            )
            .map_err(sql_error)?;
        statement
            .query_map([account_identity], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
    };
    for (raw_id, raw_sequence) in running {
        let session_id = AutomationSessionId::new(raw_id)?;
        let sequence = from_sql_u64(raw_sequence)?;
        let next_sequence = sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation sequence exhausted by acknowledgement".into())
        })?;
        let changed = transaction
            .execute(
                "UPDATE automation_sessions SET state='PAUSED',sequence=?1,updated_at_utc=?2 \
                 WHERE session_id=?3 AND state='RUNNING' AND sequence=?4",
                params![
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    to_sql_u64(sequence)?,
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                RefusalReasonCode::SessionChanged
                    .message("automation session changed while pausing for an acknowledged flow"),
            ));
        }
        reject_reserved_orders_for_session(
            transaction,
            &session_id,
            "SESSION_PAUSED_BEFORE_SEND",
            now,
        )?;
        insert_event(
            transaction,
            &session_id,
            next_event_sequence(transaction, &session_id)?,
            AutomationEventKind::Paused,
            now,
            serde_json::json!({
                "reason": PAUSED_EVENT_REASON,
                "request_id": request_id.as_str(),
            }),
        )?;
    }
    Ok(())
}
