//! Provider wire decoding: `myOrder` and `myAsset` payloads, exact decimal
//! lexemes, provider tokens and the authorization error classification.

use super::{
    MAX_ASSETS_PER_EVENT, MAX_PRIVATE_MESSAGE_BYTES, PrivateAccountEvent, PrivateAssetBalance,
    PrivateAssetObservation, PrivateOrderEventIdentity, PrivateOrderObservation, PrivateOrderSide,
    PrivateOrderState,
};
use backcraft_contracts::{MarketId, RealtimeFeedFailureCode, UtcTimestamp};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;
use sha2::{Digest, Sha256};

/// Classify a private Upbit HTTP 401/403. A failed WebSocket upgrade can have
/// an empty or partial body. Never guess a cause from free-form messages.
#[must_use]
pub fn authorization_failure(body: &[u8]) -> RealtimeFeedFailureCode {
    if body.len() <= MAX_PRIVATE_MESSAGE_BYTES
        && let Ok(value) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(name) = value
            .pointer("/error/name")
            .and_then(serde_json::Value::as_str)
        && let Some(code) = authorization_code(name)
    {
        return code;
    }
    RealtimeFeedFailureCode::Authentication
}

fn authorization_code(name: &str) -> Option<RealtimeFeedFailureCode> {
    Some(match name {
        "no_authorization_ip" => RealtimeFeedFailureCode::AuthenticationIp,
        "out_of_scope" => RealtimeFeedFailureCode::AuthenticationScope,
        "invalid_access_key" | "jwt_verification" => RealtimeFeedFailureCode::AuthenticationKey,
        "expired_access_key" => RealtimeFeedFailureCode::AuthenticationExpired,
        "invalid_jwt" | "no_authorization_token" | "nonce_used" => {
            RealtimeFeedFailureCode::AuthenticationToken
        }
        "INVALID_AUTH" => RealtimeFeedFailureCode::Authentication,
        _ => return None,
    })
}

#[derive(Debug)]
pub(super) enum DecodeFailure {
    Protocol,
    Authentication(RealtimeFeedFailureCode),
}

pub(super) fn decode_event(
    bytes: &[u8],
    generation: u64,
    received_at_utc: UtcTimestamp,
) -> Result<PrivateAccountEvent, DecodeFailure> {
    if bytes.is_empty() || bytes.len() > MAX_PRIVATE_MESSAGE_BYTES {
        return Err(DecodeFailure::Protocol);
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| DecodeFailure::Protocol)?;
    if let Some(error_name) = value
        .pointer("/error/name")
        .and_then(serde_json::Value::as_str)
    {
        return Err(authorization_code(error_name)
            .map_or(DecodeFailure::Protocol, DecodeFailure::Authentication));
    }
    let kind = value
        .get("type")
        .or_else(|| value.get("ty"))
        .and_then(serde_json::Value::as_str)
        .ok_or(DecodeFailure::Protocol)?;
    match kind {
        "myOrder" => decode_order(bytes, generation, received_at_utc, payload_hash(bytes))
            .map(Box::new)
            .map(PrivateAccountEvent::OrderObserved),
        "myAsset" => decode_asset(bytes, generation, received_at_utc, payload_hash(bytes))
            .map(PrivateAccountEvent::AssetObserved),
        _ => Err(DecodeFailure::Protocol),
    }
}

#[derive(Deserialize)]
struct MyOrderWire {
    #[serde(rename = "type", alias = "ty")]
    kind: String,
    code: String,
    uuid: String,
    ask_bid: String,
    order_type: String,
    state: String,
    #[serde(default)]
    trade_uuid: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    price: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    avg_price: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    volume: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    remaining_volume: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    executed_volume: Option<Decimal>,
    #[serde(default)]
    trades_count: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    reserved_fee: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    remaining_fee: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    paid_fee: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    locked: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    executed_funds: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    trade_fee: Option<Decimal>,
    #[serde(default)]
    is_maker: Option<bool>,
    #[serde(default)]
    identifier: Option<String>,
    #[serde(default)]
    smp_type: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    prevented_volume: Option<Decimal>,
    #[serde(default, deserialize_with = "deserialize_optional_decimal")]
    prevented_locked: Option<Decimal>,
    order_timestamp: u64,
    #[serde(default)]
    trade_timestamp: Option<u64>,
    timestamp: u64,
    stream_type: String,
}

