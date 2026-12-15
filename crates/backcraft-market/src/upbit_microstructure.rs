//! Pure exact-Decimal decoders for Upbit public REST microstructure
//! endpoints (`GET /v1/orderbook` and `GET /v1/trades/ticks`).
//!
//! All numeric wire fields deserialize through `serde_json::Number` with
//! `arbitrary_precision` enabled and convert directly to exact `Decimal`
//! wrappers — never `f64`.

use backcraft_contracts::{
    AssetQuantity, LabError, MAX_ORDERBOOK_UNITS, MAX_TRADE_LIMIT, MarketDataOrigin, MarketId,
    OrderbookSnapshot, OrderbookUnit, PriceKrw, SignedAmount, TradeChange, TradeSide, TradeTick,
    UtcTimestamp, compute_trade_notional_krw,
};
use serde::Deserialize;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Deserialize)]
struct UpbitOrderbookUnitWire {
    ask_price: serde_json::Number,
    bid_price: serde_json::Number,
    ask_size: serde_json::Number,
    bid_size: serde_json::Number,
}

#[derive(Debug, Deserialize)]
struct UpbitOrderbookWire {
    market: String,
    timestamp: i64,
    total_ask_size: serde_json::Number,
    total_bid_size: serde_json::Number,
    orderbook_units: Vec<UpbitOrderbookUnitWire>,
}

#[derive(Debug, Deserialize)]
struct UpbitTradeTickWire {
    market: String,
    timestamp: i64,
    trade_price: serde_json::Number,
    trade_volume: serde_json::Number,
    prev_closing_price: serde_json::Number,
    change_price: serde_json::Number,
    ask_bid: String,
    sequential_id: u64,
}

const MAX_PROVIDER_FUTURE_SKEW_SECONDS: i64 = 30;

fn parse_epoch_millis(millis: i64, field: &str) -> Result<UtcTimestamp, LabError> {
    if millis <= 0 {
        return Err(LabError::ContractParse(format!(
            "{field} must be a positive epoch millisecond timestamp, got {millis}"
        )));
    }
    let dt = chrono::DateTime::from_timestamp_millis(millis).ok_or_else(|| {
        LabError::ContractParse(format!("{field} out of UTC timestamp range: {millis}"))
    })?;
    Ok(UtcTimestamp(dt))
}

fn parse_provider_timestamp_millis(
    millis: i64,
    observed_at: UtcTimestamp,
    field: &str,
) -> Result<UtcTimestamp, LabError> {
    let provider_at_utc = parse_epoch_millis(millis, field)?;
    let future_skew = provider_at_utc.0.signed_duration_since(observed_at.0);
    if future_skew > chrono::Duration::seconds(MAX_PROVIDER_FUTURE_SKEW_SECONDS) {
        return Err(LabError::ContractParse(format!(
            "{field} exceeds observed_at_utc by {}ms (max allowed future skew {MAX_PROVIDER_FUTURE_SKEW_SECONDS}s)",
            future_skew.num_milliseconds()
        )));
    }
    Ok(provider_at_utc)
}

