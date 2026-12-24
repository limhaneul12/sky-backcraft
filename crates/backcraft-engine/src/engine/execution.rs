use super::accounting::{Account, checked_add, checked_div, checked_mul, checked_sub};
use backcraft_contracts::{
    AssetQuantity, BasisPoints, CostPolicy, CostProvenance, LabError, MarketRuleSnapshot,
    OrderbookExecutionTarget, OrderbookSnapshot, PaperOrderbookExecutionPolicy, PassiveFraction,
    PriceKrw, QuoteAmount, ReasonCode, Side, Weight, estimate_orderbook_execution,
};
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

const BPS_DENOMINATOR: Decimal = Decimal::from_parts(10_000, 0, 0, false, 0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedFill {
    pub side: Side,
    pub price: PriceKrw,
    pub qty: AssetQuantity,
    pub notional: QuoteAmount,
    pub fee: QuoteAmount,
    pub fee_bps: BasisPoints,
    pub reserved_cash: QuoteAmount,
    pub price_cost_attribution: Decimal,
    pub reason: ReasonCode,
    /// Present only for taker fills priced by a dynamic proxy cost model.
    pub(crate) cost_provenance: Option<CostProvenance>,
}

#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ExecutionDecision {
    pub fill: Option<PlannedFill>,
    pub reason: ReasonCode,
    /// A request planner found the held position already at its target: no
    /// delta at the planning price, or a delta below one quantity step.
    /// Such a decision is not an order. Always false when `fill` is present.
    pub target_met: bool,
}

/// Plan the market order that moves the position toward a target weight.
///
/// # Errors
/// Propagates checked-arithmetic and market-rule failures.
#[allow(
    clippy::too_many_lines,
    reason = "the checked post-fee sizing equation is kept in one auditable phase"
)]
pub fn plan_market_request(
    account: &Account,
    target: Weight,
    decision_close: PriceKrw,
    costs: &CostPolicy,
    rules: &MarketRuleSnapshot,
) -> Result<ExecutionDecision, LabError> {
    let position_at_reference =
        checked_mul(account.qty(), decision_close.get(), "reference position")?;
    let equity_at_reference = checked_add(
        account.cash_free()?,
        position_at_reference,
        "reference equity",
    )?;
    let target_value = checked_mul(equity_at_reference, target.get(), "target value")?;
    if target_value == position_at_reference {
        return Ok(target_met(ReasonCode::NoAction));
    }
    let side = if target_value > position_at_reference {
        Side::Buy
    } else {
        Side::Sell
    };
    let (price, price_cost_attribution) = market_price(decision_close, side, costs, rules)?;
    let fee_bps = match side {
        Side::Buy => costs.buy_fee_bps,
        Side::Sell => costs.sell_fee_bps,
    };
    let fee_rate = bps_rate(fee_bps)?;
    let position_value = checked_mul(account.qty(), price.get(), "fill-price position")?;
    let equity = checked_add(account.cash_free()?, position_value, "fill-price equity")?;
    let desired_notional = match side {
        Side::Buy => {
            let numerator = checked_sub(
                checked_mul(target.get(), equity, "target post-trade equity")?,
                position_value,
                "buy target gap",
            )?;
            let denominator = checked_add(
                Decimal::ONE,
                checked_mul(target.get(), fee_rate, "buy target fee term")?,
                "buy sizing denominator",
            )?;
            checked_div(numerator, denominator, "buy target notional")?
        }
        Side::Sell => {
            let numerator = checked_sub(
                position_value,
                checked_mul(target.get(), equity, "target post-trade equity")?,
                "sell target gap",
            )?;
            let denominator = checked_sub(
                Decimal::ONE,
                checked_mul(target.get(), fee_rate, "sell target fee term")?,
                "sell sizing denominator",
            )?;
            checked_div(numerator, denominator, "sell target notional")?
        }
    };
    if desired_notional <= Decimal::ZERO {
        return Ok(target_met(ReasonCode::NoAction));
    }

    let desired_qty = checked_div(desired_notional, price.get(), "target quantity")?;
    if delta_below_step(account, target, desired_qty, rules)? {
        return Ok(target_met(ReasonCode::QuantityRoundedToZero));
    }
    if side == Side::Buy && cannot_pay_minimum_order(account, fee_rate, rules)? {
        return Ok(no_fill(ReasonCode::CapitalBlocked));
    }
    let cash_limited_qty = match side {
        Side::Buy => {
            let per_unit_debit = checked_mul(
                price.get(),
                checked_add(Decimal::ONE, fee_rate, "fee multiplier")?,
                "per-unit buy debit",
            )?;
            checked_div(
                account.cash_free()?,
                per_unit_debit,
                "cash-limited quantity",
            )?
        }
        Side::Sell => account.qty(),
    };
    let capped_qty = desired_qty.min(cash_limited_qty);
    let qty = floor_to_step(capped_qty, rules.quantity_step.get())?;
    if qty.is_zero() {
        return Ok(no_fill(ReasonCode::QuantityRoundedToZero));
    }
    let notional = checked_mul(qty, price.get(), "rounded notional")?;
    if notional < rules.min_notional.get() {
        return Ok(no_fill(ReasonCode::RuleBlocked));
    }
    let fee = checked_mul(notional, fee_rate, "fill fee")?;
    let reserved_cash = if side == Side::Buy {
        checked_add(notional, fee, "reserved buy cash")?
    } else {
        Decimal::ZERO
    };
    let reason = ReasonCode::MarketFilled;
    Ok(ExecutionDecision {
        fill: Some(PlannedFill {
            side,
            price,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps,
            reserved_cash: QuoteAmount::new(reserved_cash)?,
            price_cost_attribution,
            reason,
            cost_provenance: None,
        }),
        reason,
        target_met: false,
    })
}

