//! Comprehensive tests for Upbit integration modules.

use super::auth::{UpbitCredentials, verify_host_allowlist};
use super::client::{UpbitOrderDetail, UpbitPrivateClient, UpbitTestOrderRequest};
use super::preview::{OrderPreview, OrderPreviewRequest};
use super::reconciliation::{NormalizedOrderState, reconcile_order_detail};
use super::risk::{RiskConfig, RiskGuard};
use chrono::Utc;
use rust_decimal::Decimal;

#[tokio::test]
async fn test_preview_all_order_types() {
    let now = Utc::now();

    // 1. Limit Buy
    let limit_buy = OrderPreview::build(
        OrderPreviewRequest {
            market: "KRW-BTC".into(),
            side: "bid".into(),
            ord_type: "limit".into(),
            price: Some(Decimal::new(90_000_000, 0)),
            volume: Some(Decimal::new(1, 2)), // 0.01 BTC = 900,000 KRW
            current_krw_balance: Some(Decimal::new(1_000_000, 0)),
            current_coin_balance: None,
            stop_price: None,
            max_loss_krw: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(limit_buy.calculated_notional_krw, Decimal::new(900_000, 0));
    assert!(limit_buy.verify_digest().is_ok());

    // 2. Market Buy ('price' type, requires price as KRW total, volume must be None)
    let market_buy = OrderPreview::build(
        OrderPreviewRequest {
            market: "KRW-ETH".into(),
            side: "bid".into(),
            ord_type: "price".into(),
            price: Some(Decimal::new(100_000, 0)), // 100,000 KRW total
            volume: None,
            current_krw_balance: Some(Decimal::new(200_000, 0)),
            current_coin_balance: None,
            stop_price: None,
            max_loss_krw: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(market_buy.calculated_notional_krw, Decimal::new(100_000, 0));
    assert_eq!(market_buy.volume, None);

    // 3. Market Sell ('market' type, requires volume as coin amount, price must be None)
    let market_sell = OrderPreview::build(
        OrderPreviewRequest {
            market: "KRW-XRP".into(),
            side: "ask".into(),
            ord_type: "market".into(),
            price: None,
            volume: Some(Decimal::new(50, 0)), // 50 XRP
            current_krw_balance: None,
            current_coin_balance: Some(Decimal::new(100, 0)),
            stop_price: None,
            max_loss_krw: None,
        },
        now,
    )
    .unwrap();
    assert_eq!(market_sell.price, None);
    assert_eq!(market_sell.volume, Some(Decimal::new(50, 0)));
}

#[tokio::test]
async fn test_risk_guard_violations() {
    let config = RiskConfig {
        max_single_order_krw: Decimal::new(100_000, 0), // 100k ceiling
        ..Default::default()
    };
    let (guard, control) = RiskGuard::new(config);
    let now = Utc::now();

    // Normal passes
    assert!(
        guard
            .validate_order("KRW-BTC", Decimal::new(50_000, 0), now)
            .await
            .is_ok()
    );

    // Exceeds single order limit
    let err = guard
        .validate_order("KRW-BTC", Decimal::new(150_000, 0), now)
        .await;
    assert!(err.is_err());

    // Emergency stop
    let stale_status_revision = guard.control_revision();
    control.trigger_emergency_stop();
    assert!(
        guard
            .validate_order("KRW-BTC", Decimal::new(10_000, 0), now)
            .await
            .is_err()
    );
    assert!(!control.synchronize_order_admission(stale_status_revision, false, false));
    assert!(guard.is_emergency_stopped());
    control.clear_emergency_stop();
    let later = now + chrono::Duration::seconds(5);
    assert!(
        guard
            .validate_order("KRW-BTC", Decimal::new(10_000, 0), later)
            .await
            .is_ok()
    );

    // Canonical KRW altcoin markets pass by default; non-KRW markets fail
    let later_alt = later + chrono::Duration::seconds(5);
    assert!(
        guard
            .validate_order("KRW-SOL", Decimal::new(20_000, 0), later_alt)
            .await
            .is_ok()
    );
    assert!(matches!(
        guard
            .validate_order(
                "USDT-BTC",
                Decimal::new(20_000, 0),
                later_alt + chrono::Duration::seconds(5)
            )
            .await,
        Err(super::risk::RiskError::DisallowedMarket(_))
    ));
}

#[tokio::test]
async fn test_client_mock_methods() {
    let client = UpbitPrivateClient::new_mock();
    assert!(!client.is_live());

    let accounts = client.get_accounts().await.unwrap();
    assert!(accounts.is_empty());

    let chance = client.get_order_chance("KRW-BTC").await.unwrap();
    assert_eq!(chance.bid_fee, Decimal::new(5, 4));

    let order = client.get_order(Some("mock-uuid"), None).await.unwrap();
    assert_eq!(order.state, "done");

    assert!(
        client
            .get_open_orders(None, Some(1), Some(100))
            .await
            .is_ok()
    );
    assert!(
        client
            .get_open_orders(None, Some(0), Some(100))
            .await
            .is_err()
    );
    assert!(
        client
            .get_open_orders(None, Some(1), Some(101))
            .await
            .is_err()
    );
    assert!(
        client
            .get_closed_orders(None, None, None, Some(1_000))
            .await
            .is_ok()
    );
    assert!(
        client
            .get_closed_orders(None, None, None, Some(1_001))
            .await
            .is_err()
    );
    assert!(
        client
            .get_closed_orders(
                None,
                Some("2026-10-01T00:00:00+09:00"),
                Some("2026-10-09T00:00:00+09:00"),
                Some(100),
            )
            .await
            .is_err()
    );

    let test_res = client
        .post_order_test(&UpbitTestOrderRequest {
            market: "KRW-BTC".into(),
            side: "bid".into(),
            ord_type: "limit".into(),
            volume: Some("0.01".into()),
            price: Some("95000000".into()),
            identifier: Some("id-test".into()),
        })
        .await
        .unwrap();
    assert_eq!(test_res.status, "MOCK_TEST_ONLY");
    assert!(!test_res.test_order_acknowledged);
}

#[tokio::test]
async fn test_auth_and_reconciliation() {
    let creds = UpbitCredentials::new("acc-test".into(), "sec-test".into());
    assert_eq!(creds.access_key(), "acc-test");
    assert!(verify_host_allowlist("https://api.upbit.com/v1/accounts").is_ok());
    assert!(verify_host_allowlist("https://evil.com").is_err());

    let detail = UpbitOrderDetail {
        uuid: "test-uuid-reconcile".into(),
        identifier: None,
        side: "bid".into(),
        ord_type: "limit".into(),
        price: Some(Decimal::new(95_000_000, 0)),
        state: "done".into(),
        market: "KRW-BTC".into(),
        created_at: "2026-10-12T00:00:00Z".into(),
        volume: Some(Decimal::new(1, 2)),
        remaining_volume: Some(Decimal::ZERO),
        reserved_fee: None,
        remaining_fee: None,
        paid_fee: Some(Decimal::new(475, 0)),
        locked: None,
        executed_volume: Some(Decimal::new(1, 2)),
        trades_count: Some(1),
        trades: vec![],
    };

    let report = reconcile_order_detail(Decimal::new(1, 2), &detail);
    assert_eq!(report.normalized_state, NormalizedOrderState::Filled);
    assert_eq!(report.executed_volume, Decimal::new(1, 2));
}

#[tokio::test]
async fn test_venue_adapter_neutral_conversions_preserve_exact_fields() {
    use crate::upbit::client::{ClientError, UpbitAccountBalance};
    use backcraft_contracts::MarketId;
    use backcraft_contracts::venue::{
        VenueAccountBalance, VenueClientError, VenueOrderChance, VenueOrderDetail,
    };
    use backcraft_engine::automation::VenueAdapter;

    let client = UpbitPrivateClient::new_mock();
    let adapter: &dyn VenueAdapter = &client;
    assert!(!adapter.is_live());
    assert_eq!(adapter.account_identity(), "mock:upbit-default");
    assert!(adapter.account_balances().await.unwrap().is_empty());

    let market = MarketId::parse_upbit("KRW-BTC").unwrap();
    let chance: VenueOrderChance = adapter.order_chance(&market).await.unwrap();
    assert_eq!(chance.bid_fee, Decimal::new(5, 4));
    assert_eq!(chance.ask_fee, Decimal::new(5, 4));

    let upbit_balance = UpbitAccountBalance {
        currency: "BTC".into(),
        balance: Decimal::new(123_456_789, 8),
        locked: Decimal::new(5, 4),
        avg_buy_price: Decimal::from(95_000_000),
        avg_buy_price_modified: true,
        unit_currency: "KRW".into(),
    };
    let venue_balance: VenueAccountBalance = upbit_balance.clone().into();
    let back_balance: UpbitAccountBalance = venue_balance.clone().into();
    assert_eq!(venue_balance.balance, Decimal::new(123_456_789, 8));
    assert_eq!(back_balance.balance, upbit_balance.balance);
    assert_eq!(back_balance.locked, upbit_balance.locked);
    assert_eq!(back_balance.avg_buy_price, upbit_balance.avg_buy_price);
    assert_eq!(
        back_balance.avg_buy_price_modified,
        upbit_balance.avg_buy_price_modified
    );

    let upbit_detail = UpbitOrderDetail {
        uuid: "neutral-roundtrip-uuid".into(),
        identifier: Some("id-neutral-1".into()),
        side: "bid".into(),
        ord_type: "limit".into(),
        price: Some(Decimal::from(100_000)),
        state: "done".into(),
        market: "KRW-BTC".into(),
        created_at: "2026-10-12T00:00:00Z".into(),
        volume: Some(Decimal::new(1, 2)),
        remaining_volume: Some(Decimal::ZERO),
        reserved_fee: Some(Decimal::from(5)),
        remaining_fee: Some(Decimal::ZERO),
        paid_fee: Some(Decimal::from(5)),
        locked: Some(Decimal::ZERO),
        executed_volume: Some(Decimal::new(1, 2)),
        trades_count: Some(1),
        trades: vec![serde_json::json!({"uuid": "t1"})],
    };
    let venue_detail: VenueOrderDetail = upbit_detail.clone().into();
    let back_detail: UpbitOrderDetail = venue_detail.clone().into();
    assert_eq!(venue_detail.uuid, upbit_detail.uuid);
    assert_eq!(venue_detail.identifier, upbit_detail.identifier);
    assert_eq!(back_detail.executed_volume, upbit_detail.executed_volume);
    assert_eq!(back_detail.paid_fee, upbit_detail.paid_fee);
    assert_eq!(back_detail.trades, upbit_detail.trades);

    let err: VenueClientError = ClientError::RateLimited {
        retry_after_seconds: 42,
    }
    .into();
    assert!(matches!(
        err,
        VenueClientError::RateLimited {
            retry_after_seconds: 42
        }
    ));
}
