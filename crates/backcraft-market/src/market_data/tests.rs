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

/// Serve one HTTP response with custom status and body, returning the raw request line.
async fn serve_http_once(
    status_line: &'static str,
    extra_headers: &'static str,
    body: &'static [u8],
) -> std::io::Result<(
    std::net::SocketAddr,
    tokio::task::JoinHandle<std::io::Result<String>>,
)> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        let mut request = [0_u8; 4096];
        let n = socket.read(&mut request).await?;
        let request_text = String::from_utf8_lossy(&request[..n]).into_owned();
        let request_line = request_text.lines().next().unwrap_or_default().to_owned();
        let header = format!(
            "HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\n{extra_headers}content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(header.as_bytes()).await?;
        socket.write_all(body).await?;
        Ok(request_line)
    });
    Ok((address, server))
}

#[tokio::test]
async fn fetch_orderbooks_loopback_decodes_exact_decimals_and_validates_inputs()
-> Result<(), Box<dyn std::error::Error>> {
    use rust_decimal::Decimal;
    use std::str::FromStr;

    const BODY: &[u8] = br#"[
        {
            "market": "KRW-BTC",
            "timestamp": 1797325200123,
            "total_ask_size": 10,
            "total_bid_size": 15,
            "orderbook_units": [
                {"ask_price": 100050000, "bid_price": 99950000, "ask_size": 2, "bid_size": 3},
                {"ask_price": 100150000, "bid_price": 99850000, "ask_size": 8, "bid_size": 12}
            ]
        },
        {
            "market": "KRW-ETH",
            "timestamp": 1797325200456,
            "total_ask_size": 50,
            "total_bid_size": 50,
            "orderbook_units": [
                {"ask_price": 4002000, "bid_price": 3998000, "ask_size": 25, "bid_size": 25}
            ]
        }
    ]"#;

    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let eth = MarketId::parse_upbit("KRW-ETH")?;
    let (address, server) = serve_http_once("200 OK", "", BODY).await?;
    let client = UpbitClient::synthetic_local(&format!("http://{address}"))?;

    // Empty and duplicate market slices fail closed before sending HTTP.
    assert!(matches!(
        client.fetch_orderbooks(&[]).await,
        Err(LabError::InvalidConfig(_))
    ));
    assert!(matches!(
        client.fetch_orderbooks(&[btc.clone(), btc.clone()]).await,
        Err(LabError::InvalidConfig(_))
    ));

    let snapshots = client.fetch_orderbooks(&[btc.clone(), eth.clone()]).await?;
    let request_line = server.await??;
    assert_eq!(
        request_line,
        "GET /v1/orderbook?markets=KRW-BTC,KRW-ETH HTTP/1.1"
    );
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0].market, btc);
    assert_eq!(snapshots[0].origin, MarketDataOrigin::SyntheticTestOnly);
    assert_eq!(snapshots[0].spread_bps.get(), Decimal::from_str("10")?);
    assert_eq!(
        snapshots[0]
            .imbalance_ratio
            .map(backcraft_contracts::SignedAmount::get),
        Some(Decimal::from_str("0.2")?)
    );
    assert_eq!(snapshots[1].market, eth);
    assert_eq!(
        snapshots[1].mid_price_krw.get(),
        Decimal::from_str("4000000")?
    );
    assert_eq!(snapshots[1].spread_bps.get(), Decimal::from_str("10")?);
    Ok(())
}

