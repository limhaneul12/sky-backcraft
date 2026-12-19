//! Account-wide shared capital caps, approval-bound per-strategy capital allocations,
//! append-only allocation/recall ledger events, 5-way cash/asset segregation, and
//! single-transaction order reservation enforcement.

use super::{
    MAX_AUTOMATION_PAGE, Store, account_flow, adoption_approval, from_sql_u64, json_error,
    latest_mark_price, load_live_activation_reference, local_reservations, mode_name,
    parse_decimal, parse_mode, sql_error, to_sql_u64, validate_account_identity,
};
use backcraft_contracts::{
    AssetQuantity, AutomationAccountCapitalCapView, AutomationAccountCapitalSummaryView,
    AutomationApprovalId, AutomationCapitalAllocationId, AutomationCapitalAllocationPage,
    AutomationCapitalAllocationProjection, AutomationCapitalAllocationState,
    AutomationCapitalEventKind, AutomationCapitalEventPage, AutomationCapitalLedgerEvent,
    AutomationCapitalSegregationView, AutomationCapitalWrite, AutomationCapitalWriteAction,
    AutomationCapitalWriteOutcome, AutomationCapitalWriteReceipt, AutomationCapitalWriteResponse,
    AutomationEffectiveRiskLimits, AutomationExternalAccountFlowProjection,
    AutomationExternalFlowBucketView, AutomationHeldFundsBucketView, AutomationManualHoldingView,
    AutomationRiskPolicy, AutomationSessionCapitalStatusView, AutomationSessionId,
    AutomationSessionMode, AutomationSide, AutomationStrategyCapitalAllocationView,
    AutomationStrategyCashBucketView, AutomationStrategyRiskLimits,
    AutomationUnresolvedOrdersBucketView, ContentHash, LabError, PolicyId, PolicyRevisionId,
    PolicyRevisionRef, QuoteAmount, RequestId, SignedAmount, UtcTimestamp,
};
use backcraft_engine::automation::AutomationOrderAdmission;
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// Explicit non-guessing reason surfaced for legacy sessions without an allocation record.
const UNATTRIBUTED_LEGACY_SESSION_REASON: &str = "UNATTRIBUTED_LEGACY_SESSION: session has no durable capital allocation record; historical capital attribution is not inferred";

/// Durable per-session settled cashflow, active reservations, and strategy inventory.
#[derive(Debug, Clone)]
pub(super) struct SessionCashAccounting {
    pub(super) settled_buy_funds_krw: Decimal,
    pub(super) settled_sell_funds_krw: Decimal,
    pub(super) settled_paid_fees_krw: Decimal,
    pub(super) settled_net_quote_cashflow_krw: Decimal,
    pub(super) active_reserved_quote_krw: Decimal,
    pub(super) active_bid_exposure_krw: Decimal,
    pub(super) active_sell_reserved_qty: Decimal,
    pub(super) active_order_count: u32,
    pub(super) unresolved_order_count: u32,
    pub(super) unresolved_reserved_quote_krw: Decimal,
    pub(super) strategy_base_qty: Decimal,
    pub(super) released_cost_basis_krw: Decimal,
}

/// Account-wide cash pool decomposition used by admission, sizing, and read projections.
#[derive(Debug, Clone)]
pub(super) struct AccountCashPool {
    pub(super) account_cap: Option<AutomationAccountCapitalCapView>,
    pub(super) active_allocations: Vec<AutomationStrategyCapitalAllocationView>,
    pub(super) account_held_funds_krw: Decimal,
    pub(super) total_active_allocated_krw: Decimal,
    pub(super) total_active_strategy_held_funds_krw: Decimal,
    pub(super) other_allocated_unreserved_krw: Decimal,
    pub(super) account_tradable_free_raw: Option<Decimal>,
}

/// Inputs for projecting a session's optional capital allocation inside
/// `load_account_risk_projection`.
#[derive(Clone, Copy)]
pub(super) struct SessionCapitalProjectionInput<'a> {
    pub(super) session_id: &'a AutomationSessionId,
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) risk: &'a AutomationRiskPolicy,
    pub(super) balances: &'a [UpbitAccountBalance],
    pub(super) snapshot_quote_free: Option<Decimal>,
    pub(super) local_reserved_quote: Decimal,
    pub(super) mark_price: Option<Decimal>,
    pub(super) external_flow: Option<&'a AutomationExternalAccountFlowProjection>,
    pub(super) now: UtcTimestamp,
}

/// Inputs for validating strategy and account capital caps during order admission.
#[derive(Clone, Copy)]
pub(super) struct OrderCapitalLimitCheckInput<'a> {
    pub(super) session_id: &'a AutomationSessionId,
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) risk: &'a AutomationRiskPolicy,
    pub(super) admission: &'a AutomationOrderAdmission,
    pub(super) used_daily_notional: Decimal,
    pub(super) account_loss_used: Decimal,
    pub(super) projected_account_exposure: Decimal,
}

/// Inputs for verifying cash, held funds, strategy allocation, and manual-holding
/// isolation inside `automation_admit_order_with_policy`'s `Immediate` transaction.
#[derive(Clone, Copy)]
pub(super) struct OrderCashCheckInput<'a> {
    pub(super) admission: &'a AutomationOrderAdmission,
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) side: AutomationSide,
    pub(super) snapshot_quote_free: Decimal,
    pub(super) local_reserved_quote: Decimal,
    pub(super) now: UtcTimestamp,
}

/// Load the account-wide capital cap for `(account_identity, mode)`, if configured.
///
/// # Errors
/// Propagates SQLite or stored-row decoding failures.
pub(crate) fn load_account_capital_cap_in_tx(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
) -> Result<Option<AutomationAccountCapitalCapView>, LabError> {
    let row = connection
        .query_row(
            "SELECT max_account_capital_krw, max_account_order_notional_krw, \
                    max_account_daily_notional_krw, max_account_asset_exposure_krw, \
                    max_account_daily_loss_krw, account_held_funds_krw, \
                    version, updated_at_utc, request_id, operator_note \
             FROM automation_account_capital_caps \
             WHERE account_identity=?1 AND mode=?2",
            params![account_identity, mode_name(mode)],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(AutomationAccountCapitalCapView {
        account_identity: account_identity.to_owned(),
        mode,
        max_account_capital_krw: QuoteAmount::new(parse_decimal(&row.0)?)?,
        max_account_order_notional_krw: QuoteAmount::new(parse_decimal(&row.1)?)?,
        max_account_daily_notional_krw: QuoteAmount::new(parse_decimal(&row.2)?)?,
        max_account_asset_exposure_krw: QuoteAmount::new(parse_decimal(&row.3)?)?,
        max_account_daily_loss_krw: QuoteAmount::new(parse_decimal(&row.4)?)?,
        account_held_funds_krw: QuoteAmount::new(parse_decimal(&row.5)?)?,
        version: from_sql_u64(row.6)?,
        updated_at_utc: UtcTimestamp::parse_rfc3339(&row.7)?,
        request_id: RequestId::new(row.8)?,
        operator_note: row.9,
    }))
}

/// Load one strategy capital allocation by id inside an existing connection/transaction.
///
/// # Errors
/// Propagates SQLite or decoding failures.
pub(crate) fn load_allocation_by_id_in_tx(
    connection: &Connection,
    allocation_id: &AutomationCapitalAllocationId,
) -> Result<Option<AutomationStrategyCapitalAllocationView>, LabError> {
    let row = connection
        .query_row(
            "SELECT allocation_id, account_identity, mode, policy_id, revision_id, \
                    definition_digest, session_id, approval_id, approval_digest, \
                    allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                    max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                    valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                    updated_at_utc, last_request_id, note \
             FROM automation_strategy_capital_allocations \
             WHERE allocation_id=?1",
            [allocation_id.as_str()],
            decode_allocation_row,
        )
        .optional()
        .map_err(sql_error)?;
    row.transpose()
}

/// Load the durable capital allocation bound to `session_id`, if any exists.
///
/// Prefers an `ACTIVE` allocation; if only a `RECALLED` allocation exists, returns the
/// most recently updated one. Legacy sessions without an explicit allocation row return `None`.
///
/// # Errors
/// Propagates SQLite or decoding failures.
pub(crate) fn load_session_allocation_in_tx(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<Option<AutomationStrategyCapitalAllocationView>, LabError> {
    let row = connection
        .query_row(
            "SELECT allocation_id, account_identity, mode, policy_id, revision_id, \
                    definition_digest, session_id, approval_id, approval_digest, \
                    allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                    max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                    valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                    updated_at_utc, last_request_id, note \
             FROM automation_strategy_capital_allocations \
             WHERE session_id=?1 \
             ORDER BY CASE WHEN state='ACTIVE' THEN 0 ELSE 1 END, updated_at_utc DESC, allocation_id DESC \
             LIMIT 1",
            [session_id.as_str()],
            decode_allocation_row,
        )
        .optional()
        .map_err(sql_error)?;
    row.transpose()
}

fn load_active_allocations_for_account_in_tx(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
) -> Result<Vec<AutomationStrategyCapitalAllocationView>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT allocation_id, account_identity, mode, policy_id, revision_id, \
                    definition_digest, session_id, approval_id, approval_digest, \
                    allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                    max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                    valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                    updated_at_utc, last_request_id, note \
             FROM automation_strategy_capital_allocations \
             WHERE account_identity=?1 AND mode=?2 AND state='ACTIVE' \
             ORDER BY allocation_id ASC",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(
            params![account_identity, mode_name(mode)],
            decode_allocation_row,
        )
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    rows.into_iter().collect()
}

