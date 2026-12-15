//! Public market microstructure contracts: Upbit orderbooks, trade ticks,
//! deterministic tape summaries, exact-Decimal VWAP liquidity estimation, and
//! fail-closed pre-order liquidity guards.
//!
//! All economic values use exact `Decimal` wrappers serialized as decimal
//! strings. Nothing here performs I/O or depends on runtime/storage adapters.

mod liquidity;
pub use liquidity::*;

use crate::{
    AssetQuantity, LabError, MarketDataOrigin, MarketId, PriceKrw, QuoteAmount, SignedAmount,
    UtcTimestamp,
};
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Maximum depth levels accepted in an `Upbit` orderbook snapshot.
pub const MAX_ORDERBOOK_UNITS: usize = 30;
/// Default depth levels requested by `MarketMicrostructureQuery`.
pub const DEFAULT_ORDERBOOK_LEVELS: u32 = 15;
/// Maximum depth levels requestable by `MarketMicrostructureQuery`.
pub const MAX_ORDERBOOK_LEVELS: u32 = 30;
/// Default recent trade count requested by `MarketMicrostructureQuery`.
pub const DEFAULT_TRADE_LIMIT: u32 = 50;
/// Maximum recent trade count requestable by `MarketMicrostructureQuery`.
pub const MAX_TRADE_LIMIT: u32 = 200;
/// Upper bound (inclusive) for basis-point liquidity guard caps (`100%`).
pub const MAX_ORDERBOOK_GUARD_BPS: u32 = 10_000;
/// Upper bound (inclusive) for `max_orderbook_age_seconds`.
pub const MAX_ORDERBOOK_AGE_SECONDS: u32 = 300;
/// Default effective staleness cap when spread or slippage gating is enabled
/// without an explicit `max_orderbook_age_seconds`.
pub const DEFAULT_ORDERBOOK_MAX_AGE_SECONDS: u32 = 15;
/// Maximum future provider clock skew tolerated before failing closed as stale.
pub const MAX_ORDERBOOK_FUTURE_SKEW_SECONDS: i64 = 5;

const TEN_THOUSAND: u32 = 10_000;
const ONE_HUNDRED: u32 = 100;

/// Origin transport that produced a microstructure observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MicrostructureDataSource {
    RealtimeWebsocket,
    RestSnapshot,
}

/// Caller source preference for querying market microstructure snapshots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MicrostructureSourcePreference {
    #[default]
    RealtimeOrRest,
    RealtimeOnly,
    RestOnly,
}

/// Aggressor / book side using Upbit's wire convention (`ASK` = sell, `BID` = buy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TradeSide {
    Ask,
    Bid,
}

impl TradeSide {
    /// Parse `"ASK"` / `"ask"` or `"BID"` / `"bid"` fail-closed.
    ///
    /// # Errors
    ///
    /// [`LabError::ContractParse`] for any other side token.
    pub fn parse_side(value: &str) -> Result<Self, LabError> {
        if value.eq_ignore_ascii_case("ASK") {
            Ok(Self::Ask)
        } else if value.eq_ignore_ascii_case("BID") {
            Ok(Self::Bid)
        } else {
            Err(LabError::ContractParse(format!(
                "unsupported trade side (expected ASK or BID): {value}"
            )))
        }
    }
}

/// Price direction relative to `prev_closing_price`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TradeChange {
    Rise,
    Even,
    Fall,
}

impl TradeChange {
    /// Parse `"RISE"` / `"EVEN"` / `"FALL"` (case-insensitive) fail-closed.
    ///
    /// # Errors
    ///
    /// [`LabError::ContractParse`] for any other token.
    pub fn parse_change(value: &str) -> Result<Self, LabError> {
        if value.eq_ignore_ascii_case("RISE") {
            Ok(Self::Rise)
        } else if value.eq_ignore_ascii_case("EVEN") {
            Ok(Self::Even)
        } else if value.eq_ignore_ascii_case("FALL") {
            Ok(Self::Fall)
        } else {
            Err(LabError::ContractParse(format!(
                "unsupported trade change (expected RISE, EVEN, or FALL): {value}"
            )))
        }
    }

