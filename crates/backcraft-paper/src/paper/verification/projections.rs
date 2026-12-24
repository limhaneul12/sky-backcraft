//! Projection checks: replayed orders, cash, inventory and marks compared with
//! the persisted market snapshot and checkpoint.

use std::collections::BTreeSet;

use backcraft_contracts::{OrderRecord, OrderStatus, PaperSessionState, PaperSessionView};

use super::{Findings, MarketFacts, PaperMarketCheckpoint, Replay, compare, same_order_identity};

pub(super) fn verify_market_projections(
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    facts: &MarketFacts<'_>,
    replay: &Replay,
    findings: &mut Findings,
) {
    if replay.has_incomplete_order_transition() {
        findings.fail("ORDER_TRANSITION_WITHOUT_FILL");
    }
    for (mark_sequence, fill) in &facts.fill_by_mark_sequence {
        if !replay.after_fill_marks.contains_key(mark_sequence) {
            findings.fail("AFTER_FILL_MARK_MISSING");
        }
        if fill.accounting_mark_seq <= fill.context.event_seq {
            findings.fail("FILL_MARK_SEQUENCE");
        }
    }
    verify_order_projections(
        replay,
        &facts.order_projections,
        checkpoint.pending.as_ref(),
        session.state,
        findings,
    );
    if replay.fills != snapshot.fill_count || replay.fills != checkpoint.fill_count {
        findings.fail("FILL_COUNT");
    }
    if facts.signal_count != snapshot.signal_count || facts.signal_count != checkpoint.signal_count
    {
        findings.fail("SIGNAL_COUNT");
    }
    if facts.processed_event_count != snapshot.event_count
        || facts.processed_event_count != checkpoint.market_event_count
    {
        findings.fail("MARKET_EVENT_COUNT");
    }
    if facts.candle_sequence.last_processed_close != checkpoint.last_finalized_candle_at
        || facts.candle_sequence.last_processed_close != snapshot.last_finalized_candle_at
        || facts.candle_sequence.last_processed_digest != checkpoint.last_finalized_candle_digest
    {
        findings.fail("LAST_FINALIZED_CANDLE");
    }
    if facts.last_source_event_at != checkpoint.last_source_event_at
        || facts.last_source_event_at != snapshot.last_source_event_at
    {
        findings.fail("LAST_SOURCE_EVENT");
    }
    verify_checkpoint_and_snapshot(checkpoint, snapshot, replay, findings);
}

fn verify_order_projections(
    replay: &Replay,
    projections: &[&OrderRecord],
    pending: Option<&backcraft_engine::engine::PendingExecution>,
    session_state: PaperSessionState,
    findings: &mut Findings,
) {
    let mut projected = BTreeSet::new();
    for projection in projections {
        if !projected.insert(projection.order_id.clone()) {
            findings.fail("DUPLICATE_ORDER_PROJECTION");
        }
        let Some(state) = replay.orders.get(&projection.order_id) else {
            findings.fail("ORDER_PROJECTION_WITHOUT_EVENTS");
            continue;
        };
        if !same_order_identity(projection, &state.latest)
            || projection.episode_id != state.latest.episode_id
            || projection.reason != state.latest.reason
            || projection.status != state.latest.status
            || projection.cumulative_filled_qty.get() != state.latest.cumulative_filled_qty.get()
            || projection.context.event_seq != state.latest.context.event_seq
        {
            findings.fail("ORDER_PROJECTION_MISMATCH");
        }
    }
    for (order_id, state) in &replay.orders {
        if state.open {
            let matches_pending = pending.is_some_and(|item| {
                item.order.order_id == *order_id
                    && item.order.status == OrderStatus::Created
                    && item.order.cumulative_filled_qty.get() == state.filled
            });
            if !matches_pending && session_state != PaperSessionState::RecoveryRequired {
                findings.fail("OPEN_ORDER_WITHOUT_CHECKPOINT_PENDING");
            }
        } else if !projected.contains(order_id) && state.latest.status != OrderStatus::Rejected {
            findings.fail("TERMINAL_ORDER_PROJECTION_MISSING");
        }
    }
    if let Some(pending) = pending {
        let Some(state) = replay.orders.get(&pending.order.order_id) else {
            findings.fail("CHECKPOINT_PENDING_ORDER_MISSING");
            return;
        };
        if pending.order.status != OrderStatus::Created
            || !state.open
            || pending.order.cumulative_filled_qty.get() != state.filled
            || !same_order_identity(&state.created, &pending.order)
        {
            findings.fail("CHECKPOINT_PENDING_ORDER_MISMATCH");
        }
    }
}

fn verify_checkpoint_and_snapshot(
    checkpoint: &PaperMarketCheckpoint,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    replay: &Replay,
    findings: &mut Findings,
) {
    verify_snapshot_account_projection(snapshot, replay, findings);
    verify_checkpoint_account_projection(checkpoint, replay, findings);
    verify_snapshot_mark_projection(snapshot, replay, findings);
    verify_checkpoint_latest_mark(checkpoint, replay, findings);
    if checkpoint.signal_count != replay.signals || checkpoint.fill_count != replay.fills {
        findings.fail("CHECKPOINT_FACT_COUNTS");
    }
}

