//! Exact-Decimal orderbook VWAP execution walker and fail-closed pre-order
//! liquidity guard engine.

use super::{
    DEFAULT_ORDERBOOK_MAX_AGE_SECONDS, MAX_ORDERBOOK_AGE_SECONDS,
    MAX_ORDERBOOK_FUTURE_SKEW_SECONDS, MAX_ORDERBOOK_GUARD_BPS, OrderbookSnapshot, OrderbookUnit,
    TEN_THOUSAND, TradeSide,
};
use crate::{AssetQuantity, LabError, PriceKrw, QuoteAmount, UtcTimestamp};
use chrono::Duration;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Typed fail-closed reason code returned when an orderbook liquidity guard
/// rejects an order evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OrderbookGuardViolationCode {
    OrderbookUnavailable,
    OrderbookStale,
    OrderbookInvalidOrCrossed,
    InsufficientOrderbookDepth,
    OrderbookSpreadExceeded,
    OrderbookSlippageExceeded,
}

/// Target order size walked across an `OrderbookSnapshot` to estimate VWAP,
/// worst fill level, and top-of-book / mid-price slippage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OrderbookExecutionTarget {
    /// Upbit market buy (`ord_type = "price"`), consuming ask levels ascending.
    BuyQuoteBudget { budget_krw: QuoteAmount },
    /// Base-sized buy consuming ask levels ascending.
    BuyBaseVolume { volume: AssetQuantity },
    /// Base-sized sell consuming bid levels descending.
    SellBaseVolume { volume: AssetQuantity },
}

/// Exact-Decimal result of walking an orderbook against an
/// [`OrderbookExecutionTarget`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderbookLiquidityEstimate {
    pub side: TradeSide,
    pub fully_fillable: bool,
    pub levels_consumed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_quote_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_base_volume: Option<AssetQuantity>,
    pub filled_quote_krw: QuoteAmount,
    pub filled_base_volume: AssetQuantity,
    pub unfilled_quote_krw: QuoteAmount,
    pub unfilled_base_volume: AssetQuantity,
    pub reference_top_price_krw: PriceKrw,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_vwap_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_price_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_slippage_vs_top_bps: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_effective_cost_vs_mid_bps: Option<QuoteAmount>,
}

/// Optional fail-closed orderbook liquidity bounds attached to an
/// [`crate::AutomationRiskPolicy`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderbookLiquidityGuard {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_spread_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_estimated_slippage_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_orderbook_age_seconds: Option<u32>,
}

impl OrderbookLiquidityGuard {
    /// Returns `true` when at least one orderbook liquidity bound is configured.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.max_spread_bps.is_some()
            || self.max_estimated_slippage_bps.is_some()
            || self.max_orderbook_age_seconds.is_some()
    }

    /// Effective maximum orderbook age in seconds. When spread or slippage
    /// gating is enabled without an explicit age cap, defaults to `15` seconds
    /// so stale books can never bypass liquidity checks.
    #[must_use]
    pub const fn effective_max_orderbook_age_seconds(&self) -> Option<u32> {
        if let Some(age) = self.max_orderbook_age_seconds {
            Some(age)
        } else if self.max_spread_bps.is_some() || self.max_estimated_slippage_bps.is_some() {
            Some(DEFAULT_ORDERBOOK_MAX_AGE_SECONDS)
        } else {
            None
        }
    }

    /// Validate configured bounds (`1..=10_000` bps, `1..=300` seconds).
    ///
    /// # Errors
    ///
    /// [`LabError::InvalidConfig`] when any configured bound is zero or exceeds
    /// its supported range.
    pub fn validate(&self) -> Result<(), LabError> {
        if self
            .max_spread_bps
            .is_some_and(|bps| !(1..=MAX_ORDERBOOK_GUARD_BPS).contains(&bps))
        {
            return Err(LabError::InvalidConfig(format!(
                "max_spread_bps must be in 1..={MAX_ORDERBOOK_GUARD_BPS}"
            )));
        }
        if self
            .max_estimated_slippage_bps
            .is_some_and(|bps| !(1..=MAX_ORDERBOOK_GUARD_BPS).contains(&bps))
        {
            return Err(LabError::InvalidConfig(format!(
                "max_estimated_slippage_bps must be in 1..={MAX_ORDERBOOK_GUARD_BPS}"
            )));
        }
        if self
            .max_orderbook_age_seconds
            .is_some_and(|seconds| !(1..=MAX_ORDERBOOK_AGE_SECONDS).contains(&seconds))
        {
            return Err(LabError::InvalidConfig(format!(
                "max_orderbook_age_seconds must be in 1..={MAX_ORDERBOOK_AGE_SECONDS}"
            )));
        }
        Ok(())
    }
}

