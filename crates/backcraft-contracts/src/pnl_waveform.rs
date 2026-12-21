//! Read-only book P&L waveform: intraday P&L per KST day, one curve per day.
//! PAPER is equity-based; LIVE is realized P&L only. Mirrors the desktop TypeScript contract;
//! both sides change together.

use super::{AssetQuantity, PriceKrw, QuoteAmount, Side, SignedAmount, UtcTimestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// KST days returned when the request names no `days`.
pub const DEFAULT_PNL_WAVEFORM_DAYS: u32 = 14;
/// Server cap on `days`; larger requests are clamped to it.
pub const MAX_PNL_WAVEFORM_DAYS: u32 = 31;
/// Width of one waveform bucket.
pub const PNL_WAVEFORM_BUCKET_MINUTES: u32 = 5;
/// Newest fills kept in the window; older ones are dropped and the note says so.
pub const MAX_PNL_WAVEFORM_FILLS: usize = 2_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PnlWaveformBook {
    #[default]
    Paper,
    /// Realized P&L of the app's LIVE sessions only, net of fees, as a step curve.
    Live,
}

/// `POST /desktop/ui/pnl-waveform` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PnlWaveformRequest {
    #[serde(default)]
    pub days: Option<u32>,
    /// Defaults to `PAPER`.
    #[serde(default)]
    pub book: PnlWaveformBook,
}

/// Book P&L at the end of one bucket, relative to the day's open. LIVE: realized P&L since the
/// day's open, with a held-level point before each change so straight segments draw steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PnlWaveformPoint {
    /// Minute of the KST day at the bucket start, `0..=1435`.
    pub minute: u16,
    pub pnl_krw: SignedAmount,
}

/// One fill of the book placed on its KST day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PnlWaveformFill {
    /// Exact minute of the KST day the fill was accounted at, `0..=1439`.
    pub minute: u16,
    pub time_utc: UtcTimestamp,
    pub session_id: String,
    pub market: String,
    pub side: Side,
    pub price: PriceKrw,
    pub quantity: AssetQuantity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PnlWaveformDay {
    /// `YYYY-MM-DD` in KST (UTC+9).
    pub day_kst: String,
    /// The day's last point.
    pub pnl_krw: SignedAmount,
    pub points: Vec<PnlWaveformPoint>,
    pub fills: Vec<PnlWaveformFill>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PnlWaveformResponse {
    pub book: PnlWaveformBook,
    pub bucket_minutes: u32,
    /// Oldest first; PAPER: days with at least one account mark; LIVE: days with at least one
    /// fill. Empty when `unavailable`.
    pub days: Vec<PnlWaveformDay>,
    /// PAPER: sessions with a mark in the window; LIVE: sessions with a fill in the window.
    pub session_count: u32,
    /// PAPER: sum of each contributing session's newest equity; null when no marks. Always null
    /// for LIVE.
    pub latest_equity_krw: Option<QuoteAmount>,
    /// What was clamped, capped or skipped and, for LIVE, what the curve covers and why it is
    /// unavailable, in 합니다체; null when there is nothing to say.
    pub note_ko: Option<String>,
    /// The book has no trustworthy number for the window; `days` is empty and `note_ko` says
    /// why. Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unavailable: bool,
    pub as_of_utc: UtcTimestamp,
}
