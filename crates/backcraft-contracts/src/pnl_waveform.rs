//! Read-only paper-book P&L waveform: intraday P&L per KST day, one curve per day.
//! Mirrors the desktop TypeScript contract; both sides change together.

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PnlWaveformBook {
    Paper,
}

/// `POST /desktop/ui/pnl-waveform` request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PnlWaveformRequest {
    #[serde(default)]
    pub days: Option<u32>,
}

/// Book P&L at the end of one bucket, relative to the day's open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PnlWaveformPoint {
    /// Minute of the KST day at the bucket start, `0..=1435`.
    pub minute: u16,
    pub pnl_krw: SignedAmount,
}

/// One paper fill placed on its KST day.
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
    /// Oldest first; only days with at least one account mark.
    pub days: Vec<PnlWaveformDay>,
    /// Paper sessions with at least one mark in the window.
    pub session_count: u32,
    /// Sum of each contributing session's newest equity; null when no marks.
    pub latest_equity_krw: Option<QuoteAmount>,
    /// What was clamped, capped or skipped, in 합니다체; null when nothing was.
    pub note_ko: Option<String>,
    pub as_of_utc: UtcTimestamp,
}