/// Structured fail-closed rejection produced by
/// [`evaluate_orderbook_liquidity_guard`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderbookGuardFailure {
    pub code: OrderbookGuardViolationCode,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_spread_bps: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_slippage_bps: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orderbook_age_seconds: Option<i64>,
}

impl fmt::Display for OrderbookGuardFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}: {}", self.code, self.detail)
    }
}

impl std::error::Error for OrderbookGuardFailure {}

impl OrderbookGuardFailure {
    fn new(
        code: OrderbookGuardViolationCode,
        detail: impl Into<String>,
        observed_spread_bps: Option<QuoteAmount>,
        estimated_slippage_bps: Option<QuoteAmount>,
        orderbook_age_seconds: Option<i64>,
    ) -> Self {
        Self {
            code,
            detail: detail.into(),
            observed_spread_bps,
            estimated_slippage_bps,
            orderbook_age_seconds,
        }
    }
}

struct TargetWalkSummary {
    side: TradeSide,
    reference_top_price_krw: PriceKrw,
    requested_quote_krw: Option<QuoteAmount>,
    requested_base_volume: Option<AssetQuantity>,
    filled_quote: Decimal,
    filled_base: Decimal,
    unfilled_quote: Decimal,
    unfilled_base: Decimal,
    levels_consumed: u32,
    worst_price_krw: Option<PriceKrw>,
    fully_fillable: bool,
}

fn walk_execution_target(
    snapshot: &OrderbookSnapshot,
    target: OrderbookExecutionTarget,
) -> Result<TargetWalkSummary, LabError> {
    match target {
        OrderbookExecutionTarget::BuyQuoteBudget { budget_krw } => {
            if budget_krw.get() <= Decimal::ZERO {
                return Err(LabError::InvalidConfig(
                    "orderbook execution budget_krw must be > 0".into(),
                ));
            }
            let walk = walk_buy_quote_budget(&snapshot.units, budget_krw.get())?;
            Ok(TargetWalkSummary {
                side: TradeSide::Bid,
                reference_top_price_krw: snapshot.best_ask_price,
                requested_quote_krw: Some(budget_krw),
                requested_base_volume: None,
                filled_quote: walk.filled_quote,
                filled_base: walk.filled_base,
                unfilled_quote: walk.unfilled_quote,
                unfilled_base: Decimal::ZERO,
                levels_consumed: walk.levels_consumed,
                worst_price_krw: walk.worst_price,
                fully_fillable: walk.unfilled_quote == Decimal::ZERO,
            })
        }
        OrderbookExecutionTarget::BuyBaseVolume { volume } => {
            if volume.get() <= Decimal::ZERO {
                return Err(LabError::InvalidConfig(
                    "orderbook execution buy volume must be > 0".into(),
                ));
            }
            let walk = walk_base_volume(&snapshot.units, volume.get(), TradeSide::Bid)?;
            Ok(TargetWalkSummary {
                side: TradeSide::Bid,
                reference_top_price_krw: snapshot.best_ask_price,
                requested_quote_krw: None,
                requested_base_volume: Some(volume),
                filled_quote: walk.filled_quote,
                filled_base: walk.filled_base,
                unfilled_quote: Decimal::ZERO,
                unfilled_base: walk.unfilled_base,
                levels_consumed: walk.levels_consumed,
                worst_price_krw: walk.worst_price,
                fully_fillable: walk.unfilled_base == Decimal::ZERO,
            })
        }
        OrderbookExecutionTarget::SellBaseVolume { volume } => {
            if volume.get() <= Decimal::ZERO {
                return Err(LabError::InvalidConfig(
                    "orderbook execution sell volume must be > 0".into(),
                ));
            }
            let walk = walk_base_volume(&snapshot.units, volume.get(), TradeSide::Ask)?;
            Ok(TargetWalkSummary {
                side: TradeSide::Ask,
                reference_top_price_krw: snapshot.best_bid_price,
                requested_quote_krw: None,
                requested_base_volume: Some(volume),
                filled_quote: walk.filled_quote,
                filled_base: walk.filled_base,
                unfilled_quote: Decimal::ZERO,
                unfilled_base: walk.unfilled_base,
                levels_consumed: walk.levels_consumed,
                worst_price_krw: walk.worst_price,
                fully_fillable: walk.unfilled_base == Decimal::ZERO,
            })
        }
    }
}