fn decode_allocation_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<AutomationStrategyCapitalAllocationView, LabError>> {
    let allocation_id: String = row.get(0)?;
    let account_identity: String = row.get(1)?;
    let mode_raw: String = row.get(2)?;
    let policy_id: String = row.get(3)?;
    let revision_id: String = row.get(4)?;
    let definition_digest: String = row.get(5)?;
    let session_id: Option<String> = row.get(6)?;
    let approval_id: String = row.get(7)?;
    let approval_digest: String = row.get(8)?;
    let allocated_amount_krw: String = row.get(9)?;
    let strategy_held_funds_krw: String = row.get(10)?;
    let max_order_notional_krw: String = row.get(11)?;
    let max_asset_exposure_krw: String = row.get(12)?;
    let max_loss_krw: String = row.get(13)?;
    let hard_stop_loss_bps: Option<i64> = row.get(14)?;
    let valid_from_utc: String = row.get(15)?;
    let valid_until_utc: String = row.get(16)?;
    let version: i64 = row.get(17)?;
    let state_raw: String = row.get(18)?;
    let created_at_utc: String = row.get(19)?;
    let updated_at_utc: String = row.get(20)?;
    let last_request_id: String = row.get(21)?;
    let note: Option<String> = row.get(22)?;

    Ok((|| {
        Ok(AutomationStrategyCapitalAllocationView {
            allocation_id: AutomationCapitalAllocationId::new(allocation_id)?,
            account_identity,
            mode: parse_mode(&mode_raw)?,
            policy_ref: PolicyRevisionRef {
                policy_id: PolicyId::new(policy_id)?,
                revision_id: PolicyRevisionId::new(revision_id)?,
                definition_digest: ContentHash::try_from(definition_digest)?,
            },
            session_id: session_id.map(AutomationSessionId::new).transpose()?,
            approval_id: AutomationApprovalId::new(approval_id)?,
            approval_digest: ContentHash::try_from(approval_digest)?,
            allocated_amount_krw: QuoteAmount::new(parse_decimal(&allocated_amount_krw)?)?,
            strategy_held_funds_krw: QuoteAmount::new(parse_decimal(&strategy_held_funds_krw)?)?,
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: QuoteAmount::new(parse_decimal(&max_order_notional_krw)?)?,
                max_asset_exposure_krw: QuoteAmount::new(parse_decimal(&max_asset_exposure_krw)?)?,
                max_loss_krw: QuoteAmount::new(parse_decimal(&max_loss_krw)?)?,
                hard_stop_loss_bps: hard_stop_loss_bps
                    .map(|raw| {
                        u32::try_from(raw).map_err(|_| {
                            LabError::DataCorrupt("invalid stored hard_stop_loss_bps".into())
                        })
                    })
                    .transpose()?,
            },
            valid_from_utc: UtcTimestamp::parse_rfc3339(&valid_from_utc)?,
            valid_until_utc: UtcTimestamp::parse_rfc3339(&valid_until_utc)?,
            version: from_sql_u64(version)?,
            state: parse_allocation_state(&state_raw)?,
            created_at_utc: UtcTimestamp::parse_rfc3339(&created_at_utc)?,
            updated_at_utc: UtcTimestamp::parse_rfc3339(&updated_at_utc)?,
            last_request_id: RequestId::new(last_request_id)?,
            note,
        })
    })())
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
pub(super) fn compute_session_cash_accounting_in_tx(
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
pub(super) fn compute_strategy_unreserved_krw(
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
pub(super) fn compute_account_cash_pool_in_tx(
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
pub(super) fn effective_session_unreserved_quote_in_tx(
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
pub(super) fn allocation_is_valid_for_new_risk(
    allocation: &AutomationStrategyCapitalAllocationView,
    now: UtcTimestamp,
) -> bool {
    allocation.state == AutomationCapitalAllocationState::Active
        && now >= allocation.valid_from_utc
        && now < allocation.valid_until_utc
}

/// Compute effective risk limits `min(strategy_limit, account_cap, session_risk)`.
pub(super) fn compute_effective_risk_limits(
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
pub(super) fn verify_order_cash_and_inventory_in_tx(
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
pub(super) fn validate_capital_risk_limits_in_tx(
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
pub(super) fn bound_entry_allocation_block_reason(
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
pub(super) fn load_session_capital_projection_in_tx(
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
fn build_segregation_view_in_tx(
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

fn load_latest_snapshot_for_account(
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

impl Store {
    /// Execute an idempotent account capital cap or strategy capital allocation write.
    ///
    /// Uses `TransactionBehavior::Immediate` and monotonic `version` CAS so concurrent
    /// governance mutations and order reservations serialize with zero race window.
    ///
    /// # Errors
    /// Rejects conflicting request-id reuse, cap/approval ceiling violations, CAS version
    /// mismatches, recall exceeding unreserved strategy cash, or storage failures.
    #[expect(
        clippy::too_many_lines,
        reason = "idempotent request readback and typed dispatch for all 5 capital governance actions"
    )]
    pub fn automation_capital_write(
        &mut self,
        write: &AutomationCapitalWrite,
        now: UtcTimestamp,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let request_id = write.request_id();
        let payload_digest = ContentHash::of_value(write)?;
        if let Some((existing_digest, state, response_json, reason)) = self
            .connection
            .query_row(
                "SELECT payload_digest, state, response_json, reason \
                 FROM automation_capital_requests WHERE request_id=?1",
                [request_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
        {
            if existing_digest != payload_digest.as_str() {
                return Err(LabError::Conflict(format!(
                    "capital request_id {request_id} was reused with a different payload"
                )));
            }
            return match state.as_str() {
                "APPLIED" => {
                    let raw = response_json.ok_or_else(|| {
                        LabError::DataCorrupt(
                            "applied capital request omitted its response payload".into(),
                        )
                    })?;
                    let mut response: AutomationCapitalWriteResponse =
                        serde_json::from_str(&raw).map_err(json_error)?;
                    response.receipt.outcome = AutomationCapitalWriteOutcome::Replayed;
                    Ok(response)
                }
                "REJECTED" => Err(LabError::Conflict(reason.unwrap_or_else(|| {
                    "capital governance command was previously rejected".into()
                }))),
                other => Err(LabError::DataCorrupt(format!(
                    "invalid capital request state: {other}"
                ))),
            };
        }

        if let Err(error) = write.validate() {
            persist_rejected_capital_request(
                &mut self.connection,
                write,
                &payload_digest,
                &error.to_string(),
                now,
            )?;
            return Err(error);
        }

        match write {
            AutomationCapitalWrite::SetAccountCap {
                request_id,
                account_identity,
                mode,
                expected_version,
                max_account_capital_krw,
                max_account_order_notional_krw,
                max_account_daily_notional_krw,
                max_account_asset_exposure_krw,
                max_account_daily_loss_krw,
                account_held_funds_krw,
                operator_note,
            } => self.apply_set_account_cap(
                write,
                &payload_digest,
                SetAccountCapInput {
                    request_id,
                    account_identity,
                    mode: *mode,
                    expected_version: *expected_version,
                    max_account_capital_krw: *max_account_capital_krw,
                    max_account_order_notional_krw: *max_account_order_notional_krw,
                    max_account_daily_notional_krw: *max_account_daily_notional_krw,
                    max_account_asset_exposure_krw: *max_account_asset_exposure_krw,
                    max_account_daily_loss_krw: *max_account_daily_loss_krw,
                    account_held_funds_krw: *account_held_funds_krw,
                    operator_note: operator_note.as_deref(),
                    now,
                },
            ),
            AutomationCapitalWrite::AllocateCapital {
                request_id,
                allocation_id,
                account_identity,
                mode,
                policy_ref,
                session_id,
                approval_id,
                allocated_amount_krw,
                strategy_held_funds_krw,
                risk_limits,
                valid_from_utc,
                valid_until_utc,
                note,
            } => self.apply_allocate_capital(
                write,
                &payload_digest,
                AllocateCapitalInput {
                    request_id,
                    allocation_id,
                    account_identity,
                    mode: *mode,
                    policy_ref,
                    session_id: session_id.as_ref(),
                    approval_id,
                    allocated_amount_krw: *allocated_amount_krw,
                    strategy_held_funds_krw: *strategy_held_funds_krw,
                    risk_limits,
                    valid_from_utc: *valid_from_utc,
                    valid_until_utc: *valid_until_utc,
                    note: note.as_deref(),
                    now,
                },
            ),
            AutomationCapitalWrite::UpdateAllocation {
                request_id,
                allocation_id,
                expected_version,
                allocated_amount_krw,
                strategy_held_funds_krw,
                risk_limits,
                valid_from_utc,
                valid_until_utc,
                note,
            } => self.apply_update_allocation(
                write,
                &payload_digest,
                UpdateAllocationInput {
                    request_id,
                    allocation_id,
                    expected_version: *expected_version,
                    allocated_amount_krw: *allocated_amount_krw,
                    strategy_held_funds_krw: *strategy_held_funds_krw,
                    risk_limits,
                    valid_from_utc: *valid_from_utc,
                    valid_until_utc: *valid_until_utc,
                    note: note.as_deref(),
                    now,
                },
            ),
            AutomationCapitalWrite::RecallCapital {
                request_id,
                allocation_id,
                expected_version,
                recall_amount_krw,
                note,
            } => self.apply_recall_capital(
                write,
                &payload_digest,
                request_id,
                allocation_id,
                *expected_version,
                *recall_amount_krw,
                note.as_deref(),
                now,
            ),
            AutomationCapitalWrite::BindAllocationSession {
                request_id,
                allocation_id,
                expected_version,
                session_id,
            } => self.apply_bind_allocation_session(
                write,
                &payload_digest,
                request_id,
                allocation_id,
                *expected_version,
                session_id,
                now,
            ),
        }
    }

    /// Reconcile the account-wide shared cap, active allocations, and 5-way segregation.
    ///
    /// # Errors
    /// Rejects invalid account identity or SQLite/decoding failures.
    pub fn automation_account_capital_summary(
        &self,
        account_identity: &str,
        mode: AutomationSessionMode,
        now: UtcTimestamp,
    ) -> Result<AutomationAccountCapitalSummaryView, LabError> {
        validate_account_identity(mode, account_identity)?;
        let snapshot = load_latest_snapshot_for_account(&self.connection, account_identity)?;
        let balances = snapshot
            .as_ref()
            .map_or(&[][..], |(_, _, items)| items.as_slice());
        let krw = balances.iter().find(|b| b.currency == "KRW");
        let quote_free = snapshot
            .as_ref()
            .map(|_| krw.map_or(Decimal::ZERO, |b| b.balance));
        let quote_locked = snapshot
            .as_ref()
            .map(|_| krw.map_or(Decimal::ZERO, |b| b.locked));
        let (local_reserved_opt, _) =
            local_reservations(&self.connection, account_identity, "KRW")?;
        let local_reserved = local_reserved_opt.map_or(Decimal::ZERO, QuoteAmount::get);
        let pool = compute_account_cash_pool_in_tx(
            &self.connection,
            account_identity,
            mode,
            quote_free,
            local_reserved,
            None,
        )?;
        let remaining_allocatable = pool
            .account_cap
            .as_ref()
            .map(|cap| {
                cap.max_account_capital_krw
                    .get()
                    .checked_sub(pool.total_active_allocated_krw)
                    .and_then(|v| v.checked_sub(pool.account_held_funds_krw))
                    .ok_or_else(|| {
                        LabError::AccountingInvariant("remaining allocatable cap underflow".into())
                    })
                    .map(|v| v.max(Decimal::ZERO))
                    .and_then(QuoteAmount::new)
            })
            .transpose()?;
        let segregation = build_segregation_view_in_tx(
            &self.connection,
            account_identity,
            mode,
            balances,
            &pool,
            None,
            None,
            None,
        )?;
        Ok(AutomationAccountCapitalSummaryView {
            account_identity: account_identity.to_owned(),
            mode,
            account_cap: pool.account_cap,
            total_active_allocated_krw: QuoteAmount::new(pool.total_active_allocated_krw)?,
            total_active_strategy_held_funds_krw: QuoteAmount::new(
                pool.total_active_strategy_held_funds_krw,
            )?,
            remaining_allocatable_cap_krw: remaining_allocatable,
            account_quote_free_krw: quote_free.map(QuoteAmount::new).transpose()?,
            account_quote_exchange_locked_krw: quote_locked.map(QuoteAmount::new).transpose()?,
            account_local_reserved_quote_krw: QuoteAmount::new(local_reserved)?,
            account_tradable_free_quote_krw: pool
                .account_tradable_free_raw
                .map(|raw| QuoteAmount::new(raw.max(Decimal::ZERO)))
                .transpose()?,
            active_allocations: pool.active_allocations,
            segregation,
            observed_at_utc: now,
        })
    }

    /// Inspect one session's capital allocation status and 5-way segregation breakdown.
    /// Legacy sessions without an explicit allocation record return `capital_allocation: None`
    /// with `unattributed_legacy_session: true` and never backfill historical attribution.
    ///
    /// # Errors
    /// Rejects unknown session ids or SQLite/decoding failures.
    pub fn automation_session_capital_status(
        &self,
        session_id: &AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationSessionCapitalStatusView, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT account_identity, mode, risk_json FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown automation session".into()))?;
        let account_identity = row.0;
        let mode = parse_mode(&row.1)?;
        let risk: AutomationRiskPolicy = serde_json::from_str(&row.2).map_err(json_error)?;
        let snapshot = load_latest_snapshot_for_account(&self.connection, &account_identity)?;
        let balances = snapshot
            .as_ref()
            .map_or(&[][..], |(_, _, items)| items.as_slice());
        let snapshot_quote_free = snapshot.as_ref().map(|_| {
            balances
                .iter()
                .find(|b| b.currency == "KRW")
                .map_or(Decimal::ZERO, |b| b.balance)
        });
        let (local_reserved_opt, _) =
            local_reservations(&self.connection, &account_identity, "KRW")?;
        let local_reserved_quote = local_reserved_opt.map_or(Decimal::ZERO, QuoteAmount::get);
        let mark_price = latest_mark_price(&self.connection, session_id)?;

        let projection = load_session_capital_projection_in_tx(
            &self.connection,
            SessionCapitalProjectionInput {
                session_id,
                account_identity: &account_identity,
                mode,
                risk: &risk,
                balances,
                snapshot_quote_free,
                local_reserved_quote,
                mark_price,
                external_flow: None,
                now,
            },
        )?;

        if let Some(proj) = projection {
            let account_cap = proj.account_cap.clone();
            let segregation = proj.segregation.clone();
            Ok(AutomationSessionCapitalStatusView {
                session_id: session_id.clone(),
                account_identity,
                mode,
                unattributed_legacy_session: false,
                unattributed_reason: None,
                account_cap,
                capital_allocation: Some(proj),
                segregation,
                observed_at_utc: now,
            })
        } else {
            let pool = compute_account_cash_pool_in_tx(
                &self.connection,
                &account_identity,
                mode,
                snapshot_quote_free,
                local_reserved_quote,
                Some(session_id),
            )?;
            let acct = compute_session_cash_accounting_in_tx(&self.connection, session_id)?;
            let segregation = build_segregation_view_in_tx(
                &self.connection,
                &account_identity,
                mode,
                balances,
                &pool,
                Some((session_id, &acct, Decimal::ZERO)),
                None,
                None,
            )?;
            Ok(AutomationSessionCapitalStatusView {
                session_id: session_id.clone(),
                account_identity,
                mode,
                unattributed_legacy_session: true,
                unattributed_reason: Some(UNATTRIBUTED_LEGACY_SESSION_REASON.to_owned()),
                account_cap: pool.account_cap,
                capital_allocation: None,
                segregation,
                observed_at_utc: now,
            })
        }
    }

    /// List durable strategy capital allocations with optional account/mode filters.
    ///
    /// # Errors
    /// Rejects out-of-range page limits or SQLite/decoding failures.
    pub fn automation_list_capital_allocations(
        &self,
        account_identity: Option<&str>,
        mode: Option<AutomationSessionMode>,
        include_recalled: bool,
        offset: u32,
        limit: u32,
    ) -> Result<AutomationCapitalAllocationPage, LabError> {
        if limit == 0 || limit > MAX_AUTOMATION_PAGE {
            return Err(LabError::InvalidConfig(format!(
                "capital allocation page limit must be in 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let mode_str = mode.map(mode_name);
        let state_filter = if include_recalled {
            None
        } else {
            Some("ACTIVE")
        };
        let total_raw: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_strategy_capital_allocations \
                 WHERE (?1 IS NULL OR account_identity=?1) \
                   AND (?2 IS NULL OR mode=?2) \
                   AND (?3 IS NULL OR state=?3)",
                params![account_identity, mode_str, state_filter],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_raw)?;

        let mut stmt = self
            .connection
            .prepare(
                "SELECT allocation_id, account_identity, mode, policy_id, revision_id, \
                        definition_digest, session_id, approval_id, approval_digest, \
                        allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                        max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                        valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                        updated_at_utc, last_request_id, note \
                 FROM automation_strategy_capital_allocations \
                 WHERE (?1 IS NULL OR account_identity=?1) \
                   AND (?2 IS NULL OR mode=?2) \
                   AND (?3 IS NULL OR state=?3) \
                 ORDER BY updated_at_utc DESC, allocation_id ASC \
                 LIMIT ?4 OFFSET ?5",
            )
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(
                params![
                    account_identity,
                    mode_str,
                    state_filter,
                    i64::from(limit),
                    i64::from(offset)
                ],
                decode_allocation_row,
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let items: Vec<_> = rows.into_iter().collect::<Result<_, _>>()?;
        let returned_count = u64::try_from(items.len()).unwrap_or(0);
        let next_offset = if u64::from(offset).saturating_add(returned_count) < total_count {
            offset.checked_add(limit)
        } else {
            None
        };
        Ok(AutomationCapitalAllocationPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }

    /// List append-only capital allocation and recall ledger events (newest first).
    ///
    /// # Errors
    /// Rejects out-of-range page limits or SQLite/decoding failures.
    pub fn automation_list_capital_events(
        &self,
        account_identity: Option<&str>,
        allocation_id: Option<&AutomationCapitalAllocationId>,
        session_id: Option<&AutomationSessionId>,
        offset: u32,
        limit: u32,
    ) -> Result<AutomationCapitalEventPage, LabError> {
        if limit == 0 || limit > MAX_AUTOMATION_PAGE {
            return Err(LabError::InvalidConfig(format!(
                "capital event page limit must be in 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let alloc_str = allocation_id.map(AutomationCapitalAllocationId::as_str);
        let session_str = session_id.map(AutomationSessionId::as_str);
        let total_raw: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_strategy_capital_events \
                 WHERE (?1 IS NULL OR account_identity=?1) \
                   AND (?2 IS NULL OR allocation_id=?2) \
                   AND (?3 IS NULL OR session_id=?3)",
                params![account_identity, alloc_str, session_str],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_raw)?;

        let mut stmt = self
            .connection
            .prepare(
                "SELECT event_sequence, event_kind, account_identity, mode, allocation_id, \
                        session_id, approval_id, request_id, version, delta_allocated_krw, \
                        allocated_after_krw, held_funds_after_krw, valid_from_utc, \
                        valid_until_utc, detail_json, observed_at_utc \
                 FROM automation_strategy_capital_events \
                 WHERE (?1 IS NULL OR account_identity=?1) \
                   AND (?2 IS NULL OR allocation_id=?2) \
                   AND (?3 IS NULL OR session_id=?3) \
                 ORDER BY event_sequence DESC \
                 LIMIT ?4 OFFSET ?5",
            )
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(
                params![
                    account_identity,
                    alloc_str,
                    session_str,
                    i64::from(limit),
                    i64::from(offset)
                ],
                decode_event_row,
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let items: Vec<_> = rows.into_iter().collect::<Result<_, _>>()?;
        let returned_count = u64::try_from(items.len()).unwrap_or(0);
        let next_offset = if u64::from(offset).saturating_add(returned_count) < total_count {
            offset.checked_add(limit)
        } else {
            None
        };
        Ok(AutomationCapitalEventPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "atomic account cap upsert, active-allocation upper-bound check, event, and receipt"
    )]
    fn apply_set_account_cap(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        input: SetAccountCapInput<'_>,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let existing =
            load_account_capital_cap_in_tx(&transaction, input.account_identity, input.mode)?;
        let current_version = existing.as_ref().map_or(0, |cap| cap.version);
        if input.expected_version != current_version {
            drop(transaction);
            let error = LabError::Conflict(format!(
                "ACCOUNT_CAP_VERSION_CONFLICT: expected version {}, current version {current_version}",
                input.expected_version
            ));
            persist_rejected_capital_request(
                &mut self.connection,
                write,
                payload_digest,
                &error.to_string(),
                input.now,
            )?;
            return Err(error);
        }
        let active_allocations = load_active_allocations_for_account_in_tx(
            &transaction,
            input.account_identity,
            input.mode,
        )?;
        let total_active_allocated = sum_active_allocations(&active_allocations, None)?;
        let required_cap = total_active_allocated
            .checked_add(input.account_held_funds_krw.get())
            .ok_or_else(|| {
                LabError::AccountingInvariant("account cap requirement overflow".into())
            })?;
        if required_cap > input.max_account_capital_krw.get() {
            drop(transaction);
            let error = LabError::Conflict(format!(
                "ACCOUNT_CAPITAL_CAP_BELOW_ACTIVE_COMMITMENTS: active allocations ({total_active_allocated}) + account_held_funds ({}) = {required_cap} exceeds max_account_capital_krw ({})",
                input.account_held_funds_krw.get(),
                input.max_account_capital_krw.get()
            ));
            persist_rejected_capital_request(
                &mut self.connection,
                write,
                payload_digest,
                &error.to_string(),
                input.now,
            )?;
            return Err(error);
        }

        let next_version = current_version
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("account cap version overflow".into()))?;
        transaction
            .execute(
                "INSERT INTO automation_account_capital_caps(\
                     account_identity, mode, max_account_capital_krw, max_account_order_notional_krw, \
                     max_account_daily_notional_krw, max_account_asset_exposure_krw, \
                     max_account_daily_loss_krw, account_held_funds_krw, version, \
                     updated_at_utc, request_id, operator_note\
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) \
                 ON CONFLICT(account_identity, mode) DO UPDATE SET \
                     max_account_capital_krw=excluded.max_account_capital_krw, \
                     max_account_order_notional_krw=excluded.max_account_order_notional_krw, \
                     max_account_daily_notional_krw=excluded.max_account_daily_notional_krw, \
                     max_account_asset_exposure_krw=excluded.max_account_asset_exposure_krw, \
                     max_account_daily_loss_krw=excluded.max_account_daily_loss_krw, \
                     account_held_funds_krw=excluded.account_held_funds_krw, \
                     version=excluded.version, \
                     updated_at_utc=excluded.updated_at_utc, \
                     request_id=excluded.request_id, \
                     operator_note=excluded.operator_note",
                params![
                    input.account_identity,
                    mode_name(input.mode),
                    input.max_account_capital_krw.get().to_string(),
                    input.max_account_order_notional_krw.get().to_string(),
                    input.max_account_daily_notional_krw.get().to_string(),
                    input.max_account_asset_exposure_krw.get().to_string(),
                    input.max_account_daily_loss_krw.get().to_string(),
                    input.account_held_funds_krw.get().to_string(),
                    to_sql_u64(next_version)?,
                    input.now.to_rfc3339(),
                    input.request_id.as_str(),
                    input.operator_note,
                ],
            )
            .map_err(sql_error)?;

        let cap_view = AutomationAccountCapitalCapView {
            account_identity: input.account_identity.to_owned(),
            mode: input.mode,
            max_account_capital_krw: input.max_account_capital_krw,
            max_account_order_notional_krw: input.max_account_order_notional_krw,
            max_account_daily_notional_krw: input.max_account_daily_notional_krw,
            max_account_asset_exposure_krw: input.max_account_asset_exposure_krw,
            max_account_daily_loss_krw: input.max_account_daily_loss_krw,
            account_held_funds_krw: input.account_held_funds_krw,
            version: next_version,
            updated_at_utc: input.now,
            request_id: input.request_id.clone(),
            operator_note: input.operator_note.map(ToOwned::to_owned),
        };
        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::AccountCapSet,
                account_identity: input.account_identity,
                mode: input.mode,
                allocation_id: None,
                session_id: None,
                approval_id: None,
                request_id: input.request_id,
                version: next_version,
                delta_allocated_krw: Decimal::ZERO,
                allocated_after_krw: total_active_allocated,
                held_funds_after_krw: input.account_held_funds_krw.get(),
                valid_from_utc: None,
                valid_until_utc: None,
                detail_json: serde_json::json!({
                    "max_account_capital_krw": cap_view.max_account_capital_krw,
                    "max_account_order_notional_krw": cap_view.max_account_order_notional_krw,
                    "max_account_daily_notional_krw": cap_view.max_account_daily_notional_krw,
                    "max_account_asset_exposure_krw": cap_view.max_account_asset_exposure_krw,
                    "max_account_daily_loss_krw": cap_view.max_account_daily_loss_krw,
                    "account_held_funds_krw": cap_view.account_held_funds_krw,
                    "operator_note": cap_view.operator_note,
                }),
                observed_at_utc: input.now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: input.request_id.clone(),
                action: AutomationCapitalWriteAction::SetAccountCap,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: next_version,
                observed_at_utc: input.now,
                reason: None,
            },
            account_cap: Some(cap_view),
            allocation: None,
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(
            &transaction,
            write,
            payload_digest,
            &response,
            input.now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "validates approval, account cap, and session history then inserts allocation, event, and receipt atomically"
    )]
    fn apply_allocate_capital(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        input: AllocateCapitalInput<'_>,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let reject = |conn: &mut rusqlite::Connection,
                      error: LabError|
         -> Result<AutomationCapitalWriteResponse, LabError> {
            persist_rejected_capital_request(
                conn,
                write,
                payload_digest,
                &error.to_string(),
                input.now,
            )?;
            Err(error)
        };

        if load_allocation_by_id_in_tx(&transaction, input.allocation_id)?.is_some() {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_ID_ALREADY_EXISTS: capital allocation {} already exists",
                    input.allocation_id
                )),
            );
        }

        let Some(account_cap) =
            load_account_capital_cap_in_tx(&transaction, input.account_identity, input.mode)?
        else {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::BlockedEvidence(format!(
                    "ACCOUNT_CAPITAL_CAP_NOT_CONFIGURED: configure account capital cap for ({}, {:?}) before allocating strategy capital",
                    input.account_identity, input.mode
                )),
            );
        };

        let Some(approval) =
            adoption_approval::load_approval_in_tx(&transaction, input.approval_id)?
        else {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::InvalidConfig(format!(
                    "CAPITAL_APPROVAL_NOT_FOUND: unknown strategy adoption approval {}",
                    input.approval_id
                )),
            );
        };

        if let Err(error) = validate_allocation_against_approval_and_cap(
            input.account_identity,
            input.mode,
            input.policy_ref,
            input.allocated_amount_krw,
            input.risk_limits,
            input.valid_from_utc,
            input.valid_until_utc,
            &approval,
            &account_cap,
        ) {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        let active_allocations = load_active_allocations_for_account_in_tx(
            &transaction,
            input.account_identity,
            input.mode,
        )?;
        let existing_total = sum_active_allocations(&active_allocations, None)?;
        let projected_total = existing_total
            .checked_add(input.allocated_amount_krw.get())
            .and_then(|v| v.checked_add(account_cap.account_held_funds_krw.get()))
            .ok_or_else(|| {
                LabError::AccountingInvariant("projected capital allocation overflow".into())
            })?;
        if projected_total > account_cap.max_account_capital_krw.get() {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ACCOUNT_CAPITAL_CAP_EXCEEDED: active allocations ({existing_total}) + requested ({}) + account_held_funds ({}) = {projected_total} exceeds max_account_capital_krw ({})",
                    input.allocated_amount_krw.get(),
                    account_cap.account_held_funds_krw.get(),
                    account_cap.max_account_capital_krw.get()
                )),
            );
        }

        if let Some(session_id) = input.session_id
            && let Err(error) = validate_session_for_new_allocation_binding(
                &transaction,
                session_id,
                input.account_identity,
                input.mode,
                input.policy_ref,
                input.approval_id,
            )
        {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        transaction
            .execute(
                "INSERT INTO automation_strategy_capital_allocations(\
                     allocation_id, account_identity, mode, policy_id, revision_id, \
                     definition_digest, session_id, approval_id, approval_digest, \
                     allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                     max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                     valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                     updated_at_utc, last_request_id, note\
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,1,'ACTIVE',?18,?18,?19,?20)",
                params![
                    input.allocation_id.as_str(),
                    input.account_identity,
                    mode_name(input.mode),
                    input.policy_ref.policy_id.as_str(),
                    input.policy_ref.revision_id.as_str(),
                    input.policy_ref.definition_digest.as_str(),
                    input.session_id.map(AutomationSessionId::as_str),
                    input.approval_id.as_str(),
                    approval.approval_digest.as_str(),
                    input.allocated_amount_krw.get().to_string(),
                    input.strategy_held_funds_krw.get().to_string(),
                    input.risk_limits.max_order_notional_krw.get().to_string(),
                    input.risk_limits.max_asset_exposure_krw.get().to_string(),
                    input.risk_limits.max_loss_krw.get().to_string(),
                    input.risk_limits.hard_stop_loss_bps.map(i64::from),
                    input.valid_from_utc.to_rfc3339(),
                    input.valid_until_utc.to_rfc3339(),
                    input.now.to_rfc3339(),
                    input.request_id.as_str(),
                    input.note,
                ],
            )
            .map_err(sql_error)?;

        let allocation_view = AutomationStrategyCapitalAllocationView {
            allocation_id: input.allocation_id.clone(),
            account_identity: input.account_identity.to_owned(),
            mode: input.mode,
            policy_ref: input.policy_ref.clone(),
            session_id: input.session_id.cloned(),
            approval_id: input.approval_id.clone(),
            approval_digest: approval.approval_digest,
            allocated_amount_krw: input.allocated_amount_krw,
            strategy_held_funds_krw: input.strategy_held_funds_krw,
            risk_limits: input.risk_limits.clone(),
            valid_from_utc: input.valid_from_utc,
            valid_until_utc: input.valid_until_utc,
            version: 1,
            state: AutomationCapitalAllocationState::Active,
            created_at_utc: input.now,
            updated_at_utc: input.now,
            last_request_id: input.request_id.clone(),
            note: input.note.map(ToOwned::to_owned),
        };
        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::CapitalAllocated,
                account_identity: input.account_identity,
                mode: input.mode,
                allocation_id: Some(input.allocation_id),
                session_id: input.session_id,
                approval_id: Some(input.approval_id),
                request_id: input.request_id,
                version: 1,
                delta_allocated_krw: input.allocated_amount_krw.get(),
                allocated_after_krw: input.allocated_amount_krw.get(),
                held_funds_after_krw: input.strategy_held_funds_krw.get(),
                valid_from_utc: Some(input.valid_from_utc),
                valid_until_utc: Some(input.valid_until_utc),
                detail_json: serde_json::json!({
                    "risk_limits": allocation_view.risk_limits,
                    "note": allocation_view.note,
                }),
                observed_at_utc: input.now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: input.request_id.clone(),
                action: AutomationCapitalWriteAction::AllocateCapital,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: 1,
                observed_at_utc: input.now,
                reason: None,
            },
            account_cap: Some(account_cap),
            allocation: Some(allocation_view),
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(
            &transaction,
            write,
            payload_digest,
            &response,
            input.now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "validates CAS, approval, account cap, and unreserved balance then persists update and event atomically"
    )]
    fn apply_update_allocation(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        input: UpdateAllocationInput<'_>,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let reject = |conn: &mut rusqlite::Connection,
                      error: LabError|
         -> Result<AutomationCapitalWriteResponse, LabError> {
            persist_rejected_capital_request(
                conn,
                write,
                payload_digest,
                &error.to_string(),
                input.now,
            )?;
            Err(error)
        };

        let Some(existing) = load_allocation_by_id_in_tx(&transaction, input.allocation_id)? else {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::InvalidConfig(format!(
                    "ALLOCATION_NOT_FOUND: unknown capital allocation {}",
                    input.allocation_id
                )),
            );
        };
        if existing.state != AutomationCapitalAllocationState::Active {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_NOT_ACTIVE: capital allocation {} is {:?}",
                    existing.allocation_id, existing.state
                )),
            );
        }
        if existing.version != input.expected_version {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_VERSION_CONFLICT: expected version {}, current version {}",
                    input.expected_version, existing.version
                )),
            );
        }
        let Some(account_cap) = load_account_capital_cap_in_tx(
            &transaction,
            &existing.account_identity,
            existing.mode,
        )?
        else {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::BlockedEvidence(
                    "ACCOUNT_CAPITAL_CAP_NOT_CONFIGURED: account capital cap is missing".into(),
                ),
            );
        };
        let approval = adoption_approval::load_approval_in_tx(&transaction, &existing.approval_id)?
            .ok_or_else(|| {
                LabError::DataCorrupt(format!(
                    "allocation {} references missing approval {}",
                    existing.allocation_id, existing.approval_id
                ))
            })?;

        if let Err(error) = validate_allocation_against_approval_and_cap(
            &existing.account_identity,
            existing.mode,
            &existing.policy_ref,
            input.allocated_amount_krw,
            input.risk_limits,
            input.valid_from_utc,
            input.valid_until_utc,
            &approval,
            &account_cap,
        ) {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        let active_allocations = load_active_allocations_for_account_in_tx(
            &transaction,
            &existing.account_identity,
            existing.mode,
        )?;
        let others_total =
            sum_active_allocations(&active_allocations, Some(&existing.allocation_id))?;
        let projected_total = others_total
            .checked_add(input.allocated_amount_krw.get())
            .and_then(|v| v.checked_add(account_cap.account_held_funds_krw.get()))
            .ok_or_else(|| {
                LabError::AccountingInvariant("projected capital update overflow".into())
            })?;
        if projected_total > account_cap.max_account_capital_krw.get() {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ACCOUNT_CAPITAL_CAP_EXCEEDED: other active allocations ({others_total}) + updated ({}) + account_held_funds ({}) = {projected_total} exceeds max_account_capital_krw ({})",
                    input.allocated_amount_krw.get(),
                    account_cap.account_held_funds_krw.get(),
                    account_cap.max_account_capital_krw.get()
                )),
            );
        }

        if let Some(session_id) = &existing.session_id {
            let acct = compute_session_cash_accounting_in_tx(&transaction, session_id)?;
            if acct.unresolved_order_count > 0 {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(
                        "CAPITAL_UPDATE_BLOCKED_UNRESOLVED_ORDERS: resolve session orders before modifying capital allocation"
                            .into(),
                    ),
                );
            }
            let new_unreserved = input
                .allocated_amount_krw
                .get()
                .checked_sub(input.strategy_held_funds_krw.get())
                .and_then(|v| v.checked_add(acct.settled_net_quote_cashflow_krw))
                .and_then(|v| v.checked_sub(acct.active_reserved_quote_krw))
                .ok_or_else(|| {
                    LabError::AccountingInvariant("updated unreserved overflow".into())
                })?;
            if new_unreserved < Decimal::ZERO {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(format!(
                        "CAPITAL_UPDATE_EXCEEDS_UNRESERVED_CASH: updated allocation/held funds would leave negative unreserved cash ({new_unreserved})"
                    )),
                );
            }
        }

        let next_version = existing
            .version
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("allocation version overflow".into()))?;
        let delta_allocated = input
            .allocated_amount_krw
            .get()
            .checked_sub(existing.allocated_amount_krw.get())
            .ok_or_else(|| LabError::AccountingInvariant("allocation delta overflow".into()))?;

        let updated = transaction
            .execute(
                "UPDATE automation_strategy_capital_allocations \
                 SET allocated_amount_krw=?1, strategy_held_funds_krw=?2, \
                     max_order_notional_krw=?3, max_asset_exposure_krw=?4, \
                     max_loss_krw=?5, hard_stop_loss_bps=?6, \
                     valid_from_utc=?7, valid_until_utc=?8, \
                     version=?9, updated_at_utc=?10, last_request_id=?11, note=?12 \
                 WHERE allocation_id=?13 AND version=?14 AND state='ACTIVE'",
                params![
                    input.allocated_amount_krw.get().to_string(),
                    input.strategy_held_funds_krw.get().to_string(),
                    input.risk_limits.max_order_notional_krw.get().to_string(),
                    input.risk_limits.max_asset_exposure_krw.get().to_string(),
                    input.risk_limits.max_loss_krw.get().to_string(),
                    input.risk_limits.hard_stop_loss_bps.map(i64::from),
                    input.valid_from_utc.to_rfc3339(),
                    input.valid_until_utc.to_rfc3339(),
                    to_sql_u64(next_version)?,
                    input.now.to_rfc3339(),
                    input.request_id.as_str(),
                    input.note,
                    existing.allocation_id.as_str(),
                    to_sql_u64(existing.version)?,
                ],
            )
            .map_err(sql_error)?;
        if updated != 1 {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict("allocation CAS update conflicted".into()),
            );
        }

        let mut updated_view = existing;
        updated_view.allocated_amount_krw = input.allocated_amount_krw;
        updated_view.strategy_held_funds_krw = input.strategy_held_funds_krw;
        updated_view.risk_limits = input.risk_limits.clone();
        updated_view.valid_from_utc = input.valid_from_utc;
        updated_view.valid_until_utc = input.valid_until_utc;
        updated_view.version = next_version;
        updated_view.updated_at_utc = input.now;
        updated_view.last_request_id = input.request_id.clone();
        updated_view.note = input.note.map(ToOwned::to_owned);

        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::CapitalUpdated,
                account_identity: &updated_view.account_identity,
                mode: updated_view.mode,
                allocation_id: Some(&updated_view.allocation_id),
                session_id: updated_view.session_id.as_ref(),
                approval_id: Some(&updated_view.approval_id),
                request_id: input.request_id,
                version: next_version,
                delta_allocated_krw: delta_allocated,
                allocated_after_krw: updated_view.allocated_amount_krw.get(),
                held_funds_after_krw: updated_view.strategy_held_funds_krw.get(),
                valid_from_utc: Some(updated_view.valid_from_utc),
                valid_until_utc: Some(updated_view.valid_until_utc),
                detail_json: serde_json::json!({
                    "risk_limits": updated_view.risk_limits,
                    "note": updated_view.note,
                }),
                observed_at_utc: input.now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: input.request_id.clone(),
                action: AutomationCapitalWriteAction::UpdateAllocation,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: next_version,
                observed_at_utc: input.now,
                reason: None,
            },
            account_cap: Some(account_cap),
            allocation: Some(updated_view),
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(
            &transaction,
            write,
            payload_digest,
            &response,
            input.now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "atomic recall checks CAS, unresolved orders, unreserved cash, and open inventory then persists event and receipt"
    )]
    fn apply_recall_capital(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        request_id: &RequestId,
        allocation_id: &AutomationCapitalAllocationId,
        expected_version: u64,
        recall_amount_krw: QuoteAmount,
        note: Option<&str>,
        now: UtcTimestamp,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let reject = |conn: &mut rusqlite::Connection,
                      error: LabError|
         -> Result<AutomationCapitalWriteResponse, LabError> {
            persist_rejected_capital_request(conn, write, payload_digest, &error.to_string(), now)?;
            Err(error)
        };

        let Some(existing) = load_allocation_by_id_in_tx(&transaction, allocation_id)? else {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::InvalidConfig(format!(
                    "ALLOCATION_NOT_FOUND: unknown capital allocation {allocation_id}"
                )),
            );
        };
        if existing.state != AutomationCapitalAllocationState::Active {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_NOT_ACTIVE: capital allocation {} is {:?}",
                    existing.allocation_id, existing.state
                )),
            );
        }
        if existing.version != expected_version {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_VERSION_CONFLICT: expected version {expected_version}, current version {}",
                    existing.version
                )),
            );
        }
        let max_recall_against_held = existing
            .allocated_amount_krw
            .get()
            .checked_sub(existing.strategy_held_funds_krw.get())
            .ok_or_else(|| LabError::AccountingInvariant("recall held ceiling underflow".into()))?;
        if recall_amount_krw.get() > max_recall_against_held {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "CAPITAL_RECALL_EXCEEDS_ALLOCATION_OR_HELD: recall {} exceeds allocated ({}) minus strategy_held_funds ({})",
                    recall_amount_krw.get(),
                    existing.allocated_amount_krw.get(),
                    existing.strategy_held_funds_krw.get()
                )),
            );
        }

        let allocated_after = existing
            .allocated_amount_krw
            .get()
            .checked_sub(recall_amount_krw.get())
            .ok_or_else(|| LabError::AccountingInvariant("allocated_after underflow".into()))?;

        if let Some(session_id) = &existing.session_id {
            let acct = compute_session_cash_accounting_in_tx(&transaction, session_id)?;
            if acct.unresolved_order_count > 0 {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(format!(
                        "CAPITAL_RECALL_BLOCKED_UNRESOLVED_ORDERS: session {session_id} has {} unresolved order(s)",
                        acct.unresolved_order_count
                    )),
                );
            }
            let strategy_unreserved = compute_strategy_unreserved_krw(&existing, &acct)?;
            if recall_amount_krw.get() > strategy_unreserved {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(format!(
                        "CAPITAL_RECALL_EXCEEDS_UNRESERVED_CASH: recall {} exceeds strategy unreserved cash {} (deployed inventory and active order reservations cannot be recalled)",
                        recall_amount_krw.get(),
                        strategy_unreserved
                    )),
                );
            }
            if allocated_after.is_zero()
                && (acct.strategy_base_qty > Decimal::ZERO || acct.active_order_count > 0)
            {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(format!(
                        "CAPITAL_RECALL_FULL_REQUIRES_FLAT_SESSION: cannot fully recall allocation while session {session_id} holds {} base asset or {} active order(s)",
                        acct.strategy_base_qty, acct.active_order_count
                    )),
                );
            }
        }

        let next_state = if allocated_after.is_zero() {
            AutomationCapitalAllocationState::Recalled
        } else {
            AutomationCapitalAllocationState::Active
        };
        let next_version = existing
            .version
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("allocation version overflow".into()))?;
        let changed = transaction
            .execute(
                "UPDATE automation_strategy_capital_allocations \
                 SET allocated_amount_krw=?1, version=?2, state=?3, updated_at_utc=?4, \
                     last_request_id=?5, note=COALESCE(?6, note) \
                 WHERE allocation_id=?7 AND version=?8 AND state='ACTIVE'",
                params![
                    allocated_after.to_string(),
                    to_sql_u64(next_version)?,
                    allocation_state_name(next_state),
                    now.to_rfc3339(),
                    request_id.as_str(),
                    note,
                    existing.allocation_id.as_str(),
                    to_sql_u64(existing.version)?,
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict("capital recall CAS update conflicted".into()),
            );
        }

        let account_cap = load_account_capital_cap_in_tx(
            &transaction,
            &existing.account_identity,
            existing.mode,
        )?;
        let mut updated_view = existing;
        updated_view.allocated_amount_krw = QuoteAmount::new(allocated_after)?;
        updated_view.version = next_version;
        updated_view.state = next_state;
        updated_view.updated_at_utc = now;
        updated_view.last_request_id = request_id.clone();
        if let Some(note) = note {
            updated_view.note = Some(note.to_owned());
        }

        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::CapitalRecalled,
                account_identity: &updated_view.account_identity,
                mode: updated_view.mode,
                allocation_id: Some(&updated_view.allocation_id),
                session_id: updated_view.session_id.as_ref(),
                approval_id: Some(&updated_view.approval_id),
                request_id,
                version: next_version,
                delta_allocated_krw: -recall_amount_krw.get(),
                allocated_after_krw: allocated_after,
                held_funds_after_krw: updated_view.strategy_held_funds_krw.get(),
                valid_from_utc: Some(updated_view.valid_from_utc),
                valid_until_utc: Some(updated_view.valid_until_utc),
                detail_json: serde_json::json!({
                    "recalled_amount_krw": recall_amount_krw,
                    "state_after": allocation_state_name(next_state),
                    "note": note,
                }),
                observed_at_utc: now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: request_id.clone(),
                action: AutomationCapitalWriteAction::RecallCapital,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: next_version,
                observed_at_utc: now,
                reason: None,
            },
            account_cap,
            allocation: Some(updated_view),
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(&transaction, write, payload_digest, &response, now)?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "atomic session-binding CAS verifies scope and history then persists event and receipt"
    )]
    fn apply_bind_allocation_session(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        request_id: &RequestId,
        allocation_id: &AutomationCapitalAllocationId,
        expected_version: u64,
        session_id: &AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let reject = |conn: &mut rusqlite::Connection,
                      error: LabError|
         -> Result<AutomationCapitalWriteResponse, LabError> {
            persist_rejected_capital_request(conn, write, payload_digest, &error.to_string(), now)?;
            Err(error)
        };

        let Some(existing) = load_allocation_by_id_in_tx(&transaction, allocation_id)? else {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::InvalidConfig(format!(
                    "ALLOCATION_NOT_FOUND: unknown capital allocation {allocation_id}"
                )),
            );
        };
        if existing.state != AutomationCapitalAllocationState::Active {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_NOT_ACTIVE: capital allocation {} is {:?}",
                    existing.allocation_id, existing.state
                )),
            );
        }
        if existing.version != expected_version {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_VERSION_CONFLICT: expected version {expected_version}, current version {}",
                    existing.version
                )),
            );
        }
        if let Some(bound) = &existing.session_id {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_ALREADY_BOUND: capital allocation {allocation_id} is already bound to session {bound}"
                )),
            );
        }
        if let Err(error) = validate_session_for_new_allocation_binding(
            &transaction,
            session_id,
            &existing.account_identity,
            existing.mode,
            &existing.policy_ref,
            &existing.approval_id,
        ) {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        let next_version = existing
            .version
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("allocation version overflow".into()))?;
        let changed = transaction
            .execute(
                "UPDATE automation_strategy_capital_allocations \
                 SET session_id=?1, version=?2, updated_at_utc=?3, last_request_id=?4 \
                 WHERE allocation_id=?5 AND version=?6 AND state='ACTIVE' AND session_id IS NULL",
                params![
                    session_id.as_str(),
                    to_sql_u64(next_version)?,
                    now.to_rfc3339(),
                    request_id.as_str(),
                    existing.allocation_id.as_str(),
                    to_sql_u64(existing.version)?,
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict("allocation session binding CAS conflicted".into()),
            );
        }

        let account_cap = load_account_capital_cap_in_tx(
            &transaction,
            &existing.account_identity,
            existing.mode,
        )?;
        let mut updated_view = existing;
        updated_view.session_id = Some(session_id.clone());
        updated_view.version = next_version;
        updated_view.updated_at_utc = now;
        updated_view.last_request_id = request_id.clone();

        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::AllocationSessionBound,
                account_identity: &updated_view.account_identity,
                mode: updated_view.mode,
                allocation_id: Some(&updated_view.allocation_id),
                session_id: Some(session_id),
                approval_id: Some(&updated_view.approval_id),
                request_id,
                version: next_version,
                delta_allocated_krw: Decimal::ZERO,
                allocated_after_krw: updated_view.allocated_amount_krw.get(),
                held_funds_after_krw: updated_view.strategy_held_funds_krw.get(),
                valid_from_utc: Some(updated_view.valid_from_utc),
                valid_until_utc: Some(updated_view.valid_until_utc),
                detail_json: serde_json::json!({
                    "session_id": session_id,
                }),
                observed_at_utc: now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: request_id.clone(),
                action: AutomationCapitalWriteAction::BindAllocationSession,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: next_version,
                observed_at_utc: now,
                reason: None,
            },
            account_cap,
            allocation: Some(updated_view),
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(&transaction, write, payload_digest, &response, now)?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }
}

