//! Read-only session chart: the candles one LIVE or PAPER session traded on plus every fill.
//! Mirrors `desktop/ui/src/lib/contracts/session-chart.ts`; both sides change together.

use super::{
    AssetQuantity, CandleInterval, CandleRecord, MarketId, PriceKrw, QuoteAmount, Side,
    SignedAmount, UtcTimestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Newest candles returned when the request names no `max_candles`.
pub const DEFAULT_SESSION_CHART_CANDLES: u32 = 300;
/// Server cap on `max_candles`; larger requests are clamped to it.
pub const MAX_SESSION_CHART_CANDLES: u32 = 1_000;
/// Fills past this bound refuse the read rather than drop markers silently.
pub const MAX_SESSION_CHART_MARKERS: usize = 4_000;
/// Native bars a `SESSION` span reads at most; a longer session is charted from its newest
/// this-many native bars with `has_older` set. Seven days of one-minute bars.
pub const MAX_SESSION_CHART_NATIVE_CANDLES: usize = 10_080;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionChartKind {
    Live,
    Paper,
}

/// Which stretch of the session the chart covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionChartSpan {
    /// The newest `max_candles` native bars, optionally ending at `end_utc`.
    #[default]
    Recent,
    /// The whole session, aggregated to the finest interval whose bar count fits `max_candles`.
    Session,
}

/// `POST /desktop/ui/session-chart` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionChartRequest {
    pub kind: SessionChartKind,
    pub session_id: String,
    #[serde(default)]
    pub max_candles: Option<u32>,
    /// One of the session's markets (exact code); absent charts the first market.
    #[serde(default)]
    pub market: Option<String>,
    /// Absent means `RECENT`.
    #[serde(default)]
    pub span: Option<SessionChartSpan>,
    /// `RECENT` only: newest bars whose close is at or before this instant.
    #[serde(default)]
    pub end_utc: Option<UtcTimestamp>,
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
    /// Set only on the last fill of a closed round trip, and it is the whole round trip's net
    /// realized P&L, not this fill's: every exit's proceeds less the cost basis they removed,
    /// less every entry and exit fee of the round trip. Absent on every other fill, earlier
    /// partial exits included, and where the ledger records none (LIVE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realized_pnl_krw: Option<SignedAmount>,
}

/// The session's open position on the charted market, as its existing projection reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionChartPosition {
    pub market: MarketId,
    pub quantity: AssetQuantity,
    pub avg_entry_price: PriceKrw,
    /// The session's evaluated hard-stop trigger; absent when no active stop exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop_price: Option<PriceKrw>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionChartResponse {
    pub kind: SessionChartKind,
    pub session_id: String,
    /// The charted market.
    pub market: String,
    /// Every market the session trades, in session order; `market` is one of them.
    pub markets: Vec<String>,
    /// The session's own decision interval.
    pub interval: CandleInterval,
    pub span: SessionChartSpan,
    /// Interval of the returned `candles`; coarser than `interval` when a `SESSION` span
    /// was aggregated.
    pub candle_interval: CandleInterval,
    pub candles: Vec<CandleRecord>,
    /// Bars exist before the first returned one.
    pub has_older: bool,
    pub markers: Vec<SessionChartMarker>,
    /// Why candles are missing or partial, in 합니다체; null when complete.
    pub candles_note_ko: Option<String>,
    /// Null when the session holds nothing on `market`, no projection reports an entry price, or
    /// the position could not be verified; then `position_note_ko` says so.
    pub open_position: Option<SessionChartPosition>,
    /// Set, in 합니다체, when the session's own records hold a quantity on `market` but
    /// `open_position` is null because that position could not be verified: unknown, not flat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_note_ko: Option<String>,
    /// The bar still forming on the live feed (`completed: false`); null unless the session is
    /// running, the span is `RECENT` without `end_utc` and the feed holds it.
    pub forming_candle: Option<CandleRecord>,
    pub as_of_utc: UtcTimestamp,
}
