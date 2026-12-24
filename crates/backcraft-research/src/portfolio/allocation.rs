//! Shared-capital arbitration and sizing: signal ordering, sells before
//! buys, pro-rata or ranked buy allocation and the typed binding reason of
//! every rejected buy.

use super::fills::{execute_buy, execute_fill, plan_price_cost_rate};
use super::{
    MarketSlot, RunnerState, SharedCash, Signal, close_at, decision_bar_at, execution_bar_index_at,
    mark_state,
};
use backcraft_contracts::checked::{
    add as checked_add, div as checked_div, mul as checked_mul, sub as checked_sub,
};
use backcraft_contracts::{
    ArbitrationPolicy, LabError, PortfolioRejectionReason, ReasonCode, ResolvedPlan, Side,
    UtcTimestamp, Weight,
};
use backcraft_engine::engine::execution::bps_rate;
use rust_decimal::Decimal;

/// Deterministic arbitration across simultaneous signals, then immediate
/// next-bar-open fills at the shared execution instant.
#[expect(
    clippy::too_many_lines,
    reason = "arbitration, reservation and fill settlement form one atomic allocation round"
)]
#[allow(clippy::too_many_arguments)]
pub(super) fn arbitrate_and_fill(
    slots: &mut [MarketSlot],
    cash: &mut SharedCash,
    state: &mut RunnerState,
    signals: &[Signal],
    time: UtcTimestamp,
    plan: &ResolvedPlan,
    participation_cap: Weight,
    regime_gross_cap: Option<Weight>,
) -> Result<(), LabError> {
    if signals.is_empty() {
        return Ok(());
    }
    let marked = mark_state(slots, cash.total, time)?;
    let equity = marked.equity;
    let mut ordered: Vec<&Signal> = signals.iter().collect();
    match state.spec.arbitration {
        ArbitrationPolicy::ScoreRanked => {
            ordered.sort_by(|left, right| {
                right
                    .raw_target
                    .partial_cmp(&left.raw_target)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        priority_of(state, slots, left).cmp(&priority_of(state, slots, right))
                    })
                    .then_with(|| {
                        slots[left.slot_index]
                            .market
                            .code()
                            .cmp(&slots[right.slot_index].market.code())
                    })
            });
        }
        ArbitrationPolicy::Priority | ArbitrationPolicy::ProRata => {
            ordered.sort_by(|left, right| {
                priority_of(state, slots, left)
                    .cmp(&priority_of(state, slots, right))
                    .then_with(|| {
                        slots[left.slot_index]
                            .market
                            .code()
                            .cmp(&slots[right.slot_index].market.code())
                    })
            });
        }
    }
    // Sells first: they release cash for the competing buys.
    let mut sells = Vec::new();
    let mut buys = Vec::new();
    for signal in &ordered {
        let weight = current_weight(slots, signal.slot_index, equity, time)?;
        if signal.target < weight {
            sells.push(*signal);
        } else if signal.target > weight {
            buys.push(*signal);
        }
    }
    for (rank, signal) in sells.iter().enumerate() {
        let slot = &slots[signal.slot_index];
        let bar = decision_bar_at(slot, time)
            .cloned()
            .ok_or_else(|| LabError::Internal("sell signal lost its decision bar".into()))?;
        let position_value = checked_mul(slot.qty, bar.candle.close.get(), "position value")?;
        let target_value = checked_mul(signal.target, equity, "target value")?;
        let requested = checked_sub(position_value, target_value.max(Decimal::ZERO), "sell gap")?;
        state.push_intent(
            time,
            &slot.market,
            Side::Sell,
            signal.target,
            requested,
            u32::try_from(rank).map_err(|_| LabError::ResourceLimit("rank overflow".into()))?,
        )?;
        let qty = checked_div(requested, bar.candle.close.get(), "sell quantity")?;
        let slot_index = signal.slot_index;
        let execution_index =
            execution_bar_index_at(&slots[slot_index], time).ok_or_else(|| {
                LabError::DataGap(format!("execution bar missing at decision time {time}"))
            })?;
        let execution_bar = slots[slot_index]
            .execution_bars
            .get(execution_index)
            .cloned()
            .ok_or_else(|| {
                LabError::DataGap(format!("execution bar missing at decision time {time}"))
            })?;
        let liquidity_index = execution_index.checked_sub(1).ok_or_else(|| {
            LabError::InsufficientWarmup("portfolio execution needs one prior liquidity bar".into())
        })?;
        let liquidity_source = slots[slot_index]
            .execution_bars
            .get(liquidity_index)
            .cloned()
            .ok_or_else(|| {
                LabError::InsufficientWarmup(
                    "portfolio execution needs one prior liquidity bar".into(),
                )
            })?;
        execute_fill(
            &mut slots[slot_index],
            cash,
            state,
            Side::Sell,
            qty,
            None,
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
    }
    if state.spec.arbitration == ArbitrationPolicy::ProRata && buys.len() > 1 {
        allocate_pro_rata(
            slots,
            cash,
            state,
            &buys,
            time,
            plan,
            equity,
            participation_cap,
            regime_gross_cap,
        )?;
    } else {
        for (rank, signal) in buys.iter().enumerate() {
            allocate_buy(
                slots,
                cash,
                state,
                signal,
                u32::try_from(rank).map_err(|_| LabError::ResourceLimit("rank overflow".into()))?,
                time,
                plan,
                equity,
                participation_cap,
                regime_gross_cap,
            )?;
        }
    }
    Ok(())
}

