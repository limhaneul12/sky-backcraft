//! Reserved-order send claim, submit, identifier readback and reconciliation.

use super::{
    AUTOMATION_LIVE_DISABLED_REASON, automation_mode_enabled, bounded_reason, client_error,
    is_terminal_order_state, read_and_reconcile_clock, verify_venue_mode,
};
use crate::contracts::venue::{VenueClientError, VenueOrderChance, VenueOrderDetail};
use crate::contracts::{
    AutomationOrderIdentifier, AutomationOrderState, AutomationSessionMode, AutomationSessionState,
    LabError, UtcTimestamp,
};
use crate::jobs::JobService;
use backcraft_engine::automation::{
    AutomationOrderDispatch, AutomationPendingOrder, AutomationRuntimeRecord,
    validate_submit_ack_identity,
};
use backcraft_upbit::upbit::client::UpbitOrderDetail;
use rust_decimal::Decimal;

impl JobService {
    pub(super) async fn process_pending_orders(
        &self,
        record: &AutomationRuntimeRecord,
        orders: &[AutomationPendingOrder],
    ) -> Result<(bool, bool), LabError> {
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
        // In the protective scope (account-flow fence, LIVE pause) a reserved
        // protective exit is still sent; the send claim refuses, and so
        // releases, every other order there.
        if unresolved
            || !(record.view.state == AutomationSessionState::Running
                || super::in_protective_scope(&record.view))
        {
            return Ok((unresolved, false));
        }
        if let Some(order) = orders
            .iter()
            .find(|order| order.state == AutomationOrderState::Reserved)
        {
            self.dispatch_reserved_order(order, record.view.mode)
                .await?;
            return Ok((false, true));
        }
        Ok((false, false))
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
                    ) {
                        // A transient private recovery fence is not evidence
                        // that the intent is invalid. Keep the unclaimed
                        // reservation durable for the next ready coordinator
                        // pass; there has been no provider effect.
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
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return Err(LabError::BlockedEvidence(
                AUTOMATION_LIVE_DISABLED_REASON.into(),
            ));
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        if venue.account_identity() != order.account_identity {
            return Err(LabError::Conflict(
                "claimed order is scoped to a different venue account".into(),
            ));
        }
        if !crate::jobs::realtime_runtime::live_private_readiness_is_open(self, mode) {
            self.reject_claimed_order_before_send(
                &dispatch.request.client_identifier,
                "PRIVATE_ACCOUNT_RECOVERY_REQUIRED",
            )
            .await?;
            return Ok(());
        }
        let effect_authorization = if mode == AutomationSessionMode::Mock {
            self.inner.risk_guard.with_mock_order_admission(|| Ok(()))
        } else {
            self.inner.risk_guard.authorize_order_effect()
        };
        if let Err(error) = effect_authorization {
            self.record_admission_deferral(
                &order.session_id,
                crate::contracts::AdmissionDeferredTarget::ClaimedOrder(
                    order.request.client_identifier.clone(),
                ),
                crate::contracts::AdmissionDeferredReason::EffectAuthorizationBlocked,
                Some(error.to_string().chars().take(512).collect()),
            )
            .await?;
            tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_order_effect_blocked_after_claim",
                client_identifier = %dispatch.request.client_identifier,
                error = %error,
                disposition = "KEEP_SUBMITTED_UNKNOWN_AND_READ_BACK_IDENTIFIER_ONLY"
            );
            return Ok(());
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
                }
                // POST responses can omit trade details or nullable market-buy
                // fields. Only the exact identifier GET is complete enough to
                // reconcile; the durable claim remains UNKNOWN until then.
                self.readback_pending_order(order, mode).await.map(|_| ())
            }
            Err(VenueClientError::LiveOrderControlDenied) => {
                self.reject_claimed_order_before_send(
                    &dispatch.request.client_identifier,
                    "LIVE_ORDER_SENDING_DISABLED",
                )
                .await
            }
            Err(VenueClientError::PrivateAccountNotReady) => {
                self.reject_claimed_order_before_send(
                    &dispatch.request.client_identifier,
                    "PRIVATE_ACCOUNT_RECOVERY_REQUIRED",
                )
                .await
            }
            Err(error) => {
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

    async fn reject_claimed_order_before_send(
        &self,
        identifier: &AutomationOrderIdentifier,
        reason: &str,
    ) -> Result<(), LabError> {
        let readback_identifier = identifier.clone();
        let identifier = identifier.clone();
        let reason = bounded_reason(reason);
        let now = UtcTimestamp::now();
        match self
            .inner
            .database
            .call(
                "automation_reject_claimed_order_before_send",
                move |store| {
                    store.automation_reject_claimed_order_before_send_with_reason(
                        &identifier,
                        now,
                        &reason,
                    )
                },
            )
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
        match venue
            .order_by_identifier(&order.request.client_identifier)
            .await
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
                if order.state != AutomationOrderState::NeedsReconciliation {
                    self.mark_order_needs_reconciliation(
                        &order.request.client_identifier,
                        "VENUE_IDENTIFIER_NOT_FOUND_OUTCOME_REMAINS_UNKNOWN",
                    )
                    .await?;
                }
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
