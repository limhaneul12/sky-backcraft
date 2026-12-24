//! Pending-intent admission: signal checks, order sizing and reservation.

use super::account::validate_account_position_freshness;
use super::decision::{cross_source_fetch_plan, feed_causal_sources, restore_checkpoint};
use super::{
    AUTOMATION_LIVE_DISABLED_REASON, age_seconds, automation_mode_enabled, bounded_reason,
    verify_venue_mode,
};
use crate::contracts::{
    AssetQuantity, AutomationIntentId, AutomationOrderIdentifier, AutomationOrderKind,
    AutomationOrderRequest, AutomationOrderState, AutomationSessionMode, AutomationSessionState,
    AutomationSide, LabError, PriceKrw, QuoteAmount, UtcTimestamp, Weight,
};
use crate::jobs::JobService;
use backcraft_engine::automation::{
    AutomationAccountPosition, AutomationOrderAdmission, AutomationPendingIntent,
    AutomationRuntimeRecord, VerifiedMarketRules,
};
use backcraft_storage::storage::{
    ACCOUNT_SNAPSHOT_PREDATES_FEE_REASON, ACCOUNT_SNAPSHOT_PREDATES_FILL_REASON,
};
use rust_decimal::Decimal;
use serde_json::Value;

#[derive(Debug, Clone)]
pub(super) struct PlannedOrder {
    pub(super) side: AutomationSide,
    pub(super) order: AutomationOrderKind,
    pub(super) requested_notional: QuoteAmount,
    pub(super) asset_reserve: AssetQuantity,
}

/// Whether the last account read was refused only because a fill or its fee was
/// booked after it; a newer read settles that.
pub(super) fn account_read_predates_booking(error: &LabError) -> bool {
    matches!(
        error,
        LabError::BlockedEvidence(reason)
            if reason == ACCOUNT_SNAPSHOT_PREDATES_FILL_REASON
                || reason == ACCOUNT_SNAPSHOT_PREDATES_FEE_REASON
    )
}

