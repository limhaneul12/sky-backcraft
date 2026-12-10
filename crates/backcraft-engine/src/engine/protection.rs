//! Unified mathematical authority for live/automation and backtest position protection.
//!
//! Both live automation protection checks and backtest intrabar OCO stop-loss /
//! take-profit / trailing-stop evaluation share the exact same trigger math here.

use super::execution::{round_to_tick, tick_for};
use super::intrabar::{IntrabarPointKind, intrabar_ohlc_path};
use crate::strategy::StrategyEvaluation;
use backcraft_contracts::{
    AssetQuantity, LabError, MarketRuleSnapshot, PositionProtectionPolicy, PositionProtectionState,
    PriceKrw, ReasonCode, Side, Weight,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

const BPS_DENOMINATOR: u32 = 10_000;

/// Compute a downside stop trigger `reference * (1 - bps / 10_000)` rounded to 8 dp.
///
/// Returns `None` when `reference <= 0`, `bps` is outside `1..=10_000`, or the rounded
/// trigger is not strictly positive.
#[must_use]
pub(crate) fn compute_downside_trigger(reference: PriceKrw, bps: u32) -> Option<PriceKrw> {
    if reference.get() <= Decimal::ZERO || bps == 0 || bps > BPS_DENOMINATOR {
        return None;
    }
    let bps_dec = Decimal::from(bps);
    let ten_k = Decimal::from(BPS_DENOMINATOR);
    let trigger = bps_dec
        .checked_div(ten_k)
        .and_then(|ratio| Decimal::ONE.checked_sub(ratio))
        .and_then(|factor| reference.get().checked_mul(factor))
        .map(|product| product.round_dp(8))
        .map(PriceKrw::new);
    match trigger {
        Some(Ok(price)) if price.get() > Decimal::ZERO => Some(price),
        _ => None,
    }
}

/// Compute an upside take-profit trigger `reference * (1 + bps / 10_000)` rounded to 8 dp.
#[must_use]
pub(crate) fn compute_upside_trigger(reference: PriceKrw, bps: u32) -> Option<PriceKrw> {
    if reference.get() <= Decimal::ZERO || bps == 0 || bps > 100_000 {
        return None;
    }
    let bps_dec = Decimal::from(bps);
    let ten_k = Decimal::from(BPS_DENOMINATOR);
    let trigger = bps_dec
        .checked_div(ten_k)
        .and_then(|ratio| Decimal::ONE.checked_add(ratio))
        .and_then(|factor| reference.get().checked_mul(factor))
        .map(|product| product.round_dp(8))
        .map(PriceKrw::new);
    match trigger {
        Some(Ok(price)) if price.get() > Decimal::ZERO => Some(price),
        _ => None,
    }
}

/// Computes the exact `PositionProtectionState` adhering to all pricing invariants.
///
/// # Invariant Rules
/// 1. If `actual_qty <= 0`, position is Cash: `protection_active` MUST be false.
/// 2. If `hard_stop_loss_bps` is `None` or `0`, protection is disabled: `protection_active` MUST be false.
/// 3. If `strategy_reference_price` is `None` or `<= 0`, protection CANNOT be armed:
///    `protection_active` MUST be false and `stop_loss_trigger_price` MUST be `None`.
/// 4. When armed, `stop_loss_trigger_price` is strictly:
///    `strategy_reference_price * (1 - hard_stop_loss_bps / 10,000)`.
#[must_use]
pub fn compute_position_protection(
    actual_qty: AssetQuantity,
    average_fill_price: Option<PriceKrw>,
    strategy_reference_price: Option<PriceKrw>,
    hard_stop_loss_bps: Option<u32>,
    estimated_liquidation_price: Option<PriceKrw>,
) -> PositionProtectionState {
    let has_holding = actual_qty.get() > Decimal::ZERO;
    let valid_ref = match strategy_reference_price {
        Some(price) if price.get() > Decimal::ZERO => Some(price),
        _ => None,
    };

    let (trigger_price, protection_active) = match (has_holding, valid_ref, hard_stop_loss_bps) {
        (true, Some(ref_price), Some(bps)) => match compute_downside_trigger(ref_price, bps) {
            Some(trigger) => (Some(trigger), true),
            None => (None, false),
        },
        _ => (None, false),
    };

    PositionProtectionState {
        average_fill_price,
        strategy_reference_price: valid_ref,
        stop_loss_trigger_price: trigger_price,
        estimated_liquidation_price,
        protection_active,
    }
}

/// Evaluates whether current market action has breached the stop-loss trigger.
///
/// Guaranteed to return `false` if `protection_active` is false.
#[must_use]
pub fn evaluate_protection_breached(
    protection: &PositionProtectionState,
    candle_low: PriceKrw,
    candle_close: PriceKrw,
) -> bool {
    if !protection.protection_active {
        return false;
    }
    let Some(trigger_price) = protection.stop_loss_trigger_price else {
        return false;
    };
    if trigger_price.get() <= Decimal::ZERO {
        return false;
    }
    let worst_price = candle_low.get().min(candle_close.get());
    worst_price <= trigger_price.get()
}

/// Entries held back after a hard-stop exit, counted in decision bars. The
/// one definition for backtests and automation sessions. Idle (the default)
/// changes no decision and is omitted from persisted state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReentryCooldown {
    remaining_bars: u32,
}

