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

/// Which protection rule currently supplies the tightest active stop floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatchetedProtectionKind {
    HardStopLoss,
    BreakevenStop,
    TrailingStop,
}

impl RatchetedProtectionKind {
    /// Stable reason code persisted on breach evaluations.
    #[must_use]
    pub const fn reason_code(self) -> &'static str {
        match self {
            Self::HardStopLoss => "HARD_STOP_LOSS_BREACHED",
            Self::BreakevenStop => "BREAKEVEN_STOP_BREACHED",
            Self::TrailingStop => "TRAILING_STOP_BREACHED",
        }
    }
}

/// Combined hard-stop, breakeven, and trailing-stop evaluation with monotonic
/// episode peak tracking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RatchetedProtectionResult {
    pub state: PositionProtectionState,
    pub updated_peak: Option<PriceKrw>,
    pub active_trigger_kind: Option<RatchetedProtectionKind>,
    pub breakeven_armed: bool,
}

/// Compute the tightest active downside protection floor from hard stop-loss,
/// breakeven trigger/offset, and trailing stop, ratcheting `episode_peak_price`
/// upward only while holding a position and resetting it when flat.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn compute_ratcheted_position_protection(
    actual_qty: AssetQuantity,
    average_fill_price: Option<PriceKrw>,
    strategy_reference_price: Option<PriceKrw>,
    prior_episode_peak: Option<PriceKrw>,
    observed_high: Option<PriceKrw>,
    hard_stop_loss_bps: Option<u32>,
    trailing_stop_bps: Option<u32>,
    breakeven_trigger_bps: Option<u32>,
    breakeven_offset_bps: Option<u32>,
    estimated_liquidation_price: Option<PriceKrw>,
) -> RatchetedProtectionResult {
    let has_holding = actual_qty.get() > Decimal::ZERO;
    let valid_ref = match strategy_reference_price {
        Some(price) if price.get() > Decimal::ZERO => Some(price),
        _ => None,
    };
    let (true, Some(ref_price)) = (has_holding, valid_ref) else {
        return RatchetedProtectionResult {
            state: PositionProtectionState {
                average_fill_price,
                strategy_reference_price: valid_ref,
                stop_loss_trigger_price: None,
                estimated_liquidation_price,
                protection_active: false,
            },
            updated_peak: None,
            active_trigger_kind: None,
            breakeven_armed: false,
        };
    };

    let mut peak = prior_episode_peak.map_or(ref_price, |prior| prior.max(ref_price));
    if let Some(high) = observed_high
        && high.get() > peak.get()
    {
        peak = high;
    }

    let mut best: Option<(PriceKrw, RatchetedProtectionKind)> = None;
    let mut consider = |candidate: PriceKrw, kind: RatchetedProtectionKind| {
        if best.is_none_or(|(current, _)| candidate.get() > current.get()) {
            best = Some((candidate, kind));
        }
    };

    if let Some(bps) = hard_stop_loss_bps
        && let Some(trigger) = compute_downside_trigger(ref_price, bps)
    {
        consider(trigger, RatchetedProtectionKind::HardStopLoss);
    }

    let mut breakeven_armed = false;
    if let Some(trigger_bps) = breakeven_trigger_bps
        && let Some(arm_price) = compute_upside_trigger(ref_price, trigger_bps)
        && peak.get() >= arm_price.get()
    {
        breakeven_armed = true;
        let offset_bps = breakeven_offset_bps.unwrap_or(0);
        let floor = if offset_bps == 0 {
            Some(ref_price)
        } else {
            compute_upside_trigger(ref_price, offset_bps)
        };
        if let Some(trigger) = floor {
            consider(trigger, RatchetedProtectionKind::BreakevenStop);
        }
    }

    if let Some(bps) = trailing_stop_bps
        && let Some(trigger) = compute_downside_trigger(peak, bps)
    {
        consider(trigger, RatchetedProtectionKind::TrailingStop);
    }

    let (stop_loss_trigger_price, active_trigger_kind, protection_active) = match best {
        Some((price, kind)) => (Some(price), Some(kind), true),
        None => (None, None, false),
    };
    RatchetedProtectionResult {
        state: PositionProtectionState {
            average_fill_price,
            strategy_reference_price: Some(ref_price),
            stop_loss_trigger_price,
            estimated_liquidation_price,
            protection_active,
        },
        updated_peak: Some(peak),
        active_trigger_kind,
        breakeven_armed,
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

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    #[test]
    fn adversarial_none_zero_negative_reference_prices() {
        let qty = AssetQuantity::new(dec("1.0")).unwrap();
        let avg_fill = PriceKrw::new(dec("50000000")).ok();
        let candle_low = PriceKrw::new(dec("10000000")).unwrap();
        let candle_close = PriceKrw::new(dec("20000000")).unwrap();

        // 1. None reference price -> protection_active == false, breach evaluation == false
        let state_none = compute_position_protection(qty, avg_fill, None, Some(500), None);
        assert!(!state_none.protection_active);
        assert_eq!(state_none.stop_loss_trigger_price, None);
        assert!(!evaluate_protection_breached(
            &state_none,
            candle_low,
            candle_close
        ));

        // 2. Zero or negative holding qty -> protection_active == false
        let zero_qty = AssetQuantity::new(Decimal::ZERO).unwrap();
        let state_cash = compute_position_protection(zero_qty, avg_fill, avg_fill, Some(500), None);
        assert!(!state_cash.protection_active);
        assert!(!evaluate_protection_breached(
            &state_cash,
            candle_low,
            candle_close
        ));

        // 3. Unconfigured stop loss (bps = None or 0) -> protection_active == false
        let state_no_bps = compute_position_protection(qty, avg_fill, avg_fill, None, None);
        assert!(!state_no_bps.protection_active);
        assert!(!evaluate_protection_breached(
            &state_no_bps,
            candle_low,
            candle_close
        ));

        let state_zero_bps = compute_position_protection(qty, avg_fill, avg_fill, Some(0), None);
        assert!(!state_zero_bps.protection_active);
        assert!(!evaluate_protection_breached(
            &state_zero_bps,
            candle_low,
            candle_close
        ));
    }

    #[test]
    fn adversarial_extreme_prices_and_precision() {
        let qty = AssetQuantity::new(dec("1.0")).unwrap();
        let avg_fill = PriceKrw::new(dec("50000000")).ok();

        // 1. Minimum precision price: 1e-8 (1 satoshi)
        let satoshi = PriceKrw::new(dec("0.00000001")).unwrap();

        // 1a. 1% stop loss (100 bps) on 0.00000001
        // 0.00000001 * 0.99 = 0.0000000099 -> round_dp(8) rounds to 0.00000001!
        let state_satoshi_1pct =
            compute_position_protection(qty, avg_fill, Some(satoshi), Some(100), None);
        assert!(state_satoshi_1pct.protection_active);
        assert_eq!(
            state_satoshi_1pct.stop_loss_trigger_price.unwrap().get(),
            dec("0.00000001")
        );

        // At 0.00000001, since trigger rounded up to 0.00000001, market price 0.00000001 triggers breach!
        let low_sat = PriceKrw::new(dec("0.00000001")).unwrap();
        let close_sat = PriceKrw::new(dec("0.00000001")).unwrap();
        assert!(evaluate_protection_breached(
            &state_satoshi_1pct,
            low_sat,
            close_sat
        ));

        // 1b. 50% stop loss (5000 bps) on 0.00000001
        // 0.00000001 * 0.5 = 0.000000005 -> round_dp(8) rounds to 0.00000000 (Banker's rounding to even)
        // Since PriceKrw::new(0) fails, protection_active becomes false!
        let state_satoshi_50pct =
            compute_position_protection(qty, avg_fill, Some(satoshi), Some(5000), None);
        assert!(!state_satoshi_50pct.protection_active);
        assert_eq!(state_satoshi_50pct.stop_loss_trigger_price, None);

        // 2. Maximum precision decimals (8 fractional digits)
        let high_prec = PriceKrw::new(dec("12345678.87654321")).unwrap();
        let state_prec =
            compute_position_protection(qty, avg_fill, Some(high_prec), Some(300), None);
        assert!(state_prec.protection_active);
        // 12345678.87654321 * 0.97 = 11975308.5102469137 -> round_dp(8) = 11975308.51024691
        assert_eq!(
            state_prec.stop_loss_trigger_price.unwrap().get(),
            dec("11975308.51024691")
        );

        // 3. Extreme price: Decimal::MAX
        let max_price = PriceKrw::new(Decimal::MAX).unwrap();
        let max_protection = std::panic::catch_unwind(|| {
            compute_position_protection(qty, avg_fill, Some(max_price), Some(300), None)
        });
        assert!(max_protection.is_ok());
        let max_state = max_protection.unwrap();
        assert!(max_state.protection_active);
        assert_eq!(
            max_state.stop_loss_trigger_price.unwrap().get(),
            dec("76851317638836407465737631825")
        );

        // Full 10,000 bps (100%) stop loss yields zero trigger -> protection_active == false
        let full_stop =
            compute_position_protection(qty, avg_fill, Some(max_price), Some(10_000), None);
        assert!(!full_stop.protection_active);
        assert_eq!(full_stop.stop_loss_trigger_price, None);
    }

    #[test]
    fn adversarial_rapid_intra_bar_drops_with_close_recovery() {
        let qty = AssetQuantity::new(dec("1.0")).unwrap();
        let ref_price = PriceKrw::new(dec("100000000")).ok();
        let bps = Some(300); // 3% stop loss -> trigger at 97,000,000 KRW
        let state = compute_position_protection(qty, ref_price, ref_price, bps, None);
        assert!(state.protection_active);
        assert_eq!(
            state.stop_loss_trigger_price.unwrap().get(),
            dec("97000000")
        );

        // Scenario 1: Intra-bar drop below stop price, close recovers above stop price
        // candle_low = 96,000,000 (breaches 97M)
        // candle_close = 98,000,000 (recovers above 97M)
        let low_drop = PriceKrw::new(dec("96000000")).unwrap();
        let close_recovered = PriceKrw::new(dec("98000000")).unwrap();
        let breached = evaluate_protection_breached(&state, low_drop, close_recovered);
        assert!(
            breached,
            "Intra-bar drop below stop price must trigger breach even if close recovered above stop price"
        );

        // Scenario 2: Candle low touches trigger price exactly, close above
        let low_touch = PriceKrw::new(dec("97000000")).unwrap();
        let close_touch = PriceKrw::new(dec("99000000")).unwrap();
        assert!(
            evaluate_protection_breached(&state, low_touch, close_touch),
            "Exact touch of stop price must breach"
        );

        // Scenario 3: Candle low strictly above trigger price, close above
        let low_safe = PriceKrw::new(dec("97000001")).unwrap();
        let close_safe = PriceKrw::new(dec("99000000")).unwrap();
        assert!(
            !evaluate_protection_breached(&state, low_safe, close_safe),
            "Low above stop price must not breach"
        );

        // Scenario 4: Inactive protection does not breach even on extreme low price
        let inactive_state = PositionProtectionState::inactive(None, None);
        let low_extreme = PriceKrw::new(dec("1")).unwrap();
        let close_extreme = PriceKrw::new(dec("1")).unwrap();
        assert!(!evaluate_protection_breached(
            &inactive_state,
            low_extreme,
            close_extreme
        ));
    }

    #[test]
    fn adversarial_partial_fills_average_price_separation() {
        let qty1 = AssetQuantity::new(dec("1.0")).unwrap();
        let strat_ref = PriceKrw::new(dec("100000000")).ok();
        let initial_fill = PriceKrw::new(dec("100000000")).ok();
        let bps = Some(300); // 3% -> 97,000,000 KRW

        let state1 = compute_position_protection(qty1, initial_fill, strat_ref, bps, None);
        assert_eq!(state1.average_fill_price, initial_fill);
        assert_eq!(state1.strategy_reference_price, strat_ref);
        assert_eq!(
            state1.stop_loss_trigger_price.unwrap().get(),
            dec("97000000")
        );

        // Subsequent partial fill at higher price (106M), pushing average fill to 103M
        let qty2 = AssetQuantity::new(dec("2.0")).unwrap();
        let updated_avg_fill = PriceKrw::new(dec("103000000")).ok();

        // compute_position_protection preserves strategy_reference_price
        let state2 = compute_position_protection(qty2, updated_avg_fill, strat_ref, bps, None);
        assert_eq!(state2.average_fill_price, updated_avg_fill);
        assert_eq!(state2.strategy_reference_price, strat_ref);
        assert_ne!(state2.average_fill_price, state2.strategy_reference_price);
        // Trigger price MUST remain based on strategy_reference_price (100M -> 97M), NOT average_fill (103M -> 99.91M)
        assert_eq!(
            state2.stop_loss_trigger_price.unwrap().get(),
            dec("97000000")
        );
        assert_ne!(
            state2.stop_loss_trigger_price.unwrap().get(),
            dec("99910000")
        );
    }

    #[test]
    fn ratcheted_protection_advances_hard_to_breakeven_to_trailing_and_resets_when_flat() {
        let qty = AssetQuantity::new(dec("1.0")).unwrap();
        let entry = PriceKrw::new(dec("100000")).unwrap();
        let px = |s: &str| PriceKrw::new(dec(s)).unwrap();
        let eval = |peak: Option<PriceKrw>, price: &str| {
            compute_ratcheted_position_protection(
                qty,
                Some(entry),
                Some(entry),
                peak,
                Some(px(price)),
                Some(300),
                Some(500),
                Some(200),
                Some(25),
                None,
            )
        };

        // 1. Right at entry: hard stop 300 bps (97,000) beats trailing 500 bps (95,000); breakeven not armed (+200 bps = 102,000).
        let r1 = eval(None, "101000");
        assert!(r1.state.protection_active && !r1.breakeven_armed);
        assert_eq!(r1.updated_peak, Some(px("101000")));
        assert_eq!(
            r1.active_trigger_kind,
            Some(RatchetedProtectionKind::HardStopLoss)
        );
        assert_eq!(
            r1.state.stop_loss_trigger_price.unwrap().get(),
            dec("97000")
        );

        // 2. Price rallies to 103,000 (+3% >= +2% trigger): breakeven arms at 100,250 (+25 bps) > trailing 97,850 > hard 97,000.
        let r2 = eval(r1.updated_peak, "103000");
        assert!(r2.breakeven_armed);
        assert_eq!(r2.updated_peak, Some(px("103000")));
        assert_eq!(
            r2.active_trigger_kind,
            Some(RatchetedProtectionKind::BreakevenStop)
        );
        assert_eq!(
            r2.state.stop_loss_trigger_price.unwrap().get(),
            dec("100250")
        );

        // 3. Price surges to 110,000 then pulls back to 106,000: peak stays 110,000, trailing 500 bps = 104,500 > breakeven 100,250.
        let r3 = eval(r2.updated_peak, "110000");
        assert_eq!(r3.updated_peak, Some(px("110000")));
        assert_eq!(
            r3.active_trigger_kind,
            Some(RatchetedProtectionKind::TrailingStop)
        );
        assert_eq!(
            r3.state.stop_loss_trigger_price.unwrap().get(),
            dec("104500")
        );

        // Pullback to 106,000 never lowers the peak or trailing floor.
        let r4 = eval(r3.updated_peak, "106000");
        assert_eq!(r4.updated_peak, Some(px("110000")));
        assert_eq!(
            r4.state.stop_loss_trigger_price.unwrap().get(),
            dec("104500")
        );
        assert!(evaluate_protection_breached(
            &r4.state,
            px("104500"),
            px("104500"),
        ));

        // 4. Flat position clears peak and disables protection.
        let flat = compute_ratcheted_position_protection(
            AssetQuantity::new(Decimal::ZERO).unwrap(),
            None,
            Some(entry),
            r4.updated_peak,
            Some(px("120000")),
            Some(300),
            Some(500),
            Some(200),
            Some(25),
            None,
        );
        assert!(!flat.state.protection_active && !flat.breakeven_armed);
        assert_eq!(flat.updated_peak, None);
        assert_eq!(flat.active_trigger_kind, None);
    }
}