#[expect(
    clippy::too_many_lines,
    reason = "the provider myOrder decoder validates and projects one fixed wire record without intermediate representations"
)]
fn decode_order(
    bytes: &[u8],
    generation: u64,
    received_at_utc: UtcTimestamp,
    event_payload_hash: String,
) -> Result<PrivateOrderObservation, DecodeFailure> {
    let wire: MyOrderWire = serde_json::from_slice(bytes).map_err(|_| DecodeFailure::Protocol)?;
    if wire.kind != "myOrder"
        || !valid_provider_token(&wire.uuid, 128)
        || wire
            .identifier
            .as_deref()
            .is_some_and(|identifier| !valid_provider_token(identifier, 64))
        || !matches!(
            wire.order_type.as_str(),
            "limit" | "price" | "market" | "best"
        )
        || !matches!(wire.stream_type.as_str(), "REALTIME" | "SNAPSHOT")
    {
        return Err(DecodeFailure::Protocol);
    }
    let side = match wire.ask_bid.as_str() {
        "BID" => PrivateOrderSide::Bid,
        "ASK" => PrivateOrderSide::Ask,
        _ => return Err(DecodeFailure::Protocol),
    };
    let state = match wire.state.as_str() {
        "wait" => PrivateOrderState::Wait,
        "watch" => PrivateOrderState::Watch,
        "trade" => PrivateOrderState::Trade,
        "done" => PrivateOrderState::Done,
        "cancel" => PrivateOrderState::Cancel,
        "prevented" => PrivateOrderState::Prevented,
        _ => return Err(DecodeFailure::Protocol),
    };
    let market = MarketId::parse_upbit(&wire.code).map_err(|_| DecodeFailure::Protocol)?;
    let provider_at_utc = timestamp_from_millis(wire.timestamp)?;
    let provider_order_at_utc = timestamp_from_millis(wire.order_timestamp)?;
    let provider_trade_at_utc = wire
        .trade_timestamp
        .map(timestamp_from_millis)
        .transpose()?;
    if state == PrivateOrderState::Trade
        && (wire
            .trade_uuid
            .as_deref()
            .is_none_or(|trade_uuid| !valid_provider_token(trade_uuid, 128))
            || provider_trade_at_utc.is_none())
    {
        return Err(DecodeFailure::Protocol);
    }
    let identity = if state == PrivateOrderState::Trade {
        PrivateOrderEventIdentity::Trade {
            trade_uuid: wire.trade_uuid.clone().ok_or(DecodeFailure::Protocol)?,
        }
    } else {
        PrivateOrderEventIdentity::OrderState {
            order_uuid: wire.uuid.clone(),
            state,
            provider_timestamp_ms: wire.timestamp,
            event_payload_hash,
        }
    };
    for amount in [
        wire.price,
        wire.avg_price,
        wire.volume,
        wire.remaining_volume,
        wire.executed_volume,
        wire.reserved_fee,
        wire.remaining_fee,
        wire.paid_fee,
        wire.locked,
        wire.executed_funds,
        wire.trade_fee,
        wire.prevented_volume,
        wire.prevented_locked,
    ]
    .into_iter()
    .flatten()
    {
        if amount < Decimal::ZERO {
            return Err(DecodeFailure::Protocol);
        }
    }
    Ok(PrivateOrderObservation {
        generation,
        stream_sequence: 0,
        identity,
        order_uuid: wire.uuid,
        client_identifier: wire.identifier,
        market,
        side,
        order_type: wire.order_type,
        state,
        price: wire.price,
        average_price: wire.avg_price,
        volume: wire.volume,
        remaining_volume: wire.remaining_volume,
        executed_volume: wire.executed_volume,
        trades_count: wire.trades_count,
        reserved_fee: wire.reserved_fee,
        remaining_fee: wire.remaining_fee,
        paid_fee: wire.paid_fee,
        locked: wire.locked,
        executed_funds: wire.executed_funds,
        trade_fee: wire.trade_fee,
        is_maker: wire.is_maker,
        smp_type: wire.smp_type,
        prevented_volume: wire.prevented_volume,
        prevented_locked: wire.prevented_locked,
        provider_order_at_utc,
        provider_trade_at_utc,
        provider_at_utc,
        received_at_utc,
    })
}

