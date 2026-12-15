use std::borrow::Cow;

use chrono::NaiveDateTime;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Number;

use crate::contracts::{
    AssetQuantity, CandleRecord, LabError, MAX_ORDERBOOK_UNITS, MarketDataOrigin, MarketId,
    OrderbookSnapshot, OrderbookUnit, PriceKrw, QuoteAmount, SignedAmount, TradeChange, TradeSide,
    TradeTick, UtcTimestamp, compute_trade_notional_krw,
};

use super::subscription::{PublicMarketSubscription, interval_for_websocket_type};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CandleStreamKind {
    Snapshot,
    Realtime,
}

#[derive(Debug, Clone)]
pub(super) struct ValidatedCandleFrame {
    pub subscription: PublicMarketSubscription,
    pub candle: CandleRecord,
    pub provider_at: UtcTimestamp,
    pub received_at: UtcTimestamp,
    pub stream_kind: CandleStreamKind,
}

#[derive(Debug, Clone)]
pub(super) enum ValidatedPublicFrame {
    Candle(ValidatedCandleFrame),
    Orderbook(OrderbookSnapshot),
    Trade(TradeTick),
}

#[derive(Debug, Deserialize)]
struct UpbitFrameTypeHeader<'a> {
    #[serde(rename = "type", borrow)]
    stream_type: Cow<'a, str>,
}

#[derive(Debug, Deserialize)]
struct UpbitCandleFrameWire<'a> {
    #[serde(rename = "type", borrow)]
    stream_type: Cow<'a, str>,
    #[serde(borrow)]
    code: Cow<'a, str>,
    #[serde(borrow)]
    candle_date_time_utc: Cow<'a, str>,
    opening_price: Number,
    high_price: Number,
    low_price: Number,
    trade_price: Number,
    candle_acc_trade_volume: Number,
    candle_acc_trade_price: Number,
    timestamp: i64,
    #[serde(rename = "stream_type", borrow)]
    stream_type_label: Cow<'a, str>,
}

#[derive(Debug, Deserialize)]
struct UpbitOrderbookUnitWire {
    ask_price: Number,
    bid_price: Number,
    ask_size: Number,
    bid_size: Number,
}

#[derive(Debug, Deserialize)]
struct UpbitOrderbookFrameWire<'a> {
    #[serde(rename = "type", borrow)]
    stream_type: Cow<'a, str>,
    #[serde(borrow)]
    code: Cow<'a, str>,
    timestamp: i64,
    total_ask_size: Number,
    total_bid_size: Number,
    orderbook_units: Vec<UpbitOrderbookUnitWire>,
    #[serde(rename = "stream_type", borrow)]
    stream_type_label: Cow<'a, str>,
}

#[derive(Debug, Deserialize)]
struct UpbitTradeFrameWire<'a> {
    #[serde(rename = "type", borrow)]
    stream_type: Cow<'a, str>,
    #[serde(borrow)]
    code: Cow<'a, str>,
    timestamp: i64,
    #[serde(default)]
    trade_timestamp: Option<i64>,
    trade_price: Number,
    trade_volume: Number,
    #[serde(borrow)]
    ask_bid: Cow<'a, str>,
    prev_closing_price: Number,
    #[serde(default, borrow)]
    change: Option<Cow<'a, str>>,
    change_price: Number,
    sequential_id: u64,
    #[serde(default)]
    best_ask_price: Option<Number>,
    #[serde(default)]
    best_bid_price: Option<Number>,
    #[serde(rename = "stream_type", borrow)]
    stream_type_label: Cow<'a, str>,
}

fn parse_stream_kind(label: &str, domain: &str) -> Result<CandleStreamKind, LabError> {
    match label {
        "SNAPSHOT" => Ok(CandleStreamKind::Snapshot),
        "REALTIME" => Ok(CandleStreamKind::Realtime),
        _ => Err(LabError::ContractParse(format!(
            "unsupported Upbit {domain} stream kind"
        ))),
    }
}

fn parse_epoch_millis(millis: i64, field: &str) -> Result<UtcTimestamp, LabError> {
    if millis <= 0 {
        return Err(LabError::ContractParse(format!(
            "{field} must be a positive epoch millisecond timestamp, got {millis}"
        )));
    }
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
        .map(UtcTimestamp)
        .ok_or_else(|| LabError::ContractParse(format!("{field} is out of range")))
}

fn validate_provider_future_skew(
    provider_at: UtcTimestamp,
    received_at: UtcTimestamp,
) -> Result<(), LabError> {
    let max_future_skew = chrono::Duration::seconds(super::state::MAX_PROVIDER_CLOCK_SKEW_SECONDS);
    if provider_at.0.signed_duration_since(received_at.0) > max_future_skew {
        return Err(LabError::ContractParse(
            "provider timestamp exceeds allowed future clock skew".into(),
        ));
    }
    Ok(())
}

