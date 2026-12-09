//! Runtime order-send control and its shared provider-boundary lease.

use crate::upbit::control::ExchangeReadMode;
use backcraft_contracts::LabError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, Notify};

#[derive(Clone)]
pub struct LiveOrderSendGate {
    inner: Arc<LiveOrderSendGateInner>,
}

struct LiveOrderSendGateInner {
    state: Mutex<LiveOrderSendGateState>,
    drained: Notify,
    transition: AsyncMutex<()>,
}

#[derive(Debug)]
struct LiveOrderSendGateState {
    enabled: bool,
    generation: u64,
    active_sends: usize,
}

/// The only handle that opens, closes and drains one [`LiveOrderSendGate`].
///
/// [`LiveOrderSendGate::new_disabled`] returns it once, next to the shared
/// gate. It is not `Clone`; process start-up hands it to the live-order
/// control service, and no other path produces one for an existing gate.
pub struct LiveOrderSendController {
    gate: LiveOrderSendGate,
}

pub(crate) struct LiveOrderSendLease {
    inner: Arc<LiveOrderSendGateInner>,
}

impl LiveOrderSendGate {
    /// Create a closed gate and the one controller that can open, close and
    /// drain it. Production gates come only from the exchange-service
    /// constructors, which bind the gate to the live client they build; crates
    /// above see this constructor only through the `test-support` feature.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn new_disabled() -> (Self, LiveOrderSendController) {
        Self::closed_with_controller()
    }

    #[cfg(not(any(test, feature = "test-support")))]
    #[must_use]
    pub(crate) fn new_disabled() -> (Self, LiveOrderSendController) {
        Self::closed_with_controller()
    }

    fn closed_with_controller() -> (Self, LiveOrderSendController) {
        let gate = Self {
            inner: Arc::new(LiveOrderSendGateInner {
                state: Mutex::new(LiveOrderSendGateState {
                    enabled: false,
                    generation: 0,
                    active_sends: 0,
                }),
                drained: Notify::new(),
                transition: AsyncMutex::new(()),
            }),
        };
        let controller = LiveOrderSendController { gate: gate.clone() };
        (gate, controller)
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.inner.state.lock().is_ok_and(|state| state.enabled)
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        match self.inner.state.lock() {
            Ok(state) => state.generation,
            Err(poisoned) => poisoned.into_inner().generation,
        }
    }

    pub(crate) fn try_lease(&self, expected_generation: Option<u64>) -> Option<LiveOrderSendLease> {
        let mut state = match self.inner.state.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                state.enabled = false;
                return None;
            }
        };
        if !state.enabled
            || expected_generation.is_some_and(|generation| generation != state.generation)
        {
            return None;
        }
        state.active_sends = state.active_sends.checked_add(1)?;
        Some(LiveOrderSendLease {
            inner: Arc::clone(&self.inner),
        })
    }
}

impl LiveOrderSendController {
    /// The shared gate this controller changes.
    #[must_use]
    pub fn gate(&self) -> &LiveOrderSendGate {
        &self.gate
    }

    /// Close admission synchronously and invalidate every pre-close token.
    ///
    /// # Errors
    /// Fails, leaving the gate closed, when its lock was poisoned, and when the
    /// send generation is exhausted.
    pub fn close(&self) -> Result<u64, LabError> {
        let mut state = match self.gate.inner.state.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                state.enabled = false;
                return Err(LabError::Internal(
                    "live order send gate was poisoned and closed".into(),
                ));
            }
        };
        state.enabled = false;
        state.generation = state.generation.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("live order send generation exhausted".into())
        })?;
        Ok(state.generation)
    }

    /// Open only if no disable or other transition superseded the caller.
    ///
    /// # Errors
    /// Fails, leaving the gate closed, when its lock was poisoned, and when the
    /// send generation is exhausted.
    pub fn open_if_current(&self, expected_generation: u64) -> Result<bool, LabError> {
        let mut state = match self.gate.inner.state.lock() {
            Ok(state) => state,
            Err(poisoned) => {
                let mut state = poisoned.into_inner();
                state.enabled = false;
                return Err(LabError::Internal(
                    "live order send gate was poisoned and closed".into(),
                ));
            }
        };
        if state.generation != expected_generation {
            return Ok(false);
        }
        if state.enabled {
            return Ok(true);
        }
        if state.active_sends != 0 {
            return Ok(false);
        }
        state.generation = state.generation.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("live order send generation exhausted".into())
        })?;
        state.enabled = true;
        Ok(true)
    }

    pub async fn drain(&self) {
        loop {
            let notified = self.gate.inner.drained.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let active_sends = match self.gate.inner.state.lock() {
                Ok(state) => state.active_sends,
                Err(poisoned) => {
                    let mut state = poisoned.into_inner();
                    state.enabled = false;
                    state.active_sends
                }
            };
            if active_sends == 0 {
                return;
            }
            notified.await;
        }
    }

    pub async fn lock_transition(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.gate.inner.transition.lock().await
    }
}

