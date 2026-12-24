//! Reserved-order send claim, submit, identifier readback and reconciliation.

use super::admission::account_read_predates_booking;
use super::decision::{DecisionPass, reservation_outlived_feed};
use super::{
    AUTOMATION_LIVE_DISABLED_REASON, automation_mode_enabled, bounded_reason, client_error,
    is_terminal_order_state, read_and_reconcile_clock, verify_venue_mode,
};
use crate::contracts::venue::{VenueClientError, VenueOrderChance, VenueOrderDetail};
use crate::contracts::{
    AutomationOrderIdentifier, AutomationOrderState, AutomationSessionMode, AutomationSessionState,
    AutomationSide, LabError, UtcTimestamp,
};
use crate::jobs::JobService;
use backcraft_engine::automation::{
    AutomationOrderDispatch, AutomationPendingOrder, AutomationRuntimeRecord, VenueAdapter,
    validate_submit_ack_identity,
};
use backcraft_storage::storage::{ACCOUNT_ORDER_UNRESOLVED_REASON, ClaimedOrderRejection};
use backcraft_upbit::upbit::client::UpbitOrderDetail;
use rust_decimal::Decimal;

/// What the session's stored orders leave to do in this pass.
pub(super) enum PendingOrders {
    /// No order holds the session.
    Clear,
    /// An order was sent in this pass or is still open at the venue.
    Held,
    /// A reserved exit could not be sent yet, for this cause, and waits.
    ExitWaiting(LabError),
}