/// Walk an orderbook snapshot against `target` using exact `Decimal` arithmetic.
///
/// # Errors
///
/// [`LabError::ContractParse`] when `snapshot` fails validation,
/// [`LabError::InvalidConfig`] when the requested budget/volume is zero, or
/// [`LabError::AccountingInvariant`] on decimal arithmetic overflow.
pub fn estimate_orderbook_execution(
    snapshot: &OrderbookSnapshot,
    target: OrderbookExecutionTarget,
) -> Result<OrderbookLiquidityEstimate, LabError> {
    snapshot.validate()?;
    let walk = walk_execution_target(snapshot, target)?;

    let (estimated_vwap_krw, estimated_slippage_vs_top_bps, estimated_effective_cost_vs_mid_bps) =
        if walk.filled_base > Decimal::ZERO {
            let vwap_exact = walk
                .filled_quote
                .checked_div(walk.filled_base)
                .ok_or_else(|| {
                    LabError::AccountingInvariant("orderbook VWAP division error".into())
                })?;
            let slippage = bps_distance(
                vwap_exact,
                walk.reference_top_price_krw.get(),
                "estimated_slippage_vs_top_bps",
            )?;
            let effective_cost = bps_distance(
                vwap_exact,
                snapshot.mid_price_krw.get(),
                "estimated_effective_cost_vs_mid_bps",
            )?;
            (
                Some(PriceKrw::new(round_positive_dp8(vwap_exact))?),
                Some(QuoteAmount::new(slippage)?),
                Some(QuoteAmount::new(effective_cost)?),
            )
        } else {
            (None, None, None)
        };

    let filled_base_out = if walk.filled_base > Decimal::ZERO {
        round_positive_dp8(walk.filled_base)
    } else {
        Decimal::ZERO
    };
    let unfilled_base_out = if walk.unfilled_base > Decimal::ZERO {
        round_positive_dp8(walk.unfilled_base)
    } else {
        Decimal::ZERO
    };

    Ok(OrderbookLiquidityEstimate {
        side: walk.side,
        fully_fillable: walk.fully_fillable && walk.filled_base > Decimal::ZERO,
        levels_consumed: walk.levels_consumed,
        requested_quote_krw: walk.requested_quote_krw,
        requested_base_volume: walk.requested_base_volume,
        filled_quote_krw: QuoteAmount::new(round_nonneg_dp8(walk.filled_quote))?,
        filled_base_volume: AssetQuantity::new(filled_base_out)?,
        unfilled_quote_krw: QuoteAmount::new(round_nonneg_dp8(walk.unfilled_quote))?,
        unfilled_base_volume: AssetQuantity::new(unfilled_base_out)?,
        reference_top_price_krw: walk.reference_top_price_krw,
        estimated_vwap_krw,
        worst_price_krw: walk.worst_price_krw,
        estimated_slippage_vs_top_bps,
        estimated_effective_cost_vs_mid_bps,
    })
}

