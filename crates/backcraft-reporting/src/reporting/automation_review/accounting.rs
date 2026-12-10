use super::{corrupt, overflow, saved_evaluation};
use backcraft_contracts::{
    AutomationOrderState, AutomationReviewSnapshot, AutomationSide, CandleObservation, LabError,
    UtcTimestamp,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Accounting {
    pub buys: Decimal,
    pub sells: Decimal,
    pub fees: Decimal,
    pub cashflow: Decimal,
    pub realized: Option<Decimal>,
    pub unrealized: Option<Decimal>,
    pub total: Option<Decimal>,
    pub volume: Option<Decimal>,
    pub cost: Option<Decimal>,
    pub mark_price: Option<Decimal>,
    pub mark_time: Option<UtcTimestamp>,
    pub reason: String,
    pub mark_reason: String,
    pub warnings: Vec<String>,
}

pub(super) const RELEASED_UNPRICED: &str = "POSITION_RELEASED_UNPRICED";

fn add(a: Decimal, b: Decimal) -> Result<Decimal, LabError> {
    a.checked_add(b).ok_or_else(overflow)
}
fn sub(a: Decimal, b: Decimal) -> Result<Decimal, LabError> {
    a.checked_sub(b).ok_or_else(overflow)
}
fn mul(a: Decimal, b: Decimal) -> Result<Decimal, LabError> {
    a.checked_mul(b).ok_or_else(overflow)
}
fn div(a: Decimal, b: Decimal) -> Result<Decimal, LabError> {
    a.checked_div(b).ok_or_else(overflow)
}

pub(super) fn calculate(s: &AutomationReviewSnapshot) -> Result<Accounting, LabError> {
    let mut warnings = Vec::new();
    let (allocated, fees, unresolved) = allocate_fees(s, &mut warnings)?;
    let mut buys = Decimal::ZERO;
    let mut sells = Decimal::ZERO;
    let mut volume = Decimal::ZERO;
    let mut cost = Decimal::ZERO;
    let mut realized = Decimal::ZERO;
    let mut inherited = s
        .opening_inventory
        .as_ref()
        .is_some_and(|reference| reference.base_quantity.get() > Decimal::ZERO);
    for row in &s.fills {
        let f = &row.fill;
        let fee = allocated
            .get(f.trade_uuid.as_str())
            .copied()
            .unwrap_or(Decimal::ZERO);
        match f.side {
            AutomationSide::Bid => {
                buys = add(buys, f.funds_krw.get())?;
                volume = add(volume, f.volume.get())?;
                cost = add(cost, add(f.funds_krw.get(), fee)?)?;
            }
            AutomationSide::Ask => {
                sells = add(sells, f.funds_krw.get())?;
                if f.volume.get() > volume {
                    inherited = true;
                }
                if !inherited {
                    let consumed = if f.volume.get() == volume {
                        cost
                    } else {
                        mul(cost, div(f.volume.get(), volume)?)?
                    };
                    realized = add(realized, sub(sub(f.funds_krw.get(), fee)?, consumed)?)?;
                    cost = sub(cost, consumed)?;
                    volume = sub(volume, f.volume.get())?;
                }
            }
        }
    }
    apply_releases(s, &mut volume, &mut cost, &mut inherited, &mut warnings)?;
    let released = !s.position_releases.is_empty();
    let missing_opening = (!s.fills.is_empty() || !fees.is_zero()) && s.opening_inventory.is_none();
    let reason = if inherited {
        "OPENING_INVENTORY_COST_UNKNOWN"
    } else if missing_opening {
        "OPENING_INVENTORY_UNVERIFIED"
    } else if unresolved {
        "UNRECONCILED_ORDER_OR_FILL_COVERAGE"
    } else {
        ""
    };
    let reliable = !inherited && !missing_opening && !unresolved;
    let valuation = mark_position(s, volume, cost, reliable, reason)?;
    if !reason.is_empty() {
        warnings.push(reason.into());
    }
    if reliable && valuation.value.is_none() {
        warnings.push(valuation.reason.into());
    }
    if s.decisions
        .iter()
        .any(|d| saved_evaluation(d).get("indicators").is_none())
    {
        warnings.push("SOME_SAVED_DECISIONS_HAVE_NO_INDICATOR_TRACE; NO_VALUES_SYNTHESIZED".into());
    }
    let total = valuation
        .value
        .filter(|_| reliable && !released)
        .map(|u| add(realized, u))
        .transpose()?;
    Ok(Accounting {
        buys,
        sells,
        fees,
        cashflow: sub(sub(sells, buys)?, fees)?,
        realized: reliable.then_some(realized),
        unrealized: valuation.value,
        total,
        volume: reliable.then_some(volume),
        cost: reliable.then_some(cost),
        mark_price: valuation.price,
        mark_time: valuation.time,
        reason: reason.into(),
        mark_reason: if released && valuation.reason.is_empty() {
            RELEASED_UNPRICED
        } else {
            valuation.reason
        }
        .into(),
        warnings,
    })
}

/// A release removes quantity and its share of cost without an exit price or realized P&L.
fn apply_releases(
    s: &AutomationReviewSnapshot,
    volume: &mut Decimal,
    cost: &mut Decimal,
    inherited: &mut bool,
    warnings: &mut Vec<String>,
) -> Result<(), LabError> {
    for release in &s.position_releases {
        let quantity = release.quantity.get();
        if quantity > *volume {
            *inherited = true;
        }
        if !*inherited {
            let removed = if quantity == *volume {
                *cost
            } else {
                mul(*cost, div(quantity, *volume)?)?
            };
            *cost = sub(*cost, removed)?;
            *volume = sub(*volume, quantity)?;
        }
        warnings.push(format!(
            "{RELEASED_UNPRICED}: {quantity} released at {} ({}); not sold by the app, so no exit \
             price or realized P&L is recorded and the result is incomplete for this quantity",
            release.released_at_utc.to_rfc3339(),
            release.reason
        ));
    }
    Ok(())
}

struct Valuation {
    value: Option<Decimal>,
    price: Option<Decimal>,
    time: Option<UtcTimestamp>,
    reason: &'static str,
}

fn mark_position(
    s: &AutomationReviewSnapshot,
    volume: Decimal,
    cost: Decimal,
    reliable: bool,
    reason: &'static str,
) -> Result<Valuation, LabError> {
    if !reliable {
        return Ok(Valuation {
            value: None,
            price: None,
            time: None,
            reason,
        });
    }
    if volume.is_zero() {
        return Ok(Valuation {
            value: Some(Decimal::ZERO),
            price: None,
            time: None,
            reason: "",
        });
    }
    let last_fill = s.fills.iter().map(|f| f.stored_trade_time_utc).max();
    let mark = s
        .candles
        .iter()
        .filter(|c| last_fill.is_none_or(|time| c.candle.close_time_utc > time))
        .max_by_key(|c| c.candle.close_time_utc);
    if let Some(mark) = mark {
        return Ok(Valuation {
            value: Some(sub(mul(volume, mark.candle.close.get())?, cost)?),
            price: Some(mark.candle.close.get()),
            time: Some(mark.candle.close_time_utc),
            reason: "",
        });
    }
    Ok(Valuation {
        value: None,
        price: None,
        time: None,
        reason: "NO_SAVED_COMPLETED_MARK_STRICTLY_AFTER_LAST_FILL",
    })
}

fn allocate_fees<'a>(
    s: &'a AutomationReviewSnapshot,
    warnings: &mut Vec<String>,
) -> Result<(BTreeMap<&'a str, Decimal>, Decimal, bool), LabError> {
    allocate_fees_scoped(s, None, None, warnings)
}

