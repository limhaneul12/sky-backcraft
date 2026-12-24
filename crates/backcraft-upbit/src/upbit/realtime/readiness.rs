//! The private readiness fence: generation gate phases, health and telemetry
//! transitions, and the claims that admit a generation for order effects.

use super::reconnect_policy::retry_view;
use super::{
    PrivateAccountEvent, PrivateReadinessFence, PrivateReadinessShared, PrivateReadinessState,
    PrivateRealtimeError, PrivateRealtimeFailure, PrivateRealtimeHealth, PrivateRealtimeState,
};
use backcraft_contracts::UtcTimestamp;
use backcraft_market::telemetry::FeedTelemetry;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

const GATE_PHASE_MASK: u64 = 0b11;
const GATE_GENERATION_SHIFT: u32 = 2;
const GATE_IDLE: u64 = 0;
const GATE_CONNECTING: u64 = 1;
const GATE_RECOVERING: u64 = 2;
const GATE_READY: u64 = 3;

impl PrivateReadinessState {
    fn sync_telemetry(&mut self, now: UtcTimestamp) {
        let snapshot = self.telemetry.snapshot(now);
        self.health.received_event_count = snapshot.received_event_count;
        self.health.events_last_60s = snapshot.events_last_60s;
        self.health.disconnect_count = snapshot.disconnect_count;
        self.health.last_disconnected_at_utc = snapshot.last_disconnected_at_utc;
        self.health.last_reconnect_duration_ms = snapshot.last_reconnect_duration_ms;
        self.health.total_downtime_ms = snapshot.total_downtime_ms;
        self.health.recent_reconnects = snapshot.recent_reconnects;
        self.health.throughput_history = snapshot.throughput_history;
    }
}

impl PrivateReadinessFence {
    pub(crate) fn new() -> Self {
        let initial = PrivateRealtimeHealth::default();
        let (generation_sender, _) = watch::channel(0);
        let (health_sender, _) = watch::channel(initial.clone());
        Self {
            shared: Arc::new(PrivateReadinessShared {
                gate: AtomicU64::new(GATE_IDLE),
                stream_owner: AtomicBool::new(false),
                readiness_controller_issued: AtomicBool::new(false),
                manual_restart_generation: AtomicU64::new(0),
                generation_sender,
                health: Mutex::new(PrivateReadinessState {
                    health: initial,
                    telemetry: FeedTelemetry::new(),
                }),
                health_sender,
            }),
        }
    }

