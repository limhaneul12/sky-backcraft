//! The bounded per-session coordinator cycle: due-session paging, recovery
//! gating, protection evidence refresh and the active-window stop.

use super::account::validate_account_position_freshness;
use super::decision::{DecisionPass, restore_checkpoint};
use super::orders::PendingOrders;
use super::{
    ACCOUNT_FLOW_FENCE_REASON, ORDER_READBACK_FENCE_REASON, age_seconds, automation_mode_enabled,
    in_protective_scope, verify_venue_mode,
};
use crate::contracts::{
    AutomationSessionMode, AutomationSessionState, AutomationSessionWrite, LabError, PriceKrw,
    RequestId, UtcTimestamp,
};
use crate::jobs::JobService;
use backcraft_engine::automation::{AutomationProofRecheck, AutomationRuntimeRecord};
use rust_decimal::Decimal;
use std::collections::BTreeSet;

const AUTOMATION_DUE_LIMIT: u32 = 4;

const AUTOMATION_RECONCILIATION_REASON: &str =
    "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";

impl JobService {
    /// Bounded coordinator hook. A failure for one automation session is
    /// isolated to that session; durable unknown effects remain readback-only.
    /// # Errors
    /// Returns only failures to enumerate due sessions from the SQLite owner.
    pub(in crate::jobs) async fn process_due_automation_sessions(
        &self,
        now: UtcTimestamp,
    ) -> Result<(), LabError> {
        if let Err(error) = self.recover_pending_cancel_requests(false).await {
            tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_cancel_cycle_recovery_unavailable",
                error = %error,
                outcome = "CLAIMED_CANCELS_REMAIN_PENDING_FOR_IDENTIFIER_READBACK"
            );
        }
        let cursor = self
            .inner
            .automation_due_cursor
            .lock()
            .map_err(|_| LabError::Internal("automation due-session cursor poisoned".into()))?
            .clone();
        let live_execution_policy = self.live_execution_policy();
        let page = self
            .inner
            .database
            .call("automation_due_sessions", move |store| {
                store.automation_due_sessions_with_policy(
                    now,
                    AUTOMATION_DUE_LIMIT,
                    cursor.as_ref(),
                    live_execution_policy,
                )
            })
            .await?;
        tracing::debug!(
            target: crate::log_target::AUTOMATION_SERVICE,
            total_due_sessions = page.total_count,
            returned_due_sessions = page.sessions.len(),
            event = "automation_due_session_page"
        );
        let next_cursor = if page.sessions.len() < AUTOMATION_DUE_LIMIT as usize {
            None
        } else {
            page.next_cursor.clone()
        };
        {
            let mut cursor =
                self.inner.automation_due_cursor.lock().map_err(|_| {
                    LabError::Internal("automation due-session cursor poisoned".into())
                })?;
            cursor.clone_from(&next_cursor);
        }
        let mut rollover_attempted_accounts = BTreeSet::new();
        for mut record in page.sessions {
            if self.inner.stop.is_cancelled() {
                return Ok(());
            }
            if !automation_mode_enabled(record.view.mode, live_execution_policy) {
                // The disabled LIVE gate is checked before selecting or calling
                // any private adapter read method.
                continue;
            }
            if record.view.mode == AutomationSessionMode::Live
                && record.view.state == AutomationSessionState::Running
                && rollover_attempted_accounts.insert(record.account_identity.clone())
                && let Err(error) = self
                    .try_auto_rollover_live_day_baseline(&mut record, now)
                    .await
            {
                if matches!(error, LabError::Cancelled(_)) && self.inner.stop.is_cancelled() {
                    return Ok(());
                }
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_live_day_baseline_auto_rollover_blocked",
                    session_id = %record.view.session_id,
                    error = %error,
                    disposition = "FAIL_CLOSED_NO_SILENT_ADJUSTMENT"
                );
            }
            if let Err(error) = self.process_automation_record(&mut record).await {
                if matches!(error, LabError::Cancelled(_)) && self.inner.stop.is_cancelled() {
                    return Ok(());
                }
                if matches!(error, LabError::BlockedEvidence(_)) {
                    tracing::debug!(target: crate::log_target::AUTOMATION_SERVICE, session_id = %record.view.session_id, %error,
                        "automation awaiting source or reconciliation evidence");
                    continue;
                }
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_session_cycle_blocked",
                    session_id = %record.view.session_id,
                    error = %error,
                    new_order_admission = "BLOCKED"
                );
            }
        }
        self.sync_sleep_inhibitor().await;
        Ok(())
    }

    pub(super) async fn sync_sleep_inhibitor(&self) {
        let should_inhibit = match self
            .inner
            .database
            .call("has_active_live_sleep_guard_scope", |store| {
                store.has_active_live_sleep_guard_scope()
            })
            .await
        {
            Ok(active) => active,
            Err(error) => {
                tracing::debug!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "live_sleep_guard_scope_check_failed",
                    error = %error
                );
                return;
            }
        };
        if let Ok(mut inhibitor) = self.inner.sleep_inhibitor.lock() {
            let _ = inhibitor.set_active(should_inhibit);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one bounded session cycle orders account/order recovery before causal decisions and admissions"
    )]
    pub(super) async fn process_automation_record(
        &self,
        record: &mut AutomationRuntimeRecord,
    ) -> Result<(), LabError> {
        let mode = record.view.mode;
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return Ok(());
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        let expected_identity = venue.account_identity();
        if record.account_identity != expected_identity
            || record.view.account_identity != expected_identity
        {
            return Err(LabError::Conflict(
                "automation session is scoped to a different account identity".into(),
            ));
        }
        // Once per tick, before pending orders: when a consumed absence proof
        // no longer stands, reserved entries are rejected, no new decision is
        // made, and only reserved exits may still go out. Independent of the
        // feed poll, which fails on every page carrying a candle that
        // contradicts a consumed proof. A contradiction committed after this
        // check cannot race an entry out: the send claim re-runs the standing
        // check for every BID in the transaction that claims it.
        let exits_only = match self.fail_closed_withdrawn_absence_proofs(record).await? {
            AutomationProofRecheck::Standing => false,
            AutomationProofRecheck::ExitsInFlight(_) => true,
            AutomationProofRecheck::Recovered(_) => return Ok(()),
        };
        if record.view.state != AutomationSessionState::Running
            && self
                .release_unsendable_orders(&record.view.session_id)
                .await?
        {
            *record = self
                .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                .await?;
        }
        let pending_orders = self.load_pending_orders(&record.view.session_id).await?;
        match self
            .process_pending_orders(record, &pending_orders, exits_only)
            .await?
        {
            PendingOrders::Held => return Ok(()),
            PendingOrders::ExitWaiting(cause) => {
                // The bars go on; nothing on them is decided, so the waiting
                // exit stays the session's only order.
                self.save_candles_while_exit_waits(record).await?;
                return Err(cause);
            }
            PendingOrders::Clear if exits_only => return Ok(()),
            PendingOrders::Clear => {}
        }

        let user_controlled_state = matches!(
            record.view.state,
            AutomationSessionState::Paused | AutomationSessionState::Stopped
        );
        let order_readback_reason =
            record.view.recovery_reason.as_deref() == Some(ORDER_READBACK_FENCE_REASON);
        let user_controlled_restart_reason = user_controlled_state
            && record.view.recovery_reason.as_deref() == Some(AUTOMATION_RECONCILIATION_REASON);
        let can_complete_order_reconciliation = (order_readback_reason
            && matches!(
                record.view.state,
                AutomationSessionState::NeedsReconciliation
                    | AutomationSessionState::Paused
                    | AutomationSessionState::Stopped
            ))
            || user_controlled_restart_reason;
        if can_complete_order_reconciliation {
            self.refresh_account(mode, &record.account_identity).await?;
            let mark = last_checkpoint_mark(record)?;
            let now = UtcTimestamp::now();
            let position = self
                .read_account_position(&record.view.session_id, mark, now)
                .await?;
            validate_account_position_freshness(
                &position,
                now,
                record.view.risk.max_balance_age_seconds,
            )?;
            match self
                .complete_order_reconciliation(&record.view.session_id, record.view.sequence, now)
                .await
            {
                Ok(view) => record.view = view,
                // A fenced or paused session falls through to save the new bars:
                // the recovery needs a fresh mark that only they supply.
                Err(LabError::BlockedEvidence(_) | LabError::Conflict(_))
                    if record.view.state == AutomationSessionState::Paused
                        || order_readback_reason
                            && record.view.state == AutomationSessionState::NeedsReconciliation => {
                }
                Err(LabError::BlockedEvidence(_) | LabError::Conflict(_)) => return Ok(()),
                Err(error) => return Err(error),
            }
        }

        if record.view.state == AutomationSessionState::NeedsReconciliation {
            if matches!(
                record.view.recovery_reason.as_deref(),
                Some(ACCOUNT_FLOW_FENCE_REASON | ORDER_READBACK_FENCE_REASON)
            ) {
                // Keep the candle cursor current so the acknowledgement or the
                // order recovery finds a fresh mark: every bar is saved as a
                // catch-up HOLD, without an account read, a decision or an
                // order. The one exception (owner decision 2026-12-16): under
                // the account-flow fence the newest fresh bar's hard stop is
                // judged, and a breach sends a protective sell of the
                // session's own coins. The order-readback fence never sends:
                // an own order's venue state is unknown there.
                let account_flow =
                    record.view.recovery_reason.as_deref() == Some(ACCOUNT_FLOW_FENCE_REASON);
                if account_flow && self.process_pending_intents(record).await? {
                    return Ok(());
                }
                if account_flow && self.evaluate_intrabar_realtime_protection(record).await? {
                    let refreshed = self
                        .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                        .await?;
                    *record = refreshed;
                    let _processed = self.process_pending_intents(record).await?;
                    return Ok(());
                }
                let _ = self
                    .process_next_decision_batch(record, DecisionPass::RestartReplay)
                    .await?;
                if account_flow {
                    let _processed = self.process_pending_intents(record).await?;
                }
                return Ok(());
            }
            if record.view.recovery_reason.as_deref() != Some(AUTOMATION_RECONCILIATION_REASON) {
                return Ok(());
            }
            self.refresh_account(mode, &record.account_identity).await?;
            if let Some(last) = &record.view.last_finalized_candle_at {
                let mark = last_checkpoint_mark(record)?;
                let now = UtcTimestamp::now();
                let position = self
                    .read_account_position(&record.view.session_id, mark, now)
                    .await?;
                validate_account_position_freshness(
                    &position,
                    now,
                    record.view.risk.max_balance_age_seconds,
                )?;
                let feed_age = age_seconds(now, *last)?;
                if feed_age <= i64::from(record.view.risk.max_feed_age_seconds) {
                    match self
                        .complete_restart_reconciliation(&record.view.session_id, now)
                        .await
                    {
                        Ok(view) => record.view = view,
                        Err(LabError::BlockedEvidence(_) | LabError::Conflict(_)) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
            if record.view.state == AutomationSessionState::NeedsReconciliation {
                let _ = self
                    .process_next_decision_batch(record, DecisionPass::RestartReplay)
                    .await?;
                let refreshed = self
                    .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                    .await?;
                if refreshed.view.state == AutomationSessionState::NeedsReconciliation
                    && refreshed.view.recovery_reason.as_deref()
                        == Some(AUTOMATION_RECONCILIATION_REASON)
                    && refreshed
                        .view
                        .last_finalized_candle_at
                        .is_some_and(|close| {
                            age_seconds(UtcTimestamp::now(), close).is_ok_and(|age| {
                                age <= i64::from(refreshed.view.risk.max_feed_age_seconds)
                            })
                        })
                {
                    self.refresh_account(mode, &refreshed.account_identity)
                        .await?;
                    let mark = last_checkpoint_mark(&refreshed)?;
                    let now = UtcTimestamp::now();
                    let position = self
                        .read_account_position(&refreshed.view.session_id, mark, now)
                        .await?;
                    validate_account_position_freshness(
                        &position,
                        now,
                        refreshed.view.risk.max_balance_age_seconds,
                    )?;
                    if let Ok(view) = self
                        .complete_restart_reconciliation(&refreshed.view.session_id, now)
                        .await
                    {
                        record.view = view;
                    } else {
                        record.view = refreshed.view;
                        return Ok(());
                    }
                } else {
                    record.view = refreshed.view;
                    return Ok(());
                }
            }
            if record.view.state != AutomationSessionState::Running {
                return Ok(());
            }
            *record = self
                .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                .await?;
        }

        if record.view.state == AutomationSessionState::Paused
            && record.view.recovery_reason.as_deref().is_none_or(|reason| {
                reason == AUTOMATION_RECONCILIATION_REASON || reason == ACCOUNT_FLOW_FENCE_REASON
            })
        {
            return self.keep_paused_session_current(record).await;
        }
        if !matches!(record.view.state, AutomationSessionState::Running) {
            return Ok(());
        }
        // Again for a session that became RUNNING in this pass (restart
        // reconciliation above); a primary-key read when nothing changed.
        if !matches!(
            self.fail_closed_withdrawn_absence_proofs(record).await?,
            AutomationProofRecheck::Standing
        ) {
            return Ok(());
        }
        if self.process_pending_intents(record).await? {
            return Ok(());
        }
        self.refresh_live_protection_evidence(record).await?;
        if self.evaluate_intrabar_realtime_protection(record).await? {
            let refreshed = self
                .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                .await?;
            *record = refreshed;
            let _processed = self.process_pending_intents(record).await?;
            return Ok(());
        }
        let did_mutate = self
            .process_next_decision_batch(record, DecisionPass::Current)
            .await?;
        // The atomic decision write is the durable source for recovery. Read it
        // back before converting a BUY/SELL intent into a reservation.
        if record.view.state == AutomationSessionState::Running {
            if did_mutate {
                let refreshed = self
                    .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                    .await?;
                *record = refreshed;
            }
            let _processed = self.process_pending_intents(record).await?;
        }
        self.stop_flat_session_past_window(record).await
    }

    /// Keep exchange market rules and balance snapshots fresh while a RUNNING
    /// LIVE session holds a hard-stop-protected position between orders/bars.
    /// Read-only dashboard queries never hit Upbit REST directly.
    async fn refresh_live_protection_evidence(
        &self,
        record: &AutomationRuntimeRecord,
    ) -> Result<(), LabError> {
        if record.view.mode != AutomationSessionMode::Live
            || record.view.state != AutomationSessionState::Running
            || record
                .view
                .releasable_quantity
                .is_none_or(|qty| qty.get().is_zero())
            || !record.view.risk.has_position_protection()
            || !crate::jobs::realtime_runtime::live_private_readiness_is_open(
                self,
                record.view.mode,
            )
        {
            return Ok(());
        }
        let balance_fresh = record.view.account_risk.as_ref().is_some_and(|risk| {
            risk.balance.freshness == crate::contracts::AutomationFreshness::Fresh
        });
        if !balance_fresh
            && let Err(error) = self
                .refresh_account(record.view.mode, &record.account_identity)
                .await
        {
            if matches!(error, LabError::Cancelled(_)) && self.inner.stop.is_cancelled() {
                return Err(error);
            }
            tracing::debug!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_live_protection_balance_refresh_failed",
                session_id = %record.view.session_id,
                error = %error
            );
        }
        let now = UtcTimestamp::now();
        if !self.should_refresh_live_market_rules(
            &record.account_identity,
            &record.view.market,
            record.view.risk.max_balance_age_seconds,
            now,
        ) {
            return Ok(());
        }
        let venue = self.automation_venue(AutomationSessionMode::Live);
        verify_venue_mode(venue, AutomationSessionMode::Live)?;
        if venue.account_identity() != record.account_identity {
            return Ok(());
        }
        self.record_live_market_rules_attempt(&record.account_identity, &record.view.market, now);
        match venue.order_chance(&record.view.market).await {
            Ok(chance) => {
                if let Err(error) = self.verify_and_cache_market_rules(
                    &record.account_identity,
                    &record.view.market,
                    &chance,
                    AutomationSessionMode::Live,
                ) {
                    tracing::warn!(
                        target: crate::log_target::AUTOMATION_SERVICE,
                        event = "automation_live_market_rules_invalid",
                        session_id = %record.view.session_id,
                        market = %record.view.market,
                        error = %error
                    );
                }
            }
            Err(error) => {
                tracing::debug!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_live_market_rules_refresh_failed",
                    session_id = %record.view.session_id,
                    market = %record.view.market,
                    error = %error
                );
            }
        }
        Ok(())
    }

    /// Once the decision cursor reaches `active_until`, a RUNNING session with
    /// no position, intent or unresolved order ends through the Stop write. A
    /// session holding a position keeps running so only its stop-loss can
    /// sell; nothing is sold here.
    pub(super) async fn stop_flat_session_past_window(
        &self,
        record: &AutomationRuntimeRecord,
    ) -> Result<(), LabError> {
        let Some(until) = record.view.active_until else {
            return Ok(());
        };
        if record.view.state != AutomationSessionState::Running
            || record
                .view
                .last_finalized_candle_at
                .is_none_or(|close| close < until)
        {
            return Ok(());
        }
        let current = self
            .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
            .await?;
        // Judged again on the re-read: a set_window committed since the
        // record was loaded must not be overridden by this Stop.
        if current.view.state != AutomationSessionState::Running
            || current.view.active_until.is_none_or(|until| {
                current
                    .view
                    .last_finalized_candle_at
                    .is_none_or(|close| close < until)
            })
            || current.view.unresolved_order_count != 0
            || !self
                .load_pending_intents(&current.view.session_id)
                .await?
                .is_empty()
        {
            return Ok(());
        }
        let now = UtcTimestamp::now();
        let position = self
            .read_account_position(
                &current.view.session_id,
                last_checkpoint_mark(&current)?,
                now,
            )
            .await?;
        // A stale balance is not proof of being flat.
        if validate_account_position_freshness(
            &position,
            now,
            current.view.risk.max_balance_age_seconds,
        )
        .is_err()
            || position.actual_qty.get() != Decimal::ZERO
        {
            return Ok(());
        }
        let stop = AutomationSessionWrite::Stop {
            request_id: RequestId::from_seed(&format!(
                "active-window-end-stop:{}:{}",
                current.view.session_id.as_str(),
                current.view.sequence
            )),
            session_id: current.view.session_id.clone(),
            expected_sequence: current.view.sequence,
        };
        self.write_automation_session(stop).await.map(|_| ())
    }

    /// A paused session saves every bar and keeps its account read current, so
    /// it can be resumed. It makes no strategy decision and sends no strategy
    /// order. Owner decision 2026-12-16: a LIVE pause keeps the hard stop
    /// (`in_protective_scope`), judged and sent exactly as under the
    /// account-flow fence.
    async fn keep_paused_session_current(
        &self,
        record: &mut AutomationRuntimeRecord,
    ) -> Result<(), LabError> {
        let balance_fresh = record.view.account_risk.as_ref().is_some_and(|risk| {
            risk.balance.freshness == crate::contracts::AutomationFreshness::Fresh
        });
        let protective = in_protective_scope(&record.view);
        if protective && self.process_pending_intents(record).await? {
            return Ok(());
        }
        if protective && self.evaluate_intrabar_realtime_protection(record).await? {
            let refreshed = self
                .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                .await?;
            *record = refreshed;
            let _processed = self.process_pending_intents(record).await?;
            return Ok(());
        }
        let _ = self
            .process_next_decision_batch(record, DecisionPass::Current)
            .await?;
        if protective {
            let _processed = self.process_pending_intents(record).await?;
        }
        // Under the account-flow fence no ordinary (auto-acknowledging) read
        // is taken, as for the held fenced session.
        if !balance_fresh
            && record.view.recovery_reason.as_deref() != Some(ACCOUNT_FLOW_FENCE_REASON)
            && crate::jobs::realtime_runtime::live_private_readiness_is_open(self, record.view.mode)
        {
            self.refresh_account(record.view.mode, &record.account_identity)
                .await?;
        }
        Ok(())
    }

    async fn complete_restart_reconciliation(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<crate::contracts::AutomationSessionView, LabError> {
        let id = session_id.clone();
        let live_execution_policy = self.live_execution_policy();
        self.inner
            .database
            .call("automation_complete_restart_reconciliation", move |store| {
                store.automation_complete_restart_reconciliation_with_policy(
                    &id,
                    now,
                    live_execution_policy,
                )
            })
            .await
    }

    async fn complete_order_reconciliation(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        expected_sequence: u64,
        now: UtcTimestamp,
    ) -> Result<crate::contracts::AutomationSessionView, LabError> {
        let id = session_id.clone();
        let live_execution_policy = self.live_execution_policy();
        self.inner
            .database
            .call("automation_complete_order_reconciliation", move |store| {
                store.automation_complete_order_reconciliation_with_policy(
                    &id,
                    expected_sequence,
                    now,
                    live_execution_policy,
                )
            })
            .await
    }
}

fn last_checkpoint_mark(record: &AutomationRuntimeRecord) -> Result<PriceKrw, LabError> {
    let checkpoint = restore_checkpoint(record)?;
    checkpoint
        .last_observation
        .map(|observation| observation.candle.close)
        .ok_or_else(|| {
            LabError::BlockedEvidence("automation has no finalized mark for recovery".into())
        })
}
