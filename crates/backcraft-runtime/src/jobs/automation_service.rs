//! JobRuntime-owned strategy automation orchestration.
//!
//! This module consumes the frozen policy and durable SQLite projections. It
//! never uses paper-session execution or the simulated engine account.

use super::JobService;
use crate::contracts::venue::{VenueClientError, VenueOrderChance, VenueOrderDetail};
use crate::contracts::{
    AssetQuantity, AutomationCommandOutcome, AutomationIntentId, AutomationOrderIdentifier,
    AutomationOrderKind, AutomationOrderRequest, AutomationOrderState, AutomationPositionRelease,
    AutomationPositionReleaseRequest, AutomationRequestReadbackState,
    AutomationSessionCommandResponse, AutomationSessionMode, AutomationSessionRequestReadback,
    AutomationSessionState, AutomationSessionStopReport, AutomationSessionWrite, AutomationSide,
    CandleInterval, CandleObservation, ContentHash, LabError, PriceKrw, PrivateStreamObservation,
    PrivateStreamObservationKind, QuoteAmount, RawWebSocketTransport, RefusalReasonCode, RequestId,
    UtcTimestamp, VerifiedProviderCoverage, Weight,
};
use backcraft_engine::automation::{
    AutomationAccountPosition, AutomationCancelPreparation, AutomationCheckpoint,
    AutomationCursorGap, AutomationOrderAdmission, AutomationOrderDispatch,
    AutomationPendingCancelRequest, AutomationPendingIntent, AutomationPendingOrder,
    AutomationProofRecheck, AutomationRuntimeRecord, VenueAdapter, VerifiedMarketRules,
    validate_submit_ack_identity, verify_market_rules,
};
use backcraft_engine::strategy::StrategyEvaluation;
use backcraft_storage::storage::{AccountReadOutcome, AccountReadRequest};
use backcraft_upbit::upbit::client::UpbitOrderDetail;
use backcraft_upbit::upbit::realtime::{
    PrivateAccountBaseline, PrivateAccountEvent, PrivateAssetObservation,
    PrivateOrderEventIdentity, PrivateOrderHistoryScope, PrivateOrderObservation,
    PrivateRealtimeFailure, authorization_failure,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const AUTOMATION_DUE_LIMIT: u32 = 4;
const AUTOMATION_CATCHUP_LIMIT: usize = 32;
const AUTOMATION_MAX_CANDLES: u32 = 199;
const AUTOMATION_RECOVERY_LIMIT: u32 = 100;
const AUTOMATION_RECOVERY_MAX_WORK: usize = 10_000;
const PRIVATE_CLOSED_ORDER_LIMIT: u32 = 1_000;
const PRIVATE_CLOSED_ORDER_REQUEST_BUDGET: usize = 32;
const PRIVATE_CLOSED_ORDER_RECORD_BUDGET: usize = 10_000;
const PRIVATE_CLOSED_ORDER_MAX_WINDOW_DAYS: i64 = 7;
const AUTOMATION_RECONCILIATION_REASON: &str =
    "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";
const AUTOMATION_LIVE_DISABLED_REASON: &str = "LIVE_TRADING_DISABLED";
const ACCOUNT_FLOW_FENCE_REASON: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";
const ORDER_READBACK_FENCE_REASON: &str = "ORDER_READBACK_REQUIRED";

/// The clock that stamps an account read (its request and its observation)
/// and an order reconciliation. Outside tests it is the wall clock.
fn read_and_reconcile_clock() -> UtcTimestamp {
    #[cfg(test)]
    if let Some(pinned) = pinned_read_and_reconcile_clock::get() {
        return pinned;
    }
    UtcTimestamp::now()
}

/// Test seam: pins [`read_and_reconcile_clock`] on the current thread, so the
/// effects a single pass records share one second by construction.
#[cfg(test)]
pub(crate) mod pinned_read_and_reconcile_clock {
    use crate::contracts::UtcTimestamp;
    use std::cell::Cell;

    thread_local! {
        static PINNED: Cell<Option<UtcTimestamp>> = const { Cell::new(None) };
    }

    pub(crate) fn get() -> Option<UtcTimestamp> {
        PINNED.with(Cell::get)
    }

    /// Pins the clock at `at` until the returned guard drops.
    pub(crate) fn pin(at: UtcTimestamp) -> Pinned {
        PINNED.with(|pinned| pinned.set(Some(at)));
        Pinned
    }

    pub(crate) struct Pinned;

    impl Drop for Pinned {
        fn drop(&mut self) {
            PINNED.with(|pinned| pinned.set(None));
        }
    }
}

fn auto_rollover_request_id(account_identity: &str, day_utc: &str) -> Result<RequestId, LabError> {
    let account_segment = account_identity
        .strip_prefix("live:upbit:")
        .filter(|rest| {
            !rest.is_empty()
                && rest.len() <= 64
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .map_or_else(
            || {
                ContentHash::of_bytes(account_identity.as_bytes())
                    .as_str()
                    .to_owned()
            },
            str::to_owned,
        );
    RequestId::new(format!("auto-rollover-{account_segment}-{day_utc}"))
}

fn private_closed_order_windows(
    covered_from: UtcTimestamp,
    now: UtcTimestamp,
) -> Result<VecDeque<(UtcTimestamp, UtcTimestamp)>, LabError> {
    if covered_from > now {
        return Err(LabError::DataCorrupt(
            "private REST coverage range is reversed".into(),
        ));
    }
    let maximum_window = chrono::Duration::days(PRIVATE_CLOSED_ORDER_MAX_WINDOW_DAYS);
    let span_millis = now
        .0
        .signed_duration_since(covered_from.0)
        .num_milliseconds();
    let max_window_millis = maximum_window.num_milliseconds();
    let whole_windows = span_millis.div_euclid(max_window_millis);
    let partial_window = i64::from(span_millis % max_window_millis != 0);
    let base_windows = whole_windows
        .checked_add(partial_window)
        .ok_or_else(|| LabError::ResourceLimit("private order coverage window overflow".into()))?;
    let base_windows = usize::try_from(base_windows)
        .map_err(|_| LabError::ResourceLimit("private order coverage span overflow".into()))?;
    if base_windows > PRIVATE_CLOSED_ORDER_REQUEST_BUDGET {
        return Err(LabError::ResourceLimit(
            "private order coverage exceeds its bounded REST request window".into(),
        ));
    }
    let mut windows = VecDeque::with_capacity(base_windows);
    let mut window_start = covered_from;
    while window_start < now {
        let window_end = UtcTimestamp((window_start.0 + maximum_window).min(now.0));
        windows.push_back((window_start, window_end));
        window_start = window_end;
    }
    Ok(windows)
}

fn automation_mode_enabled(
    mode: AutomationSessionMode,
    live_execution_policy: backcraft_upbit::upbit::execution::LiveExecutionPolicy,
) -> bool {
    match mode {
        #[cfg(any(test, feature = "test-support"))]
        AutomationSessionMode::Mock => true,
        #[cfg(not(any(test, feature = "test-support")))]
        AutomationSessionMode::Mock => false,
        AutomationSessionMode::Live => live_execution_policy.is_enabled(),
    }
}

fn verify_venue_mode(
    venue: &dyn VenueAdapter,
    mode: AutomationSessionMode,
) -> Result<(), LabError> {
    if venue.is_live() == (mode == AutomationSessionMode::Live) {
        Ok(())
    } else {
        Err(LabError::BlockedEvidence(
            "automation session mode does not match its selected venue adapter".into(),
        ))
    }
}

#[derive(Debug, Clone)]
struct PlannedOrder {
    side: AutomationSide,
    order: AutomationOrderKind,
    requested_notional: QuoteAmount,
    asset_reserve: AssetQuantity,
}

impl JobService {
    /// Recover only persisted local requests, then let the owned coordinator
    /// reconcile venue identifiers before it can resume any session.
    /// # Errors
    /// Reports storage-owner failures that prevent exact request readback.
    pub(super) async fn recover_pending_automation_requests(&self) -> Result<(), LabError> {
        let mut recovered = 0_usize;
        let mut prior_batch = BTreeSet::new();
        loop {
            let lifecycle = self
                .inner
                .database
                .call("automation_pending_lifecycle_requests", |store| {
                    store.automation_pending_lifecycle_requests(AUTOMATION_RECOVERY_LIMIT)
                })
                .await?;
            if lifecycle.is_empty() {
                break;
            }
            if recovered.saturating_add(lifecycle.len()) > AUTOMATION_RECOVERY_MAX_WORK {
                return Err(LabError::ResourceLimit(
                    "pending automation lifecycle recovery exceeded its bounded startup work"
                        .into(),
                ));
            }
            let batch_ids = lifecycle
                .iter()
                .map(|pending| automation_request_id(&pending.write).clone())
                .collect::<BTreeSet<_>>();
            if batch_ids
                .iter()
                .any(|request_id| prior_batch.contains(request_id))
            {
                return Err(LabError::BlockedEvidence(
                    "automation lifecycle recovery made no progress; runtime startup remains closed"
                        .into(),
                ));
            }
            for pending in lifecycle {
                if self.inner.stop.is_cancelled() {
                    return Err(LabError::Cancelled(
                        "automation lifecycle recovery stopped before admission".into(),
                    ));
                }
                if matches!(
                    pending.write,
                    AutomationSessionWrite::Start {
                        mode: AutomationSessionMode::Live,
                        ..
                    }
                ) {
                    // The caller was told it failed, and trading is paused after
                    // a restart: drop it instead of opening a session late.
                    self.inner
                        .database
                        .call("automation_reject_stale_live_start", move |store| {
                            store.automation_reject_lifecycle_request(
                                &pending.write,
                                pending.account_identity.as_deref(),
                                "LIVE_START_NOT_APPLIED_BEFORE_RESTART",
                            )
                        })
                        .await?;
                    recovered += 1;
                    continue;
                }
                let request_id = automation_request_id(&pending.write).clone();
                let Some(response) = Box::pin(self.replay_pending_lifecycle(
                    pending.write,
                    pending.account_identity,
                    &request_id,
                ))
                .await?
                else {
                    recovered += 1;
                    continue;
                };
                if matches!(
                    response.receipt.outcome,
                    AutomationCommandOutcome::Denied | AutomationCommandOutcome::Pending
                ) {
                    return Err(LabError::BlockedEvidence(
                        "pending automation lifecycle command did not apply before runtime startup"
                            .into(),
                    ));
                }
                let readback = self.read_automation_request(&request_id).await?;
                if readback.state != AutomationRequestReadbackState::Applied {
                    return Err(LabError::OutcomeUnknown(
                        "automation lifecycle recovery lacks a terminal exact request readback"
                            .into(),
                    ));
                }
                recovered += 1;
            }
            prior_batch = batch_ids;
        }

        self.recover_pending_cancel_requests(true).await
    }

    /// Replay one pending lifecycle request. A `set_window` that lapsed (or
    /// no longer fits) while the app was down is durably rejected and yields
    /// `None`: it must not keep the runtime, and every stop-loss, from starting.
    async fn replay_pending_lifecycle(
        &self,
        write: AutomationSessionWrite,
        account_identity: Option<String>,
        request_id: &RequestId,
    ) -> Result<Option<AutomationSessionCommandResponse>, LabError> {
        let set_window = matches!(write, AutomationSessionWrite::SetWindow { .. });
        match Box::pin(self.write_automation_session_with_scope(write, account_identity)).await {
            Ok(response) => Ok(Some(response)),
            Err(error)
                if set_window
                    && self.read_automation_request(request_id).await?.state
                        == AutomationRequestReadbackState::Rejected =>
            {
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_set_window_rejected_on_recovery",
                    request_id = %request_id,
                    error = %error
                );
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Reconcile claimed cancellation requests through identifier GET only.
    /// Unclaimed requests are recovered during startup, when no live command
    /// can race the command's durable begin/claim sequence.
    async fn recover_pending_cancel_requests(
        &self,
        include_unclaimed: bool,
    ) -> Result<(), LabError> {
        let cancellations = self
            .inner
            .database
            .call("automation_pending_cancel_requests", |store| {
                store.automation_pending_cancel_requests(AUTOMATION_RECOVERY_LIMIT)
            })
            .await?;
        for pending in cancellations {
            if self.inner.stop.is_cancelled() {
                return Ok(());
            }
            if !include_unclaimed && !pending.claimed {
                continue;
            }
            if let Err(error) = self.recover_pending_cancel(pending).await {
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_cancel_cycle_recovery_pending",
                    error = %error,
                    outcome = "IDENTIFIER_READBACK_REQUIRED"
                );
            }
        }
        Ok(())
    }

    /// Bounded coordinator hook. A failure for one automation session is
    /// isolated to that session; durable unknown effects remain readback-only.
    /// # Errors
    /// Returns only failures to enumerate due sessions from the SQLite owner.
    pub(super) async fn process_due_automation_sessions(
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
        Ok(())
    }

    /// Idempotent UTC `00:00:00Z` LIVE day baseline rollover watchdog.
    ///
    /// When the current UTC day has no persisted baseline and the prior UTC day
    /// has a `VERIFIED` LIVE baseline, fetches live venue balances and verifies
    /// exact ledger continuity (`prior_baseline + fills - fees == snapshot`) plus
    /// finalized `00:00:00Z` candle marks before persisting a
    /// `PRIOR_DAY_VERIFIED_LEDGER_ROLLOVER` baseline under a deterministic
    /// `RequestId`. Fails closed without silent adjustment on any missing or
    /// mismatched precondition.
    async fn try_auto_rollover_live_day_baseline(
        &self,
        record: &mut AutomationRuntimeRecord,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        if record.view.mode != AutomationSessionMode::Live
            || record.view.state != AutomationSessionState::Running
        {
            return Ok(false);
        }
        let venue = self.automation_venue(AutomationSessionMode::Live);
        if verify_venue_mode(venue, AutomationSessionMode::Live).is_err() {
            return Ok(false);
        }
        let expected_identity = venue.account_identity();
        if record.account_identity != expected_identity
            || record.view.account_identity != expected_identity
        {
            return Ok(false);
        }
        let account_identity = record.account_identity.clone();
        let eligible = self
            .inner
            .database
            .call("automation_live_day_rollover_eligible", move |store| {
                store.automation_live_day_rollover_eligible(&account_identity, now)
            })
            .await?;
        if !eligible {
            return Ok(false);
        }
        let balances = to_upbit_balances(venue.account_balances().await.map_err(client_error)?);
        let account_identity = record.account_identity.clone();
        let session_id = record.view.session_id.clone();
        let live_execution_policy = self.live_execution_policy();
        let applied = self
            .inner
            .database
            .call("automation_live_day_baseline_auto_rollover", move |store| {
                let Some(baseline_input) = store.automation_prepare_live_day_rollover_input(
                    &account_identity,
                    &balances,
                    now,
                )?
                else {
                    return Ok(None);
                };
                let request_id =
                    auto_rollover_request_id(&account_identity, &baseline_input.day_utc)?;
                store.automation_record_account_snapshot_with_policy(
                    &account_identity,
                    AutomationSessionMode::Live,
                    now,
                    now,
                    &balances,
                    live_execution_policy,
                )?;
                let current = store.automation_get_session_with_policy(
                    &session_id,
                    now,
                    live_execution_policy,
                )?;
                let write = AutomationSessionWrite::RecordBaseline {
                    request_id,
                    session_id,
                    expected_sequence: current.sequence,
                    baseline: baseline_input,
                };
                let response = store.automation_write_with_policy(
                    &write,
                    None,
                    None,
                    now,
                    live_execution_policy,
                )?;
                Ok(Some(response))
            })
            .await?;
        if let Some(response) = applied {
            let day_utc = response
                .baseline
                .as_ref()
                .map(|view| view.day_utc.as_str())
                .unwrap_or_default();
            let verified = response
                .baseline
                .as_ref()
                .is_some_and(|view| view.sufficient_for_risk_admission);
            tracing::info!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_live_day_baseline_auto_rollover",
                session_id = %response.session.session_id,
                day_utc,
                verified,
                "automatic UTC midnight live day baseline rollover applied"
            );
            record.view = response.session;
            return Ok(true);
        }
        Ok(false)
    }

    /// Drive one private event without the ready side of the fence: tests that
    /// feed events without a coordinator do not refresh the reconciliation clock.
    #[cfg(test)]
    pub(super) async fn consume_private_stream_event(
        &self,
        event: &PrivateAccountEvent,
    ) -> Result<Option<u64>, LabError> {
        self.consume_private_stream_event_with_readiness(event, None)
            .await
    }

    /// `readiness` is the coordinator's controller of this venue's fence; the
    /// coordinator always passes it.
    pub(super) async fn consume_private_stream_event_with_readiness(
        &self,
        event: &PrivateAccountEvent,
        readiness: Option<&backcraft_upbit::upbit::realtime::PrivateReadinessController>,
    ) -> Result<Option<u64>, LabError> {
        if !self.inner.automation_live_venue.is_live() {
            return Err(LabError::BlockedEvidence(
                "private stream event arrived without a configured LIVE account".into(),
            ));
        }
        ensure_private_stream_generation(
            &self.inner.automation_live_venue,
            private_account_event_generation(event),
        )?;
        let account_identity = self.inner.automation_live_venue.account_identity();
        match event {
            PrivateAccountEvent::Baseline {
                baseline,
                history_scope,
            } => {
                let observation =
                    private_baseline_observation(&account_identity, baseline, *history_scope)?;
                let sequence = self.record_private_stream_observation(observation).await?;
                for order in &baseline.open_orders {
                    ensure_private_stream_generation(
                        &self.inner.automation_live_venue,
                        baseline.generation,
                    )?;
                    if let Some(identifier) = order.identifier.as_deref() {
                        self.readback_known_private_order(
                            identifier,
                            &account_identity,
                            baseline.generation,
                            false,
                        )
                        .await?;
                    }
                }
                Ok(Some(sequence))
            }
            PrivateAccountEvent::OrderObserved(observation) => {
                self.record_private_stream_observation(private_order_stream_observation(
                    &account_identity,
                    observation,
                )?)
                .await?;
                if let Some(identifier) = observation.client_identifier.as_deref() {
                    self.readback_known_private_order(
                        identifier,
                        &account_identity,
                        observation.generation,
                        self.inner
                            .automation_live_venue
                            .private_readiness_fence()
                            .is_ready(),
                    )
                    .await?;
                }
                self.record_live_private_reconciliation(observation.generation, readiness)?;
                Ok(None)
            }
            PrivateAccountEvent::AssetObserved(observation) => {
                self.record_private_stream_observation(private_asset_stream_observation(
                    &account_identity,
                    observation,
                ))
                .await?;
                // myAsset is a change signal. The account projection comes from
                // a fresh REST snapshot, never from stream balances. During
                // bootstrap, defer projection publication until known-order
                // readbacks and bounded history reconciliation finish.
                if self
                    .inner
                    .automation_live_venue
                    .private_readiness_fence()
                    .is_ready()
                {
                    self.refresh_private_account_snapshot(
                        &account_identity,
                        observation.generation,
                    )
                    .await?;
                }
                self.record_live_private_reconciliation(observation.generation, readiness)?;
                Ok(None)
            }
            PrivateAccountEvent::BootstrapComplete { .. } => Ok(None),
        }
    }

    pub(super) async fn record_private_bootstrap_complete(
        &self,
        generation: u64,
        baseline_sequence: u64,
        gap_reconciliation_required: bool,
        known_order_readbacks_required: bool,
        closed_order_history_complete: bool,
    ) -> Result<(), LabError> {
        let account_identity = self.inner.automation_live_venue.account_identity();
        let observation = PrivateStreamObservation {
            account_identity,
            generation,
            kind: PrivateStreamObservationKind::BootstrapComplete,
            event_key: format!("bootstrap:{baseline_sequence}:{generation}"),
            provider_at_utc: None,
            received_at_utc: UtcTimestamp::now(),
            transport: None,
            payload: serde_json::json!({
                "gap_reconciliation_required": gap_reconciliation_required,
                "known_order_readbacks_required": known_order_readbacks_required,
                "closed_order_history_complete": closed_order_history_complete,
                "bounded_closed_order_history_reconciled": true,
            }),
        };
        self.record_private_stream_observation(observation).await?;
        Ok(())
    }

    pub(super) async fn complete_private_stream_bootstrap(
        &self,
        generation: u64,
        _gap_reconciliation_required: bool,
        _known_order_readbacks_required: bool,
        _closed_order_history_complete: bool,
    ) -> Result<(), LabError> {
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        let account_identity = self.inner.automation_live_venue.account_identity();
        self.readback_all_pending_private_orders(&account_identity, generation)
            .await?;
        self.reconcile_private_closed_order_history(generation)
            .await?;
        self.refresh_private_account_snapshot(&account_identity, generation)
            .await?;
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        Ok(())
    }

    async fn readback_all_pending_private_orders(
        &self,
        expected_account_identity: &str,
        generation: u64,
    ) -> Result<(), LabError> {
        let account = expected_account_identity.to_owned();
        let pending = self
            .inner
            .database
            .call("automation_account_order_readback_targets", move |store| {
                store.automation_account_order_readback_targets(&account)
            })
            .await?;
        for order in pending {
            ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
            if order.account_identity != expected_account_identity {
                return Err(LabError::DataCorrupt(
                    "account-scoped private readback returned another account".into(),
                ));
            }
            self.readback_private_order_target(
                &order.request.client_identifier,
                expected_account_identity,
                generation,
                false,
            )
            .await?;
        }
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        Ok(())
    }

    async fn reconcile_private_closed_order_history(
        &self,
        generation: u64,
    ) -> Result<(), LabError> {
        let account_identity = self.inner.automation_live_venue.account_identity();
        let now = UtcTimestamp::now();
        let covered_from = self
            .private_closed_order_coverage_start(&account_identity, now)
            .await?;
        if covered_from == now {
            return Ok(());
        }
        let mut windows = private_closed_order_windows(covered_from, now)?;
        let (request_count, order_count) = self
            .scan_private_closed_order_windows(&account_identity, generation, &mut windows)
            .await?;

        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        let payload = serde_json::json!({
            "coverage_kind": "CLOSED_ORDER_CREATED_TIME_RANGE",
            "time_basis": "PROVIDER_ORDER_CREATED_AT",
            "covered_from_utc": covered_from,
            "covered_through_utc": now,
            "window_complete": true,
            "full_history_complete": false,
            "rest_request_count": request_count,
            "order_count": order_count,
        });
        let digest = ContentHash::of_value(&payload)?;
        let marker = PrivateStreamObservation {
            account_identity,
            generation,
            kind: PrivateStreamObservationKind::RestReconciled,
            event_key: format!(
                "rest-reconciled:{}:{}:{}",
                covered_from.0.timestamp_millis(),
                now.0.timestamp_millis(),
                digest.as_str()
            ),
            provider_at_utc: None,
            received_at_utc: now,
            transport: None,
            payload,
        };
        self.record_private_stream_observation(marker).await?;
        Ok(())
    }

    async fn private_closed_order_coverage_start(
        &self,
        account_identity: &str,
        now: UtcTimestamp,
    ) -> Result<UtcTimestamp, LabError> {
        let account_for_lookup = account_identity.to_owned();
        let latest = self
            .inner
            .database
            .call("private_stream_latest_reconciliation", move |store| {
                store.private_stream_latest_reconciliation(&account_for_lookup)
            })
            .await?;
        let Some(record) = latest else {
            return Ok(UtcTimestamp(
                now.0 - chrono::Duration::days(PRIVATE_CLOSED_ORDER_MAX_WINDOW_DAYS),
            ));
        };
        let through = record
            .observation
            .payload
            .get("covered_through_utc")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                LabError::DataCorrupt(
                    "private REST coverage marker omitted covered_through_utc".into(),
                )
            })?;
        let through = UtcTimestamp::parse_rfc3339(through)?;
        if through > now {
            return Err(LabError::DataCorrupt(
                "private REST coverage watermark is in the future".into(),
            ));
        }
        Ok(through)
    }

    async fn scan_private_closed_order_windows(
        &self,
        account_identity: &str,
        generation: u64,
        windows: &mut VecDeque<(UtcTimestamp, UtcTimestamp)>,
    ) -> Result<(usize, usize), LabError> {
        let mut request_count = 0_usize;
        let mut order_count = 0_usize;
        let mut observed_order_facts = BTreeMap::<String, ContentHash>::new();
        while let Some((start, end)) = windows.pop_front() {
            if request_count >= PRIVATE_CLOSED_ORDER_REQUEST_BUDGET {
                return Err(LabError::ResourceLimit(
                    "private closed-order reconciliation exhausted its REST request budget".into(),
                ));
            }
            ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
            let start_text = start.0.timestamp_millis().to_string();
            let end_text = end.0.timestamp_millis().to_string();
            let orders = self
                .inner
                .automation_live_venue
                .get_closed_orders(
                    None,
                    Some(&start_text),
                    Some(&end_text),
                    Some(PRIVATE_CLOSED_ORDER_LIMIT),
                )
                .await
                .map_err(|error| self.private_readback_error(generation, error))?;
            request_count = request_count.saturating_add(1);
            if Self::split_private_closed_order_window(start, end, orders.len(), windows)? {
                continue;
            }
            order_count = order_count.checked_add(orders.len()).ok_or_else(|| {
                LabError::ResourceLimit("private closed-order count overflow".into())
            })?;
            if order_count > PRIVATE_CLOSED_ORDER_RECORD_BUDGET {
                return Err(LabError::ResourceLimit(
                    "private closed-order reconciliation exceeded its record budget".into(),
                ));
            }
            for order in orders {
                self.record_unique_rest_closed_order(
                    account_identity,
                    generation,
                    order,
                    &mut observed_order_facts,
                )
                .await?;
            }
        }
        Ok((request_count, order_count))
    }

    fn split_private_closed_order_window(
        start: UtcTimestamp,
        end: UtcTimestamp,
        order_count: usize,
        windows: &mut VecDeque<(UtcTimestamp, UtcTimestamp)>,
    ) -> Result<bool, LabError> {
        if order_count < PRIVATE_CLOSED_ORDER_LIMIT as usize {
            return Ok(false);
        }
        let width = end.0.signed_duration_since(start.0);
        if width <= chrono::Duration::minutes(1) {
            return Err(LabError::ResourceLimit(
                "closed-order history is too dense for bounded exact coverage".into(),
            ));
        }
        let midpoint = UtcTimestamp(start.0 + width / 2);
        windows.push_front((midpoint, end));
        windows.push_front((start, midpoint));
        Ok(true)
    }

    async fn record_unique_rest_closed_order(
        &self,
        account_identity: &str,
        generation: u64,
        order: UpbitOrderDetail,
        seen: &mut BTreeMap<String, ContentHash>,
    ) -> Result<(), LabError> {
        let payload = upbit_order_payload(&order);
        let digest = ContentHash::of_value(&payload)?;
        if let Some(previous) = seen.get(&order.uuid) {
            if previous != &digest {
                return Err(LabError::DataCorrupt(
                    "closed-order provider facts changed within one reconciliation".into(),
                ));
            }
            return Ok(());
        }
        seen.insert(order.uuid.clone(), digest);
        self.record_rest_closed_order(account_identity, generation, &order)
            .await
    }

    async fn record_rest_closed_order(
        &self,
        account_identity: &str,
        generation: u64,
        detail: &UpbitOrderDetail,
    ) -> Result<(), LabError> {
        if detail.uuid.is_empty() || detail.uuid.len() > 128 {
            return Err(LabError::DataCorrupt(
                "closed-order REST response contains an invalid UUID".into(),
            ));
        }
        let provider_at = UtcTimestamp::parse_rfc3339(&detail.created_at)?;
        let payload = upbit_order_payload(detail);
        let digest = ContentHash::of_value(&payload)?;
        let event_key = format!("rest-order:{}:{}", detail.uuid, digest.as_str());
        self.record_private_stream_observation(PrivateStreamObservation {
            account_identity: account_identity.to_owned(),
            generation,
            kind: PrivateStreamObservationKind::RestOrderObserved,
            event_key,
            provider_at_utc: Some(provider_at),
            received_at_utc: UtcTimestamp::now(),
            transport: None,
            payload,
        })
        .await?;
        if let Some(identifier) = detail.identifier.as_deref() {
            // The history list carries no trades: an owned order is read back in full.
            self.readback_known_private_order(identifier, account_identity, generation, false)
                .await?;
        }
        Ok(())
    }

    async fn readback_known_private_order(
        &self,
        raw_identifier: &str,
        expected_account_identity: &str,
        generation: u64,
        refresh_account_after_terminal: bool,
    ) -> Result<(), LabError> {
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        let Ok(identifier) = AutomationOrderIdentifier::new(raw_identifier.to_owned()) else {
            // Provider identifiers outside the local automation namespace are
            // journal-only manual-order facts; they cannot resolve to a local
            // intent and must not take down private readiness.
            return Ok(());
        };
        let key = identifier.clone();
        let Some(target) = self
            .inner
            .database
            .call("automation_private_order_readback_target", move |store| {
                store.automation_order_readback_target(&key)
            })
            .await?
        else {
            // Manual provider orders stay in the private observation projection.
            return Ok(());
        };
        if target.account_identity != expected_account_identity {
            // The identifier belongs to another durable account scope. It is not
            // an owned order for this configured private connection.
            return Ok(());
        }
        self.readback_private_order_target(
            &identifier,
            expected_account_identity,
            generation,
            refresh_account_after_terminal,
        )
        .await
    }

    async fn readback_private_order_target(
        &self,
        identifier: &AutomationOrderIdentifier,
        expected_account_identity: &str,
        generation: u64,
        refresh_account_after_terminal: bool,
    ) -> Result<(), LabError> {
        let client = &self.inner.automation_live_venue;
        ensure_private_stream_generation(client, generation)?;
        let result = client.automation_order_by_identifier(identifier).await;
        ensure_private_stream_generation(client, generation)?;
        match result {
            Ok(Some(detail)) => {
                self.reconcile_private_venue_detail(
                    identifier,
                    detail,
                    expected_account_identity,
                    generation,
                    refresh_account_after_terminal,
                )
                .await
            }
            Ok(None) => {
                self.mark_order_needs_reconciliation(
                    identifier,
                    "VENUE_IDENTIFIER_NOT_FOUND_OUTCOME_REMAINS_UNKNOWN",
                )
                .await?;
                Err(LabError::BlockedEvidence(
                    "known LIVE order is not yet exactly readable; private readiness remains closed".into(),
                ))
            }
            Err(error) => {
                let error = self.private_readback_error(generation, error);
                self.mark_order_needs_reconciliation(
                    identifier,
                    &bounded_reason(&error.to_string()),
                )
                .await?;
                Err(error)
            }
        }
    }

    async fn reconcile_private_venue_detail(
        &self,
        identifier: &AutomationOrderIdentifier,
        detail: UpbitOrderDetail,
        expected_account_identity: &str,
        generation: u64,
        refresh_account_after_terminal: bool,
    ) -> Result<(), LabError> {
        if detail.identifier.as_deref() != Some(identifier.as_str()) {
            return Err(LabError::DataCorrupt(
                "private REST order readback returned a different identifier".into(),
            ));
        }
        if self.inner.automation_live_venue.account_identity() != expected_account_identity {
            return Err(LabError::Conflict(
                "private order readback adapter differs from the configured account scope".into(),
            ));
        }
        let id = identifier.clone();
        let now = UtcTimestamp::now();
        let result = self
            .inner
            .database
            .call("automation_private_order_reconcile", move |store| {
                store.automation_reconcile_order(&detail, now)
            })
            .await;
        let view = match result {
            Ok(view) => view,
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let Some(view) = self.read_order_view(&id).await? else {
                    return Err(error);
                };
                view
            }
            Err(error) => return Err(error),
        };
        if refresh_account_after_terminal
            && matches!(
                view.state,
                AutomationOrderState::Filled
                    | AutomationOrderState::Cancelled
                    | AutomationOrderState::Rejected
            )
        {
            self.refresh_private_account_snapshot(expected_account_identity, generation)
                .await?;
        }
        Ok(())
    }

    async fn refresh_private_account_snapshot(
        &self,
        expected_account_identity: &str,
        generation: u64,
    ) -> Result<(), LabError> {
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        let identity = self.inner.automation_live_venue.account_identity();
        if identity != expected_account_identity {
            return Err(LabError::Conflict(
                "private account refresh differs from the configured account scope".into(),
            ));
        }
        // Boxed: the read, its order readback and the second read would
        // otherwise inline into every caller's future.
        Box::pin(self.record_account_read(
            AutomationSessionMode::Live,
            &identity,
            AccountReadSource::PrivateClient { generation },
        ))
        .await
    }

    /// Reject only the stream generation whose REST request was denied.
    /// Keep provider text out of both the account diagnostics and order journal.
    fn private_readback_error(
        &self,
        generation: u64,
        error: impl Into<VenueClientError>,
    ) -> LabError {
        let error = error.into();
        if let VenueClientError::Api {
            status: 401 | 403,
            body,
        } = &error
        {
            let code = authorization_failure(body.as_bytes());
            self.inner
                .automation_live_venue
                .private_readiness_fence()
                .mark_owner_failure(
                    generation,
                    PrivateRealtimeFailure::AuthorizationRejected(code),
                );
            return LabError::BlockedEvidence("PRIVATE_STREAM_AUTHORIZATION_REJECTED".into());
        }
        client_error(error)
    }

    /// Read the account through `source` and record the read under the
    /// storage comparability rule. A LIVE read that differs from the ledger
    /// while own orders are in flight is not comparable yet: those orders are
    /// read back first, then one fresh read is recorded the same way. A
    /// transient venue failure of that readback still takes the fresh read;
    /// any other failure propagates.
    async fn record_account_read(
        &self,
        mode: AutomationSessionMode,
        account_identity: &str,
        source: AccountReadSource,
    ) -> Result<(), LabError> {
        let first = self
            .record_one_account_read(mode, account_identity, source, false)
            .await?;
        if first
            != (AccountReadOutcome::NotComparable {
                diverges: true,
                own_orders_in_flight: true,
            })
        {
            return Ok(());
        }
        // Only a transient venue failure is tolerated: the fresh read below is
        // then still not comparable within the bound and is judged past it.
        // Corrupt responses, scope violations and storage failures propagate.
        match self
            .readback_account_orders(mode, account_identity, source)
            .await
        {
            Ok(()) => {}
            Err(
                error @ (LabError::NetworkUnavailable(_)
                | LabError::RateLimited(_)
                | LabError::TemporarilyBlocked(_)),
            ) => tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_account_read_order_readback_failed",
                error = %error,
                disposition = "READ_JUDGED_ONLY_PAST_THE_BOUND"
            ),
            Err(error) => return Err(error),
        }
        self.record_one_account_read(mode, account_identity, source, true)
            .await
            .map(|_| ())
    }

    async fn record_one_account_read(
        &self,
        mode: AutomationSessionMode,
        account_identity: &str,
        source: AccountReadSource,
        own_orders_read_back: bool,
    ) -> Result<AccountReadOutcome, LabError> {
        let requested_at = read_and_reconcile_clock();
        let balances = match source {
            AccountReadSource::Venue => to_upbit_balances(
                self.automation_venue(mode)
                    .account_balances()
                    .await
                    .map_err(client_error)?,
            ),
            AccountReadSource::PrivateClient { generation } => self
                .inner
                .automation_live_venue
                .get_accounts()
                .await
                .map_err(|error| self.private_readback_error(generation, error))?,
        };
        // Private account responses do not carry an authoritative historical
        // as-of clock; bind the local observation to when the response arrived.
        let observed_at = read_and_reconcile_clock();
        let identity = account_identity.to_owned();
        let live_execution_policy = self.live_execution_policy();
        self.inner
            .database
            .call("automation_record_account_read", move |store| {
                store.automation_record_account_read_with_policy(
                    &AccountReadRequest {
                        account_identity: &identity,
                        mode,
                        requested_at,
                        observed_at,
                        received_at: observed_at,
                        balances: &balances,
                        own_orders_read_back,
                    },
                    live_execution_policy,
                )
            })
            .await
    }

    /// Read back every own order of the account that is in flight and
    /// reconcile what the venue reports, without the account refresh a
    /// terminal readback triggers elsewhere. An order the venue cannot report
    /// stays in flight.
    async fn readback_account_orders(
        &self,
        mode: AutomationSessionMode,
        account_identity: &str,
        source: AccountReadSource,
    ) -> Result<(), LabError> {
        let account = account_identity.to_owned();
        let targets = self
            .inner
            .database
            .call("automation_account_order_readback_targets", move |store| {
                store.automation_account_order_readback_targets(&account)
            })
            .await?;
        let venue = self.automation_venue(mode);
        for order in targets {
            if order.account_identity != account_identity {
                return Err(LabError::DataCorrupt(
                    "account-scoped order readback returned another account".into(),
                ));
            }
            let Some(detail) = venue
                .order_by_identifier(&order.request.client_identifier)
                .await
                .map_err(|error| match source {
                    AccountReadSource::Venue => client_error(error),
                    AccountReadSource::PrivateClient { generation } => {
                        self.private_readback_error(generation, error)
                    }
                })?
            else {
                continue;
            };
            let detail: UpbitOrderDetail = detail.into();
            let now = UtcTimestamp::now();
            self.inner
                .database
                .call("automation_account_read_order_reconcile", move |store| {
                    store.automation_reconcile_order(&detail, now)
                })
                .await?;
        }
        Ok(())
    }

    fn record_live_private_reconciliation(
        &self,
        generation: u64,
        readiness: Option<&backcraft_upbit::upbit::realtime::PrivateReadinessController>,
    ) -> Result<(), LabError> {
        let client = &self.inner.automation_live_venue;
        ensure_private_stream_generation(client, generation)?;
        let Some(readiness) = readiness else {
            return Ok(());
        };
        if readiness.is_ready() && !readiness.record_reconciled(generation) {
            return Err(LabError::BlockedEvidence(
                "private stream reconciliation raced a recovery fence".into(),
            ));
        }
        Ok(())
    }

    async fn record_private_stream_observation(
        &self,
        observation: PrivateStreamObservation,
    ) -> Result<u64, LabError> {
        let expected = observation.clone();
        let retry_observation = observation.clone();
        match self
            .record_private_stream_observation_once(observation)
            .await
        {
            Err(LabError::OutcomeUnknown(_)) => {
                if let Some(sequence) = self.read_private_stream_observation(&expected).await? {
                    return Ok(sequence);
                }
                // The exact key was absent, so one idempotent retry is safe.
                match self
                    .record_private_stream_observation_once(retry_observation)
                    .await
                {
                    Ok(sequence) => Ok(sequence),
                    Err(retry_error @ LabError::OutcomeUnknown(_)) => self
                        .read_private_stream_observation(&expected)
                        .await?
                        .ok_or(retry_error),
                    Err(retry_error) => Err(retry_error),
                }
            }
            result => result,
        }
    }

    async fn record_private_stream_observation_once(
        &self,
        observation: PrivateStreamObservation,
    ) -> Result<u64, LabError> {
        self.inner
            .database
            .call("record_private_stream_observation", move |store| {
                store.record_private_stream_observation(&observation)
            })
            .await
    }

    async fn read_private_stream_observation(
        &self,
        expected: &PrivateStreamObservation,
    ) -> Result<Option<u64>, LabError> {
        let account_identity = expected.account_identity.clone();
        let event_key = expected.event_key.clone();
        let stored = self
            .inner
            .database
            .call("private_stream_observation_readback", move |store| {
                store.private_stream_observation_by_key(&account_identity, &event_key)
            })
            .await?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        if stored.observation.kind != expected.kind
            || stored.observation.provider_at_utc != expected.provider_at_utc
            || stored.observation.payload != expected.payload
        {
            return Err(LabError::DataCorrupt(
                "private stream readback differs from the exact provider event".into(),
            ));
        }
        Ok(Some(stored.sequence))
    }

    pub(super) async fn write_automation_session(
        &self,
        write: AutomationSessionWrite,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        Box::pin(self.write_automation_session_with_scope(write, None)).await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one durable command path keeps request admission, exact readback, local replay and rejection ordered"
    )]
    async fn write_automation_session_with_scope(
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

        // A start is admitted while private recovery is closed: a hand sale is
        // acknowledged from a new session's candles, so refusing it deadlocks.
        // Every order path checks readiness itself.

        let frozen_policy_result = match &write {
            AutomationSessionWrite::Start { policy_ref, .. } => {
                let reference = policy_ref.clone();
                self.inner
                    .database
                    .call("automation_freeze_policy_revision", move |store| {
                        Ok(store
                            .load_policy_revision(&reference)?
                            .map(|revision| revision.snapshot))
                    })
                    .await
            }
            _ => Ok(None),
        };
        let frozen_policy = match frozen_policy_result {
            Ok(policy) => policy,
            Err(error) => {
                self.reject_pending_lifecycle_request(&write, &error)
                    .await?;
                return Err(error);
            }
        };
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
                    let frozen_policy = match &write {
                        AutomationSessionWrite::Start { policy_ref, .. } => {
                            let reference = policy_ref.clone();
                            self.inner
                                .database
                                .call("automation_freeze_policy_revision_replay", move |store| {
                                    Ok(store
                                        .load_policy_revision(&reference)?
                                        .map(|revision| revision.snapshot))
                                })
                                .await
                        }
                        _ => Ok(None),
                    };
                    let frozen_policy = match frozen_policy {
                        Ok(policy) => policy,
                        Err(error) => {
                            self.reject_pending_lifecycle_request(&write, &error)
                                .await?;
                            return Err(error);
                        }
                    };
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

    #[expect(
        clippy::too_many_lines,
        reason = "one cancel workflow keeps durable claim, single DELETE, identifier readback and finalization ordered"
    )]
    async fn cancel_automation_order(
        &self,
        write: AutomationSessionWrite,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let AutomationSessionWrite::CancelOrder {
            request_id,
            session_id,
            client_identifier,
            ..
        } = &write
        else {
            return Err(LabError::Internal(
                "cancel workflow received a different command".into(),
            ));
        };
        let request_id = request_id.clone();
        let session_id = session_id.clone();
        let client_identifier = client_identifier.clone();
        let request_digest = ContentHash::of_value(&write)?;
        let now = UtcTimestamp::now();
        let write_for_prepare = write.clone();
        let live_execution_policy = self.live_execution_policy();
        let preparation = self
            .inner
            .database
            .call("automation_prepare_cancel", move |store| {
                store.automation_prepare_cancel_with_policy(
                    &write_for_prepare,
                    now,
                    live_execution_policy,
                )
            })
            .await;
        let preparation = match preparation {
            Ok(preparation) => preparation,
            Err(error) => {
                let readback = self.read_automation_request(&request_id).await?;
                if let Some(response) = response_from_readback(readback.clone(), &write)? {
                    return Ok(replayed_automation_response(response));
                }
                if readback.state == AutomationRequestReadbackState::Pending
                    && readback.response.is_some()
                {
                    let response = readback.response.ok_or_else(|| {
                        LabError::DataCorrupt("pending cancel readback omitted its response".into())
                    })?;
                    let venue_uuid = response
                        .order
                        .as_ref()
                        .and_then(|order| order.venue_order_uuid.clone());
                    AutomationCancelPreparation {
                        response,
                        venue_uuid,
                        should_send: false,
                    }
                } else if matches!(error, LabError::OutcomeUnknown(_)) {
                    return Err(error);
                } else {
                    let id = request_id.clone();
                    let digest = request_digest.clone();
                    let reason = bounded_reason(&error.to_string());
                    let rejected = self
                        .inner
                        .database
                        .call("automation_reject_unclaimed_cancel", move |store| {
                            store.automation_reject_request(&id, &digest, &reason)
                        })
                        .await;
                    rejected?;
                    return Err(error);
                }
            }
        };
        if preparation.response.receipt.request_id != request_id
            || preparation.response.session.session_id != session_id
            || preparation
                .response
                .order
                .as_ref()
                .is_some_and(|order| order.client_identifier != client_identifier)
        {
            return Err(LabError::DataCorrupt(
                "durable cancel preparation does not match its request and order identity".into(),
            ));
        }
        if preparation.should_send && preparation.response.order.is_none() {
            return Err(LabError::OutcomeUnknown(
                "durable cancel claim omitted its order projection; identifier readback is required".into(),
            ));
        }
        match preparation.response.receipt.outcome {
            AutomationCommandOutcome::Applied
            | AutomationCommandOutcome::Replayed
            | AutomationCommandOutcome::NoOp => return Ok(preparation.response),
            AutomationCommandOutcome::Denied => {
                return Err(LabError::Conflict(
                    preparation
                        .response
                        .receipt
                        .reason
                        .unwrap_or_else(|| "cancel request was denied".into()),
                ));
            }
            AutomationCommandOutcome::Pending => {}
        }
        let mode = preparation.response.session.mode;
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            // A claimed cancellation may already have reached the venue. Keep
            // it pending for identifier readback; never infer a no-op or send
            // again just because the production Live gate is currently off.
            return Err(LabError::BlockedEvidence(
                AUTOMATION_LIVE_DISABLED_REASON.into(),
            ));
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        if venue.account_identity() != preparation.response.session.account_identity {
            return Err(LabError::Conflict(
                "cancel adapter identity differs from the durable session account".into(),
            ));
        }
        if preparation.should_send {
            let Some(uuid) = preparation.venue_uuid.as_deref() else {
                return Err(LabError::OutcomeUnknown(
                    "durable cancel claim has no venue UUID; identifier readback is required"
                        .into(),
                ));
            };
            // The request and order CAS are durable before this first and only
            // DELETE. Any error is resolved by identifier GET below.
            if let Err(error) = venue.cancel_order(uuid).await {
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_cancel_reply_unknown",
                    client_identifier = %client_identifier,
                    error = %error
                );
            }
        }
        let identifier = client_identifier.clone();
        let detail = venue
            .order_by_identifier(&identifier)
            .await
            .map_err(client_error)?;
        let Some(detail) = detail else {
            return Err(LabError::OutcomeUnknown(format!(
                "cancel request {} has no identifier readback; DELETE will not be repeated",
                request_id.as_str()
            )));
        };
        let detail: UpbitOrderDetail = detail.into();
        let request_id = request_id.clone();
        let finalize = self
            .inner
            .database
            .call("automation_finalize_cancel", move |store| {
                store.automation_finalize_cancel(&request_id, &detail, UtcTimestamp::now())
            })
            .await;
        match finalize {
            Ok(response) => Ok(response),
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let readback = self.read_automation_request(request_id_ref(&write)).await?;
                if let Some(response) = response_from_readback(readback.clone(), &write)? {
                    return Ok(response);
                }
                if let Some(response) = readback.response {
                    return Ok(response);
                }
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    async fn recover_pending_cancel(
        &self,
        pending: AutomationPendingCancelRequest,
    ) -> Result<(), LabError> {
        let AutomationSessionWrite::CancelOrder {
            request_id,
            session_id,
            client_identifier,
            ..
        } = &pending.write
        else {
            return Err(LabError::DataCorrupt(
                "pending cancellation recovery contains another command".into(),
            ));
        };
        let record = self
            .load_runtime_record(session_id, UtcTimestamp::now())
            .await?;
        let mode = record.view.mode;
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            if pending.claimed {
                return Err(LabError::BlockedEvidence(
                    AUTOMATION_LIVE_DISABLED_REASON.into(),
                ));
            }
            // The durable recovery projection proves the DELETE claim never
            // happened, so this request can close locally without venue I/O.
            let id = request_id.clone();
            let request = pending.write.clone();
            let digest = ContentHash::of_value(&request)?;
            let reason = AUTOMATION_LIVE_DISABLED_REASON;
            return self
                .inner
                .database
                .call(
                    "automation_reject_unclaimed_cancel_live_disabled",
                    move |store| store.automation_reject_request(&id, &digest, reason),
                )
                .await;
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        if venue.account_identity() != record.account_identity {
            return Err(LabError::Conflict(
                "cancel recovery adapter identity differs from the durable session account".into(),
            ));
        }
        let detail = venue.order_by_identifier(client_identifier).await;
        match detail {
            Ok(Some(detail)) if pending.claimed => {
                let detail: UpbitOrderDetail = detail.into();
                let id = request_id.clone();
                let result = self
                    .inner
                    .database
                    .call("automation_recover_cancel_readback", move |store| {
                        store.automation_finalize_cancel(&id, &detail, UtcTimestamp::now())
                    })
                    .await;
                result.map(|_| ())
            }
            Ok(Some(detail)) => {
                // A pre-claim request is proven never to have crossed DELETE.
                // Read its current order fact, then close the stale request so
                // a new explicit sequence can authorize any later cancel.
                let detail: UpbitOrderDetail = detail.into();
                let identifier = client_identifier.clone();
                let _readback = self
                    .inner
                    .database
                    .call("automation_recover_unclaimed_cancel_order", move |store| {
                        store.automation_reconcile_order(&detail, UtcTimestamp::now())?;
                        store.automation_order_readback(&identifier)
                    })
                    .await?;
                let id = request_id.clone();
                let request = pending.write.clone();
                let digest = ContentHash::of_value(&request)?;
                let reason = "cancel request was not claimed before restart; order was read back and no DELETE was repeated";
                self.inner
                    .database
                    .call(
                        "automation_reject_unclaimed_cancel_recovery",
                        move |store| store.automation_reject_request(&id, &digest, reason),
                    )
                    .await
            }
            Ok(None) if pending.claimed => Err(LabError::OutcomeUnknown(format!(
                "claimed cancel {} remains pending after identifier 404; DELETE will not be repeated",
                request_id.as_str()
            ))),
            Ok(None) => {
                let id = request_id.clone();
                let request = pending.write.clone();
                let digest = ContentHash::of_value(&request)?;
                let reason = "unclaimed cancel request had no venue identifier readback at restart; no DELETE was sent";
                self.inner
                    .database
                    .call("automation_reject_unclaimed_cancel_404", move |store| {
                        store.automation_reject_request(&id, &digest, reason)
                    })
                    .await
            }
            Err(error) => Err(client_error(error)),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one bounded session cycle orders account/order recovery before causal decisions and admissions"
    )]
    async fn process_automation_record(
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
        let pending_orders = self.load_pending_orders(&record.view.session_id).await?;
        let (has_unresolved, dispatched) =
            self.process_pending_orders(record, &pending_orders).await?;
        if dispatched || has_unresolved || exits_only {
            return Ok(());
        }

        let user_controlled_state = matches!(
            record.view.state,
            AutomationSessionState::Paused | AutomationSessionState::Stopped
        );
        let order_readback_reason =
            record.view.recovery_reason.as_deref() == Some("ORDER_READBACK_REQUIRED");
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
                // order recovery finds a fresh mark: every bar is saved as a catch-up HOLD, without an
                // account read, a decision, an order or a protection check.
                return self.process_next_decision_batch(record, true).await;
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
                self.process_next_decision_batch(record, true).await?;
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
            && record
                .view
                .recovery_reason
                .as_deref()
                .is_none_or(|reason| reason == AUTOMATION_RECONCILIATION_REASON)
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
        self.process_next_decision_batch(record, false).await?;
        // The atomic decision write is the durable source for recovery. Read it
        // back before converting a BUY/SELL intent into a reservation.
        if record.view.state == AutomationSessionState::Running {
            let refreshed = self
                .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                .await?;
            *record = refreshed;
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
            || !matches!(record.view.risk.hard_stop_loss_bps, Some(1..=10_000))
            || !super::realtime_runtime::live_private_readiness_is_open(self, record.view.mode)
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
                let observed_at = UtcTimestamp::now();
                match verify_market_rules(
                    &record.view.market,
                    &chance,
                    AutomationSessionMode::Live,
                    observed_at,
                ) {
                    Ok(rules) => {
                        self.record_live_market_rules(
                            &record.account_identity,
                            &record.view.market,
                            rules,
                        );
                    }
                    Err(error) => {
                        self.invalidate_live_market_rules(
                            &record.account_identity,
                            &record.view.market,
                            observed_at,
                        );
                        tracing::warn!(
                            target: crate::log_target::AUTOMATION_SERVICE,
                            event = "automation_live_market_rules_invalid",
                            session_id = %record.view.session_id,
                            market = %record.view.market,
                            error = %error
                        );
                    }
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
    async fn stop_flat_session_past_window(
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
    /// it can be resumed. It decides, orders and checks no stop.
    async fn keep_paused_session_current(
        &self,
        record: &mut AutomationRuntimeRecord,
    ) -> Result<(), LabError> {
        let balance_fresh = record.view.account_risk.as_ref().is_some_and(|risk| {
            risk.balance.freshness == crate::contracts::AutomationFreshness::Fresh
        });
        self.process_next_decision_batch(record, false).await?;
        if !balance_fresh
            && super::realtime_runtime::live_private_readiness_is_open(self, record.view.mode)
        {
            self.refresh_account(record.view.mode, &record.account_identity)
                .await?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one bounded evaluator pass preserves finalized-candle causality through catch-up and durable intent"
    )]
    async fn process_next_decision_batch(
        &self,
        record: &mut AutomationRuntimeRecord,
        restart_replay: bool,
    ) -> Result<(), LabError> {
        let decision_guard = if record.view.mode == AutomationSessionMode::Live {
            self.inner
                .automation_live_venue
                .live_order_send_gate()
                .map(|gate| {
                    let generation = gate.generation();
                    (gate, generation)
                })
        } else {
            None
        };
        let mut checkpoint = restore_checkpoint(record)?;
        verify_checkpoint_cursor(&checkpoint, &record.view)?;
        let now = UtcTimestamp::now();
        let fetch = decision_fetch_count(record, &checkpoint, now)?;
        if fetch.count == 0 {
            return Ok(());
        }
        let observations = self
            .poll_observations(
                &record.view.market,
                record.view.decision_interval,
                fetch.count,
            )
            .await?;
        // The fetch is bounded. Without verified absence evidence for the span
        // before its first candidate the session fails closed below, like any
        // other unexplained gap; only a clamped backlog is named as such.
        let page_exceeded =
            backlog_page_misses_cursor(record.view.last_finalized_candle_at, fetch, &observations);
        let candidates = observations
            .into_iter()
            .filter(|observation| {
                record
                    .view
                    .last_finalized_candle_at
                    .is_none_or(|cursor| observation.candle.close_time_utc > cursor)
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok(());
        }

        // A source that needs more bars than one bounded page can never be
        // fed: its cursor only ages. Fence it like the other source gaps; poll
        // failures below stay transient and propagate.
        let plan = match cross_source_fetch_plan(&checkpoint, UtcTimestamp::now()) {
            Ok(plan) => plan,
            Err(error @ LabError::DataGap(_)) => {
                self.hold_automation_source_gap(record, &error).await?;
                *record = self
                    .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                    .await?;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let source_bars = self.load_cross_interval_bars(plan).await?;
        let batch_end = candidates.len().min(AUTOMATION_CATCHUP_LIMIT);
        for index in 0..batch_end {
            if self.inner.stop.is_cancelled() {
                return Err(LabError::Cancelled(
                    "automation candle processing stopped".into(),
                ));
            }
            let observation = candidates[index].clone();
            let is_last_available = index + 1 == candidates.len();
            let paused = record.view.state == AutomationSessionState::Paused;
            let fence = if paused {
                Some("SESSION_PAUSED")
            } else {
                [ACCOUNT_FLOW_FENCE_REASON, ORDER_READBACK_FENCE_REASON]
                    .into_iter()
                    .find(|reason| record.view.recovery_reason.as_deref() == Some(*reason))
                    .filter(|_| record.view.state == AutomationSessionState::NeedsReconciliation)
            };
            let is_current_eligible = fence.is_none()
                && is_last_available
                && age_seconds(UtcTimestamp::now(), observation.candle.close_time_utc)?
                    <= i64::from(record.view.risk.max_feed_age_seconds);
            let boundary_gap = match record.view.last_finalized_candle_at {
                Some(cursor) => observation.candle.open_time_utc != cursor,
                None => {
                    observation.candle.close_time_utc > record.view.created_at_utc
                        && observation.candle.close_time_utc
                            != first_close_after(
                                record.view.created_at_utc,
                                record.view.decision_interval,
                            )?
                }
            };
            // A provider-confirmed absent bar is not a gap: the next actual bar
            // is admitted with the same verified coverage paper sessions use.
            let mut coverage = VerifiedProviderCoverage::empty();
            if boundary_gap {
                match self.automation_cursor_gap(record, &observation).await? {
                    AutomationCursorGap::ProviderConfirmedAbsent(verified) => coverage = verified,
                    AutomationCursorGap::AwaitingProviderConfirmation => {
                        // Bounded in storage: once the wait recorded for this
                        // gap has lasted `max_feed_age_seconds` the gap
                        // classifies as PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT.
                        if self
                            .record_absence_confirmation_wait(record, &observation)
                            .await?
                        {
                            tracing::warn!(
                                target: crate::log_target::AUTOMATION_SERVICE,
                                event = "automation_awaiting_provider_absence_confirmation",
                                session_id = %record.view.session_id,
                                market = %record.view.market.code(),
                                blocked_candle_open = %observation.candle.open_time_utc,
                                blocked_candle_close = %observation.candle.close_time_utc,
                                recovery_after_seconds_past_wait_start =
                                    record.view.risk.max_feed_age_seconds,
                                outcome = "NO_DECISION_UNTIL_CONFIRMED_OR_RECOVERY"
                            );
                        }
                        return Err(LabError::BlockedEvidence(format!(
                            "AWAITING_PROVIDER_ABSENCE_CONFIRMATION: {} {:?} candle gap before {}",
                            record.view.market.code(),
                            record.view.decision_interval,
                            observation.candle.open_time_utc
                        )));
                    }
                    AutomationCursorGap::RecoveryRequired => {
                        // Storage re-judges the evidence in the same transaction
                        // that enters recovery; evidence that changed meanwhile
                        // is retried on the next pass, never acted on here.
                        let page_exceeded = index == 0 && page_exceeded;
                        return match self
                            .fail_closed_candle_gap(record, &observation, page_exceeded)
                            .await?
                        {
                            AutomationCursorGap::RecoveryRequired => Ok(()),
                            _ => Err(LabError::BlockedEvidence(
                                "AUTOMATION_GAP_EVIDENCE_CHANGED_DURING_PROCESSING".into(),
                            )),
                        };
                    }
                    AutomationCursorGap::Contiguous => {
                        return Err(LabError::Conflict(
                            "automation candle cursor changed during finalized-candle processing"
                                .into(),
                        ));
                    }
                }
            }

            if let Err(error) = feed_causal_sources(
                &mut checkpoint,
                &source_bars,
                observation.candle.close_time_utc,
            ) {
                self.record_preparation(
                    record,
                    &observation,
                    &checkpoint,
                    crate::contracts::DecisionPreparationStatus::AwaitingPolicySources,
                )
                .await?;
                if matches!(error, LabError::DataGap(_)) {
                    self.hold_automation_source_gap(record, &error).await?;
                    *record = self
                        .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                        .await?;
                    return Ok(());
                }
                return Err(error);
            }
            let pre_start = observation.candle.close_time_utc <= record.view.created_at_utc;
            if pre_start || !is_current_eligible {
                let cash = cash_position()?;
                let evaluation =
                    checkpoint.observe_with_provider_coverage(&observation, cash, &coverage)?;
                checkpoint.last_observation = Some(observation.clone());
                if pre_start {
                    checkpoint.episode_opened_at = None;
                    checkpoint.held_decision_bars = 0;
                } else {
                    // No order is in flight while catching up, so a position
                    // held at the cursor is still held: count the real bar and
                    // keep its low for the next fresh bar's protection check.
                    if checkpoint.episode_opened_at.is_some() {
                        checkpoint.held_decision_bars = checkpoint
                            .held_decision_bars
                            .checked_add(1)
                            .ok_or_else(|| {
                                LabError::ResourceLimit("held decision bar count overflow".into())
                            })?;
                    }
                    // A pause is the owner's own: on resume only the price
                    // then counts, not a dip that recovered meanwhile.
                    if !paused {
                        checkpoint.note_catch_up_low(observation.candle.low);
                    }
                }
                if pre_start {
                    self.persist_warmup_candle(record, &observation, &checkpoint, restart_replay)
                        .await?;
                } else {
                    let reason = if let Some(fence) = fence {
                        fence
                    } else if age_seconds(UtcTimestamp::now(), observation.candle.close_time_utc)?
                        > i64::from(record.view.risk.max_feed_age_seconds)
                    {
                        "FEED_STALE"
                    } else {
                        "SUPERSEDED_BY_CURRENT_CAUSAL_CANDLE"
                    };
                    self.persist_catchup_decision(
                        record,
                        &observation,
                        &checkpoint,
                        evaluation.as_ref(),
                        reason,
                    )
                    .await?;
                }
                record.view.last_finalized_candle_at = Some(observation.candle.close_time_utc);
                continue;
            }

            if !super::realtime_runtime::live_private_readiness_is_open(self, record.view.mode) {
                self.record_preparation(
                    record,
                    &observation,
                    &checkpoint,
                    crate::contracts::DecisionPreparationStatus::PrivateReadinessBlocked,
                )
                .await?;
                return Ok(());
            }

            self.refresh_account(record.view.mode, &record.account_identity)
                .await?;
            let received_at = UtcTimestamp::now();
            let position = self
                .read_account_position(
                    &record.view.session_id,
                    observation.candle.close,
                    received_at,
                )
                .await?;
            validate_account_position_freshness(
                &position,
                received_at,
                record.view.risk.max_balance_age_seconds,
            )?;
            let position_view = advance_position_checkpoint(
                &mut checkpoint,
                &position,
                observation.candle.close_time_utc,
                observation.candle.interval,
            )?;
            let evaluation = checkpoint.observe_with_provider_coverage(
                &observation,
                position_view,
                &coverage,
            )?;
            checkpoint.last_observation = Some(observation.clone());
            if let Some(mut evaluation) = evaluation {
                if evaluation.decision_time != observation.candle.close_time_utc {
                    return Err(LabError::DataCorrupt(
                        "strategy evaluation time differs from its finalized source candle".into(),
                    ));
                }
                // A stop breached only during catch-up bars still exits here:
                // stale bars are never traded on, but their lows are judged.
                let catch_up_low = checkpoint.catch_up_low.take();
                let worst_low = catch_up_low.map_or(observation.candle.low, |low| {
                    low.min(observation.candle.low)
                });
                let breached_protection = position.protection.filter(|protection| {
                    backcraft_engine::automation::protection::evaluate_protection_breached(
                        protection,
                        worst_low,
                        observation.candle.close,
                    )
                });
                if breached_protection.is_some() {
                    apply_protection_breach(&mut evaluation, &mut checkpoint)?;
                    checkpoint.reentry_cooldown =
                        backcraft_engine::engine::protection::ReentryCooldown::after_hard_stop(
                            record.view.risk.reentry_cooldown_bars,
                        );
                } else {
                    // Outside the window the strategy neither enters nor
                    // exits; only the hard stop above still acts.
                    if !crate::contracts::inside_active_window(
                        record.view.active_from,
                        record.view.active_until,
                        observation.candle.close_time_utc,
                    ) {
                        evaluation.constrained_target_weight = position.actual_weight;
                        evaluation.state_after = evaluation.state_before;
                        evaluation
                            .reasons
                            .push(crate::contracts::ReasonCode::OutsideActiveWindow);
                    }
                    checkpoint
                        .reentry_cooldown
                        .hold_entry(&mut evaluation, position.actual_weight);
                }
                let action =
                    action_for_target(evaluation.constrained_target_weight, position.actual_weight);
                let mut evaluation_json =
                    evaluation_to_value(&evaluation, Some(position.actual_weight));
                if let Some(protection) = breached_protection.as_ref() {
                    record_protection_breach_in_evaluation_json(
                        &mut evaluation_json,
                        protection,
                        &observation.candle,
                    );
                    if let Some(low) = catch_up_low {
                        evaluation_json["hard_stop_loss_breached"]["catch_up_low"] =
                            serde_json::json!(low);
                    }
                }
                let intent_id = AutomationIntentId::from_seed(&format!(
                    "{}:{}",
                    record.view.session_id.as_str(),
                    observation.id.as_str()
                ));
                self.record_decision(
                    &record.view.session_id,
                    &observation,
                    &checkpoint,
                    &intent_id,
                    action,
                    &evaluation_json,
                    received_at,
                    restart_replay,
                    decision_guard.clone(),
                )
                .await?;
                record.view.last_finalized_candle_at = Some(observation.candle.close_time_utc);
            } else {
                checkpoint.last_observation = Some(observation.clone());
                let warmup = serde_json::json!({
                    "kind": "POLICY_WARMUP",
                    "completed_bars_seen": checkpoint.evaluator.completed_bars_seen(),
                    "decision_time": observation.candle.close_time_utc,
                });
                if restart_replay {
                    let intent_id = AutomationIntentId::from_seed(&format!(
                        "{}:{}",
                        record.view.session_id.as_str(),
                        observation.id.as_str()
                    ));
                    self.record_decision(
                        &record.view.session_id,
                        &observation,
                        &checkpoint,
                        &intent_id,
                        "HOLD",
                        &warmup,
                        received_at,
                        true,
                        decision_guard.clone(),
                    )
                    .await?;
                } else {
                    self.persist_warmup_candle(record, &observation, &checkpoint, false)
                        .await?;
                }
                record.view.last_finalized_candle_at = Some(observation.candle.close_time_utc);
            }
        }
        if restart_replay {
            let refreshed = self
                .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                .await?;
            *record = refreshed;
            return Ok(());
        }
        Ok(())
    }

    async fn process_pending_intents(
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
        let current = record.view.last_finalized_candle_at == Some(intent.decision_time);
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
        if record.view.state == AutomationSessionState::NeedsReconciliation {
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
    async fn admit_pending_intent(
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
        if !super::realtime_runtime::live_private_readiness_is_open(self, mode) {
            self.record_admission_deferral(
                &record.view.session_id,
                crate::contracts::AdmissionDeferredTarget::PendingIntent(intent.intent_id.clone()),
                crate::contracts::AdmissionDeferredReason::PrivateAccountRecoveryRequired,
                None,
            )
            .await?;
            return Ok(());
        }
        // Keep the restored source-checkpoint future out of the order-admission frame.
        if !Box::pin(self.pending_intent_sources_ready(record)).await? {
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
                return self
                    .reject_intent(
                        &intent.intent_id,
                        &bounded_reason(&error.to_string()),
                        UtcTimestamp::now(),
                    )
                    .await;
            }
        };
        if let Err(error) = validate_account_position_freshness(
            &position,
            UtcTimestamp::now(),
            record.view.risk.max_balance_age_seconds,
        ) {
            return self
                .reject_intent(
                    &intent.intent_id,
                    &bounded_reason(&error.to_string()),
                    UtcTimestamp::now(),
                )
                .await;
        }
        let plan = match plan_order(target_weight, &position, intent.decision_mark) {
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
                return self
                    .reject_intent(
                        &intent.intent_id,
                        &bounded_reason(&error.to_string()),
                        UtcTimestamp::now(),
                    )
                    .await;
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
        let venue = self.automation_venue(mode);
        if let Err(error) = verify_venue_mode(venue, mode) {
            return self
                .reject_intent(
                    &intent.intent_id,
                    &bounded_reason(&error.to_string()),
                    UtcTimestamp::now(),
                )
                .await;
        }
        let chance = match venue.order_chance(&record.view.market).await {
            Ok(chance) => chance,
            Err(error) => {
                return self
                    .reject_intent(
                        &intent.intent_id,
                        &bounded_reason(&error.to_string()),
                        UtcTimestamp::now(),
                    )
                    .await;
            }
        };
        let rules_observed_at = UtcTimestamp::now();
        let rules = match verify_market_rules(&record.view.market, &chance, mode, rules_observed_at)
        {
            Ok(rules) => {
                if mode == AutomationSessionMode::Live {
                    self.record_live_market_rules(
                        &record.account_identity,
                        &record.view.market,
                        rules.clone(),
                    );
                }
                rules
            }
            Err(error) => {
                if mode == AutomationSessionMode::Live {
                    self.invalidate_live_market_rules(
                        &record.account_identity,
                        &record.view.market,
                        rules_observed_at,
                    );
                }
                return self
                    .reject_intent(
                        &intent.intent_id,
                        &bounded_reason(&error.to_string()),
                        UtcTimestamp::now(),
                    )
                    .await;
            }
        };
        let plan = match fit_buy_to_unreserved_cash(plan, position.unreserved_krw, rules.bid_fee) {
            Ok(plan) => plan,
            Err(error) => {
                return self
                    .reject_intent(
                        &intent.intent_id,
                        &bounded_reason(&error.to_string()),
                        UtcTimestamp::now(),
                    )
                    .await;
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
                return self
                    .reject_intent(
                        &intent.intent_id,
                        &bounded_reason(&error.to_string()),
                        UtcTimestamp::now(),
                    )
                    .await;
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
                self.reject_intent(
                    &intent.intent_id,
                    &bounded_reason(&error.to_string()),
                    UtcTimestamp::now(),
                )
                .await
            }
        }
    }

    async fn process_pending_orders(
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
                if view.as_ref().is_none_or(|view| {
                    !matches!(
                        view.state,
                        AutomationOrderState::Filled
                            | AutomationOrderState::Cancelled
                            | AutomationOrderState::Rejected
                    )
                }) {
                    unresolved = true;
                }
            }
        }
        if unresolved || record.view.state != AutomationSessionState::Running {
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

    async fn dispatch_reserved_order(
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
        if !super::realtime_runtime::live_private_readiness_is_open(self, mode) {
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
        let rules_observed_at = UtcTimestamp::now();
        let rules =
            match verify_market_rules(&order.request.market, &chance, mode, rules_observed_at) {
                Ok(rules) => {
                    if mode == AutomationSessionMode::Live {
                        self.record_live_market_rules(
                            &order.account_identity,
                            &order.request.market,
                            rules.clone(),
                        );
                    }
                    rules
                }
                Err(error) => {
                    if mode == AutomationSessionMode::Live {
                        self.invalidate_live_market_rules(
                            &order.account_identity,
                            &order.request.market,
                            rules_observed_at,
                        );
                    }
                    return Err(error);
                }
            };
        let identifier = order.request.client_identifier.clone();
        let now = UtcTimestamp::now();
        let risk_guard = self.inner.risk_guard.clone();
        let live_execution_policy = self.live_execution_policy();
        let private_readiness =
            super::realtime_runtime::live_private_readiness_required(self, mode)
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
                        Ok(view) if view.state == AutomationOrderState::Rejected => {
                            return Err(error);
                        }
                        Ok(_) => return Err(error),
                        Err(LabError::Conflict(_) | LabError::OutcomeUnknown(_)) => {
                            let latest = self
                                .read_order_view(&order.request.client_identifier)
                                .await?;
                            if latest.is_some_and(|view| {
                                matches!(
                                    view.state,
                                    AutomationOrderState::Filled
                                        | AutomationOrderState::Cancelled
                                        | AutomationOrderState::Rejected
                                )
                            }) {
                                return Ok(());
                            }
                            if let Some(latest) = self
                                .load_pending_orders(&order.session_id)
                                .await?
                                .into_iter()
                                .find(|candidate| {
                                    candidate.request.client_identifier
                                        == order.request.client_identifier
                                })
                            {
                                let _ = self.readback_pending_order(&latest, mode).await?;
                                return Ok(());
                            }
                            return Err(error);
                        }
                        Err(rejection_error) => return Err(rejection_error),
                    }
                }
                if matches!(
                    current.state,
                    AutomationOrderState::Filled
                        | AutomationOrderState::Cancelled
                        | AutomationOrderState::Rejected
                ) {
                    return Ok(());
                }
                if let Some(latest) = self
                    .load_pending_orders(&order.session_id)
                    .await?
                    .into_iter()
                    .find(|candidate| {
                        candidate.request.client_identifier == order.request.client_identifier
                    })
                {
                    let _ = self.readback_pending_order(&latest, mode).await?;
                    return Ok(());
                }
                return Err(error);
            }
        };
        self.submit_claimed_order(order, mode, dispatch, send_generation)
            .await
    }

    async fn submit_claimed_order(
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
        if !super::realtime_runtime::live_private_readiness_is_open(self, mode) {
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

    async fn readback_pending_order(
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

    async fn reconcile_venue_detail(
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
                if matches!(
                    view.state,
                    AutomationOrderState::Filled
                        | AutomationOrderState::Cancelled
                        | AutomationOrderState::Rejected
                ) {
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

    async fn mark_order_needs_reconciliation(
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

    async fn dispatch_reserved_by_identifier(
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

    async fn record_admission_deferral(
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

    fn preparation_fact(
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        status: crate::contracts::DecisionPreparationStatus,
    ) -> Result<crate::contracts::DecisionPreparation, LabError> {
        Ok(crate::contracts::DecisionPreparation {
            status,
            market: record.view.market.clone(),
            interval: record.view.decision_interval,
            observation_id: observation.id.clone(),
            decision_time: observation.candle.close_time_utc,
            completed_bars_seen: checkpoint.evaluator.completed_bars_seen(),
            required_bars: u64::try_from(checkpoint.evaluator.decision_warmup_bars().max(1))
                .map_err(|_| {
                    LabError::ResourceLimit("decision preparation warmup overflow".into())
                })?,
        })
    }

    async fn record_preparation(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        status: crate::contracts::DecisionPreparationStatus,
    ) -> Result<(), LabError> {
        let preparation = Self::preparation_fact(record, observation, checkpoint, status)?;
        let session_id = record.view.session_id.clone();
        self.inner
            .database
            .call("automation_record_preparation", move |store| {
                store.automation_record_preparation(&session_id, &preparation, UtcTimestamp::now())
            })
            .await?;
        Ok(())
    }

    async fn persist_catchup_decision(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        evaluation: Option<&StrategyEvaluation>,
        reason: &str,
    ) -> Result<(), LabError> {
        let intent_id = AutomationIntentId::from_seed(&format!(
            "{}:{}",
            record.view.session_id.as_str(),
            observation.id.as_str()
        ));
        let policy_evaluation = evaluation.map(|evaluation| evaluation_to_value(evaluation, None));
        let evaluation_json = serde_json::json!({
            "recovery_disposition": reason,
            "decision_time_utc": observation.candle.close_time_utc,
            "policy_evaluation": policy_evaluation,
        });
        self.record_decision(
            &record.view.session_id,
            observation,
            checkpoint,
            &intent_id,
            "HOLD",
            &evaluation_json,
            UtcTimestamp::now(),
            record.view.state == AutomationSessionState::NeedsReconciliation,
            None,
        )
        .await?;
        Ok(())
    }

    async fn automation_cursor_gap(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
    ) -> Result<AutomationCursorGap, LabError> {
        let session_id = record.view.session_id.clone();
        let candle = observation.clone();
        self.inner
            .database
            .call("automation_cursor_gap_evidence", move |store| {
                store.automation_cursor_gap(&session_id, &candle, UtcTimestamp::now())
            })
            .await
    }

    async fn fail_closed_candle_gap(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        page_exceeded: bool,
    ) -> Result<AutomationCursorGap, LabError> {
        let session_id = record.view.session_id.clone();
        let candle = observation.clone();
        self.inner
            .database
            .call("automation_candle_gap_recovery", move |store| {
                store.automation_fail_closed_candle_gap_after_page(
                    &session_id,
                    &candle,
                    UtcTimestamp::now(),
                    page_exceeded,
                )
            })
            .await
    }

    async fn record_absence_confirmation_wait(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
    ) -> Result<bool, LabError> {
        let session_id = record.view.session_id.clone();
        let candle = observation.clone();
        self.inner
            .database
            .call("automation_absence_confirmation_wait", move |store| {
                store.automation_record_absence_confirmation_wait(
                    &session_id,
                    &candle,
                    UtcTimestamp::now(),
                )
            })
            .await
    }

    /// Fail a RUNNING session closed when an absence proof it already stepped
    /// across no longer stands; storage rejects reserved entries first and
    /// defers recovery while a reserved exit is still to be sent.
    async fn fail_closed_withdrawn_absence_proofs(
        &self,
        record: &mut AutomationRuntimeRecord,
    ) -> Result<AutomationProofRecheck, LabError> {
        let session_id = record.view.session_id.clone();
        let outcome = self
            .inner
            .database
            .call("automation_absence_proof_recheck", move |store| {
                store.automation_fail_closed_withdrawn_absence_proofs(
                    &session_id,
                    UtcTimestamp::now(),
                )
            })
            .await?;
        let (reason, outcome_label) = match outcome {
            AutomationProofRecheck::Standing => return Ok(outcome),
            AutomationProofRecheck::ExitsInFlight(reason) => {
                (reason, "RESERVED_EXIT_SENT_BEFORE_RECOVERY")
            }
            AutomationProofRecheck::Recovered(reason) => (reason, "SESSION_ENTERED_RECOVERY"),
        };
        tracing::warn!(
            target: crate::log_target::AUTOMATION_SERVICE,
            event = "automation_provider_absence_proof_withdrawn",
            session_id = %record.view.session_id,
            reason,
            outcome = outcome_label
        );
        *record = self
            .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
            .await?;
        Ok(outcome)
    }

    async fn persist_warmup_candle(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        restart_replay: bool,
    ) -> Result<(), LabError> {
        let preparation = Self::preparation_fact(
            record,
            observation,
            checkpoint,
            crate::contracts::DecisionPreparationStatus::PolicyWarmup,
        )?;
        if restart_replay {
            let evaluation = serde_json::json!({
                "phase": "POLICY_WARMUP",
                "decision_time": observation.candle.close_time_utc,
                "completed_bars_seen": checkpoint.evaluator.completed_bars_seen(),
                "preparation": preparation,
            });
            let id = AutomationIntentId::from_seed(&format!(
                "{}:{}",
                record.view.session_id.as_str(),
                observation.id.as_str()
            ));
            return self
                .record_decision(
                    &record.view.session_id,
                    observation,
                    checkpoint,
                    &id,
                    "HOLD",
                    &evaluation,
                    UtcTimestamp::now(),
                    true,
                    None,
                )
                .await;
        }
        let session_id = record.view.session_id.clone();
        let observation = observation.clone();
        let close_time = observation.candle.close_time_utc;
        let checkpoint_json = serde_json::to_string(checkpoint)?;
        let received = UtcTimestamp::now();
        let result = self
            .inner
            .database
            .call("automation_record_warmup_candle", move |store| {
                store.automation_record_candle_with_preparation(
                    &session_id,
                    &observation,
                    &checkpoint_json,
                    received,
                    Some(&preparation),
                )
            })
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let session_id = record.view.session_id.clone();
                let live_execution_policy = self.live_execution_policy();
                let restored = self
                    .inner
                    .database
                    .call("automation_warmup_cursor_readback", move |store| {
                        store.automation_runtime_record_with_policy(
                            &session_id,
                            UtcTimestamp::now(),
                            live_execution_policy,
                        )
                    })
                    .await?;
                if restored.view.last_finalized_candle_at == Some(close_time) {
                    Ok(())
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "these exact source, evaluator and recovery facts form one atomic store decision"
    )]
    async fn record_decision(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        intent_id: &AutomationIntentId,
        action: &str,
        evaluation_json: &Value,
        received_at: UtcTimestamp,
        restart_replay: bool,
        decision_guard: Option<(
            backcraft_upbit::upbit::live_order_control::LiveOrderSendGate,
            u64,
        )>,
    ) -> Result<(), LabError> {
        let replay_guard = decision_guard.clone();
        let session = session_id.clone();
        let candle = observation.clone();
        let checkpoint_json = serde_json::to_string(checkpoint)?;
        let intent = intent_id.clone();
        let action_value = action.to_owned();
        let retry_action = action_value.clone();
        let evaluation = evaluation_json.clone();
        let result = self
            .inner
            .database
            .call("automation_record_decision", move |store| {
                let rejection = decision_guard
                    .as_ref()
                    .filter(|(gate, generation)| {
                        !gate.is_enabled() || gate.generation() != *generation
                    })
                    .map(|_| "LIVE_ORDER_SEND_GENERATION_CHANGED");
                store.automation_record_decision_with_rejection(
                    &session,
                    &candle,
                    &checkpoint_json,
                    &intent,
                    &action_value,
                    &evaluation,
                    received_at,
                    rejection,
                )
            })
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(error @ LabError::OutcomeUnknown(_)) => {
                // The operation is a single immutable (session, observation)
                // transaction; exact replay is a durable no-op if it landed.
                let session = session_id.clone();
                let candle = observation.clone();
                let checkpoint_json = serde_json::to_string(checkpoint)?;
                let intent = intent_id.clone();
                let action = retry_action;
                let evaluation = evaluation_json.clone();
                let replay = self
                    .inner
                    .database
                    .call("automation_record_decision_readback", move |store| {
                        let rejection = replay_guard
                            .as_ref()
                            .filter(|(gate, generation)| {
                                !gate.is_enabled() || gate.generation() != *generation
                            })
                            .map(|_| "LIVE_ORDER_SEND_GENERATION_CHANGED");
                        store.automation_record_decision_with_rejection(
                            &session,
                            &candle,
                            &checkpoint_json,
                            &intent,
                            &action,
                            &evaluation,
                            UtcTimestamp::now(),
                            rejection,
                        )
                    })
                    .await;
                match replay {
                    Ok(_) => Ok(()),
                    Err(replay_error) => {
                        let session = session_id.clone();
                        let live_execution_policy = self.live_execution_policy();
                        let current = self
                            .inner
                            .database
                            .call("automation_decision_cursor_readback", move |store| {
                                store.automation_runtime_record_with_policy(
                                    &session,
                                    UtcTimestamp::now(),
                                    live_execution_policy,
                                )
                            })
                            .await;
                        if current.is_ok_and(|record| {
                            record.view.last_finalized_candle_at
                                == Some(observation.candle.close_time_utc)
                        }) {
                            Ok(())
                        } else if restart_replay {
                            Err(replay_error)
                        } else {
                            Err(error)
                        }
                    }
                }
            }
            Err(error) => Err(error),
        }
    }

    async fn load_pending_orders(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
    ) -> Result<Vec<AutomationPendingOrder>, LabError> {
        let id = session_id.clone();
        self.inner
            .database
            .call("automation_pending_orders", move |store| {
                store.automation_pending_orders(&id)
            })
            .await
    }

    async fn load_pending_intents(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
    ) -> Result<Vec<AutomationPendingIntent>, LabError> {
        let id = session_id.clone();
        self.inner
            .database
            .call("automation_pending_intents", move |store| {
                store.automation_pending_intents(&id)
            })
            .await
    }

    async fn load_runtime_record(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationRuntimeRecord, LabError> {
        let id = session_id.clone();
        let live_execution_policy = self.live_execution_policy();
        self.inner
            .database
            .call("automation_runtime_record", move |store| {
                store.automation_runtime_record_with_policy(&id, now, live_execution_policy)
            })
            .await
    }

    async fn read_automation_request(
        &self,
        request_id: &RequestId,
    ) -> Result<AutomationSessionRequestReadback, LabError> {
        let id = request_id.clone();
        self.inner
            .database
            .call("automation_readback_request", move |store| {
                store.automation_readback_request(&id)
            })
            .await
    }

    async fn read_order_view(
        &self,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<Option<crate::contracts::AutomationOrderView>, LabError> {
        let id = identifier.clone();
        self.inner
            .database
            .call("automation_order_readback", move |store| {
                store.automation_order_readback(&id)
            })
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

    async fn reject_intent(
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

    async fn hold_automation_source_gap(
        &self,
        record: &AutomationRuntimeRecord,
        error: &LabError,
    ) -> Result<(), LabError> {
        let id = record.view.session_id.clone();
        let expected = record.view.sequence;
        let reason = format!("SOURCE_COVERAGE_GAP: {error}")
            .chars()
            .take(1024)
            .collect::<String>();
        let now = UtcTimestamp::now();
        self.inner
            .database
            .call("automation_hold_source_gap", move |store| {
                store.automation_hold_source_gap(&id, expected, &reason, now)
            })
            .await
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

    async fn refresh_account(
        &self,
        mode: AutomationSessionMode,
        expected_account_identity: &str,
    ) -> Result<(), LabError> {
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return Err(LabError::BlockedEvidence(
                AUTOMATION_LIVE_DISABLED_REASON.into(),
            ));
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        let identity = venue.account_identity();
        if identity != expected_account_identity {
            return Err(LabError::Conflict(
                "account refresh adapter identity differs from the durable session scope".into(),
            ));
        }
        Box::pin(self.record_account_read(mode, &identity, AccountReadSource::Venue)).await
    }

    async fn read_account_position(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        mark: PriceKrw,
        now: UtcTimestamp,
    ) -> Result<AutomationAccountPosition, LabError> {
        let id = session_id.clone();
        self.inner
            .database
            .call("automation_account_position", move |store| {
                store.automation_account_position(&id, mark, now)
            })
            .await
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

    async fn poll_observations(
        &self,
        market: &crate::contracts::MarketId,
        interval: CandleInterval,
        count: u32,
    ) -> Result<Vec<CandleObservation>, LabError> {
        let count = crate::contracts::ProbeCount::try_from(count)?;
        if let Some(feed) = &self.inner.public_market_feed {
            let (_, observations) = feed
                .read_or_bootstrap_observations(market, interval, count)
                .await?;
            feed.ensure_ready(market, interval)?;
            return Ok(observations);
        }
        let (_, observations) = crate::ingest::poll_paper_observations(
            &self.inner.upbit,
            market,
            interval,
            count,
            &self.inner.database,
        )
        .await?;
        Ok(observations)
    }

    async fn load_cross_interval_bars(
        &self,
        plan: Vec<(crate::contracts::MarketId, CandleInterval, u32)>,
    ) -> Result<
        BTreeMap<(crate::contracts::MarketId, CandleInterval), Vec<CandleObservation>>,
        LabError,
    > {
        let mut batches = BTreeMap::new();
        for (source_market, interval, count) in plan {
            let batch = self
                .poll_observations(&source_market, interval, count)
                .await?;
            batches.insert((source_market, interval), batch);
        }
        Ok(batches)
    }
}

/// Bars each policy source must read now. `DATA_GAP` when one needs more
/// than a bounded feed page: no later pass can close that.
fn cross_source_fetch_plan(
    checkpoint: &AutomationCheckpoint,
    now: UtcTimestamp,
) -> Result<Vec<(crate::contracts::MarketId, CandleInterval, u32)>, LabError> {
    let requirements = checkpoint.evaluator.cross_source_requirements();
    let cursors = checkpoint.evaluator.cross_last_close();
    let indicators = checkpoint.evaluator.cross_source_indicators();
    let mut plan = Vec::new();
    for (source_market, interval, warmup) in requirements {
        let mut oldest = None;
        let mut missing_cursor = false;
        for (id, candidate_market, candidate_interval, _) in &indicators {
            if *candidate_market != source_market || *candidate_interval != interval {
                continue;
            }
            match cursors.get(id) {
                Some(close) => {
                    oldest = Some(oldest.map_or(*close, |prior: UtcTimestamp| prior.min(*close)));
                }
                None => missing_cursor = true,
            }
        }
        let count = if missing_cursor || oldest.is_none() {
            warmup.max(1)
        } else {
            let age = now.0.signed_duration_since(oldest.unwrap_or(now).0);
            if age < chrono::Duration::zero() {
                return Err(LabError::DataCorrupt(
                    "policy source cursor is later than the runtime clock".into(),
                ));
            }
            let seconds = interval.duration().num_seconds();
            let elapsed = age.num_seconds().div_euclid(seconds);
            if elapsed <= 0 {
                continue;
            }
            usize::try_from(elapsed).map_err(|_| {
                LabError::DataGap("policy source catch-up exceeds platform bounds".into())
            })?
        };
        let count = u32::try_from(count).map_err(|_| {
            LabError::InsufficientWarmup("policy source warmup exceeds supported history".into())
        })?;
        if count > AUTOMATION_MAX_CANDLES {
            return Err(LabError::DataGap(format!(
                "policy source {} {interval:?} needs {count} bars; bounded feed history is {AUTOMATION_MAX_CANDLES}",
                source_market.code()
            )));
        }
        plan.push((source_market, interval, count));
    }
    Ok(plan)
}

fn private_account_event_generation(event: &PrivateAccountEvent) -> u64 {
    match event {
        PrivateAccountEvent::Baseline { baseline, .. } => baseline.generation,
        PrivateAccountEvent::OrderObserved(observation) => observation.generation,
        PrivateAccountEvent::AssetObserved(observation) => observation.generation,
        PrivateAccountEvent::BootstrapComplete { generation, .. } => *generation,
    }
}

fn ensure_private_stream_generation(
    client: &backcraft_upbit::upbit::client::UpbitPrivateClient,
    generation: u64,
) -> Result<(), LabError> {
    if client.private_readiness_fence().generation() == generation {
        Ok(())
    } else {
        Err(LabError::BlockedEvidence(
            "PRIVATE_STREAM_GENERATION_STALE".into(),
        ))
    }
}

fn private_baseline_observation(
    account_identity: &str,
    baseline: &PrivateAccountBaseline,
    history_scope: PrivateOrderHistoryScope,
) -> Result<PrivateStreamObservation, LabError> {
    let payload = serde_json::json!({
        "history_scope": match history_scope {
            PrivateOrderHistoryScope::OpenOrdersOnly => "OPEN_ORDERS_ONLY",
        },
        "open_orders_complete": baseline.open_orders_complete,
        "closed_order_history_complete": baseline.closed_order_history_complete,
        "gap_reconciliation_required": baseline.gap_reconciliation_required,
        "balances": baseline.balances.iter().map(account_balance_payload).collect::<Vec<_>>(),
        "open_orders": baseline.open_orders.iter().map(upbit_order_payload).collect::<Vec<_>>(),
    });
    let digest = ContentHash::of_value(&payload)?;
    let observed = baseline.observed_at_utc.0;
    let observed_nanos = observed.timestamp_subsec_nanos();
    Ok(PrivateStreamObservation {
        account_identity: account_identity.to_owned(),
        generation: baseline.generation,
        kind: PrivateStreamObservationKind::Baseline,
        event_key: format!(
            "baseline:{}:{}:{observed_nanos}:{}",
            baseline.generation,
            observed.timestamp(),
            digest.as_str()
        ),
        provider_at_utc: None,
        received_at_utc: baseline.observed_at_utc,
        transport: None,
        payload,
    })
}

fn private_order_stream_observation(
    account_identity: &str,
    value: &PrivateOrderObservation,
) -> Result<PrivateStreamObservation, LabError> {
    let event_key = match &value.identity {
        PrivateOrderEventIdentity::Trade { trade_uuid } => format!("trade:{trade_uuid}"),
        PrivateOrderEventIdentity::OrderState {
            order_uuid,
            state,
            provider_timestamp_ms,
            event_payload_hash,
        } => format!(
            "order:{order_uuid}:{}:{provider_timestamp_ms}:{event_payload_hash}",
            private_order_state_name(*state)
        ),
    };
    let payload = serde_json::json!({
        "identity": serde_json::to_value(&value.identity)?,
        "order_uuid": value.order_uuid,
        "client_identifier": value.client_identifier,
        "market": value.market.code(),
        "side": match value.side {
            backcraft_upbit::upbit::realtime::PrivateOrderSide::Bid => "BID",
            backcraft_upbit::upbit::realtime::PrivateOrderSide::Ask => "ASK",
        },
        "order_type": value.order_type,
        "state": private_order_state_name(value.state),
        "price": decimal_value(value.price),
        "average_price": decimal_value(value.average_price),
        "volume": decimal_value(value.volume),
        "remaining_volume": decimal_value(value.remaining_volume),
        "executed_volume": decimal_value(value.executed_volume),
        "trades_count": value.trades_count,
        "reserved_fee": decimal_value(value.reserved_fee),
        "remaining_fee": decimal_value(value.remaining_fee),
        "paid_fee": decimal_value(value.paid_fee),
        "locked": decimal_value(value.locked),
        "executed_funds": decimal_value(value.executed_funds),
        "trade_fee": decimal_value(value.trade_fee),
        "is_maker": value.is_maker,
        "smp_type": value.smp_type,
        "prevented_volume": decimal_value(value.prevented_volume),
        "prevented_locked": decimal_value(value.prevented_locked),
        "provider_order_at_utc": value.provider_order_at_utc,
        "provider_trade_at_utc": value.provider_trade_at_utc,
    });
    Ok(PrivateStreamObservation {
        account_identity: account_identity.to_owned(),
        generation: value.generation,
        kind: PrivateStreamObservationKind::OrderObserved,
        event_key,
        provider_at_utc: Some(value.provider_at_utc),
        received_at_utc: value.received_at_utc,
        transport: Some(RawWebSocketTransport {
            connection_epoch: value.generation,
            message_sequence: value.stream_sequence,
            provider_at: Some(value.provider_at_utc),
            received_at: value.received_at_utc,
        }),
        payload,
    })
}

fn private_asset_stream_observation(
    account_identity: &str,
    value: &PrivateAssetObservation,
) -> PrivateStreamObservation {
    let payload = serde_json::json!({
        "asset_uuid": value.asset_uuid,
        "assets": value.assets.iter().map(|asset| serde_json::json!({
            "currency": asset.currency,
            "balance": asset.balance.to_string(),
            "locked": asset.locked.to_string(),
        })).collect::<Vec<_>>(),
        "provider_asset_at_utc": value.provider_asset_at_utc,
    });
    PrivateStreamObservation {
        account_identity: account_identity.to_owned(),
        generation: value.generation,
        kind: PrivateStreamObservationKind::AssetObserved,
        event_key: format!("asset:{}:{}", value.asset_uuid, value.event_payload_hash),
        provider_at_utc: Some(value.provider_at_utc),
        received_at_utc: value.received_at_utc,
        transport: Some(RawWebSocketTransport {
            connection_epoch: value.generation,
            message_sequence: value.stream_sequence,
            provider_at: Some(value.provider_at_utc),
            received_at: value.received_at_utc,
        }),
        payload,
    }
}

fn account_balance_payload(value: &backcraft_upbit::upbit::client::UpbitAccountBalance) -> Value {
    serde_json::json!({
        "currency": value.currency,
        "balance": value.balance.to_string(),
        "locked": value.locked.to_string(),
        "avg_buy_price": value.avg_buy_price.to_string(),
        "avg_buy_price_modified": value.avg_buy_price_modified,
        "unit_currency": value.unit_currency,
    })
}

fn upbit_order_payload(value: &UpbitOrderDetail) -> Value {
    serde_json::json!({
        "uuid": value.uuid,
        "identifier": value.identifier,
        "side": value.side,
        "ord_type": value.ord_type,
        "price": decimal_value(value.price),
        "state": value.state,
        "market": value.market,
        "created_at": value.created_at,
        "volume": decimal_value(value.volume),
        "remaining_volume": decimal_value(value.remaining_volume),
        "reserved_fee": decimal_value(value.reserved_fee),
        "remaining_fee": decimal_value(value.remaining_fee),
        "paid_fee": decimal_value(value.paid_fee),
        "locked": decimal_value(value.locked),
        "executed_volume": decimal_value(value.executed_volume),
        "trades_count": value.trades_count,
        "trades": value.trades,
    })
}

fn decimal_value(value: Option<Decimal>) -> Value {
    value.map_or(Value::Null, |decimal| Value::String(decimal.to_string()))
}

const fn private_order_state_name(
    state: backcraft_upbit::upbit::realtime::PrivateOrderState,
) -> &'static str {
    match state {
        backcraft_upbit::upbit::realtime::PrivateOrderState::Wait => "wait",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Watch => "watch",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Trade => "trade",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Done => "done",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Cancel => "cancel",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Prevented => "prevented",
    }
}

fn evaluation_to_value(evaluation: &StrategyEvaluation, actual_weight: Option<Weight>) -> Value {
    let mut value = serde_json::json!({
        "decision_time_utc": evaluation.decision_time,
        "state_before": evaluation.state_before,
        "state_after": evaluation.state_after,
        "raw_target_weight": evaluation.raw_target_weight,
        "constrained_target_weight": evaluation.constrained_target_weight,
        "reasons": evaluation.reasons,
        "indicators": evaluation.indicators,
        "evidence_effect": evaluation.evidence_effect,
        "policy_ref": evaluation.policy_ref,
        "policy_trace": evaluation.policy_trace,
        "base_state_before": evaluation.base_state_before,
        "base_state_after": evaluation.base_state_after,
    });
    if let Some(weight) = actual_weight {
        value["actual_weight_at_decision"] = serde_json::json!(weight);
    }
    if let Some(trace) = &evaluation.decision_trace {
        value["decision_trace"] = serde_json::json!(trace);
    }
    value
}

fn apply_protection_breach(
    evaluation: &mut StrategyEvaluation,
    checkpoint: &mut AutomationCheckpoint,
) -> Result<(), LabError> {
    evaluation.constrained_target_weight = Weight::new(Decimal::ZERO)?;
    evaluation.state_after = crate::contracts::PositionState::Cash;
    checkpoint.episode_opened_at = None;
    checkpoint.held_decision_bars = 0;
    Ok(())
}

fn record_protection_breach_in_evaluation_json(
    evaluation_json: &mut Value,
    protection: &crate::contracts::PositionProtectionState,
    candle: &crate::contracts::CandleRecord,
) {
    if let Some(reasons) = evaluation_json
        .get_mut("reasons")
        .and_then(Value::as_array_mut)
    {
        let code = Value::String("HARD_STOP_LOSS_BREACHED".into());
        if !reasons.contains(&code) {
            reasons.push(code);
        }
    } else {
        evaluation_json["reasons"] = serde_json::json!(["HARD_STOP_LOSS_BREACHED"]);
    }
    evaluation_json["hard_stop_loss_breached"] = serde_json::json!({
        "reason": "HARD_STOP_LOSS_BREACHED",
        "strategy_reference_price": protection.strategy_reference_price,
        "stop_loss_trigger_price": protection.stop_loss_trigger_price,
        "candle_low": candle.low,
        "candle_close": candle.close,
    });
}

fn restore_checkpoint(record: &AutomationRuntimeRecord) -> Result<AutomationCheckpoint, LabError> {
    if record.checkpoint_json.trim().is_empty() || record.checkpoint_json.trim() == "{}" {
        return AutomationCheckpoint::compile(
            &record.frozen_policy,
            record.view.market.clone(),
            record.view.decision_interval,
        );
    }
    serde_json::from_str(&record.checkpoint_json).map_err(|error| {
        LabError::DataCorrupt(format!(
            "automation evaluator checkpoint is invalid: {error}"
        ))
    })
}

fn verify_checkpoint_cursor(
    checkpoint: &AutomationCheckpoint,
    view: &crate::contracts::AutomationSessionView,
) -> Result<(), LabError> {
    match (
        view.last_finalized_candle_at,
        checkpoint.last_observation.as_ref(),
    ) {
        (None, None) => {
            if checkpoint.evaluator.completed_bars_seen() != 0 {
                return Err(LabError::DataCorrupt(
                    "automation evaluator advanced without a durable candle cursor".into(),
                ));
            }
        }
        (Some(close), Some(observation)) if observation.candle.close_time_utc == close => {}
        (Some(_), _) | (None, Some(_)) => {
            return Err(LabError::DataCorrupt(
                "automation evaluator checkpoint differs from the durable candle cursor".into(),
            ));
        }
    }
    Ok(())
}

/// Bars one decision pass requests from the bounded public feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecisionFetch {
    count: u32,
    /// More slots fell due since the cursor than one page holds, so `count`
    /// was clamped to [`AUTOMATION_MAX_CANDLES`].
    backlog_exceeds_page: bool,
}

fn decision_fetch_count(
    record: &AutomationRuntimeRecord,
    checkpoint: &AutomationCheckpoint,
    now: UtcTimestamp,
) -> Result<DecisionFetch, LabError> {
    if let Some(last) = record.view.last_finalized_candle_at {
        return catch_up_fetch(last, record.view.decision_interval, now);
    }
    let required = checkpoint.evaluator.decision_warmup_bars();
    if required > usize::try_from(AUTOMATION_MAX_CANDLES).unwrap_or(usize::MAX) {
        return Err(LabError::InsufficientWarmup(
            "frozen policy warmup exceeds the bounded public feed window".into(),
        ));
    }
    let requested = required.saturating_add(1).max(1);
    let count =
        u32::try_from(requested.min(usize::try_from(AUTOMATION_MAX_CANDLES).unwrap_or(usize::MAX)))
            .map_err(|_| {
                LabError::InsufficientWarmup("automation warmup count is unsupported".into())
            })?;
    Ok(DecisionFetch {
        count,
        backlog_exceeds_page: false,
    })
}

/// Bars due after the durable cursor `last`, clamped to one page.
fn catch_up_fetch(
    last: UtcTimestamp,
    interval: CandleInterval,
    now: UtcTimestamp,
) -> Result<DecisionFetch, LabError> {
    let period = interval.duration().num_seconds();
    if period <= 0 {
        return Err(LabError::InvalidConfig(
            "automation decision interval has no positive duration".into(),
        ));
    }
    let age = now.0.signed_duration_since(last.0);
    if age < chrono::Duration::zero() {
        return Err(LabError::DataCorrupt(
            "automation candle cursor is in the future".into(),
        ));
    }
    let due = age.num_seconds().div_euclid(period).max(0);
    // Elapsed slots can exceed the bounded page when the provider confirmed
    // a long absence (exchange maintenance). The newest bounded page is
    // read; a first candidate it cannot connect to the cursor through
    // verified absence evidence still fails closed.
    let count = u32::try_from(due.min(i64::from(AUTOMATION_MAX_CANDLES)))
        .map_err(|_| LabError::DataGap("automation catch-up count is out of range".into()))?;
    Ok(DecisionFetch {
        count,
        backlog_exceeds_page: due > i64::from(AUTOMATION_MAX_CANDLES),
    })
}

/// Whether an unexplained gap before this page's first candidate is the
/// clamped backlog: more slots were due than one page holds, and the full
/// page holds only candles after the cursor. A short backlog never is.
fn backlog_page_misses_cursor(
    cursor: Option<UtcTimestamp>,
    fetch: DecisionFetch,
    observations: &[CandleObservation],
) -> bool {
    fetch.backlog_exceeds_page
        && cursor.is_some_and(|cursor| {
            u32::try_from(observations.len()).is_ok_and(|len| len >= fetch.count)
                && observations
                    .iter()
                    .all(|observation| observation.candle.close_time_utc > cursor)
        })
}

fn feed_causal_sources(
    checkpoint: &mut AutomationCheckpoint,
    sources: &BTreeMap<(crate::contracts::MarketId, CandleInterval), Vec<CandleObservation>>,
    decision_close: UtcTimestamp,
) -> Result<(), LabError> {
    let indicators = checkpoint.evaluator.cross_source_indicators();
    let prior_closes = checkpoint.evaluator.cross_last_close();
    for (indicator_id, source_market, interval, _) in indicators {
        let bars = sources
            .get(&(source_market, interval))
            .map_or(&[][..], Vec::as_slice);
        let mut last_fed = prior_closes.get(&indicator_id).copied();
        for bar in bars {
            if !bar.candle.completed || bar.candle.close_time_utc > decision_close {
                continue;
            }
            if last_fed.is_some_and(|previous| bar.candle.close_time_utc <= previous) {
                continue;
            }
            if last_fed.is_some_and(|previous| bar.candle.open_time_utc != previous) {
                return Err(LabError::DataGap(format!(
                    "policy source {indicator_id} has a gap before {}",
                    bar.candle.close_time_utc
                )));
            }
            checkpoint.evaluator.observe_source(&indicator_id, bar)?;
            last_fed = Some(bar.candle.close_time_utc);
        }
        if let Some(last) = last_fed {
            let expected =
                backcraft_engine::scheduling::latest_completed_boundary(decision_close, interval)?;
            if last > expected {
                return Err(LabError::DataCorrupt(format!(
                    "policy source {indicator_id} is ahead of the decision's completed boundary"
                )));
            }
            if last < expected {
                return Err(LabError::BlockedEvidence(format!(
                    "AWAITING_POLICY_SOURCE_BOUNDARY: {indicator_id} {interval:?} requires {expected}; last observed {last}"
                )));
            }
        }
    }
    Ok(())
}

fn cash_position() -> Result<backcraft_engine::strategy::PositionView, LabError> {
    backcraft_engine::strategy::PositionView::cash()
}

fn validate_account_position_freshness(
    position: &AutomationAccountPosition,
    now: UtcTimestamp,
    max_age_seconds: u32,
) -> Result<(), LabError> {
    let age = age_seconds(now, position.account_observed_at)?;
    if age > i64::from(max_age_seconds) {
        return Err(LabError::BlockedEvidence(
            "ACCOUNT_BALANCE_STALE: current-position sizing requires a fresh scoped snapshot"
                .into(),
        ));
    }
    Ok(())
}

fn advance_position_checkpoint(
    checkpoint: &mut AutomationCheckpoint,
    position: &AutomationAccountPosition,
    decision_time: UtcTimestamp,
    interval: CandleInterval,
) -> Result<backcraft_engine::strategy::PositionView, LabError> {
    if position.actual_qty.get() == Decimal::ZERO {
        checkpoint.episode_opened_at = None;
        checkpoint.held_decision_bars = 0;
        return Ok(backcraft_engine::strategy::PositionView {
            actual_qty: position.actual_qty,
            actual_weight: position.actual_weight,
            episode_opened_at: None,
            held_decision_bars: None,
            execution: position.execution,
            accounting: position.accounting,
            market: None,
        });
    }
    let opened = position.episode_opened_at.ok_or_else(|| {
        LabError::Conflict("filled account position has no durable fill episode".into())
    })?;
    if opened > decision_time {
        return Err(LabError::Conflict(
            "current account position opened after the causal decision candle".into(),
        ));
    }
    let held = if checkpoint.episode_opened_at == Some(opened) {
        checkpoint
            .held_decision_bars
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("held decision bar count overflow".into()))?
    } else {
        let elapsed = decision_time
            .0
            .signed_duration_since(opened.0)
            .num_seconds();
        let seconds = interval.duration().num_seconds();
        let bars = if elapsed == 0 {
            0
        } else {
            elapsed
                .checked_sub(1)
                .and_then(|elapsed| elapsed.checked_div(seconds))
                .and_then(|bars| bars.checked_add(1))
                .ok_or_else(|| LabError::ResourceLimit("held decision bar count overflow".into()))?
        };
        u64::try_from(bars)
            .map_err(|_| LabError::ResourceLimit("held decision bars exceed u64".into()))?
    };
    checkpoint.episode_opened_at = Some(opened);
    checkpoint.held_decision_bars = held;
    Ok(backcraft_engine::strategy::PositionView {
        actual_qty: position.actual_qty,
        actual_weight: position.actual_weight,
        episode_opened_at: Some(opened),
        held_decision_bars: Some(held),
        execution: position.execution,
        accounting: position.accounting,
        market: None,
    })
}

fn action_for_target(target: Weight, actual: Weight) -> &'static str {
    match target.get().cmp(&actual.get()) {
        std::cmp::Ordering::Greater => "BUY",
        std::cmp::Ordering::Less => "SELL",
        std::cmp::Ordering::Equal => "HOLD",
    }
}

fn plan_order(
    target_weight: Weight,
    position: &AutomationAccountPosition,
    mark: PriceKrw,
) -> Result<Option<PlannedOrder>, LabError> {
    if mark.get() <= Decimal::ZERO {
        return Err(LabError::DataCorrupt(
            "automation decision mark must be positive".into(),
        ));
    }
    let target_value = position
        .equity_krw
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

/// Fit a market buy so notional plus the upfront fee stays within unreserved
/// KRW, the exact amount admission funds from. This is the backtest engine's
/// cash cap (`engine/execution.rs` `plan_market_request`: quantity at most
/// `cash / (price * (1 + fee))`); a full-weight target on a cash-only account
/// therefore spends `cash / (1 + fee)`. The budget is only ever lowered, to
/// whole KRW; venue minimum, notional, exposure and loss limits still apply
/// unchanged at admission.
fn fit_buy_to_unreserved_cash(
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

fn first_close_after(
    started_at: UtcTimestamp,
    interval: CandleInterval,
) -> Result<UtcTimestamp, LabError> {
    let seconds = interval.duration().num_seconds();
    if seconds <= 0 {
        return Err(LabError::InvalidConfig(
            "automation interval duration must be positive".into(),
        ));
    }
    let timestamp = started_at.0.timestamp();
    let boundary = timestamp
        .div_euclid(seconds)
        .checked_add(1)
        .and_then(|bucket| bucket.checked_mul(seconds))
        .ok_or_else(|| LabError::ResourceLimit("automation start boundary overflow".into()))?;
    let datetime = chrono::DateTime::from_timestamp(boundary, 0)
        .ok_or_else(|| LabError::InvalidConfig("automation boundary is out of range".into()))?;
    Ok(UtcTimestamp(datetime.with_timezone(&chrono::Utc)))
}

fn age_seconds(now: UtcTimestamp, at: UtcTimestamp) -> Result<i64, LabError> {
    let age = now.0.signed_duration_since(at.0);
    if age < chrono::Duration::zero() {
        return Err(LabError::DataCorrupt(
            "automation source timestamp is in the future".into(),
        ));
    }
    Ok(age.num_seconds())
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

fn automation_request_id(write: &AutomationSessionWrite) -> &RequestId {
    match write {
        AutomationSessionWrite::Start { request_id, .. }
        | AutomationSessionWrite::Pause { request_id, .. }
        | AutomationSessionWrite::Resume { request_id, .. }
        | AutomationSessionWrite::Stop { request_id, .. }
        | AutomationSessionWrite::CancelOrder { request_id, .. }
        | AutomationSessionWrite::RecordBaseline { request_id, .. }
        | AutomationSessionWrite::AcknowledgeAccountFlow { request_id, .. }
        | AutomationSessionWrite::SetWindow { request_id, .. } => request_id,
    }
}

fn request_id_ref(write: &AutomationSessionWrite) -> &RequestId {
    automation_request_id(write)
}

/// Replay a request from its durable readback. Only an account-flow
/// acknowledgement answers with a classified refusal, so only its stored
/// rejection is read back with a reason code; any other command's rejection
/// replays as the plain conflict the store's own replay returns, whatever its
/// text looks like.
fn response_from_readback(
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

fn replayed_automation_response(
    mut response: AutomationSessionCommandResponse,
) -> AutomationSessionCommandResponse {
    response.receipt.outcome = AutomationCommandOutcome::Replayed;
    response
}

/// Which client an account read goes through. In production both reach the
/// same LIVE account; the private client also serves the stream's myAsset
/// signal.
#[derive(Clone, Copy)]
enum AccountReadSource {
    Venue,
    PrivateClient { generation: u64 },
}

fn to_upbit_balances(
    balances: Vec<crate::contracts::venue::VenueAccountBalance>,
) -> Vec<backcraft_upbit::upbit::client::UpbitAccountBalance> {
    balances.into_iter().map(Into::into).collect()
}

fn client_error(error: impl Into<VenueClientError>) -> LabError {
    match error.into() {
        VenueClientError::LiveTradingDisabled => {
            LabError::BlockedEvidence("LIVE_TRADING_DISABLED".into())
        }
        VenueClientError::LiveOrderControlDenied => {
            LabError::BlockedEvidence("LIVE_ORDER_SENDING_DISABLED".into())
        }
        VenueClientError::PrivateAccountNotReady => {
            LabError::BlockedEvidence("PRIVATE_ACCOUNT_RECOVERY_REQUIRED".into())
        }
        VenueClientError::PrivateBaselineLimit { limit } => LabError::ResourceLimit(format!(
            "private REST baseline exceeds the {limit} order limit"
        )),
        VenueClientError::PrivateBaselineByteLimit { observed, limit } => LabError::ResourceLimit(
            format!("private REST baseline size {observed} exceeds {limit} bytes"),
        ),
        VenueClientError::RateLimited {
            retry_after_seconds,
        } => LabError::RateLimited(format!(
            "UPBIT_RATE_LIMITED_RETRY_AFTER_SECONDS:{retry_after_seconds}"
        )),
        VenueClientError::ProviderBlocked => LabError::TemporarilyBlocked(
            "UPBIT_PROVIDER_BLOCKED_WITHOUT_VERIFIED_RETRY_TIME".into(),
        ),
        VenueClientError::Network(message) => LabError::NetworkUnavailable(message),
        VenueClientError::Api { status, body } => LabError::NetworkUnavailable(format!(
            "Upbit API HTTP {status}; body length {}",
            body.len()
        )),
        VenueClientError::Auth(error) => {
            LabError::NetworkUnavailable(format!("private adapter auth: {error}"))
        }
        VenueClientError::Json(error) => LabError::DataCorrupt(format!("venue JSON: {error}")),
        VenueClientError::InvalidParams(message) => LabError::InvalidConfig(message),
        VenueClientError::ResponseTooLarge { observed, limit } => {
            LabError::ResourceLimit(format!("venue response size {observed} exceeds {limit}"))
        }
    }
}

fn bounded_reason(reason: &str) -> String {
    if reason.len() <= 2_048 {
        reason.to_owned()
    } else {
        reason.chars().take(1_900).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OrderbookLiquidityTelemetry {
    source: crate::contracts::MicrostructureDataSource,
    spread_bps: QuoteAmount,
    estimate: crate::contracts::OrderbookLiquidityEstimate,
}

impl OrderbookLiquidityTelemetry {
    fn as_json(&self) -> Value {
        serde_json::json!({
            "source": self.source,
            "spread_bps": self.spread_bps,
            "estimated_vwap_krw": self.estimate.estimated_vwap_krw,
            "estimated_slippage_vs_top_bps": self.estimate.estimated_slippage_vs_top_bps,
            "levels_consumed": self.estimate.levels_consumed,
        })
    }
}

fn orderbook_execution_target_for_plan(
    plan: &PlannedOrder,
) -> Result<crate::contracts::OrderbookExecutionTarget, LabError> {
    match (plan.side, &plan.order) {
        (AutomationSide::Bid, AutomationOrderKind::MarketBuy { budget }) => {
            Ok(crate::contracts::OrderbookExecutionTarget::BuyQuoteBudget {
                budget_krw: *budget,
            })
        }
        (AutomationSide::Bid, AutomationOrderKind::Limit { volume, .. }) => {
            Ok(crate::contracts::OrderbookExecutionTarget::BuyBaseVolume { volume: *volume })
        }
        (
            AutomationSide::Ask,
            AutomationOrderKind::MarketSell { volume } | AutomationOrderKind::Limit { volume, .. },
        ) => Ok(crate::contracts::OrderbookExecutionTarget::SellBaseVolume { volume: *volume }),
        (AutomationSide::Bid, AutomationOrderKind::MarketSell { .. })
        | (AutomationSide::Ask, AutomationOrderKind::MarketBuy { .. }) => Err(LabError::Conflict(
            "order plan side and order kind disagree".into(),
        )),
    }
}

const fn orderbook_violation_prefix(
    code: crate::contracts::OrderbookGuardViolationCode,
) -> &'static str {
    use crate::contracts::OrderbookGuardViolationCode;
    match code {
        OrderbookGuardViolationCode::OrderbookUnavailable => "ORDERBOOK_UNAVAILABLE",
        OrderbookGuardViolationCode::OrderbookStale => "ORDERBOOK_STALE",
        OrderbookGuardViolationCode::OrderbookInvalidOrCrossed => "ORDERBOOK_INVALID_OR_CROSSED",
        OrderbookGuardViolationCode::InsufficientOrderbookDepth => "INSUFFICIENT_ORDERBOOK_DEPTH",
        OrderbookGuardViolationCode::OrderbookSpreadExceeded => "ORDERBOOK_SPREAD_EXCEEDED",
        OrderbookGuardViolationCode::OrderbookSlippageExceeded => "ORDERBOOK_SLIPPAGE_EXCEEDED",
    }
}

fn evaluate_live_buy_orderbook_guard(
    market: &crate::contracts::MarketId,
    resolved: Option<&(
        crate::contracts::OrderbookSnapshot,
        crate::contracts::MicrostructureDataSource,
    )>,
    target: crate::contracts::OrderbookExecutionTarget,
    guard: &crate::contracts::OrderbookLiquidityGuard,
    evaluated_at: UtcTimestamp,
) -> Result<OrderbookLiquidityTelemetry, String> {
    if let Some((book, _)) = resolved
        && book.market != *market
    {
        return Err(format!(
            "ORDERBOOK_INVALID_OR_CROSSED: orderbook market {} does not match session market {}",
            book.market, market
        ));
    }
    match crate::contracts::evaluate_orderbook_liquidity_guard(
        resolved.map(|(book, _)| book),
        target,
        guard,
        evaluated_at,
    ) {
        Ok(estimate) => {
            let Some((book, source)) = resolved else {
                return Err("ORDERBOOK_UNAVAILABLE: orderbook snapshot is unavailable".into());
            };
            Ok(OrderbookLiquidityTelemetry {
                source: *source,
                spread_bps: book.spread_bps,
                estimate,
            })
        }
        Err(failure) => Err(format!(
            "{}: {}",
            orderbook_violation_prefix(failure.code),
            failure.detail
        )),
    }
}

fn compute_non_blocking_orderbook_telemetry(
    market: &crate::contracts::MarketId,
    resolved: Option<&(
        crate::contracts::OrderbookSnapshot,
        crate::contracts::MicrostructureDataSource,
    )>,
    target: crate::contracts::OrderbookExecutionTarget,
) -> Option<OrderbookLiquidityTelemetry> {
    let (book, source) = resolved?;
    if book.market != *market || book.validate().is_err() {
        return None;
    }
    let estimate = crate::contracts::estimate_orderbook_execution(book, target).ok()?;
    Some(OrderbookLiquidityTelemetry {
        source: *source,
        spread_bps: book.spread_bps,
        estimate,
    })
}

impl JobService {
    async fn enforce_live_market_entry_guard(
        &self,
        record: &AutomationRuntimeRecord,
        intent_id: &AutomationIntentId,
        plan: &PlannedOrder,
    ) -> Result<bool, LabError> {
        // Never block protective or risk-reducing ASK exits on market warnings.
        if plan.side != AutomationSide::Bid || !record.view.risk.block_warning_market_entries {
            return Ok(true);
        }
        let reason = match self.resolve_market_catalog_entry(&record.view.market).await {
            Ok(Some(entry)) if !entry.investment_warning => return Ok(true),
            Ok(Some(_)) => format!(
                "MARKET_INVESTMENT_WARNING_ACTIVE: market {} is flagged as investment warning",
                record.view.market
            ),
            Ok(None) => format!(
                "MARKET_NOT_LISTED_IN_KRW_CATALOG: market {} not found in KRW catalog",
                record.view.market
            ),
            Err(err) => format!("MARKET_CATALOG_UNVERIFIED: {err}"),
        };
        self.reject_intent(intent_id, &bounded_reason(&reason), UtcTimestamp::now())
            .await?;
        Ok(false)
    }

    async fn enforce_live_orderbook_liquidity_guard(
        &self,
        record: &AutomationRuntimeRecord,
        intent_id: &AutomationIntentId,
        plan: &PlannedOrder,
    ) -> Result<bool, LabError> {
        match self.check_live_orderbook_liquidity(record, plan).await {
            Ok(Some(telemetry)) => {
                let orderbook_liquidity = telemetry.as_json();
                tracing::info!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_live_orderbook_liquidity",
                    session_id = %record.view.session_id,
                    intent_id = %intent_id,
                    market = %record.view.market,
                    side = ?plan.side,
                    %orderbook_liquidity,
                    "observed orderbook liquidity for LIVE automation admission"
                );
                Ok(true)
            }
            Ok(None) => Ok(true),
            Err(reason) => {
                self.reject_intent(intent_id, &bounded_reason(&reason), UtcTimestamp::now())
                    .await?;
                Ok(false)
            }
        }
    }

    async fn check_live_orderbook_liquidity(
        &self,
        record: &AutomationRuntimeRecord,
        plan: &PlannedOrder,
    ) -> Result<Option<OrderbookLiquidityTelemetry>, String> {
        let target = orderbook_execution_target_for_plan(plan).map_err(|err| err.to_string())?;
        let guard = record.view.risk.orderbook_liquidity_guard();
        if plan.side == AutomationSide::Bid && guard.is_active() {
            let resolved = self
                .resolve_orderbook_snapshot(
                    &record.view.market,
                    crate::contracts::MicrostructureSourcePreference::RealtimeOrRest,
                    guard.effective_max_orderbook_age_seconds(),
                )
                .await
                .map_err(|err| format!("ORDERBOOK_UNAVAILABLE: {err}"))?;
            let telemetry = evaluate_live_buy_orderbook_guard(
                &record.view.market,
                resolved.as_ref(),
                target,
                &guard,
                UtcTimestamp::now(),
            )?;
            return Ok(Some(telemetry));
        }

        // Protective/risk-reducing exits (Ask) and unguarded entries never block on
        // spread/slippage limits, mutate WS watch subscriptions, or perform REST fetches;
        // record cached WS telemetry non-blockingly when available.
        let cached = self.peek_realtime_orderbook(&record.view.market);
        Ok(compute_non_blocking_orderbook_telemetry(
            &record.view.market,
            cached.as_ref(),
            target,
        ))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod gap_tests;
#[cfg(test)]
mod orderbook_guard_tests;
#[cfg(test)]
mod position_journey_tests;

#[cfg(test)]
mod breach_tests {
    use super::{
        AutomationAccountPosition, AutomationCheckpoint, StrategyEvaluation,
        advance_position_checkpoint, apply_protection_breach, evaluation_to_value,
        record_protection_breach_in_evaluation_json,
    };
    use crate::contracts::{
        AssetQuantity, AutomationDecisionRecord, AutomationIntentId, AutomationReviewAction,
        AutomationSessionId, CandleInterval, CandleObservation, CandleRecord, ContentHash,
        IndicatorSnapshot, LabError, MarketId, ObservationId, PolicyDefinition, PolicyId,
        PolicyProgram, PolicyRevisionId, PolicyRevisionRef, PositionState, PriceKrw, QuoteAmount,
        ReasonCode, RecordedDecisionAction, StrategySpec, UtcTimestamp, Weight, observation_digest,
    };
    use rust_decimal::Decimal;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one unit test verifies breach JSON recording, explanation projection, and next-bar checkpoint recovery"
    )]
    fn protection_breach_records_reason_compatible_with_explanation_and_resets_checkpoint()
    -> Result<(), LabError> {
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let definition = PolicyDefinition {
            schema_version: "1.0".into(),
            name: "breach-test".into(),
            description: "SYNTHETIC_TEST_ONLY".into(),
            program: PolicyProgram::Builtin {
                strategy: StrategySpec::BuyAndHold,
            },
        };
        let policy_ref = PolicyRevisionRef {
            policy_id: PolicyId::new("breach-policy")?,
            revision_id: PolicyRevisionId::new("breach-rev")?,
            definition_digest: ContentHash::of_value(&definition)?,
        };
        let frozen = crate::contracts::FrozenPolicyRevision {
            reference: policy_ref.clone(),
            revision_number: 1,
            parent_revision_id: None,
            family: crate::contracts::StrategyKind::BuyAndHold,
            origin: crate::contracts::PolicyOrigin::User,
            definition,
        };
        let mut checkpoint =
            AutomationCheckpoint::compile(&frozen, market.clone(), CandleInterval::M1)?;
        let opened_at = UtcTimestamp::parse_rfc3339("2026-01-01T00:00:30Z")?;
        let bar1_open = UtcTimestamp::parse_rfc3339("2026-01-01T00:00:00Z")?;
        let bar1_close = UtcTimestamp::parse_rfc3339("2026-01-01T00:01:00Z")?;
        let bar2_close = UtcTimestamp::parse_rfc3339("2026-01-01T00:02:00Z")?;

        let entry_price = PriceKrw::new(Decimal::from(100_000))?;
        let protection = backcraft_engine::automation::protection::compute_position_protection(
            AssetQuantity::new(Decimal::ONE)?,
            Some(entry_price),
            Some(entry_price),
            Some(300),
            None,
        );
        let position = AutomationAccountPosition {
            actual_qty: AssetQuantity::new(Decimal::ONE)?,
            actual_weight: Weight::new(Decimal::ONE)?,
            equity_krw: QuoteAmount::new(Decimal::from(100_000))?,
            unreserved_krw: QuoteAmount::new(Decimal::ZERO)?,
            episode_opened_at: Some(opened_at),
            account_observed_at: bar1_close,
            execution: None,
            accounting: None,
            protection: Some(protection),
        };
        let _pos_view = advance_position_checkpoint(
            &mut checkpoint,
            &position,
            bar1_close,
            CandleInterval::M1,
        )?;
        assert_eq!(checkpoint.episode_opened_at, Some(opened_at));
        assert_eq!(checkpoint.held_decision_bars, 1);

        let candle = CandleRecord {
            market: market.code(),
            interval: CandleInterval::M1,
            open_time_utc: bar1_open,
            close_time_utc: bar1_close,
            open: entry_price,
            high: entry_price,
            low: PriceKrw::new(Decimal::from(96_000))?,
            close: PriceKrw::new(Decimal::from(98_000))?,
            volume: AssetQuantity::new(Decimal::ONE)?,
            quote_turnover: QuoteAmount::new(Decimal::from(98_000))?,
            completed: true,
        };
        assert!(
            backcraft_engine::automation::protection::evaluate_protection_breached(
                &protection,
                candle.low,
                candle.close,
            )
        );
        let mut evaluation = StrategyEvaluation {
            decision_time: bar1_close,
            state_before: PositionState::Long,
            state_after: PositionState::Long,
            raw_target_weight: Weight::new(Decimal::ONE)?,
            constrained_target_weight: Weight::new(Decimal::ONE)?,
            reasons: vec![ReasonCode::HoldState, ReasonCode::NoAction],
            indicators: IndicatorSnapshot {
                version: "test".into(),
                ema: None,
                bar_sigma: None,
                annual_vol: None,
                rsi: None,
                entry_high: None,
                exit_low: None,
                completed_bars_seen: 1,
                policy_values: Vec::new(),
            },
            evidence_effect: None,
            policy_ref: Some(policy_ref.clone()),
            policy_trace: None,
            decision_trace: None,
            base_state_before: None,
            base_state_after: None,
        };
        apply_protection_breach(&mut evaluation, &mut checkpoint)?;
        assert_eq!(evaluation.constrained_target_weight.get(), Decimal::ZERO);
        assert_eq!(evaluation.state_after, PositionState::Cash);
        assert_eq!(checkpoint.episode_opened_at, None);
        assert_eq!(checkpoint.held_decision_bars, 0);

        let mut evaluation_json = evaluation_to_value(&evaluation, Some(position.actual_weight));
        record_protection_breach_in_evaluation_json(&mut evaluation_json, &protection, &candle);

        let digest = observation_digest(&candle)?;
        let observation = CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        };
        let decision = AutomationDecisionRecord {
            session_id: AutomationSessionId::new("breach-session")?,
            intent_id: AutomationIntentId::new("breach-intent")?,
            observation_id: observation.id.clone(),
            decision_time_utc: bar1_close,
            recorded_at_utc: bar1_close,
            action: AutomationReviewAction::Sell,
            state: "PENDING".into(),
            candle: observation,
            evaluation_digest: ContentHash::of_value(&evaluation_json)?,
            evaluation: evaluation_json,
        };
        let explanation =
            backcraft_reporting::reporting::decision_explanation::automation_recorded_decision(
                &policy_ref,
                &decision,
                &[],
                &[],
                &[],
            )?;
        assert_eq!(explanation.constrained_action, RecordedDecisionAction::Sell);
        assert_eq!(
            explanation.constrained_target_weight,
            Some(Weight::new(Decimal::ZERO)?)
        );
        assert!(
            explanation
                .reasons
                .iter()
                .any(|reason| reason.code == "HARD_STOP_LOSS_BREACHED")
        );

        // Next bar when still holding (e.g., exit unfilled): advance_position_checkpoint recomputes 2 held bars.
        let mut unfilled_cp = checkpoint.clone();
        let next_pos_view = advance_position_checkpoint(
            &mut unfilled_cp,
            &position,
            bar2_close,
            CandleInterval::M1,
        )?;
        assert_eq!(next_pos_view.held_decision_bars, Some(2));
        assert_eq!(unfilled_cp.held_decision_bars, 2);

        // Next bar when filled (flat cash): advance_position_checkpoint stays reset.
        let flat_position = AutomationAccountPosition {
            actual_qty: AssetQuantity::new(Decimal::ZERO)?,
            actual_weight: Weight::new(Decimal::ZERO)?,
            equity_krw: QuoteAmount::new(Decimal::from(98_000))?,
            unreserved_krw: QuoteAmount::new(Decimal::ZERO)?,
            episode_opened_at: None,
            account_observed_at: bar2_close,
            execution: None,
            accounting: None,
            protection: None,
        };
        let flat_view = advance_position_checkpoint(
            &mut checkpoint,
            &flat_position,
            bar2_close,
            CandleInterval::M1,
        )?;
        assert_eq!(flat_view.held_decision_bars, None);
        assert_eq!(checkpoint.episode_opened_at, None);
        assert_eq!(checkpoint.held_decision_bars, 0);
        Ok(())
    }
}
