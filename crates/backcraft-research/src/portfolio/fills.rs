//! Fill execution against the shared cash pool: buy reservations,
//! reservation- and volume-capped quantities, adversarial tick rounding and
//! settlement of one fill.

use super::{MarketSlot, RunnerState, SharedCash, Signal, decision_bar_at, execution_bar_index_at};
use backcraft_contracts::checked::{
    add as checked_add, div as checked_div, mul as checked_mul, sub as checked_sub,
};
use backcraft_contracts::{
    AssetQuantity, BasisPoints, CandleObservation, LabError, PortfolioFillRecord,
    PortfolioRejectionReason, PriceKrw, QuoteAmount, ReasonCode, ResolvedPlan, Side, UtcTimestamp,
    Weight,
};
use backcraft_engine::engine::execution::{bps_rate, floor_to_step, tick_for};
use rust_decimal::Decimal;

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_buy(
    slots: &mut [MarketSlot],
    cash: &mut SharedCash,
    state: &mut RunnerState,
    signal: &Signal,
    notional: Decimal,
    time: UtcTimestamp,
    plan: &ResolvedPlan,
    participation_cap: Weight,
) -> Result<(), LabError> {
    let slot = &slots[signal.slot_index];
    let bar = decision_bar_at(slot, time)
        .cloned()
        .ok_or_else(|| LabError::Internal("buy allocation lost its decision bar".into()))?;
    let fees = plan.spec.fee_policy_at(time)?;
    let fee_rate = bps_rate(fees.buy)?;
    // The reservation covers the worst-case debit: notional uplifted by the
    // price-cost rate and the fee, so the pool can never be double-spent.
    let price_cost_rate = plan_price_cost_rate(plan)?;
    let multiplier = checked_add(
        Decimal::ONE,
        checked_add(fee_rate, price_cost_rate, "reservation costs")?,
        "reservation multiplier",
    )?;
    let raw_reserved = checked_mul(notional, multiplier, "buy reservation")?;
    let free = cash.free()?;
    let reserved = raw_reserved.min(free);
    cash.reserve(reserved)?;
    let requested_qty = checked_div(notional, bar.candle.close.get(), "buy quantity")?;
    let slot_index = signal.slot_index;
    let Some(execution_index) = execution_bar_index_at(&slots[slot_index], time) else {
        cash.release(reserved)?;
        return Err(LabError::DataGap(format!(
            "execution bar missing at decision time {time}"
        )));
    };
    let Some(execution_bar) = slots[slot_index]
        .execution_bars
        .get(execution_index)
        .cloned()
    else {
        cash.release(reserved)?;
        return Err(LabError::DataGap(format!(
            "execution bar missing at decision time {time}"
        )));
    };
    let liquidity_index = execution_index.checked_sub(1).ok_or_else(|| {
        LabError::InsufficientWarmup("portfolio execution needs one prior liquidity bar".into())
    })?;
    let liquidity_source = slots[slot_index]
        .execution_bars
        .get(liquidity_index)
        .cloned()
        .ok_or_else(|| {
            LabError::InsufficientWarmup("portfolio execution needs one prior liquidity bar".into())
        })?;
    let qty = fill_quantity(
        requested_qty,
        Some(reserved),
        fee_rate,
        &execution_bar,
        &liquidity_source,
        participation_cap,
        plan,
        time,
    )?;
    execute_fill(
        &mut slots[slot_index],
        cash,
        state,
        Side::Buy,
        qty,
        Some(reserved),
        bar.candle.close.get(),
        execution_bar.candle.open.get(),
        &execution_bar,
        &liquidity_source,
        participation_cap,
        plan,
        ReasonCode::MarketFilled,
        time,
        time,
    )?;
    Ok(())
}

/// Reservation- and volume-capped fill quantity at one execution open.
#[allow(clippy::too_many_arguments)]
fn fill_quantity(
    requested_qty: Decimal,
    reserved: Option<Decimal>,
    fee_rate: Decimal,
    execution_bar: &CandleObservation,
    liquidity_source: &CandleObservation,
    participation_cap: Weight,
    plan: &ResolvedPlan,
    time: UtcTimestamp,
) -> Result<Decimal, LabError> {
    let rules = plan.spec.rules_at(time)?;
    // The cap must anticipate the exact price execute_fill will settle:
    // open uplifted by the price-cost rate and rounded up to the tick.
    let price_cost_rate = plan_price_cost_rate(plan)?;
    let multiplier = checked_add(Decimal::ONE, price_cost_rate, "worst-case multiplier")?;
    let worst_price = round_adversarial(
        checked_mul(
            execution_bar.candle.open.get(),
            multiplier,
            "worst-case price",
        )?,
        tick_for(execution_bar.candle.open.get(), rules)?,
        Side::Buy,
    )?;
    let volume_cap = checked_mul(
        liquidity_source.candle.volume.get(),
        participation_cap.get(),
        "volume cap",
    )?;
    let mut cap = volume_cap.min(requested_qty);
    if let Some(reserved) = reserved {
        let per_unit_debit = checked_mul(
            worst_price,
            checked_add(Decimal::ONE, fee_rate, "fee multiplier")?,
            "debit",
        )?;
        let reservation_cap = checked_div(reserved, per_unit_debit, "reservation cap")?;
        cap = cap.min(reservation_cap);
    }
    floor_to_step(cap, rules.quantity_step.get())
}

