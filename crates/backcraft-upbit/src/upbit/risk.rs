//! Process-local order-admission latch for execution boundaries.
//!
//! Holds the Pause and Emergency Stop latch that fences order claims and venue
//! effects. It enforces no notional, volume, rate or market limits.

use backcraft_contracts::LabError;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex as SyncMutex};

#[cfg(test)]
mod admission_tests {
    use super::RiskGuard;

    #[test]
    fn mock_admission_ignores_live_pause_but_honors_emergency_stop() {
        let (guard, control) = RiskGuard::new();
        let _pause = control.latch_order_admission(false);
        assert!(guard.with_mock_order_admission(|| Ok(())).is_ok());

        let _emergency = control.latch_order_admission(true);
        assert!(guard.with_mock_order_admission(|| Ok(())).is_err());
    }
}

/// Thread-safe Risk Guard.
#[derive(Clone)]
pub struct RiskGuard {
    admission: Arc<SyncMutex<AdmissionState>>,
}

/// The only handle that changes the order-admission latch of one [`RiskGuard`]:
/// it latches Pause and Emergency Stop and applies their durable readback.
///
/// [`RiskGuard::new`] returns it once, next to the shared guard. It is not
/// `Clone`; process start-up hands it to the trading-control service, and no
/// other path produces one for an existing guard.
pub struct RiskGuardController {
    guard: RiskGuard,
}

struct AdmissionState {
    revision: u64,
    emergency_stop: bool,
    paused: bool,
    pending_safety: BTreeMap<u64, bool>,
}

#[derive(Debug, Clone, Copy)]
pub struct SafetyLatchToken(u64);

impl SafetyLatchToken {
    #[must_use]
    pub const fn revision(self) -> u64 {
        self.0
    }
}

impl RiskGuard {
    /// Create a new open risk guard and the one controller that can change its
    /// order-admission latch.
    #[must_use]
    pub fn new() -> (Self, RiskGuardController) {
        let guard = Self {
            admission: Arc::new(SyncMutex::new(AdmissionState {
                revision: 0,
                emergency_stop: false,
                paused: false,
                pending_safety: BTreeMap::new(),
            })),
        };
        let controller = RiskGuardController {
            guard: guard.clone(),
        };
        (guard, controller)
    }

    /// Check if emergency stop is active.
    #[must_use]
    pub fn is_emergency_stopped(&self) -> bool {
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .emergency_stop
    }

    /// Current process-local control revision used to reject out-of-order readback.
    #[must_use]
    pub fn control_revision(&self) -> u64 {
        self.admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .revision
    }

    /// Serialize a synchronous order-claim transaction with the process-local
    /// Pause/EmergencyStop latch.
    ///
    /// The caller's closure is the claim linearization point and must remain
    /// synchronous and bounded (for example, one SQLite transaction). Never
    /// await or perform venue I/O while this lock is held.
    ///
    /// # Errors
    /// Rejects while order admission is paused, emergency-stopped, or awaiting
    /// authoritative readback of a safety transition.
    pub fn with_order_admission<T>(
        &self,
        claim: impl FnOnce() -> Result<T, LabError>,
    ) -> Result<T, LabError> {
        let admission = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if admission.emergency_stop {
            return Err(LabError::BlockedEvidence(
                "EMERGENCY_STOP_BLOCKS_ORDER_CLAIM".into(),
            ));
        }
        if admission.paused || !admission.pending_safety.is_empty() {
            return Err(LabError::BlockedEvidence(
                "TRADING_PAUSE_BLOCKS_ORDER_CLAIM".into(),
            ));
        }
        claim()
    }

    /// Serialize a mock send-claim with the process-local emergency latch while
    /// keeping mock execution independent from the Live trading pause.
    ///
    /// Emergency transitions still fence the closure at the same linearization
    /// point as `with_order_admission`; ordinary Pause transitions do not.
    ///
    /// # Errors
    /// Rejects while an Emergency Stop is active or pending readback, and
    /// propagates the closure's error.
    pub fn with_mock_order_admission<T>(
        &self,
        claim: impl FnOnce() -> Result<T, LabError>,
    ) -> Result<T, LabError> {
        let admission = self
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if admission.emergency_stop
            || admission
                .pending_safety
                .values()
                .any(|emergency| *emergency)
        {
            return Err(LabError::BlockedEvidence(
                "EMERGENCY_STOP_BLOCKS_ORDER_CLAIM".into(),
            ));
        }
        claim()
    }

    /// Check the same fast latch immediately before beginning a venue effect.
    /// The returned success is the effect-start linearization point; no lock is
    /// held while the network request is in flight.
    ///
    /// # Errors
    /// Rejects while order admission is paused, emergency-stopped, or awaiting
    /// authoritative readback of a safety transition.
    pub fn authorize_order_effect(&self) -> Result<(), LabError> {
        self.with_order_admission(|| Ok(()))
    }
}

impl RiskGuardController {
    /// The shared guard this controller changes.
    #[must_use]
    pub fn guard(&self) -> &RiskGuard {
        &self.guard
    }

    /// Close new-order admission before publishing a durable safety command.
    #[must_use]
    pub fn latch_order_admission(&self, emergency: bool) -> SafetyLatchToken {
        let mut admission = self
            .guard
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        admission.revision = admission.revision.saturating_add(1);
        if emergency {
            admission.emergency_stop = true;
            admission.paused = false;
        } else if !admission.emergency_stop {
            admission.paused = true;
        }
        let revision = admission.revision;
        admission.pending_safety.insert(revision, emergency);
        SafetyLatchToken(revision)
    }

    /// Apply durable readback only when no newer local safety operation intervened.
    #[must_use]
    pub fn synchronize_order_admission(
        &self,
        expected_revision: u64,
        blocked: bool,
        emergency: bool,
    ) -> bool {
        let mut admission = self
            .guard
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if admission.revision != expected_revision {
            return false;
        }
        if !admission.pending_safety.is_empty() {
            let pending_emergency = admission.pending_safety.values().any(|value| *value);
            if (pending_emergency && !emergency) || (!pending_emergency && !blocked) {
                return false;
            }
            admission.pending_safety.clear();
        }
        admission.emergency_stop = emergency;
        admission.paused = blocked && !emergency;
        true
    }

    /// Resolve the exact safety latch after its durable command is read back.
    #[must_use]
    pub fn resolve_safety_latch(
        &self,
        token: SafetyLatchToken,
        blocked: bool,
        emergency: bool,
    ) -> bool {
        let mut admission = self
            .guard
            .admission
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if admission.pending_safety.remove(&token.0).is_none() {
            return false;
        }
        if !admission.pending_safety.is_empty() || admission.revision != token.0 {
            return false;
        }
        admission.emergency_stop = emergency;
        admission.paused = blocked && !emergency;
        true
    }
}