impl JobService {
    pub(super) async fn process_pending_intents(
        &self,
        record: &AutomationRuntimeRecord,
    ) -> Result<bool, LabError> {
        let pending = self.load_pending_intents(&record.view.session_id).await?;
        if pending.is_empty() {
            return Ok(false);
        }
        let now = UtcTimestamp::now();
        let Some(intent) = pending.into_iter().next() else {
            return Ok(false);
        };
        if intent.session_id != record.view.session_id
            || intent.observation_id != intent.observation.id
        {
            self.reject_intent(
                &intent.intent_id,
                "PENDING_INTENT_IDENTITY_MISMATCH",
                UtcTimestamp::now(),
            )
            .await?;
            return Ok(true);
        }
        let stale = age_seconds(now, intent.decision_time)?
            > i64::from(record.view.risk.max_feed_age_seconds);
        let is_intrabar_or_tactical =
            backcraft_storage::storage::is_intrabar_or_tactical_evaluation(&intent.evaluation_json);
        let current = if is_intrabar_or_tactical {
            record
                .view
                .last_finalized_candle_at
                .is_none_or(|last| intent.decision_time > last)
        } else {
            record.view.last_finalized_candle_at == Some(intent.decision_time)
        };
        if stale || !current {
            self.reject_intent(
                &intent.intent_id,
                if stale {
                    "FEED_STALE"
                } else {
                    "SUPERSEDED_BY_CURRENT_CAUSAL_CANDLE"
                },
                UtcTimestamp::now(),
            )
            .await?;
            return Ok(true);
        }
        if matches!(
            record.view.state,
            AutomationSessionState::NeedsReconciliation | AutomationSessionState::Paused
        ) {
            if intent
                .evaluation_json
                .get(backcraft_storage::storage::PROTECTIVE_EXIT_MARKER)
                .is_some()
            {
                Box::pin(self.admit_protective_exit(record, &intent)).await?;
                return Ok(true);
            }
            // In the protective scope a strategy intent can never be
            // admitted, and left PENDING it would hold off the protective
            // stop now and block Resume later.
            if super::in_protective_scope(&record.view) {
                let reason = if record.view.state == AutomationSessionState::Paused {
                    "SESSION_PAUSED_BEFORE_ADMISSION"
                } else {
                    "ACCOUNT_FLOW_FENCE_BEFORE_ADMISSION"
                };
                self.reject_intent(&intent.intent_id, reason, UtcTimestamp::now())
                    .await?;
                return Ok(false);
            }
            // A process-restart claim is restored only after the fresh
            // account/position and order readback CAS succeeds.
            return Ok(true);
        }
        if record.view.state != AutomationSessionState::Running {
            return Ok(true);
        }
        Box::pin(self.admit_pending_intent(record, &intent)).await?;
        Ok(true)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one admission path keeps signal freshness, account authority, market rules and reservation ordered"
    )]
    pub(super) async fn admit_pending_intent(
        &self,
        record: &AutomationRuntimeRecord,
        intent: &AutomationPendingIntent,
    ) -> Result<(), LabError> {
        let mode = record.view.mode;
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return self
                .reject_intent(
                    &intent.intent_id,
                    AUTOMATION_LIVE_DISABLED_REASON,
                    UtcTimestamp::now(),
                )
                .await;
        }
        if !crate::jobs::realtime_runtime::live_private_readiness_is_open(self, mode) {
            self.record_admission_deferral(
                &record.view.session_id,
                crate::contracts::AdmissionDeferredTarget::PendingIntent(intent.intent_id.clone()),
                crate::contracts::AdmissionDeferredReason::PrivateAccountRecoveryRequired,
                None,
            )
            .await?;
            return Ok(());
        }
        let is_intrabar_or_tactical =
            backcraft_storage::storage::is_intrabar_or_tactical_evaluation(&intent.evaluation_json);
        // Keep the restored source-checkpoint future out of the order-admission frame.
        // Intrabar stops and tactical orders never block on cross-interval indicator warmup.
        if !is_intrabar_or_tactical && !Box::pin(self.pending_intent_sources_ready(record)).await? {
            return Ok(());
        }
        let admission_gate = (mode == AutomationSessionMode::Live)
            .then(|| self.inner.automation_live_venue.live_order_send_gate())
            .flatten();
        let admission_generation = admission_gate
            .as_ref()
            .map(backcraft_upbit::upbit::live_order_control::LiveOrderSendGate::generation);
        if admission_gate
            .as_ref()
            .is_some_and(|gate| !gate.is_enabled())
        {
            return self
                .reject_intent(
                    &intent.intent_id,
                    "LIVE_ORDER_SENDING_DISABLED",
                    UtcTimestamp::now(),
                )
                .await;
        }
        if intent.action != "BUY" && intent.action != "SELL" {
            return self
                .reject_intent(
                    &intent.intent_id,
                    "INVALID_PENDING_ACTION",
                    UtcTimestamp::now(),
                )
                .await;
        }
        // A BUY needs both its decision and now inside the current window:
        // the window may have moved (set_window), or admission was deferred
        // past `active_until`. The send claim rechecks now.
        let now = UtcTimestamp::now();
        if intent.action == "BUY"
            && [intent.decision_time, now].into_iter().any(|at| {
                !crate::contracts::inside_active_window(
                    record.view.active_from,
                    record.view.active_until,
                    at,
                )
            })
        {
            return self
                .reject_intent(
                    &intent.intent_id,
                    "OUTSIDE_ACTIVE_WINDOW",
                    UtcTimestamp::now(),
                )
                .await;
        }
        if intent.decision_time != intent.observation.candle.close_time_utc
            || intent.decision_mark != intent.observation.candle.close
        {
            return self
                .reject_intent(
                    &intent.intent_id,
                    "PENDING_INTENT_SOURCE_MISMATCH",
                    UtcTimestamp::now(),
                )
                .await;
        }
        let evaluation_time = serde_json::from_value::<UtcTimestamp>(
            intent
                .evaluation_json
                .get("decision_time_utc")
                .cloned()
                .unwrap_or(Value::Null),
        );
        let target_weight = serde_json::from_value::<Weight>(
            intent
                .evaluation_json
                .get("constrained_target_weight")
                .cloned()
                .unwrap_or(Value::Null),
        );
        let (evaluation_time, target_weight) = match (evaluation_time, target_weight) {
            (Ok(time), Ok(weight)) => (time, weight),
            (Err(error), _) | (_, Err(error)) => {
                return self
                    .reject_intent(
                        &intent.intent_id,
                        &format!("PENDING_EVALUATION_CORRUPT: {error}"),
                        UtcTimestamp::now(),
                    )
                    .await;
            }
        };
        if evaluation_time != intent.decision_time {
            return self
                .reject_intent(
                    &intent.intent_id,
                    "PENDING_EVALUATION_TIME_MISMATCH",
                    UtcTimestamp::now(),
                )
                .await;
        }
        let now = UtcTimestamp::now();
        if age_seconds(now, intent.decision_time)?
            > i64::from(record.view.risk.max_feed_age_seconds)
        {
            return self
                .reject_intent(&intent.intent_id, "FEED_STALE", now)
                .await;
        }
        self.refresh_account(mode, &record.account_identity).await?;
        let position = self
            .read_account_position(
                &record.view.session_id,
                intent.decision_mark,
                UtcTimestamp::now(),
            )
            .await;
        let position = match position {
            Ok(position) => position,
            Err(error) => {
                return self.reject_or_await_account_read(intent, &error).await;
            }
        };
        if let Err(error) = validate_account_position_freshness(
            &position,
            UtcTimestamp::now(),
            record.view.risk.max_balance_age_seconds,
        ) {
            return self.reject_intent_for(&intent.intent_id, &error).await;
        }
        let plan = if let Some(tactical) = intent
            .evaluation_json
            .get(backcraft_storage::storage::TACTICAL_ORDER_MARKER)
            .filter(|value| value.is_object())
        {
            match plan_tactical_order(tactical, &position, intent.decision_mark) {
                Ok(Some(plan)) => plan,
                Ok(None) => {
                    return self
                        .reject_intent(
                            &intent.intent_id,
                            "TACTICAL_ORDER_COMPUTED_ZERO_SIZE",
                            UtcTimestamp::now(),
                        )
                        .await;
                }
                Err(error) => {
                    return self.reject_intent_for(&intent.intent_id, &error).await;
                }
            }
        } else {
            match plan_order(target_weight, &position, intent.decision_mark) {
                Ok(Some(plan)) => plan,
                Ok(None) => {
                    return self
                        .reject_intent(
                            &intent.intent_id,
                            "POSITION_ALREADY_AT_FROZEN_TARGET",
                            UtcTimestamp::now(),
                        )
                        .await;
                }
                Err(error) => {
                    return self.reject_intent_for(&intent.intent_id, &error).await;
                }
            }
        };
        if (intent.action == "BUY" && plan.side != AutomationSide::Bid)
            || (intent.action == "SELL" && plan.side != AutomationSide::Ask)
        {
            return self
                .reject_intent(
                    &intent.intent_id,
                    "ACCOUNT_POSITION_CHANGED_AFTER_SIGNAL",
                    UtcTimestamp::now(),
                )
                .await;
        }
        let plan = if mode == AutomationSessionMode::Live {
            // The view as of the account read just taken.
            let current = self
                .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                .await?;
            match fit_live_plan_to_session(plan, &current.view, intent.decision_mark) {
                Ok(Some(plan)) => plan,
                Ok(None) => {
                    return self
                        .reject_intent(
                            &intent.intent_id,
                            "NO_SESSION_OWNED_SELLABLE_QUANTITY",
                            UtcTimestamp::now(),
                        )
                        .await;
                }
                Err(error) => {
                    return self.reject_intent_for(&intent.intent_id, &error).await;
                }
            }
        } else {
            plan
        };
        let venue = self.automation_venue(mode);
        if let Err(error) = verify_venue_mode(venue, mode) {
            return self.reject_intent_for(&intent.intent_id, &error).await;
        }
        let chance = match venue.order_chance(&record.view.market).await {
            Ok(chance) => chance,
            Err(error) => {
                return self.reject_intent_for(&intent.intent_id, &error).await;
            }
        };
        let rules = match self.verify_and_cache_market_rules(
            &record.account_identity,
            &record.view.market,
            &chance,
            mode,
        ) {
            Ok(rules) => rules,
            Err(error) => {
                return self.reject_intent_for(&intent.intent_id, &error).await;
            }
        };
        let plan = match fit_buy_to_unreserved_cash(plan, position.unreserved_krw, rules.bid_fee) {
            Ok(plan) => plan,
            Err(error) => {
                return self.reject_intent_for(&intent.intent_id, &error).await;
            }
        };
        if mode == AutomationSessionMode::Live
            && !Box::pin(self.enforce_live_market_entry_guard(record, &intent.intent_id, &plan))
                .await?
        {
            return Ok(());
        }
        if mode == AutomationSessionMode::Live
            && !Box::pin(self.enforce_live_orderbook_liquidity_guard(
                record,
                &intent.intent_id,
                &plan,
                position.actual_qty,
            ))
            .await?
        {
            return Ok(());
        }
        let admission = match make_admission(
            record,
            &intent.intent_id,
            intent.action.as_str(),
            plan,
            &rules,
            &intent.evaluation_json,
            intent.decision_time,
            intent.decision_mark,
        ) {
            Ok(admission) => admission,
            Err(error) => {
                return self.reject_intent_for(&intent.intent_id, &error).await;
            }
        };
        let identifier = admission.request.client_identifier.clone();
        let now = UtcTimestamp::now();
        let live_execution_policy = self.live_execution_policy();
        let result = self
            .inner
            .database
            .call("automation_admit_order", move |store| {
                // This synchronous owner check orders the old decision against
                // OFF's durable sweep. No await separates it from reservation.
                if admission_gate
                    .as_ref()
                    .zip(admission_generation)
                    .is_some_and(|(gate, generation)| {
                        !gate.is_enabled() || gate.generation() != generation
                    })
                {
                    return Err(LabError::BlockedEvidence(
                        "LIVE_ORDER_SEND_GENERATION_CHANGED".into(),
                    ));
                }
                store.automation_admit_order_with_policy(admission, now, live_execution_policy)
            })
            .await;
        match result {
            Ok(_order) => {
                self.dispatch_reserved_by_identifier(
                    &identifier,
                    mode,
                    &record.view.session_id,
                    Some(chance),
                )
                .await
            }
            Err(error) => {
                // Admission has no venue effect. Exact identifier readback
                // resolves a lost SQLite reply before any send is considered.
                let readback = self.read_order_view(&identifier).await?;
                if let Some(order) = readback {
                    if order.state == AutomationOrderState::Reserved
                        && record.view.state == AutomationSessionState::Running
                    {
                        self.dispatch_reserved_by_identifier(
                            &identifier,
                            mode,
                            &record.view.session_id,
                            Some(chance),
                        )
                        .await?;
                    }
                    return Ok(());
                }
                if matches!(error, LabError::OutcomeUnknown(_)) {
                    return Err(error);
                }
                self.reject_or_await_account_read(intent, &error).await
            }
        }
    }

    /// Admit the protective SELL a hard stop decided under the account-flow
    /// fence (`decision::protective_stop_under_fence`) through the storage
    /// protective-exit class. Every refusal rejects the intent in this pass:
    /// a PENDING intent would stop the fenced session's candle cursor, which
    /// the acknowledgement needs. The next fresh bar judges the stop again.
    #[expect(
        clippy::too_many_lines,
        reason = "one protective admission keeps send gate, account read, own-coin size, market rules and reservation ordered"
    )]
    async fn admit_protective_exit(
        &self,
        record: &AutomationRuntimeRecord,
        intent: &AutomationPendingIntent,
    ) -> Result<(), LabError> {
        let mode = record.view.mode;
        let reject = |reason: String| async move {
            self.reject_intent(&intent.intent_id, &reason, UtcTimestamp::now())
                .await
        };
        if mode != AutomationSessionMode::Live
            || !automation_mode_enabled(mode, self.live_execution_policy())
        {
            return reject(AUTOMATION_LIVE_DISABLED_REASON.into()).await;
        }
        if !crate::jobs::realtime_runtime::live_private_readiness_is_open(self, mode) {
            return reject("PRIVATE_ACCOUNT_RECOVERY_REQUIRED".into()).await;
        }
        // Unlike a strategy admission, a missing gate is not taken as open.
        let Some(gate) = self
            .inner
            .automation_live_venue
            .live_order_send_gate()
            .filter(backcraft_upbit::upbit::live_order_control::LiveOrderSendGate::is_enabled)
        else {
            return reject("LIVE_ORDER_SENDING_DISABLED".into()).await;
        };
        let generation = gate.generation();
        let evaluation_time = intent
            .evaluation_json
            .get("decision_time_utc")
            .cloned()
            .map(serde_json::from_value::<UtcTimestamp>);
        if intent.action != "SELL"
            || intent.decision_time != intent.observation.candle.close_time_utc
            || intent.decision_mark != intent.observation.candle.close
            || !matches!(evaluation_time, Some(Ok(time)) if time == intent.decision_time)
        {
            return reject("PENDING_INTENT_SOURCE_MISMATCH".into()).await;
        }
        // The ordinary read: a still-divergent read is recorded and fences,
        // and a pure KRW inflow is acknowledged under its usual
        // preconditions, so RUNNING strategies keep running through a
        // deposit. Either clears a fenced session to PAUSED at most, which
        // keeps the stop; only a session that left the protective scope
        // sends no exit.
        match self.refresh_account(mode, &record.account_identity).await {
            Ok(()) => {}
            Err(LabError::BlockedEvidence(reason))
                if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED") => {}
            Err(error @ LabError::Cancelled(_)) if self.inner.stop.is_cancelled() => {
                return Err(error);
            }
            Err(error) => return reject(error.to_string()).await,
        }
        let current = self
            .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
            .await?;
        if !super::in_protective_scope(&current.view) {
            return reject("PROTECTIVE_EXIT_FENCE_CLEARED_BY_ACCOUNT_READ".into()).await;
        }
        let facts = match self
            .read_protective_exit_facts(&record.view.session_id, intent.decision_mark)
            .await
        {
            Ok(facts) => facts,
            Err(error) => return reject(error.to_string()).await,
        };
        let volume = facts.sellable_quantity;
        if volume.get() <= Decimal::ZERO {
            return reject("NO_SESSION_OWNED_SELLABLE_QUANTITY".into()).await;
        }
        let venue = self.automation_venue(mode);
        if let Err(error) = verify_venue_mode(venue, mode) {
            return reject(error.to_string()).await;
        }
        let chance = match venue.order_chance(&record.view.market).await {
            Ok(chance) => chance,
            Err(error) => return reject(error.to_string()).await,
        };
        let rules = match self.verify_and_cache_market_rules(
            &record.account_identity,
            &record.view.market,
            &chance,
            mode,
        ) {
            Ok(rules) => rules,
            Err(error) => return reject(error.to_string()).await,
        };
        let admission = volume
            .get()
            .checked_mul(intent.decision_mark.get())
            .ok_or_else(|| {
                LabError::AccountingInvariant("protective exit notional overflow".into())
            })
            .and_then(QuoteAmount::new)
            .and_then(|requested_notional| {
                let plan = PlannedOrder {
                    side: AutomationSide::Ask,
                    order: AutomationOrderKind::MarketSell { volume },
                    requested_notional,
                    asset_reserve: volume,
                };
                // The stop is never blocked or delayed by the book (owner
                // decision 2026-12-16): its expected slippage is only logged.
                self.log_non_blocking_exit_liquidity(record, &intent.intent_id, &plan);
                make_admission(
                    record,
                    &intent.intent_id,
                    "SELL",
                    plan,
                    &rules,
                    &intent.evaluation_json,
                    intent.decision_time,
                    intent.decision_mark,
                )
            });
        let admission = match admission {
            Ok(admission) => admission,
            Err(error) => return reject(error.to_string()).await,
        };
        let identifier = admission.request.client_identifier.clone();
        let now = UtcTimestamp::now();
        let live_execution_policy = self.live_execution_policy();
        let result = self
            .inner
            .database
            .call("automation_admit_protective_exit", move |store| {
                if !gate.is_enabled() || gate.generation() != generation {
                    return Err(LabError::BlockedEvidence(
                        "LIVE_ORDER_SEND_GENERATION_CHANGED".into(),
                    ));
                }
                store.automation_admit_protective_exit_with_policy(
                    admission,
                    now,
                    live_execution_policy,
                )
            })
            .await;
        tracing::warn!(
            target: crate::log_target::AUTOMATION_SERVICE,
            event = "automation_protective_exit_under_account_flow_fence",
            session_id = %record.view.session_id,
            client_identifier = %identifier,
            volume = %volume.get(),
            admitted = result.is_ok(),
            "hard stop kept running under the reconciliation fence"
        );
        if let Err(error) = result {
            // Exact readback resolves a lost SQLite reply before any send.
            match self.read_order_view(&identifier).await? {
                Some(order) if order.state == AutomationOrderState::Reserved => {}
                Some(_) => return Ok(()),
                None if matches!(error, LabError::OutcomeUnknown(_)) => return Err(error),
                None => return reject(error.to_string()).await,
            }
        }
        self.dispatch_reserved_by_identifier(
            &identifier,
            mode,
            &record.view.session_id,
            Some(chance),
        )
        .await
    }

    pub(super) async fn record_admission_deferral(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        target: crate::contracts::AdmissionDeferredTarget,
        reason: crate::contracts::AdmissionDeferredReason,
        detail: Option<String>,
    ) -> Result<(), LabError> {
        let id = session_id.clone();
        let observed_at = UtcTimestamp::now();
        self.inner
            .database
            .call("automation_record_admission_deferral", move |store| {
                store
                    .automation_record_admission_deferral(
                        &id,
                        &target,
                        reason,
                        detail.as_deref(),
                        observed_at,
                    )
                    .map(|_| ())
            })
            .await
    }

    pub(super) async fn reject_intent(
        &self,
        intent_id: &AutomationIntentId,
        reason: &str,
        now: UtcTimestamp,
    ) -> Result<(), LabError> {
        let id = intent_id.clone();
        let reason = bounded_reason(reason);
        self.inner
            .database
            .call("automation_reject_intent", move |store| {
                store.automation_reject_intent(&id, &reason, now)
            })
            .await
    }

    /// `reject_intent` now, with the failed step's error as the reason.
    async fn reject_intent_for(
        &self,
        intent_id: &AutomationIntentId,
        error: &(impl std::fmt::Display + Sync),
    ) -> Result<(), LabError> {
        self.reject_intent(intent_id, &error.to_string(), UtcTimestamp::now())
            .await
    }

    /// `reject_intent_for`, but a SELL stays PENDING while the account read
    /// predates a booking: the next pass reads the account before it admits.
    /// The decision's age still bounds the wait (`FEED_STALE`).
    async fn reject_or_await_account_read(
        &self,
        intent: &AutomationPendingIntent,
        error: &LabError,
    ) -> Result<(), LabError> {
        if intent.action == "SELL" && account_read_predates_booking(error) {
            tracing::info!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_exit_admission_awaits_account_read",
                session_id = %intent.session_id,
                intent_id = %intent.intent_id,
                reason = %error
            );
            return Ok(());
        }
        self.reject_intent_for(&intent.intent_id, error).await
    }

    async fn pending_intent_sources_ready(
        &self,
        record: &AutomationRuntimeRecord,
    ) -> Result<bool, LabError> {
        if record
            .frozen_policy
            .definition
            .source_requirements_for_market(&record.view.market, record.view.decision_interval)
            .is_empty()
        {
            return Ok(true);
        }
        let now = UtcTimestamp::now();
        let current = self
            .load_runtime_record(&record.view.session_id, now)
            .await?;
        if current.view.state != AutomationSessionState::Running {
            return Ok(false);
        }
        let mut checkpoint = restore_checkpoint(&current)?;
        let checked = async {
            let sources = self
                .load_cross_interval_bars(cross_source_fetch_plan(&checkpoint, now)?)
                .await?;
            feed_causal_sources(&mut checkpoint, &sources, now)?;
            let cursors = checkpoint.evaluator.cross_last_close();
            Ok::<bool, LabError>(
                checkpoint
                    .evaluator
                    .cross_source_indicators()
                    .iter()
                    .all(|(id, _, _, _)| cursors.contains_key(id)),
            )
        }
        .await;
        match checked {
            Ok(ready) => Ok(ready),
            Err(LabError::BlockedEvidence(_)) => Ok(false),
            Err(error @ LabError::DataGap(_)) => {
                self.hold_automation_source_gap(&current, &error).await?;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }
}

pub(super) fn plan_order(
    target_weight: Weight,
    position: &AutomationAccountPosition,
    mark: PriceKrw,
) -> Result<Option<PlannedOrder>, LabError> {
    if mark.get() <= Decimal::ZERO {
        return Err(LabError::DataCorrupt(
            "automation decision mark must be positive".into(),
        ));
    }
    let Some(equity) = position.equity_krw else {
        if target_weight.get() > Decimal::ZERO {
            return Err(LabError::BlockedEvidence(
                "ACCOUNT_EQUITY_UNKNOWN: non-session account asset lacks a fresh market mark"
                    .into(),
            ));
        }
        let volume = position
            .actual_qty
            .get()
            .round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero);
        if volume <= Decimal::ZERO {
            return Ok(None);
        }
        let asset_reserve = AssetQuantity::new(volume)?;
        let requested_notional = QuoteAmount::new(
            volume
                .checked_mul(mark.get())
                .ok_or_else(|| LabError::AccountingInvariant("sell notional overflow".into()))?,
        )?;
        return Ok(Some(PlannedOrder {
            side: AutomationSide::Ask,
            order: AutomationOrderKind::MarketSell {
                volume: asset_reserve,
            },
            requested_notional,
            asset_reserve,
        }));
    };
    let target_value = equity
        .get()
        .checked_mul(target_weight.get())
        .ok_or_else(|| LabError::AccountingInvariant("target position value overflow".into()))?;
    let actual_value = position
        .actual_qty
        .get()
        .checked_mul(mark.get())
        .ok_or_else(|| LabError::AccountingInvariant("actual position value overflow".into()))?;
    let delta = target_value
        .checked_sub(actual_value)
        .ok_or_else(|| LabError::AccountingInvariant("target exposure delta overflow".into()))?;
    if delta == Decimal::ZERO {
        return Ok(None);
    }
    if delta > Decimal::ZERO {
        // Whole KRW: the venue stores a budget at 8 decimals, so a longer one reads back as a different order.
        let budget = delta.floor();
        if budget <= Decimal::ZERO {
            return Ok(None);
        }
        let budget = QuoteAmount::new(budget)?;
        return Ok(Some(PlannedOrder {
            side: AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy { budget },
            requested_notional: budget,
            asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
        }));
    }
    let reduction = Decimal::ZERO
        .checked_sub(delta)
        .ok_or_else(|| LabError::AccountingInvariant("sell exposure magnitude overflow".into()))?;
    let volume = reduction
        .checked_div(mark.get())
        .ok_or_else(|| {
            LabError::AccountingInvariant("sell quantity exceeds decimal capacity".into())
        })?
        .min(position.actual_qty.get())
        // The venue's volume precision; a full exit is already the venue's own quantity.
        .round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero);
    if volume <= Decimal::ZERO {
        return Ok(None);
    }
    let asset_reserve = AssetQuantity::new(volume)?;
    let requested_notional = QuoteAmount::new(
        volume
            .checked_mul(mark.get())
            .ok_or_else(|| LabError::AccountingInvariant("sell notional overflow".into()))?,
    )?;
    Ok(Some(PlannedOrder {
        side: AutomationSide::Ask,
        order: AutomationOrderKind::MarketSell {
            volume: asset_reserve,
        },
        requested_notional,
        asset_reserve,
    }))
}

