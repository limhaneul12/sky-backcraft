//! Upbit Order Preview Engine.
//!
//! Validates:
//! - Canonical Upbit KRW market format (`KRW-<ASSET>`).
//! - Order side (`bid`, `ask`).
//! - Order types (`limit`, `price`, `market`).
//! - Upbit market buy parameter semantics:
//!   - `price` order type (market buy) requires `price` (KRW total amount) and no `volume`.
//!   - `market` order type (market sell) requires `volume` (coin amount) and no `price`.
//!   - `limit` order type requires both `price` and `volume`.
//! - Minimum notional: 5,000 KRW threshold enforcement.
//! - Upbit KRW tick size quantization and alignment.
//! - Fee estimation (0.05% = 5 bps).
//! - Balance sufficiency against available snapshot.
//! - Cryptographic intent digest generation (SHA-256) and short TTL (60s).

use backcraft_contracts::{
    AssetQuantity, MarketId, MicrostructureDataSource, OrderbookExecutionTarget,
    OrderbookGuardFailure, OrderbookGuardViolationCode, OrderbookLiquidityEstimate,
    OrderbookLiquidityGuard, OrderbookSnapshot, PriceKrw, QuoteAmount, TradeSide, UtcTimestamp,
    evaluate_orderbook_liquidity_guard,
};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Minimum notional required by Upbit KRW pairs: 5,000 KRW.
pub const MIN_NOTIONAL_KRW: Decimal = Decimal::from_parts(5000, 0, 0, false, 0);
/// Standard Upbit taker/maker fee rate: 0.05% (5 bps).
pub const DEFAULT_UPBIT_FEE_RATE: Decimal = Decimal::from_parts(5, 0, 0, false, 4);
/// Default preview time-to-live: 60 seconds.
pub const PREVIEW_TTL_SECONDS: i64 = 60;
/// Minimum stop distance ratio (`15 bps` = `0.15%`, greater than 3x round-trip 10 bps fee).
pub const MIN_STOP_DISTANCE_RATIO: Decimal = Decimal::from_parts(15, 0, 0, false, 4);
/// Upbit coin volume decimal scale (`0.00000001`).
pub const UPBIT_VOLUME_SCALE: u32 = 8;

/// Preview errors.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    #[error("Disallowed market: '{0}' (expected canonical Upbit KRW-<ASSET> market)")]
    DisallowedMarket(String),
    #[error("Invalid order side: '{0}' (expected 'bid' or 'ask')")]
    InvalidSide(String),
    #[error("Invalid order type: '{0}' (expected 'limit', 'price', or 'market')")]
    InvalidOrderType(String),
    #[error("Missing price for limit or market-buy order")]
    MissingPrice,
    #[error("Missing volume for limit or market-sell order")]
    MissingVolume,
    #[error("Unexpected volume provided for market-buy ('price') order")]
    UnexpectedVolume,
    #[error("Unexpected price provided for market-sell ('market') order")]
    UnexpectedPrice,
    #[error("Invalid stop-distance risk sizing: {0}")]
    InvalidStopSizing(String),
    #[error("Order notional {notional_krw} KRW is below Upbit minimum {min_krw} KRW")]
    UnderMinimumNotional {
        notional_krw: Decimal,
        min_krw: Decimal,
    },
    #[error("Price {price} does not align with Upbit tick size {tick_size} KRW")]
    InvalidTickSize { price: Decimal, tick_size: Decimal },
    #[error("Insufficient KRW balance: available {available} KRW, required {required} KRW")]
    InsufficientKrw {
        available: Decimal,
        required: Decimal,
    },
    #[error("Insufficient coin balance: available {available}, required {required}")]
    InsufficientCoin {
        available: Decimal,
        required: Decimal,
    },
    #[error("Preview expired at {expired_at}")]
    Expired { expired_at: DateTime<Utc> },
    #[error("Digest mismatch: expected '{expected}', got '{actual}'")]
    DigestMismatch { expected: String, actual: String },
    #[error("Orderbook liquidity guard rejected order ({code:?}): {detail}")]
    OrderbookLiquidityRejected {
        code: OrderbookGuardViolationCode,
        detail: String,
        failure: Box<OrderbookGuardFailure>,
    },
    #[error("Market '{market}' has an active investment warning (신규 진입 유의 종목 차단)")]
    InvestmentWarningMarketBlocked { market: String },
}

