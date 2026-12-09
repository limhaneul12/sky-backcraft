//! Durable server-side live trading control state.
//!
//! The production policy is fail-closed: live trading remains disabled at compile
//! time. Control commands only change local order-admission state and never submit,
//! cancel, or liquidate exchange orders.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TradingControlAction {
    Status,
    Start,
    Resume,
    Pause,
    EmergencyStop,
}

impl TradingControlAction {
    #[must_use]
    pub const fn is_mutation(self) -> bool {
        !matches!(self, Self::Status)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TradingControlRequest {
    pub action: TradingControlAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_token: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExchangeReadMode {
    LiveRead,
    Mock,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TradingControlState {
    DisabledByConfig,
    Standby,
    Running,
    Paused,
    EmergencyStopActive,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TradingControlOutcome {
    Acknowledged,
    Denied,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TradingControlDeniedCode {
    LiveTradingDisabled,
    ApprovalRequired,
    InvalidState,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
pub struct TradingControlReceipt {
    pub request_id: String,
    pub action: TradingControlAction,
    pub outcome: TradingControlOutcome,
    pub sequence: u64,
    pub observed_at_utc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_code: Option<TradingControlDeniedCode>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, Eq, PartialEq)]
pub struct TradingControlStatus {
    pub exchange_read_mode: ExchangeReadMode,
    pub live_trading_enabled: bool,
    pub state: TradingControlState,
    pub sequence: u64,
    pub observed_at_utc: String,
    pub order_admission_blocked: bool,
    pub emergency_latched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_code: Option<TradingControlDeniedCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<TradingControlReceipt>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Eq, PartialEq)]
pub struct PersistedControlSnapshot {
    pub state: TradingControlState,
    pub sequence: u64,
    pub observed_at_utc: String,
    pub order_admission_blocked: bool,
    pub emergency_latched: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, Eq, PartialEq)]
pub struct PersistedControlOutcome {
    pub snapshot: PersistedControlSnapshot,
    pub receipt: TradingControlReceipt,
}

#[derive(Debug, Clone, Copy)]
pub struct ControlDecisionContext {
    pub live_trading_enabled: bool,
    pub approval_valid: bool,
}

/// Result of `decide_transition`. Its fields are private so the only way to
/// obtain one is the transition function: storage persists the snapshot it
/// describes, so a caller cannot hand storage a state the rules did not decide.
#[derive(Debug, Clone, Copy)]
pub struct ControlDecision {
    state: TradingControlState,
    order_admission_blocked: bool,
    emergency_latched: bool,
    outcome: TradingControlOutcome,
    denied_code: Option<TradingControlDeniedCode>,
}

impl ControlDecision {
    #[must_use]
    pub fn outcome(&self) -> TradingControlOutcome {
        self.outcome
    }

    #[must_use]
    pub fn denied_code(&self) -> Option<TradingControlDeniedCode> {
        self.denied_code
    }

    /// The persisted snapshot this decision produces at `sequence`.
    #[must_use]
    pub fn snapshot(&self, sequence: u64, observed_at_utc: &str) -> PersistedControlSnapshot {
        PersistedControlSnapshot {
            state: self.state,
            sequence,
            observed_at_utc: observed_at_utc.to_owned(),
            order_admission_blocked: self.order_admission_blocked,
            emergency_latched: self.emergency_latched,
        }
    }
}

#[must_use]
pub fn decide_transition(
    action: TradingControlAction,
    current: &PersistedControlSnapshot,
    context: ControlDecisionContext,
) -> ControlDecision {
    if matches!(action, TradingControlAction::EmergencyStop) {
        return ControlDecision {
            state: TradingControlState::EmergencyStopActive,
            order_admission_blocked: true,
            emergency_latched: true,
            outcome: TradingControlOutcome::Acknowledged,
            denied_code: None,
        };
    }
    // Pause only closes local order admission, so it remains available while
    // the separate LIVE execution gate is disabled.
    if matches!(action, TradingControlAction::Pause) {
        return if current.state == TradingControlState::Running {
            ControlDecision {
                state: TradingControlState::Paused,
                order_admission_blocked: true,
                emergency_latched: false,
                outcome: TradingControlOutcome::Acknowledged,
                denied_code: None,
            }
        } else {
            denied(current, TradingControlDeniedCode::InvalidState)
        };
    }
    if matches!(
        action,
        TradingControlAction::Start | TradingControlAction::Resume
    ) && !context.live_trading_enabled
    {
        return denied(current, TradingControlDeniedCode::LiveTradingDisabled);
    }
    if matches!(
        action,
        TradingControlAction::Start | TradingControlAction::Resume
    ) && !context.approval_valid
    {
        return denied(current, TradingControlDeniedCode::ApprovalRequired);
    }
    match (action, current.state) {
        (TradingControlAction::Start, TradingControlState::Standby)
        | (TradingControlAction::Resume, TradingControlState::Paused) => ControlDecision {
            state: TradingControlState::Running,
            order_admission_blocked: false,
            emergency_latched: false,
            outcome: TradingControlOutcome::Acknowledged,
            denied_code: None,
        },
        _ => denied(current, TradingControlDeniedCode::InvalidState),
    }
}

fn denied(current: &PersistedControlSnapshot, code: TradingControlDeniedCode) -> ControlDecision {
    ControlDecision {
        state: current.state,
        order_admission_blocked: current.order_admission_blocked,
        emergency_latched: current.emergency_latched,
        outcome: TradingControlOutcome::Denied,
        denied_code: Some(code),
    }
}