#[derive(Clone, Copy)]
struct SetAccountCapInput<'a> {
    request_id: &'a RequestId,
    account_identity: &'a str,
    mode: AutomationSessionMode,
    expected_version: u64,
    max_account_capital_krw: QuoteAmount,
    max_account_order_notional_krw: QuoteAmount,
    max_account_daily_notional_krw: QuoteAmount,
    max_account_asset_exposure_krw: QuoteAmount,
    max_account_daily_loss_krw: QuoteAmount,
    account_held_funds_krw: QuoteAmount,
    operator_note: Option<&'a str>,
    now: UtcTimestamp,
}

#[derive(Clone, Copy)]
struct AllocateCapitalInput<'a> {
    request_id: &'a RequestId,
    allocation_id: &'a AutomationCapitalAllocationId,
    account_identity: &'a str,
    mode: AutomationSessionMode,
    policy_ref: &'a PolicyRevisionRef,
    session_id: Option<&'a AutomationSessionId>,
    approval_id: &'a AutomationApprovalId,
    allocated_amount_krw: QuoteAmount,
    strategy_held_funds_krw: QuoteAmount,
    risk_limits: &'a AutomationStrategyRiskLimits,
    valid_from_utc: UtcTimestamp,
    valid_until_utc: UtcTimestamp,
    note: Option<&'a str>,
    now: UtcTimestamp,
}

