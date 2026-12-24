//! Comprehensive tests for Upbit integration modules.

use super::client::UpbitPrivateClient;

#[tokio::test]
async fn test_client_mock_methods() {
    let client = UpbitPrivateClient::new_mock();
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
}