impl ReentryCooldown {
    /// The window that starts with a hard-stop exit; absent or 0 bars is idle.
    #[must_use]
    pub fn after_hard_stop(bars: Option<u32>) -> Self {
        Self {
            remaining_bars: bars.unwrap_or(0),
        }
    }

    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.remaining_bars == 0
    }

    /// Count one decision bar against the window. An entry it decided (a
    /// target above the held weight) is held at the held weight, and the
    /// decision names the cooldown. Returns whether an entry was held.
    pub fn hold_entry(
        &mut self,
        evaluation: &mut StrategyEvaluation,
        actual_weight: Weight,
    ) -> bool {
        if self.is_idle() {
            return false;
        }
        self.remaining_bars -= 1;
        if evaluation.constrained_target_weight <= actual_weight {
            return false;
        }
        evaluation.constrained_target_weight = actual_weight;
        evaluation.state_after = evaluation.state_before;
        evaluation.reasons.push(ReasonCode::ReentryCooldown);
        true
    }
}

/// Which leg of the OCO protection bracket triggered first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionTriggerKind {
    HardStopLoss,
    TrailingStop,
    TakeProfit,
}

impl ProtectionTriggerKind {
    #[must_use]
    pub const fn reason_code(self) -> ReasonCode {
        match self {
            Self::HardStopLoss => ReasonCode::ProtectionStopLoss,
            Self::TrailingStop => ReasonCode::ProtectionTrailingStop,
            Self::TakeProfit => ReasonCode::ProtectionTakeProfit,
        }
    }
}

/// Winning OCO trigger details for one execution bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtectionBreach {
    pub kind: ProtectionTriggerKind,
    pub(crate) trigger_price: PriceKrw,
    pub execution_reference: PriceKrw,
    pub(crate) breached_at_open: bool,
}

/// Causal outcome of walking one completed execution bar's intrabar path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProtectionBarOutcome {
    pub breach: Option<ProtectionBreach>,
    pub updated_peak: PriceKrw,
}

fn tick_round_conservative_sell(
    trigger: PriceKrw,
    rules: &MarketRuleSnapshot,
) -> Result<PriceKrw, LabError> {
    let tick = tick_for(trigger.get(), rules)?;
    let rounded = round_to_tick(trigger.get(), tick, Side::Sell)?;
    if rounded > Decimal::ZERO {
        PriceKrw::new(rounded)
    } else {
        Ok(trigger)
    }
}

/// Evaluate OCO protection (hard stop-loss, trailing stop, take-profit) causally
/// across the four ordered OHLC points of one completed execution bar.
///
/// # Errors
/// Propagates market-rule tick-rounding errors.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_bar_oco_protection(
    policy: &PositionProtectionPolicy,
    entry_reference: PriceKrw,
    prior_episode_peak: PriceKrw,
    bar_open: PriceKrw,
    bar_high: PriceKrw,
    bar_low: PriceKrw,
    bar_close: PriceKrw,
    rules: &MarketRuleSnapshot,
) -> Result<ProtectionBarOutcome, LabError> {
    let hard_stop = policy
        .hard_stop_loss_bps
        .and_then(|bps| compute_downside_trigger(entry_reference, bps));
    let take_profit = policy
        .take_profit_bps
        .and_then(|bps| compute_upside_trigger(entry_reference, bps));
    let mut running_peak = prior_episode_peak.max(entry_reference);

    let path = intrabar_ohlc_path(bar_open, bar_high, bar_low, bar_close, policy.intrabar_path);
    for point in path {
        let trailing_stop = policy
            .trailing_stop_bps
            .and_then(|bps| compute_downside_trigger(running_peak, bps));
        let effective_stop = match (hard_stop, trailing_stop) {
            (Some(hard), Some(trail)) => {
                if hard.get() >= trail.get() {
                    Some((ProtectionTriggerKind::HardStopLoss, hard))
                } else {
                    Some((ProtectionTriggerKind::TrailingStop, trail))
                }
            }
            (Some(hard), None) => Some((ProtectionTriggerKind::HardStopLoss, hard)),
            (None, Some(trail)) => Some((ProtectionTriggerKind::TrailingStop, trail)),
            (None, None) => None,
        };

        if let Some((kind, stop_trigger)) = effective_stop
            && point.price.get() <= stop_trigger.get()
        {
            let breached_at_open = point.kind == IntrabarPointKind::Open;
            let execution_reference = if breached_at_open {
                bar_open
            } else {
                tick_round_conservative_sell(stop_trigger, rules)?
            };
            return Ok(ProtectionBarOutcome {
                breach: Some(ProtectionBreach {
                    kind,
                    trigger_price: stop_trigger,
                    execution_reference,
                    breached_at_open,
                }),
                updated_peak: running_peak,
            });
        }

        if let Some(tp_trigger) = take_profit
            && point.price.get() >= tp_trigger.get()
        {
            let tp_rounded = tick_round_conservative_sell(tp_trigger, rules)?;
            let execution_reference = bar_open.max(tp_rounded);
            return Ok(ProtectionBarOutcome {
                breach: Some(ProtectionBreach {
                    kind: ProtectionTriggerKind::TakeProfit,
                    trigger_price: tp_trigger,
                    execution_reference,
                    breached_at_open: point.kind == IntrabarPointKind::Open,
                }),
                updated_peak: running_peak.max(point.price),
            });
        }

        running_peak = running_peak.max(point.price);
    }

    Ok(ProtectionBarOutcome {
        breach: None,
        updated_peak: running_peak,
    })
}