/// Plan a market order that arrives at an execution bar's open.
///
/// # Errors
/// Propagates checked-arithmetic and market-rule failures.
pub fn plan_market_arrival(
    account: &Account,
    request: &PlannedFill,
    execution_open: PriceKrw,
    costs: &CostPolicy,
    rules: &MarketRuleSnapshot,
    prior_volume: AssetQuantity,
    participation_cap: Weight,
) -> Result<ExecutionDecision, LabError> {
    let (price, price_cost_attribution) = market_price(execution_open, request.side, costs, rules)?;
    let fee_rate = bps_rate(request.fee_bps)?;
    let volume_cap = checked_mul(prior_volume.get(), participation_cap.get(), "volume cap")?;
    let balance_cap = match request.side {
        Side::Buy => {
            let per_unit_debit = checked_mul(
                price.get(),
                checked_add(Decimal::ONE, fee_rate, "fee multiplier")?,
                "arrival per-unit buy debit",
            )?;
            checked_div(
                request.reserved_cash.get(),
                per_unit_debit,
                "reservation-limited quantity",
            )?
        }
        Side::Sell => account.qty(),
    };
    let clipped = request.qty.get().min(volume_cap).min(balance_cap);
    let qty = floor_to_step(clipped, rules.quantity_step.get())?;
    if qty.is_zero() {
        let reason = if volume_cap < rules.quantity_step.get() {
            ReasonCode::VolumeCap
        } else if balance_cap < rules.quantity_step.get() {
            ReasonCode::CapitalBlocked
        } else {
            ReasonCode::QuantityRoundedToZero
        };
        return Ok(no_fill(reason));
    }
    let notional = checked_mul(qty, price.get(), "arrival notional")?;
    if notional < rules.min_notional.get() {
        return Ok(no_fill(ReasonCode::RuleBlocked));
    }
    let fee = checked_mul(notional, fee_rate, "arrival fee")?;
    let reserved_cash = if request.side == Side::Buy {
        checked_add(notional, fee, "arrival reserved cash")?
    } else {
        Decimal::ZERO
    };
    let reason = if qty < request.qty.get() {
        if volume_cap <= balance_cap {
            ReasonCode::VolumeCap
        } else {
            ReasonCode::CapitalBlocked
        }
    } else {
        ReasonCode::MarketFilled
    };
    Ok(ExecutionDecision {
        fill: Some(PlannedFill {
            side: request.side,
            price,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps: request.fee_bps,
            reserved_cash: QuoteAmount::new(reserved_cash)?,
            price_cost_attribution,
            reason,
            cost_provenance: None,
        }),
        reason,
        target_met: false,
    })
}

