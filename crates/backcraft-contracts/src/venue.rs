//! Exchange-neutral domain contracts for live and mock venue adapters.
//!
//! Concrete exchange clients (such as Upbit) map their wire DTOs and transport
//! errors into these types inside their own adapter modules so automation
//! orchestration stays decoupled from exchange-specific schemas.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Venue-neutral account balance snapshot row for one currency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VenueAccountBalance {
    pub currency: String,
    pub balance: Decimal,
    pub locked: Decimal,
    pub avg_buy_price: Decimal,
    pub avg_buy_price_modified: bool,
    pub unit_currency: String,
}

/// Venue-neutral order capability, fee, and per-market rule payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VenueOrderChance {
    pub bid_fee: Decimal,
    pub ask_fee: Decimal,
    #[serde(default)]
    pub maker_bid_fee: Option<Decimal>,
    #[serde(default)]
    pub maker_ask_fee: Option<Decimal>,
    pub market: serde_json::Value,
    pub bid_account: Option<serde_json::Value>,
    pub ask_account: Option<serde_json::Value>,
}

/// Venue-neutral constituent trade fill inside an order detail readback.
///
/// Fields the venue adds beside these (`smp_type` on a real fill) are ignored:
/// every economic fact is required here and checked by the order validator, and
/// refusing the whole fill would leave a held position unmanaged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VenueOrderTrade {
    pub market: String,
    pub uuid: String,
    pub price: Decimal,
    pub volume: Decimal,
    pub funds: Decimal,
    pub created_at: String,
    pub side: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trend: Option<String>,
}

/// Venue-neutral order acknowledgement / readback detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VenueOrderDetail {
    pub uuid: String,
    #[serde(default)]
    pub identifier: Option<String>,
    pub side: String,
    pub ord_type: String,
    pub price: Option<Decimal>,
    pub state: String,
    pub market: String,
    pub created_at: String,
    pub volume: Option<Decimal>,
    pub remaining_volume: Option<Decimal>,
    pub reserved_fee: Option<Decimal>,
    pub remaining_fee: Option<Decimal>,
    pub paid_fee: Option<Decimal>,
    pub locked: Option<Decimal>,
    pub executed_volume: Option<Decimal>,
    pub trades_count: Option<u64>,
    #[serde(default)]
    pub trades: Vec<serde_json::Value>,
}

/// Projection helper allowing exchange wire order details to pass through
/// venue-neutral validation without coupling automation logic to exchange types.
pub trait AsVenueOrderDetail {
    fn as_venue_order_detail(&self) -> Cow<'_, VenueOrderDetail>;
}

impl AsVenueOrderDetail for VenueOrderDetail {
    fn as_venue_order_detail(&self) -> Cow<'_, VenueOrderDetail> {
        Cow::Borrowed(self)
    }
}

/// Exchange-neutral venue adapter error taxonomy preserving every operational
/// category required by automation risk/reconciliation handling.
#[derive(Debug, thiserror::Error)]
pub enum VenueClientError {
    #[error("LIVE_TRADING_DISABLED: production exchange effects are not authorized")]
    LiveTradingDisabled,
    #[error("LIVE_ORDER_SENDING_DISABLED: runtime gate denied before provider POST")]
    LiveOrderControlDenied,
    #[error("LIVE_PRIVATE_ACCOUNT_NOT_READY: private account baseline/recovery is incomplete")]
    PrivateAccountNotReady,
    #[error("private open-order baseline exceeded its {limit} order bound")]
    PrivateBaselineLimit { limit: u64 },
    #[error("private REST baseline used {observed} bytes; limit is {limit}")]
    PrivateBaselineByteLimit { observed: usize, limit: usize },
    #[error(
        "provider request budget exhausted; next request allowed after {retry_after_seconds} seconds"
    )]
    RateLimited { retry_after_seconds: u64 },
    #[error(
        "provider blocked requests without a verified retry time; automatic requests suspended"
    )]
    ProviderBlocked,
    #[error("Authentication error: {0}")]
    Auth(String),
    #[error("Network failure: {0}")]
    Network(String),
    #[error("Venue API error (HTTP {status}): {body}")]
    Api { status: u16, body: String },
    #[error("JSON decode error: {0}")]
    Json(String),
    #[error("Invalid request parameters: {0}")]
    InvalidParams(String),
    #[error("Response size {observed} exceeded max limit {limit}")]
    ResponseTooLarge { observed: u64, limit: u64 },
}