fn parse_orderbook_market_code(code: &str) -> Result<MarketId, LabError> {
    if let Some((base, suffix)) = code.split_once('.') {
        if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(LabError::ContractParse(format!(
                "invalid Upbit orderbook market code suffix: {code}"
            )));
        }
        MarketId::parse_upbit(base)
    } else {
        MarketId::parse_upbit(code)
    }
}

pub(super) fn decode_public_frame(
    raw: &[u8],
    received_at: UtcTimestamp,
    maximum_bytes: usize,
    origin: MarketDataOrigin,
) -> Result<ValidatedPublicFrame, LabError> {
    if raw.len() > maximum_bytes {
        return Err(LabError::CapacityExceeded(format!(
            "public WebSocket message exceeds {maximum_bytes} bytes"
        )));
    }
    let header: UpbitFrameTypeHeader<'_> = serde_json::from_slice(raw)?;
    match header.stream_type.as_ref() {
        "orderbook" => {
            decode_orderbook_frame(raw, received_at, origin).map(ValidatedPublicFrame::Orderbook)
        }
        "trade" => decode_trade_frame(raw, received_at, origin).map(ValidatedPublicFrame::Trade),
        stream_type if interval_for_websocket_type(stream_type).is_some() => {
            decode_candle_frame_unchecked(raw, received_at).map(ValidatedPublicFrame::Candle)
        }
        _ => Err(LabError::ContractParse(
            "unsupported Upbit public WebSocket type".into(),
        )),
    }
}

fn decode_orderbook_frame(
    raw: &[u8],
    received_at: UtcTimestamp,
    origin: MarketDataOrigin,
) -> Result<OrderbookSnapshot, LabError> {
    let wire: UpbitOrderbookFrameWire<'_> = serde_json::from_slice(raw)?;
    if wire.stream_type != "orderbook" {
        return Err(LabError::ContractParse(
            "unexpected Upbit orderbook WebSocket type".into(),
        ));
    }
    let _stream_kind = parse_stream_kind(&wire.stream_type_label, "orderbook")?;
    let market = parse_orderbook_market_code(&wire.code)?;
    let provider_at_utc = parse_epoch_millis(wire.timestamp, "orderbook.timestamp")?;
    validate_provider_future_skew(provider_at_utc, received_at)?;
    let total_ask_size = AssetQuantity::from_json_number(&wire.total_ask_size)?;
    let total_bid_size = AssetQuantity::from_json_number(&wire.total_bid_size)?;
    if wire.orderbook_units.is_empty() || wire.orderbook_units.len() > MAX_ORDERBOOK_UNITS {
        return Err(LabError::ContractParse(format!(
            "orderbook units length must be in 1..={MAX_ORDERBOOK_UNITS}, got {}",
            wire.orderbook_units.len()
        )));
    }
    let mut units = Vec::with_capacity(wire.orderbook_units.len());
    for unit in &wire.orderbook_units {
        units.push(OrderbookUnit {
            ask_price: PriceKrw::from_json_number(&unit.ask_price)?,
            bid_price: PriceKrw::from_json_number(&unit.bid_price)?,
            ask_size: AssetQuantity::from_json_number(&unit.ask_size)?,
            bid_size: AssetQuantity::from_json_number(&unit.bid_size)?,
        });
    }
    OrderbookSnapshot::build_validated(
        market,
        provider_at_utc,
        received_at,
        total_ask_size,
        total_bid_size,
        units,
        origin,
    )
}