impl JobService {
    /// `exits_only`: the session goes into recovery once its reserved exits
    /// are out, so it saves no candle while one waits.
    pub(super) async fn process_pending_orders(
        &self,
        record: &mut AutomationRuntimeRecord,
        orders: &[AutomationPendingOrder],
        exits_only: bool,
    ) -> Result<PendingOrders, LabError> {
        let mut unresolved = false;
        for order in orders {
            if order.session_id != record.view.session_id
                || order.account_identity != record.account_identity
                || order.decision_mark.get() <= Decimal::ZERO
            {
                self.mark_order_needs_reconciliation(
                    &order.request.client_identifier,
                    "PENDING_ORDER_SCOPE_OR_MARK_MISMATCH",
                )
                .await?;
                unresolved = true;
                continue;
            }
            if matches!(order.state, AutomationOrderState::Reserved) {
                continue;
            }
            if matches!(
                order.state,
                AutomationOrderState::SubmittedUnknown
                    | AutomationOrderState::Open
                    | AutomationOrderState::PartiallyFilled
                    | AutomationOrderState::NeedsReconciliation
            ) {
                let view = self.readback_pending_order(order, record.view.mode).await?;
                if view
                    .as_ref()
                    .is_none_or(|view| !is_terminal_order_state(view.state))
                {
                    unresolved = true;
                }
            }
        }
        if unresolved {
            return Ok(PendingOrders::Held);
        }
        // In the protective scope (account-flow fence, LIVE pause) a reserved
        // protective exit is still sent. No other session that is not RUNNING
        // has a reserved order left (`release_unsendable_orders`).
        if !(record.view.state == AutomationSessionState::Running
            || super::in_protective_scope(&record.view))
        {
            return Ok(PendingOrders::Clear);
        }
        let Some(order) = orders
            .iter()
            .find(|order| order.state == AutomationOrderState::Reserved)
        else {
            return Ok(PendingOrders::Clear);
        };
        let side = order.request.side;
        let identifier = &order.request.client_identifier;
        // Judged before anything that can keep the order RESERVED. A waiting
        // exit lets the session go on saving candles, so its cursor is behind
        // only while the process or the feed was down: read what is due before
        // calling the feed stale. A waiting entry saves none and is released.
        if reservation_outlived_feed(record, side, UtcTimestamp::now()) {
            if side == AutomationSide::Ask && !exits_only {
                let cursor = record.view.last_finalized_candle_at;
                self.save_candles_while_exit_waits(record).await?;
                if record.view.last_finalized_candle_at > cursor
                    && reservation_outlived_feed(record, side, UtcTimestamp::now())
                {
                    // More than one batch behind: the next pass reads on.
                    return Ok(PendingOrders::Held);
                }
            }
            if reservation_outlived_feed(record, side, UtcTimestamp::now()) {
                // Refused as the send claim would refuse it.
                let refusal =
                    LabError::BlockedEvidence("finalized feed became stale before send".into());
                self.reject_reserved_order(identifier, &refusal.to_string(), UtcTimestamp::now())
                    .await?;
                if side == AutomationSide::Ask {
                    tracing::warn!(
                        target: crate::log_target::AUTOMATION_SERVICE,
                        event = "automation_reserved_exit_released_unsent",
                        session_id = %record.view.session_id,
                        client_identifier = %identifier,
                        reason = %refusal
                    );
                }
                return Err(refusal);
            }
        }
        let sent = match self.refresh_waiting_exit_balance(record, side).await {
            Ok(()) => self.dispatch_reserved_order(order, record.view.mode).await,
            Err(error) => Err(error),
        };
        match sent {
            Ok(()) => Ok(PendingOrders::Held),
            Err(error @ LabError::Cancelled(_)) => Err(error),
            Err(error) if side == AutomationSide::Ask && !exits_only => {
                let waiting = self
                    .read_order_view(identifier)
                    .await?
                    .is_some_and(|view| view.state == AutomationOrderState::Reserved);
                if waiting {
                    Ok(PendingOrders::ExitWaiting(error))
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Save the due candles of a session whose reserved exit is unsent. A
    /// failure only leaves the candles for the next pass: it must not hide
    /// why the exit waits.
    pub(super) async fn save_candles_while_exit_waits(
        &self,
        record: &mut AutomationRuntimeRecord,
    ) -> Result<(), LabError> {
        match self
            .process_next_decision_batch(record, DecisionPass::ExitWaiting)
            .await
        {
            Err(error) if !matches!(error, LabError::Cancelled(_)) => {
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_candles_not_saved_while_exit_waits",
                    session_id = %record.view.session_id,
                    error = %error
                );
                Ok(())
            }
            result => result.map(|_| ()),
        }
    }

    /// The send claim rejects an exit over a stale balance read, and an exit
    /// that waited may have outlived the one it was admitted on: take a fresh
    /// read first. A failed read keeps the exit waiting.
    async fn refresh_waiting_exit_balance(
        &self,
        record: &AutomationRuntimeRecord,
        side: AutomationSide,
    ) -> Result<(), LabError> {
        let mode = record.view.mode;
        if side != AutomationSide::Ask
            || !crate::jobs::realtime_runtime::live_private_readiness_is_open(self, mode)
            || record.view.account_risk.as_ref().is_some_and(|risk| {
                risk.balance.freshness == crate::contracts::AutomationFreshness::Fresh
            })
        {
            return Ok(());
        }
        match self.refresh_account(mode, &record.account_identity).await {
            // The divergent read is recorded and has fenced the session: the
            // send claim decides what may still go out.
            Err(LabError::BlockedEvidence(reason))
                if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED") =>
            {
                Ok(())
            }
            result => result,
        }
    }

    /// Reject the reserved orders a session that is not RUNNING cannot send.
    /// Returns whether any record changed.
    pub(super) async fn release_unsendable_orders(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
    ) -> Result<bool, LabError> {
        let id = session_id.clone();
        let released = self
            .inner
            .database
            .call("automation_release_unsendable_orders", move |store| {
                store.automation_release_unsendable_orders(&id, UtcTimestamp::now())
            })
            .await?;
        if released > 0 {
            tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_reserved_orders_released_under_fence",
                session_id = %session_id,
                released
            );
        }
        Ok(released > 0)
    }

    pub(super) async fn dispatch_reserved_order(
        &self,
        order: &AutomationPendingOrder,
        mode: AutomationSessionMode,
    ) -> Result<(), LabError> {
        self.dispatch_reserved_order_with_chance(order, mode, None)
            .await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the send-claim path keeps exact readback, RESERVED-only release, and unknown-effect handling ordered"
    )]
    async fn dispatch_reserved_order_with_chance(
        &self,
        order: &AutomationPendingOrder,
        mode: AutomationSessionMode,
        cached_chance: Option<VenueOrderChance>,
    ) -> Result<(), LabError> {
        if order.state != AutomationOrderState::Reserved {
            return Err(LabError::Conflict(
                "only a durable RESERVED order may enter the send-claim path".into(),
            ));
        }
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return Err(LabError::BlockedEvidence(
                AUTOMATION_LIVE_DISABLED_REASON.into(),
            ));
        }
        if !crate::jobs::realtime_runtime::live_private_readiness_is_open(self, mode) {
            self.record_admission_deferral(
                &order.session_id,
                crate::contracts::AdmissionDeferredTarget::ReservedOrder(
                    order.request.client_identifier.clone(),
                ),
                crate::contracts::AdmissionDeferredReason::PrivateAccountRecoveryRequired,
                None,
            )
            .await?;
            return Err(LabError::BlockedEvidence(
                "PRIVATE_ACCOUNT_RECOVERY_REQUIRED".into(),
            ));
        }
        let send_generation = if mode == AutomationSessionMode::Live {
            self.inner
                .automation_live_venue
                .live_order_send_gate()
                .map(|gate| gate.generation())
        } else {
            None
        };
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        if venue.account_identity() != order.account_identity {
            return Err(LabError::Conflict(
                "reserved order is scoped to a different venue account".into(),
            ));
        }
        // Only the cycle that admitted (and so just guarded) the order hands
        // over its chance; without one the reservation is a carried-over one.
        let carried_over = cached_chance.is_none();
        let chance = match cached_chance {
            Some(chance) => chance,
            None => venue
                .order_chance(&order.request.market)
                .await
                .map_err(client_error)?,
        };
        let rules = self.verify_and_cache_market_rules(
            &order.account_identity,
            &order.request.market,
            &chance,
            mode,
        )?;
        // Released rather than kept for a retry, as at the send claim: a kept
        // reservation holds cash and the session's next decisions, its hard
        // stop included. Exits are never held back by these guards.
        if carried_over
            && mode == AutomationSessionMode::Live
            && order.request.side == AutomationSide::Bid
            && let Err(reason) = Box::pin(self.recheck_reserved_live_entry(order)).await
        {
            self.reject_reserved_order(
                &order.request.client_identifier,
                &reason,
                UtcTimestamp::now(),
            )
            .await?;
            return Err(LabError::BlockedEvidence(reason));
        }
        let identifier = order.request.client_identifier.clone();
        let now = UtcTimestamp::now();
        let risk_guard = self.inner.risk_guard.clone();
        let live_execution_policy = self.live_execution_policy();
        let private_readiness =
            crate::jobs::realtime_runtime::live_private_readiness_required(self, mode)
                .then(|| self.inner.automation_live_venue.private_readiness_fence());
        let claimed = self
            .inner
            .database
            .call("automation_claim_order_for_send", move |store| {
                if private_readiness
                    .as_ref()
                    .is_some_and(|readiness| !readiness.is_ready())
                {
                    return Err(LabError::BlockedEvidence(
                        "PRIVATE_ACCOUNT_RECOVERY_REQUIRED".into(),
                    ));
                }
                if mode == AutomationSessionMode::Mock {
                    risk_guard.with_mock_order_admission(|| {
                        store.automation_claim_order_for_send_with_policy(
                            &identifier,
                            &rules,
                            now,
                            live_execution_policy,
                        )
                    })
                } else {
                    risk_guard.with_order_admission(|| {
                        store.automation_claim_order_for_send_with_policy(
                            &identifier,
                            &rules,
                            now,
                            live_execution_policy,
                        )
                    })
                }
            })
            .await;
        let dispatch = match claimed {
            Ok(dispatch) => dispatch,
            Err(error) => {
                let current = self
                    .read_order_view(&order.request.client_identifier)
                    .await?;
                let Some(current) = current else {
                    return Err(error);
                };
                if current.state == AutomationOrderState::Reserved {
                    if matches!(
                        &error,
                        LabError::BlockedEvidence(reason)
                            if reason == "PRIVATE_ACCOUNT_RECOVERY_REQUIRED"
                                || (reason == ACCOUNT_ORDER_UNRESOLVED_REASON
                                    && order.request.side == AutomationSide::Ask)
                    ) {
                        // A transient private recovery fence is not evidence
                        // that the intent is invalid, and neither is another
                        // order's unknown outcome: an exit waits for it, an
                        // entry does not. Keep the unclaimed reservation for
                        // the next coordinator pass; there has been no
                        // provider effect.
                        return Err(error);
                    }
                    if order.request.side == AutomationSide::Ask
                        && account_read_predates_booking(&error)
                    {
                        // An exit waits for a newer read, too. The read that
                        // followed the booking was not recorded if it fell into
                        // the same second, and the old one still counts as
                        // fresh: ask again here for the next pass.
                        if let Err(read_error) =
                            self.refresh_account(mode, &order.account_identity).await
                        {
                            tracing::warn!(
                                target: crate::log_target::AUTOMATION_SERVICE,
                                event = "automation_waiting_exit_account_read_failed",
                                client_identifier = %order.request.client_identifier,
                                error = %read_error
                            );
                        }
                        return Err(error);
                    }
                    // The exact readback proves no send claim committed. A
                    // terminal rejection releases only this still-RESERVED
                    // order; if the claim raced, its CAS refuses and we
                    // continue with identifier-only reconciliation.
                    match self
                        .reject_reserved_order(
                            &order.request.client_identifier,
                            &bounded_reason(&error.to_string()),
                            UtcTimestamp::now(),
                        )
                        .await
                    {
                        Ok(_) => return Err(error),
                        Err(LabError::Conflict(_) | LabError::OutcomeUnknown(_)) => {
                            let latest = self
                                .read_order_view(&order.request.client_identifier)
                                .await?;
                            return self
                                .settle_after_failed_claim(
                                    order,
                                    mode,
                                    latest.map(|view| view.state),
                                    error,
                                )
                                .await;
                        }
                        Err(rejection_error) => return Err(rejection_error),
                    }
                }
                return self
                    .settle_after_failed_claim(order, mode, Some(current.state), error)
                    .await;
            }
        };
        self.submit_claimed_order(order, mode, dispatch, send_generation)
            .await
    }

