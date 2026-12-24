//! Venue, market identity, candle interval and UTC timestamp primitives.

use crate::LabError;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Venue {
    Upbit,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QuoteCurrency {
    Krw,
}

/// Upbit `KRW` base-asset symbol (for example `BTC`, `ETH`, `SAND`). Every
/// listed Upbit `KRW` market is representable; symbol existence is validated
/// against the live market catalog at collection admission, so this type
/// enforces only the exchange symbol shape.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[schemars(with = "String")]
pub struct Asset(String);

impl Asset {
    /// Validate an Upbit base-asset symbol: 1..=15 uppercase ASCII
    /// letters/digits (for example `BTC`, `1INCH`).
    ///
    /// # Errors
    ///
    /// [`LabError::InvalidConfig`] when the symbol is not in the Upbit
    /// symbol shape.
    pub fn new(symbol: impl AsRef<str>) -> Result<Self, LabError> {
        let symbol = symbol.as_ref();
        let in_shape = (1..=15).contains(&symbol.len())
            && symbol
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
        if !in_shape {
            return Err(LabError::InvalidConfig(format!(
                "unsupported asset symbol (expected 1..=15 uppercase letters/digits): {symbol}"
            )));
        }
        Ok(Self(symbol.to_owned()))
    }

    /// Exchange symbol of the base asset, e.g. `BTC`.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Asset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<Asset> for String {
    fn from(asset: Asset) -> Self {
        asset.0
    }
}

impl TryFrom<String> for Asset {
    type Error = LabError;

    fn try_from(symbol: String) -> Result<Self, Self::Error> {
        Self::new(symbol)
    }
}

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(into = "String", try_from = "String")]
#[schemars(with = "String")]
pub struct MarketId {
    pub venue: Venue,
    pub base: Asset,
    pub quote: QuoteCurrency,
}

impl MarketId {
    /// Parse an `Upbit` market code such as `KRW-BTC`. Any listed Upbit
    /// `KRW` market is representable; symbol existence is validated against
    /// the live market catalog at collection admission.
    ///
    /// # Errors
    ///
    /// [`LabError::InvalidConfig`] when the code is not a `KRW`-quoted spot
    /// market code in the Upbit symbol shape.
    pub fn parse_upbit(code: &str) -> Result<Self, LabError> {
        let invalid = || {
            LabError::InvalidConfig(format!(
                "unsupported market code (expected KRW-<ASSET> on Upbit): {code}"
            ))
        };
        let Some((quote, base_code)) = code.split_once('-') else {
            return Err(invalid());
        };
        if !quote.eq_ignore_ascii_case("KRW") {
            return Err(invalid());
        }
        Ok(Self {
            venue: Venue::Upbit,
            base: Asset::new(base_code)?,
            quote: QuoteCurrency::Krw,
        })
    }

    /// Market code in exchange notation, e.g. `KRW-BTC`.
    #[must_use]
    pub fn code(&self) -> String {
        format!("KRW-{}", self.base.0)
    }

    /// Canonical default `Upbit` `KRW-BTC` spot market.
    #[must_use]
    pub fn krw_btc() -> Self {
        Self {
            venue: Venue::Upbit,
            base: Asset("BTC".to_owned()),
            quote: QuoteCurrency::Krw,
        }
    }
}

impl fmt::Display for MarketId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.code())
    }
}

impl From<MarketId> for String {
    fn from(market: MarketId) -> Self {
        market.code().clone()
    }
}

impl TryFrom<String> for MarketId {
    type Error = LabError;

    fn try_from(code: String) -> Result<Self, Self::Error> {
        Self::parse_upbit(&code)
    }
}

/// Candle width of raw observation data. Batch A probes `H1`; `M1`/`M5` stay
/// opt-in for fine execution research, per the three-resolution contract.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CandleInterval {
    M1,
    M5,
    M15,
    H1,
    H4,
    D1,
}

impl CandleInterval {
    /// Parse an interval code (`h1`, `4h`, `d1`, ...).
    ///
    /// # Errors
    ///
    /// [`LabError::InvalidConfig`] for unsupported intervals; 1s/1ms-style
    /// granularities are rejected by contract.
    pub fn parse_code(code: &str) -> Result<Self, LabError> {
        match code.to_ascii_lowercase().as_str() {
            "m1" | "1m" => Ok(Self::M1),
            "m5" | "5m" => Ok(Self::M5),
            "m15" | "15m" => Ok(Self::M15),
            "h1" | "1h" => Ok(Self::H1),
            "h4" | "4h" => Ok(Self::H4),
            "d1" | "1d" => Ok(Self::D1),
            other => Err(LabError::InvalidConfig(format!(
                "unsupported candle interval: {other}"
            ))),
        }
    }

    /// Candle half-open interval is `[open_time, close_time)`. `Upbit` UTC
    /// daily candles open at `00:00Z`, so `D1` spans 24 hours.
    #[must_use]
    pub fn duration(self) -> Duration {
        match self {
            Self::M1 => Duration::minutes(1),
            Self::M5 => Duration::minutes(5),
            Self::M15 => Duration::minutes(15),
            Self::H1 => Duration::hours(1),
            Self::H4 => Duration::hours(4),
            Self::D1 => Duration::hours(24),
        }
    }

    /// `Upbit` public REST path relative to the API base, including the
    /// `/v1` prefix and the minute unit as a path segment.
    #[must_use]
    pub fn upbit_endpoint(self) -> &'static str {
        match self {
            Self::M1 => "v1/candles/minutes/1",
            Self::M5 => "v1/candles/minutes/5",
            Self::M15 => "v1/candles/minutes/15",
            Self::H1 => "v1/candles/minutes/60",
            Self::H4 => "v1/candles/minutes/240",
            Self::D1 => "v1/candles/days",
        }
    }
}

/// UTC instant, serialized as RFC 3339.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(transparent)]
pub struct UtcTimestamp(pub DateTime<Utc>);

impl UtcTimestamp {
    /// Current wall-clock instant (UTC).
    #[must_use]
    pub fn now() -> Self {
        Self(Utc::now())
    }

    /// Parse an RFC 3339 timestamp and normalize to UTC.
    ///
    /// # Errors
    ///
    /// [`LabError::ContractParse`] when the input is not valid RFC 3339.
    pub fn parse_rfc3339(text: &str) -> Result<Self, LabError> {
        DateTime::parse_from_rfc3339(text)
            .map(|parsed| Self(parsed.with_timezone(&Utc)))
            .map_err(|error| LabError::ContractParse(format!("rfc3339 timestamp: {error}")))
    }

    /// Render as RFC 3339 with second precision.
    #[must_use]
    pub fn to_rfc3339(self) -> String {
        self.0.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }
}

impl fmt::Display for UtcTimestamp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.to_rfc3339())
    }
}
