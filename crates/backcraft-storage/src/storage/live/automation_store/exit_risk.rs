//! The one definition of a risk-reducing order, and the risk limits it is
//! exempt from. A limit that exists to cap losses or exposure must never
//! leave an open position unable to close.
//!
//! An order is risk-reducing only when it is a SELL of the session's own
//! market whose volume is positive and does not exceed the base asset the
//! latest fresh account snapshot shows as free, minus what other unsent
//! (`RESERVED`) sells of the same account already claim. It can therefore only
//! move the account toward flat: never short, never oversold. Missing facts
//! classify an order as not reducing, and the ordinary limits apply.
//!
//! Exempt for such an order: the daily/effective loss blocks whose reasons all
//! describe the loss value or its reference ([`loss_block_waived_for_reducing_order`]),
//! the daily notional cap, the per-asset exposure cap, the per-order notional
//! cap, the open-order count (`max_open_orders`), and the per-interval order
//! limit (`max_orders_per_interval`). Every other gate still applies, and usage
//! accounting is unchanged.
//!
//! The one exception to a held session is not here: under
//! `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION` (fenced or paused under it),
//! and while PAUSED with no recovery reason, a hard-stop sell of the
//! session's own coins is still admitted (`protective_exit`), waiving these
//! loss-value reasons, the stale current mark included, and the flow
//! divergence. Order-readback-fenced and restart-fenced sessions have no stop.

use super::sql_error;
use backcraft_contracts::{
    AutomationOrderIdentifier, AutomationOrderKind, AutomationOrderRequest, AutomationSide,
    LabError, MarketId,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::{Connection, params};
use rust_decimal::Decimal;

/// Loss-reference reasons that describe only the loss value or its reference.
/// Any other reason (account-flow divergence, stale snapshot or feed, a reason
/// added later) keeps blocking every order.
const LOSS_VALUE_REASONS: [&str; 9] = [
    "DAILY_LOSS_LIMIT_REACHED",
    "DAILY_LOSS_UNKNOWN",
    "DAILY_START_BASELINE_MISSING",
    "DAILY_START_BASELINE_BLOCKED",
    "LIVE_ACTIVATION_LOSS_LIMIT_REACHED",
    "LIVE_ACTIVATION_REFERENCE_MISSING",
    "LIVE_ACTIVATION_REFERENCE_MARKS_PENDING",
    "LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH",
    "LIVE_ACTIVATION_CURRENT_MARK_UNSUPPORTED",
];

/// Whether a loss-reference block may be waived for a risk-reducing order:
/// only when it is non-empty and every reason is a loss-value reason.
pub(super) fn loss_block_waived_for_reducing_order(block_reasons: &[String]) -> bool {
    !block_reasons.is_empty()
        && block_reasons.iter().all(|reason| {
            LOSS_VALUE_REASONS.contains(&reason.as_str()) || reason.starts_with("BASELINE:")
        })
}

/// Classify one order against the account's latest balance snapshot.
///
/// The order's own reservation, once durable, is not counted against it: at
/// admission it has none yet, at the send claim it is excluded by identifier.
///
/// # Errors
/// Rejects corrupt persisted reservations and SQLite failures.
pub(super) fn is_risk_reducing_order(
    connection: &Connection,
    account_identity: &str,
    session_market: &MarketId,
    request: &AutomationOrderRequest,
    balances: &[UpbitAccountBalance],
) -> Result<bool, LabError> {
    let volume = match (request.side, &request.order) {
        (
            AutomationSide::Ask,
            AutomationOrderKind::MarketSell { volume } | AutomationOrderKind::Limit { volume, .. },
        ) => volume.get(),
        _ => return Ok(false),
    };
    if &request.market != session_market || volume <= Decimal::ZERO {
        return Ok(false);
    }
    let base = session_market.base.code();
    let Some(free) = balances
        .iter()
        .find(|row| row.currency == base)
        .map(|row| row.balance)
    else {
        return Ok(false);
    };
    let claimed_by_other_sells = reserved_sell_volume(
        connection,
        account_identity,
        base,
        &request.client_identifier,
    )?;
    Ok(free
        .checked_sub(claimed_by_other_sells)
        .is_some_and(|unclaimed| volume <= unclaimed))
}

fn reserved_sell_volume(
    connection: &Connection,
    account_identity: &str,
    base_currency: &str,
    excluding: &AutomationOrderIdentifier,
) -> Result<Decimal, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT r.asset_reserved_volume FROM automation_risk_reservations r \
             JOIN automation_orders o USING(client_identifier) \
             WHERE r.account_identity=?1 AND r.state='ACTIVE' AND o.state='RESERVED' \
               AND o.side='ASK' AND r.asset_reserved=?2 AND o.client_identifier!=?3",
        )
        .map_err(sql_error)?;
    let volumes = statement
        .query_map(
            params![account_identity, base_currency, excluding.as_str()],
            |row| row.get::<_, String>(0),
        )
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    volumes.iter().try_fold(Decimal::ZERO, |total, volume| {
        let volume = Decimal::from_str_exact(volume).map_err(|error| {
            LabError::DataCorrupt(format!("invalid reserved sell volume: {error}"))
        })?;
        total
            .checked_add(volume)
            .ok_or_else(|| LabError::AccountingInvariant("reserved sell volume overflow".into()))
    })
}
