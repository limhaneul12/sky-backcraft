//! Persisted name codecs for automation modes, states, actions, events, orders and SQL integers.

use backcraft_contracts::{
    AutomationAction, AutomationEventKind, AutomationOrderState, AutomationSessionMode,
    AutomationSessionState, LabError,
};
use rust_decimal::Decimal;

pub(super) fn mode_name(mode: AutomationSessionMode) -> &'static str {
    match mode {
        AutomationSessionMode::Mock => "MOCK",
        AutomationSessionMode::Live => "LIVE",
    }
}

pub(super) fn parse_mode(value: &str) -> Result<AutomationSessionMode, LabError> {
    match value {
        "MOCK" => Ok(AutomationSessionMode::Mock),
        "LIVE" => Ok(AutomationSessionMode::Live),
        _ => Err(LabError::DataCorrupt(format!(
            "unknown automation mode {value}"
        ))),
    }
}

pub(super) fn state_name(state: AutomationSessionState) -> &'static str {
    match state {
        AutomationSessionState::Running => "RUNNING",
        AutomationSessionState::Paused => "PAUSED",
        AutomationSessionState::Stopped => "STOPPED",
        AutomationSessionState::NeedsReconciliation => "NEEDS_RECONCILIATION",
        AutomationSessionState::BlockedApproval => "BLOCKED_APPROVAL",
        AutomationSessionState::Faulted => "FAULTED",
    }
}

pub(super) fn parse_state(value: &str) -> Result<AutomationSessionState, LabError> {
    match value {
        "RUNNING" => Ok(AutomationSessionState::Running),
        "PAUSED" => Ok(AutomationSessionState::Paused),
        "STOPPED" => Ok(AutomationSessionState::Stopped),
        "NEEDS_RECONCILIATION" => Ok(AutomationSessionState::NeedsReconciliation),
        "BLOCKED_APPROVAL" => Ok(AutomationSessionState::BlockedApproval),
        "FAULTED" => Ok(AutomationSessionState::Faulted),
        _ => Err(LabError::DataCorrupt(format!(
            "unknown automation session state {value}"
        ))),
    }
}

pub(super) fn parse_request_state(
    value: &str,
) -> Result<backcraft_contracts::AutomationRequestReadbackState, LabError> {
    match value {
        "PENDING" => Ok(backcraft_contracts::AutomationRequestReadbackState::Pending),
        "APPLIED" => Ok(backcraft_contracts::AutomationRequestReadbackState::Applied),
        "REJECTED" => Ok(backcraft_contracts::AutomationRequestReadbackState::Rejected),
        _ => Err(LabError::DataCorrupt(format!(
            "unknown automation request state {value}"
        ))),
    }
}

pub(super) fn action_name(action: AutomationAction) -> &'static str {
    match action {
        AutomationAction::Start => "START",
        AutomationAction::Pause => "PAUSE",
        AutomationAction::Resume => "RESUME",
        AutomationAction::Stop => "STOP",
        AutomationAction::CancelOrder => "CANCEL_ORDER",
        AutomationAction::RecordBaseline => "RECORD_BASELINE",
        AutomationAction::AcknowledgeAccountFlow => "ACKNOWLEDGE_ACCOUNT_FLOW",
        AutomationAction::SetWindow => "SET_WINDOW",
        AutomationAction::TacticalOrder => "TACTICAL_ORDER",
    }
}

pub(super) fn interval_name(interval: backcraft_contracts::CandleInterval) -> &'static str {
    match interval {
        backcraft_contracts::CandleInterval::M1 => "m1",
        backcraft_contracts::CandleInterval::M5 => "m5",
        backcraft_contracts::CandleInterval::M15 => "m15",
        backcraft_contracts::CandleInterval::H1 => "h1",
        backcraft_contracts::CandleInterval::H4 => "h4",
        backcraft_contracts::CandleInterval::D1 => "d1",
    }
}

pub(super) fn parse_interval(value: &str) -> Result<backcraft_contracts::CandleInterval, LabError> {
    backcraft_contracts::CandleInterval::parse_code(value)
}

pub(super) fn event_name(kind: AutomationEventKind) -> &'static str {
    match kind {
        AutomationEventKind::Started => "STARTED",
        AutomationEventKind::Paused => "PAUSED",
        AutomationEventKind::Resumed => "RESUMED",
        AutomationEventKind::Stopped => "STOPPED",
        AutomationEventKind::CandleObserved => "CANDLE_OBSERVED",
        AutomationEventKind::DecisionDeferred => "DECISION_DEFERRED",
        AutomationEventKind::SignalObserved => "SIGNAL_OBSERVED",
        AutomationEventKind::IntentRejected => "INTENT_REJECTED",
        AutomationEventKind::OrderAdmitted => "ORDER_ADMITTED",
        AutomationEventKind::OrderSendClaimed => "ORDER_SEND_CLAIMED",
        AutomationEventKind::OrderAcknowledged => "ORDER_ACKNOWLEDGED",
        AutomationEventKind::OrderCancelRequested => "ORDER_CANCEL_REQUESTED",
        AutomationEventKind::OrderReconciled => "ORDER_RECONCILED",
        AutomationEventKind::FillRecorded => "FILL_RECORDED",
        AutomationEventKind::NeedsReconciliation => "NEEDS_RECONCILIATION",
        AutomationEventKind::RecoveryBlocked => "RECOVERY_BLOCKED",
        AutomationEventKind::BaselineRecorded => "BASELINE_RECORDED",
        AutomationEventKind::BaselineBlocked => "BASELINE_BLOCKED",
    }
}

