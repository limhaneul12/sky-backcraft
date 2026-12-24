//! Read-only capital projection and accounting: per-session settled cash and inventory,
//! released cost basis, the account cash pool, effective risk limits, order cash/inventory
//! and capital-limit checks, the session capital projection, the 5-way segregation view,
//! and unresolved-order totals.

use super::{
    account_flow, from_sql_u64, json_error, load_account_capital_cap_in_tx,
    load_active_allocations_for_account_in_tx, load_live_activation_reference,
    load_session_allocation_in_tx, parse_decimal, parse_mode, sql_error,
};
use backcraft_contracts::{
    AssetQuantity, AutomationAccountCapitalCapView, AutomationCapitalAllocationProjection,
    AutomationCapitalAllocationState, AutomationCapitalSegregationView,
    AutomationEffectiveRiskLimits, AutomationExternalAccountFlowProjection,
    AutomationExternalFlowBucketView, AutomationHeldFundsBucketView, AutomationManualHoldingView,
    AutomationRiskPolicy, AutomationSessionId, AutomationSessionMode, AutomationSide,
    AutomationStrategyCapitalAllocationView, AutomationStrategyCashBucketView,
    AutomationUnresolvedOrdersBucketView, LabError, QuoteAmount, SignedAmount, UtcTimestamp,
};
use backcraft_engine::automation::AutomationOrderAdmission;
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::{Connection, OptionalExtension};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// Durable per-session settled cashflow, active reservations, and strategy inventory.
#[derive(Debug, Clone)]
pub(in crate::storage::live::automation_store) struct SessionCashAccounting {
    pub(in crate::storage::live::automation_store) settled_buy_funds_krw: Decimal,
    pub(in crate::storage::live::automation_store) settled_sell_funds_krw: Decimal,
    pub(in crate::storage::live::automation_store) settled_paid_fees_krw: Decimal,
    pub(in crate::storage::live::automation_store) settled_net_quote_cashflow_krw: Decimal,
    pub(in crate::storage::live::automation_store) active_reserved_quote_krw: Decimal,
    pub(in crate::storage::live::automation_store) active_bid_exposure_krw: Decimal,
    pub(in crate::storage::live::automation_store) active_sell_reserved_qty: Decimal,
    pub(in crate::storage::live::automation_store) active_order_count: u32,
    pub(in crate::storage::live::automation_store) unresolved_order_count: u32,
    pub(in crate::storage::live::automation_store) unresolved_reserved_quote_krw: Decimal,
    pub(in crate::storage::live::automation_store) strategy_base_qty: Decimal,
    pub(in crate::storage::live::automation_store) released_cost_basis_krw: Decimal,
}

/// Account-wide cash pool decomposition used by admission, sizing, and read projections.
#[derive(Debug, Clone)]
pub(in crate::storage::live::automation_store) struct AccountCashPool {
    pub(in crate::storage::live::automation_store) account_cap:
        Option<AutomationAccountCapitalCapView>,
    pub(in crate::storage::live::automation_store) active_allocations:
        Vec<AutomationStrategyCapitalAllocationView>,
    pub(in crate::storage::live::automation_store) account_held_funds_krw: Decimal,
    pub(in crate::storage::live::automation_store) total_active_allocated_krw: Decimal,
    pub(in crate::storage::live::automation_store) total_active_strategy_held_funds_krw: Decimal,
    pub(in crate::storage::live::automation_store) other_allocated_unreserved_krw: Decimal,
    pub(in crate::storage::live::automation_store) account_tradable_free_raw: Option<Decimal>,
}

/// Inputs for projecting a session's optional capital allocation inside
/// `load_account_risk_projection`.
#[derive(Clone, Copy)]
pub(in crate::storage::live::automation_store) struct SessionCapitalProjectionInput<'a> {
    pub(in crate::storage::live::automation_store) session_id: &'a AutomationSessionId,
    pub(in crate::storage::live::automation_store) account_identity: &'a str,
    pub(in crate::storage::live::automation_store) mode: AutomationSessionMode,
    pub(in crate::storage::live::automation_store) risk: &'a AutomationRiskPolicy,
    pub(in crate::storage::live::automation_store) balances: &'a [UpbitAccountBalance],
    pub(in crate::storage::live::automation_store) snapshot_quote_free: Option<Decimal>,
    pub(in crate::storage::live::automation_store) local_reserved_quote: Decimal,
    pub(in crate::storage::live::automation_store) mark_price: Option<Decimal>,
    pub(in crate::storage::live::automation_store) external_flow:
        Option<&'a AutomationExternalAccountFlowProjection>,
    pub(in crate::storage::live::automation_store) now: UtcTimestamp,
}

/// Inputs for validating strategy and account capital caps during order admission.
#[derive(Clone, Copy)]
pub(in crate::storage::live::automation_store) struct OrderCapitalLimitCheckInput<'a> {
    pub(in crate::storage::live::automation_store) session_id: &'a AutomationSessionId,
    pub(in crate::storage::live::automation_store) account_identity: &'a str,
    pub(in crate::storage::live::automation_store) mode: AutomationSessionMode,
    pub(in crate::storage::live::automation_store) risk: &'a AutomationRiskPolicy,
    pub(in crate::storage::live::automation_store) admission: &'a AutomationOrderAdmission,
    pub(in crate::storage::live::automation_store) used_daily_notional: Decimal,
    pub(in crate::storage::live::automation_store) account_loss_used: Decimal,
    pub(in crate::storage::live::automation_store) projected_account_exposure: Decimal,
}

/// Inputs for verifying cash, held funds, strategy allocation, and manual-holding
/// isolation inside `automation_admit_order_with_policy`'s `Immediate` transaction.
#[derive(Clone, Copy)]
pub(in crate::storage::live::automation_store) struct OrderCashCheckInput<'a> {
    pub(in crate::storage::live::automation_store) admission: &'a AutomationOrderAdmission,
    pub(in crate::storage::live::automation_store) account_identity: &'a str,
    pub(in crate::storage::live::automation_store) mode: AutomationSessionMode,
    pub(in crate::storage::live::automation_store) side: AutomationSide,
    pub(in crate::storage::live::automation_store) snapshot_quote_free: Decimal,
    pub(in crate::storage::live::automation_store) local_reserved_quote: Decimal,
    pub(in crate::storage::live::automation_store) now: UtcTimestamp,
}