fn check_orderbook_freshness(
    snapshot: &OrderbookSnapshot,
    guard: &OrderbookLiquidityGuard,
    evaluated_at: UtcTimestamp,
) -> Result<i64, OrderbookGuardFailure> {
    let provider_age = evaluated_at
        .0
        .signed_duration_since(snapshot.provider_at_utc.0);
    let observed_age = evaluated_at
        .0
        .signed_duration_since(snapshot.observed_at_utc.0);
    let age_secs = provider_age.num_seconds();
    if let Some(max_age_seconds) = guard.effective_max_orderbook_age_seconds() {
        let max_age = Duration::seconds(i64::from(max_age_seconds));
        let max_future_skew = Duration::seconds(MAX_ORDERBOOK_FUTURE_SKEW_SECONDS);
        if provider_age > max_age || observed_age > max_age || provider_age < -max_future_skew {
            return Err(OrderbookGuardFailure::new(
                OrderbookGuardViolationCode::OrderbookStale,
                format!(
                    "orderbook age {age_secs}s (observed {}s) violates max_orderbook_age_seconds={max_age_seconds}s",
                    observed_age.num_seconds(),
                ),
                Some(snapshot.spread_bps),
                None,
                Some(age_secs),
            ));
        }
    }
    Ok(age_secs)
}

fn check_liquidity_estimate_bounds(
    snapshot: &OrderbookSnapshot,
    estimate: &OrderbookLiquidityEstimate,
    guard: &OrderbookLiquidityGuard,
    age_secs: i64,
) -> Result<(), OrderbookGuardFailure> {
    let spread = Some(snapshot.spread_bps);
    if let Some(max_spread_bps) = guard.max_spread_bps
        && snapshot.spread_bps.get() > Decimal::from(max_spread_bps)
    {
        return Err(OrderbookGuardFailure::new(
            OrderbookGuardViolationCode::OrderbookSpreadExceeded,
            format!(
                "orderbook spread {} bps exceeds max_spread_bps={max_spread_bps}",
                snapshot.spread_bps.get()
            ),
            spread,
            estimate.estimated_slippage_vs_top_bps,
            Some(age_secs),
        ));
    }

    if !estimate.fully_fillable {
        return Err(OrderbookGuardFailure::new(
            OrderbookGuardViolationCode::InsufficientOrderbookDepth,
            format!(
                "orderbook depth exhausted after {} levels (unfilled_quote_krw={}, unfilled_base_volume={})",
                estimate.levels_consumed,
                estimate.unfilled_quote_krw.get(),
                estimate.unfilled_base_volume.get(),
            ),
            spread,
            estimate.estimated_slippage_vs_top_bps,
            Some(age_secs),
        ));
    }

    if let Some(max_slippage_bps) = guard.max_estimated_slippage_bps {
        let Some(observed_slippage) = estimate.estimated_slippage_vs_top_bps else {
            return Err(OrderbookGuardFailure::new(
                OrderbookGuardViolationCode::InsufficientOrderbookDepth,
                "orderbook slippage could not be computed from zero filled volume",
                spread,
                None,
                Some(age_secs),
            ));
        };
        if observed_slippage.get() > Decimal::from(max_slippage_bps) {
            return Err(OrderbookGuardFailure::new(
                OrderbookGuardViolationCode::OrderbookSlippageExceeded,
                format!(
                    "estimated slippage {} bps exceeds max_estimated_slippage_bps={max_slippage_bps}",
                    observed_slippage.get()
                ),
                spread,
                Some(observed_slippage),
                Some(age_secs),
            ));
        }
    }
    Ok(())
}

