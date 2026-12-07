//! Causal position pricing, stop-loss trigger derivation, and breach evaluation.

use crate::contracts::{AssetQuantity, PositionProtectionState, PriceKrw};
use rust_decimal::Decimal;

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
        (true, Some(ref_price), Some(bps)) if bps > 0 && bps <= 10_000 => {
            let bps_dec = Decimal::from(bps);
            let ten_k = Decimal::from(10_000);
            let trigger = bps_dec
                .checked_div(ten_k)
                .and_then(|ratio| Decimal::ONE.checked_sub(ratio))
                .and_then(|factor| ref_price.get().checked_mul(factor))
                .map(|product| product.round_dp(8))
                .map(PriceKrw::new);
            match trigger {
                Some(Ok(trigger)) if trigger.get() > Decimal::ZERO => (Some(trigger), true),
                _ => (None, false),
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    #[test]
    fn uninitialized_reference_price_rejects_protection() {
        let qty = AssetQuantity::new(dec("1.5")).unwrap();
        let avg_fill = PriceKrw::new(dec("50000000")).ok();

        // Case A: Reference price is None
        let state = compute_position_protection(qty, avg_fill, None, Some(500), None);
        assert!(!state.protection_active);
        assert_eq!(state.stop_loss_trigger_price, None);

        // Case B: Reference price is Zero
        let zero_price = PriceKrw::new(dec("0")).ok();
        let state_zero = compute_position_protection(qty, avg_fill, zero_price, Some(500), None);
        assert!(!state_zero.protection_active);
        assert_eq!(state_zero.stop_loss_trigger_price, None);
    }

    #[test]
    fn valid_reference_price_calculates_exact_trigger() {
        let qty = AssetQuantity::new(dec("2.0")).unwrap();
        let avg_fill = PriceKrw::new(dec("100000000")).ok();
        let ref_price = PriceKrw::new(dec("100000000")).ok();
        let bps = Some(300); // 3% stop loss -> trigger at 97,000,000 KRW

        let state = compute_position_protection(qty, avg_fill, ref_price, bps, None);
        assert!(state.protection_active);
        assert_eq!(
            state.stop_loss_trigger_price.unwrap().get(),
            dec("97000000")
        );

        // Breach check
        let low_no_breach = PriceKrw::new(dec("97500000")).unwrap();
        let close_no_breach = PriceKrw::new(dec("98000000")).unwrap();
        assert!(!evaluate_protection_breached(
            &state,
            low_no_breach,
            close_no_breach
        ));

        let low_breach = PriceKrw::new(dec("96900000")).unwrap();
        let close_breach = PriceKrw::new(dec("97100000")).unwrap();
        assert!(evaluate_protection_breached(
            &state,
            low_breach,
            close_breach
        ));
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

        // 2. Zero price cannot be a valid PriceKrw
        let zero_res = PriceKrw::new(Decimal::ZERO);
        assert!(zero_res.is_err());

        // 3. Negative price cannot be a valid PriceKrw
        let neg_res = PriceKrw::new(dec("-50000000"));
        assert!(neg_res.is_err());

        // 4. Zero or negative holding qty -> protection_active == false
        let zero_qty = AssetQuantity::new(Decimal::ZERO).unwrap();
        let state_cash = compute_position_protection(zero_qty, avg_fill, avg_fill, Some(500), None);
        assert!(!state_cash.protection_active);
        assert!(!evaluate_protection_breached(
            &state_cash,
            candle_low,
            candle_close
        ));

        // 5. Unconfigured stop loss (bps = None or 0) -> protection_active == false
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
}