/// Plan an immediate live orderbook VWAP arrival for a simulated paper order.
///
/// Uses the exact orderbook levels without double-counting synthetic fixed
/// slippage. Enforces optional `max_spread_bps` and `max_estimated_slippage_bps`
/// guards strictly on risk-increasing `Buy` entries while never blocking
/// risk-reducing `Sell` exits.
///
/// # Errors
/// Propagates checked-arithmetic, orderbook estimation, or market-rule errors.
#[allow(clippy::too_many_lines)]
pub fn plan_orderbook_arrival(
    account: &Account,
    request: &PlannedFill,
    orderbook: &OrderbookSnapshot,
    policy: &PaperOrderbookExecutionPolicy,
    rules: &MarketRuleSnapshot,
) -> Result<ExecutionDecision, LabError> {
    let fee_rate = bps_rate(request.fee_bps)?;
    let (price, filled_book_cap) = match request.side {
        Side::Buy => {
            if let Some(max_spread) = policy.max_spread_bps
                && orderbook.spread_bps.get() > max_spread.get()
            {
                return Ok(no_fill(ReasonCode::RuleBlocked));
            }
            let estimate = estimate_orderbook_execution(
                orderbook,
                OrderbookExecutionTarget::BuyQuoteBudget {
                    budget_krw: request.notional,
                },
            )?;
            if let Some(max_slip) = policy.max_estimated_slippage_bps
                && (!estimate.fully_fillable
                    || estimate
                        .estimated_slippage_vs_top_bps
                        .is_none_or(|slip| slip.get() > max_slip.get()))
            {
                return Ok(no_fill(ReasonCode::RuleBlocked));
            }
            let Some(vwap) = estimate.estimated_vwap_krw else {
                return Ok(no_fill(ReasonCode::VolumeCap));
            };
            (vwap, Some(estimate.filled_base_volume.get()))
        }
        Side::Sell => {
            let estimate = estimate_orderbook_execution(
                orderbook,
                OrderbookExecutionTarget::SellBaseVolume {
                    volume: request.qty,
                },
            )?;
            let vwap = estimate
                .estimated_vwap_krw
                .unwrap_or(orderbook.best_bid_price);
            (vwap, None)
        }
    };
    let balance_cap = match request.side {
        Side::Buy => {
            let per_unit_debit = checked_mul(
                price.get(),
                checked_add(Decimal::ONE, fee_rate, "orderbook fee multiplier")?,
                "orderbook per-unit buy debit",
            )?;
            checked_div(
                request.reserved_cash.get(),
                per_unit_debit,
                "orderbook reservation-limited quantity",
            )?
        }
        Side::Sell => account.qty(),
    };
    let clipped = match filled_book_cap {
        Some(book_cap) => request.qty.get().min(book_cap).min(balance_cap),
        None => request.qty.get().min(balance_cap),
    };
    let qty = floor_to_step(clipped, rules.quantity_step.get())?;
    if qty.is_zero() {
        let reason = if filled_book_cap.is_some_and(|cap| cap < rules.quantity_step.get()) {
            ReasonCode::VolumeCap
        } else if balance_cap < rules.quantity_step.get() {
            ReasonCode::CapitalBlocked
        } else {
            ReasonCode::QuantityRoundedToZero
        };
        return Ok(no_fill(reason));
    }
    let notional = checked_mul(qty, price.get(), "orderbook arrival notional")?;
    if notional < rules.min_notional.get() {
        return Ok(no_fill(ReasonCode::RuleBlocked));
    }
    let fee = checked_mul(notional, fee_rate, "orderbook arrival fee")?;
    let reserved_cash = if request.side == Side::Buy {
        checked_add(notional, fee, "orderbook arrival reserved cash")?
    } else {
        Decimal::ZERO
    };
    let price_cost_attribution = match request.side {
        Side::Buy => checked_sub(
            price.get(),
            orderbook.mid_price_krw.get(),
            "orderbook buy cost attribution",
        )?,
        Side::Sell => checked_sub(
            orderbook.mid_price_krw.get(),
            price.get(),
            "orderbook sell cost attribution",
        )?,
    };
    let reason = if qty < request.qty.get() {
        if filled_book_cap.is_some_and(|cap| cap <= balance_cap) {
            ReasonCode::VolumeCap
        } else {
            ReasonCode::CapitalBlocked
        }
    } else {
        ReasonCode::MarketFilled
    };
    Ok(ExecutionDecision {
        fill: Some(PlannedFill {
            side: request.side,
            price,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps: request.fee_bps,
            reserved_cash: QuoteAmount::new(reserved_cash)?,
            price_cost_attribution,
            reason,
            cost_provenance: None,
        }),
        reason,
        target_met: false,
    })
}