/// Evaluate an orderbook snapshot against an [`OrderbookLiquidityGuard`]
/// fail-closed.
///
/// Rejects missing books (`OrderbookUnavailable`), invalid/crossed books
/// (`OrderbookInvalidOrCrossed`), stale books (`OrderbookStale`), wide spreads
/// (`OrderbookSpreadExceeded`), insufficient depth (`InsufficientOrderbookDepth`),
/// and excessive slippage (`OrderbookSlippageExceeded`).
///
/// # Errors
///
/// [`OrderbookGuardFailure`] describing the exact blocking violation and
/// observed metrics.
pub fn evaluate_orderbook_liquidity_guard(
    snapshot: Option<&OrderbookSnapshot>,
    target: OrderbookExecutionTarget,
    guard: &OrderbookLiquidityGuard,
    evaluated_at: UtcTimestamp,
) -> Result<OrderbookLiquidityEstimate, OrderbookGuardFailure> {
    if let Err(err) = guard.validate() {
        return Err(OrderbookGuardFailure::new(
            OrderbookGuardViolationCode::OrderbookInvalidOrCrossed,
            err.to_string(),
            None,
            None,
            None,
        ));
    }
    let Some(snapshot) = snapshot else {
        return Err(OrderbookGuardFailure::new(
            OrderbookGuardViolationCode::OrderbookUnavailable,
            "orderbook snapshot is unavailable",
            None,
            None,
            None,
        ));
    };
    if let Err(err) = snapshot.validate() {
        return Err(OrderbookGuardFailure::new(
            OrderbookGuardViolationCode::OrderbookInvalidOrCrossed,
            err.to_string(),
            None,
            None,
            None,
        ));
    }

    let age_secs = check_orderbook_freshness(snapshot, guard, evaluated_at)?;
    let estimate = estimate_orderbook_execution(snapshot, target).map_err(|err| {
        OrderbookGuardFailure::new(
            OrderbookGuardViolationCode::OrderbookInvalidOrCrossed,
            err.to_string(),
            Some(snapshot.spread_bps),
            None,
            Some(age_secs),
        )
    })?;
    check_liquidity_estimate_bounds(snapshot, &estimate, guard, age_secs)?;
    Ok(estimate)
}

struct QuoteWalkOutcome {
    filled_quote: Decimal,
    filled_base: Decimal,
    unfilled_quote: Decimal,
    levels_consumed: u32,
    worst_price: Option<PriceKrw>,
}

struct BaseWalkOutcome {
    filled_quote: Decimal,
    filled_base: Decimal,
    unfilled_base: Decimal,
    levels_consumed: u32,
    worst_price: Option<PriceKrw>,
}

fn walk_buy_quote_budget(
    units: &[OrderbookUnit],
    budget_krw: Decimal,
) -> Result<QuoteWalkOutcome, LabError> {
    let mut remaining_quote = budget_krw;
    let mut filled_quote = Decimal::ZERO;
    let mut filled_base = Decimal::ZERO;
    let mut levels_consumed = 0_u32;
    let mut worst_price = None;

    for level in units {
        if remaining_quote <= Decimal::ZERO {
            break;
        }
        let size = level.ask_size.get();
        if size <= Decimal::ZERO {
            continue;
        }
        let price = level.ask_price.get();
        let level_quote = price.checked_mul(size).ok_or_else(|| {
            LabError::AccountingInvariant("orderbook level quote overflow".into())
        })?;
        levels_consumed = levels_consumed
            .checked_add(1)
            .ok_or_else(|| LabError::AccountingInvariant("levels_consumed overflow".into()))?;
        worst_price = Some(level.ask_price);

        if remaining_quote <= level_quote {
            let take_quote = remaining_quote;
            let raw_take_base = take_quote.checked_div(price).ok_or_else(|| {
                LabError::AccountingInvariant("orderbook quote/price division error".into())
            })?;
            // Cap repeating quotient at 12 dp so multi-level accumulation cannot overflow
            // Decimal's 28-digit mantissa while keeping 8 dp VWAP rounding exact.
            let take_base = if raw_take_base.scale() > 12 {
                raw_take_base.round_dp(12)
            } else {
                raw_take_base
            };
            filled_quote = filled_quote
                .checked_add(take_quote)
                .ok_or_else(|| LabError::AccountingInvariant("filled_quote overflow".into()))?;
            filled_base = filled_base
                .checked_add(take_base)
                .ok_or_else(|| LabError::AccountingInvariant("filled_base overflow".into()))?;
            remaining_quote = Decimal::ZERO;
            break;
        }
        filled_quote = filled_quote
            .checked_add(level_quote)
            .ok_or_else(|| LabError::AccountingInvariant("filled_quote overflow".into()))?;
        filled_base = filled_base
            .checked_add(size)
            .ok_or_else(|| LabError::AccountingInvariant("filled_base overflow".into()))?;
        remaining_quote = remaining_quote
            .checked_sub(level_quote)
            .ok_or_else(|| LabError::AccountingInvariant("remaining_quote underflow".into()))?;
    }

    Ok(QuoteWalkOutcome {
        filled_quote,
        filled_base,
        unfilled_quote: remaining_quote,
        levels_consumed,
        worst_price,
    })
}

