//! Loopback fixtures shared by the private-client tests and by the runtime
//! control-service tests that drive the client against a local socket.

#![expect(
    clippy::unwrap_used,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    reason = "test fixtures fail loudly on malformed literals"
)]

use super::{
    AutomationOrderIdentifier, AutomationOrderKind, AutomationOrderRequest, AutomationSide,
};
use backcraft_contracts::MarketId;
use tokio::io::AsyncReadExt as _;

pub fn intent(side: AutomationSide, order: AutomationOrderKind) -> AutomationOrderRequest {
    AutomationOrderRequest {
        client_identifier: AutomationOrderIdentifier::try_from("automation-wire-1".to_owned())
            .unwrap(),
        market: MarketId::parse_upbit("KRW-BTC").unwrap(),
        side,
        order,
    }
}

pub fn response(identifier: &str, state: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "uuid":"order-wire-1", "identifier":identifier, "side":"bid", "ord_type":"price",
        "price":"100", "state":state, "market":"KRW-BTC", "created_at":"2026-10-14T00:00:00Z",
        "volume":"0.01", "remaining_volume":"0", "reserved_fee":"0.05", "remaining_fee":"0",
        "paid_fee":"0.05", "locked":"0", "executed_volume":"0.01", "trades_count":1,
        "trades":[{"uuid":"trade-wire-1","market":"KRW-BTC","side":"bid","price":"10000",
            "volume":"0.01","funds":"100","created_at":"2026-10-14T00:00:00Z"}]
    }))
    .unwrap()
}

pub async fn read_bounded_request(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut request = Vec::new();
    loop {
        let mut bytes = [0_u8; 2048];
        let count = stream.read(&mut bytes).await.unwrap();
        assert!(count > 0 && request.len() + count <= 16_384);
        request.extend_from_slice(&bytes[..count]);
        if let Some(end) = request.windows(4).position(|chunk| chunk == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..end]).to_lowercase();
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map_or(0, |value| value.parse::<usize>().unwrap());
            if request.len() >= end + 4 + length {
                return request;
            }
        }
    }
}
