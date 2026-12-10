//! Trading-control journeys through the service and the database owner:
//! fail-closed durable transitions, emergency replies and approval in the
//! isolated mock.

use crate::control_services::TradingControlService;
use backcraft_upbit::upbit::control::{
    ExchangeReadMode, TradingControlAction, TradingControlDeniedCode, TradingControlOutcome,
    TradingControlRequest, TradingControlState,
};
use backcraft_upbit::upbit::preview::{OrderPreview, OrderPreviewRequest};
use backcraft_upbit::upbit::risk::{RiskConfig, RiskGuard};
use chrono::Utc;
use rust_decimal::Decimal;

fn control_request(
    action: TradingControlAction,
    request_id: &str,
    expected_sequence: u64,
    approval_token: Option<&str>,
) -> TradingControlRequest {
    TradingControlRequest {
        action,
        request_id: Some(request_id.to_owned()),
        expected_sequence: Some(expected_sequence),
        approval_token: approval_token.map(str::to_owned),
    }
}

fn control_status_request() -> TradingControlRequest {
    TradingControlRequest {
        action: TradingControlAction::Status,
        request_id: None,
        expected_sequence: None,
        approval_token: None,
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one durable control journey covers config denial, stale CAS, idempotency and reopen"
)]
fn trading_control_is_fail_closed_durable_and_idempotent() -> Result<(), Box<dyn std::error::Error>>
{
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("backcraft-control-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let (risk, risk_control) = RiskGuard::new(RiskConfig::default());
    let risk_control = std::sync::Arc::new(risk_control);
    let service = TradingControlService::production(
        owner.handle(),
        std::sync::Arc::clone(&risk_control),
        ExchangeReadMode::Mock,
    );
    runtime.block_on(async {
        let initial = service.execute(control_status_request()).await?;
        assert_eq!(initial.state, TradingControlState::DisabledByConfig);
        assert!(!initial.live_trading_enabled);
        assert!(initial.order_admission_blocked);
        assert_eq!(initial.sequence, 0);

        let stale_emergency = service
            .execute(control_request(
                TradingControlAction::EmergencyStop,
                "control-stale-emergency",
                99,
                None,
            ))
            .await;
        assert!(matches!(
            stale_emergency,
            Err(crate::contracts::LabError::Conflict(_))
        ));
        let after_stale = service.execute(control_status_request()).await?;
        assert_eq!(after_stale.state, TradingControlState::DisabledByConfig);
        assert!(after_stale.order_admission_blocked);
        assert!(!after_stale.emergency_latched);
        // A rejected stale emergency restores the durable user latch. LIVE-off
        // stays in the effect gate, rather than pausing credential-free MOCK.
        assert!(risk.with_order_admission(|| Ok(())).is_ok());

        let denied = service
            .execute(control_request(
                TradingControlAction::Start,
                "control-start-denied",
                0,
                Some("forged-local-approval"),
            ))
            .await?;
        assert_eq!(denied.state, TradingControlState::DisabledByConfig);
        assert_eq!(
            denied.denied_code,
            Some(TradingControlDeniedCode::LiveTradingDisabled)
        );
        assert_eq!(denied.sequence, 0);
        let replay = service
            .execute(control_request(
                TradingControlAction::Start,
                "control-start-denied",
                0,
                Some("different-forged-token"),
            ))
            .await?;
        assert_eq!(replay.receipt, denied.receipt);

        let emergency = service
            .execute(control_request(
                TradingControlAction::EmergencyStop,
                "control-emergency",
                0,
                None,
            ))
            .await?;
        assert_eq!(emergency.state, TradingControlState::EmergencyStopActive);
        assert_eq!(emergency.sequence, 1);
        assert!(emergency.emergency_latched);
        assert!(risk.is_emergency_stopped());

        let stale = service
            .execute(control_request(
                TradingControlAction::Pause,
                "control-stale",
                0,
                None,
            ))
            .await;
        assert!(matches!(
            stale,
            Err(crate::contracts::LabError::Conflict(_))
        ));
        Ok::<(), crate::contracts::LabError>(())
    })?;
    owner.shutdown()?;

    let reopened = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let (reopened_risk, reopened_risk_control) = RiskGuard::new(RiskConfig::default());
    let reopened_risk_control = std::sync::Arc::new(reopened_risk_control);
    let reopened_service = TradingControlService::production(
        reopened.handle(),
        std::sync::Arc::clone(&reopened_risk_control),
        ExchangeReadMode::Mock,
    );
    runtime.block_on(async {
        let status = reopened_service.execute(control_status_request()).await?;
        assert_eq!(status.state, TradingControlState::EmergencyStopActive);
        assert_eq!(status.sequence, 1);
        assert!(status.emergency_latched);
        assert!(reopened_risk.is_emergency_stopped());
        Ok::<(), crate::contracts::LabError>(())
    })?;
    reopened.shutdown()?;
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn cancelled_emergency_reply_still_commits_and_blocks_execution()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-control-cancel-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let database = owner.handle();
    let (risk, risk_control) = RiskGuard::new(RiskConfig::default());
    let risk_control = std::sync::Arc::new(risk_control);
    let service = TradingControlService::production(
        database.clone(),
        std::sync::Arc::clone(&risk_control),
        ExchangeReadMode::Mock,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        service.synchronize_from_storage().await?;
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
        let blocked_database = database.clone();
        let blocker = tokio::spawn(async move {
            blocked_database
                .call("control_cancel_test_blocker", move |_store| {
                    started_tx.send(()).map_err(|()| {
                        crate::contracts::LabError::Internal(
                            "control cancel test start receiver closed".into(),
                        )
                    })?;
                    release_rx
                        .recv()
                        .map_err(|error| crate::contracts::LabError::Internal(error.to_string()))?;
                    Ok(())
                })
                .await
        });
        started_rx.await?;

        let emergency_service = service.clone();
        let emergency = tokio::spawn(async move {
            emergency_service
                .execute(control_request(
                    TradingControlAction::EmergencyStop,
                    "cancelled-emergency",
                    0,
                    None,
                ))
                .await
        });
        tokio::task::yield_now().await;
        assert!(risk.is_emergency_stopped());
        emergency.abort();
        release_tx.send(())?;
        blocker.await??;

        let status = service.execute(control_status_request()).await?;
        assert_eq!(status.state, TradingControlState::EmergencyStopActive);
        assert_eq!(status.sequence, 1);
        assert!(status.emergency_latched);
        assert!(risk.is_emergency_stopped());

        let preview = OrderPreview::build(
            OrderPreviewRequest {
                market: "KRW-BTC".into(),
                side: "bid".into(),
                ord_type: "limit".into(),
                price: Some(Decimal::new(90_000_000, 0)),
                volume: Some(Decimal::new(1, 4)),
                current_krw_balance: None,
                current_coin_balance: None,
                stop_price: None,
                max_loss_krw: None,
            },
            Utc::now(),
        )
        .map_err(|error| crate::contracts::LabError::InvalidConfig(error.to_string()))?;
        let risk_outcome = risk
            .validate_order(&preview.market, preview.calculated_notional_krw, Utc::now())
            .await;
        assert!(matches!(
            risk_outcome,
            Err(backcraft_upbit::upbit::risk::RiskError::EmergencyStopActive)
        ));
        Ok::<(), Box<dyn std::error::Error>>(())
    })?;
    owner.shutdown()?;
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one control journey verifies approval, transitions, stale replay and execution gating"
)]
fn isolated_mock_control_exercises_approval_and_transitions()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-control-mock-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let (risk, risk_control) = RiskGuard::new(RiskConfig::default());
    let risk_control = std::sync::Arc::new(risk_control);
    let service = TradingControlService::isolated_mock_enabled(
        owner.handle(),
        std::sync::Arc::clone(&risk_control),
        "trusted-test-approval".into(),
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let denied = service
            .execute(control_request(
                TradingControlAction::Start,
                "mock-start-denied",
                0,
                Some("forged"),
            ))
            .await?;
        assert_eq!(
            denied.denied_code,
            Some(TradingControlDeniedCode::ApprovalRequired)
        );

        let running = service
            .execute(control_request(
                TradingControlAction::Start,
                "mock-start",
                0,
                Some("trusted-test-approval"),
            ))
            .await?;
        assert_eq!(running.state, TradingControlState::Running);
        assert_eq!(
            running.receipt.as_ref().map(|receipt| receipt.outcome),
            Some(TradingControlOutcome::Acknowledged)
        );

        let paused = service
            .execute(control_request(
                TradingControlAction::Pause,
                "mock-pause",
                1,
                None,
            ))
            .await?;
        assert_eq!(paused.state, TradingControlState::Paused);
        assert!(paused.order_admission_blocked);

        let resumed = service
            .execute(control_request(
                TradingControlAction::Resume,
                "mock-resume",
                2,
                Some("trusted-test-approval"),
            ))
            .await?;
        assert_eq!(resumed.state, TradingControlState::Running);
        assert_eq!(resumed.sequence, 3);

        let emergency = service
            .execute(control_request(
                TradingControlAction::EmergencyStop,
                "mock-emergency",
                3,
                None,
            ))
            .await?;
        assert_eq!(emergency.state, TradingControlState::EmergencyStopActive);
        assert_eq!(emergency.sequence, 4);

        let old_start_replay = service
            .execute(control_request(
                TradingControlAction::Start,
                "mock-start",
                0,
                Some("trusted-test-approval"),
            ))
            .await?;
        assert_eq!(
            old_start_replay.state,
            TradingControlState::EmergencyStopActive
        );
        assert_eq!(old_start_replay.sequence, 4);
        assert_eq!(
            old_start_replay
                .receipt
                .as_ref()
                .map(|receipt| receipt.sequence),
            Some(1)
        );
        assert!(risk.is_emergency_stopped());

        let preview = OrderPreview::build(
            OrderPreviewRequest {
                market: "KRW-BTC".into(),
                side: "bid".into(),
                ord_type: "limit".into(),
                price: Some(Decimal::new(90_000_000, 0)),
                volume: Some(Decimal::new(1, 4)),
                current_krw_balance: None,
                current_coin_balance: None,
                stop_price: None,
                max_loss_krw: None,
            },
            Utc::now(),
        )
        .map_err(|error| crate::contracts::LabError::InvalidConfig(error.to_string()))?;
        let risk_outcome = risk
            .validate_order(&preview.market, preview.calculated_notional_krw, Utc::now())
            .await;
        assert!(matches!(
            risk_outcome,
            Err(backcraft_upbit::upbit::risk::RiskError::EmergencyStopActive)
        ));
        Ok::<(), crate::contracts::LabError>(())
    })?;
    owner.shutdown()?;
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn refusal_code<T>(
    result: Result<T, crate::contracts::LabError>,
) -> Option<crate::contracts::RefusalReasonCode> {
    result
        .err()
        .and_then(|error| error.actionable_hint().reason_code)
}