    /// Derive price direction by exact decimal comparison against `prev_closing_price`.
    #[must_use]
    pub fn from_prices(trade_price: PriceKrw, prev_closing_price: PriceKrw) -> Self {
        match trade_price.get().cmp(&prev_closing_price.get()) {
            Ordering::Greater => Self::Rise,
            Ordering::Equal => Self::Even,
            Ordering::Less => Self::Fall,
        }
    }
}

/// Single price level pairing the `i`-th ask and `i`-th bid on Upbit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderbookUnit {
    pub ask_price: PriceKrw,
    pub bid_price: PriceKrw,
    pub ask_size: AssetQuantity,
    pub bid_size: AssetQuantity,
}

/// Validated Upbit orderbook snapshot with derived exact-Decimal spread and
/// imbalance projections.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct OrderbookSnapshot {
    pub market: MarketId,
    pub provider_at_utc: UtcTimestamp,
    pub observed_at_utc: UtcTimestamp,
    pub total_ask_size: AssetQuantity,
    pub total_bid_size: AssetQuantity,
    pub best_ask_price: PriceKrw,
    pub best_bid_price: PriceKrw,
    pub mid_price_krw: PriceKrw,
    pub spread_krw: QuoteAmount,
    pub spread_bps: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imbalance_ratio: Option<SignedAmount>,
    pub units: Vec<OrderbookUnit>,
    pub origin: MarketDataOrigin,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderbookSnapshotWire {
    market: MarketId,
    provider_at_utc: UtcTimestamp,
    observed_at_utc: UtcTimestamp,
    total_ask_size: AssetQuantity,
    total_bid_size: AssetQuantity,
    best_ask_price: PriceKrw,
    best_bid_price: PriceKrw,
    mid_price_krw: PriceKrw,
    spread_krw: QuoteAmount,
    spread_bps: QuoteAmount,
    #[serde(default)]
    imbalance_ratio: Option<SignedAmount>,
    units: Vec<OrderbookUnit>,
    origin: MarketDataOrigin,
}

impl<'de> Deserialize<'de> for OrderbookSnapshot {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = OrderbookSnapshotWire::deserialize(deserializer)?;
        let snapshot = Self {
            market: raw.market,
            provider_at_utc: raw.provider_at_utc,
            observed_at_utc: raw.observed_at_utc,
            total_ask_size: raw.total_ask_size,
            total_bid_size: raw.total_bid_size,
            best_ask_price: raw.best_ask_price,
            best_bid_price: raw.best_bid_price,
            mid_price_krw: raw.mid_price_krw,
            spread_krw: raw.spread_krw,
            spread_bps: raw.spread_bps,
            imbalance_ratio: raw.imbalance_ratio,
            units: raw.units,
            origin: raw.origin,
        };
        snapshot.validate().map_err(serde::de::Error::custom)?;
        Ok(snapshot)
    }
}

struct DerivedOrderbookMetrics {
    best_ask_price: PriceKrw,
    best_bid_price: PriceKrw,
    mid_price_krw: PriceKrw,
    spread_krw: QuoteAmount,
    spread_bps: QuoteAmount,
    imbalance_ratio: Option<SignedAmount>,
}