/// Decode a `GET /v1/orderbook` JSON array into validated
/// [`OrderbookSnapshot`] records.
///
/// # Errors
///
/// - [`LabError::InvalidConfig`] when `expected_markets` is empty, exceeds 30
///   markets, or contains duplicate market codes.
/// - [`LabError::ContractParse`] on malformed JSON, unexpected/duplicate/missing
///   markets, invalid timestamps, invalid decimals, or crossed/non-monotonic books.
pub fn decode_orderbooks(
    raw: &[u8],
    expected_markets: &[MarketId],
    observed_at: UtcTimestamp,
    origin: MarketDataOrigin,
) -> Result<Vec<OrderbookSnapshot>, LabError> {
    if expected_markets.is_empty() || expected_markets.len() > MAX_ORDERBOOK_UNITS {
        return Err(LabError::InvalidConfig(format!(
            "orderbook market count must be in 1..={MAX_ORDERBOOK_UNITS}, got {}",
            expected_markets.len()
        )));
    }
    let mut expected_codes = BTreeSet::new();
    for market in expected_markets {
        let code = market.code();
        if !expected_codes.insert(code.clone()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate market in orderbook request: {code}"
            )));
        }
    }

    let wire: Vec<UpbitOrderbookWire> = serde_json::from_slice(raw)?;
    if wire.len() > expected_markets.len() || wire.len() > MAX_ORDERBOOK_UNITS {
        return Err(LabError::ContractParse(format!(
            "Upbit returned {} orderbooks for {} requested markets",
            wire.len(),
            expected_markets.len()
        )));
    }

    let mut seen = BTreeSet::new();
    let mut snapshots = Vec::with_capacity(wire.len());
    for entry in wire {
        let market = MarketId::parse_upbit(&entry.market)?;
        let code = market.code();
        if !expected_codes.contains(&code) {
            return Err(LabError::ContractParse(format!(
                "orderbook market {code} was not requested"
            )));
        }
        if !seen.insert(code.clone()) {
            return Err(LabError::ContractParse(format!(
                "duplicate orderbook market in Upbit response: {code}"
            )));
        }
        let provider_at_utc =
            parse_provider_timestamp_millis(entry.timestamp, observed_at, "orderbook.timestamp")?;
        let total_ask_size = AssetQuantity::from_json_number(&entry.total_ask_size)?;
        let total_bid_size = AssetQuantity::from_json_number(&entry.total_bid_size)?;
        let mut units = Vec::with_capacity(entry.orderbook_units.len());
        for unit in &entry.orderbook_units {
            units.push(OrderbookUnit {
                ask_price: PriceKrw::from_json_number(&unit.ask_price)?,
                bid_price: PriceKrw::from_json_number(&unit.bid_price)?,
                ask_size: AssetQuantity::from_json_number(&unit.ask_size)?,
                bid_size: AssetQuantity::from_json_number(&unit.bid_size)?,
            });
        }
        snapshots.push(OrderbookSnapshot::build_validated(
            market,
            provider_at_utc,
            observed_at,
            total_ask_size,
            total_bid_size,
            units,
            origin,
        )?);
    }

    if seen.len() != expected_codes.len() {
        let missing: Vec<&str> = expected_codes
            .iter()
            .filter(|code| !seen.contains(*code))
            .map(String::as_str)
            .collect();
        return Err(LabError::ContractParse(format!(
            "Upbit orderbook response omitted requested market(s): {}",
            missing.join(", ")
        )));
    }

    Ok(snapshots)
}