#[expect(
    clippy::too_many_lines,
    reason = "one per-order pass validates fee coverage and assigns exact residuals without duplicating fee authority"
)]
fn allocate_fees_scoped<'a>(
    s: &'a AutomationReviewSnapshot,
    order_created_before: Option<(UtcTimestamp, bool)>,
    receipt_cutoff_utc: Option<UtcTimestamp>,
    warnings: &mut Vec<String>,
) -> Result<(BTreeMap<&'a str, Decimal>, Decimal, bool), LabError> {
    let mut allocation = BTreeMap::new();
    let mut total = Decimal::ZERO;
    let mut unresolved = false;
    let included_orders = s
        .orders
        .iter()
        .filter(|row| {
            order_created_before.is_none_or(|(cutoff, inclusive)| {
                row.order.created_at_utc < cutoff
                    || (inclusive && row.order.created_at_utc == cutoff)
            })
        })
        .collect::<Vec<_>>();
    let included_order_ids = included_orders
        .iter()
        .map(|row| row.order.client_identifier.clone())
        .collect::<BTreeSet<_>>();
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    for row in &s.fills {
        if !included_order_ids.contains(&row.fill.client_identifier)
            || receipt_cutoff_utc.is_some_and(|cutoff| row.recorded_at_utc > cutoff)
        {
            continue;
        }
        grouped
            .entry(&row.fill.client_identifier)
            .or_default()
            .push(row);
    }
    for fills in grouped.values_mut() {
        fills.sort_by(|left, right| {
            (left.stored_trade_time_utc, &left.fill.trade_uuid)
                .cmp(&(right.stored_trade_time_utc, &right.fill.trade_uuid))
        });
    }
    let mut grouped_fees = BTreeMap::<_, Vec<_>>::new();
    for row in &s.fee_accruals {
        if !included_order_ids.contains(&row.client_identifier)
            || receipt_cutoff_utc.is_some_and(|cutoff| row.observed_at_utc > cutoff)
        {
            continue;
        }
        grouped_fees
            .entry(&row.client_identifier)
            .or_default()
            .push(row);
    }
    for accruals in grouped_fees.values_mut() {
        accruals.sort_by_key(|row| row.sequence);
    }
    for row in included_orders {
        let order = &row.order;
        let paid = order.paid_fee_krw.get();
        total = add(total, paid)?;
        if !matches!(
            order.state,
            AutomationOrderState::Filled
                | AutomationOrderState::Cancelled
                | AutomationOrderState::Rejected
        ) {
            unresolved = true;
        }
        let fills = grouped
            .get(&order.client_identifier)
            .map_or(&[][..], Vec::as_slice);
        let volume = fills
            .iter()
            .try_fold(Decimal::ZERO, |v, f| add(v, f.fill.volume.get()))?;
        let funds = fills
            .iter()
            .try_fold(Decimal::ZERO, |v, f| add(v, f.fill.funds_krw.get()))?;
        if volume != order.executed_volume.get()
            || u64::try_from(fills.len()).map_err(|_| overflow())? != order.trade_count
        {
            unresolved = true;
        }
        let accruals = grouped_fees
            .get(&order.client_identifier)
            .map_or(&[][..], Vec::as_slice);
        let mut cumulative = Decimal::ZERO;
        for accrual in accruals {
            cumulative = add(cumulative, accrual.delta_paid_fee_krw.get())?;
            if cumulative != accrual.cumulative_paid_fee_krw.get() {
                return Err(corrupt("fee accrual cumulative amount mismatch"));
            }
        }
        if !accruals.is_empty() && cumulative != paid {
            unresolved = true;
        }
        if accruals.is_empty() && !paid.is_zero() {
            warnings.push(format!(
                "FEE_ACCRUAL_HISTORY_MISSING:{}",
                order.client_identifier
            ));
        }
        if funds.is_zero() {
            if !paid.is_zero() {
                unresolved = true;
            }
            continue;
        }
        let mut remaining = paid;
        for (index, fill) in fills.iter().enumerate() {
            let fee = if index + 1 == fills.len() {
                remaining
            } else {
                mul(paid, div(fill.fill.funds_krw.get(), funds)?)?.min(remaining)
            };
            remaining = sub(remaining, fee)?;
            allocation.insert(fill.fill.trade_uuid.as_str(), fee);
        }
    }
    Ok((allocation, total, unresolved))
}