/// Optional live orderbook snapshot, instrument tick rule, investment-warning
/// status, and liquidity guard bounds passed into
/// [`OrderPreview::build_with_liquidity`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OrderPreviewLiquidityContext {
    #[serde(default)]
    pub orderbook: Option<OrderbookSnapshot>,
    #[serde(default)]
    pub orderbook_source: Option<MicrostructureDataSource>,
    #[serde(default)]
    pub guard: OrderbookLiquidityGuard,
    #[serde(default)]
    pub instrument_tick_size: Option<PriceKrw>,
    #[serde(default)]
    pub investment_warning: Option<bool>,
    #[serde(default)]
    pub allow_investment_warning: bool,
}

/// Request to preview an order.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPreviewRequest {
    pub market: String,
    pub side: String,
    pub ord_type: String,
    #[serde(default)]
    pub price: Option<Decimal>,
    #[serde(default)]
    pub volume: Option<Decimal>,
    #[serde(default)]
    pub current_krw_balance: Option<Decimal>,
    #[serde(default)]
    pub current_coin_balance: Option<Decimal>,
    #[serde(default)]
    pub stop_price: Option<Decimal>,
    #[serde(default)]
    pub max_loss_krw: Option<Decimal>,
}

/// Validated order preview output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderPreview {
    pub status: String,
    pub preview_digest: String,
    pub created_at_utc: DateTime<Utc>,
    pub valid_until_utc: DateTime<Utc>,
    pub market: String,
    pub side: String,
    pub ord_type: String,
    pub price: Option<Decimal>,
    pub volume: Option<Decimal>,
    pub calculated_notional_krw: Decimal,
    pub estimated_fee_krw: Decimal,
    pub total_required_krw: Decimal,
    pub balance_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orderbook_source: Option<MicrostructureDataSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_spread_bps: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liquidity_estimate: Option<OrderbookLiquidityEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_tick_size_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub investment_warning: Option<bool>,
}

struct ParsedPreviewOrder {
    market_id: MarketId,
    market: String,
    side: String,
    ord_type: String,
    price: Option<Decimal>,
    volume: Option<Decimal>,
    notional: Decimal,
    current_krw_balance: Option<Decimal>,
    current_coin_balance: Option<Decimal>,
    target: OrderbookExecutionTarget,
}

#[derive(Default)]
struct LiquidityEvaluationOutcome {
    orderbook_source: Option<MicrostructureDataSource>,
    observed_spread_bps: Option<QuoteAmount>,
    liquidity_estimate: Option<OrderbookLiquidityEstimate>,
    effective_tick_size_krw: Option<PriceKrw>,
    investment_warning: Option<bool>,
}

impl OrderPreview {
    /// Validate input parameters, verify rules, and generate an immutable order preview.
    ///
    /// # Errors
    /// Returns `PreviewError` on any validation failure.
    pub fn build(req: OrderPreviewRequest, now: DateTime<Utc>) -> Result<Self, PreviewError> {
        Self::build_with_liquidity(req, None, now)
    }

