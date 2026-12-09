use super::*;
use crate::contracts::CandleInterval;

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
    let client = UpbitClient::new()?;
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