fn plan_tactical_order(
    tactical: &Value,
    position: &AutomationAccountPosition,
    mark: PriceKrw,
) -> Result<Option<PlannedOrder>, LabError> {
    if mark.get() <= Decimal::ZERO {
        return Err(LabError::DataCorrupt(
            "tactical order mark price must be positive".into(),
        ));
    }
    let side: AutomationSide = serde_json::from_value(
        tactical.get("side").cloned().unwrap_or(Value::Null),
    )
    .map_err(|error| LabError::DataCorrupt(format!("invalid tactical order side: {error}")))?;
    match side {
        AutomationSide::Bid => {
            if position.equity_krw.is_none() {
                return Err(LabError::BlockedEvidence(
                    "ACCOUNT_EQUITY_UNKNOWN: non-session account asset lacks a fresh market mark"
                        .into(),
                ));
            }
            let quote_amount: QuoteAmount = serde_json::from_value(
                tactical
                    .get("quote_amount_krw")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
            .map_err(|error| {
                LabError::DataCorrupt(format!("invalid tactical order quote_amount_krw: {error}"))
            })?;
            let budget = quote_amount.get().floor();
            if budget <= Decimal::ZERO {
                return Ok(None);
            }
            let budget = QuoteAmount::new(budget)?;
            Ok(Some(PlannedOrder {
                side: AutomationSide::Bid,
                order: AutomationOrderKind::MarketBuy { budget },
                requested_notional: budget,
                asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
            }))
        }
        AutomationSide::Ask => {
            let planned: AssetQuantity = serde_json::from_value(
                tactical
                    .get("planned_sell_volume")
                    .cloned()
                    .unwrap_or(Value::Null),
            )
            .map_err(|error| {
                LabError::DataCorrupt(format!(
                    "invalid tactical order planned_sell_volume: {error}"
                ))
            })?;
            let volume = planned
                .get()
                .min(position.actual_qty.get())
                .round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero);
            if volume <= Decimal::ZERO {
                return Ok(None);
            }
            let asset_reserve = AssetQuantity::new(volume)?;
            let requested_notional =
                QuoteAmount::new(volume.checked_mul(mark.get()).ok_or_else(|| {
                    LabError::AccountingInvariant("sell notional overflow".into())
                })?)?;
            Ok(Some(PlannedOrder {
                side: AutomationSide::Ask,
                order: AutomationOrderKind::MarketSell {
                    volume: asset_reserve,
                },
                requested_notional,
                asset_reserve,
            }))
        }
    }
}