#[derive(Deserialize)]
struct MyAssetWire {
    #[serde(rename = "type", alias = "ty")]
    kind: String,
    asset_uuid: String,
    assets: Vec<MyAssetBalanceWire>,
    asset_timestamp: u64,
    timestamp: u64,
    stream_type: String,
}

#[derive(Deserialize)]
struct MyAssetBalanceWire {
    currency: String,
    #[serde(deserialize_with = "deserialize_decimal")]
    balance: Decimal,
    #[serde(deserialize_with = "deserialize_decimal")]
    locked: Decimal,
}

fn deserialize_decimal<'de, D>(deserializer: D) -> Result<Decimal, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    decimal_from_json(value).map_err(serde::de::Error::custom)
}

fn deserialize_optional_decimal<'de, D>(deserializer: D) -> Result<Option<Decimal>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<serde_json::Value>::deserialize(deserializer)?
        .map(decimal_from_json)
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn decimal_from_json(value: serde_json::Value) -> Result<Decimal, &'static str> {
    let value = match value {
        serde_json::Value::Number(number) => number.to_string(),
        serde_json::Value::String(value) => value,
        _ => return Err("private decimal must be a JSON number or decimal string"),
    };
    decimal_from_lexeme(&value)
}

#[expect(
    clippy::too_many_lines,
    reason = "exact exponent normalization must preserve the source decimal lexeme without floating-point conversion"
)]
fn decimal_from_lexeme(value: &str) -> Result<Decimal, &'static str> {
    let Some(exponent_at) = value.bytes().position(|byte| matches!(byte, b'e' | b'E')) else {
        return Decimal::from_str_exact(value).map_err(|_| "private decimal is invalid");
    };
    let mantissa = &value[..exponent_at];
    let exponent_text = &value[exponent_at + 1..];
    let exponent_digits = exponent_text
        .strip_prefix('-')
        .or_else(|| exponent_text.strip_prefix('+'))
        .unwrap_or(exponent_text);
    if exponent_digits.is_empty() || !exponent_digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("private decimal exponent is invalid");
    }

    let (negative, mantissa) = if let Some(value) = mantissa.strip_prefix('-') {
        (true, value)
    } else if let Some(value) = mantissa.strip_prefix('+') {
        (false, value)
    } else {
        (false, mantissa)
    };
    let mut digits = Vec::with_capacity(mantissa.len());
    let mut decimal_position = None;
    for byte in mantissa.bytes() {
        if byte == b'.' {
            if decimal_position.is_some() || digits.is_empty() {
                return Err("private decimal mantissa is invalid");
            }
            decimal_position = Some(digits.len());
        } else if byte.is_ascii_digit() {
            digits.push(byte);
        } else {
            return Err("private decimal mantissa is invalid");
        }
    }
    if digits.is_empty() || decimal_position == Some(digits.len()) {
        return Err("private decimal mantissa is invalid");
    }
    let Some(first_nonzero) = digits.iter().position(|digit| *digit != b'0') else {
        return Ok(Decimal::ZERO);
    };
    let last_nonzero = digits
        .iter()
        .rposition(|digit| *digit != b'0')
        .ok_or("private decimal mantissa is invalid")?
        + 1;
    let significant_digits = &digits[first_nonzero..last_nonzero];

    let exponent = exponent_text
        .parse::<i64>()
        .map_err(|_| "private decimal exponent exceeds the supported range")?;
    let decimal_position = decimal_position.unwrap_or(digits.len());
    let position = i64::try_from(decimal_position)
        .ok()
        .and_then(|position| position.checked_add(exponent))
        .and_then(|position| {
            i64::try_from(first_nonzero)
                .ok()
                .and_then(|leading| position.checked_sub(leading))
        })
        .ok_or("private decimal exponent exceeds the supported range")?;
    let significant_len =
        i64::try_from(significant_digits.len()).map_err(|_| "private decimal is too long")?;
    let scale = if position < significant_len {
        significant_len
            .checked_sub(position)
            .ok_or("private decimal scale exceeds the supported range")?
    } else {
        0
    };
    let coefficient_digits = if position > 0 {
        position.max(significant_len)
    } else {
        significant_len
    };
    if scale > i64::from(Decimal::MAX_SCALE) || coefficient_digits > 29 {
        return Err("private decimal cannot be represented exactly");
    }

    let mut normalized = String::with_capacity(
        usize::try_from(coefficient_digits + i64::from(scale > 0))
            .map_err(|_| "private decimal is too long")?,
    );
    if negative {
        normalized.push('-');
    }
    if position <= 0 {
        normalized.push_str("0.");
        let leading_fractional_zeroes = usize::try_from(-position)
            .map_err(|_| "private decimal scale exceeds the supported range")?;
        normalized.extend(std::iter::repeat_n('0', leading_fractional_zeroes));
        normalized.push_str(
            std::str::from_utf8(significant_digits)
                .map_err(|_| "private decimal mantissa is invalid")?,
        );
    } else {
        let integer_digits =
            usize::try_from(position).map_err(|_| "private decimal is too long")?;
        if integer_digits >= significant_digits.len() {
            normalized.push_str(
                std::str::from_utf8(significant_digits)
                    .map_err(|_| "private decimal mantissa is invalid")?,
            );
            normalized.extend(std::iter::repeat_n(
                '0',
                integer_digits - significant_digits.len(),
            ));
        } else {
            let digits = std::str::from_utf8(significant_digits)
                .map_err(|_| "private decimal mantissa is invalid")?;
            normalized.push_str(&digits[..integer_digits]);
            normalized.push('.');
            normalized.push_str(&digits[integer_digits..]);
        }
    }
    Decimal::from_str_exact(&normalized).map_err(|_| "private decimal is out of range")
}