fn validate_units_and_derive(
    total_ask_size: AssetQuantity,
    total_bid_size: AssetQuantity,
    units: &[OrderbookUnit],
) -> Result<DerivedOrderbookMetrics, LabError> {
    if units.is_empty() || units.len() > MAX_ORDERBOOK_UNITS {
        return Err(LabError::ContractParse(format!(
            "orderbook units length must be in 1..={MAX_ORDERBOOK_UNITS}, got {}",
            units.len()
        )));
    }
    let top = units[0];
    if top.ask_price.get() <= top.bid_price.get() {
        return Err(LabError::ContractParse(format!(
            "orderbook top-of-book is crossed or locked: best_ask={} <= best_bid={}",
            top.ask_price.get(),
            top.bid_price.get()
        )));
    }
    for (index, pair) in units.windows(2).enumerate() {
        if pair[1].ask_price.get() <= pair[0].ask_price.get() {
            return Err(LabError::ContractParse(format!(
                "orderbook ask prices must be strictly increasing at level {}: {} <= {}",
                index + 1,
                pair[1].ask_price.get(),
                pair[0].ask_price.get()
            )));
        }
        if pair[1].bid_price.get() >= pair[0].bid_price.get() {
            return Err(LabError::ContractParse(format!(
                "orderbook bid prices must be strictly decreasing at level {}: {} >= {}",
                index + 1,
                pair[1].bid_price.get(),
                pair[0].bid_price.get()
            )));
        }
    }

    let spread_dec = top
        .ask_price
        .get()
        .checked_sub(top.bid_price.get())
        .ok_or_else(|| LabError::AccountingInvariant("orderbook spread underflow".into()))?;
    let mid_sum = top
        .ask_price
        .get()
        .checked_add(top.bid_price.get())
        .ok_or_else(|| LabError::AccountingInvariant("orderbook mid-price overflow".into()))?;
    let mid_dec = mid_sum.checked_div(Decimal::from(2)).ok_or_else(|| {
        LabError::AccountingInvariant("orderbook mid-price division error".into())
    })?;
    let mid_price_krw = PriceKrw::new(mid_dec)?;
    let spread_krw = QuoteAmount::new(spread_dec)?;
    let spread_bps = QuoteAmount::new(liquidity::ratio_scaled_round_dp(
        spread_dec,
        mid_dec,
        Decimal::from(TEN_THOUSAND),
        4,
        "orderbook spread_bps",
    )?)?;

    let total_size = total_bid_size
        .get()
        .checked_add(total_ask_size.get())
        .ok_or_else(|| LabError::AccountingInvariant("orderbook total size overflow".into()))?;
    let imbalance_ratio = if total_size > Decimal::ZERO {
        let diff = total_bid_size
            .get()
            .checked_sub(total_ask_size.get())
            .ok_or_else(|| {
                LabError::AccountingInvariant("orderbook imbalance subtraction error".into())
            })?;
        let ratio = diff
            .checked_div(total_size)
            .ok_or_else(|| {
                LabError::AccountingInvariant("orderbook imbalance division error".into())
            })?
            .round_dp(6);
        Some(SignedAmount::new(ratio)?)
    } else {
        None
    };

    Ok(DerivedOrderbookMetrics {
        best_ask_price: top.ask_price,
        best_bid_price: top.bid_price,
        mid_price_krw,
        spread_krw,
        spread_bps,
        imbalance_ratio,
    })
}

impl OrderbookSnapshot {
    /// Construct a validated orderbook snapshot and compute all derived metrics
    /// (`best_ask_price`, `best_bid_price`, `mid_price_krw`, `spread_krw`,
    /// `spread_bps`, `imbalance_ratio`).
    ///
    /// # Errors
    ///
    /// [`LabError::ContractParse`] when `units` is empty, exceeds 30 levels,
    /// is crossed/locked, or has non-monotonic ask/bid ladders.
    pub fn build_validated(
        market: MarketId,
        provider_at_utc: UtcTimestamp,
        observed_at_utc: UtcTimestamp,
        total_ask_size: AssetQuantity,
        total_bid_size: AssetQuantity,
        units: Vec<OrderbookUnit>,
        origin: MarketDataOrigin,
    ) -> Result<Self, LabError> {
        let derived = validate_units_and_derive(total_ask_size, total_bid_size, &units)?;
        Ok(Self {
            market,
            provider_at_utc,
            observed_at_utc,
            total_ask_size,
            total_bid_size,
            best_ask_price: derived.best_ask_price,
            best_bid_price: derived.best_bid_price,
            mid_price_krw: derived.mid_price_krw,
            spread_krw: derived.spread_krw,
            spread_bps: derived.spread_bps,
            imbalance_ratio: derived.imbalance_ratio,
            units,
            origin,
        })
    }