#[expect(
    clippy::too_many_lines,
    reason = "one interval fold reuses the validated full-order allocation and weighted-cost authority at both boundaries"
)]
pub(super) fn daily_projection(
    s: &AutomationReviewSnapshot,
    start_utc: UtcTimestamp,
    end_utc: UtcTimestamp,
    receipt_cutoff_utc: UtcTimestamp,
    include_end: bool,
    start_mark: Option<&CandleObservation>,
    end_mark: Option<&CandleObservation>,
) -> Result<super::DailyAccountingProjection, LabError> {
    if start_utc > end_utc {
        return Err(LabError::InvalidConfig(
            "debrief accounting range has start after end".into(),
        ));
    }
    let mut warnings = Vec::new();
    let (allocated, _, unresolved) = allocate_fees_scoped(
        s,
        Some((end_utc, include_end)),
        Some(receipt_cutoff_utc),
        &mut warnings,
    )?;
    let relevant_orders = s
        .orders
        .iter()
        .filter(|row| {
            row.order.created_at_utc < end_utc
                || (include_end && row.order.created_at_utc == end_utc)
        })
        .map(|row| row.order.client_identifier.clone())
        .collect::<BTreeSet<_>>();
    let mut fills = s
        .fills
        .iter()
        .filter(|row| {
            relevant_orders.contains(&row.fill.client_identifier)
                && row.recorded_at_utc <= receipt_cutoff_utc
                && (row.stored_trade_time_utc < end_utc
                    || (include_end && row.stored_trade_time_utc == end_utc))
        })
        .collect::<Vec<_>>();
    fills.sort_by(|left, right| {
        (left.stored_trade_time_utc, &left.fill.trade_uuid)
            .cmp(&(right.stored_trade_time_utc, &right.fill.trade_uuid))
    });

    let opening_inventory = s.opening_inventory.as_ref();
    let mut state = DailyFoldState {
        qty: opening_inventory.map_or(Decimal::ZERO, |opening| opening.base_quantity.get()),
        cost: Decimal::ZERO,
        realized: Decimal::ZERO,
        fees: Decimal::ZERO,
        inherited: opening_inventory
            .is_some_and(|opening| opening.base_quantity.get() > Decimal::ZERO),
        last_fill_at: None,
    };
    let mut start_state = None;
    let mut fill_at_start_boundary = false;
    for row in fills {
        let trade_time = row.stored_trade_time_utc;
        if trade_time == start_utc {
            fill_at_start_boundary = true;
        }
        let fee = allocated
            .get(row.fill.trade_uuid.as_str())
            .copied()
            .unwrap_or(Decimal::ZERO);
        if trade_time < start_utc {
            apply_daily_fill(&mut state, row, fee)?;
            start_state = Some(state.clone());
        } else if trade_time < end_utc || (include_end && trade_time == end_utc) {
            start_state.get_or_insert_with(|| state.clone());
            apply_daily_fill(&mut state, row, fee)?;
        }
    }
    let start_state = start_state.unwrap_or_else(|| state.clone());
    let end_state = state;
    let has_selected_economic_facts = relevant_orders.iter().any(|order_id| {
        s.fills.iter().any(|row| {
            row.fill.client_identifier == *order_id
                && row.recorded_at_utc <= receipt_cutoff_utc
                && (row.stored_trade_time_utc < end_utc
                    || (include_end && row.stored_trade_time_utc == end_utc))
        })
    });
    let missing_opening = has_selected_economic_facts && opening_inventory.is_none();
    let reason = if end_state.inherited || start_state.inherited {
        Some("OPENING_INVENTORY_COST_UNKNOWN")
    } else if missing_opening {
        Some("OPENING_INVENTORY_UNVERIFIED")
    } else if unresolved {
        Some("UNRECONCILED_ORDER_OR_FILL_COVERAGE")
    } else {
        None
    };
    let attributable = reason.is_none();
    let released_by = |boundary: UtcTimestamp, inclusive: bool| {
        s.position_releases.iter().any(|release| {
            let at = release.released_at_utc;
            at <= receipt_cutoff_utc && (at < boundary || (inclusive && at == boundary))
        })
    };
    let (released_at_start, released_at_end) = (
        released_by(start_utc, false),
        released_by(end_utc, include_end),
    );
    let start_total = fold_total(&start_state, start_mark, attributable && !released_at_start)?;
    let end_total = fold_total(&end_state, end_mark, attributable && !released_at_end)?;
    let mark_missing = attributable
        && ((start_state.qty > Decimal::ZERO && start_total.is_none())
            || (end_state.qty > Decimal::ZERO && end_total.is_none()));
    let unavailable_reason = reason
        .or_else(|| (released_at_start || released_at_end).then_some(RELEASED_UNPRICED))
        .or_else(|| mark_missing.then_some("NO_SAVED_COMPLETED_MARK_STRICTLY_AFTER_LAST_FILL"));

    Ok(super::DailyAccountingProjection {
        realized_before_start: attributable.then_some(start_state.realized),
        realized_at_end: attributable.then_some(end_state.realized),
        net_before_start: start_total,
        net_at_end: end_total,
        fees_before_start: (!unresolved).then_some(start_state.fees),
        fees_at_end: (!unresolved).then_some(end_state.fees),
        end_mark_at_utc: (end_state.qty > Decimal::ZERO)
            .then(|| end_mark.map(|mark| mark.candle.close_time_utc))
            .flatten(),
        unavailable_reason,
        fill_at_start_boundary,
    })
}

