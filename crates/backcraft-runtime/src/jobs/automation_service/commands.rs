//! Durable session commands: request admission, exact readback, replay and
//! the stop report.

use super::account::to_upbit_balances;
use super::{automation_mode_enabled, bounded_reason, client_error, verify_venue_mode};
use crate::contracts::{
    AssetQuantity, AutomationCommandOutcome, AutomationOrderState, AutomationPositionRelease,
    AutomationPositionReleaseRequest, AutomationRequestReadbackState,
    AutomationSessionCommandResponse, AutomationSessionMode, AutomationSessionRequestReadback,
    AutomationSessionStopReport, AutomationSessionWrite, FrozenPolicyRevision, LabError,
    RefusalReasonCode, RequestId, UtcTimestamp,
};
use crate::jobs::JobService;

impl JobService {
    pub(in crate::jobs) async fn write_automation_session(
        &self,
        write: AutomationSessionWrite,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        Box::pin(self.write_automation_session_with_scope(write, None)).await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one durable command path keeps request admission, exact readback, local replay and rejection ordered"
    )]
    pub(super) async fn write_automation_session_with_scope(
        &self,
        write: AutomationSessionWrite,
        persisted_start_scope: Option<String>,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let now = UtcTimestamp::now();
        let request_id = automation_request_id(&write).clone();
        let account_scope = match (&write, persisted_start_scope) {
            (AutomationSessionWrite::Start { .. }, Some(identity)) => Some(identity),
            (AutomationSessionWrite::Start { mode, .. }, None) => {
                Some(self.automation_venue(*mode).account_identity())
            }
            (_, _) => None,
        };
        let begin_write = write.clone();
        let begin_scope = account_scope.clone();
        let begin = self
            .inner
            .database
            .call("automation_begin_request", move |store| {
                store.automation_begin_request(&begin_write, begin_scope.as_deref(), now)
            })
            .await;
        let begin = match begin {
            Ok(readback) => readback,
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let readback = self.read_automation_request(&request_id).await?;
                if let Some(response) = response_from_readback(readback.clone(), &write)? {
                    return self.replay_automation_write(&write, response).await;
                }
                if readback.state == AutomationRequestReadbackState::NotRecorded {
                    return Err(error);
                }
                readback
            }
            Err(error) => return Err(error),
        };
        if let Some(response) = response_from_readback(begin.clone(), &write)? {
            return self.replay_automation_write(&write, response).await;
        }
        if begin.state == AutomationRequestReadbackState::NotRecorded {
            return Err(LabError::OutcomeUnknown(
                "automation request is not durably recorded; no command was applied".into(),
            ));
        }

        if matches!(&write, AutomationSessionWrite::CancelOrder { .. }) {
            return self.cancel_automation_order(write).await;
        }
        if matches!(
            &write,
            AutomationSessionWrite::AcknowledgeAccountFlow { .. }
        ) {
            return Box::pin(self.acknowledge_account_flow(write)).await;
        }
        if matches!(&write, AutomationSessionWrite::TacticalOrder { .. }) {
            return Box::pin(self.execute_tactical_order(write)).await;
        }

        // A start is admitted while private recovery is closed: a hand sale is
        // acknowledged from a new session's candles, so refusing it deadlocks.
        // Every order path checks readiness itself.

        let frozen_policy = self
            .freeze_start_policy(&write, "automation_freeze_policy_revision")
            .await?;
        let write_for_store = write.clone();
        let replay_scope = account_scope.clone();
        let scope_for_store = account_scope;
        let live_execution_policy = self.live_execution_policy();
        let result = self
            .inner
            .database
            .call("automation_session_write", move |store| {
                store.automation_write_with_policy(
                    &write_for_store,
                    frozen_policy,
                    scope_for_store,
                    now,
                    live_execution_policy,
                )
            })
            .await;
        match result {
            Ok(mut response) => {
                if matches!(&write, AutomationSessionWrite::Stop { .. }) {
                    response = self.enrich_session_stop_report(response, true).await?;
                    self.sync_sleep_inhibitor().await;
                }
                Ok(response)
            }
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let readback = self.read_automation_request(&request_id).await?;
                if let Some(response) = response_from_readback(readback.clone(), &write)? {
                    return self.replay_automation_write(&write, response).await;
                }
                if readback.state == AutomationRequestReadbackState::Pending {
                    // Lifecycle writes have no venue effect. Replay the exact
                    // persisted payload after observing its PENDING readback.
                    let frozen_policy = self
                        .freeze_start_policy(&write, "automation_freeze_policy_revision_replay")
                        .await?;
                    let write_for_store = write.clone();
                    let scope_for_store = replay_scope;
                    let replay = self
                        .inner
                        .database
                        .call("automation_session_write_replay", move |store| {
                            store.automation_write_with_policy(
                                &write_for_store,
                                frozen_policy,
                                scope_for_store,
                                UtcTimestamp::now(),
                                live_execution_policy,
                            )
                        })
                        .await;
                    return match replay {
                        Ok(mut response) => {
                            if matches!(&write, AutomationSessionWrite::Stop { .. }) {
                                response = self.enrich_session_stop_report(response, true).await?;
                            }
                            Ok(response)
                        }
                        Err(error @ LabError::OutcomeUnknown(_)) => Err(error),
                        Err(error) => {
                            self.reject_pending_lifecycle_request(&write, &error)
                                .await?;
                            Err(error)
                        }
                    };
                }
                Err(error)
            }
            Err(error) => {
                self.reject_pending_lifecycle_request(&write, &error)
                    .await?;
                Err(error)
            }
        }
    }

    /// Freeze the policy revision a Start names. A failure durably rejects
    /// the still-PENDING request before it is returned.
    async fn freeze_start_policy(
        &self,
        write: &AutomationSessionWrite,
        operation: &'static str,
    ) -> Result<Option<FrozenPolicyRevision>, LabError> {
        let AutomationSessionWrite::Start { policy_ref, .. } = write else {
            return Ok(None);
        };
        let reference = policy_ref.clone();
        let frozen = self
            .inner
            .database
            .call(operation, move |store| {
                Ok(store
                    .load_policy_revision(&reference)?
                    .map(|revision| revision.snapshot))
            })
            .await;
        if let Err(error) = &frozen {
            self.reject_pending_lifecycle_request(write, error).await?;
        }
        frozen
    }

    async fn replay_automation_write(
        &self,
        write: &AutomationSessionWrite,
        response: AutomationSessionCommandResponse,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let response = replayed_automation_response(response);
        if matches!(write, AutomationSessionWrite::Stop { .. }) {
            self.enrich_session_stop_report(response, false).await
        } else {
            Ok(response)
        }
    }

    async fn enrich_session_stop_report(
        &self,
        mut response: AutomationSessionCommandResponse,
        cancel_mock_orders: bool,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let session_id = response.session.session_id.clone();
        let read_facts = || async {
            let sid = session_id.clone();
            self.inner
                .database
                .call("automation_session_stop_facts", move |store| {
                    store.automation_session_stop_facts(&sid)
                })
                .await
                .map_err(|error| {
                    LabError::OutcomeUnknown(format!(
                        "session stop applied but remaining orders could not be read: {error}"
                    ))
                })
        };
        #[cfg(any(test, feature = "test-support"))]
        let (orders, strat_qty, user_qty, cancelled_count) = {
            let (mut orders, mut strat_qty, mut user_qty) = read_facts().await?;
            let mut cancelled_count = 0_u32;
            if cancel_mock_orders
                && response.session.mode == AutomationSessionMode::Mock
                && let Some((cancelled, reconciled_fill)) =
                    self.cancel_resting_mock_orders(&response, &orders).await
            {
                cancelled_count = cancelled;
                let prior_strat_qty = strat_qty;
                (orders, strat_qty, user_qty) = read_facts().await?;
                if reconciled_fill || prior_strat_qty != strat_qty {
                    // Ambiguous orders may have fills the owner cannot yet
                    // attribute to strategy or user inventory.
                    if orders.is_empty()
                        && self
                            .refresh_account(
                                AutomationSessionMode::Mock,
                                &response.session.account_identity,
                            )
                            .await
                            .is_ok()
                    {
                        (orders, strat_qty, user_qty) = read_facts().await?;
                    } else {
                        strat_qty = None;
                        user_qty = None;
                    }
                }
            }
            (orders, strat_qty, user_qty, cancelled_count)
        };
        #[cfg(not(any(test, feature = "test-support")))]
        let (orders, strat_qty, user_qty, cancelled_count) = {
            let _ = cancel_mock_orders;
            let (orders, strat_qty, user_qty) = read_facts().await?;
            (orders, strat_qty, user_qty, 0_u32)
        };
        let (remaining_open, unresolved): (Vec<_>, Vec<_>) =
            orders.into_iter().partition(|order| {
                matches!(
                    order.state,
                    AutomationOrderState::Open | AutomationOrderState::PartiallyFilled
                )
            });
        let unconfirmed: Vec<_> = unresolved
            .into_iter()
            .map(|order| order.client_identifier)
            .collect();

        let remaining_strat = strat_qty.and_then(|q| AssetQuantity::new(q).ok());
        let remaining_user = user_qty.and_then(|q| AssetQuantity::new(q).ok());

        let summary = format!(
            "Session stopped. Cancelled {} resting orders. Remaining open: {}, unconfirmed: {}. Strategy position: {:?}. User-held position: {:?}.",
            cancelled_count,
            remaining_open.len(),
            unconfirmed.len(),
            remaining_strat.map(crate::contracts::AssetQuantity::get),
            remaining_user.map(crate::contracts::AssetQuantity::get)
        );

        let stop_report = AutomationSessionStopReport {
            cancelled_order_count: cancelled_count,
            remaining_open_orders: remaining_open,
            unconfirmed_orders: unconfirmed,
            remaining_strategy_position: remaining_strat,
            user_held_position: remaining_user,
            summary: summary.clone(),
        };

        response.receipt.reason = Some(summary);
        response.stop_report = Some(stop_report);
        Ok(response)
    }

    #[cfg(any(test, feature = "test-support"))]
    async fn cancel_resting_mock_orders(
        &self,
        response: &AutomationSessionCommandResponse,
        orders: &[crate::contracts::AutomationOrderView],
    ) -> Option<(u32, bool)> {
        let mut attempted = false;
        let mut cancelled = 0_u32;
        let mut reconciled_fill = false;
        let mut sequence = response.session.sequence;
        for order in orders.iter().filter(|order| {
            matches!(
                order.state,
                AutomationOrderState::Open | AutomationOrderState::PartiallyFilled
            )
        }) {
            attempted = true;
            let write = AutomationSessionWrite::CancelOrder {
                request_id: RequestId::from_seed(&format!(
                    "stop-cancel:{}:{}",
                    response.receipt.request_id, order.client_identifier,
                )),
                session_id: response.session.session_id.clone(),
                expected_sequence: sequence,
                client_identifier: order.client_identifier.clone(),
            };
            match self.write_automation_session(write).await {
                Ok(receipt) => {
                    sequence = receipt.session.sequence;
                    if let Some(updated) = receipt.order {
                        cancelled += u32::from(updated.state == AutomationOrderState::Cancelled);
                        reconciled_fill |=
                            updated.executed_volume.get() > order.executed_volume.get();
                    }
                }
                Err(error) => tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "session_stop_cancel_order_failed",
                    identifier = %order.client_identifier,
                    %error
                ),
            }
        }
        attempted.then_some((cancelled, reconciled_fill))
    }

    /// Refusals decided before any venue read; each one is durably rejected.
    async fn account_flow_acknowledgement_refusal(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        confirmation: &str,
    ) -> Result<Option<LabError>, LabError> {
        if confirmation == crate::contracts::ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION {
            let id = session_id.clone();
            let policy = self.live_execution_policy();
            let session = self
                .inner
                .database
                .call(
                    "automation_acknowledge_account_flow_session",
                    move |store| {
                        store.automation_get_session_with_policy(&id, UtcTimestamp::now(), policy)
                    },
                )
                .await;
            let view = match session {
                Ok(view) => view,
                Err(LabError::InvalidConfig(message)) => {
                    return Ok(Some(
                        RefusalReasonCode::UnknownSession.invalid_config(message),
                    ));
                }
                Err(error) => return Err(error),
            };
            if view.mode != AutomationSessionMode::Live {
                return Ok(Some(RefusalReasonCode::NotLiveSession.invalid_config(
                    "acknowledge_account_flow applies only to LIVE sessions; a MOCK account \
                         has no external cash flow to acknowledge",
                )));
            }
            if !automation_mode_enabled(AutomationSessionMode::Live, self.live_execution_policy()) {
                return Ok(Some(RefusalReasonCode::LiveTradingDisabled.blocked_bare()));
            }
            let venue = self.automation_venue(AutomationSessionMode::Live);
            // Every failure refuses; only the mode mismatch has its own code.
            match verify_venue_mode(venue, AutomationSessionMode::Live) {
                Ok(()) => {}
                Err(LabError::BlockedEvidence(message)) => {
                    return Ok(Some(RefusalReasonCode::VenueModeMismatch.blocked(message)));
                }
                Err(error) => return Ok(Some(error)),
            }
            Ok(
                (venue.account_identity() != view.account_identity).then(|| {
                    RefusalReasonCode::AccountIdentityMismatch
                        .conflict("account adapter identity differs from the durable session scope")
                }),
            )
        } else {
            Ok(Some(
                RefusalReasonCode::ConfirmationRequired.invalid_config(format_args!(
                    "acknowledge_account_flow requires confirmation {}",
                    crate::contracts::ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION
                )),
            ))
        }
    }

    /// Read the session's LIVE account fresh through its venue adapter and let
    /// the storage owner compute and bind the acknowledged difference. A failed
    /// venue read leaves the request PENDING so the same request id can retry.
    async fn acknowledge_account_flow(
        &self,
        write: AutomationSessionWrite,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let AutomationSessionWrite::AcknowledgeAccountFlow {
            request_id,
            session_id,
            confirmation,
            ..
        } = &write
        else {
            return Err(LabError::Internal(
                "account-flow acknowledgement received another command".into(),
            ));
        };
        let request_id = request_id.clone();
        let refusal = self
            .account_flow_acknowledgement_refusal(session_id, confirmation)
            .await?;
        if let Some(error) = refusal {
            self.reject_pending_lifecycle_request(&write, &error)
                .await?;
            return Err(error);
        }
        let venue = self.automation_venue(AutomationSessionMode::Live);
        let balances = to_upbit_balances(venue.account_balances().await.map_err(client_error)?);
        // Same receipt-clock binding as every other private account read.
        let observed_at = UtcTimestamp::now();
        let live_execution_policy = self.live_execution_policy();
        let write_for_store = write.clone();
        let result = self
            .inner
            .database
            .call("automation_acknowledge_account_flow", move |store| {
                store.automation_acknowledge_account_flow_with_policy(
                    &write_for_store,
                    observed_at,
                    &balances,
                    live_execution_policy,
                )
            })
            .await;
        match result {
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let readback = self.read_automation_request(&request_id).await?;
                if let Some(response) = response_from_readback(readback, &write)? {
                    return self.replay_automation_write(&write, response).await;
                }
                Err(error)
            }
            other => other,
        }
    }

    /// Execute an AI-directed tactical order on a RUNNING LIVE session through
    /// the full durable admission, capital-allocation, liquidity-guard, and
    /// stop-loss stack.
    #[expect(
        clippy::too_many_lines,
        reason = "tactical order validates live readiness, refreshes account and orderbook, commits receipt + intent atomically, and dispatches"
    )]
    async fn execute_tactical_order(
        &self,
        write: AutomationSessionWrite,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let AutomationSessionWrite::TacticalOrder {
            request_id,
            session_id,
            side,
            ..
        } = &write
        else {
            return Err(LabError::Internal(
                "execute_tactical_order received another command".into(),
            ));
        };
        let request_id = request_id.clone();
        let session_id = session_id.clone();
        let side = *side;
        if let Err(error) = write.validate_tactical_order() {
            self.reject_pending_lifecycle_request(&write, &error)
                .await?;
            return Err(error);
        }
        let policy = self.live_execution_policy();
        let id_for_load = session_id.clone();
        let view = match self
            .inner
            .database
            .call("automation_tactical_order_session", move |store| {
                store.automation_get_session_with_policy(&id_for_load, UtcTimestamp::now(), policy)
            })
            .await
        {
            Ok(view) => view,
            Err(error) => {
                self.reject_pending_lifecycle_request(&write, &error)
                    .await?;
                return Err(error);
            }
        };
        let preflight_refusal = if view.mode != AutomationSessionMode::Live {
            Some(LabError::InvalidConfig(
                "tactical_order applies only to LIVE automation sessions".into(),
            ))
        } else if view.state != crate::contracts::AutomationSessionState::Running {
            Some(LabError::Conflict(format!(
                "tactical_order requires a RUNNING LIVE session (current state: {:?})",
                view.state
            )))
        } else if !automation_mode_enabled(AutomationSessionMode::Live, policy) {
            Some(LabError::BlockedEvidence("LIVE_TRADING_DISABLED".into()))
        } else if !crate::jobs::realtime_runtime::live_private_readiness_is_open(
            self,
            AutomationSessionMode::Live,
        ) {
            Some(LabError::BlockedEvidence(
                "PRIVATE_ACCOUNT_RECOVERY_REQUIRED".into(),
            ))
        } else if !self.inner.automation_live_venue.live_trading_enabled() {
            Some(LabError::BlockedEvidence(
                "LIVE_ORDER_SENDING_DISABLED".into(),
            ))
        } else {
            let venue = self.automation_venue(AutomationSessionMode::Live);
            match verify_venue_mode(venue, AutomationSessionMode::Live) {
                Err(error) => Some(error),
                Ok(()) if venue.account_identity() != view.account_identity => {
                    Some(LabError::Conflict(
                        "account adapter identity differs from the durable session scope".into(),
                    ))
                }
                Ok(()) => None,
            }
        };
        if let Some(error) = preflight_refusal {
            self.reject_pending_lifecycle_request(&write, &error)
                .await?;
            return Err(error);
        }

        if let Err(error) = self
            .refresh_account(AutomationSessionMode::Live, &view.account_identity)
            .await
        {
            self.reject_pending_lifecycle_request(&write, &error)
                .await?;
            return Err(error);
        }
        let resolved_book = self
            .resolve_orderbook_snapshot(
                &view.market,
                crate::contracts::MicrostructureSourcePreference::RealtimeOrRest,
                view.risk.max_orderbook_age_seconds,
            )
            .await;
        let mark_price = match resolved_book {
            Ok(Some((book, _))) => match side {
                crate::contracts::AutomationSide::Bid => book.best_ask_price,
                crate::contracts::AutomationSide::Ask => book.best_bid_price,
            },
            Ok(None) => {
                let error = LabError::BlockedEvidence(format!(
                    "ORDERBOOK_UNAVAILABLE: no fresh orderbook available for tactical order on {}",
                    view.market.code()
                ));
                self.reject_pending_lifecycle_request(&write, &error)
                    .await?;
                return Err(error);
            }
            Err(error) => {
                self.reject_pending_lifecycle_request(&write, &error)
                    .await?;
                return Err(error);
            }
        };

        let now = UtcTimestamp::now();
        let write_for_store = write.clone();
        let committed = self
            .inner
            .database
            .call("automation_record_tactical_order", move |store| {
                store.automation_record_tactical_order_with_policy(
                    &write_for_store,
                    mark_price,
                    now,
                    policy,
                )
            })
            .await;
        let (mut response, intent_id) = match committed {
            Ok(pair) => pair,
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let readback = self.read_automation_request(&request_id).await?;
                if let Some(replayed) = response_from_readback(readback, &write)? {
                    return self.replay_automation_write(&write, replayed).await;
                }
                return Err(error);
            }
            Err(error) => return Err(error),
        };

        // Immediately admit & dispatch the tactical intent through the full
        // LIVE guard, capital-allocation, and order-dispatch pipeline.
        let dispatch_outcome = match self
            .load_runtime_record(&session_id, UtcTimestamp::now())
            .await
        {
            Ok(record) => self.process_pending_intents(&record).await.map(|_| ()),
            Err(error) => Err(error),
        };
        if let Err(error) = &dispatch_outcome {
            tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_tactical_order_dispatch_error",
                session_id = %session_id,
                intent_id = %intent_id,
                error = %error
            );
        }

        let identifier = crate::contracts::AutomationOrderIdentifier::from_intent(&intent_id);
        let order = self.read_order_view(&identifier).await?;
        let id_for_refresh = session_id.clone();
        if let Ok(latest_view) = self
            .inner
            .database
            .call("automation_tactical_order_refresh_session", move |store| {
                store.automation_get_session_with_policy(
                    &id_for_refresh,
                    UtcTimestamp::now(),
                    policy,
                )
            })
            .await
        {
            response.session = latest_view;
        }
        if let Some(order_view) = order {
            response.receipt.reason = Some(format!(
                "Tactical order {} state {:?}",
                order_view.client_identifier.as_str(),
                order_view.state
            ));
            response.order = Some(order_view);
        } else if let Err(error) = dispatch_outcome {
            response.receipt.reason = Some(format!(
                "Tactical intent {} recorded; admission/dispatch deferred or rejected: {error}",
                intent_id.as_str()
            ));
        } else {
            let decision = self
                .automation_session_query(crate::contracts::AutomationSessionQuery::Decision {
                    session_id: session_id.clone(),
                    intent_id: intent_id.clone(),
                })
                .await
                .ok();
            let events = self
                .automation_session_query(crate::contracts::AutomationSessionQuery::Events {
                    session_id: session_id.clone(),
                    cursor: None,
                    limit: 50,
                    tail: true,
                })
                .await
                .ok();
            let intent_state = decision
                .as_ref()
                .and_then(|value| {
                    value
                        .get("decision")
                        .and_then(|inner| inner.get("state"))
                        .or_else(|| value.get("state"))
                })
                .and_then(serde_json::Value::as_str);
            let reject_reason = events
                .as_ref()
                .and_then(|value| value.get("items"))
                .and_then(serde_json::Value::as_array)
                .and_then(|list| {
                    list.iter().rev().find_map(|event| {
                        let kind = event.get("kind").and_then(serde_json::Value::as_str)?;
                        let detail = event.get("detail")?;
                        if kind == "INTENT_REJECTED"
                            && detail.get("intent_id").and_then(serde_json::Value::as_str)
                                == Some(intent_id.as_str())
                        {
                            detail
                                .get("reason")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        } else {
                            None
                        }
                    })
                });
            if let Some(reason) = reject_reason {
                let state = intent_state.unwrap_or("REJECTED");
                response.receipt.reason = Some(format!(
                    "Tactical intent {} {state}: {reason}",
                    intent_id.as_str()
                ));
            }
        }
        self.sync_sleep_inhibitor().await;
        Ok(response)
    }

    /// Release a STOPPED LIVE session's whole remaining position claim under
    /// an operator approval, for coins the owner sold or moved outside the
    /// app. Nothing is sold and no fill is recorded; see
    /// `Store::automation_release_session_position`. An unknown outcome is
    /// resolved by retrying the same request id, which replays.
    ///
    /// # Errors
    /// The store's classified refusals, request-id conflicts and failures.
    pub async fn release_session_position(
        &self,
        request: AutomationPositionReleaseRequest,
        _approval: crate::control_services::OperatorApproval,
    ) -> Result<AutomationPositionRelease, LabError> {
        let now = UtcTimestamp::now();
        self.inner
            .database
            .call("automation_release_session_position", move |store| {
                store.automation_release_session_position(&request, "OPERATOR_APPROVAL", now)
            })
            .await
    }

    async fn reject_pending_lifecycle_request(
        &self,
        write: &AutomationSessionWrite,
        error: &LabError,
    ) -> Result<(), LabError> {
        let account_identity = match write {
            AutomationSessionWrite::Start { mode, .. } => {
                Some(self.automation_venue(*mode).account_identity())
            }
            _ => None,
        };
        let write = write.clone();
        let reason = bounded_reason(&error.to_string());
        self.inner
            .database
            .call(
                "automation_reject_unapplied_lifecycle_request",
                move |store| {
                    store.automation_reject_lifecycle_request(
                        &write,
                        account_identity.as_deref(),
                        &reason,
                    )
                },
            )
            .await
    }
}