#[derive(Clone, Copy)]
struct UpdateAllocationInput<'a> {
    request_id: &'a RequestId,
    allocation_id: &'a AutomationCapitalAllocationId,
    expected_version: u64,
    allocated_amount_krw: QuoteAmount,
    strategy_held_funds_krw: QuoteAmount,
    risk_limits: &'a AutomationStrategyRiskLimits,
    valid_from_utc: UtcTimestamp,
    valid_until_utc: UtcTimestamp,
    note: Option<&'a str>,
    now: UtcTimestamp,
}

struct CapitalEventInsert<'a> {
    event_kind: AutomationCapitalEventKind,
    account_identity: &'a str,
    mode: AutomationSessionMode,
    allocation_id: Option<&'a AutomationCapitalAllocationId>,
    session_id: Option<&'a AutomationSessionId>,
    approval_id: Option<&'a AutomationApprovalId>,
    request_id: &'a RequestId,
    version: u64,
    delta_allocated_krw: Decimal,
    allocated_after_krw: Decimal,
    held_funds_after_krw: Decimal,
    valid_from_utc: Option<UtcTimestamp>,
    valid_until_utc: Option<UtcTimestamp>,
    detail_json: serde_json::Value,
    observed_at_utc: UtcTimestamp,
}

#[expect(
    clippy::too_many_arguments,
    reason = "checks all allocation bounds directly against the approval record and account cap in one helper"
)]
fn validate_allocation_against_approval_and_cap(
    account_identity: &str,
    mode: AutomationSessionMode,
    policy_ref: &PolicyRevisionRef,
    allocated_amount_krw: QuoteAmount,
    risk_limits: &AutomationStrategyRiskLimits,
    valid_from_utc: UtcTimestamp,
    valid_until_utc: UtcTimestamp,
    approval: &backcraft_contracts::AutomationAdoptionApproval,
    account_cap: &AutomationAccountCapitalCapView,
) -> Result<(), LabError> {
    if approval.account_identity != account_identity
        || approval.mode != mode
        || approval.policy_ref != *policy_ref
    {
        return Err(LabError::Conflict(format!(
            "CAPITAL_APPROVAL_SCOPE_MISMATCH: approval {} scope does not match requested account/mode/policy_ref",
            approval.approval_id
        )));
    }
    if allocated_amount_krw.get() > approval.approved_capital_krw.get() {
        return Err(LabError::Conflict(format!(
            "CAPITAL_EXCEEDS_APPROVED_CAPITAL: allocated_amount_krw ({}) exceeds approval {} approved_capital_krw ({})",
            allocated_amount_krw.get(),
            approval.approval_id,
            approval.approved_capital_krw.get()
        )));
    }
    if valid_from_utc < approval.valid_from_utc || valid_until_utc > approval.valid_until_utc {
        return Err(LabError::Conflict(format!(
            "CAPITAL_WINDOW_EXCEEDS_APPROVAL: allocation window [{}, {}) must lie within approval {} validity [{}, {})",
            valid_from_utc.to_rfc3339(),
            valid_until_utc.to_rfc3339(),
            approval.approval_id,
            approval.valid_from_utc.to_rfc3339(),
            approval.valid_until_utc.to_rfc3339()
        )));
    }
    if risk_limits.max_order_notional_krw > account_cap.max_account_order_notional_krw {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LIMIT_EXCEEDS_ACCOUNT_CAP: max_order_notional_krw ({}) exceeds account cap ({})",
            risk_limits.max_order_notional_krw.get(),
            account_cap.max_account_order_notional_krw.get()
        )));
    }
    if risk_limits.max_asset_exposure_krw > account_cap.max_account_asset_exposure_krw {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LIMIT_EXCEEDS_ACCOUNT_CAP: max_asset_exposure_krw ({}) exceeds account cap ({})",
            risk_limits.max_asset_exposure_krw.get(),
            account_cap.max_account_asset_exposure_krw.get()
        )));
    }
    if risk_limits.max_loss_krw > account_cap.max_account_daily_loss_krw {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LIMIT_EXCEEDS_ACCOUNT_CAP: max_loss_krw ({}) exceeds account cap ({})",
            risk_limits.max_loss_krw.get(),
            account_cap.max_account_daily_loss_krw.get()
        )));
    }
    if risk_limits.max_order_notional_krw > approval.approved_risk.max_order_notional_krw
        || risk_limits.max_asset_exposure_krw > approval.approved_risk.max_asset_exposure_krw
        || risk_limits.max_loss_krw > approval.approved_risk.max_daily_loss_krw
    {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LIMIT_EXCEEDS_APPROVAL: strategy risk limits exceed approval {} approved_risk ceilings",
            approval.approval_id
        )));
    }
    if let Some(approved_stop_bps) = approval.hard_stop_loss_bps {
        match risk_limits.hard_stop_loss_bps {
            Some(bps) if bps <= approved_stop_bps => {}
            _ => {
                return Err(LabError::Conflict(format!(
                    "STRATEGY_STOP_LOSS_WEAKER_THAN_APPROVAL: strategy hard_stop_loss_bps must be set and <= approved {approved_stop_bps}"
                )));
            }
        }
    }
    Ok(())
}