impl Drop for LiveOrderSendLease {
    fn drop(&mut self) {
        let mut state = match self.inner.state.lock() {
            Ok(state) => state,
            Err(poisoned) => poisoned.into_inner(),
        };
        if state.active_sends > 0 {
            state.active_sends -= 1;
        }
        if state.active_sends == 0 {
            self.inner.drained.notify_waiters();
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum LiveOrderControlAction {
    Status,
    Enable,
    Disable,
    Request,
}

impl LiveOrderControlAction {
    #[must_use]
    pub const fn is_mutation(self) -> bool {
        matches!(self, Self::Enable | Self::Disable)
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LiveOrderControlOutcome {
    Acknowledged,
    Denied,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LiveOrderControlRequest {
    pub action: LiveOrderControlAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_epoch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
pub struct LiveOrderControlReceipt {
    pub request_id: String,
    pub action: LiveOrderControlAction,
    pub outcome: LiveOrderControlOutcome,
    pub sequence: u64,
    pub boot_epoch: String,
    pub observed_at_utc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_code: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "frozen status wire keeps runtime capability, send gate, global admission, emergency and confirmation facts independent"
)]
pub struct LiveOrderControlResponse {
    pub boot_epoch: String,
    pub live_order_control_available: bool,
    pub live_trading_enabled: bool,
    pub sequence: u64,
    pub observed_at_utc: String,
    pub exchange_read_mode: ExchangeReadMode,
    pub order_admission_blocked: bool,
    pub emergency_latched: bool,
    pub confirmation_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<LiveOrderControlReceipt>,
}

#[derive(Debug, Clone)]
pub struct PersistedLiveOrderControlSnapshot {
    pub boot_epoch: String,
    pub sequence: u64,
    pub live_trading_enabled: bool,
    pub available: bool,
}

#[derive(Debug, Clone)]
pub struct PersistedLiveOrderControlOutcome {
    pub snapshot: PersistedLiveOrderControlSnapshot,
    pub receipt: LiveOrderControlReceipt,
}

#[derive(Debug, Clone)]
pub enum LiveOrderControlBegin {
    Pending(PersistedLiveOrderControlSnapshot),
    ExistingPending(PersistedLiveOrderControlSnapshot),
    Complete(PersistedLiveOrderControlOutcome),
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn shared_gate_rejects_pre_disable_generations_after_reenable() -> TestResult {
        let (gate, control) = LiveOrderSendGate::new_disabled();
        let clone = gate.clone();
        assert!(control.open_if_current(0)?);
        let admitted_generation = clone.generation();
        assert!(clone.try_lease(Some(admitted_generation)).is_some());
        control.close()?;
        assert!(control.open_if_current(gate.generation())?);
        assert!(clone.try_lease(Some(admitted_generation)).is_none());
        assert!(clone.try_lease(Some(gate.generation())).is_some());
        Ok(())
    }

    #[tokio::test]
    async fn disable_drain_waits_for_admitted_send_lease() -> TestResult {
        let (gate, control) = LiveOrderSendGate::new_disabled();
        assert!(control.open_if_current(0)?);
        let lease = gate
            .try_lease(Some(gate.generation()))
            .ok_or("enabled gate did not admit a send lease")?;
        control.close()?;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let drain = tokio::spawn(async move {
            let _sent = started_tx.send(());
            control.drain().await;
        });
        started_rx.await?;
        assert!(!drain.is_finished());
        drop(lease);
        drain.await?;
        Ok(())
    }
}