/// The operator clears a latched emergency stop: refused while not latched or
/// on a stale sequence; cleared, trading stays PAUSED with admission blocked
/// and live sending OFF, with a durable receipt; a restart keeps it so; a new
/// emergency stop latches again.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one journey covers the clear's refusals, effect, restart and re-latch"
)]
fn an_operator_clear_leaves_trading_paused_with_sending_off_across_a_restart()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::RefusalReasonCode;
    use crate::control_services::{
        ApprovalEvidence, LiveOrderControlService, OperatorApprovalIssuer,
    };
    use backcraft_upbit::upbit::control::EmergencyStopClearRequest;
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
    use backcraft_upbit::upbit::live_order_control::{
        LiveOrderControlAction, LiveOrderControlRequest, LiveOrderSendGate,
    };
    let approval = || {
        OperatorApprovalIssuer::claim().map(|issuer| issuer.approve(ApprovalEvidence::DesktopGate))
    };
    let clear = |request_id: &str, expected_sequence: u64| EmergencyStopClearRequest {
        request_id: request_id.into(),
        expected_sequence,
        reason: "venue checked by hand".into(),
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "spot-lab-control-clear-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open_with_live_order_control(
        root.clone(),
        true,
    )?;
    let (gate, gate_control) = LiveOrderSendGate::new_disabled();
    let gate_control = std::sync::Arc::new(gate_control);
    let live_orders = LiveOrderControlService::new(
        owner.handle(),
        LiveExecutionPolicy::OperatorEnabled,
        Some(std::sync::Arc::clone(&gate_control)),
        ExchangeReadMode::Mock,
    );
    let (risk, risk_control) = RiskGuard::new(RiskConfig::default());
    let service = TradingControlService::isolated_mock_enabled(
        owner.handle(),
        std::sync::Arc::new(risk_control),
        "trusted-test-approval".into(),
    )
    .with_live_order_send_control(std::sync::Arc::clone(&gate_control));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        service
            .execute(control_request(
                TradingControlAction::Start,
                "clear-start",
                0,
                Some("trusted-test-approval"),
            ))
            .await?;
        assert_eq!(
            refusal_code(
                service
                    .clear_emergency_stop(clear("clear-unlatched", 1), approval()?)
                    .await
            ),
            Some(RefusalReasonCode::EmergencyNotLatched)
        );
        let latched = service
            .execute(control_request(
                TradingControlAction::EmergencyStop,
                "clear-emergency",
                1,
                None,
            ))
            .await?;
        assert!(latched.emergency_latched && risk.is_emergency_stopped());
        let status = live_orders
            .execute(LiveOrderControlRequest {
                action: LiveOrderControlAction::Status,
                request_id: None,
                expected_sequence: None,
                expected_epoch: None,
                confirmation: None,
            })
            .await?;
        let enabled = live_orders
            .execute(LiveOrderControlRequest {
                action: LiveOrderControlAction::Enable,
                request_id: Some("clear-send-enable".into()),
                expected_sequence: Some(status.sequence),
                expected_epoch: Some(status.boot_epoch),
                confirmation: Some("ENABLE_LIVE_ORDER_SENDING".into()),
            })
            .await?;
        assert!(enabled.live_trading_enabled && gate.is_enabled());

        assert_eq!(
            refusal_code(
                service
                    .clear_emergency_stop(clear("clear-stale", 1), approval()?)
                    .await
            ),
            Some(RefusalReasonCode::TradingControlSequenceConflict)
        );
        assert!(risk.is_emergency_stopped() && gate.is_enabled());

        let cleared = service
            .clear_emergency_stop(clear("clear-latch", latched.sequence), approval()?)
            .await?;
        assert!(!cleared.replayed);
        assert_eq!(cleared.status.state, TradingControlState::Paused);
        assert!(cleared.status.order_admission_blocked && !cleared.status.emergency_latched);
        assert_eq!(cleared.receipt.reason, "venue checked by hand");
        assert_eq!(cleared.receipt.approval_evidence, "OPERATOR_APPROVAL");
        assert!(!risk.is_emergency_stopped());
        assert!(risk.with_order_admission(|| Ok(())).is_err());
        assert!(!gate.is_enabled());
        let durable_send = owner
            .handle()
            .call("clear-send-readback", |store| {
                store.live_order_control_snapshot()
            })
            .await?;
        assert!(!durable_send.live_trading_enabled);

        let replayed = service
            .clear_emergency_stop(clear("clear-latch", latched.sequence), approval()?)
            .await?;
        assert!(replayed.replayed);
        assert_eq!(replayed.receipt, cleared.receipt);
        Ok::<(), Box<dyn std::error::Error>>(())
    })?;
    owner.shutdown()?;

    let reopened = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let (reopened_risk, reopened_risk_control) = RiskGuard::new(RiskConfig::default());
    let reopened_service = TradingControlService::isolated_mock_enabled(
        reopened.handle(),
        std::sync::Arc::new(reopened_risk_control),
        "trusted-test-approval".into(),
    );
    runtime.block_on(async {
        reopened_service.synchronize_from_storage().await?;
        let status = reopened_service.execute(control_status_request()).await?;
        assert_eq!(status.state, TradingControlState::Paused);
        assert!(status.order_admission_blocked && !status.emergency_latched);
        assert!(!reopened_risk.is_emergency_stopped());
        assert!(reopened_risk.with_order_admission(|| Ok(())).is_err());

        let again = reopened_service
            .execute(control_request(
                TradingControlAction::EmergencyStop,
                "clear-emergency-again",
                status.sequence,
                None,
            ))
            .await?;
        assert_eq!(again.state, TradingControlState::EmergencyStopActive);
        assert!(again.emergency_latched && reopened_risk.is_emergency_stopped());
        Ok::<(), Box<dyn std::error::Error>>(())
    })?;
    reopened.shutdown()?;
    std::fs::remove_dir_all(root)?;
    Ok(())
}
