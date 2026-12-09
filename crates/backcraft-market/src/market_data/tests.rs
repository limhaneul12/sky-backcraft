use super::*;
use backcraft_contracts::CandleInterval;

/// `SYNTHETIC_TEST_ONLY` fixture in `Upbit` wire shape; newest candle
/// first, still forming at `04:30Z` (its close is `05:00Z`).
const SYNTHETIC_WIRE: &str = r#"[
    {"market":"KRW-BTC","candle_date_time_utc":"2026-09-26T04:00:00","candle_date_time_kst":"2026-09-26T13:00:00","opening_price":160000000,"high_price":160100000,"low_price":159900000,"trade_price":160050000,"candle_acc_trade_price":123.45,"candle_acc_trade_volume":0.771,"unit":60},
    {"market":"KRW-BTC","candle_date_time_utc":"2026-09-26T03:00:00","candle_date_time_kst":"2026-09-26T12:00:00","opening_price":159000000,"high_price":160200000,"low_price":158800000,"trade_price":160000000,"candle_acc_trade_price":456.78,"candle_acc_trade_volume":2.85,"unit":60}
]"#;

#[test]
fn completed_boundary_is_close_time_inclusive() -> Result<(), LabError> {
    let market = MarketId::parse_upbit("KRW-BTC")?;
    // Exactly at close: the [04:00, 05:00) candle is completed.
    let at_close = UtcTimestamp::parse_rfc3339("2026-09-26T05:00:00Z")?;
    let records = decode_candles(
        SYNTHETIC_WIRE.as_bytes(),
        &market,
        CandleInterval::H1,
        at_close,
    )?;
    assert_eq!(records.len(), 2);
    assert!(records[0].completed);
    assert_eq!(
        records[0].close_time_utc.to_rfc3339(),
        "2026-09-26T05:00:00Z"
    );
    assert_eq!(records[0].close.get().to_string(), "160050000");
    // One second before close: newest candle is still forming.
    let before_close = UtcTimestamp::parse_rfc3339("2026-09-26T04:59:59Z")?;
    let records = decode_candles(
        SYNTHETIC_WIRE.as_bytes(),
        &market,
        CandleInterval::H1,
        before_close,
    )?;
    assert!(!records[0].completed);
    assert!(records[1].completed);
    Ok(())
}

#[tokio::test]
async fn shared_probe_admission_rejects_without_queueing() -> Result<(), LabError> {
    let client = UpbitClient::new("backcraft-market-test")?;
    let clone = client.clone();
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let mut in_flight = client.next_probe.lock().await;
    assert!(matches!(
        clone
            .request_probe_page(&market, CandleInterval::H1, ProbeCount::default())
            .await,
        Err(LabError::CapacityExceeded(_))
    ));
    *in_flight = Instant::now() + Duration::from_secs(60);
    drop(in_flight);
    assert!(matches!(
        clone
            .request_probe_page(&market, CandleInterval::H1, ProbeCount::default())
            .await,
        Err(LabError::RateLimited(_))
    ));
    Ok(())
}

/// The probe slot stays reserved from the request until the page has been
/// consumed: a second probe meanwhile is refused as in flight, not as paced.
#[tokio::test]
async fn probe_page_holds_the_slot_until_consumed() -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        let mut request = [0_u8; 4096];
        let _ = socket.read(&mut request).await?;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n[]")
            .await?;
        Ok::<_, std::io::Error>(())
    });
    let client = UpbitClient::synthetic_local(&format!("http://{address}"))?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let page = client
        .request_probe_page(&market, CandleInterval::H1, ProbeCount::default())
        .await?;
    server.await??;
    assert!(matches!(
        client
            .request_probe_page(&market, CandleInterval::H1, ProbeCount::default())
            .await,
        Err(LabError::CapacityExceeded(_))
    ));
    let body = page
        .consume(async |response, _| {
            assert!(matches!(
                client
                    .request_probe_page(&market, CandleInterval::H1, ProbeCount::default())
                    .await,
                Err(LabError::CapacityExceeded(_))
            ));
            response.body
        })
        .await;
    assert_eq!(body, b"[]");
    assert!(client.next_probe.try_lock().is_ok());
    Ok(())
}

/// The test-support constructor accepts only plain HTTP to a literal loopback
/// IP; every other form, including names that resolve through DNS, is refused.
#[test]
fn synthetic_local_accepts_only_literal_loopback_http() {
    for accepted in [
        "http://127.0.0.1:8080",
        "http://127.0.0.1:8080/",
        "http://127.0.0.1",
        "http://[::1]:8080",
    ] {
        assert!(UpbitClient::synthetic_local(accepted).is_ok(), "{accepted}");
    }
    for rejected in [
        "http://localhost:8080",
        "http://localhost.:8080",
        "https://127.0.0.1:8080",
        "http://10.0.0.1:8080",
        "http://127.0.0.2:8080",
        "http://0.0.0.0:8080",
        "http://api.upbit.com",
        "http://user@127.0.0.1:8080",
        "http://user:secret@127.0.0.1:8080",
        "http://127.0.0.1:8080/v1",
        "http://127.0.0.1:8080/?market=KRW-BTC",
        "http://127.0.0.1:8080/#fragment",
        "http://[::2]:8080",
        "ftp://127.0.0.1",
        "127.0.0.1:8080",
        "",
    ] {
        assert!(
            matches!(
                UpbitClient::synthetic_local(rejected),
                Err(LabError::InvalidConfig(_))
            ),
            "{rejected}"
        );
    }
}

/// Serve one response whose body is `body_len` bytes, then close.
async fn serve_body_once(
    body_len: usize,
) -> std::io::Result<(
    std::net::SocketAddr,
    tokio::task::JoinHandle<std::io::Result<()>>,
)> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        let mut request = [0_u8; 4096];
        let _ = socket.read(&mut request).await?;
        let header =
            format!("HTTP/1.1 200 OK\r\ncontent-length: {body_len}\r\nconnection: close\r\n\r\n");
        socket.write_all(header.as_bytes()).await?;
        socket.write_all(&vec![b' '; body_len]).await?;
        Ok(())
    });
    Ok((address, server))
}

/// The receive ceiling is exact: a body of exactly `MAX_RESPONSE_BYTES` is
/// read whole, one byte more is refused before it is buffered.
#[tokio::test]
async fn probe_body_ceiling_is_exact() -> Result<(), Box<dyn std::error::Error>> {
    let market = MarketId::parse_upbit("KRW-BTC")?;

    let (address, server) = serve_body_once(MAX_RESPONSE_BYTES).await?;
    let client = UpbitClient::synthetic_local(&format!("http://{address}"))?;
    let length = client
        .request_probe_page(&market, CandleInterval::H1, ProbeCount::default())
        .await?
        .consume(async |response, _| response.body.len())
        .await;
    server.await??;
    assert_eq!(length, MAX_RESPONSE_BYTES);

    let (address, server) = serve_body_once(MAX_RESPONSE_BYTES + 1).await?;
    let client = UpbitClient::synthetic_local(&format!("http://{address}"))?;
    let refused = client
        .request_probe_page(&market, CandleInterval::H1, ProbeCount::default())
        .await;
    assert!(matches!(refused, Err(LabError::CapacityExceeded(_))));
    // The client stops reading at the ceiling, so the server may see a reset.
    let _ = server.await?;
    Ok(())
}