/// What storage admits of a LIVE plan, refused here with its real cause. An
/// entry needs the exit guarantee (`LIVE_ENTRY_EXIT_GUARANTEE_MISSING`) and a
/// bound allocation valid for new risk (`CAPITAL_ALLOCATION_REQUIRED`);
/// unallocated, storage sizes the buy to zero, which would otherwise read as
/// a KRW shortfall. A sell is cut to the session's own coins (its net fills
/// minus releases, the quantity storage caps every LIVE sell to), so coins
/// another session on the market holds never make the whole exit refused.
/// `None` when the session owns nothing to sell.
pub(super) fn fit_live_plan_to_session(
    plan: PlannedOrder,
    view: &crate::contracts::AutomationSessionView,
    mark: PriceKrw,
) -> Result<Option<PlannedOrder>, LabError> {
    match &plan.order {
        AutomationOrderKind::MarketBuy { .. } => {
            let risk = &view.risk;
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
            if !missing.is_empty() {
                return Err(LabError::Conflict(format!(
                    "LIVE_ENTRY_EXIT_GUARANTEE_MISSING: this LIVE session is exit-only; an entry requires risk {}",
                    missing.join(", ")
                )));
            }
            let allocation = view
                .account_risk
                .as_ref()
                .and_then(|risk| risk.capital_allocation.as_deref());
            match allocation {
                None => Err(LabError::BlockedEvidence(format!(
                    "CAPITAL_ALLOCATION_REQUIRED: LIVE session {} has no capital allocation bound; it may only sell its own coins",
                    view.session_id
                ))),
                Some(projection) if !projection.currently_valid_for_new_risk => {
                    Err(LabError::BlockedEvidence(format!(
                        "CAPITAL_ALLOCATION_NOT_ACTIVE_OR_EXPIRED: allocation {} is not valid for new risk",
                        projection.allocation.allocation_id
                    )))
                }
                Some(_) => Ok(Some(plan)),
            }
        }
        AutomationOrderKind::MarketSell { volume } => {
            let own = view.releasable_quantity.ok_or_else(|| {
                LabError::BlockedEvidence(
                    "the LIVE session's own sellable quantity is unavailable".into(),
                )
            })?;
            if volume.get() <= own.get() {
                return Ok(Some(plan));
            }
            if own.get() <= Decimal::ZERO {
                return Ok(None);
            }
            let requested_notional =
                QuoteAmount::new(own.get().checked_mul(mark.get()).ok_or_else(|| {
                    LabError::AccountingInvariant("sell notional overflow".into())
                })?)?;
            Ok(Some(PlannedOrder {
                side: AutomationSide::Ask,
                order: AutomationOrderKind::MarketSell { volume: own },
                requested_notional,
                asset_reserve: own,
            }))
        }
        AutomationOrderKind::Limit { .. } => Ok(Some(plan)),
    }
}