fn walk_base_volume(
    units: &[OrderbookUnit],
    requested_base: Decimal,
    side: TradeSide,
) -> Result<BaseWalkOutcome, LabError> {
    let mut remaining_base = requested_base;
    let mut filled_quote = Decimal::ZERO;
    let mut filled_base = Decimal::ZERO;
    let mut levels_consumed = 0_u32;
    let mut worst_price = None;

    for level in units {
        if remaining_base <= Decimal::ZERO {
            break;
        }
        let (level_price, level_size) = match side {
            TradeSide::Bid => (level.ask_price, level.ask_size.get()),
            TradeSide::Ask => (level.bid_price, level.bid_size.get()),
        };
        if level_size <= Decimal::ZERO {
            continue;
        }
        let take_base = remaining_base.min(level_size);
        let take_quote = take_base
            .checked_mul(level_price.get())
            .ok_or_else(|| LabError::AccountingInvariant("orderbook take_quote overflow".into()))?;
        filled_base = filled_base
            .checked_add(take_base)
            .ok_or_else(|| LabError::AccountingInvariant("filled_base overflow".into()))?;
        filled_quote = filled_quote
            .checked_add(take_quote)
            .ok_or_else(|| LabError::AccountingInvariant("filled_quote overflow".into()))?;
        remaining_base = remaining_base
            .checked_sub(take_base)
            .ok_or_else(|| LabError::AccountingInvariant("remaining_base underflow".into()))?;
        levels_consumed = levels_consumed
            .checked_add(1)
            .ok_or_else(|| LabError::AccountingInvariant("levels_consumed overflow".into()))?;
        worst_price = Some(level_price);
    }

    Ok(BaseWalkOutcome {
        filled_quote,
        filled_base,
        unfilled_base: remaining_base,
        levels_consumed,
        worst_price,
    })
}

fn bps_distance(value: Decimal, reference: Decimal, label: &str) -> Result<Decimal, LabError> {
    let diff = value
        .checked_sub(reference)
        .ok_or_else(|| LabError::AccountingInvariant(format!("{label} subtraction overflow")))?
        .abs();
    ratio_scaled_round_dp(diff, reference, Decimal::from(TEN_THOUSAND), 4, label)
}

/// Compute `(numerator * scale_factor / denominator).round_dp(dp)` without
/// losing precision or overflowing `Decimal` when intermediate values carry
/// full 28-digit repeating scales.
pub(super) fn ratio_scaled_round_dp(
    numerator: Decimal,
    denominator: Decimal,
    scale_factor: Decimal,
    dp: u32,
    label: &str,
) -> Result<Decimal, LabError> {
    if denominator <= Decimal::ZERO {
        return Err(LabError::AccountingInvariant(format!(
            "{label} denominator must be > 0"
        )));
    }
    let unrounded = if let Some(scaled) = numerator.checked_mul(scale_factor) {
        scaled.checked_div(denominator)
    } else {
        numerator
            .checked_div(denominator)
            .map(|ratio| ratio.round_dp(dp.saturating_add(4)))
            .and_then(|ratio| ratio.checked_mul(scale_factor))
    }
    .ok_or_else(|| LabError::AccountingInvariant(format!("{label} overflow")))?;
    Ok(unrounded.round_dp(dp))
}

fn round_nonneg_dp8(value: Decimal) -> Decimal {
    if value.scale() > 8 {
        value.round_dp(8).normalize()
    } else {
        value
    }
}

fn round_positive_dp8(value: Decimal) -> Decimal {
    if value.scale() > 8 {
        let rounded = value.round_dp(8).normalize();
        if rounded > Decimal::ZERO {
            rounded
        } else {
            value.normalize()
        }
    } else {
        value
    }
}
