//! Live and mock order admission: intent rejection, single-transaction admission with its
//! market-rule, amount, intent, shared-risk and capital validation, order reservation,
//! reserved/claimed order rejection, and the claim-for-send recheck.

use super::{
    AdmissionClass, Store, adoption_approval, candle_gap, capital_allocation,
    daily_loss_is_below_limit, exit_risk, insert_event, json_error, load_order_view,
    load_view_with_policy, missing_exit_guarantee, next_event_sequence, parse_decimal, parse_mode,
    parse_side, parse_state, protective_exit, reject_pending_intent_in_transaction,
    reject_reserved_order_in_transaction, reservation_totals_for_admission, session_window,
    sql_error, validate_account_balance_ledger,
};
use backcraft_contracts::{
    AutomationEventKind, AutomationFreshness, AutomationOrderIdentifier, AutomationOrderKind,
    AutomationOrderRequest, AutomationOrderView, AutomationRiskPolicy, AutomationSessionMode,
    AutomationSessionState, CandleObservation, ContentHash, LabError, MarketId, UtcTimestamp,
    observation_digest,
};
use backcraft_engine::automation::{
    AutomationOrderAdmission, AutomationOrderDispatch, VerifiedMarketRules,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use rust_decimal::Decimal;

/// The send claim's refusal while the outcome of another order on the account
/// is unknown. It says nothing about the refused order itself.
pub const ACCOUNT_ORDER_UNRESOLVED_REASON: &str =
    "another order on the shared account still requires identifier readback";

/// Starts the reason of an order the venue itself refused; its error name follows.
pub(super) const VENUE_REJECTED_PREFIX: &str = "VENUE_REJECTED:";

/// Why a claimed order is closed although the venue holds no order for it.
/// All but `VenueRejected` are local gates that refused before the request
/// left this process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimedOrderRejection {
    LiveOrderSendingDisabled,
    LiveTradingDisabled,
    PrivateAccountRecoveryRequired,
    VenueAccountScopeMismatch,
    EmergencyStop,
    TradingPause,
    RequestThrottled,
    RequestsBlocked,
    RequestSigningFailed,
    RequestInvalid,
    /// The venue answered the request with this error name.
    VenueRejected(String),
}

impl ClaimedOrderRejection {
    /// The stable reason code stored with the order and its event.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::LiveOrderSendingDisabled => "LIVE_ORDER_SENDING_DISABLED",
            Self::LiveTradingDisabled => "LIVE_TRADING_DISABLED",
            Self::PrivateAccountRecoveryRequired => "PRIVATE_ACCOUNT_RECOVERY_REQUIRED",
            Self::VenueAccountScopeMismatch => "VENUE_ACCOUNT_SCOPE_MISMATCH",
            Self::EmergencyStop => "EMERGENCY_STOP_BLOCKS_ORDER_CLAIM",
            Self::TradingPause => "TRADING_PAUSE_BLOCKS_ORDER_CLAIM",
            Self::RequestThrottled => "VENUE_REQUEST_THROTTLED_BEFORE_SEND",
            Self::RequestsBlocked => "VENUE_REQUESTS_BLOCKED_BEFORE_SEND",
            Self::RequestSigningFailed => "ORDER_REQUEST_SIGNING_FAILED",
            Self::RequestInvalid => "ORDER_REQUEST_INVALID",
            Self::VenueRejected(name) => return format!("{VENUE_REJECTED_PREFIX}{name}"),
        }
        .to_owned()
    }

    fn pre_send(&self) -> bool {
        !matches!(self, Self::VenueRejected(_))
    }
}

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
    /// See `exit_risk`: the only orders exempt from the loss, notional and
    /// exposure caps and the open-order count.
    risk_reducing: bool,
}

impl Store {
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