    /// Validate input parameters against optional orderbook depth, instrument
    /// tick size, investment-warning guard, and liquidity guard bounds, and
    /// generate an immutable order preview.
    ///
    /// # Errors
    /// Returns `PreviewError` on parameter validation failure, balance
    /// insufficiency, investment-warning market entry block, or fail-closed
    /// [`OrderbookLiquidityGuard`] rejection.
    pub fn build_with_liquidity(
        req: OrderPreviewRequest,
        liquidity: Option<OrderPreviewLiquidityContext>,
        now: DateTime<Utc>,
    ) -> Result<Self, PreviewError> {
        let instrument_tick_size = liquidity.as_ref().and_then(|ctx| ctx.instrument_tick_size);
        let ParsedPreviewOrder {
            market_id,
            market,
            side,
            ord_type,
            price,
            volume,
            mut notional,
            current_krw_balance,
            current_coin_balance,
            target,
        } = parse_validated_order(req, instrument_tick_size)?;

        if ord_type != "market" && notional < MIN_NOTIONAL_KRW {
            return Err(PreviewError::UnderMinimumNotional {
                notional_krw: notional,
                min_krw: MIN_NOTIONAL_KRW,
            });
        }

        let liquidity_outcome =
            evaluate_preview_liquidity(&market_id, &side, target, liquidity, now)?;
        if ord_type == "market"
            && let Some(estimate) = &liquidity_outcome.liquidity_estimate
            && estimate.fully_fillable
        {
            notional = estimate.filled_quote_krw.get();
        }

        // Minimum notional check (5,000 KRW), including market sell depth-derived notional.
        if notional < MIN_NOTIONAL_KRW {
            return Err(PreviewError::UnderMinimumNotional {
                notional_krw: notional,
                min_krw: MIN_NOTIONAL_KRW,
            });
        }

        // Fee calculation
        let estimated_fee = notional * DEFAULT_UPBIT_FEE_RATE;
        let total_required = if side == "bid" {
            notional + estimated_fee
        } else {
            notional
        };

        // Optional balance verification
        let balance_verified = check_balances(
            &side,
            total_required,
            volume,
            current_krw_balance,
            current_coin_balance,
        )?;

        // Expiration
        let valid_until = now + chrono::Duration::seconds(PREVIEW_TTL_SECONDS);

        // Cryptographic digest
        let digest = compute_preview_digest(&DigestParams {
            market: &market,
            side: &side,
            ord_type: &ord_type,
            price,
            volume,
            notional,
            fee: estimated_fee,
            valid_until,
            orderbook_source: liquidity_outcome.orderbook_source,
            observed_spread_bps: liquidity_outcome.observed_spread_bps,
            liquidity_estimate: liquidity_outcome.liquidity_estimate.as_ref(),
            effective_tick_size_krw: liquidity_outcome.effective_tick_size_krw,
            investment_warning: liquidity_outcome.investment_warning,
        });

        Ok(Self {
            status: "PREVIEW_VALIDATED".to_string(),
            preview_digest: digest,
            created_at_utc: now,
            valid_until_utc: valid_until,
            market,
            side,
            ord_type,
            price,
            volume,
            calculated_notional_krw: notional,
            estimated_fee_krw: estimated_fee,
            total_required_krw: total_required,
            balance_verified,
            orderbook_source: liquidity_outcome.orderbook_source,
            observed_spread_bps: liquidity_outcome.observed_spread_bps,
            liquidity_estimate: liquidity_outcome.liquidity_estimate,
            effective_tick_size_krw: liquidity_outcome.effective_tick_size_krw,
            investment_warning: liquidity_outcome.investment_warning,
        })
    }

    /// Check if this preview has expired relative to reference time.
    #[must_use]
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        now > self.valid_until_utc
    }

    /// Re-verify that digest matches the contents.
    ///
    /// # Errors
    /// Returns `PreviewError::DigestMismatch` if corrupted.
    pub fn verify_digest(&self) -> Result<(), PreviewError> {
        let expected = compute_preview_digest(&DigestParams {
            market: &self.market,
            side: &self.side,
            ord_type: &self.ord_type,
            price: self.price,
            volume: self.volume,
            notional: self.calculated_notional_krw,
            fee: self.estimated_fee_krw,
            valid_until: self.valid_until_utc,
            orderbook_source: self.orderbook_source,
            observed_spread_bps: self.observed_spread_bps,
            liquidity_estimate: self.liquidity_estimate.as_ref(),
            effective_tick_size_krw: self.effective_tick_size_krw,
            investment_warning: self.investment_warning,
        });
        if self.preview_digest == expected {
            Ok(())
        } else {
            Err(PreviewError::DigestMismatch {
                expected,
                actual: self.preview_digest.clone(),
            })
        }
    }
}

type ParsedOrderParts = (
    Option<Decimal>,
    Option<Decimal>,
    Decimal,
    OrderbookExecutionTarget,
);