pub(super) fn automation_request_id(write: &AutomationSessionWrite) -> &RequestId {
    match write {
        AutomationSessionWrite::Start { request_id, .. }
        | AutomationSessionWrite::Pause { request_id, .. }
        | AutomationSessionWrite::Resume { request_id, .. }
        | AutomationSessionWrite::Stop { request_id, .. }
        | AutomationSessionWrite::CancelOrder { request_id, .. }
        | AutomationSessionWrite::RecordBaseline { request_id, .. }
        | AutomationSessionWrite::AcknowledgeAccountFlow { request_id, .. }
        | AutomationSessionWrite::SetWindow { request_id, .. }
        | AutomationSessionWrite::TacticalOrder { request_id, .. } => request_id,
    }
}

/// Replay a request from its durable readback. Only an account-flow
/// acknowledgement answers with a classified refusal, so only its stored
/// rejection is read back with a reason code; any other command's rejection
/// replays as the plain conflict the store's own replay returns, whatever its
/// text looks like.
pub(super) fn response_from_readback(
    readback: AutomationSessionRequestReadback,
    write: &AutomationSessionWrite,
) -> Result<Option<AutomationSessionCommandResponse>, LabError> {
    match readback.state {
        AutomationRequestReadbackState::Applied => readback.response.map(Some).ok_or_else(|| {
            LabError::DataCorrupt("applied automation request omitted response".into())
        }),
        AutomationRequestReadbackState::Rejected => {
            let reason = readback
                .reason
                .unwrap_or_else(|| "automation request was rejected".into());
            Err(
                if matches!(write, AutomationSessionWrite::AcknowledgeAccountFlow { .. }) {
                    LabError::replayed_rejection(reason)
                } else {
                    LabError::Conflict(reason)
                },
            )
        }
        AutomationRequestReadbackState::Pending => Ok(None),
        AutomationRequestReadbackState::NotRecorded => {
            Err(LabError::OutcomeUnknown(readback.reason.unwrap_or_else(
                || "automation request is not recorded".into(),
            )))
        }
    }
}

pub(super) fn replayed_automation_response(
    mut response: AutomationSessionCommandResponse,
) -> AutomationSessionCommandResponse {
    response.receipt.outcome = AutomationCommandOutcome::Replayed;
    response
}