#[derive(Clone)]
struct DailyFoldState {
    qty: Decimal,
    cost: Decimal,
    realized: Decimal,
    fees: Decimal,
    inherited: bool,
    last_fill_at: Option<UtcTimestamp>,
}

fn apply_daily_fill(
    state: &mut DailyFoldState,
    row: &backcraft_contracts::AutomationReviewFill,
    fee: Decimal,
) -> Result<(), LabError> {
    state.fees = add(state.fees, fee)?;
    match row.fill.side {
        AutomationSide::Bid => {
            state.qty = add(state.qty, row.fill.volume.get())?;
            state.cost = add(state.cost, add(row.fill.funds_krw.get(), fee)?)?;
        }
        AutomationSide::Ask => {
            if row.fill.volume.get() > state.qty {
                state.inherited = true;
            }
            if !state.inherited {
                let consumed = if row.fill.volume.get() == state.qty {
                    state.cost
                } else {
                    mul(state.cost, div(row.fill.volume.get(), state.qty)?)?
                };
                state.realized = add(
                    state.realized,
                    sub(sub(row.fill.funds_krw.get(), fee)?, consumed)?,
                )?;
                state.cost = sub(state.cost, consumed)?;
                state.qty = sub(state.qty, row.fill.volume.get())?;
            }
        }
    }
    state.last_fill_at = Some(row.stored_trade_time_utc);
    Ok(())
}

fn fold_total(
    state: &DailyFoldState,
    mark: Option<&CandleObservation>,
    attributable: bool,
) -> Result<Option<Decimal>, LabError> {
    if !attributable {
        return Ok(None);
    }
    if state.qty.is_zero() {
        return Ok(Some(state.realized));
    }
    let Some(mark) = mark.filter(|mark| {
        state
            .last_fill_at
            .is_none_or(|last_fill| mark.candle.close_time_utc > last_fill)
    }) else {
        return Ok(None);
    };
    let value = mul(state.qty, mark.candle.close.get())?;
    Ok(Some(add(state.realized, sub(value, state.cost)?)?))
}