    /// Re-verify all structural and derived invariants of an orderbook snapshot.
    ///
    /// # Errors
    ///
    /// [`LabError::ContractParse`] when units are empty/oversized, crossed or
    /// locked, non-monotonic, or inconsistent with derived top-of-book fields.
    pub fn validate(&self) -> Result<(), LabError> {
        let derived =
            validate_units_and_derive(self.total_ask_size, self.total_bid_size, &self.units)?;
        if self.best_ask_price != derived.best_ask_price
            || self.best_bid_price != derived.best_bid_price
            || self.mid_price_krw != derived.mid_price_krw
            || self.spread_krw != derived.spread_krw
            || self.spread_bps != derived.spread_bps
            || self.imbalance_ratio != derived.imbalance_ratio
        {
            return Err(LabError::ContractParse(
                "orderbook derived top-of-book or imbalance metrics do not match units/totals"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Return a cloned snapshot whose `units` are clamped to `1..=max_levels`
    /// while preserving original top-of-book prices and book totals.
    #[must_use]
    pub fn truncated(&self, max_levels: usize) -> Self {
        let keep = max_levels.clamp(1, MAX_ORDERBOOK_UNITS);
        let mut cloned = self.clone();
        cloned.units.truncate(keep);
        cloned
    }
}

/// Compute exact trade notional `(trade_price * trade_volume).round_dp(8)`.
///
/// # Errors
///
/// [`LabError::AccountingInvariant`] on decimal multiplication overflow.
pub fn compute_trade_notional_krw(
    trade_price: PriceKrw,
    trade_volume: AssetQuantity,
) -> Result<QuoteAmount, LabError> {
    let raw = trade_price
        .get()
        .checked_mul(trade_volume.get())
        .ok_or_else(|| LabError::AccountingInvariant("trade notional overflow".into()))?
        .round_dp(8);
    QuoteAmount::new(raw)
}

/// Single normalized Upbit public trade tick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TradeTick {
    pub market: MarketId,
    pub sequential_id: u64,
    pub trade_at_utc: UtcTimestamp,
    pub observed_at_utc: UtcTimestamp,
    pub trade_price: PriceKrw,
    pub trade_volume: AssetQuantity,
    pub notional_krw: QuoteAmount,
    pub ask_bid: TradeSide,
    pub change: TradeChange,
    pub change_price: SignedAmount,
    pub prev_closing_price: PriceKrw,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_ask_price: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub best_bid_price: Option<PriceKrw>,
    pub origin: MarketDataOrigin,
}

/// Deterministic summary aggregated over a bounded window of trade ticks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TradeTapeSummary {
    pub tick_count: u32,
    pub buy_tick_count: u32,
    pub sell_tick_count: u32,
    pub buy_volume: AssetQuantity,
    pub sell_volume: AssetQuantity,
    pub buy_notional_krw: QuoteAmount,
    pub sell_notional_krw: QuoteAmount,
    pub net_buy_volume: SignedAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trade_intensity_pct: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buy_volume_ratio: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_start_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_end_utc: Option<UtcTimestamp>,
}

impl TradeTapeSummary {
    /// Aggregate an arbitrary slice of trade ticks into exact-Decimal buy/sell
    /// totals, net buy volume, `trade_intensity_pct` (`None` whenever
    /// `sell_volume == 0`), and `buy_volume_ratio` (`None` when total volume is 0).
    ///
    /// # Errors
    ///
    /// [`LabError::AccountingInvariant`] when tick counts or decimal sums overflow.
    pub fn from_ticks(ticks: &[TradeTick]) -> Result<Self, LabError> {
        let tick_count = u32::try_from(ticks.len())
            .map_err(|_| LabError::AccountingInvariant("trade tick count exceeds u32".into()))?;
        let mut buy_tick_count = 0_u32;
        let mut sell_tick_count = 0_u32;
        let mut buy_volume = Decimal::ZERO;
        let mut sell_volume = Decimal::ZERO;
        let mut buy_notional = Decimal::ZERO;
        let mut sell_notional = Decimal::ZERO;
        let mut window_start: Option<UtcTimestamp> = None;
        let mut window_end: Option<UtcTimestamp> = None;

        for tick in ticks {
            match tick.ask_bid {
                TradeSide::Bid => {
                    buy_tick_count = buy_tick_count.checked_add(1).ok_or_else(|| {
                        LabError::AccountingInvariant("buy tick count overflow".into())
                    })?;
                    buy_volume =
                        buy_volume
                            .checked_add(tick.trade_volume.get())
                            .ok_or_else(|| {
                                LabError::AccountingInvariant("buy volume sum overflow".into())
                            })?;
                    buy_notional = buy_notional
                        .checked_add(tick.notional_krw.get())
                        .ok_or_else(|| {
                            LabError::AccountingInvariant("buy notional sum overflow".into())
                        })?;
                }
                TradeSide::Ask => {
                    sell_tick_count = sell_tick_count.checked_add(1).ok_or_else(|| {
                        LabError::AccountingInvariant("sell tick count overflow".into())
                    })?;
                    sell_volume = sell_volume
                        .checked_add(tick.trade_volume.get())
                        .ok_or_else(|| {
                            LabError::AccountingInvariant("sell volume sum overflow".into())
                        })?;
                    sell_notional = sell_notional
                        .checked_add(tick.notional_krw.get())
                        .ok_or_else(|| {
                            LabError::AccountingInvariant("sell notional sum overflow".into())
                        })?;
                }
            }
            window_start = Some(match window_start {
                Some(current) => current.min(tick.trade_at_utc),
                None => tick.trade_at_utc,
            });
            window_end = Some(match window_end {
                Some(current) => current.max(tick.trade_at_utc),
                None => tick.trade_at_utc,
            });
        }

        let net_buy_volume = buy_volume.checked_sub(sell_volume).ok_or_else(|| {
            LabError::AccountingInvariant("net buy volume subtraction overflow".into())
        })?;

        let trade_intensity_pct = if sell_volume > Decimal::ZERO {
            Some(QuoteAmount::new(liquidity::ratio_scaled_round_dp(
                buy_volume,
                sell_volume,
                Decimal::from(ONE_HUNDRED),
                2,
                "trade_intensity_pct",
            )?)?)
        } else {
            None
        };

        let total_volume = buy_volume
            .checked_add(sell_volume)
            .ok_or_else(|| LabError::AccountingInvariant("total trade volume overflow".into()))?;
        let buy_volume_ratio = if total_volume > Decimal::ZERO {
            let ratio = buy_volume
                .checked_div(total_volume)
                .ok_or_else(|| {
                    LabError::AccountingInvariant("buy_volume_ratio division error".into())
                })?
                .round_dp(6);
            Some(QuoteAmount::new(ratio)?)
        } else {
            None
        };

        Ok(Self {
            tick_count,
            buy_tick_count,
            sell_tick_count,
            buy_volume: AssetQuantity::new(buy_volume)?,
            sell_volume: AssetQuantity::new(sell_volume)?,
            buy_notional_krw: QuoteAmount::new(buy_notional)?,
            sell_notional_krw: QuoteAmount::new(sell_notional)?,
            net_buy_volume: SignedAmount::new(net_buy_volume)?,
            trade_intensity_pct,
            buy_volume_ratio,
            window_start_utc: window_start,
            window_end_utc: window_end,
        })
    }
}

/// Request DTO for querying live or REST-fallback market microstructure data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarketMicrostructureQuery {
    #[serde(default = "default_btc_market")]
    pub market: MarketId,
    #[serde(default)]
    pub source: MicrostructureSourcePreference,
    #[serde(default = "default_orderbook_levels")]
    pub orderbook_levels: u32,
    #[serde(default = "default_trade_limit")]
    pub trade_limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_side: Option<TradeSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_notional_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_volume: Option<AssetQuantity>,
}

impl Default for MarketMicrostructureQuery {
    fn default() -> Self {
        Self {
            market: default_btc_market(),
            source: MicrostructureSourcePreference::default(),
            orderbook_levels: default_orderbook_levels(),
            trade_limit: default_trade_limit(),
            estimate_side: None,
            estimate_notional_krw: None,
            estimate_volume: None,
        }
    }
}

impl MarketMicrostructureQuery {
    /// Validate query bounds and optional liquidity-estimate parameters.
    ///
    /// # Errors
    ///
    /// [`LabError::InvalidConfig`] when `orderbook_levels`, `trade_limit`, or
    /// estimate parameters are outside contract bounds.
    pub fn validate(&self) -> Result<(), LabError> {
        if !(1..=MAX_ORDERBOOK_LEVELS).contains(&self.orderbook_levels) {
            return Err(LabError::InvalidConfig(format!(
                "orderbook_levels must be in 1..={MAX_ORDERBOOK_LEVELS}, got {}",
                self.orderbook_levels
            )));
        }
        if !(1..=MAX_TRADE_LIMIT).contains(&self.trade_limit) {
            return Err(LabError::InvalidConfig(format!(
                "trade_limit must be in 1..={MAX_TRADE_LIMIT}, got {}",
                self.trade_limit
            )));
        }
        let _ = self.execution_target()?;
        Ok(())
    }