fn parse_limit_preview_order(
    req: &OrderPreviewRequest,
    side: &str,
    instrument_tick_size: Option<PriceKrw>,
) -> Result<ParsedOrderParts, PreviewError> {
    let p = req.price.ok_or(PreviewError::MissingPrice)?;
    if p <= Decimal::ZERO {
        return Err(PreviewError::MissingPrice);
    }
    validate_krw_tick_size_with(p, instrument_tick_size)?;
    let v = resolve_limit_volume(
        side,
        p,
        req.volume,
        req.stop_price,
        req.max_loss_krw,
        instrument_tick_size,
    )?;
    let qty =
        AssetQuantity::new(v).map_err(|err| PreviewError::InvalidStopSizing(err.to_string()))?;
    let target = if side == "bid" {
        OrderbookExecutionTarget::BuyBaseVolume { volume: qty }
    } else {
        OrderbookExecutionTarget::SellBaseVolume { volume: qty }
    };
    Ok((Some(p), Some(v), p * v, target))
}

fn parse_market_buy_preview_order(
    req: &OrderPreviewRequest,
    side: &str,
) -> Result<ParsedOrderParts, PreviewError> {
    if side != "bid" {
        return Err(PreviewError::InvalidOrderType(format!(
            "{} (market-buy 'price' order type requires side 'bid')",
            req.ord_type
        )));
    }
    if req.stop_price.is_some() || req.max_loss_krw.is_some() {
        return Err(PreviewError::InvalidStopSizing(
            "stop_price and max_loss_krw are only supported for limit bid orders".into(),
        ));
    }
    if req.volume.is_some() {
        return Err(PreviewError::UnexpectedVolume);
    }
    let p = req.price.ok_or(PreviewError::MissingPrice)?;
    if p <= Decimal::ZERO {
        return Err(PreviewError::MissingPrice);
    }
    let budget_krw =
        QuoteAmount::new(p).map_err(|err| PreviewError::InvalidStopSizing(err.to_string()))?;
    Ok((
        Some(p),
        None,
        p,
        OrderbookExecutionTarget::BuyQuoteBudget { budget_krw },
    ))
}

fn parse_market_sell_preview_order(
    req: &OrderPreviewRequest,
    side: &str,
) -> Result<ParsedOrderParts, PreviewError> {
    if side != "ask" {
        return Err(PreviewError::InvalidOrderType(format!(
            "{} (market-sell 'market' order type requires side 'ask')",
            req.ord_type
        )));
    }
    if req.stop_price.is_some() || req.max_loss_krw.is_some() {
        return Err(PreviewError::InvalidStopSizing(
            "stop_price and max_loss_krw are only supported for limit bid orders".into(),
        ));
    }
    if req.price.is_some() {
        return Err(PreviewError::UnexpectedPrice);
    }
    let v = req.volume.ok_or(PreviewError::MissingVolume)?;
    if v <= Decimal::ZERO {
        return Err(PreviewError::MissingVolume);
    }
    let qty =
        AssetQuantity::new(v).map_err(|err| PreviewError::InvalidStopSizing(err.to_string()))?;
    // Without an orderbook snapshot, fall back to the 5,000 KRW floor; when
    // orderbook liquidity is supplied, build_with_liquidity replaces this
    // with estimate.filled_quote_krw.
    Ok((
        None,
        Some(v),
        MIN_NOTIONAL_KRW,
        OrderbookExecutionTarget::SellBaseVolume { volume: qty },
    ))
}

fn parse_validated_order(
    req: OrderPreviewRequest,
    instrument_tick_size: Option<PriceKrw>,
) -> Result<ParsedPreviewOrder, PreviewError> {
    let market = req.market.to_uppercase();
    let Ok(market_id) = MarketId::parse_upbit(&market) else {
        return Err(PreviewError::DisallowedMarket(req.market));
    };

    let side = req.side.to_lowercase();
    if !matches!(side.as_str(), "bid" | "ask") {
        return Err(PreviewError::InvalidSide(req.side));
    }

    let ord_type = req.ord_type.to_lowercase();
    let (price, volume, notional, target) = match ord_type.as_str() {
        "limit" => parse_limit_preview_order(&req, &side, instrument_tick_size)?,
        "price" => parse_market_buy_preview_order(&req, &side)?,
        "market" => parse_market_sell_preview_order(&req, &side)?,
        _ => return Err(PreviewError::InvalidOrderType(req.ord_type)),
    };

    Ok(ParsedPreviewOrder {
        market_id,
        market,
        side,
        ord_type,
        price,
        volume,
        notional,
        current_krw_balance: req.current_krw_balance,
        current_coin_balance: req.current_coin_balance,
        target,
    })
}

