//! Disabling live order sending through the control service waits for an order
//! POST already admitted by the private client and blocks a new one, proven
//! against a loopback socket.

use crate::contracts::{AutomationOrderKind, AutomationSide, QuoteAmount};
use backcraft_upbit::upbit::client::test_support::{intent, read_bounded_request, response};
use backcraft_upbit::upbit::client::{ClientError, UpbitPrivateClient};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rust_decimal::Decimal;
use std::time::Duration;
use tokio::io::AsyncWriteExt as _;

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one barrier-controlled loopback POST proves real provider lease drain and denial without actual Upbit access"
)]
async fn managed_disable_waits_for_actual_loopback_post_and_blocks_a_new_one() {
    use crate::control_services::LiveOrderControlService;
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::control::ExchangeReadMode;
    use backcraft_upbit::upbit::live_order_control::{
        LiveOrderControlAction, LiveOrderControlRequest, LiveOrderSendGate,
    };
    use std::future::Future as _;
    use std::task::Poll;
    let root = std::env::temp_dir().join(format!(
        "backcraft-http-drain-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let owner = DatabaseOwner::open_with_live_order_control(root.clone(), true).unwrap();
    let (gate, gate_control) = LiveOrderSendGate::new_disabled();
    let gate_control = std::sync::Arc::new(gate_control);
    let service = LiveOrderControlService::new(
        owner.handle(),
        LiveExecutionPolicy::OperatorEnabled,
        Some(std::sync::Arc::clone(&gate_control)),
        ExchangeReadMode::Mock,
    );
    let status = service
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await
        .unwrap();
    let enabled = service
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Enable,
            request_id: Some("held-post-enable".into()),
            expected_sequence: Some(status.sequence),
            expected_epoch: Some(status.boot_epoch),
            confirmation: Some("ENABLE_LIVE_ORDER_SENDING".into()),
        })
        .await
        .unwrap();
    assert!(enabled.live_trading_enabled);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = UpbitPrivateClient::loopback_fixture_with_send_gate(
        &format!("http://{}", listener.local_addr().unwrap()),
        LiveExecutionPolicy::OperatorEnabled,
        gate.clone(),
    )
    .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_bounded_request(&mut socket).await;
        assert!(request.starts_with(b"POST /v1/orders "));
        entered_tx.send(()).unwrap();
        release_rx.await.unwrap();
        let body = response("automation-wire-1", "wait");
        let headers = format!(
            "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        socket.write_all(&body).await.unwrap();
        socket.shutdown().await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err(),
            "OFF allowed a second provider connection"
        );
    });
    let sending_client = client.clone();
    let sending = tokio::spawn(async move {
        sending_client
            .submit_automation_order(&intent(
                AutomationSide::Bid,
                AutomationOrderKind::MarketBuy {
                    budget: QuoteAmount::new(Decimal::new(100, 0)).unwrap(),
                },
            ))
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), entered_rx)
        .await
        .unwrap()
        .unwrap();
    let disabling = service.execute(LiveOrderControlRequest {
        action: LiveOrderControlAction::Disable,
        request_id: Some("held-post-disable".into()),
        expected_sequence: Some(enabled.sequence),
        expected_epoch: Some(enabled.boot_epoch),
        confirmation: None,
    });
    tokio::pin!(disabling);
    assert!(std::future::poll_fn(|cx| Poll::Ready(disabling.as_mut().poll(cx).is_pending())).await);
    assert!(!gate.is_enabled());
    assert!(
        tokio::time::timeout(Duration::from_millis(30), disabling.as_mut())
            .await
            .is_err(),
        "OFF acknowledged before the admitted HTTP send finished"
    );
    let denied = client
        .submit_automation_order(&intent(
            AutomationSide::Bid,
            AutomationOrderKind::MarketBuy {
                budget: QuoteAmount::new(Decimal::new(100, 0)).unwrap(),
            },
        ))
        .await;
    assert!(matches!(denied, Err(ClientError::LiveOrderControlDenied)));
    release_tx.send(()).unwrap();
    assert!(sending.await.unwrap().is_ok());
    let off = tokio::time::timeout(Duration::from_secs(2), disabling)
        .await
        .unwrap()
        .unwrap();
    assert!(!off.live_trading_enabled);
    assert_eq!(
        off.receipt.unwrap().outcome,
        backcraft_upbit::upbit::live_order_control::LiveOrderControlOutcome::Acknowledged
    );
    server.await.unwrap();
    owner.shutdown().unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