    /// Fast fail-closed check used immediately before the final REST POST.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        !self.shared.health.is_poisoned()
            && self.shared.gate.load(Ordering::Acquire) & GATE_PHASE_MASK == GATE_READY
    }

    /// Snapshot the exact generation that is currently admitted for effects.
    #[must_use]
    pub(crate) fn ready_generation(&self) -> Option<u64> {
        if self.shared.health.is_poisoned() {
            return None;
        }
        let gate = self.shared.gate.load(Ordering::Acquire);
        (gate & GATE_PHASE_MASK == GATE_READY).then_some(gate >> GATE_GENERATION_SHIFT)
    }

    /// Require that a previously captured generation is still the admitted one.
    #[must_use]
    pub(crate) fn is_ready_generation(&self, generation: u64) -> bool {
        !self.shared.health.is_poisoned()
            && self.shared.gate.load(Ordering::Acquire) == encode_gate(generation, GATE_READY)
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.shared.gate.load(Ordering::Acquire) >> GATE_GENERATION_SHIFT
    }

    /// Read the latest health snapshot without exposing mutable shared state.
    #[must_use]
    pub fn snapshot(&self) -> PrivateRealtimeHealth {
        match self.shared.health.lock() {
            Ok(mut state) => {
                state.sync_telemetry(UtcTimestamp::now());
                state.health.clone()
            }
            Err(_) => PrivateRealtimeHealth {
                state: PrivateRealtimeState::Error,
                last_error: Some(PrivateRealtimeFailure::InternalState),
                ..PrivateRealtimeHealth::default()
            },
        }
    }

    #[must_use]
    pub(crate) fn subscribe_health(&self) -> watch::Receiver<PrivateRealtimeHealth> {
        self.shared.health_sender.subscribe()
    }

    #[must_use]
    pub(crate) fn subscribe_generation(&self) -> watch::Receiver<u64> {
        self.shared.generation_sender.subscribe()
    }

    /// Fence all observations in flight before the owner replaces the stream task.
    ///
    /// # Errors
    /// Fails when the readiness state is poisoned or the generation is exhausted.
    pub fn prepare_manual_restart(&self) -> Result<u64, PrivateRealtimeError> {
        self.advance_generation_with_origin(
            Some(self.generation()),
            PrivateRealtimeState::Connecting,
            None,
            false,
            false,
            true,
        )
    }

    pub(super) fn is_manual_restart_generation(&self, generation: u64) -> bool {
        self.shared
            .manual_restart_generation
            .load(Ordering::Acquire)
            == generation
    }

    pub(super) fn begin_initial(&self) -> Result<u64, PrivateRealtimeError> {
        self.advance_generation(None, PrivateRealtimeState::Connecting, None, false, false)
    }

    pub(super) fn try_claim_stream(&self) -> bool {
        self.shared
            .stream_owner
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub(super) fn mark_connecting(&self, generation: u64) -> Result<(), PrivateRealtimeError> {
        self.set_phase(
            generation,
            GATE_CONNECTING,
            PrivateRealtimeState::Connecting,
            None,
        )
    }

    pub(super) fn mark_connected(&self, generation: u64) -> Result<(), PrivateRealtimeError> {
        let mut state = self.lock_stream_generation(generation)?;
        state.health.connection_count = 1;
        state.health.subscription_count = 0;
        self.shared.health_sender.send_replace(state.health.clone());
        Ok(())
    }

    pub(super) fn mark_subscribed(&self, generation: u64) -> Result<(), PrivateRealtimeError> {
        let mut state = self.lock_stream_generation(generation)?;
        state.health.connection_count = 1;
        state.health.subscription_count = 2;
        state.health.state = PrivateRealtimeState::Recovering;
        state.health.ready_for_decisions = false;
        self.shared.health_sender.send_replace(state.health.clone());
        Ok(())
    }

    /// Keep effects closed while Main handles this generation's bootstrap.
    pub(crate) fn mark_recovering(&self, generation: u64) -> Result<(), PrivateRealtimeError> {
        self.set_phase(
            generation,
            GATE_RECOVERING,
            PrivateRealtimeState::Recovering,
            None,
        )
    }

    pub(super) fn begin_recovery(
        &self,
        generation: u64,
        failure: PrivateRealtimeFailure,
        dropped_message: bool,
    ) -> Result<u64, PrivateRealtimeError> {
        self.advance_generation(
            Some(generation),
            PrivateRealtimeState::Recovering,
            Some(failure),
            true,
            dropped_message,
        )
    }

    /// Close the current fence after Main cannot complete REST/durable reconciliation.
    /// The producer observes the new generation and reconnects with a fresh baseline.
    ///
    /// # Errors
    /// Fails when the readiness state is poisoned or the generation is exhausted.
    pub fn invalidate_for_recovery(&self, generation: u64) -> Result<u64, PrivateRealtimeError> {
        self.begin_recovery(generation, PrivateRealtimeFailure::Reconciliation, false)
    }

    /// Admit decisions only for the exact generation whose recovery Main handled.
    #[must_use]
    pub(crate) fn mark_ready(&self, generation: u64) -> bool {
        if self.shared.health.is_poisoned() {
            return false;
        }
        let Ok(mut state) = self.shared.health.lock() else {
            return false;
        };
        let expected = encode_gate(generation, GATE_RECOVERING);
        if state.health.generation != generation {
            return false;
        }
        // The stream may have failed or stopped during the REST readbacks.
        // A late completion must leave the winning transition intact.
        if self
            .shared
            .gate
            .compare_exchange(
                expected,
                encode_gate(generation, GATE_READY),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        let now = UtcTimestamp::now();
        state.health.state = PrivateRealtimeState::Ready;
        state.health.ready_for_decisions = true;
        state.health.last_reconciled_at_utc = Some(now);
        state.health.last_error = None;
        state.health.connection_count = 1;
        state.health.subscription_count = 2;
        state.telemetry.record_reconnected(now);
        state.sync_telemetry(now);
        let snapshot = state.health.clone();
        drop(state);
        self.shared.health_sender.send_replace(snapshot);
        true
    }

    /// Record that Main completed durable/readback reconciliation for one
    /// observation while the same generation remains admitted.
    /// This only refreshes the reconciliation clock; it cannot change the
    /// readiness phase or reopen a recovering/stale generation.
    #[must_use]
    pub(crate) fn record_reconciled(&self, generation: u64) -> bool {
        if self.shared.health.is_poisoned() {
            return false;
        }
        let Ok(mut state) = self.shared.health.lock() else {
            return false;
        };
        let expected = encode_gate(generation, GATE_READY);
        if state.health.generation != generation
            || self.shared.gate.load(Ordering::Acquire) != expected
        {
            return false;
        }

        let previous = state.health.last_reconciled_at_utc;
        state.health.last_reconciled_at_utc = Some(UtcTimestamp::now());
        if self.shared.gate.load(Ordering::Acquire) != expected {
            state.health.last_reconciled_at_utc = previous;
            return false;
        }
        let snapshot = state.health.clone();
        drop(state);
        self.shared.health_sender.send_replace(snapshot);
        true
    }

    pub fn mark_stopped(&self, generation: u64) {
        let _ = self.set_phase(generation, GATE_IDLE, PrivateRealtimeState::Stopped, None);
    }

    /// Close the exact failed generation after its supervised owner exits.
    /// Stale owners cannot overwrite a newer generation or reopen admission.
    #[expect(
        clippy::must_use_candidate,
        reason = "owners close their failed generation whether or not it was still current"
    )]
    pub fn mark_owner_failure(&self, generation: u64, failure: PrivateRealtimeFailure) -> bool {
        self.mark_error(generation, failure)
    }

    pub(super) fn mark_error(&self, generation: u64, failure: PrivateRealtimeFailure) -> bool {
        self.set_phase(
            generation,
            GATE_IDLE,
            PrivateRealtimeState::Error,
            Some(failure),
        )
        .is_ok()
    }

    pub(super) fn record_message(
        &self,
        event: &PrivateAccountEvent,
    ) -> Result<(), PrivateRealtimeError> {
        let (generation, received_at) = match event {
            PrivateAccountEvent::OrderObserved(value) => (value.generation, value.received_at_utc),
            PrivateAccountEvent::AssetObserved(value) => (value.generation, value.received_at_utc),
            _ => return Ok(()),
        };
        let mut state = self.lock_stream_generation(generation)?;
        state.health.last_received_at_utc = Some(received_at);
        match event {
            PrivateAccountEvent::OrderObserved(value) => {
                state.health.order_stream_seen = true;
                state.health.last_order_received_at_utc = Some(value.received_at_utc);
            }
            PrivateAccountEvent::AssetObserved(value) => {
                state.health.asset_stream_seen = true;
                state.health.last_asset_received_at_utc = Some(value.received_at_utc);
            }
            _ => {}
        }
        state.telemetry.record_event(received_at);
        state.sync_telemetry(received_at);
        let snapshot = state.health.clone();
        drop(state);
        self.shared.health_sender.send_replace(snapshot);
        Ok(())
    }

    pub(super) fn record_pong(&self, generation: u64) -> Result<(), PrivateRealtimeError> {
        let mut state = self.lock_stream_generation(generation)?;
        state.health.last_pong_at_utc = Some(UtcTimestamp::now());
        let snapshot = state.health.clone();
        drop(state);
        self.shared.health_sender.send_replace(snapshot);
        Ok(())
    }

    /// Publish the scheduled attempt; the next phase or generation change clears it.
    pub(super) fn record_retry(&self, generation: u64, attempt: u32, delay: Duration) {
        let Ok(mut state) = self.lock_stream_generation(generation) else {
            return;
        };
        state.health.retry = Some(retry_view(attempt, delay, UtcTimestamp::now()));
        let snapshot = state.health.clone();
        drop(state);
        self.shared.health_sender.send_replace(snapshot);
    }

    fn lock_stream_generation(
        &self,
        generation: u64,
    ) -> Result<std::sync::MutexGuard<'_, PrivateReadinessState>, PrivateRealtimeError> {
        let state = self
            .shared
            .health
            .lock()
            .map_err(|_| PrivateRealtimeError::InternalState)?;
        if state.health.generation != generation || self.generation() != generation {
            return Err(PrivateRealtimeError::StaleGeneration);
        }
        if state.health.state == PrivateRealtimeState::Error {
            return Err(PrivateRealtimeError::OwnerDisabled);
        }
        Ok(state)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn mark_test_ready(&self) {
        let Ok(generation) = self.begin_initial() else {
            return;
        };
        let _ = self.mark_recovering(generation);
        let _ = self.mark_ready(generation);
    }

    fn set_phase(
        &self,
        generation: u64,
        phase: u64,
        state: PrivateRealtimeState,
        error: Option<PrivateRealtimeFailure>,
    ) -> Result<(), PrivateRealtimeError> {
        let mut inner = self
            .shared
            .health
            .lock()
            .map_err(|_| PrivateRealtimeError::InternalState)?;
        loop {
            let current = self.shared.gate.load(Ordering::Acquire);
            if current >> GATE_GENERATION_SHIFT != generation {
                return Err(PrivateRealtimeError::StaleGeneration);
            }
            if inner.health.generation != generation {
                return Err(PrivateRealtimeError::StaleGeneration);
            }
            // Keep the first terminal failure. A readback that finishes after
            // shutdown must not turn a stopped stream into an auth failure.
            if (inner.health.state == PrivateRealtimeState::Error
                && state != PrivateRealtimeState::Stopped)
                || (inner.health.state == PrivateRealtimeState::Stopped
                    && matches!(
                        error,
                        Some(PrivateRealtimeFailure::AuthorizationRejected(_))
                    ))
            {
                return Err(PrivateRealtimeError::OwnerDisabled);
            }
            if self
                .shared
                .gate
                .compare_exchange(
                    current,
                    encode_gate(generation, phase),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                break;
            }
        }
        inner.health.state = state;
        inner.health.retry = None;
        inner.health.ready_for_decisions = phase == GATE_READY;
        if matches!(
            state,
            PrivateRealtimeState::Connecting
                | PrivateRealtimeState::Stopped
                | PrivateRealtimeState::Error
        ) {
            inner.health.connection_count = 0;
            inner.health.subscription_count = 0;
        }
        if let Some(error) = error {
            inner.health.last_error = Some(error);
            if state == PrivateRealtimeState::Error {
                let now = UtcTimestamp::now();
                inner.telemetry.record_disconnect(now, error.as_str());
                inner.sync_telemetry(now);
            }
        }
        self.shared.health_sender.send_replace(inner.health.clone());
        Ok(())
    }

    fn advance_generation(
        &self,
        expected_generation: Option<u64>,
        state: PrivateRealtimeState,
        error: Option<PrivateRealtimeFailure>,
        reconnect: bool,
        dropped_message: bool,
    ) -> Result<u64, PrivateRealtimeError> {
        self.advance_generation_with_origin(
            expected_generation,
            state,
            error,
            reconnect,
            dropped_message,
            false,
        )
    }

    fn advance_generation_with_origin(
        &self,
        expected_generation: Option<u64>,
        state: PrivateRealtimeState,
        error: Option<PrivateRealtimeFailure>,
        reconnect: bool,
        dropped_message: bool,
        manual_restart: bool,
    ) -> Result<u64, PrivateRealtimeError> {
        if self.shared.health.is_poisoned() {
            return Err(PrivateRealtimeError::InternalState);
        }
        let mut inner = self
            .shared
            .health
            .lock()
            .map_err(|_| PrivateRealtimeError::InternalState)?;
        if !manual_restart
            && (inner.health.state == PrivateRealtimeState::Error
                || (reconnect && inner.health.state == PrivateRealtimeState::Stopped))
        {
            return Err(PrivateRealtimeError::OwnerDisabled);
        }
        let next_generation = loop {
            let current = self.shared.gate.load(Ordering::Acquire);
            let current_generation = current >> GATE_GENERATION_SHIFT;
            if expected_generation.is_some_and(|expected| expected != current_generation) {
                return Err(PrivateRealtimeError::StaleGeneration);
            }
            let next = current_generation
                .checked_add(1)
                .filter(|value| *value <= (u64::MAX >> GATE_GENERATION_SHIFT))
                .ok_or(PrivateRealtimeError::GenerationExhausted)?;
            let next_phase = match state {
                PrivateRealtimeState::Connecting | PrivateRealtimeState::Recovering => {
                    GATE_CONNECTING
                }
                PrivateRealtimeState::Idle
                | PrivateRealtimeState::Ready
                | PrivateRealtimeState::Stopped
                | PrivateRealtimeState::Error => GATE_IDLE,
            };
            if self
                .shared
                .gate
                .compare_exchange(
                    current,
                    encode_gate(next, next_phase),
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                break next;
            }
        };
        if manual_restart {
            self.shared
                .manual_restart_generation
                .store(next_generation, Ordering::Release);
        }
        inner.health.generation = next_generation;
        inner.health.state = state;
        inner.health.connection_count = 0;
        inner.health.subscription_count = 0;
        inner.health.ready_for_decisions = false;
        inner.health.last_received_at_utc = None;
        inner.health.last_order_received_at_utc = None;
        inner.health.last_asset_received_at_utc = None;
        inner.health.last_reconciled_at_utc = None;
        inner.health.last_pong_at_utc = None;
        inner.health.order_stream_seen = false;
        inner.health.asset_stream_seen = false;
        inner.health.last_error = error;
        inner.health.retry = None;
        if reconnect {
            inner.health.reconnect_count = inner.health.reconnect_count.saturating_add(1);
            let now = UtcTimestamp::now();
            let reason = error.map_or("RECONNECT", PrivateRealtimeFailure::as_str);
            inner.telemetry.record_disconnect(now, reason);
            inner.sync_telemetry(now);
        }
        if dropped_message {
            inner.health.dropped_messages = inner.health.dropped_messages.saturating_add(1);
        }
        self.shared.health_sender.send_replace(inner.health.clone());
        self.shared.generation_sender.send_replace(next_generation);
        drop(inner);
        Ok(next_generation)
    }
}

fn encode_gate(generation: u64, phase: u64) -> u64 {
    (generation << GATE_GENERATION_SHIFT) | phase
}