#[allow(
    clippy::too_many_lines,
    reason = "passive request sizing keeps the checked post-fee equation auditable"
)]
pub(super) fn plan_passive_buy_request(
    account: &Account,
    target: Weight,
    decision_close: PriceKrw,
    offset_bps: BasisPoints,
    maker_fee_bps: BasisPoints,
    rules: &MarketRuleSnapshot,
) -> Result<ExecutionDecision, LabError> {
    let offset = bps_rate(offset_bps)?;
    let unrounded = checked_mul(
        decision_close.get(),
        checked_sub(Decimal::ONE, offset, "passive offset multiplier")?,
        "passive limit",
    )?;
    let tick = tick_for(unrounded, rules)?;
    let limit = round_to_tick(unrounded, tick, Side::Sell)?;
    let fee_rate = bps_rate(maker_fee_bps)?;
    let position_value = checked_mul(account.qty(), limit, "passive-limit position")?;
    let equity = checked_add(account.cash_free()?, position_value, "passive-limit equity")?;
    let numerator = checked_sub(
        checked_mul(target.get(), equity, "passive target post-trade equity")?,
        position_value,
        "passive buy target gap",
    )?;
    if numerator <= Decimal::ZERO {
        return Ok(target_met(ReasonCode::NoAction));
    }
    let denominator = checked_add(
        Decimal::ONE,
        checked_mul(target.get(), fee_rate, "passive target fee term")?,
        "passive sizing denominator",
    )?;
    let desired_notional = checked_div(numerator, denominator, "passive target notional")?;
    let desired_qty = checked_div(desired_notional, limit, "passive target quantity")?;
    if delta_below_step(account, target, desired_qty, rules)? {
        return Ok(target_met(ReasonCode::QuantityRoundedToZero));
    }
    if cannot_pay_minimum_order(account, fee_rate, rules)? {
        return Ok(no_fill(ReasonCode::CapitalBlocked));
    }
    let per_unit_debit = checked_mul(
        limit,
        checked_add(Decimal::ONE, fee_rate, "passive fee multiplier")?,
        "passive per-unit debit",
    )?;
    let cash_cap = checked_div(account.cash_free()?, per_unit_debit, "passive cash cap")?;
    let qty = floor_to_step(desired_qty.min(cash_cap), rules.quantity_step.get())?;
    if qty.is_zero() {
        return Ok(no_fill(ReasonCode::QuantityRoundedToZero));
    }
    let notional = checked_mul(qty, limit, "passive requested notional")?;
    if notional < rules.min_notional.get() {
        return Ok(no_fill(ReasonCode::RuleBlocked));
    }
    let fee = checked_mul(notional, fee_rate, "passive requested fee")?;
    let reserved = checked_add(notional, fee, "passive reservation")?;
    Ok(ExecutionDecision {
        fill: Some(PlannedFill {
            side: Side::Buy,
            price: PriceKrw::new(limit)?,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps: maker_fee_bps,
            reserved_cash: QuoteAmount::new(reserved)?,
            price_cost_attribution: checked_sub(
                limit,
                decision_close.get(),
                "passive price attribution",
            )?,
            reason: ReasonCode::MarketFilled,
            cost_provenance: None,
        }),
        reason: ReasonCode::MarketFilled,
        target_met: false,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_passive_arrival(
    request: &PlannedFill,
    bar_open: PriceKrw,
    bar_low: PriceKrw,
    prior_volume: AssetQuantity,
    participation_cap: Weight,
    fill_fraction: PassiveFraction,
    penetration_ticks: u32,
    rules: &MarketRuleSnapshot,
) -> Result<ExecutionDecision, LabError> {
    if bar_open.get() <= request.price.get() {
        return Ok(no_fill(ReasonCode::WouldTakeOrUnknown));
    }
    let tick = tick_for(request.price.get(), rules)?;
    let penetration = checked_mul(tick, Decimal::from(penetration_ticks), "penetration")?;
    let threshold = checked_sub(request.price.get(), penetration, "penetration threshold")?;
    if bar_low.get() >= threshold {
        return Ok(no_fill(ReasonCode::PassiveNotPenetrated));
    }
    let fraction_cap = checked_mul(request.qty.get(), fill_fraction.decimal(), "fill fraction")?;
    let volume_cap = checked_mul(prior_volume.get(), participation_cap.get(), "volume cap")?;
    let fee_rate = bps_rate(request.fee_bps)?;
    let per_unit_debit = checked_mul(
        request.price.get(),
        checked_add(Decimal::ONE, fee_rate, "passive fee multiplier")?,
        "passive fill debit",
    )?;
    let cash_cap = checked_div(
        request.reserved_cash.get(),
        per_unit_debit,
        "passive cash cap",
    )?;
    let qty = floor_to_step(
        fraction_cap.min(volume_cap).min(cash_cap),
        rules.quantity_step.get(),
    )?;
    if qty.is_zero() {
        return Ok(no_fill(ReasonCode::QuantityRoundedToZero));
    }
    let notional = checked_mul(qty, request.price.get(), "passive fill notional")?;
    if notional < rules.min_notional.get() {
        return Ok(no_fill(ReasonCode::RuleBlocked));
    }
    let fee = checked_mul(notional, fee_rate, "passive fill fee")?;
    Ok(ExecutionDecision {
        fill: Some(PlannedFill {
            side: Side::Buy,
            price: request.price,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps: request.fee_bps,
            reserved_cash: QuoteAmount::new(checked_add(
                notional,
                fee,
                "passive fill reservation",
            )?)?,
            price_cost_attribution: request.price_cost_attribution,
            reason: if qty < request.qty.get() {
                ReasonCode::PassivePartial
            } else {
                ReasonCode::MarketFilled
            },
            cost_provenance: request.cost_provenance.clone(),
        }),
        reason: if qty < request.qty.get() {
            ReasonCode::PassivePartial
        } else {
            ReasonCode::MarketFilled
        },
        target_met: false,
    })
}

#[allow(
    clippy::too_many_lines,
    reason = "passive sell request sizing keeps the checked post-fee equation auditable"
)]
pub(super) fn plan_passive_sell_request(
    account: &Account,
    target: Weight,
    decision_close: PriceKrw,
    offset_bps: BasisPoints,
    maker_fee_bps: BasisPoints,
    rules: &MarketRuleSnapshot,
) -> Result<ExecutionDecision, LabError> {
    let offset = bps_rate(offset_bps)?;
    let unrounded = checked_mul(
        decision_close.get(),
        checked_add(Decimal::ONE, offset, "passive sell offset multiplier")?,
        "passive sell limit",
    )?;
    let tick = tick_for(unrounded, rules)?;
    let limit = round_to_tick(unrounded, tick, Side::Buy)?;
    let fee_rate = bps_rate(maker_fee_bps)?;
    let position_value = checked_mul(account.qty(), limit, "passive-sell position")?;
    let equity = checked_add(account.cash_free()?, position_value, "passive-sell equity")?;
    let numerator = checked_sub(
        position_value,
        checked_mul(
            target.get(),
            equity,
            "passive sell target post-trade equity",
        )?,
        "passive sell target gap",
    )?;
    if numerator <= Decimal::ZERO {
        return Ok(target_met(ReasonCode::NoAction));
    }
    let denominator = checked_sub(
        Decimal::ONE,
        checked_mul(target.get(), fee_rate, "passive sell target fee term")?,
        "passive sell sizing denominator",
    )?;
    let desired_notional = checked_div(numerator, denominator, "passive sell target notional")?;
    let desired_qty = checked_div(desired_notional, limit, "passive sell target quantity")?;
    if delta_below_step(account, target, desired_qty, rules)? {
        return Ok(target_met(ReasonCode::QuantityRoundedToZero));
    }
    let qty = floor_to_step(desired_qty.min(account.qty()), rules.quantity_step.get())?;
    if qty.is_zero() {
        return Ok(no_fill(ReasonCode::QuantityRoundedToZero));
    }
    let notional = checked_mul(qty, limit, "passive sell requested notional")?;
    if notional < rules.min_notional.get() {
        return Ok(no_fill(ReasonCode::RuleBlocked));
    }
    let fee = checked_mul(notional, fee_rate, "passive sell requested fee")?;
    Ok(ExecutionDecision {
        fill: Some(PlannedFill {
            side: Side::Sell,
            price: PriceKrw::new(limit)?,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps: maker_fee_bps,
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            price_cost_attribution: checked_sub(
                decision_close.get(),
                limit,
                "passive sell price attribution",
            )?,
            reason: ReasonCode::MarketFilled,
            cost_provenance: None,
        }),
        reason: ReasonCode::MarketFilled,
        target_met: false,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_passive_sell_arrival(
    account: &Account,
    request: &PlannedFill,
    bar_open: PriceKrw,
    bar_high: PriceKrw,
    prior_volume: AssetQuantity,
    participation_cap: Weight,
    fill_fraction: PassiveFraction,
    penetration_ticks: u32,
    rules: &MarketRuleSnapshot,
) -> Result<ExecutionDecision, LabError> {
    if bar_open.get() >= request.price.get() {
        return Ok(no_fill(ReasonCode::WouldTakeOrUnknown));
    }
    let tick = tick_for(request.price.get(), rules)?;
    let penetration = checked_mul(tick, Decimal::from(penetration_ticks), "penetration")?;
    let threshold = checked_add(request.price.get(), penetration, "penetration threshold")?;
    if bar_high.get() <= threshold {
        return Ok(no_fill(ReasonCode::PassiveNotPenetrated));
    }
    let fraction_cap = checked_mul(request.qty.get(), fill_fraction.decimal(), "fill fraction")?;
    let volume_cap = checked_mul(prior_volume.get(), participation_cap.get(), "volume cap")?;
    let position_cap = account.qty();
    let qty = floor_to_step(
        fraction_cap.min(volume_cap).min(position_cap),
        rules.quantity_step.get(),
    )?;
    if qty.is_zero() {
        return Ok(no_fill(ReasonCode::QuantityRoundedToZero));
    }
    let notional = checked_mul(qty, request.price.get(), "passive sell fill notional")?;
    if notional < rules.min_notional.get() {
        return Ok(no_fill(ReasonCode::RuleBlocked));
    }
    let fee_rate = bps_rate(request.fee_bps)?;
    let fee = checked_mul(notional, fee_rate, "passive sell fill fee")?;
    let reason = if qty < request.qty.get() {
        ReasonCode::PassivePartial
    } else {
        ReasonCode::MarketFilled
    };
    Ok(ExecutionDecision {
        fill: Some(PlannedFill {
            side: Side::Sell,
            price: request.price,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps: request.fee_bps,
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            price_cost_attribution: request.price_cost_attribution,
            reason,
            cost_provenance: request.cost_provenance.clone(),
        }),
        reason,
        target_met: false,
    })
}

/// Cost-adjusted execution price of a market order.
///
/// # Errors
/// Propagates checked-arithmetic failures.
pub fn market_price(
    reference: PriceKrw,
    side: Side,
    costs: &CostPolicy,
    rules: &MarketRuleSnapshot,
) -> Result<(PriceKrw, Decimal), LabError> {
    let price_cost_bps = checked_add(
        checked_add(
            costs.half_spread_bps.get(),
            costs.slippage_bps.get(),
            "price costs",
        )?,
        costs.impact_bps.get(),
        "price costs",
    )?;
    let rate = checked_div(price_cost_bps, BPS_DENOMINATOR, "price cost rate")?;
    let multiplier = match side {
        Side::Buy => checked_add(Decimal::ONE, rate, "buy price multiplier")?,
        Side::Sell => checked_sub(Decimal::ONE, rate, "sell price multiplier")?,
    };
    let unrounded = checked_mul(reference.get(), multiplier, "cost-adjusted price")?;
    let tick = tick_for(unrounded, rules)?;
    let rounded = round_to_tick(unrounded, tick, side)?;
    let signed_attribution = match side {
        Side::Buy => checked_sub(rounded, reference.get(), "buy price attribution")?,
        Side::Sell => checked_sub(reference.get(), rounded, "sell price attribution")?,
    };
    Ok((PriceKrw::new(rounded)?, signed_attribution))
}

/// Price tick that applies to `value` under the market rules.
///
/// # Errors
/// [`LabError::InvalidConfig`] when the tick ladder does not cover `value`.
pub fn tick_for(value: Decimal, rules: &MarketRuleSnapshot) -> Result<Decimal, LabError> {
    let tick = rules
        .ticks
        .iter()
        .rev()
        .find(|band| value >= band.lower_bound.get())
        .ok_or_else(|| LabError::InvalidConfig("tick ladder does not cover price".into()))?
        .tick
        .get();
    Ok(tick)
}

pub(crate) fn round_to_tick(
    value: Decimal,
    tick: Decimal,
    side: Side,
) -> Result<Decimal, LabError> {
    if tick <= Decimal::ZERO {
        return Err(LabError::InvalidConfig("tick must be positive".into()));
    }
    let units = checked_div(value, tick, "price tick units")?;
    let rounded_units = units.round_dp_with_strategy(
        0,
        match side {
            Side::Buy => RoundingStrategy::ToPositiveInfinity,
            Side::Sell => RoundingStrategy::ToNegativeInfinity,
        },
    );
    checked_mul(rounded_units, tick, "tick-rounded price")
}

/// Round `value` down to a multiple of `step`.
///
/// # Errors
/// [`LabError::InvalidConfig`] on a non-positive step, and checked-arithmetic failures.
pub fn floor_to_step(value: Decimal, step: Decimal) -> Result<Decimal, LabError> {
    if step <= Decimal::ZERO {
        return Err(LabError::InvalidConfig(
            "quantity step must be positive".into(),
        ));
    }
    let units = checked_div(value, step, "quantity step units")?
        .round_dp_with_strategy(0, RoundingStrategy::ToNegativeInfinity);
    checked_mul(units, step, "step-rounded quantity")
}

/// Convert basis points to a rate.
///
/// # Errors
/// Propagates checked-arithmetic failures.
pub fn bps_rate(bps: BasisPoints) -> Result<Decimal, LabError> {
    checked_div(bps.get(), BPS_DENOMINATOR, "basis-point rate")
}

/// Free cash cannot pay even the market's minimum order and its fee: a buy
/// has no cash, which is not an order the market rejected.
fn cannot_pay_minimum_order(
    account: &Account,
    fee_rate: Decimal,
    rules: &MarketRuleSnapshot,
) -> Result<bool, LabError> {
    let minimum = rules.min_notional.get();
    let fee = checked_mul(minimum, fee_rate, "minimum order fee")?;
    Ok(account.cash_free()? < checked_add(minimum, fee, "minimum order debit")?)
}

fn no_fill(reason: ReasonCode) -> ExecutionDecision {
    ExecutionDecision {
        fill: None,
        reason,
        target_met: false,
    }
}

fn target_met(reason: ReasonCode) -> ExecutionDecision {
    ExecutionDecision {
        fill: None,
        reason,
        target_met: true,
    }
}

/// The held position is at its target within quantity resolution: the whole
/// wanted change, before any cash or volume cap, is less than one quantity
/// step. A first entry (nothing held) is never at its target this way, and
/// neither is a flat target while anything is held: that dust stays a
/// recorded rejection, since the episode cannot close.
fn delta_below_step(
    account: &Account,
    target: Weight,
    desired_qty: Decimal,
    rules: &MarketRuleSnapshot,
) -> Result<bool, LabError> {
    Ok(!account.qty().is_zero()
        && !target.get().is_zero()
        && floor_to_step(desired_qty, rules.quantity_step.get())?.is_zero())
}