    /// Close a claimed order the venue provably does not hold: a local gate
    /// refused before the send, or the venue answered with a refusal.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_reject_claimed_order(
        &mut self,
        identifier: &AutomationOrderIdentifier,
        now: UtcTimestamp,
        rejection: &ClaimedOrderRejection,
    ) -> Result<(), LabError> {
        let reason = rejection.reason();
        let pre_send = rejection.pre_send();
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
                "only a claimed order with no venue order may be rejected".into(),
            ));
        }
        let session_id = backcraft_contracts::AutomationSessionId::new(row.0)?;
        let detail_json = serde_json::to_string(&serde_json::json!({
            "reason": reason,
            "pre_send": pre_send,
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
                "claimed order changed before its rejection".into(),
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
                "rejected claimed order has no unique active risk reservation".into(),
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
                "rejected claimed order has no submitted strategy intent".into(),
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
                "pre_send": pre_send,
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
                        o.requested_notional_krw,o.reserved_fee_krw,o.side,o.market, \
                        i.decision_time_utc,i.evaluation_json \
                 FROM automation_orders o \
                 JOIN automation_sessions s USING(session_id) \
                 JOIN automation_intents i ON i.intent_id=o.intent_id \
                 WHERE o.client_identifier=?1",
                [identifier.as_str()],
                |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,
                    row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,String>(5)?,
                    row.get::<_,String>(6)?,row.get::<_,String>(7)?,row.get::<_,Option<String>>(8)?,
                    row.get::<_,String>(9)?,row.get::<_,String>(10)?,row.get::<_,String>(11)?,
                    row.get::<_,String>(12)?,row.get::<_,String>(13)?,row.get::<_,String>(14)?,
                    row.get::<_,String>(15)?)),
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
        // Before the account read checks: an unresolved order is itself what
        // keeps that read stale or divergent, and an exit is kept for it.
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
                ACCOUNT_ORDER_UNRESOLVED_REASON.into(),
            ));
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
        let intent_eval: serde_json::Value = serde_json::from_str(&row.15).map_err(json_error)?;
        let last_finalized = row
            .8
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?;
        let feed_at = if super::decision::is_intrabar_or_tactical_evaluation(&intent_eval) {
            let intent_time = UtcTimestamp::parse_rfc3339(&row.14)?;
            last_finalized.map_or(intent_time, |finalized| finalized.max(intent_time))
        } else {
            last_finalized.ok_or_else(|| {
                LabError::BlockedEvidence("finalized feed timestamp is unavailable".into())
            })?
        };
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
        let session_id = backcraft_contracts::AutomationSessionId::new(row.0.clone())?;
        let live_view =
            load_view_with_policy(&transaction, &session_id, now, live_execution_policy)?
                .ok_or_else(|| LabError::DataCorrupt("claimed session disappeared".into()))?;
        let live_risk = live_view.account_risk.ok_or_else(|| {
            LabError::BlockedEvidence("account risk projection is incomplete before send".into())
        })?;
        // A risk-reducing exit keeps the freshness and interval guards but is
        // not refused by the open-order count, the per-interval order limit, or
        // by the loss or daily notional caps (see `exit_risk`).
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
            || (!risk_reducing
                && (live_risk.risk.open_order_count > risk.max_open_orders
                    || live_risk
                        .risk
                        .orders_in_interval
                        .is_none_or(|count| count > risk.max_orders_per_interval)))
            || (!loss_and_notional_waived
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
    let cursor_matches = if super::decision::is_intrabar_or_tactical_evaluation(&stored_evaluation)
    {
        context
            .last_finalized_candle_at
            .is_none_or(|last| source_close > last)
    } else {
        context.last_finalized_candle_at == Some(source_close)
    };
    if source_close != admission.decision_time
        || source_observation.id.as_str() != intent_state.5
        || source_observation.content_digest.as_str() != source.1
        || observation_digest(&source_observation.candle)? != source_observation.content_digest
        || source_observation.candle.close != admission.decision_mark
        || !cursor_matches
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
        return Err(
            backcraft_contracts::RefusalReasonCode::BalanceOrFeedNotFresh.blocked(
                "fresh account balance and finalized feed are required for order admission",
            ),
        );
    }
    let unresolved: i64 = transaction
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE account_identity=?1 \
             AND state IN ('SUBMITTED_UNKNOWN','NEEDS_RECONCILIATION')",
            [&context.account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    // An exit is reserved and waits: the send claim refuses it until then.
    if unresolved != 0 && !reservations.risk_reducing {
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
    // Neither the open-order count nor the per-interval order limit holds a
    // risk-reducing exit: a stop must get out even in the same interval as an entry.
    if !reservations.risk_reducing
        && (projection.risk.open_order_count >= risk.max_open_orders
            || projection
                .risk
                .orders_in_interval
                .is_none_or(|count| count >= risk.max_orders_per_interval))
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
    let daily_loss_used = projection
        .risk
        .daily_loss_used_krw
        .ok_or_else(|| LabError::BlockedEvidence("daily account loss usage is unknown".into()))?;
    if !daily_loss_is_below_limit(daily_loss_used, risk.max_daily_loss_krw) {
        return Err(LabError::Conflict(
            "shared account daily-loss limit reached".into(),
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
            account_loss_used: daily_loss_used.get(),
            projected_account_exposure: projected_exposure,
        },
    )?;
    Ok(())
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

fn is_legacy_mock_daily_loss_block(
    mode: AutomationSessionMode,
    projection: &backcraft_contracts::AutomationAccountRiskProjection,
) -> bool {
    mode == AutomationSessionMode::Mock
        && projection.effective_loss.block_reasons.len() == 1
        && projection.effective_loss.block_reasons[0] == "DAILY_LOSS_LIMIT_REACHED"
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