fn verify_snapshot_account_projection(
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    replay: &Replay,
    findings: &mut Findings,
) {
    compare(
        snapshot.cash_total.get(),
        replay.cash,
        "SNAPSHOT_CASH_TOTAL",
        findings,
    );
    compare(
        snapshot.cash_reserved.get(),
        replay.reserved,
        "SNAPSHOT_CASH_RESERVED",
        findings,
    );
    if let Some(free) = replay.cash.checked_sub(replay.reserved) {
        compare(
            snapshot.cash_free.get(),
            free,
            "SNAPSHOT_CASH_FREE",
            findings,
        );
    } else {
        findings.fail("SNAPSHOT_FREE_CASH_OVERFLOW");
    }
    compare(
        snapshot.quantity.get(),
        replay.quantity,
        "SNAPSHOT_QUANTITY",
        findings,
    );
    compare(
        snapshot.realized_pnl.get(),
        replay.realized,
        "SNAPSHOT_REALIZED",
        findings,
    );
    compare(
        snapshot.total_fees.get(),
        replay.fees,
        "SNAPSHOT_FEES",
        findings,
    );
}

fn verify_checkpoint_account_projection(
    checkpoint: &PaperMarketCheckpoint,
    replay: &Replay,
    findings: &mut Findings,
) {
    let Ok(account) = checkpoint.engine_state.account.state() else {
        findings.fail("CHECKPOINT_ACCOUNT_STATE");
        return;
    };
    compare(
        account.cash_total.get(),
        replay.cash,
        "CHECKPOINT_CASH_TOTAL",
        findings,
    );
    compare(
        account.cash_reserved.get(),
        replay.reserved,
        "CHECKPOINT_CASH_RESERVED",
        findings,
    );
    compare(
        account.qty.get(),
        replay.quantity,
        "CHECKPOINT_QUANTITY",
        findings,
    );
    compare(
        account.price_basis.get(),
        replay.basis,
        "CHECKPOINT_BASIS",
        findings,
    );
    compare(
        account.gross_realized.get(),
        replay.realized,
        "CHECKPOINT_REALIZED",
        findings,
    );
    compare(
        account.cumulative_fees.get(),
        replay.fees,
        "CHECKPOINT_FEES",
        findings,
    );
    if let Some(free) = replay.cash.checked_sub(replay.reserved) {
        compare(
            account.cash_free.get(),
            free,
            "CHECKPOINT_CASH_FREE",
            findings,
        );
    } else {
        findings.fail("CHECKPOINT_FREE_CASH_OVERFLOW");
    }
}

fn verify_snapshot_mark_projection(
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    replay: &Replay,
    findings: &mut Findings,
) {
    match (
        replay.last_mark.as_ref(),
        snapshot.mark_price,
        snapshot.equity,
        snapshot.unrealized_pnl,
    ) {
        (Some(mark), Some(price), Some(equity), Some(unrealized)) => {
            compare(
                price.get(),
                mark.mark_price.get(),
                "SNAPSHOT_MARK_PRICE",
                findings,
            );
            compare(equity.get(), mark.equity.get(), "SNAPSHOT_EQUITY", findings);
            compare(
                unrealized.get(),
                mark.gross_unrealized.get(),
                "SNAPSHOT_UNREALIZED",
                findings,
            );
            if snapshot.last_account_mark_at != Some(mark.context.accounting_event_time) {
                findings.fail("SNAPSHOT_LAST_MARK_TIME");
            }
            if mark.peak_equity.get().checked_sub(mark.equity.get())
                != snapshot
                    .drawdown_amount
                    .map(backcraft_contracts::QuoteAmount::get)
            {
                findings.fail("SNAPSHOT_DRAWDOWN_AMOUNT");
            }
            if snapshot.drawdown_fraction != Some(mark.drawdown) {
                findings.fail("SNAPSHOT_DRAWDOWN_FRACTION");
            }
        }
        (None, None, None, None) => {
            if snapshot.last_account_mark_at.is_some()
                || snapshot.drawdown_amount.is_some()
                || snapshot.drawdown_fraction.is_some()
            {
                findings.fail("SNAPSHOT_MARK_ABSENCE");
            }
        }
        _ => findings.fail("SNAPSHOT_MARK_FIELDS"),
    }
}

fn verify_checkpoint_latest_mark(
    checkpoint: &PaperMarketCheckpoint,
    replay: &Replay,
    findings: &mut Findings,
) {
    match (&checkpoint.latest_mark, replay.last_mark.as_ref()) {
        (Some(stored), Some(replayed)) => {
            if stored.context.event_seq != replayed.context.event_seq
                || stored.kind != replayed.kind
                || stored.source_bar_id != replayed.source_bar_id
            {
                findings.fail("CHECKPOINT_LATEST_MARK_IDENTITY");
            }
            compare(
                stored.equity.get(),
                replayed.equity.get(),
                "CHECKPOINT_LATEST_MARK_EQUITY",
                findings,
            );
            compare(
                stored.mark_price.get(),
                replayed.mark_price.get(),
                "CHECKPOINT_LATEST_MARK_PRICE",
                findings,
            );
        }
        (None, None) => {}
        _ => findings.fail("CHECKPOINT_LATEST_MARK"),
    }
}