    /// A failed send claim over an order that is no longer RESERVED: a
    /// terminal order is settled, a pending one is read back by identifier
    /// only, and anything else keeps the claim error.
    async fn settle_after_failed_claim(
        &self,
        order: &AutomationPendingOrder,
        mode: AutomationSessionMode,
        state: Option<AutomationOrderState>,
        error: LabError,
    ) -> Result<(), LabError> {
        if state.is_some_and(is_terminal_order_state) {
            return Ok(());
        }
        let latest = self
            .load_pending_orders(&order.session_id)
            .await?
            .into_iter()
            .find(|candidate| {
                candidate.request.client_identifier == order.request.client_identifier
            });
        let Some(latest) = latest else {
            return Err(error);
        };
        let _ = self.readback_pending_order(&latest, mode).await?;
        Ok(())
    }

    pub(super) async fn submit_claimed_order(
        &self,
        order: &AutomationPendingOrder,
        mode: AutomationSessionMode,
        dispatch: AutomationOrderDispatch,
        send_generation: Option<u64>,
    ) -> Result<(), LabError> {
        let identifier = &dispatch.request.client_identifier;
        // Nothing below leaves this process before `submit_order`: every
        // refusal up to there closes the claim, which would otherwise hold
        // the whole account for an order the venue never saw.
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return self
                .reject_claimed_order(identifier, ClaimedOrderRejection::LiveTradingDisabled)
                .await;
        }
        let venue = self.automation_venue(mode);
        let scope = verify_venue_mode(venue, mode).and_then(|()| {
            if venue.account_identity() == order.account_identity {
                Ok(())
            } else {
                Err(LabError::Conflict(
                    "claimed order is scoped to a different venue account".into(),
                ))
            }
        });
        if let Err(error) = scope {
            self.reject_claimed_order(identifier, ClaimedOrderRejection::VenueAccountScopeMismatch)
                .await?;
            return Err(error);
        }
        if !crate::jobs::realtime_runtime::live_private_readiness_is_open(self, mode) {
            return self
                .reject_claimed_order(
                    identifier,
                    ClaimedOrderRejection::PrivateAccountRecoveryRequired,
                )
                .await;
        }
        let effect_authorization = if mode == AutomationSessionMode::Mock {
            self.inner.risk_guard.with_mock_order_admission(|| Ok(()))
        } else {
            self.inner.risk_guard.authorize_order_effect()
        };
        if let Err(error) = effect_authorization {
            tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_order_effect_blocked_after_claim",
                client_identifier = %identifier,
                error = %error,
                disposition = "REJECT_UNSENT_CLAIM"
            );
            let paused = matches!(&error, LabError::BlockedEvidence(reason)
                if reason == "TRADING_PAUSE_BLOCKS_ORDER_CLAIM");
            let rejection = if paused {
                ClaimedOrderRejection::TradingPause
            } else {
                ClaimedOrderRejection::EmergencyStop
            };
            return self.reject_claimed_order(identifier, rejection).await;
        }
        match venue
            .submit_order(&dispatch.request, dispatch.decision_mark, send_generation)
            .await
        {
            Ok(acknowledgement) => {
                if let Err(error) =
                    validate_submit_ack_identity(&dispatch.request, &acknowledgement)
                {
                    tracing::warn!(
                        target: crate::log_target::AUTOMATION_SERVICE,
                        event = "automation_submit_ack_identity_mismatch",
                        client_identifier = %order.request.client_identifier,
                        error = %error,
                        disposition = "DISCARD_ACK_AND_READ_BACK_EXACT_DURABLE_IDENTIFIER"
                    );
                } else {
                    self.record_submit_acknowledgement(identifier, acknowledgement.uuid)
                        .await;
                }
                // POST responses can omit trade details or nullable market-buy
                // fields. Only the exact identifier GET is complete enough to
                // reconcile; the durable claim remains UNKNOWN until then.
                self.readback_pending_order(order, mode).await.map(|_| ())
            }
            Err(error) => {
                if let Some(rejection) = submit_refusal(&error) {
                    tracing::warn!(
                        target: crate::log_target::AUTOMATION_SERVICE,
                        event = "automation_submit_refused",
                        client_identifier = %identifier,
                        reason = %rejection.reason()
                    );
                    return self.reject_claimed_order(identifier, rejection).await;
                }
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_submit_reply_unknown",
                    client_identifier = %order.request.client_identifier,
                    error = %error,
                    disposition = "PERSIST_SUBMITTED_UNKNOWN_AND_READ_BACK_NEXT_COORDINATOR_CYCLE"
                );
                // The durable claim already advanced the order to
                // SUBMITTED_UNKNOWN. Leave it held for the next coordinator
                // pass (or process-restart recovery), which queries this exact
                // identifier before any later admission. No submit retry.
                Ok(())
            }
        }
    }

    /// Keep the acknowledged venue UUID. A failure is only logged: the order is
    /// at the venue either way and is read back next.
    async fn record_submit_acknowledgement(
        &self,
        identifier: &AutomationOrderIdentifier,
        venue_uuid: String,
    ) {
        let acknowledged = identifier.clone();
        let recorded = self
            .inner
            .database
            .call("automation_record_venue_order_uuid", move |store| {
                store.automation_record_venue_order_uuid(&acknowledged, &venue_uuid)
            })
            .await;
        if let Err(error) = recorded {
            tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_submit_ack_not_recorded",
                client_identifier = %identifier,
                error = %error
            );
        }
    }

    async fn reject_claimed_order(
        &self,
        identifier: &AutomationOrderIdentifier,
        rejection: ClaimedOrderRejection,
    ) -> Result<(), LabError> {
        let readback_identifier = identifier.clone();
        let identifier = identifier.clone();
        let now = UtcTimestamp::now();
        match self
            .inner
            .database
            .call("automation_reject_claimed_order", move |store| {
                store.automation_reject_claimed_order(&identifier, now, &rejection)
            })
            .await
        {
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let Some(order) = self.read_order_view(&readback_identifier).await? else {
                    return Err(error);
                };
                if order.state == AutomationOrderState::Rejected {
                    Ok(())
                } else {
                    Err(error)
                }
            }
            result => result,
        }
    }

    /// Look one of our orders up at the venue by its identifier and, when the
    /// venue knows none, by the venue UUID on record. The outer error is
    /// local, the inner one the venue's.
    pub(super) async fn look_up_order(
        &self,
        venue: &dyn VenueAdapter,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<Result<Option<VenueOrderDetail>, VenueClientError>, LabError> {
        let by_identifier = venue.order_by_identifier(identifier).await;
        if !matches!(by_identifier, Ok(None)) {
            return Ok(by_identifier);
        }
        let Some(uuid) = self
            .read_order_view(identifier)
            .await?
            .and_then(|view| view.venue_order_uuid)
        else {
            return Ok(Ok(None));
        };
        let mut detail = match venue.order_by_uuid(&uuid).await {
            Ok(Some(detail)) => detail,
            missing => return Ok(missing),
        };
        if detail.uuid != uuid
            || detail
                .identifier
                .as_deref()
                .is_some_and(|other| other != identifier.as_str())
        {
            return Ok(Err(VenueClientError::InvalidParams(
                "exchange lookup by UUID returned a different order".into(),
            )));
        }
        detail.identifier = Some(identifier.as_str().to_owned());
        Ok(Ok(Some(detail)))
    }

    pub(super) async fn readback_pending_order(
        &self,
        order: &AutomationPendingOrder,
        mode: AutomationSessionMode,
    ) -> Result<Option<crate::contracts::AutomationOrderView>, LabError> {
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return Err(LabError::BlockedEvidence(
                AUTOMATION_LIVE_DISABLED_REASON.into(),
            ));
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        if venue.account_identity() != order.account_identity {
            return Err(LabError::Conflict(
                "pending order is scoped to a different venue account".into(),
            ));
        }
        match self
            .look_up_order(venue, &order.request.client_identifier)
            .await?
        {
            Ok(Some(detail)) => {
                match self
                    .reconcile_venue_detail(
                        &order.request.client_identifier,
                        detail,
                        mode,
                        &order.account_identity,
                    )
                    .await
                {
                    Ok(()) => self.read_order_view(&order.request.client_identifier).await,
                    Err(error) => {
                        if order.state != AutomationOrderState::NeedsReconciliation {
                            self.mark_order_needs_reconciliation(
                                &order.request.client_identifier,
                                &bounded_reason(&error.to_string()),
                            )
                            .await?;
                        }
                        self.read_order_view(&order.request.client_identifier).await
                    }
                }
            }
            Ok(None) => {
                self.resolve_order_not_found(&order.request.client_identifier)
                    .await?;
                self.read_order_view(&order.request.client_identifier).await
            }
            Err(error) => {
                if order.state != AutomationOrderState::NeedsReconciliation {
                    self.mark_order_needs_reconciliation(
                        &order.request.client_identifier,
                        &bounded_reason(&error.to_string()),
                    )
                    .await?;
                }
                Err(client_error(error))
            }
        }
    }

    pub(super) async fn reconcile_venue_detail(
        &self,
        identifier: &AutomationOrderIdentifier,
        detail: VenueOrderDetail,
        mode: AutomationSessionMode,
        account_identity: &str,
    ) -> Result<(), LabError> {
        let detail: UpbitOrderDetail = detail.into();
        let id = identifier.clone();
        let now = read_and_reconcile_clock();
        match self
            .inner
            .database
            .call("automation_reconcile_order", move |store| {
                store.automation_reconcile_order(&detail, now)
            })
            .await
        {
            Ok(view) => {
                if is_terminal_order_state(view.state) {
                    self.refresh_account(mode, account_identity).await?;
                }
                Ok(())
            }
            Err(error @ LabError::OutcomeUnknown(_)) => {
                if self.read_order_view(&id).await?.is_some() {
                    Ok(())
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    /// The venue answered that it has no order for this identifier. The order
    /// is held, and released once storage finds that proof enough; returns
    /// whether it was released now.
    pub(super) async fn resolve_order_not_found(
        &self,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<bool, LabError> {
        let id = identifier.clone();
        let now = read_and_reconcile_clock();
        let released = self
            .inner
            .database
            .call("automation_resolve_order_not_found", move |store| {
                store.automation_resolve_order_not_found(&id, now)
            })
            .await?;
        if released {
            tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_order_not_found_released",
                client_identifier = %identifier
            );
        }
        Ok(released)
    }

    pub(super) async fn mark_order_needs_reconciliation(
        &self,
        identifier: &AutomationOrderIdentifier,
        reason: &str,
    ) -> Result<(), LabError> {
        let identifier = identifier.clone();
        let reason = bounded_reason(reason);
        let now = UtcTimestamp::now();
        self.inner
            .database
            .call("automation_mark_order_needs_reconciliation", move |store| {
                store.automation_mark_order_needs_reconciliation(&identifier, &reason, now)
            })
            .await
    }

    pub(super) async fn dispatch_reserved_by_identifier(
        &self,
        identifier: &AutomationOrderIdentifier,
        mode: AutomationSessionMode,
        session_id: &crate::contracts::AutomationSessionId,
        cached_chance: Option<VenueOrderChance>,
    ) -> Result<(), LabError> {
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return Err(LabError::BlockedEvidence(
                AUTOMATION_LIVE_DISABLED_REASON.into(),
            ));
        }
        let live_execution_policy = self.live_execution_policy();
        let (order, stored_mode) = self
            .inner
            .database
            .call("automation_pending_order_readback", {
                let identifier = identifier.clone();
                let session_id = session_id.clone();
                move |store| {
                    let record = store.automation_runtime_record_with_policy(
                        &session_id,
                        UtcTimestamp::now(),
                        live_execution_policy,
                    )?;
                    let mode = record.view.mode;
                    let order = store
                        .automation_pending_orders(&session_id)?
                        .into_iter()
                        .find(|order| order.request.client_identifier == identifier)
                        .ok_or_else(|| LabError::DataCorrupt("pending order disappeared".into()))?;
                    Ok((order, mode))
                }
            })
            .await?;
        if stored_mode != mode {
            return Err(LabError::Conflict(
                "reserved order session mode changed before dispatch".into(),
            ));
        }
        self.dispatch_reserved_order_with_chance(&order, mode, cached_chance)
            .await
    }

    async fn reject_reserved_order(
        &self,
        identifier: &AutomationOrderIdentifier,
        reason: &str,
        now: UtcTimestamp,
    ) -> Result<crate::contracts::AutomationOrderView, LabError> {
        let identifier = identifier.clone();
        let reason = bounded_reason(reason);
        self.inner
            .database
            .call("automation_reject_reserved_order", move |store| {
                store.automation_reject_reserved_order(&identifier, &reason, now)
            })
            .await
    }
}

/// Why a failed submit left no order at the venue; `None` while it may have.
fn submit_refusal(error: &VenueClientError) -> Option<ClaimedOrderRejection> {
    Some(match error {
        // Raised before the request is sent.
        VenueClientError::LiveOrderControlDenied => ClaimedOrderRejection::LiveOrderSendingDisabled,
        VenueClientError::LiveTradingDisabled => ClaimedOrderRejection::LiveTradingDisabled,
        VenueClientError::PrivateAccountNotReady => {
            ClaimedOrderRejection::PrivateAccountRecoveryRequired
        }
        VenueClientError::RateLimited { .. } => ClaimedOrderRejection::RequestThrottled,
        VenueClientError::ProviderBlocked => ClaimedOrderRejection::RequestsBlocked,
        VenueClientError::Auth(_) => ClaimedOrderRejection::RequestSigningFailed,
        VenueClientError::InvalidParams(_) => ClaimedOrderRejection::RequestInvalid,
        // The venue's own refusal, not a proxy's page. A timeout (408) and a
        // conflict (409) do not say that the order was not taken.
        VenueClientError::Api { status, body }
            if (400..500).contains(status) && !matches!(status, 408 | 409) =>
        {
            ClaimedOrderRejection::VenueRejected(venue_error_name(body)?)
        }
        VenueClientError::Api { .. }
        | VenueClientError::Network(_)
        | VenueClientError::Json(_)
        | VenueClientError::ResponseTooLarge { .. }
        | VenueClientError::PrivateBaselineLimit { .. }
        | VenueClientError::PrivateBaselineByteLimit { .. } => return None,
    })
}

/// The `error.name` of an Upbit error body. An answer about the identifier
/// itself is no refusal: a duplicate means the venue has seen this order.
fn venue_error_name(body: &str) -> Option<String> {
    let body: serde_json::Value = serde_json::from_str(body).ok()?;
    let name = body.pointer("/error/name")?.as_str()?;
    let bounded = (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'));
    (bounded && !name.contains("identifier")).then(|| name.to_owned())
}