fn priority_of(state: &RunnerState, slots: &[MarketSlot], signal: &Signal) -> usize {
    state.spec.priority(&slots[signal.slot_index].market)
}

fn current_weight(
    slots: &[MarketSlot],
    slot_index: usize,
    equity: Decimal,
    time: UtcTimestamp,
) -> Result<Decimal, LabError> {
    if equity.is_zero() {
        return Ok(Decimal::ZERO);
    }
    let slot = &slots[slot_index];
    let close = close_at(slot, time)?;
    let value = checked_mul(slot.qty, close, "current value")?;
    checked_div(value, equity, "current weight")
}

#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "pro rata arbitration coordinates cash scaling, allocation bounds and execution"
)]
fn allocate_pro_rata(
    slots: &mut [MarketSlot],
    cash: &mut SharedCash,
    state: &mut RunnerState,
    buys: &[&Signal],
    time: UtcTimestamp,
    plan: &ResolvedPlan,
    equity: Decimal,
    participation_cap: Weight,
    regime_gross_cap: Option<Weight>,
) -> Result<(), LabError> {
    // Pro-rata scales every competing buy by one common factor so the shared
    // pool is never double-spent and no buy is silently preferred.
    let mut targets = Vec::with_capacity(buys.len());
    let mut multipliers = Vec::with_capacity(buys.len());
    let mut cash_demands = Vec::with_capacity(buys.len());
    let mut total_desired = Decimal::ZERO;
    let mut total_cash_demand = Decimal::ZERO;

    for signal in buys {
        let slot = &slots[signal.slot_index];
        let desired = desired_notional(slots, signal, equity, time)?;
        let close = close_at(slot, time)?;
        let position_value = checked_mul(slot.qty, close, "position value")?;
        let asset_headroom = checked_sub(
            checked_mul(state.spec.asset_cap(&slot.market), equity, "asset budget")?,
            position_value,
            "asset headroom",
        )?
        .max(Decimal::ZERO);
        let target = desired.min(asset_headroom);

        let fees = plan.spec.fee_policy_at(time)?;
        let fee_rate = bps_rate(fees.buy)?;
        let price_cost_rate = plan_price_cost_rate(plan)?;
        let multiplier = checked_add(
            Decimal::ONE,
            checked_add(fee_rate, price_cost_rate, "reservation costs")?,
            "reservation multiplier",
        )?;
        let cash_demand = checked_mul(target, multiplier, "buy cash demand")?;

        total_desired = checked_add(total_desired, target, "pro-rata target sum")?;
        total_cash_demand =
            checked_add(total_cash_demand, cash_demand, "pro-rata cash demand sum")?;

        targets.push(target);
        multipliers.push(multiplier);
        cash_demands.push(cash_demand);
    }

    let gross = gross_exposure_cap(state, regime_gross_cap);
    let gross_headroom = checked_sub(
        checked_mul(gross, equity, "gross budget")?,
        gross_value(slots, time)?,
        "gross headroom",
    )?
    .max(Decimal::ZERO);
    let reserve = state.spec.risk.min_cash_weight.get();
    let cash_headroom = checked_sub(
        cash.free()?,
        checked_mul(reserve, equity, "reserve budget")?,
        "cash headroom",
    )?
    .max(Decimal::ZERO);

    let gross_factor = if total_desired > gross_headroom && !total_desired.is_zero() {
        checked_div(gross_headroom, total_desired, "gross pro-rata factor")?
    } else {
        Decimal::ONE
    };
    let cash_factor = if total_cash_demand > cash_headroom && !total_cash_demand.is_zero() {
        checked_div(cash_headroom, total_cash_demand, "cash pro-rata factor")?
    } else {
        Decimal::ONE
    };

    let factor = if total_desired.is_zero() || total_cash_demand.is_zero() {
        Decimal::ZERO
    } else {
        Decimal::ONE.min(gross_factor).min(cash_factor)
    };

    let min_notional = plan.spec.rules_at(time)?.min_notional.get();

    for (rank, ((signal, target_notional), multiplier)) in
        buys.iter().zip(&targets).zip(&multipliers).enumerate()
    {
        let desired = desired_notional(slots, signal, equity, time)?;
        let scaled = checked_mul(*target_notional, factor, "pro-rata scaling")?;
        let max_safe = checked_div(cash.free()?, *multiplier, "safe notional")?;
        let allocation = scaled.min(max_safe);

        if allocation < min_notional || allocation.is_zero() {
            let binding = if allocation.is_zero() {
                binding_reason(slots, cash, state, signal, equity, time, regime_gross_cap)?
            } else {
                PortfolioRejectionReason::MinNotional
            };
            state.push_intent(
                time,
                &slots[signal.slot_index].market,
                Side::Buy,
                signal.target,
                desired,
                u32::try_from(rank).map_err(|_| LabError::ResourceLimit("rank overflow".into()))?,
            )?;
            state.push_rejection(
                time,
                &slots[signal.slot_index].market,
                Side::Buy,
                signal.target,
                desired,
                binding,
            )?;
            continue;
        }

        state.push_intent(
            time,
            &slots[signal.slot_index].market,
            Side::Buy,
            signal.target,
            desired,
            u32::try_from(rank).map_err(|_| LabError::ResourceLimit("rank overflow".into()))?,
        )?;
        execute_buy(
            slots,
            cash,
            state,
            signal,
            allocation,
            time,
            plan,
            participation_cap,
        )?;
    }
    Ok(())
}