fn validate_session_for_new_allocation_binding(
    connection: &Connection,
    session_id: &AutomationSessionId,
    account_identity: &str,
    mode: AutomationSessionMode,
    policy_ref: &PolicyRevisionRef,
    approval_id: &AutomationApprovalId,
) -> Result<(), LabError> {
    let row = connection
        .query_row(
            "SELECT account_identity, mode, state, policy_ref_json FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| {
            LabError::InvalidConfig(format!("SESSION_NOT_FOUND: unknown session {session_id}"))
        })?;
    if row.2 == "STOPPED" {
        return Err(LabError::Conflict(format!(
            "SESSION_STOPPED: cannot bind capital allocation to stopped session {session_id}"
        )));
    }
    let session_mode = parse_mode(&row.1)?;
    let session_policy_ref: PolicyRevisionRef = serde_json::from_str(&row.3).map_err(json_error)?;
    if row.0 != account_identity || session_mode != mode || session_policy_ref != *policy_ref {
        return Err(LabError::Conflict(format!(
            "SESSION_ALLOCATION_SCOPE_MISMATCH: session {session_id} account/mode/policy_ref differs from allocation"
        )));
    }
    if let Some(bound_approval) =
        adoption_approval::load_session_approval_id_in_tx(connection, session_id)?
        && bound_approval != *approval_id
    {
        return Err(LabError::Conflict(format!(
            "SESSION_APPROVAL_MISMATCH: session {session_id} is bound to approval {bound_approval}, not {approval_id}"
        )));
    }
    let has_active_alloc: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_strategy_capital_allocations \
             WHERE session_id=?1 AND state='ACTIVE')",
            [session_id.as_str()],
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    if has_active_alloc {
        return Err(LabError::Conflict(format!(
            "SESSION_ALREADY_HAS_ACTIVE_ALLOCATION: session {session_id} already has an active capital allocation"
        )));
    }
    let has_prior_activity: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_orders WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM automation_fills WHERE session_id=?1)",
            [session_id.as_str()],
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    if has_prior_activity {
        return Err(LabError::Conflict(format!(
            "LEGACY_SESSION_HAS_UNATTRIBUTED_HISTORY: session {session_id} already has unattributed orders or fills; historical capital attribution is not inferred"
        )));
    }
    Ok(())
}