fn round_adversarial(value: Decimal, tick: Decimal, side: Side) -> Result<Decimal, LabError> {
    use rust_decimal::RoundingStrategy;
    if tick <= Decimal::ZERO {
        return Err(LabError::InvalidConfig("tick must be positive".into()));
    }
    let units = checked_div(value, tick, "tick units")?.round_dp_with_strategy(
        0,
        match side {
            Side::Buy => RoundingStrategy::ToPositiveInfinity,
            Side::Sell => RoundingStrategy::ToNegativeInfinity,
        },
    );
    checked_mul(units, tick, "tick-rounded price")
}

#[expect(
    clippy::too_many_lines,
    reason = "one fill settles price costs, reservations, cash, basis and facts atomically"
)]
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_fill(
    slot: &mut MarketSlot,
    cash: &mut SharedCash,
    state: &mut RunnerState,
    side: Side,
    requested_qty: Decimal,
    reserved: Option<Decimal>,
    decision_close: Decimal,
    execution_open: Decimal,
    execution_bar: &CandleObservation,
    liquidity_source: &CandleObservation,
    participation_cap: Weight,
    plan: &ResolvedPlan,
    reason: ReasonCode,
    decision_time: UtcTimestamp,
    execution_time: UtcTimestamp,
) -> Result<(), LabError> {
    let _ = reason;
    let fees = plan.spec.fee_policy_at(execution_time)?;
    let fee_bps: BasisPoints = match side {
        Side::Buy => fees.buy,
        Side::Sell => fees.sell,
    };
    let fee_rate = bps_rate(fee_bps)?;
    let price_cost_rate = plan_price_cost_rate(plan)?;
    let multiplier = match side {
        Side::Buy => checked_add(Decimal::ONE, price_cost_rate, "buy price multiplier")?,
        Side::Sell => checked_sub(Decimal::ONE, price_cost_rate, "sell price multiplier")?,
    };
    let rules = plan.spec.rules_at(execution_time)?;
    let unrounded = checked_mul(execution_open, multiplier, "cost-adjusted price")?;
    let rounded = round_adversarial(unrounded, tick_for(execution_open, rules)?, side)?;
    let price_cost = match side {
        Side::Buy => checked_sub(rounded, decision_close, "buy price cost")?,
        Side::Sell => checked_sub(decision_close, rounded, "sell price cost")?,
    };
    let volume_cap = checked_mul(
        liquidity_source.candle.volume.get(),
        participation_cap.get(),
        "volume cap",
    )?;
    let qty = floor_to_step(requested_qty.min(volume_cap), rules.quantity_step.get())?;
    let notional = checked_mul(qty, rounded, "fill notional")?;
    let price_cost_quote = checked_mul(price_cost, qty, "fill price cost quote")?;
    if qty.is_zero() || notional < rules.min_notional.get() {
        if let Some(reserved) = reserved {
            cash.release(reserved)?;
        }
        // A clipped or dust fill is a typed rejection, never a silent skip.
        let reason = if qty.is_zero() {
            PortfolioRejectionReason::RuleViolation
        } else {
            PortfolioRejectionReason::MinNotional
        };
        state.push_rejection(
            decision_time,
            &slot.market,
            side,
            Decimal::ZERO,
            checked_mul(requested_qty, rounded, "rejected notional")?,
            reason,
        )?;
        return Ok(());
    }
    let fee = checked_mul(notional, fee_rate, "fill fee")?;
    match side {
        Side::Buy => {
            if let Some(reserved) = reserved {
                cash.release(reserved)?;
            }
            let debit = checked_add(notional, fee, "buy debit")?;
            let available_cash = cash.free()?;
            if debit > available_cash {
                return Err(LabError::AccountingInvariant(format!(
                    "portfolio buy debit exceeds free cash: market={}, debit={debit}, free={available_cash}",
                    slot.market
                )));
            }
            cash.settle_buy(debit)?;
            if slot.qty.is_zero() {
                slot.open_entry_fee = Decimal::ZERO;
                slot.open_embedded_cost = Decimal::ZERO;
                slot.episode_fill_count = 0;
                slot.episode_buy_fill_count = 0;
                slot.episode_sell_fill_count = 0;
            }
            slot.qty = checked_add(slot.qty, qty, "buy quantity")?;
            slot.price_basis = checked_add(slot.price_basis, notional, "buy basis")?;
            slot.open_entry_fee = checked_add(slot.open_entry_fee, fee, "buy allocated entry fee")?;
            slot.open_embedded_cost = checked_add(
                slot.open_embedded_cost,
                price_cost_quote.max(Decimal::ZERO),
                "buy allocated embedded cost",
            )?;
            slot.buy_notional = checked_add(slot.buy_notional, notional, "buy notional")?;
            slot.episode_fill_count = slot.episode_fill_count.saturating_add(1);
            slot.episode_buy_fill_count = slot.episode_buy_fill_count.saturating_add(1);
            let fill_px = PriceKrw::new(rounded)?;
            slot.last_fill_price = Some(fill_px);
            slot.last_fill_qty = Some(AssetQuantity::new(qty)?);
            slot.last_fill_at = Some(execution_time);
            slot.last_fill_side = Some(Side::Buy);
            slot.episode_peak_price = Some(
                slot.episode_peak_price
                    .map_or(fill_px, |prior| prior.max(fill_px)),
            );
        }
        Side::Sell => {
            if qty > slot.qty {
                return Err(LabError::AccountingInvariant(format!(
                    "portfolio sell exceeds inventory: market={}, sell_qty={qty}, slot_qty={}",
                    slot.market, slot.qty
                )));
            }
            let prior_qty = slot.qty;
            let removed_basis = if qty == slot.qty {
                slot.price_basis
            } else {
                checked_mul(
                    slot.price_basis,
                    checked_div(qty, slot.qty, "sold fraction")?,
                    "removed basis",
                )?
            };
            let proceeds = checked_sub(notional, fee, "net proceeds")?;
            let realized = checked_sub(notional, removed_basis, "realized pnl")?;
            cash.settle_sell(proceeds)?;
            slot.qty = checked_sub(slot.qty, qty, "sell quantity")?;
            slot.price_basis = checked_sub(slot.price_basis, removed_basis, "remaining basis")?;
            if slot.qty.is_zero() {
                slot.price_basis = Decimal::ZERO;
                slot.open_entry_fee = Decimal::ZERO;
                slot.open_embedded_cost = Decimal::ZERO;
                slot.episode_fill_count = 0;
                slot.episode_buy_fill_count = 0;
                slot.episode_sell_fill_count = 0;
                slot.last_fill_price = None;
                slot.last_fill_qty = None;
                slot.last_fill_at = None;
                slot.last_fill_side = None;
                slot.episode_peak_price = None;
            } else {
                let retain_ratio = checked_div(slot.qty, prior_qty, "portfolio retain ratio")?;
                slot.open_entry_fee = checked_mul(
                    slot.open_entry_fee,
                    retain_ratio,
                    "retained allocated entry fee",
                )?;
                slot.open_embedded_cost = checked_mul(
                    slot.open_embedded_cost,
                    retain_ratio,
                    "retained allocated embedded cost",
                )?;
                slot.episode_fill_count = slot.episode_fill_count.saturating_add(1);
                slot.episode_sell_fill_count = slot.episode_sell_fill_count.saturating_add(1);
                slot.last_fill_price = Some(PriceKrw::new(rounded)?);
                slot.last_fill_qty = Some(AssetQuantity::new(qty)?);
                slot.last_fill_at = Some(execution_time);
                slot.last_fill_side = Some(Side::Sell);
            }
            slot.realized = checked_add(slot.realized, realized, "cumulative realized")?;
            slot.sell_notional = checked_add(slot.sell_notional, notional, "sell notional")?;
            slot.closed_trades = slot.closed_trades.saturating_add(1);
        }
    }
    slot.fees = checked_add(slot.fees, fee, "slot fees")?;
    let seq = state.next_seq()?;
    state.fills.push(PortfolioFillRecord {
        event_seq: seq,
        market: slot.market.clone(),
        side,
        price: PriceKrw::new(rounded)?,
        qty: AssetQuantity::new(qty)?,
        notional: QuoteAmount::new(notional)?,
        fee: QuoteAmount::new(fee)?,
        fee_bps,
        price_cost: backcraft_contracts::SignedAmount::new(price_cost_quote)?,
        price_difference_per_unit: Some(backcraft_contracts::SignedAmount::new(price_cost)?),
        reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
        decision_time,
        execution_time,
        source_bar_id: execution_bar.id.as_str().to_string(),
        liquidity_source_bar_id: liquidity_source.id.as_str().to_string(),
        cash_after: QuoteAmount::new(cash.total)?,
    });
    Ok(())
}

pub(super) fn plan_price_cost_rate(plan: &ResolvedPlan) -> Result<Decimal, LabError> {
    let costs = &plan.spec.costs;
    checked_div(
        checked_add(
            checked_add(
                costs.half_spread_bps.get(),
                costs.slippage_bps.get(),
                "price costs",
            )?,
            costs.impact_bps.get(),
            "price costs",
        )?,
        Decimal::from_parts(10_000, 0, 0, false, 0),
        "price cost rate",
    )
}