fn desired_notional(
    slots: &[MarketSlot],
    signal: &Signal,
    equity: Decimal,
    time: UtcTimestamp,
) -> Result<Decimal, LabError> {
    let slot = &slots[signal.slot_index];
    let close = close_at(slot, time)?;
    let position_value = checked_mul(slot.qty, close, "position value")?;
    let target_value = checked_mul(signal.target, equity, "target value")?;
    Ok(checked_sub(target_value, position_value, "buy gap")?.max(Decimal::ZERO))
}

fn gross_exposure_cap(state: &RunnerState, regime_gross_cap: Option<Weight>) -> Decimal {
    state
        .spec
        .risk
        .max_gross_exposure
        .get()
        .min(regime_gross_cap.map_or(Decimal::ONE, Weight::get))
}

/// Combined headroom for one buy: asset cap, gross cap and cash reserve.
fn buy_headroom(
    slots: &[MarketSlot],
    cash: &SharedCash,
    state: &RunnerState,
    equity: Decimal,
    time: UtcTimestamp,
    regime_gross_cap: Option<Weight>,
) -> Result<Decimal, LabError> {
    let gross = gross_exposure_cap(state, regime_gross_cap);
    let gross_headroom = checked_sub(
        checked_mul(gross, equity, "gross budget")?,
        gross_value(slots, time)?,
        "gross headroom",
    )?
    .max(Decimal::ZERO);
    let reserve = state.spec.risk.min_cash_weight.get();
    let cash_headroom = checked_sub(
        cash.free()?,
        checked_mul(reserve, equity, "reserve budget")?,
        "cash headroom",
    )?
    .max(Decimal::ZERO);
    Ok(gross_headroom.min(cash_headroom))
}

/// The typed reason that would bind a zero allocation right now.
fn binding_reason(
    slots: &[MarketSlot],
    cash: &SharedCash,
    state: &RunnerState,
    signal: &Signal,
    equity: Decimal,
    time: UtcTimestamp,
    regime_gross_cap: Option<Weight>,
) -> Result<PortfolioRejectionReason, LabError> {
    let slot = &slots[signal.slot_index];
    let close = close_at(slot, time)?;
    let position_value = checked_mul(slot.qty, close, "position value")?;
    let asset_headroom = checked_sub(
        checked_mul(state.spec.asset_cap(&slot.market), equity, "asset budget")?,
        position_value,
        "asset headroom",
    )?
    .max(Decimal::ZERO);
    let stop = state.spec.risk.drawdown_stop.get();
    let peak = state.peak_equity;
    let drawdown = if peak.is_zero() {
        Decimal::ZERO
    } else {
        checked_div(checked_sub(peak, equity, "drawdown")?, peak, "drawdown")?
    };
    let gross_headroom = buy_headroom(slots, cash, state, equity, time, regime_gross_cap)?;
    if stop > Decimal::ZERO && drawdown >= stop {
        Ok(PortfolioRejectionReason::PortfolioStop)
    } else if asset_headroom.is_zero() {
        Ok(PortfolioRejectionReason::AssetWeightCap)
    } else if gross_headroom.is_zero() {
        Ok(PortfolioRejectionReason::GrossExposureCap)
    } else {
        Ok(PortfolioRejectionReason::CashReserve)
    }
}