fn sum_active_allocations(
    allocations: &[AutomationStrategyCapitalAllocationView],
    excluding: Option<&AutomationCapitalAllocationId>,
) -> Result<Decimal, LabError> {
    let mut total = Decimal::ZERO;
    for alloc in allocations {
        if excluding.is_some_and(|id| id == &alloc.allocation_id) {
            continue;
        }
        total = total
            .checked_add(alloc.allocated_amount_krw.get())
            .ok_or_else(|| {
                LabError::AccountingInvariant("active allocation sum overflow".into())
            })?;
    }
    Ok(total)
}

fn insert_capital_event_in_tx(
    connection: &Connection,
    insert: CapitalEventInsert<'_>,
) -> Result<AutomationCapitalLedgerEvent, LabError> {
    let detail_raw = serde_json::to_string(&insert.detail_json).map_err(json_error)?;
    connection
        .execute(
            "INSERT INTO automation_strategy_capital_events(\
                 event_kind, account_identity, mode, allocation_id, session_id, approval_id, \
                 request_id, version, delta_allocated_krw, allocated_after_krw, \
                 held_funds_after_krw, valid_from_utc, valid_until_utc, detail_json, observed_at_utc\
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                capital_event_kind_name(insert.event_kind),
                insert.account_identity,
                mode_name(insert.mode),
                insert.allocation_id.map(AutomationCapitalAllocationId::as_str),
                insert.session_id.map(AutomationSessionId::as_str),
                insert.approval_id.map(AutomationApprovalId::as_str),
                insert.request_id.as_str(),
                to_sql_u64(insert.version)?,
                insert.delta_allocated_krw.to_string(),
                insert.allocated_after_krw.to_string(),
                insert.held_funds_after_krw.to_string(),
                insert.valid_from_utc.map(UtcTimestamp::to_rfc3339),
                insert.valid_until_utc.map(UtcTimestamp::to_rfc3339),
                detail_raw,
                insert.observed_at_utc.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    let event_sequence = from_sql_u64(connection.last_insert_rowid())?;
    Ok(AutomationCapitalLedgerEvent {
        event_sequence,
        event_kind: insert.event_kind,
        account_identity: insert.account_identity.to_owned(),
        mode: insert.mode,
        allocation_id: insert.allocation_id.cloned(),
        session_id: insert.session_id.cloned(),
        approval_id: insert.approval_id.cloned(),
        request_id: insert.request_id.clone(),
        version: insert.version,
        delta_allocated_krw: SignedAmount::new(insert.delta_allocated_krw)?,
        allocated_after_krw: QuoteAmount::new(insert.allocated_after_krw)?,
        held_funds_after_krw: QuoteAmount::new(insert.held_funds_after_krw)?,
        valid_from_utc: insert.valid_from_utc,
        valid_until_utc: insert.valid_until_utc,
        detail_json: insert.detail_json,
        observed_at_utc: insert.observed_at_utc,
    })
}

fn decode_event_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<AutomationCapitalLedgerEvent, LabError>> {
    let event_sequence: i64 = row.get(0)?;
    let event_kind_raw: String = row.get(1)?;
    let account_identity: String = row.get(2)?;
    let mode_raw: String = row.get(3)?;
    let allocation_id: Option<String> = row.get(4)?;
    let session_id: Option<String> = row.get(5)?;
    let approval_id: Option<String> = row.get(6)?;
    let request_id: String = row.get(7)?;
    let version: i64 = row.get(8)?;
    let delta_allocated_krw: String = row.get(9)?;
    let allocated_after_krw: String = row.get(10)?;
    let held_funds_after_krw: String = row.get(11)?;
    let valid_from_utc: Option<String> = row.get(12)?;
    let valid_until_utc: Option<String> = row.get(13)?;
    let detail_raw: String = row.get(14)?;
    let observed_at_utc: String = row.get(15)?;

    Ok((|| {
        Ok(AutomationCapitalLedgerEvent {
            event_sequence: from_sql_u64(event_sequence)?,
            event_kind: parse_capital_event_kind(&event_kind_raw)?,
            account_identity,
            mode: parse_mode(&mode_raw)?,
            allocation_id: allocation_id
                .map(AutomationCapitalAllocationId::new)
                .transpose()?,
            session_id: session_id.map(AutomationSessionId::new).transpose()?,
            approval_id: approval_id.map(AutomationApprovalId::new).transpose()?,
            request_id: RequestId::new(request_id)?,
            version: from_sql_u64(version)?,
            delta_allocated_krw: SignedAmount::new(parse_decimal(&delta_allocated_krw)?)?,
            allocated_after_krw: QuoteAmount::new(parse_decimal(&allocated_after_krw)?)?,
            held_funds_after_krw: QuoteAmount::new(parse_decimal(&held_funds_after_krw)?)?,
            valid_from_utc: valid_from_utc
                .as_deref()
                .map(UtcTimestamp::parse_rfc3339)
                .transpose()?,
            valid_until_utc: valid_until_utc
                .as_deref()
                .map(UtcTimestamp::parse_rfc3339)
                .transpose()?,
            detail_json: serde_json::from_str(&detail_raw).map_err(json_error)?,
            observed_at_utc: UtcTimestamp::parse_rfc3339(&observed_at_utc)?,
        })
    })())
}

fn persist_applied_capital_request_in_tx(
    connection: &Connection,
    write: &AutomationCapitalWrite,
    payload_digest: &ContentHash,
    response: &AutomationCapitalWriteResponse,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let (account_identity, allocation_id, session_id, approval_id) = capital_write_metadata(write);
    let request_json = serde_json::to_string(write).map_err(json_error)?;
    let response_json = serde_json::to_string(response).map_err(json_error)?;
    connection
        .execute(
            "INSERT INTO automation_capital_requests(\
                 request_id, action, account_identity, allocation_id, session_id, approval_id, \
                 payload_digest, request_json, state, response_json, reason, created_at_utc\
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'APPLIED',?9,NULL,?10)",
            params![
                write.request_id().as_str(),
                capital_write_action_name(write.action()),
                account_identity,
                allocation_id,
                session_id,
                approval_id,
                payload_digest.as_str(),
                request_json,
                response_json,
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

fn persist_rejected_capital_request(
    connection: &mut Connection,
    write: &AutomationCapitalWrite,
    payload_digest: &ContentHash,
    reason: &str,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let (account_identity, allocation_id, session_id, approval_id) = capital_write_metadata(write);
    let request_json = serde_json::to_string(write).map_err(json_error)?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql_error)?;
    tx.execute(
        "INSERT OR IGNORE INTO automation_capital_requests(\
             request_id, action, account_identity, allocation_id, session_id, approval_id, \
             payload_digest, request_json, state, response_json, reason, created_at_utc\
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'REJECTED',NULL,?9,?10)",
        params![
            write.request_id().as_str(),
            capital_write_action_name(write.action()),
            account_identity,
            allocation_id,
            session_id,
            approval_id,
            payload_digest.as_str(),
            request_json,
            reason,
            now.to_rfc3339(),
        ],
    )
    .map_err(sql_error)?;
    tx.commit().map_err(sql_error)
}

fn capital_write_metadata(
    write: &AutomationCapitalWrite,
) -> (Option<&str>, Option<&str>, Option<&str>, Option<&str>) {
    match write {
        AutomationCapitalWrite::SetAccountCap {
            account_identity, ..
        } => (Some(account_identity.as_str()), None, None, None),
        AutomationCapitalWrite::AllocateCapital {
            account_identity,
            allocation_id,
            session_id,
            approval_id,
            ..
        } => (
            Some(account_identity.as_str()),
            Some(allocation_id.as_str()),
            session_id.as_ref().map(AutomationSessionId::as_str),
            Some(approval_id.as_str()),
        ),
        AutomationCapitalWrite::UpdateAllocation { allocation_id, .. }
        | AutomationCapitalWrite::RecallCapital { allocation_id, .. } => {
            (None, Some(allocation_id.as_str()), None, None)
        }
        AutomationCapitalWrite::BindAllocationSession {
            allocation_id,
            session_id,
            ..
        } => (
            None,
            Some(allocation_id.as_str()),
            Some(session_id.as_str()),
            None,
        ),
    }
}

const fn allocation_state_name(state: AutomationCapitalAllocationState) -> &'static str {
    match state {
        AutomationCapitalAllocationState::Active => "ACTIVE",
        AutomationCapitalAllocationState::Recalled => "RECALLED",
    }
}

fn parse_allocation_state(raw: &str) -> Result<AutomationCapitalAllocationState, LabError> {
    match raw {
        "ACTIVE" => Ok(AutomationCapitalAllocationState::Active),
        "RECALLED" => Ok(AutomationCapitalAllocationState::Recalled),
        other => Err(LabError::DataCorrupt(format!(
            "unknown capital allocation state {other}"
        ))),
    }
}

const fn capital_write_action_name(action: AutomationCapitalWriteAction) -> &'static str {
    match action {
        AutomationCapitalWriteAction::SetAccountCap => "SET_ACCOUNT_CAP",
        AutomationCapitalWriteAction::AllocateCapital => "ALLOCATE_CAPITAL",
        AutomationCapitalWriteAction::UpdateAllocation => "UPDATE_ALLOCATION",
        AutomationCapitalWriteAction::RecallCapital => "RECALL_CAPITAL",
        AutomationCapitalWriteAction::BindAllocationSession => "BIND_ALLOCATION_SESSION",
    }
}

const fn capital_event_kind_name(kind: AutomationCapitalEventKind) -> &'static str {
    match kind {
        AutomationCapitalEventKind::AccountCapSet => "ACCOUNT_CAP_SET",
        AutomationCapitalEventKind::CapitalAllocated => "CAPITAL_ALLOCATED",
        AutomationCapitalEventKind::CapitalUpdated => "CAPITAL_UPDATED",
        AutomationCapitalEventKind::CapitalRecalled => "CAPITAL_RECALLED",
        AutomationCapitalEventKind::AllocationSessionBound => "ALLOCATION_SESSION_BOUND",
    }
}

fn parse_capital_event_kind(raw: &str) -> Result<AutomationCapitalEventKind, LabError> {
    match raw {
        "ACCOUNT_CAP_SET" => Ok(AutomationCapitalEventKind::AccountCapSet),
        "CAPITAL_ALLOCATED" => Ok(AutomationCapitalEventKind::CapitalAllocated),
        "CAPITAL_UPDATED" => Ok(AutomationCapitalEventKind::CapitalUpdated),
        "CAPITAL_RECALLED" => Ok(AutomationCapitalEventKind::CapitalRecalled),
        "ALLOCATION_SESSION_BOUND" => Ok(AutomationCapitalEventKind::AllocationSessionBound),
        other => Err(LabError::DataCorrupt(format!(
            "unknown capital ledger event kind {other}"
        ))),
    }
}