/// Decode a `GET /v1/trades/ticks` JSON array into [`TradeTick`] records
/// ordered newest-first (`sequential_id` descending), deduplicating identical
/// repeated ticks and rejecting conflicting duplicates fail-closed.
///
/// # Errors
///
/// - [`LabError::InvalidConfig`] when `max_count` is outside `1..=200`.
/// - [`LabError::ContractParse`] on malformed JSON, row count exceeding
///   `max_count`, mismatched market codes, invalid timestamps/sides/decimals,
///   or conflicting duplicate `sequential_id` rows.
pub fn decode_trade_ticks(
    raw: &[u8],
    expected_market: &MarketId,
    max_count: usize,
    observed_at: UtcTimestamp,
    origin: MarketDataOrigin,
) -> Result<Vec<TradeTick>, LabError> {
    let hard_max = usize::try_from(MAX_TRADE_LIMIT)
        .map_err(|_| LabError::InvalidConfig("trade limit exceeds platform usize".into()))?;
    if max_count == 0 || max_count > hard_max {
        return Err(LabError::InvalidConfig(format!(
            "trade tick max_count must be in 1..={hard_max}, got {max_count}"
        )));
    }

    let wire: Vec<UpbitTradeTickWire> = serde_json::from_slice(raw)?;
    if wire.len() > max_count {
        return Err(LabError::ContractParse(format!(
            "Upbit returned {} trade ticks, exceeding requested max_count={max_count}",
            wire.len()
        )));
    }

    let expected_code = expected_market.code();
    let mut ordered = BTreeMap::<Reverse<u64>, TradeTick>::new();
    for entry in wire {
        if entry.market != expected_code {
            return Err(LabError::ContractParse(format!(
                "trade tick market {} does not match requested {expected_code}",
                entry.market
            )));
        }
        let trade_at_utc =
            parse_provider_timestamp_millis(entry.timestamp, observed_at, "trade.timestamp")?;
        let trade_price = PriceKrw::from_json_number(&entry.trade_price)?;
        let trade_volume = AssetQuantity::from_json_number(&entry.trade_volume)?;
        let prev_closing_price = PriceKrw::from_json_number(&entry.prev_closing_price)?;
        let change_price = SignedAmount::from_json_number(&entry.change_price)?;
        let ask_bid = TradeSide::parse_side(&entry.ask_bid)?;
        let change = TradeChange::from_prices(trade_price, prev_closing_price);
        let notional_krw = compute_trade_notional_krw(trade_price, trade_volume)?;

        let tick = TradeTick {
            market: expected_market.clone(),
            sequential_id: entry.sequential_id,
            trade_at_utc,
            observed_at_utc: observed_at,
            trade_price,
            trade_volume,
            notional_krw,
            ask_bid,
            change,
            change_price,
            prev_closing_price,
            best_ask_price: None,
            best_bid_price: None,
            origin,
        };

        let key = Reverse(entry.sequential_id);
        if let Some(existing) = ordered.get(&key) {
            if existing != &tick {
                return Err(LabError::ContractParse(format!(
                    "conflicting duplicate trade tick for sequential_id={}",
                    entry.sequential_id
                )));
            }
        } else {
            ordered.insert(key, tick);
        }
    }

    Ok(ordered.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn dec(text: &str) -> Result<Decimal, LabError> {
        Ok(Decimal::from_str(text)?)
    }

    #[test]
    fn decode_orderbooks_parses_exact_decimals_and_rejects_mismatched_or_crossed()
    -> Result<(), LabError> {
        let btc = MarketId::parse_upbit("KRW-BTC")?;
        let observed = UtcTimestamp::parse_rfc3339("2026-12-15T09:00:02Z")?;
        let raw = br#"[
            {
                "market": "KRW-BTC",
                "timestamp": 1797325200500,
                "total_ask_size": 10.5,
                "total_bid_size": 15.5,
                "level": 0,
                "orderbook_units": [
                    {"ask_price": 100050000, "bid_price": 99950000, "ask_size": 1.25, "bid_size": 2.75},
                    {"ask_price": 100100000, "bid_price": 99900000, "ask_size": 3.5, "bid_size": 4.25}
                ]
            }
        ]"#;
        let books = decode_orderbooks(
            raw,
            std::slice::from_ref(&btc),
            observed,
            MarketDataOrigin::SyntheticTestOnly,
        )?;
        assert_eq!(books.len(), 1);
        let book = &books[0];
        assert_eq!(book.market, btc);
        assert_eq!(book.provider_at_utc.0.timestamp_millis(), 1_797_325_200_500);
        assert_eq!(book.observed_at_utc, observed);
        assert_eq!(book.best_ask_price.get(), dec("100050000")?);
        assert_eq!(book.best_bid_price.get(), dec("99950000")?);
        assert_eq!(book.mid_price_krw.get(), dec("100000000")?);
        assert_eq!(book.spread_krw.get(), dec("100000")?);
        assert_eq!(book.spread_bps.get(), dec("10")?);
        assert_eq!(book.units.len(), 2);

        // Crossed book in REST payload is rejected fail-closed.
        let crossed = br#"[
            {
                "market": "KRW-BTC",
                "timestamp": 1797325200500,
                "total_ask_size": 1,
                "total_bid_size": 1,
                "orderbook_units": [
                    {"ask_price": 99900000, "bid_price": 99950000, "ask_size": 1, "bid_size": 1}
                ]
            }
        ]"#;
        assert!(
            decode_orderbooks(
                crossed,
                std::slice::from_ref(&btc),
                observed,
                MarketDataOrigin::SyntheticTestOnly,
            )
            .is_err()
        );

        // Missing expected market is rejected fail-closed.
        let eth = MarketId::parse_upbit("KRW-ETH")?;
        assert!(
            decode_orderbooks(
                raw,
                &[btc, eth],
                observed,
                MarketDataOrigin::SyntheticTestOnly,
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn decode_trade_ticks_sorts_newest_first_deduplicates_and_derives_change()
    -> Result<(), LabError> {
        let btc = MarketId::parse_upbit("KRW-BTC")?;
        let observed = UtcTimestamp::parse_rfc3339("2026-12-15T09:00:05Z")?;
        let raw = br#"[
            {
                "market": "KRW-BTC",
                "timestamp": 1797325201000,
                "trade_price": 99500000,
                "trade_volume": 0.2,
                "prev_closing_price": 100000000,
                "change_price": -500000,
                "ask_bid": "ASK",
                "sequential_id": 1001
            },
            {
                "market": "KRW-BTC",
                "timestamp": 1797325203000,
                "trade_price": 100500000,
                "trade_volume": 0.5,
                "prev_closing_price": 100000000,
                "change_price": 500000,
                "ask_bid": "BID",
                "sequential_id": 1003
            },
            {
                "market": "KRW-BTC",
                "timestamp": 1797325202000,
                "trade_price": 100000000,
                "trade_volume": 0.1,
                "prev_closing_price": 100000000,
                "change_price": 0,
                "ask_bid": "BID",
                "sequential_id": 1002
            },
            {
                "market": "KRW-BTC",
                "timestamp": 1797325203000,
                "trade_price": 100500000,
                "trade_volume": 0.5,
                "prev_closing_price": 100000000,
                "change_price": 500000,
                "ask_bid": "BID",
                "sequential_id": 1003
            }
        ]"#;
        let ticks =
            decode_trade_ticks(raw, &btc, 10, observed, MarketDataOrigin::SyntheticTestOnly)?;
        assert_eq!(ticks.len(), 3);
        assert_eq!(ticks[0].sequential_id, 1003);
        assert_eq!(ticks[0].change, TradeChange::Rise);
        assert_eq!(ticks[0].ask_bid, TradeSide::Bid);
        assert_eq!(ticks[0].notional_krw.get(), dec("50250000")?);
        assert_eq!(ticks[1].sequential_id, 1002);
        assert_eq!(ticks[1].change, TradeChange::Even);
        assert_eq!(ticks[2].sequential_id, 1001);
        assert_eq!(ticks[2].change, TradeChange::Fall);
        assert_eq!(ticks[2].change_price.get(), dec("-500000")?);
        assert_eq!(ticks[2].ask_bid, TradeSide::Ask);

        // Conflicting duplicate sequential_id is rejected fail-closed.
        let conflicting = br#"[
            {
                "market": "KRW-BTC",
                "timestamp": 1797325203000,
                "trade_price": 100500000,
                "trade_volume": 0.5,
                "prev_closing_price": 100000000,
                "change_price": 500000,
                "ask_bid": "BID",
                "sequential_id": 1003
            },
            {
                "market": "KRW-BTC",
                "timestamp": 1797325203000,
                "trade_price": 100600000,
                "trade_volume": 0.5,
                "prev_closing_price": 100000000,
                "change_price": 600000,
                "ask_bid": "BID",
                "sequential_id": 1003
            }
        ]"#;
        assert!(
            decode_trade_ticks(
                conflicting,
                &btc,
                10,
                observed,
                MarketDataOrigin::SyntheticTestOnly
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn decoders_reject_excessive_future_provider_timestamps_fail_closed() -> Result<(), LabError> {
        let btc = MarketId::parse_upbit("KRW-BTC")?;
        let observed = UtcTimestamp::parse_rfc3339("2026-12-15T09:00:00Z")?;
        let observed_ms = observed.0.timestamp_millis();

        // Exactly +30s is within the allowed clock-skew boundary.
        let at_limit_ms = observed_ms + 30_000;
        let beyond_limit_ms = observed_ms + 30_001;

        let orderbook_json = |ts_ms: i64| -> Vec<u8> {
            format!(
                r#"[{{
                    "market": "KRW-BTC",
                    "timestamp": {ts_ms},
                    "total_ask_size": 1,
                    "total_bid_size": 1,
                    "orderbook_units": [
                        {{"ask_price": 100050000, "bid_price": 99950000, "ask_size": 1, "bid_size": 1}}
                    ]
                }}]"#
            )
            .into_bytes()
        };
        assert!(
            decode_orderbooks(
                &orderbook_json(at_limit_ms),
                std::slice::from_ref(&btc),
                observed,
                MarketDataOrigin::SyntheticTestOnly,
            )
            .is_ok()
        );
        assert!(matches!(
            decode_orderbooks(
                &orderbook_json(beyond_limit_ms),
                std::slice::from_ref(&btc),
                observed,
                MarketDataOrigin::SyntheticTestOnly,
            ),
            Err(LabError::ContractParse(_))
        ));

        let trade_json = |ts_ms: i64| -> Vec<u8> {
            format!(
                r#"[{{
                    "market": "KRW-BTC",
                    "timestamp": {ts_ms},
                    "trade_price": 100000000,
                    "trade_volume": 0.1,
                    "prev_closing_price": 100000000,
                    "change_price": 0,
                    "ask_bid": "BID",
                    "sequential_id": 9001
                }}]"#
            )
            .into_bytes()
        };
        assert!(
            decode_trade_ticks(
                &trade_json(at_limit_ms),
                &btc,
                1,
                observed,
                MarketDataOrigin::SyntheticTestOnly,
            )
            .is_ok()
        );
        assert!(matches!(
            decode_trade_ticks(
                &trade_json(beyond_limit_ms),
                &btc,
                1,
                observed,
                MarketDataOrigin::SyntheticTestOnly,
            ),
            Err(LabError::ContractParse(_))
        ));
        Ok(())
    }
}
