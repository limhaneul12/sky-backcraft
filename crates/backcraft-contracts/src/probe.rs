//! Upbit public candle probe request count, candle record and probe report.

use crate::{AssetQuantity, CandleInterval, LabError, PriceKrw, QuoteAmount, UtcTimestamp};
use serde::{Deserialize, Serialize};

/// Completed-candle count. Upbit's limit is 200; reserve one forming candle.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct ProbeCount(u32);

impl schemars::JsonSchema for ProbeCount {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ProbeCount".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({"type": "integer", "minimum": 1, "maximum": 199})
    }
}

impl ProbeCount {
    #[must_use]
    pub fn get(self) -> u32 {
        self.0
    }
}

impl Default for ProbeCount {
    fn default() -> Self {
        Self(2)
    }
}

impl TryFrom<u32> for ProbeCount {
    type Error = LabError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        if !(1..=199).contains(&value) {
            return Err(LabError::InvalidConfig(format!(
                "count must be in 1..=199, got {value}"
            )));
        }
        Ok(Self(value))
    }
}

impl From<ProbeCount> for u32 {
    fn from(value: ProbeCount) -> Self {
        value.get()
    }
}

/// Origin of market data observations (F02 state vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MarketDataOrigin {
    ExchangeObserved,
    SyntheticTestOnly,
}

/// One normalized completed-candle record (Batch A probe shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CandleRecord {
    pub market: String,
    pub interval: CandleInterval,
    /// Candle half-open interval `[open_time, close_time)`.
    pub open_time_utc: UtcTimestamp,
    pub close_time_utc: UtcTimestamp,
    #[schemars(with = "String")]
    pub open: PriceKrw,
    #[schemars(with = "String")]
    pub high: PriceKrw,
    #[schemars(with = "String")]
    pub low: PriceKrw,
    #[schemars(with = "String")]
    pub close: PriceKrw,
    #[schemars(with = "String")]
    pub volume: AssetQuantity,
    pub quote_turnover: QuoteAmount,
    /// True only when `close_time` <= `fetched_at` at parse time.
    pub completed: bool,
}

/// Result of one actual `Upbit` public API probe.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProbeReport {
    pub market: String,
    pub interval: CandleInterval,
    pub requested_completed_count: u32,
    pub fetched_at: UtcTimestamp,
    pub source_url: String,
    pub http_status: u16,
    pub raw_sha256: String,
    /// Path of the preserved raw response (absolute when `data_root` is absolute).
    pub raw_file: Option<String>,
    /// `Upbit` rate-limit accounting header, when present.
    pub remaining_req: Option<String>,
    pub origin: MarketDataOrigin,
    pub candles: Vec<CandleRecord>,
}
