//! Read-only session chart: the candles one LIVE or PAPER session traded on plus every fill.
//! Mirrors `desktop/ui/src/lib/contracts/session-chart.ts`; both sides change together.

use super::{
    AssetQuantity, CandleInterval, CandleRecord, PriceKrw, QuoteAmount, Side, UtcTimestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Newest candles returned when the request names no `max_candles`.
pub const DEFAULT_SESSION_CHART_CANDLES: u32 = 300;
/// Server cap on `max_candles`; larger requests are clamped to it.
pub const MAX_SESSION_CHART_CANDLES: u32 = 1_000;
/// Fills past this bound refuse the read rather than drop markers silently.
pub const MAX_SESSION_CHART_MARKERS: usize = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionChartKind {
    Live,
    Paper,
}

/// `POST /desktop/ui/session-chart` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionChartRequest {
    pub kind: SessionChartKind,
    pub session_id: String,
    #[serde(default)]
    pub max_candles: Option<u32>,
}

/// One fill on the chart time axis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionChartMarker {
    pub time_utc: UtcTimestamp,
    pub side: Side,
    pub price: PriceKrw,
    pub quantity: AssetQuantity,
    /// Null when the source recorded no per-fill KRW fee; never 0 for unknown.
    pub fee_krw: Option<QuoteAmount>,
    pub order_id: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionChartResponse {
    pub kind: SessionChartKind,
    pub session_id: String,
    pub market: String,
    pub interval: CandleInterval,
    pub candles: Vec<CandleRecord>,
    pub markers: Vec<SessionChartMarker>,
    /// Why candles are missing or partial, in 합니다체; null when complete.
    pub candles_note_ko: Option<String>,
    pub as_of_utc: UtcTimestamp,
}