/// Fit a market buy so notional plus the upfront fee stays within unreserved
/// KRW, the exact amount admission funds from. This is the backtest engine's
/// cash cap (`engine/execution.rs` `plan_market_request`: quantity at most
/// `cash / (price * (1 + fee))`); a full-weight target on a cash-only account
/// therefore spends `cash / (1 + fee)`. The budget is only ever lowered, to
/// whole KRW; venue minimum, notional, exposure and loss limits still apply
/// unchanged at admission.
pub(super) fn fit_buy_to_unreserved_cash(
    plan: PlannedOrder,
    unreserved_krw: QuoteAmount,
    fee_rate: Decimal,
) -> Result<PlannedOrder, LabError> {
    let AutomationOrderKind::MarketBuy { budget } = &plan.order else {
        return Ok(plan);
    };
    if fee_rate < Decimal::ZERO {
        return Err(LabError::UnverifiedMarketRules(
            "buy fee rate must not be negative".into(),
        ));
    }
    let multiplier = Decimal::ONE
        .checked_add(fee_rate)
        .ok_or_else(|| LabError::AccountingInvariant("buy fee multiplier overflow".into()))?;
    let debit = |notional: Decimal| {
        notional
            .checked_mul(multiplier)
            .ok_or_else(|| LabError::AccountingInvariant("buy debit overflow".into()))
    };
    let available = unreserved_krw.get();
    if debit(budget.get())? <= available {
        return Ok(plan);
    }
    let mut fitted = available
        .checked_div(multiplier)
        .ok_or_else(|| LabError::AccountingInvariant("buy cash cap overflow".into()))?
        .floor();
    if fitted > Decimal::ZERO && debit(fitted)? > available {
        fitted -= Decimal::ONE;
    }
    if fitted <= Decimal::ZERO {
        return Err(LabError::Conflict(
            "insufficient unreserved KRW for order and upfront fee".into(),
        ));
    }
    let budget = QuoteAmount::new(fitted)?;
    Ok(PlannedOrder {
        side: AutomationSide::Bid,
        order: AutomationOrderKind::MarketBuy { budget },
        requested_notional: budget,
        asset_reserve: plan.asset_reserve,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "admission pins one source intent to exact rules, economics and evaluation facts"
)]
fn make_admission(
    record: &AutomationRuntimeRecord,
    intent_id: &AutomationIntentId,
    action: &str,
    plan: PlannedOrder,
    rules: &VerifiedMarketRules,
    evaluation_json: &Value,
    decision_time: UtcTimestamp,
    decision_mark: PriceKrw,
) -> Result<AutomationOrderAdmission, LabError> {
    let expected_action = match plan.side {
        AutomationSide::Bid => "BUY",
        AutomationSide::Ask => "SELL",
    };
    if action != expected_action {
        return Err(LabError::Conflict(
            "durable signal direction differs from the exact account-weight order plan".into(),
        ));
    }
    let fee_rate = match plan.side {
        AutomationSide::Bid => rules.bid_fee,
        AutomationSide::Ask => rules.ask_fee,
    };
    let fee_reserve = QuoteAmount::new(
        plan.requested_notional
            .get()
            .checked_mul(fee_rate)
            .ok_or_else(|| LabError::AccountingInvariant("fee reserve overflow".into()))?,
    )?;
    let quote_reserve = if plan.side == AutomationSide::Bid {
        QuoteAmount::new(
            plan.requested_notional
                .get()
                .checked_add(fee_reserve.get())
                .ok_or_else(|| {
                    LabError::AccountingInvariant("quote reservation overflow".into())
                })?,
        )?
    } else {
        QuoteAmount::new(Decimal::ZERO)?
    };
    let request = AutomationOrderRequest {
        client_identifier: AutomationOrderIdentifier::from_intent(intent_id),
        market: record.view.market.clone(),
        side: plan.side,
        order: plan.order,
    };
    request.validate()?;
    Ok(AutomationOrderAdmission {
        session_id: record.view.session_id.clone(),
        intent_id: intent_id.clone(),
        request,
        decision_mark,
        decision_time,
        requested_notional: plan.requested_notional,
        quote_reserve,
        asset_currency: record.view.market.base.code().to_owned(),
        asset_reserve: plan.asset_reserve,
        fee_reserve,
        rules: rules.clone(),
        evaluation_json: evaluation_json.clone(),
    })
}