fn evaluate_preview_liquidity(
    market_id: &MarketId,
    side: &str,
    target: OrderbookExecutionTarget,
    liquidity: Option<OrderPreviewLiquidityContext>,
    now: DateTime<Utc>,
) -> Result<LiquidityEvaluationOutcome, PreviewError> {
    let Some(ctx) = liquidity else {
        return Ok(LiquidityEvaluationOutcome::default());
    };
    if ctx.investment_warning == Some(true) && side == "bid" && !ctx.allow_investment_warning {
        return Err(PreviewError::InvestmentWarningMarketBlocked {
            market: market_id.code(),
        });
    }
    let effective_tick_size_krw = ctx.instrument_tick_size;
    let investment_warning = ctx.investment_warning;
    if ctx.orderbook.is_none() && !ctx.guard.is_active() {
        return Ok(LiquidityEvaluationOutcome {
            effective_tick_size_krw,
            investment_warning,
            ..LiquidityEvaluationOutcome::default()
        });
    }
    if let Some(book) = &ctx.orderbook
        && book.market != *market_id
    {
        let detail = format!(
            "orderbook snapshot market {} does not match preview market {}",
            book.market, market_id
        );
        return Err(PreviewError::OrderbookLiquidityRejected {
            code: OrderbookGuardViolationCode::OrderbookInvalidOrCrossed,
            detail: detail.clone(),
            failure: Box::new(OrderbookGuardFailure {
                code: OrderbookGuardViolationCode::OrderbookInvalidOrCrossed,
                detail,
                observed_spread_bps: Some(book.spread_bps),
                estimated_slippage_bps: None,
                orderbook_age_seconds: None,
            }),
        });
    }
    let estimate = evaluate_orderbook_liquidity_guard(
        ctx.orderbook.as_ref(),
        target,
        &ctx.guard,
        UtcTimestamp(now),
    )
    .map_err(|failure| PreviewError::OrderbookLiquidityRejected {
        code: failure.code,
        detail: failure.detail.clone(),
        failure: Box::new(failure),
    })?;
    Ok(LiquidityEvaluationOutcome {
        orderbook_source: ctx.orderbook_source,
        observed_spread_bps: ctx.orderbook.as_ref().map(|book| book.spread_bps),
        liquidity_estimate: Some(estimate),
        effective_tick_size_krw,
        investment_warning,
    })
}