#[allow(clippy::too_many_arguments)]
fn allocate_buy(
    slots: &mut [MarketSlot],
    cash: &mut SharedCash,
    state: &mut RunnerState,
    signal: &Signal,
    rank: u32,
    time: UtcTimestamp,
    plan: &ResolvedPlan,
    equity: Decimal,
    participation_cap: Weight,
    regime_gross_cap: Option<Weight>,
) -> Result<(), LabError> {
    let market = slots[signal.slot_index].market.clone();
    let requested = desired_notional(slots, signal, equity, time)?;
    state.push_intent(time, &market, Side::Buy, signal.target, requested, rank)?;
    let stop = state.spec.risk.drawdown_stop.get();
    let drawdown = if state.peak_equity.is_zero() {
        Decimal::ZERO
    } else {
        checked_div(
            checked_sub(state.peak_equity, equity, "drawdown")?,
            state.peak_equity,
            "drawdown",
        )?
    };
    if stop > Decimal::ZERO && drawdown >= stop {
        state.push_rejection(
            time,
            &market,
            Side::Buy,
            signal.target,
            requested,
            PortfolioRejectionReason::PortfolioStop,
        )?;
        return Ok(());
    }
    let slot = &slots[signal.slot_index];
    let close = close_at(slot, time)?;
    let position_value = checked_mul(slot.qty, close, "position value")?;
    let asset_headroom = checked_sub(
        checked_mul(state.spec.asset_cap(&slot.market), equity, "asset budget")?,
        position_value,
        "asset headroom",
    )?
    .max(Decimal::ZERO);
    let gross = gross_exposure_cap(state, regime_gross_cap);
    let gross_headroom = checked_sub(
        checked_mul(gross, equity, "gross budget")?,
        gross_value(slots, time)?,
        "gross headroom",
    )?
    .max(Decimal::ZERO);
    let reserve = state.spec.risk.min_cash_weight.get();
    let cash_headroom = checked_sub(
        cash.free()?,
        checked_mul(reserve, equity, "reserve budget")?,
        "cash headroom",
    )?
    .max(Decimal::ZERO);
    let fees = plan.spec.fee_policy_at(time)?;
    let fee_rate = bps_rate(fees.buy)?;
    let price_cost_rate = plan_price_cost_rate(plan)?;
    let multiplier = checked_add(
        Decimal::ONE,
        checked_add(fee_rate, price_cost_rate, "reservation costs")?,
        "reservation multiplier",
    )?;
    let cash_notional_headroom = checked_div(cash_headroom, multiplier, "cash notional headroom")?;
    // The binding cap clips the allocation; a clipped amount at or above the
    // minimum notional still trades (a partial fill), anything smaller is a
    // typed rejection that names the binding cap.
    let allocation = requested
        .min(asset_headroom)
        .min(gross_headroom)
        .min(cash_notional_headroom);
    let min_notional = plan.spec.rules_at(time)?.min_notional.get();
    if allocation >= min_notional && !allocation.is_zero() {
        execute_buy(
            slots,
            cash,
            state,
            signal,
            allocation,
            time,
            plan,
            participation_cap,
        )?;
        return Ok(());
    }
    let reason = if asset_headroom <= gross_headroom && asset_headroom <= cash_headroom {
        PortfolioRejectionReason::AssetWeightCap
    } else if gross_headroom <= cash_headroom {
        PortfolioRejectionReason::GrossExposureCap
    } else if cash.free()?.is_zero() {
        PortfolioRejectionReason::InsufficientCash
    } else {
        PortfolioRejectionReason::CashReserve
    };
    state.push_rejection(time, &market, Side::Buy, signal.target, requested, reason)
}

fn gross_value(slots: &[MarketSlot], time: UtcTimestamp) -> Result<Decimal, LabError> {
    let mut total = Decimal::ZERO;
    for slot in slots {
        let close = close_at(slot, time)?;
        total = checked_add(
            total,
            checked_mul(slot.qty, close, "position value")?,
            "gross value",
        )?;
    }
    Ok(total)
}
