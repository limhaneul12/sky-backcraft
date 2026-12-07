//! Live Execution Policy and Order Send Gate.
//!
//! Enforces:
//! - LIVE automation order submission is gated by the immutable
//!   `LiveExecutionPolicy` plus durable operator, risk, and reconciliation checks.
//! - The shared process-local `LiveOrderSendGate` always boots OFF.

pub use super::live_order_control::LiveOrderSendGate;

/// Immutable process policy controlling whether admitted live automation effects
/// may reach the private exchange adapter.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub enum LiveExecutionPolicy {
    /// Safe default used by every existing constructor.
    #[default]
    Disabled,
    /// Explicit operator startup permission. This does not replace durable
    /// trading-control consent, approval, risk, or reconciliation gates.
    OperatorEnabled,
}

impl LiveExecutionPolicy {
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::OperatorEnabled)
    }
}