fn resolve_limit_volume(
    side: &str,
    price: Decimal,
    explicit_volume: Option<Decimal>,
    stop_price: Option<Decimal>,
    max_loss_krw: Option<Decimal>,
    instrument_tick_size: Option<PriceKrw>,
) -> Result<Decimal, PreviewError> {
    if stop_price.is_none() && max_loss_krw.is_none() {
        let volume = explicit_volume.ok_or(PreviewError::MissingVolume)?;
        if volume <= Decimal::ZERO {
            return Err(PreviewError::MissingVolume);
        }
        return Ok(volume);
    }

    if side != "bid" {
        return Err(PreviewError::InvalidStopSizing(
            "stop_price and max_loss_krw are only supported for limit bid orders".into(),
        ));
    }
    let (Some(stop), Some(max_loss)) = (stop_price, max_loss_krw) else {
        return Err(PreviewError::InvalidStopSizing(
            "both stop_price and max_loss_krw are required for stop-distance sizing".into(),
        ));
    };
    if stop <= Decimal::ZERO {
        return Err(PreviewError::InvalidStopSizing(
            "stop_price must be positive".into(),
        ));
    }
    if stop >= price {
        return Err(PreviewError::InvalidStopSizing(format!(
            "stop_price ({stop}) must be strictly below limit bid price ({price})"
        )));
    }
    validate_krw_tick_size_with(stop, instrument_tick_size)?;
    if max_loss <= Decimal::ZERO {
        return Err(PreviewError::InvalidStopSizing(
            "max_loss_krw must be positive".into(),
        ));
    }

    let stop_distance = price - stop;
    if stop_distance < price * MIN_STOP_DISTANCE_RATIO {
        return Err(PreviewError::InvalidStopSizing(format!(
            "stop distance ({stop_distance} KRW) is tighter than minimum 15 bps of entry price ({price} KRW)"
        )));
    }

    // Fee-inclusive loss per 1.0 coin unit stopped out at stop_price (entry + exit 5 bps fee).
    let unit_loss_krw = stop_distance + ((price + stop) * DEFAULT_UPBIT_FEE_RATE);
    let sized_volume = (max_loss / unit_loss_krw)
        .round_dp_with_strategy(UPBIT_VOLUME_SCALE, rust_decimal::RoundingStrategy::ToZero);
    if sized_volume <= Decimal::ZERO {
        return Err(PreviewError::InvalidStopSizing(
            "max_loss_krw is too small to size a positive 8-decimal coin volume".into(),
        ));
    }

    if let Some(volume) = explicit_volume {
        if volume <= Decimal::ZERO {
            return Err(PreviewError::MissingVolume);
        }
        if volume > sized_volume {
            return Err(PreviewError::InvalidStopSizing(format!(
                "explicit volume ({volume}) exceeds max_loss_krw risk-sized cap ({sized_volume})"
            )));
        }
        Ok(volume)
    } else {
        Ok(sized_volume)
    }
}

fn check_balances(
    side: &str,
    total_required: Decimal,
    volume: Option<Decimal>,
    current_krw: Option<Decimal>,
    current_coin: Option<Decimal>,
) -> Result<bool, PreviewError> {
    if side == "bid" {
        if let Some(avail_krw) = current_krw {
            if avail_krw < total_required {
                return Err(PreviewError::InsufficientKrw {
                    available: avail_krw,
                    required: total_required,
                });
            }
            return Ok(true);
        }
    } else if let Some(avail_coin) = current_coin
        && let Some(v) = volume
    {
        if avail_coin < v {
            return Err(PreviewError::InsufficientCoin {
                available: avail_coin,
                required: v,
            });
        }
        return Ok(true);
    }
    Ok(false)
}

struct DigestParams<'a> {
    market: &'a str,
    side: &'a str,
    ord_type: &'a str,
    price: Option<Decimal>,
    volume: Option<Decimal>,
    notional: Decimal,
    fee: Decimal,
    valid_until: DateTime<Utc>,
    orderbook_source: Option<MicrostructureDataSource>,
    observed_spread_bps: Option<QuoteAmount>,
    liquidity_estimate: Option<&'a OrderbookLiquidityEstimate>,
    effective_tick_size_krw: Option<PriceKrw>,
    investment_warning: Option<bool>,
}