fn decode_trade_frame(
    raw: &[u8],
    received_at: UtcTimestamp,
    origin: MarketDataOrigin,
) -> Result<TradeTick, LabError> {
    let wire: UpbitTradeFrameWire<'_> = serde_json::from_slice(raw)?;
    if wire.stream_type != "trade" {
        return Err(LabError::ContractParse(
            "unexpected Upbit trade WebSocket type".into(),
        ));
    }
    let _stream_kind = parse_stream_kind(&wire.stream_type_label, "trade")?;
    if wire.sequential_id == 0 {
        return Err(LabError::ContractParse(
            "trade sequential_id must be positive".into(),
        ));
    }
    let market = MarketId::parse_upbit(&wire.code)?;
    let message_at_utc = parse_epoch_millis(wire.timestamp, "trade.timestamp")?;
    validate_provider_future_skew(message_at_utc, received_at)?;
    let trade_at_utc = match wire.trade_timestamp {
        Some(ts) => parse_epoch_millis(ts, "trade.trade_timestamp")?,
        None => message_at_utc,
    };
    validate_provider_future_skew(trade_at_utc, received_at)?;
    let trade_price = PriceKrw::from_json_number(&wire.trade_price)?;
    let trade_volume = AssetQuantity::from_json_number(&wire.trade_volume)?;
    let ask_bid = TradeSide::parse_side(&wire.ask_bid)?;
    let prev_closing_price = PriceKrw::from_json_number(&wire.prev_closing_price)?;
    let change = match wire.change.as_deref() {
        Some(raw_change) => TradeChange::parse_change(raw_change)?,
        None => TradeChange::from_prices(trade_price, prev_closing_price),
    };
    let raw_change_price = SignedAmount::from_json_number(&wire.change_price)?;
    let change_price = if change == TradeChange::Fall && raw_change_price.get() > Decimal::ZERO {
        let negated = raw_change_price
            .get()
            .checked_mul(Decimal::NEGATIVE_ONE)
            .ok_or_else(|| {
                LabError::AccountingInvariant("trade change_price negation overflow".into())
            })?;
        SignedAmount::new(negated)?
    } else {
        raw_change_price
    };
    let notional_krw = compute_trade_notional_krw(trade_price, trade_volume)?;
    let best_ask_price = wire
        .best_ask_price
        .as_ref()
        .map(PriceKrw::from_json_number)
        .transpose()?;
    let best_bid_price = wire
        .best_bid_price
        .as_ref()
        .map(PriceKrw::from_json_number)
        .transpose()?;

    Ok(TradeTick {
        market,
        sequential_id: wire.sequential_id,
        trade_at_utc,
        observed_at_utc: received_at,
        trade_price,
        trade_volume,
        notional_krw,
        ask_bid,
        change,
        change_price,
        prev_closing_price,
        best_ask_price,
        best_bid_price,
        origin,
    })
}

#[cfg(test)]
pub(super) fn decode_candle_frame(
    raw: &[u8],
    received_at: UtcTimestamp,
    maximum_bytes: usize,
) -> Result<ValidatedCandleFrame, LabError> {
    if raw.len() > maximum_bytes {
        return Err(LabError::CapacityExceeded(format!(
            "public WebSocket message exceeds {maximum_bytes} bytes"
        )));
    }
    decode_candle_frame_unchecked(raw, received_at)
}

fn decode_candle_frame_unchecked(
    raw: &[u8],
    received_at: UtcTimestamp,
) -> Result<ValidatedCandleFrame, LabError> {
    let wire: UpbitCandleFrameWire<'_> = serde_json::from_slice(raw)?;
    let interval = interval_for_websocket_type(&wire.stream_type)
        .ok_or_else(|| LabError::ContractParse("unsupported Upbit candle WebSocket type".into()))?;
    let stream_kind = parse_stream_kind(&wire.stream_type_label, "candle")?;
    let market = MarketId::parse_upbit(&wire.code)?;
    let open = NaiveDateTime::parse_from_str(&wire.candle_date_time_utc, "%Y-%m-%dT%H:%M:%S")
        .map_err(|error| {
            LabError::ContractParse(format!(
                "candle_date_time_utc {:?}: {error}",
                wire.candle_date_time_utc
            ))
        })?
        .and_utc();
    let step = interval.duration();
    if open.timestamp().rem_euclid(step.num_seconds()) != 0 {
        return Err(LabError::ContractParse(
            "unaligned Upbit WebSocket candle start".into(),
        ));
    }
    let provider_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(wire.timestamp)
        .map(UtcTimestamp)
        .ok_or_else(|| LabError::ContractParse("provider timestamp is out of range".into()))?;
    if provider_at.0 < open {
        return Err(LabError::ContractParse(
            "provider timestamp precedes the candle open".into(),
        ));
    }
    let close_time = open
        .checked_add_signed(step)
        .ok_or_else(|| LabError::ContractParse("candle close timestamp out of range".into()))?;
    let open_price = PriceKrw::from_json_number(&wire.opening_price)?;
    let high = PriceKrw::from_json_number(&wire.high_price)?;
    let low = PriceKrw::from_json_number(&wire.low_price)?;
    let close = PriceKrw::from_json_number(&wire.trade_price)?;
    let volume = AssetQuantity::from_json_number(&wire.candle_acc_trade_volume)?;
    let quote_turnover = QuoteAmount::from_json_number(&wire.candle_acc_trade_price)?;
    if low.get() > open_price.get()
        || low.get() > close.get()
        || high.get() < open_price.get()
        || high.get() < close.get()
    {
        return Err(LabError::ContractParse(
            "Upbit WebSocket OHLC values are inconsistent".into(),
        ));
    }
    Ok(ValidatedCandleFrame {
        subscription: PublicMarketSubscription::new(market.clone(), interval),
        candle: CandleRecord {
            market: market.code(),
            interval,
            open_time_utc: UtcTimestamp(open),
            close_time_utc: UtcTimestamp(close_time),
            open: open_price,
            high,
            low,
            close,
            volume,
            quote_turnover,
            // A WebSocket timestamp cannot establish interval finality.
            completed: false,
        },
        provider_at,
        received_at,
        stream_kind,
    })
}