#[tokio::test]
async fn fetch_trade_ticks_loopback_decodes_newest_first_and_handles_rate_limit()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_contracts::{TradeChange, TradeSide};
    use rust_decimal::Decimal;
    use std::str::FromStr;

    const BODY: &[u8] = br#"[
        {
            "market": "KRW-BTC",
            "timestamp": 1797325201000,
            "trade_price": 99900000,
            "trade_volume": 0.25,
            "prev_closing_price": 100000000,
            "change_price": -100000,
            "ask_bid": "ASK",
            "sequential_id": 5001
        },
        {
            "market": "KRW-BTC",
            "timestamp": 1797325202000,
            "trade_price": 100200000,
            "trade_volume": 0.5,
            "prev_closing_price": 100000000,
            "change_price": 200000,
            "ask_bid": "BID",
            "sequential_id": 5002
        }
    ]"#;

    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let (address, server) = serve_http_once("200 OK", "", BODY).await?;
    let client = UpbitClient::synthetic_local(&format!("http://{address}"))?;

    // Out-of-bounds count fails closed before hitting the network.
    assert!(matches!(
        client.fetch_trade_ticks(&btc, 0).await,
        Err(LabError::InvalidConfig(_))
    ));
    assert!(matches!(
        client.fetch_trade_ticks(&btc, 201).await,
        Err(LabError::InvalidConfig(_))
    ));

    let ticks = client.fetch_trade_ticks(&btc, 2).await?;
    let request_line = server.await??;
    assert_eq!(
        request_line,
        "GET /v1/trades/ticks?market=KRW-BTC&count=2 HTTP/1.1"
    );
    assert_eq!(ticks.len(), 2);
    assert_eq!(ticks[0].sequential_id, 5002);
    assert_eq!(ticks[0].ask_bid, TradeSide::Bid);
    assert_eq!(ticks[0].change, TradeChange::Rise);
    assert_eq!(ticks[0].notional_krw.get(), Decimal::from_str("50100000")?);
    assert_eq!(ticks[0].origin, MarketDataOrigin::SyntheticTestOnly);
    assert_eq!(ticks[1].sequential_id, 5001);
    assert_eq!(ticks[1].ask_bid, TradeSide::Ask);
    assert_eq!(ticks[1].change, TradeChange::Fall);
    assert_eq!(ticks[1].change_price.get(), Decimal::from_str("-100000")?);

    // HTTP 429 maps to LabError::RateLimited and triggers the shared 1s cooldown.
    let (rl_addr, rl_server) = serve_http_once(
        "429 Too Many Requests",
        "Remaining-Req: group=market; min=599; sec=0\r\n",
        b"{\"error\":{\"name\":\"too_many_requests\"}}",
    )
    .await?;
    let rl_client = UpbitClient::synthetic_local(&format!("http://{rl_addr}"))?;
    let before = Instant::now();
    let err = rl_client.fetch_trade_ticks(&btc, 1).await;
    let _ = rl_server.await??;
    assert!(matches!(err, Err(LabError::RateLimited(_))));
    let next_allowed = *rl_client.next_probe.lock().await;
    assert!(next_allowed >= before + Duration::from_millis(900));
    Ok(())
}

#[tokio::test]
async fn fetch_krw_market_catalog_details_loopback_decodes_full_krw_universe()
-> Result<(), Box<dyn std::error::Error>> {
    const BODY: &str = r#"[
        {
            "market": "BTC-ETH",
            "korean_name": "이더리움",
            "english_name": "Ethereum"
        },
        {
            "market": "KRW-SOL",
            "korean_name": "솔라나",
            "english_name": "Solana",
            "market_event": {
                "warning": false,
                "caution": {
                    "PRICE_FLUCTUATIONS": true
                }
            }
        },
        {
            "market": "KRW-DOGE",
            "korean_name": "도지코인",
            "english_name": "Dogecoin",
            "market_warning": "CAUTION"
        }
    ]"#;

    let (address, server) = serve_http_once("200 OK", "", BODY.as_bytes()).await?;
    let client = UpbitClient::synthetic_local(&format!("http://{address}"))?;
    let (entries, _observed_at) = client.fetch_krw_market_catalog_details().await?;
    let request_line = server.await??;
    assert_eq!(request_line, "GET /v1/market/all?isDetails=true HTTP/1.1");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].market.code(), "KRW-DOGE");
    assert!(entries[0].investment_warning);
    assert_eq!(entries[1].market.code(), "KRW-SOL");
    assert!(!entries[1].investment_warning);
    assert!(entries[1].caution.price_fluctuations);
    Ok(())
}