/// Compute SHA-256 preview digest over canonical string representation.
fn compute_preview_digest(params: &DigestParams<'_>) -> String {
    use std::fmt::Write as _;

    let p_str = params
        .price
        .map_or_else(|| "NONE".into(), |p| p.to_string());
    let v_str = params
        .volume
        .map_or_else(|| "NONE".into(), |v| v.to_string());
    let mut canonical = format!(
        "{}:{}:{}:{}:{}:{}:{}:{}",
        params.market,
        params.side,
        params.ord_type,
        p_str,
        v_str,
        params.notional,
        params.fee,
        params.valid_until.to_rfc3339()
    );
    if params.orderbook_source.is_some()
        || params.observed_spread_bps.is_some()
        || params.liquidity_estimate.is_some()
    {
        let source_str = match params.orderbook_source {
            Some(MicrostructureDataSource::RealtimeWebsocket) => "REALTIME_WEBSOCKET",
            Some(MicrostructureDataSource::RestSnapshot) => "REST_SNAPSHOT",
            None => "NONE",
        };
        let spread_str = params
            .observed_spread_bps
            .map_or_else(|| "NONE".into(), |s| s.get().to_string());
        let _ = write!(canonical, "|{source_str}|{spread_str}");
        if let Some(est) = params.liquidity_estimate {
            let side_str = match est.side {
                TradeSide::Ask => "ASK",
                TradeSide::Bid => "BID",
            };
            let _ = write!(
                canonical,
                "|{side_str}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
                est.fully_fillable,
                est.levels_consumed,
                est.requested_quote_krw
                    .map_or_else(|| "NONE".into(), |v| v.get().to_string()),
                est.requested_base_volume
                    .map_or_else(|| "NONE".into(), |v| v.get().to_string()),
                est.filled_quote_krw.get(),
                est.filled_base_volume.get(),
                est.unfilled_quote_krw.get(),
                est.unfilled_base_volume.get(),
                est.reference_top_price_krw.get(),
                est.estimated_vwap_krw
                    .map_or_else(|| "NONE".into(), |v| v.get().to_string()),
                est.worst_price_krw
                    .map_or_else(|| "NONE".into(), |v| v.get().to_string()),
                est.estimated_slippage_vs_top_bps
                    .map_or_else(|| "NONE".into(), |v| v.get().to_string()),
                est.estimated_effective_cost_vs_mid_bps
                    .map_or_else(|| "NONE".into(), |v| v.get().to_string()),
            );
        } else {
            canonical.push_str("|NONE");
        }
    }
    if params.effective_tick_size_krw.is_some() || params.investment_warning.is_some() {
        let tick_str = params
            .effective_tick_size_krw
            .map_or_else(|| "NONE".into(), |tick| tick.get().to_string());
        let warn_str = params
            .investment_warning
            .map_or("NONE", |flag| if flag { "true" } else { "false" });
        let _ = write!(canonical, "|INSTRUMENT:{tick_str}|{warn_str}");
    }
    let mut hasher = Sha256::new();
    hasher.update(canonical.as_bytes());
    let result = hasher.finalize();
    crate::upbit::auth::hex_encode(&result)
}

/// Validate price against authoritative instrument tick size if supplied,
/// falling back to the generic Upbit KRW order tick table otherwise.
fn validate_krw_tick_size_with(
    price: Decimal,
    instrument_tick_size: Option<PriceKrw>,
) -> Result<(), PreviewError> {
    let tick_size =
        instrument_tick_size.map_or_else(|| get_upbit_krw_tick_size(price), PriceKrw::get);
    let remainder = price % tick_size;
    if remainder.is_zero() {
        Ok(())
    } else {
        Err(PreviewError::InvalidTickSize { price, tick_size })
    }
}

/// Upbit KRW market tick size rules.
#[must_use]
pub fn get_upbit_krw_tick_size(price: Decimal) -> Decimal {
    // Official KRW price bands effective 2025-07-31. Live automation additionally
    // requires the current instrument response and never relies on this preview table.
    let bands = [
        (Decimal::from(1_000_000), Decimal::from(1_000)),
        (Decimal::from(500_000), Decimal::from(500)),
        (Decimal::from(100_000), Decimal::from(100)),
        (Decimal::from(50_000), Decimal::from(50)),
        (Decimal::from(10_000), Decimal::from(10)),
        (Decimal::from(5_000), Decimal::from(5)),
        (Decimal::from(100), Decimal::ONE),
        (Decimal::from(10), Decimal::new(1, 1)),
        (Decimal::ONE, Decimal::new(1, 2)),
        (Decimal::new(1, 1), Decimal::new(1, 3)),
        (Decimal::new(1, 2), Decimal::new(1, 4)),
        (Decimal::new(1, 3), Decimal::new(1, 5)),
        (Decimal::new(1, 4), Decimal::new(1, 6)),
        (Decimal::new(1, 5), Decimal::new(1, 7)),
    ];
    bands
        .into_iter()
        .find(|(minimum, _)| price >= *minimum)
        .map_or(Decimal::new(1, 8), |(_, tick)| tick)
}

#[cfg(test)]
mod tests;