    /// Resolve optional estimate query parameters into a typed execution target
    /// fail-closed.
    ///
    /// # Errors
    ///
    /// [`LabError::InvalidConfig`] when estimate parameters are incomplete,
    /// mutually exclusive, non-positive, or combine `ASK` with a KRW notional.
    pub fn execution_target(&self) -> Result<Option<OrderbookExecutionTarget>, LabError> {
        match (
            self.estimate_side,
            self.estimate_notional_krw,
            self.estimate_volume,
        ) {
            (None, None, None) => Ok(None),
            (None, Some(_), _) | (None, _, Some(_)) => Err(LabError::InvalidConfig(
                "estimate_side is required when estimate_notional_krw or estimate_volume is set"
                    .into(),
            )),
            (Some(_), None, None) => Err(LabError::InvalidConfig(
                "estimate_notional_krw or estimate_volume is required when estimate_side is set"
                    .into(),
            )),
            (Some(_), Some(_), Some(_)) => Err(LabError::InvalidConfig(
                "estimate_notional_krw and estimate_volume are mutually exclusive".into(),
            )),
            (Some(TradeSide::Bid), Some(budget_krw), None) => {
                if budget_krw.get() <= Decimal::ZERO {
                    return Err(LabError::InvalidConfig(
                        "estimate_notional_krw must be > 0".into(),
                    ));
                }
                Ok(Some(OrderbookExecutionTarget::BuyQuoteBudget {
                    budget_krw,
                }))
            }
            (Some(TradeSide::Bid), None, Some(volume)) => {
                if volume.get() <= Decimal::ZERO {
                    return Err(LabError::InvalidConfig(
                        "estimate_volume must be > 0".into(),
                    ));
                }
                Ok(Some(OrderbookExecutionTarget::BuyBaseVolume { volume }))
            }
            (Some(TradeSide::Ask), None, Some(volume)) => {
                if volume.get() <= Decimal::ZERO {
                    return Err(LabError::InvalidConfig(
                        "estimate_volume must be > 0".into(),
                    ));
                }
                Ok(Some(OrderbookExecutionTarget::SellBaseVolume { volume }))
            }
            (Some(TradeSide::Ask), Some(_), None) => Err(LabError::InvalidConfig(
                "estimate_side=ASK requires estimate_volume (base asset quantity), not estimate_notional_krw"
                    .into(),
            )),
        }
    }
}

/// Response envelope combining orderbook, newest-first recent trades, trade
/// tape summary, and optional VWAP liquidity estimate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarketMicrostructureSnapshot {
    pub market: MarketId,
    pub evaluated_at_utc: UtcTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orderbook_source: Option<MicrostructureDataSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trades_source: Option<MicrostructureDataSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orderbook: Option<OrderbookSnapshot>,
    #[serde(default)]
    pub recent_trades: Vec<TradeTick>,
    pub trade_summary: TradeTapeSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liquidity_estimate: Option<OrderbookLiquidityEstimate>,
}

fn default_btc_market() -> MarketId {
    MarketId::krw_btc()
}

const fn default_orderbook_levels() -> u32 {
    DEFAULT_ORDERBOOK_LEVELS
}

const fn default_trade_limit() -> u32 {
    DEFAULT_TRADE_LIMIT
}

#[cfg(test)]
mod tests;
