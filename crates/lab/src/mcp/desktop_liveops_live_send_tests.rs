//! Live-send state is ON, OFF or UNKNOWN; a missing control read is never
//! worded or glyphed as OFF anywhere in the live-ops projection.

use super::super::{
    LiveSendStateDto, build_control_cell, build_gate_model, build_live_roster, live_send_status,
    resolve_live_send, session_status_view,
};
use super::{LiveOpsTempRoot, make_session, post_live_ops};
use crate::contracts::{AutomationSessionMode, AutomationSessionState};
use axum::http::StatusCode;
use backcraft_storage::storage::owner::DatabaseOwner;
use backcraft_upbit::upbit::control::{
    ExchangeReadMode, TradingControlState, TradingControlStatus,
};
use std::collections::HashMap;

fn trading_control(live_trading_enabled: bool) -> TradingControlStatus {
    TradingControlStatus {
        exchange_read_mode: ExchangeReadMode::LiveRead,
        live_trading_enabled,
        state: TradingControlState::Running,
        sequence: 3,
        observed_at_utc: "2026-12-09T10:00:00Z".to_owned(),
        order_admission_blocked: false,
        emergency_latched: false,
        denied_code: None,
        receipt: None,
    }
}

fn live_session() -> crate::contracts::AutomationSessionView {
    make_session(
        "sess-live-send",
        AutomationSessionMode::Live,
        AutomationSessionState::Running,
    )
}

#[test]
fn no_control_read_is_unknown_and_never_worded_off() {
    let status = live_send_status(None, None);
    assert_eq!(status.state, LiveSendStateDto::Unknown);
    assert!(
        status
            .reason
            .as_deref()
            .is_some_and(|reason| !reason.is_empty())
    );
    assert_eq!(status.source, None);
    assert_eq!(status.observed_at_utc, None);

    let view = session_status_view(&live_session(), status.state);
    assert_eq!(view.mode_label, "LIVE · 전송 미확인");
    assert_eq!(
        view.mode_glyph,
        Some(super::super::LiveOpsGlyphDto::Unknown)
    );
    assert!(
        !view.combined_label.contains("OFF"),
        "{}",
        view.combined_label
    );

    let roster = build_live_roster(&[live_session()], &HashMap::new(), status.state);
    assert_eq!(roster[0].status_view.mode_label, "LIVE · 전송 미확인");

    // Without a session readiness read the control cell cannot say OFF either.
    let cell = build_control_cell(Some(&live_session()), None, false, status.state);
    assert_eq!(cell.glyph, Some(super::super::LiveOpsGlyphDto::Unknown));
    assert_eq!(cell.headline, "LIVE · 전송 미확인");
    assert!(!cell.detail.contains("꺼짐"), "{}", cell.detail);
    assert!(!cell.detail.contains("확인됨"), "{}", cell.detail);
}

#[test]
fn a_control_read_of_disabled_is_off_and_enabled_is_on() {
    let off = live_send_status(None, Some(&trading_control(false)));
    assert_eq!(off.state, LiveSendStateDto::Off);
    assert_eq!(off.reason, None);
    assert_eq!(off.source.as_deref(), Some("TRADING_CONTROL"));
    assert_eq!(off.observed_at_utc.as_deref(), Some("2026-12-09T10:00:00Z"));
    assert_eq!(
        session_status_view(&live_session(), off.state).mode_label,
        "LIVE · 전송 OFF"
    );

    let on = live_send_status(None, Some(&trading_control(true)));
    assert_eq!(on.state, LiveSendStateDto::On);
    assert_eq!(
        session_status_view(&live_session(), on.state).mode_label,
        "LIVE · 전송 ON"
    );
}

#[tokio::test]
async fn bundle_without_control_services_reports_unknown_live_send() {
    let root = LiveOpsTempRoot::new("live-send-unknown");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open db");
    let app = super::super::super::router(owner.handle(), None);
    let (status, body) = post_live_ops(app, b"{}").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["live_send_state"]["state"], "UNKNOWN");
    assert!(body["live_send_state"]["reason"].as_str().is_some());
    assert_eq!(body["live_send_enabled"], false);
    owner.shutdown().expect("shutdown owner");
}

#[test]
fn readiness_fallback_gives_the_roster_and_the_gate_one_answer() {
    let session = live_session();
    let readiness = crate::contracts::TradableReadinessBreakdown {
        execution_state: AutomationSessionState::Running,
        data_ready: true,
        trading_control_active: true,
        transmission_permitted: true,
        order_capable: true,
        active_holding_risk_krw: None,
        can_enter_new_position: true,
        market_condition_satisfied: Some(true),
        recorded_decision_at_utc: None,
        entry_block_reasons: Vec::new(),
        cumulative_entries_used: None,
        cumulative_entry_limit: None,
    };
    let dashboard = super::make_dashboard(&session, readiness.clone());

    let resolved = resolve_live_send(
        live_send_status(None, None),
        Some(&session),
        Some(&readiness),
    );
    assert_eq!(resolved.state, LiveSendStateDto::On);
    assert_eq!(resolved.source.as_deref(), Some("SESSION_READINESS"));
    assert_eq!(resolved.reason, None);

    let roster = build_live_roster(
        std::slice::from_ref(&session),
        &HashMap::new(),
        resolved.state,
    );
    let gate = build_gate_model(Some(&session), Some(&dashboard), None, None, None);
    assert_eq!(roster[0].status_view.mode_label, "LIVE · 전송 ON");
    assert_eq!(gate.cells[0].headline, roster[0].status_view.mode_label);

    // A non-LIVE selection is no evidence about live sending.
    let mock = make_session(
        "sess-mock",
        AutomationSessionMode::Mock,
        AutomationSessionState::Running,
    );
    let unresolved = resolve_live_send(live_send_status(None, None), Some(&mock), Some(&readiness));
    assert_eq!(unresolved.state, LiveSendStateDto::Unknown);
    assert_eq!(unresolved.source, None);
}