/// Compute exact durable cashflow, active quote/asset reservations, and strategy base
/// inventory for one session inside an active SQLite connection/transaction.
///
/// # Errors
/// Propagates SQLite, decimal overflow, or data corruption errors.
#[expect(
    clippy::too_many_lines,
    reason = "single consistent read folds session fills, releases, and active order locks together"
)]
pub(in crate::storage::live::automation_store) fn compute_session_cash_accounting_in_tx(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<SessionCashAccounting, LabError> {
    let overflow = || LabError::AccountingInvariant("strategy capital accounting overflow".into());

    // 1. Fold all fills belonging to this session (exact per-order fill sums also needed
    //    to compute remaining quote reserve on active orders without double-counting fills).
    let mut fill_stmt = connection
        .prepare(
            "SELECT client_identifier, side, volume, funds_krw \
             FROM automation_fills WHERE session_id=?1 \
             ORDER BY trade_time_utc, receipt_sequence, trade_uuid",
        )
        .map_err(sql_error)?;
    let fill_rows = fill_stmt
        .query_map([session_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;

    let mut settled_buy_funds = Decimal::ZERO;
    let mut settled_sell_funds = Decimal::ZERO;
    let mut buy_qty = Decimal::ZERO;
    let mut sell_qty = Decimal::ZERO;
    let mut order_buy_filled_funds = BTreeMap::<String, Decimal>::new();
    let mut order_sell_filled_qty = BTreeMap::<String, Decimal>::new();

    for (client_id, side, volume_raw, funds_raw) in fill_rows {
        let volume = parse_decimal(&volume_raw)?;
        let funds = parse_decimal(&funds_raw)?;
        match side.as_str() {
            "BID" => {
                settled_buy_funds = settled_buy_funds.checked_add(funds).ok_or_else(overflow)?;
                buy_qty = buy_qty.checked_add(volume).ok_or_else(overflow)?;
                let entry = order_buy_filled_funds.entry(client_id).or_default();
                *entry = entry.checked_add(funds).ok_or_else(overflow)?;
            }
            "ASK" => {
                settled_sell_funds = settled_sell_funds.checked_add(funds).ok_or_else(overflow)?;
                sell_qty = sell_qty.checked_add(volume).ok_or_else(overflow)?;
                let entry = order_sell_filled_qty.entry(client_id).or_default();
                *entry = entry.checked_add(volume).ok_or_else(overflow)?;
            }
            other => {
                return Err(LabError::DataCorrupt(format!(
                    "unknown persisted fill side {other}"
                )));
            }
        }
    }

    // 2. Fold operator position releases for this session.
    let mut release_stmt = connection
        .prepare(
            "SELECT quantity FROM automation_position_releases \
             WHERE session_id=?1 ORDER BY released_at_utc, request_id",
        )
        .map_err(sql_error)?;
    let release_rows = release_stmt
        .query_map([session_id.as_str()], |row| row.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let mut released_qty = Decimal::ZERO;
    for raw in &release_rows {
        released_qty = released_qty
            .checked_add(parse_decimal(raw)?)
            .ok_or_else(overflow)?;
    }

    let strategy_base_qty = buy_qty
        .checked_sub(sell_qty)
        .and_then(|value| value.checked_sub(released_qty))
        .ok_or_else(overflow)?;
    if strategy_base_qty < Decimal::ZERO {
        return Err(LabError::DataCorrupt(format!(
            "session {session_id} net strategy base inventory is negative: {strategy_base_qty}"
        )));
    }

    let released_cost_basis_krw = if released_qty > Decimal::ZERO {
        compute_session_released_cost_basis_in_tx(connection, session_id)?
    } else {
        Decimal::ZERO
    };

    // 3. Fold all orders for this session: paid fees across ALL orders, plus exact
    //    remaining reservations across non-terminal orders.
    let mut order_stmt = connection
        .prepare(
            "SELECT client_identifier, side, state, requested_notional_krw, reserve_quote_krw, \
                    reserved_asset_volume, paid_fee_krw, locked_amount, locked_currency, \
                    detail_json IS NOT NULL \
             FROM automation_orders WHERE session_id=?1 \
             ORDER BY created_at_utc, client_identifier",
        )
        .map_err(sql_error)?;
    let order_rows = order_stmt
        .query_map([session_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, bool>(9)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;

    let mut settled_paid_fees = Decimal::ZERO;
    let mut active_reserved_quote = Decimal::ZERO;
    let mut active_bid_exposure = Decimal::ZERO;
    let mut active_sell_reserved_qty = Decimal::ZERO;
    let mut active_order_count = 0_u32;
    let mut unresolved_order_count = 0_u32;
    let mut unresolved_reserved_quote = Decimal::ZERO;

    for (
        client_id,
        side,
        state,
        requested_notional_raw,
        reserve_quote_raw,
        reserved_asset_raw,
        paid_fee_raw,
        locked_amount_raw,
        locked_currency,
        has_detail,
    ) in order_rows
    {
        let paid_fee = parse_decimal(&paid_fee_raw)?;
        settled_paid_fees = settled_paid_fees
            .checked_add(paid_fee)
            .ok_or_else(overflow)?;
        if matches!(state.as_str(), "FILLED" | "CANCELLED" | "REJECTED") {
            continue;
        }
        active_order_count = active_order_count.saturating_add(1);
        let filled_buy_funds = order_buy_filled_funds
            .get(&client_id)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let filled_sell_qty = order_sell_filled_qty
            .get(&client_id)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let remaining_quote = if side == "BID" {
            remaining_bid_quote_reserve(
                &state,
                has_detail,
                parse_decimal(&reserve_quote_raw)?,
                filled_buy_funds,
                paid_fee,
                parse_decimal(&locked_amount_raw)?,
                &locked_currency,
            )?
        } else {
            Decimal::ZERO
        };

        if side == "BID" {
            let requested_notional = parse_decimal(&requested_notional_raw)?;
            let remaining_notional = requested_notional
                .checked_sub(filled_buy_funds)
                .ok_or_else(overflow)?
                .max(Decimal::ZERO);
            active_reserved_quote = active_reserved_quote
                .checked_add(remaining_quote)
                .ok_or_else(overflow)?;
            active_bid_exposure = active_bid_exposure
                .checked_add(remaining_notional)
                .ok_or_else(overflow)?;
        } else if side == "ASK" {
            let reserved_asset = parse_decimal(&reserved_asset_raw)?;
            let remaining_sell = reserved_asset
                .checked_sub(filled_sell_qty)
                .ok_or_else(overflow)?
                .max(Decimal::ZERO);
            active_sell_reserved_qty = active_sell_reserved_qty
                .checked_add(remaining_sell)
                .ok_or_else(overflow)?;
        }

        if matches!(state.as_str(), "SUBMITTED_UNKNOWN" | "NEEDS_RECONCILIATION") {
            unresolved_order_count = unresolved_order_count.saturating_add(1);
            unresolved_reserved_quote = unresolved_reserved_quote
                .checked_add(remaining_quote)
                .ok_or_else(overflow)?;
        }
    }

    let settled_net_quote_cashflow_krw = settled_sell_funds
        .checked_sub(settled_buy_funds)
        .and_then(|value| value.checked_sub(settled_paid_fees))
        .ok_or_else(overflow)?;

    Ok(SessionCashAccounting {
        settled_buy_funds_krw: settled_buy_funds,
        settled_sell_funds_krw: settled_sell_funds,
        settled_paid_fees_krw: settled_paid_fees,
        settled_net_quote_cashflow_krw,
        active_reserved_quote_krw: active_reserved_quote,
        active_bid_exposure_krw: active_bid_exposure,
        active_sell_reserved_qty,
        active_order_count,
        unresolved_order_count,
        unresolved_reserved_quote_krw: unresolved_reserved_quote,
        strategy_base_qty,
        released_cost_basis_krw,
    })
}

/// Exact pro-rata cost basis removed from a session by operator position releases,
/// so released coins are neither counted as a trading loss nor attributed to strategy equity.
fn compute_session_released_cost_basis_in_tx(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<Decimal, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT side, volume, funds_krw, trade_time_utc, receipt_sequence, client_identifier \
             FROM automation_fills WHERE session_id=?1 \
             UNION ALL \
             SELECT 'RELEASE', quantity, '0', released_at_utc, 0, request_id \
             FROM automation_position_releases WHERE session_id=?1 \
             ORDER BY 4, 5, 6",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([session_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;

    let overflow = || LabError::DataCorrupt("released basis calculation overflow".into());
    let mut qty = Decimal::ZERO;
    let mut basis = Decimal::ZERO;
    let mut total_released_basis = Decimal::ZERO;
    for (side, vol_raw, funds_raw) in rows {
        let vol = parse_decimal(&vol_raw)?;
        let funds = parse_decimal(&funds_raw)?;
        match side.as_str() {
            "BID" => {
                qty = qty.checked_add(vol).ok_or_else(overflow)?;
                basis = basis.checked_add(funds).ok_or_else(overflow)?;
            }
            "ASK" => {
                if vol > qty || qty.is_zero() {
                    return Err(LabError::DataCorrupt(
                        "session sell exceeds owned quantity during basis walk".into(),
                    ));
                }
                let (_, remaining_basis) = remove_pro_rata_basis(basis, vol, qty)?;
                basis = remaining_basis;
                qty = qty.checked_sub(vol).ok_or_else(overflow)?;
            }
            "RELEASE" => {
                if vol > qty || qty.is_zero() {
                    return Err(LabError::DataCorrupt(
                        "session position release exceeds owned quantity".into(),
                    ));
                }
                let (removed, remaining_basis) = remove_pro_rata_basis(basis, vol, qty)?;
                total_released_basis = total_released_basis
                    .checked_add(removed)
                    .ok_or_else(overflow)?;
                qty = qty.checked_sub(vol).ok_or_else(overflow)?;
                basis = remaining_basis;
            }
            other => {
                return Err(LabError::DataCorrupt(format!(
                    "unknown basis walk side {other}"
                )));
            }
        }
    }
    Ok(total_released_basis)
}

/// Remove the pro-rata share of `basis` for `vol <= qty` with 100% checked Decimal math
/// and exact conservation `removed + remaining == basis` (zero repeating-decimal leak).
fn remove_pro_rata_basis(
    basis: Decimal,
    vol: Decimal,
    qty: Decimal,
) -> Result<(Decimal, Decimal), LabError> {
    let overflow = || LabError::DataCorrupt("released basis calculation overflow".into());
    if vol == qty {
        return Ok((basis, Decimal::ZERO));
    }
    let raw_removed = if let Some(numerator) = basis.checked_mul(vol) {
        numerator.checked_div(qty).ok_or_else(overflow)?
    } else {
        let ratio = vol.checked_div(qty).ok_or_else(overflow)?;
        basis.checked_mul(ratio).ok_or_else(overflow)?
    };
    let remaining = basis.checked_sub(raw_removed).ok_or_else(overflow)?;
    let removed = basis.checked_sub(remaining).ok_or_else(overflow)?;
    Ok((removed, remaining))
}

/// Exact unreserved cash available to one strategy allocation:
/// `allocated_amount_krw - strategy_held_funds_krw + settled_net_quote_cashflow_krw - active_reserved_quote_krw`.
///
/// # Errors
/// Returns [`LabError::AccountingInvariant`] on Decimal overflow.
pub(in crate::storage::live::automation_store) fn compute_strategy_unreserved_krw(
    allocation: &AutomationStrategyCapitalAllocationView,
    accounting: &SessionCashAccounting,
) -> Result<Decimal, LabError> {
    let overflow = || LabError::AccountingInvariant("strategy unreserved cash overflow".into());
    allocation
        .allocated_amount_krw
        .get()
        .checked_sub(allocation.strategy_held_funds_krw.get())
        .and_then(|v| v.checked_add(accounting.settled_net_quote_cashflow_krw))
        .and_then(|v| v.checked_sub(accounting.active_reserved_quote_krw))
        .ok_or_else(overflow)
}

/// Compute account-wide capital pool and tradable free KRW for either a specific session
/// or the unallocated/account-wide view.
pub(in crate::storage::live::automation_store) fn compute_account_cash_pool_in_tx(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    snapshot_quote_free: Option<Decimal>,
    local_reserved_quote: Decimal,
    for_session: Option<&AutomationSessionId>,
) -> Result<AccountCashPool, LabError> {
    let overflow = || LabError::AccountingInvariant("account capital pool overflow".into());
    let account_cap = load_account_capital_cap_in_tx(connection, account_identity, mode)?;
    let active_allocations =
        load_active_allocations_for_account_in_tx(connection, account_identity, mode)?;
    let account_held_funds_krw = account_cap
        .as_ref()
        .map_or(Decimal::ZERO, |cap| cap.account_held_funds_krw.get());

    let mut total_active_allocated_krw = Decimal::ZERO;
    let mut total_active_strategy_held_funds_krw = Decimal::ZERO;
    let mut session_has_active_allocation = false;
    for alloc in &active_allocations {
        total_active_allocated_krw = total_active_allocated_krw
            .checked_add(alloc.allocated_amount_krw.get())
            .ok_or_else(overflow)?;
        total_active_strategy_held_funds_krw = total_active_strategy_held_funds_krw
            .checked_add(alloc.strategy_held_funds_krw.get())
            .ok_or_else(overflow)?;
        if for_session.is_some_and(|sid| alloc.session_id.as_ref() == Some(sid)) {
            session_has_active_allocation = true;
        }
    }

    // For an unallocated session (or account-wide unallocated view), active strategies'
    // remaining unreserved allocated capital is ring-fenced so unallocated sessions cannot
    // spend another strategy's allocated pool.
    let mut other_allocated_unreserved_krw = Decimal::ZERO;
    if !session_has_active_allocation {
        for alloc in &active_allocations {
            let unreserved = if let Some(sid) = &alloc.session_id {
                let acct = compute_session_cash_accounting_in_tx(connection, sid)?;
                compute_strategy_unreserved_krw(alloc, &acct)?.max(Decimal::ZERO)
            } else {
                alloc
                    .allocated_amount_krw
                    .get()
                    .checked_sub(alloc.strategy_held_funds_krw.get())
                    .ok_or_else(overflow)?
                    .max(Decimal::ZERO)
            };
            other_allocated_unreserved_krw = other_allocated_unreserved_krw
                .checked_add(unreserved)
                .ok_or_else(overflow)?;
        }
    }

    let account_tradable_free_raw = if let Some(quote_free) = snapshot_quote_free {
        let raw = quote_free
            .checked_sub(local_reserved_quote)
            .and_then(|v| v.checked_sub(account_held_funds_krw))
            .and_then(|v| v.checked_sub(total_active_strategy_held_funds_krw))
            .and_then(|v| v.checked_sub(other_allocated_unreserved_krw))
            .ok_or_else(overflow)?;
        Some(raw)
    } else {
        None
    };

    Ok(AccountCashPool {
        account_cap,
        active_allocations,
        account_held_funds_krw,
        total_active_allocated_krw,
        total_active_strategy_held_funds_krw,
        other_allocated_unreserved_krw,
        account_tradable_free_raw,
    })
}

/// Single-authority unreserved KRW available for buy sizing (`automation_account_position`
/// and `fit_buy_to_unreserved_cash`) — identical math to `verify_order_capital_in_tx`.
/// A LIVE session with no allocation bound sizes zero: it never buys.
pub(in crate::storage::live::automation_store) fn effective_session_unreserved_quote_in_tx(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    session_id: &AutomationSessionId,
    snapshot_quote_free: Decimal,
    local_reserved_quote: Decimal,
    now: UtcTimestamp,
) -> Result<Decimal, LabError> {
    let pool = compute_account_cash_pool_in_tx(
        connection,
        account_identity,
        mode,
        Some(snapshot_quote_free),
        local_reserved_quote,
        Some(session_id),
    )?;
    let account_tradable = pool
        .account_tradable_free_raw
        .unwrap_or(Decimal::ZERO)
        .max(Decimal::ZERO);
    let Some(allocation) = load_session_allocation_in_tx(connection, session_id)? else {
        return Ok(if mode == AutomationSessionMode::Live {
            Decimal::ZERO
        } else {
            account_tradable
        });
    };
    if !allocation_is_valid_for_new_risk(&allocation, now) {
        return Ok(Decimal::ZERO);
    }
    let acct = compute_session_cash_accounting_in_tx(connection, session_id)?;
    let strategy_unreserved =
        compute_strategy_unreserved_krw(&allocation, &acct)?.max(Decimal::ZERO);
    Ok(account_tradable.min(strategy_unreserved))
}

#[must_use]
pub(in crate::storage::live::automation_store) fn allocation_is_valid_for_new_risk(
    allocation: &AutomationStrategyCapitalAllocationView,
    now: UtcTimestamp,
) -> bool {
    allocation.state == AutomationCapitalAllocationState::Active
        && now >= allocation.valid_from_utc
        && now < allocation.valid_until_utc
}

/// Compute effective risk limits `min(strategy_limit, account_cap, session_risk)`.
pub(in crate::storage::live::automation_store) fn compute_effective_risk_limits(
    allocation: &AutomationStrategyCapitalAllocationView,
    account_cap: Option<&AutomationAccountCapitalCapView>,
    session_risk: &AutomationRiskPolicy,
) -> AutomationEffectiveRiskLimits {
    let mut order_notional = allocation
        .risk_limits
        .max_order_notional_krw
        .min(session_risk.max_order_notional_krw);
    let mut daily_notional = session_risk.max_daily_notional_krw;
    let mut asset_exposure = allocation
        .risk_limits
        .max_asset_exposure_krw
        .min(session_risk.max_asset_exposure_krw);
    let mut strategy_loss = allocation.risk_limits.max_loss_krw;
    let mut account_daily_loss = session_risk.max_daily_loss_krw;

    if let Some(cap) = account_cap {
        order_notional = order_notional.min(cap.max_account_order_notional_krw);
        daily_notional = daily_notional.min(cap.max_account_daily_notional_krw);
        asset_exposure = asset_exposure.min(cap.max_account_asset_exposure_krw);
        strategy_loss = strategy_loss.min(cap.max_account_daily_loss_krw);
        account_daily_loss = account_daily_loss.min(cap.max_account_daily_loss_krw);
    }

    let hard_stop_loss_bps = match (
        allocation.risk_limits.hard_stop_loss_bps,
        session_risk.hard_stop_loss_bps,
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    AutomationEffectiveRiskLimits {
        max_order_notional_krw: order_notional,
        max_daily_notional_krw: daily_notional,
        max_asset_exposure_krw: asset_exposure,
        max_strategy_loss_krw: strategy_loss,
        max_account_daily_loss_krw: account_daily_loss,
        hard_stop_loss_bps,
    }
}

/// Atomic single-transaction check of account held funds, active reservations,
/// strategy allocated unreserved cash+fee, validity window, and manual-holding protection.
/// A LIVE BUY needs a bound allocation (`CAPITAL_ALLOCATION_REQUIRED`); a LIVE SELL, allocated
/// or not, sells at most the session's own unreserved fills.
///
/// Must run inside `automation_admit_order_with_policy`'s `TransactionBehavior::Immediate`
/// transaction so concurrent orders serialize cleanly with zero double-reservation.
pub(in crate::storage::live::automation_store) fn verify_order_cash_and_inventory_in_tx(
    connection: &Connection,
    input: OrderCashCheckInput<'_>,
) -> Result<(), LabError> {
    let OrderCashCheckInput {
        admission,
        account_identity,
        mode,
        side,
        snapshot_quote_free,
        local_reserved_quote,
        now,
    } = input;
    let session_allocation = load_session_allocation_in_tx(connection, &admission.session_id)?;
    let live = mode == AutomationSessionMode::Live;
    match side {
        AutomationSide::Bid => {
            if live && session_allocation.is_none() {
                return Err(LabError::BlockedEvidence(format!(
                    "CAPITAL_ALLOCATION_REQUIRED: LIVE session {} has no capital allocation bound; it may only sell its own coins",
                    admission.session_id
                )));
            }
            let pool = compute_account_cash_pool_in_tx(
                connection,
                account_identity,
                mode,
                Some(snapshot_quote_free),
                local_reserved_quote,
                Some(&admission.session_id),
            )?;
            let raw_unreserved_without_holds = snapshot_quote_free
                .checked_sub(local_reserved_quote)
                .ok_or_else(|| {
                    LabError::AccountingInvariant("account unreserved quote underflow".into())
                })?;
            let account_tradable_free = pool
                .account_tradable_free_raw
                .unwrap_or(raw_unreserved_without_holds);
            if account_tradable_free < admission.quote_reserve.get() {
                if raw_unreserved_without_holds >= admission.quote_reserve.get()
                    && (pool.account_held_funds_krw > Decimal::ZERO
                        || pool.total_active_strategy_held_funds_krw > Decimal::ZERO
                        || pool.other_allocated_unreserved_krw > Decimal::ZERO)
                {
                    return Err(LabError::Conflict(format!(
                        "ACCOUNT_HELD_OR_RINGFENCED_FUNDS_PROTECTED: order and upfront fee {} exceeds tradable KRW {} after held funds and strategy allocations",
                        admission.quote_reserve.get(),
                        account_tradable_free.max(Decimal::ZERO)
                    )));
                }
                return Err(LabError::Conflict(
                    "insufficient unreserved KRW for order and upfront fee".into(),
                ));
            }
            if let Some(allocation) = session_allocation {
                if !allocation_is_valid_for_new_risk(&allocation, now) {
                    return Err(LabError::BlockedEvidence(format!(
                        "CAPITAL_ALLOCATION_NOT_ACTIVE_OR_EXPIRED: allocation {} is {:?} or outside [{}, {}) at {}",
                        allocation.allocation_id,
                        allocation.state,
                        allocation.valid_from_utc.to_rfc3339(),
                        allocation.valid_until_utc.to_rfc3339(),
                        now.to_rfc3339()
                    )));
                }
                let acct =
                    compute_session_cash_accounting_in_tx(connection, &admission.session_id)?;
                let strategy_unreserved = compute_strategy_unreserved_krw(&allocation, &acct)?;
                if strategy_unreserved < admission.quote_reserve.get() {
                    return Err(LabError::Conflict(format!(
                        "STRATEGY_CAPITAL_INSUFFICIENT: order and upfront fee {} exceeds strategy {} unreserved capital {}",
                        admission.quote_reserve.get(),
                        allocation.allocation_id,
                        strategy_unreserved
                    )));
                }
            }
        }
        AutomationSide::Ask => {
            // A LIVE session sells only its own fills, allocated or not.
            if live || session_allocation.is_some() {
                let acct =
                    compute_session_cash_accounting_in_tx(connection, &admission.session_id)?;
                let strategy_sellable = acct
                    .strategy_base_qty
                    .checked_sub(acct.active_sell_reserved_qty)
                    .ok_or_else(|| {
                        LabError::AccountingInvariant("strategy sellable quantity underflow".into())
                    })?
                    .max(Decimal::ZERO);
                if admission.asset_reserve.get() > strategy_sellable {
                    return Err(LabError::Conflict(format!(
                        "MANUAL_HOLDING_PROTECTED: sell volume {} exceeds strategy-owned unreserved inventory {}; UserHeld manual holdings cannot be liquidated",
                        admission.asset_reserve.get(),
                        strategy_sellable
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Enforce account-wide capital caps and strategy-specific order notional, exposure,
/// and loss limits for non-risk-reducing orders inside the admission transaction.
///
/// Risk-reducing (`Ask`) orders are intentionally exempt from loss/notional/exposure caps
/// under existing `exit_risk` safety rules, while never bypassing emergency stop or live-send
/// OFF. Reconciliation fences still hold, except that under the account-flow fence, or while
/// PAUSED with no recovery reason, a hard-stop sell of the session's own coins is admitted
/// (`protective_exit`).
pub(in crate::storage::live::automation_store) fn validate_capital_risk_limits_in_tx(
    connection: &Connection,
    input: OrderCapitalLimitCheckInput<'_>,
) -> Result<(), LabError> {
    let OrderCapitalLimitCheckInput {
        session_id,
        account_identity,
        mode,
        risk,
        admission,
        used_daily_notional,
        account_loss_used,
        projected_account_exposure,
    } = input;
    let overflow =
        || LabError::AccountingInvariant("capital risk limit calculation overflow".into());
    let account_cap = load_account_capital_cap_in_tx(connection, account_identity, mode)?;
    if let Some(cap) = &account_cap {
        if admission.requested_notional.get() > cap.max_account_order_notional_krw.get() {
            return Err(LabError::Conflict(format!(
                "ACCOUNT_CAP_ORDER_NOTIONAL_EXCEEDED: order notional {} exceeds account cap {}",
                admission.requested_notional.get(),
                cap.max_account_order_notional_krw.get()
            )));
        }
        let projected_daily = used_daily_notional
            .checked_add(admission.requested_notional.get())
            .ok_or_else(overflow)?;
        if projected_daily > cap.max_account_daily_notional_krw.get() {
            return Err(LabError::Conflict(format!(
                "ACCOUNT_CAP_DAILY_NOTIONAL_EXCEEDED: daily notional {} exceeds account cap {}",
                projected_daily,
                cap.max_account_daily_notional_krw.get()
            )));
        }
        if projected_account_exposure > cap.max_account_asset_exposure_krw.get() {
            return Err(LabError::Conflict(format!(
                "ACCOUNT_CAP_ASSET_EXPOSURE_EXCEEDED: account exposure {} exceeds account cap {}",
                projected_account_exposure,
                cap.max_account_asset_exposure_krw.get()
            )));
        }
        if account_loss_used >= cap.max_account_daily_loss_krw.get() {
            return Err(LabError::Conflict(format!(
                "ACCOUNT_CAP_DAILY_LOSS_LIMIT_REACHED: account loss {} reached account cap {}",
                account_loss_used,
                cap.max_account_daily_loss_krw.get()
            )));
        }
    }

    let Some(allocation) = load_session_allocation_in_tx(connection, session_id)? else {
        return Ok(());
    };
    let effective = compute_effective_risk_limits(&allocation, account_cap.as_ref(), risk);
    if admission.requested_notional.get() > effective.max_order_notional_krw.get() {
        return Err(LabError::Conflict(format!(
            "STRATEGY_ORDER_NOTIONAL_EXCEEDED: order notional {} exceeds effective strategy limit {}",
            admission.requested_notional.get(),
            effective.max_order_notional_krw.get()
        )));
    }
    let acct = compute_session_cash_accounting_in_tx(connection, session_id)?;
    let position_value = acct
        .strategy_base_qty
        .checked_mul(admission.decision_mark.get())
        .ok_or_else(overflow)?;
    let strategy_projected_exposure = position_value
        .checked_add(acct.active_bid_exposure_krw)
        .and_then(|v| v.checked_add(admission.requested_notional.get()))
        .ok_or_else(overflow)?;
    if strategy_projected_exposure > effective.max_asset_exposure_krw.get() {
        return Err(LabError::Conflict(format!(
            "STRATEGY_ASSET_EXPOSURE_EXCEEDED: strategy exposure {} exceeds effective strategy limit {}",
            strategy_projected_exposure,
            effective.max_asset_exposure_krw.get()
        )));
    }
    let strategy_pnl = acct
        .settled_net_quote_cashflow_krw
        .checked_add(position_value)
        .and_then(|v| v.checked_add(acct.released_cost_basis_krw))
        .ok_or_else(overflow)?;
    let strategy_loss_used = (-strategy_pnl).max(Decimal::ZERO);
    if strategy_loss_used >= effective.max_strategy_loss_krw.get() {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LOSS_LIMIT_REACHED: strategy loss {} reached effective strategy loss limit {}",
            strategy_loss_used,
            effective.max_strategy_loss_krw.get()
        )));
    }
    Ok(())
}

/// Pre-send claim check for `Bid` orders: if a session's bound capital allocation was
/// recalled or expired after reservation, release the reserved buy before any venue POST.
/// A LIVE session with no allocation bound (a buy reserved before that was required) is
/// released the same way.
pub(in crate::storage::live::automation_store) fn bound_entry_allocation_block_reason(
    connection: &Connection,
    session_id: &AutomationSessionId,
    now: UtcTimestamp,
) -> Result<Option<(&'static str, String)>, LabError> {
    let Some(allocation) = load_session_allocation_in_tx(connection, session_id)? else {
        let mode: String = connection
            .query_row(
                "SELECT mode FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        return Ok((parse_mode(&mode)? == AutomationSessionMode::Live).then(|| {
            (
                "CAPITAL_ALLOCATION_REQUIRED",
                format!(
                    "CAPITAL_ALLOCATION_REQUIRED: LIVE session {session_id} has no capital allocation bound"
                ),
            )
        }));
    };
    if allocation_is_valid_for_new_risk(&allocation, now) {
        return Ok(None);
    }
    let (code, detail) = if allocation.state == AutomationCapitalAllocationState::Recalled {
        (
            "CAPITAL_ALLOCATION_RECALLED",
            format!(
                "CAPITAL_ALLOCATION_RECALLED: allocation {} was recalled before send",
                allocation.allocation_id
            ),
        )
    } else {
        (
            "CAPITAL_ALLOCATION_EXPIRED",
            format!(
                "CAPITAL_ALLOCATION_EXPIRED: allocation {} validity [{}, {}) does not cover {}",
                allocation.allocation_id,
                allocation.valid_from_utc.to_rfc3339(),
                allocation.valid_until_utc.to_rfc3339(),
                now.to_rfc3339()
            ),
        )
    };
    Ok(Some((code, detail)))
}

/// Build the optional `capital_allocation` projection for `AutomationAccountRiskProjection`.
///
/// Returns `Ok(None)` when `session_id` has no durable allocation record (no historical guessing!).
pub(in crate::storage::live::automation_store) fn load_session_capital_projection_in_tx(
    connection: &Connection,
    input: SessionCapitalProjectionInput<'_>,
) -> Result<Option<AutomationCapitalAllocationProjection>, LabError> {
    let Some(allocation) = load_session_allocation_in_tx(connection, input.session_id)? else {
        return Ok(None);
    };
    let pool = compute_account_cash_pool_in_tx(
        connection,
        input.account_identity,
        input.mode,
        input.snapshot_quote_free,
        input.local_reserved_quote,
        Some(input.session_id),
    )?;
    let acct = compute_session_cash_accounting_in_tx(connection, input.session_id)?;
    let effective_limits =
        compute_effective_risk_limits(&allocation, pool.account_cap.as_ref(), input.risk);
    let currently_valid_for_new_risk = allocation_is_valid_for_new_risk(&allocation, input.now);
    let strategy_unreserved = compute_strategy_unreserved_krw(&allocation, &acct)?;
    let account_tradable_opt = pool
        .account_tradable_free_raw
        .map(|raw| raw.max(Decimal::ZERO));
    let effective_available_for_buy = account_tradable_opt.map(|account_free| {
        if currently_valid_for_new_risk {
            account_free.min(strategy_unreserved.max(Decimal::ZERO))
        } else {
            Decimal::ZERO
        }
    });

    let overflow =
        || LabError::AccountingInvariant("strategy projection valuation overflow".into());
    let strategy_position_value = if acct.strategy_base_qty.is_zero() {
        Some(Decimal::ZERO)
    } else {
        input
            .mark_price
            .map(|mark| {
                acct.strategy_base_qty
                    .checked_mul(mark)
                    .ok_or_else(overflow)
            })
            .transpose()?
    };
    let strategy_pnl = strategy_position_value
        .map(|pos_val| {
            acct.settled_net_quote_cashflow_krw
                .checked_add(pos_val)
                .and_then(|v| v.checked_add(acct.released_cost_basis_krw))
                .ok_or_else(overflow)
        })
        .transpose()?;
    let strategy_loss_used = strategy_pnl.map(|pnl| (-pnl).max(Decimal::ZERO));
    let strategy_loss_limit_reached =
        strategy_loss_used.is_some_and(|loss| loss >= effective_limits.max_strategy_loss_krw.get());

    let strategy_cash = AutomationStrategyCashBucketView {
        allocated_amount_krw: allocation.allocated_amount_krw,
        settled_buy_funds_krw: QuoteAmount::new(acct.settled_buy_funds_krw)?,
        settled_sell_funds_krw: QuoteAmount::new(acct.settled_sell_funds_krw)?,
        settled_paid_fees_krw: QuoteAmount::new(acct.settled_paid_fees_krw)?,
        settled_net_quote_cashflow_krw: SignedAmount::new(acct.settled_net_quote_cashflow_krw)?,
        active_reserved_quote_krw: QuoteAmount::new(acct.active_reserved_quote_krw)?,
        strategy_unreserved_krw: SignedAmount::new(strategy_unreserved)?,
        account_tradable_free_quote_krw: account_tradable_opt.map(QuoteAmount::new).transpose()?,
        effective_available_for_buy_krw: effective_available_for_buy
            .map(QuoteAmount::new)
            .transpose()?,
    };
    let strategy_held = if allocation.state == AutomationCapitalAllocationState::Active {
        allocation.strategy_held_funds_krw.get()
    } else {
        Decimal::ZERO
    };
    let segregation = build_segregation_view_in_tx(
        connection,
        input.account_identity,
        input.mode,
        input.balances,
        &pool,
        Some((input.session_id, &acct, strategy_held)),
        Some(strategy_cash),
        input.external_flow,
    )?;

    Ok(Some(AutomationCapitalAllocationProjection {
        allocation,
        account_cap: pool.account_cap,
        effective_limits,
        currently_valid_for_new_risk,
        total_active_allocated_krw: QuoteAmount::new(pool.total_active_allocated_krw)?,
        strategy_base_qty: AssetQuantity::new(acct.strategy_base_qty)?,
        strategy_position_value_krw: strategy_position_value.map(QuoteAmount::new).transpose()?,
        strategy_pnl_krw: strategy_pnl.map(SignedAmount::new).transpose()?,
        strategy_loss_used_krw: strategy_loss_used.map(QuoteAmount::new).transpose()?,
        strategy_loss_limit_reached,
        segregation,
    }))
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "combines all 5 segregation buckets from one consistent snapshot transaction"
)]
pub(super) fn build_segregation_view_in_tx(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    balances: &[UpbitAccountBalance],
    pool: &AccountCashPool,
    session_context: Option<(&AutomationSessionId, &SessionCashAccounting, Decimal)>,
    strategy_cash: Option<AutomationStrategyCashBucketView>,
    external_flow: Option<&AutomationExternalAccountFlowProjection>,
) -> Result<AutomationCapitalSegregationView, LabError> {
    let overflow = || LabError::AccountingInvariant("capital segregation overflow".into());

    // Bucket 1: Manual holdings (UserHeld) sorted deterministically by currency.
    let mut non_krw_totals = BTreeMap::<String, Decimal>::new();
    for balance in balances {
        if balance.currency == "KRW" {
            continue;
        }
        let total = balance
            .balance
            .checked_add(balance.locked)
            .ok_or_else(overflow)?;
        if total > Decimal::ZERO {
            non_krw_totals.insert(balance.currency.clone(), total);
        }
    }
    let mut manual_holdings = Vec::new();
    for (currency, observed_total) in non_krw_totals {
        let (strategy_total, _) =
            account_flow::session_positions(connection, account_identity, &currency)?;
        let strategy_owned = strategy_total.max(Decimal::ZERO);
        let user_held = observed_total
            .checked_sub(strategy_owned)
            .ok_or_else(overflow)?
            .max(Decimal::ZERO);
        manual_holdings.push(AutomationManualHoldingView {
            currency,
            observed_total_quantity: AssetQuantity::new(observed_total)?,
            strategy_owned_quantity: AssetQuantity::new(strategy_owned)?,
            user_held_quantity: AssetQuantity::new(user_held)?,
        });
    }

    // Bucket 2: External deposits / withdrawals.
    let external_flows = if let Some(proj) = external_flow {
        AutomationExternalFlowBucketView {
            acknowledged_net_krw: proj.acknowledged_flow_krw,
            acknowledged_deposits_krw: proj.acknowledged_deposits_krw,
            acknowledged_withdrawals_krw: proj.acknowledged_withdrawals_krw,
            acknowledgement_count: proj.acknowledgement_count,
            has_unexplained_divergence: proj.unexplained.is_some(),
            unexplained_delta_krw: proj.unexplained.as_ref().and_then(|u| u.delta_krw),
        }
    } else if mode == AutomationSessionMode::Live
        && load_live_activation_reference(connection, account_identity)?.is_some()
    {
        let ack = account_flow::current_acknowledged_account_flow(connection, account_identity)?;
        let latest_snap = load_latest_snapshot_for_account(connection, account_identity)?;
        let (has_div, unexplained_delta) = if let Some((seq, obs_at, snap_balances)) = latest_snap {
            let mut ledger = account_flow::LiveLedgerRead::load(
                connection,
                account_identity,
                seq,
                obs_at,
                &snap_balances,
            )?;
            let reconciles = ledger.reconciles().unwrap_or(false);
            if reconciles {
                (false, None)
            } else {
                let reference = load_live_activation_reference(connection, account_identity)?;
                let delta = reference
                    .as_ref()
                    .map(|ref_row| {
                        account_flow::external_account_flow_projection(
                            connection,
                            account_identity,
                            ref_row,
                            &ack,
                            Some(&ledger),
                        )
                    })
                    .transpose()?
                    .and_then(|p| p.unexplained)
                    .and_then(|u| u.delta_krw);
                (true, delta)
            }
        } else {
            (false, None)
        };
        AutomationExternalFlowBucketView {
            acknowledged_net_krw: SignedAmount::new(ack.reference_adjustment_krw)?,
            acknowledged_deposits_krw: QuoteAmount::new(ack.deposits_krw)?,
            acknowledged_withdrawals_krw: QuoteAmount::new(ack.withdrawals_krw)?,
            acknowledgement_count: ack.count,
            has_unexplained_divergence: has_div,
            unexplained_delta_krw: unexplained_delta,
        }
    } else {
        let ack = account_flow::current_acknowledged_account_flow(connection, account_identity)?;
        AutomationExternalFlowBucketView {
            acknowledged_net_krw: SignedAmount::new(ack.reference_adjustment_krw)?,
            acknowledged_deposits_krw: QuoteAmount::new(ack.deposits_krw)?,
            acknowledged_withdrawals_krw: QuoteAmount::new(ack.withdrawals_krw)?,
            acknowledgement_count: ack.count,
            has_unexplained_divergence: false,
            unexplained_delta_krw: None,
        }
    };

    // Bucket 3: Unresolved orders (SUBMITTED_UNKNOWN, NEEDS_RECONCILIATION).
    let (account_unresolved_count, account_unresolved_reserved_quote) =
        compute_account_unresolved_orders_in_tx(connection, account_identity)?;
    let unresolved_orders = AutomationUnresolvedOrdersBucketView {
        account_unresolved_count,
        session_unresolved_count: session_context.map(|(_, acct, _)| acct.unresolved_order_count),
        account_unresolved_reserved_quote_krw: QuoteAmount::new(account_unresolved_reserved_quote)?,
        session_unresolved_reserved_quote_krw: session_context
            .map(|(_, acct, _)| QuoteAmount::new(acct.unresolved_reserved_quote_krw))
            .transpose()?,
        blocking_new_risk: account_unresolved_count > 0,
    };

    // Bucket 4: Held funds (account_held_funds_krw + strategy_held_funds_krw).
    let strategy_held = session_context.map_or(Decimal::ZERO, |(_, _, held)| held);
    let other_strategies_held = pool
        .total_active_strategy_held_funds_krw
        .checked_sub(strategy_held)
        .ok_or_else(overflow)?
        .max(Decimal::ZERO);
    let total_held = pool
        .account_held_funds_krw
        .checked_add(pool.total_active_strategy_held_funds_krw)
        .ok_or_else(overflow)?;
    let held_funds = AutomationHeldFundsBucketView {
        account_held_funds_krw: QuoteAmount::new(pool.account_held_funds_krw)?,
        strategy_held_funds_krw: QuoteAmount::new(strategy_held)?,
        other_strategies_held_funds_krw: QuoteAmount::new(other_strategies_held)?,
        total_held_funds_krw: QuoteAmount::new(total_held)?,
    };

    Ok(AutomationCapitalSegregationView {
        manual_holdings,
        external_flows,
        unresolved_orders,
        held_funds,
        strategy_cash,
    })
}

/// Single-authority remaining KRW quote reserve for one non-terminal `BID` order.
///
/// Reconciles `reserve_quote_krw` against already-settled fills/fees without double-counting,
/// preserves venue KRW locks when `automation_risk_reservations.quote_reserved_krw` has been
/// zeroed after an account snapshot, and stays fail-closed conservative for
/// `SUBMITTED_UNKNOWN`/`NEEDS_RECONCILIATION`.
fn remaining_bid_quote_reserve(
    state: &str,
    has_detail: bool,
    initial_quote_reserve: Decimal,
    filled_buy_funds: Decimal,
    paid_fee: Decimal,
    locked_amount: Decimal,
    locked_currency: &str,
) -> Result<Decimal, LabError> {
    let overflow =
        || LabError::AccountingInvariant("order quote reserve calculation overflow".into());
    let residual_from_initial = initial_quote_reserve
        .checked_sub(filled_buy_funds)
        .and_then(|v| v.checked_sub(paid_fee))
        .ok_or_else(overflow)?
        .max(Decimal::ZERO);
    let venue_krw_locked = if locked_currency == "KRW" {
        locked_amount.max(Decimal::ZERO)
    } else {
        Decimal::ZERO
    };
    Ok(match state {
        "OPEN" | "PARTIALLY_FILLED" if has_detail && venue_krw_locked > Decimal::ZERO => {
            venue_krw_locked
        }
        "SUBMITTED_UNKNOWN" | "NEEDS_RECONCILIATION" => venue_krw_locked.max(residual_from_initial),
        _ => residual_from_initial,
    })
}

fn compute_account_unresolved_orders_in_tx(
    connection: &Connection,
    account_identity: &str,
) -> Result<(u32, Decimal), LabError> {
    let overflow = || LabError::AccountingInvariant("unresolved order reserve overflow".into());
    let mut fill_stmt = connection
        .prepare(
            "SELECT f.client_identifier, f.funds_krw \
             FROM automation_fills f \
             JOIN automation_orders o USING(client_identifier) \
             WHERE o.account_identity=?1 \
               AND o.state IN ('SUBMITTED_UNKNOWN','NEEDS_RECONCILIATION') \
               AND f.side='BID'",
        )
        .map_err(sql_error)?;
    let fill_rows = fill_stmt
        .query_map([account_identity], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let mut buy_fills_by_order = BTreeMap::<String, Decimal>::new();
    for (client_id, funds_raw) in fill_rows {
        let entry = buy_fills_by_order.entry(client_id).or_default();
        *entry = entry
            .checked_add(parse_decimal(&funds_raw)?)
            .ok_or_else(overflow)?;
    }

    let mut stmt = connection
        .prepare(
            "SELECT o.client_identifier, o.side, o.state, o.reserve_quote_krw, o.paid_fee_krw, \
                    o.locked_amount, o.locked_currency, o.detail_json IS NOT NULL \
             FROM automation_orders o \
             WHERE o.account_identity=?1 AND o.state IN ('SUBMITTED_UNKNOWN','NEEDS_RECONCILIATION') \
             ORDER BY o.client_identifier",
        )
        .map_err(sql_error)?;
    let rows = stmt
        .query_map([account_identity], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, bool>(7)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;

    let mut count = 0_u32;
    let mut reserved_quote = Decimal::ZERO;
    for (
        client_id,
        side,
        state,
        reserve_quote_raw,
        paid_fee_raw,
        locked_amount_raw,
        locked_currency,
        has_detail,
    ) in rows
    {
        count = count.saturating_add(1);
        if side != "BID" {
            continue;
        }
        let filled_buy_funds = buy_fills_by_order
            .get(&client_id)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let remaining = remaining_bid_quote_reserve(
            &state,
            has_detail,
            parse_decimal(&reserve_quote_raw)?,
            filled_buy_funds,
            parse_decimal(&paid_fee_raw)?,
            parse_decimal(&locked_amount_raw)?,
            &locked_currency,
        )?;
        reserved_quote = reserved_quote.checked_add(remaining).ok_or_else(overflow)?;
    }
    Ok((count, reserved_quote))
}

pub(super) fn load_latest_snapshot_for_account(
    connection: &Connection,
    account_identity: &str,
) -> Result<Option<(u64, UtcTimestamp, Vec<UpbitAccountBalance>)>, LabError> {
    let row = connection
        .query_row(
            "SELECT snapshot_sequence, observed_at_utc, balances_json \
             FROM automation_account_snapshots WHERE account_identity=?1 \
             ORDER BY snapshot_sequence DESC LIMIT 1",
            [account_identity],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some((seq, obs, balances_json)) = row else {
        return Ok(None);
    };
    let balances: Vec<UpbitAccountBalance> =
        serde_json::from_str(&balances_json).map_err(json_error)?;
    Ok(Some((
        from_sql_u64(seq)?,
        UtcTimestamp::parse_rfc3339(&obs)?,
        balances,
    )))
}