fn decode_asset(
    bytes: &[u8],
    generation: u64,
    received_at_utc: UtcTimestamp,
    event_payload_hash: String,
) -> Result<PrivateAssetObservation, DecodeFailure> {
    let wire: MyAssetWire = serde_json::from_slice(bytes).map_err(|_| DecodeFailure::Protocol)?;
    if wire.kind != "myAsset"
        || !valid_provider_token(&wire.asset_uuid, 128)
        || wire.assets.len() > MAX_ASSETS_PER_EVENT
        || wire.stream_type != "REALTIME"
    {
        return Err(DecodeFailure::Protocol);
    }
    let mut assets = Vec::with_capacity(wire.assets.len());
    for asset in wire.assets {
        if !valid_currency(&asset.currency)
            || asset.balance < Decimal::ZERO
            || asset.locked < Decimal::ZERO
        {
            return Err(DecodeFailure::Protocol);
        }
        assets.push(PrivateAssetBalance {
            currency: asset.currency,
            balance: asset.balance,
            locked: asset.locked,
        });
    }
    Ok(PrivateAssetObservation {
        generation,
        stream_sequence: 0,
        asset_uuid: wire.asset_uuid,
        event_payload_hash,
        assets,
        provider_asset_at_utc: timestamp_from_millis(wire.asset_timestamp)?,
        provider_at_utc: timestamp_from_millis(wire.timestamp)?,
        received_at_utc,
    })
}

fn payload_hash(bytes: &[u8]) -> String {
    crate::upbit::auth::hex_encode(&Sha256::digest(bytes))
}

fn timestamp_from_millis(value: u64) -> Result<UtcTimestamp, DecodeFailure> {
    let value = i64::try_from(value).map_err(|_| DecodeFailure::Protocol)?;
    DateTime::<Utc>::from_timestamp_millis(value)
        .map(UtcTimestamp)
        .ok_or(DecodeFailure::Protocol)
}

fn valid_provider_token(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn valid_currency(value: &str) -> bool {
    (2..=16).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}