pub(super) fn parse_event_kind(value: &str) -> Result<AutomationEventKind, LabError> {
    match value {
        "STARTED" => Ok(AutomationEventKind::Started),
        "PAUSED" => Ok(AutomationEventKind::Paused),
        "RESUMED" => Ok(AutomationEventKind::Resumed),
        "STOPPED" => Ok(AutomationEventKind::Stopped),
        "CANDLE_OBSERVED" => Ok(AutomationEventKind::CandleObserved),
        "DECISION_DEFERRED" => Ok(AutomationEventKind::DecisionDeferred),
        "SIGNAL_OBSERVED" => Ok(AutomationEventKind::SignalObserved),
        "INTENT_REJECTED" => Ok(AutomationEventKind::IntentRejected),
        "ORDER_ADMITTED" => Ok(AutomationEventKind::OrderAdmitted),
        "ORDER_SEND_CLAIMED" => Ok(AutomationEventKind::OrderSendClaimed),
        "ORDER_ACKNOWLEDGED" => Ok(AutomationEventKind::OrderAcknowledged),
        "ORDER_CANCEL_REQUESTED" => Ok(AutomationEventKind::OrderCancelRequested),
        "ORDER_RECONCILED" => Ok(AutomationEventKind::OrderReconciled),
        "FILL_RECORDED" => Ok(AutomationEventKind::FillRecorded),
        "NEEDS_RECONCILIATION" => Ok(AutomationEventKind::NeedsReconciliation),
        "RECOVERY_BLOCKED" => Ok(AutomationEventKind::RecoveryBlocked),
        "BASELINE_RECORDED" => Ok(AutomationEventKind::BaselineRecorded),
        "BASELINE_BLOCKED" => Ok(AutomationEventKind::BaselineBlocked),
        _ => Err(LabError::DataCorrupt(format!(
            "unknown automation event kind {value}"
        ))),
    }
}

pub(super) fn to_sql_u64(value: u64) -> Result<i64, LabError> {
    i64::try_from(value)
        .map_err(|_| LabError::ResourceLimit("automation sequence exceeds SQLite capacity".into()))
}

pub(super) fn from_sql_u64(value: i64) -> Result<u64, LabError> {
    u64::try_from(value).map_err(|_| LabError::DataCorrupt("negative automation sequence".into()))
}

pub(super) fn parse_side(value: &str) -> Result<backcraft_contracts::AutomationSide, LabError> {
    match value {
        "BID" => Ok(backcraft_contracts::AutomationSide::Bid),
        "ASK" => Ok(backcraft_contracts::AutomationSide::Ask),
        _ => Err(LabError::DataCorrupt(format!(
            "unknown automation order side {value}"
        ))),
    }
}

pub(super) fn order_state_name(state: AutomationOrderState) -> &'static str {
    match state {
        AutomationOrderState::Reserved => "RESERVED",
        AutomationOrderState::SubmittedUnknown => "SUBMITTED_UNKNOWN",
        AutomationOrderState::Open => "OPEN",
        AutomationOrderState::PartiallyFilled => "PARTIALLY_FILLED",
        AutomationOrderState::Filled => "FILLED",
        AutomationOrderState::Cancelled => "CANCELLED",
        AutomationOrderState::Rejected => "REJECTED",
        AutomationOrderState::NeedsReconciliation => "NEEDS_RECONCILIATION",
    }
}

pub(super) fn parse_order_state(value: &str) -> Result<AutomationOrderState, LabError> {
    match value {
        "RESERVED" => Ok(AutomationOrderState::Reserved),
        "SUBMITTED_UNKNOWN" => Ok(AutomationOrderState::SubmittedUnknown),
        "OPEN" => Ok(AutomationOrderState::Open),
        "PARTIALLY_FILLED" => Ok(AutomationOrderState::PartiallyFilled),
        "FILLED" => Ok(AutomationOrderState::Filled),
        "CANCELLED" => Ok(AutomationOrderState::Cancelled),
        "REJECTED" => Ok(AutomationOrderState::Rejected),
        "NEEDS_RECONCILIATION" => Ok(AutomationOrderState::NeedsReconciliation),
        _ => Err(LabError::DataCorrupt(format!(
            "unknown automation order state {value}"
        ))),
    }
}

pub(super) fn side_name(side: backcraft_contracts::AutomationSide) -> &'static str {
    match side {
        backcraft_contracts::AutomationSide::Bid => "BID",
        backcraft_contracts::AutomationSide::Ask => "ASK",
    }
}

pub(super) fn parse_decimal(value: &str) -> Result<Decimal, LabError> {
    Decimal::from_str_exact(value).map_err(|error| {
        LabError::DataCorrupt(format!("invalid persisted automation decimal: {error}"))
    })
}