#[tokio::test]
async fn fetch_orderbook_instruments_loopback_decodes_exact_ticks_and_validates_inputs()
-> Result<(), Box<dyn std::error::Error>> {
    use rust_decimal::Decimal;
    use std::str::FromStr;

    const BODY: &[u8] = br#"[
        {
            "market": "KRW-SOL",
            "quote_currency": "KRW",
            "tick_size": "100",
            "supported_levels": ["0", "1000"]
        },
        {
            "market": "KRW-DOGE",
            "quote_currency": "KRW",
            "tick_size": 0.1,
            "supported_levels": [0, 1]
        }
    ]"#;

    let sol = MarketId::parse_upbit("KRW-SOL")?;
    let doge = MarketId::parse_upbit("KRW-DOGE")?;
    let (address, server) = serve_http_once("200 OK", "", BODY).await?;
    let client = UpbitClient::synthetic_local(&format!("http://{address}"))?;

    assert!(matches!(
        client.fetch_orderbook_instruments(&[]).await,
        Err(LabError::InvalidConfig(_))
    ));
    assert!(matches!(
        client
            .fetch_orderbook_instruments(&[sol.clone(), sol.clone()])
            .await,
        Err(LabError::InvalidConfig(_))
    ));

    let rules = client
        .fetch_orderbook_instruments(&[sol.clone(), doge.clone()])
        .await?;
    let request_line = server.await??;
    assert_eq!(
        request_line,
        "GET /v1/orderbook/instruments?markets=KRW-SOL,KRW-DOGE HTTP/1.1"
    );
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].market, sol);
    assert_eq!(rules[0].tick_size_krw.get(), Decimal::from_str("100")?);
    assert_eq!(rules[0].supported_levels, vec!["0", "1000"]);
    assert_eq!(rules[1].market, doge);
    assert_eq!(rules[1].tick_size_krw.get(), Decimal::from_str("0.1")?);
    assert_eq!(rules[1].supported_levels, vec!["0", "1"]);
    Ok(())
}

#[tokio::test]
async fn public_paced_json_enforces_bounded_waiters_timeout_and_cooldown()
-> Result<(), Box<dyn std::error::Error>> {
    use reqwest::header::{HeaderMap, HeaderValue};

    let client = UpbitClient::new("backcraft-market-test")?;
    let btc = MarketId::parse_upbit("KRW-BTC")?;

    // 1. Saturation backpressure: once all MAX_INFLIGHT_PUBLIC_JSON_WAITERS permits
    //    are in use, additional callers fail immediately with CapacityExceeded.
    let permits = u32::try_from(MAX_INFLIGHT_PUBLIC_JSON_WAITERS)?;
    let held_permits = client.paced_json_permits.acquire_many(permits).await?;
    let saturated = client.fetch_orderbooks(std::slice::from_ref(&btc)).await;
    assert!(matches!(saturated, Err(LabError::CapacityExceeded(_))));
    drop(held_permits);
    assert_eq!(
        client.paced_json_permits.available_permits(),
        MAX_INFLIGHT_PUBLIC_JSON_WAITERS
    );

    // 2. Bounded pacing wait timeout: waiting behind a held lock or distant next_probe
    //    rejects with RateLimited and never leaks semaphore permits.
    let held_probe = client.next_probe.lock().await;
    let lock_timed_out = client
        .acquire_public_json_pacing_slot("orderbook", Duration::from_millis(20))
        .await;
    assert!(matches!(lock_timed_out, Err(LabError::RateLimited(_))));
    assert_eq!(
        client.paced_json_permits.available_permits(),
        MAX_INFLIGHT_PUBLIC_JSON_WAITERS
    );
    drop(held_probe);

    {
        let mut next_probe = client.next_probe.lock().await;
        *next_probe = Instant::now() + Duration::from_secs(30);
    }
    let sleep_timed_out = client
        .acquire_public_json_pacing_slot("orderbook", Duration::from_millis(20))
        .await;
    assert!(matches!(sleep_timed_out, Err(LabError::RateLimited(_))));
    assert_eq!(
        client.paced_json_permits.available_permits(),
        MAX_INFLIGHT_PUBLIC_JSON_WAITERS
    );

    // 3. Shared Remaining-Req / 429 / 418 cooldown helper.
    let baseline = Instant::now();
    let mut probe = baseline;
    let mut normal_headers = HeaderMap::new();
    normal_headers.insert(
        "Remaining-Req",
        HeaderValue::from_static("group=market; min=599; sec=9"),
    );
    let parsed = extract_remaining_req_and_apply_cooldown(&normal_headers, 200, &mut probe);
    assert_eq!(parsed.as_deref(), Some("group=market; min=599; sec=9"));
    assert_eq!(probe, baseline);

    let mut zero_sec_headers = HeaderMap::new();
    zero_sec_headers.insert(
        "Remaining-Req",
        HeaderValue::from_static("group=market; min=599; sec=0"),
    );
    let before = Instant::now();
    let _ = extract_remaining_req_and_apply_cooldown(&zero_sec_headers, 200, &mut probe);
    assert!(probe >= before + Duration::from_millis(900));

    let mut ban_probe = baseline;
    let before_ban = Instant::now();
    let _ = extract_remaining_req_and_apply_cooldown(&HeaderMap::new(), 418, &mut ban_probe);
    assert!(ban_probe >= before_ban + Duration::from_millis(900));
    Ok(())
}
