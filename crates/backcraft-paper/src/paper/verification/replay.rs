//! Account replay: folds ordered signal, order, fill and mark facts into the
//! [`Replay`] state machine and checks each fill and mark against its references.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;

use backcraft_contracts::{
    AccountMark, CandleInterval, CandleObservation, FillRecord, FillTiming, MarkKind, MarketId,
    ObservationId, OrderId, OrderRecord, OrderStatus, Side, SignalId, SignalRecord,
    SimulatedOrderType, UtcTimestamp,
};

use super::{
    Fact, Findings, MarketFacts, OrderReplay, PaperMarketCheckpoint, PendingOrderFill, Replay,
    ValidatedObservations, compare, created_order_parent_is_causal, passive_fill_matches_limit,
    same_order_identity, verify_observation,
};

pub(super) fn replay_market_facts(
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    observations: &ValidatedObservations<'_>,
    facts: &mut MarketFacts<'_>,
    findings: &mut Findings,
) -> Replay {
    facts.facts.sort_by_key(Fact::sort_key);
    let mut fact_sequences = BTreeSet::new();
    for fact in &facts.facts {
        if !fact_sequences.insert(fact.context_ref().event_seq) {
            findings.fail("DUPLICATE_MARKET_FACT_SEQUENCE");
        }
    }
    let sequence_count = u64::try_from(fact_sequences.len()).unwrap_or(u64::MAX);
    if sequence_count != checkpoint.engine_state.seq
        || fact_sequences
            .iter()
            .enumerate()
            .any(|(index, sequence)| u64::try_from(index).ok() != Some(*sequence))
    {
        findings.fail("MARKET_FACT_SEQUENCE");
    }
    if checkpoint.initial_mark.is_none() && checkpoint.engine_state.seq > 0 {
        findings.fail("INITIAL_MARK_MISSING");
    }

    let mut replay = Replay::new(snapshot.initial_cash.get());
    replay.last_source_event_at = facts.last_source_event_at;
    for fact in facts.facts.iter().copied() {
        let result = match fact {
            Fact::Signal(signal) => {
                replay.register_signal(signal);
                Ok(())
            }
            Fact::Order(order) => {
                if order.status == OrderStatus::Created
                    && !created_order_parent_is_causal(order, &facts.signal_by_id)
                {
                    findings.fail("ORDER_PARENT_SIGNAL_MISSING_OR_NONCAUSAL");
                }
                replay.apply_order_event(order)
            }
            Fact::Fill(fill) => replay.apply_fill(
                fill,
                &facts.signal_by_id,
                checkpoint,
                observations,
                findings,
            ),
            Fact::Mark(mark) => replay.apply_mark(
                mark,
                checkpoint,
                observations,
                &facts.fill_by_mark_sequence,
                findings,
            ),
        };
        if let Err(code) = result {
            findings.fail(code);
            break;
        }
    }
    replay
}

fn verified_fill_timing(
    fill: &FillRecord,
    order: &OrderRecord,
    source: &CandleObservation,
    is_protection_exit: bool,
    is_live_orderbook_close_fill: bool,
) -> Option<UtcTimestamp> {
    match (&fill.timing, order.order_type) {
        (FillTiming::Exact { at }, SimulatedOrderType::Market)
            if !is_protection_exit
                && ((!fill.artificial_terminal_exit && *at == source.candle.open_time_utc)
                    || (fill.artificial_terminal_exit && *at == source.candle.close_time_utc)
                    || (is_live_orderbook_close_fill && *at == source.candle.close_time_utc)) =>
        {
            Some(*at)
        }
        (
            FillTiming::Interval {
                start,
                end,
                accounting_at,
            },
            SimulatedOrderType::Market,
        ) if is_protection_exit
            && !fill.artificial_terminal_exit
            && *start == source.candle.open_time_utc
            && *end == source.candle.close_time_utc
            && *accounting_at == *end =>
        {
            Some(*accounting_at)
        }
        (
            FillTiming::Interval {
                start,
                end,
                accounting_at,
            },
            SimulatedOrderType::PassiveBuyLimit | SimulatedOrderType::PassiveSellLimit,
        ) if !is_protection_exit
            && *start == source.candle.open_time_utc
            && *end == source.candle.close_time_utc
            && *accounting_at == *end =>
        {
            Some(*accounting_at)
        }
        _ => None,
    }
}

fn verify_fill_references(
    fill: &FillRecord,
    order: &OrderRecord,
    signals: &BTreeMap<SignalId, &SignalRecord>,
    observations: &ValidatedObservations<'_>,
    checkpoint: &PaperMarketCheckpoint,
    findings: &mut Findings,
) {
    let Some(signal) = signals.get(&order.parent_signal_id).copied() else {
        findings.fail("FILL_PARENT_SIGNAL_MISSING");
        return;
    };
    let Some(source) = observation_for(
        &fill.source_bar_id,
        &fill.context.market,
        Some(checkpoint.plan.spec.execution_resolution),
        None,
        observations,
        findings,
        "FILL_SOURCE_NOT_CAPTURED",
    ) else {
        return;
    };
    let Some(liquidity) = observation_for(
        &fill.liquidity_source_bar_id,
        &fill.context.market,
        Some(checkpoint.plan.spec.execution_resolution),
        None,
        observations,
        findings,
        "FILL_LIQUIDITY_NOT_CAPTURED",
    ) else {
        return;
    };
    let decision = signal
        .source_bar_ids
        .last()
        .and_then(|id| observations.get(id).map(|validated| validated.observation));
    if decision.is_none() {
        findings.unavailable("FILL_DECISION_SOURCE_NOT_CAPTURED");
    }
    let fill_time = fill.context.accounting_event_time;
    let is_protection_exit = signal.is_protection_exit();
    let is_live_orderbook_close_fill = !is_protection_exit
        && checkpoint.orderbook_execution.is_some()
        && !fill.artificial_terminal_exit
        && order.order_type == SimulatedOrderType::Market
        && fill_time == source.candle.close_time_utc;
    let timing_valid = verified_fill_timing(
        fill,
        order,
        source,
        is_protection_exit,
        is_live_orderbook_close_fill,
    );
    let time_valid = timing_valid == Some(fill_time)
        && fill_time >= order.effective_at
        && if fill.artificial_terminal_exit {
            fill_time <= order.expires_at && fill_time == checkpoint.plan.spec.range.end()
        } else if is_protection_exit {
            checkpoint.plan.spec.protection.is_some()
                && fill.side == Side::Sell
                && fill_time == order.created_at
                && fill_time == order.effective_at
                && fill_time == order.expires_at
                && source.candle.open_time_utc >= checkpoint.plan.spec.range.start()
                && fill_time <= checkpoint.plan.spec.range.end()
        } else {
            match order.order_type {
                SimulatedOrderType::Market => {
                    fill_time < order.expires_at && fill_time < checkpoint.plan.spec.range.end()
                }
                SimulatedOrderType::PassiveBuyLimit | SimulatedOrderType::PassiveSellLimit => {
                    fill_time == order.expires_at
                }
            }
        };
    let source_valid = source.candle.open_time_utc < source.candle.close_time_utc
        && fill.bar_open_proxy == source.candle.open
        && (fill.artificial_terminal_exit
            || is_live_orderbook_close_fill
            || (is_protection_exit && signal.source_bar_ids == [fill.source_bar_id.clone()])
            || (!is_protection_exit && !signal.source_bar_ids.contains(&fill.source_bar_id)));
    // A missing exact decision source is unsupported evidence, already reported as
    // NOT_AVAILABLE above. Do not promote that absence to a causal contradiction.
    let decision_valid = if is_protection_exit {
        fill.decision_reference == source.candle.close
            && source.candle.close_time_utc == signal.decision_available_at
    } else {
        decision.is_none_or(|bar| {
            fill.decision_reference == bar.candle.close
                && bar.candle.close_time_utc == signal.decision_available_at
        })
    };
    let liquidity_valid = fill.liquidity_source_close_time == liquidity.candle.close_time_utc
        && (fill.artificial_terminal_exit
            || (is_live_orderbook_close_fill
                && fill.liquidity_source_close_time == source.candle.close_time_utc)
            || fill.liquidity_source_close_time <= source.candle.open_time_utc);
    let terminal_valid = !fill.artificial_terminal_exit
        || (checkpoint.plan.spec.terminal_policy
            == backcraft_contracts::TerminalPolicy::LiquidateScenario
            && fill_time == checkpoint.plan.spec.range.end()
            && fill_time <= order.expires_at);
    if !time_valid || !source_valid || !decision_valid || !liquidity_valid || !terminal_valid {
        findings.fail("FILL_CAUSAL_REFERENCE");
    }
    if fill.accounting_mark_seq <= fill.context.event_seq {
        findings.fail("FILL_MARK_SEQUENCE");
    }
}

fn observation_for<'a>(
    id: &ObservationId,
    market: &MarketId,
    interval: Option<CandleInterval>,
    latest_close: Option<UtcTimestamp>,
    observations: &'a ValidatedObservations<'a>,
    findings: &mut Findings,
    missing_code: &'static str,
) -> Option<&'a CandleObservation> {
    let Some(validated) = observations.get(id) else {
        findings.unavailable(missing_code);
        return None;
    };
    verify_observation(validated, id, market, interval, latest_close, findings);
    Some(validated.observation)
}

fn verify_mark_reference(
    mark: &AccountMark,
    checkpoint: &PaperMarketCheckpoint,
    observations: &ValidatedObservations<'_>,
    fill_by_mark_sequence: &BTreeMap<u64, &FillRecord>,
    findings: &mut Findings,
) {
    let Some(source) = observation_for(
        &mark.source_bar_id,
        &mark.context.market,
        Some(checkpoint.plan.spec.execution_resolution),
        None,
        observations,
        findings,
        "MARK_SOURCE_NOT_CAPTURED",
    ) else {
        return;
    };
    let valid = match mark.kind {
        MarkKind::Initial => {
            mark.context.accounting_event_time == source.candle.open_time_utc
                && mark.mark_price == source.candle.open
        }
        MarkKind::AfterFill => fill_by_mark_sequence
            .get(&mark.context.event_seq)
            .is_some_and(|fill| {
                fill.accounting_mark_seq == mark.context.event_seq
                    && fill.source_bar_id == mark.source_bar_id
                    && fill.context.accounting_event_time == mark.context.accounting_event_time
                    && fill.price == mark.mark_price
            }),
        MarkKind::ExecutionClose | MarkKind::Terminal => {
            source.candle.close_time_utc == mark.context.accounting_event_time
                && mark.mark_price == source.candle.close
        }
    };
    if !valid {
        findings.fail("MARK_SOURCE_CAUSALITY");
    }
}

fn verify_fill_fee_terms(
    fill: &FillRecord,
    order: &OrderRecord,
    checkpoint: &PaperMarketCheckpoint,
) -> Result<(), &'static str> {
    if !passive_fill_matches_limit(
        order.order_type,
        order.side,
        order.requested_price,
        fill.side,
        fill.price,
    ) {
        return Err("PASSIVE_LIMIT_SIDE_OR_PRICE");
    }
    let fees = checkpoint
        .plan
        .spec
        .fee_policy_at(order.created_at)
        .map_err(|_| "FEE_POLICY_UNRESOLVABLE")?;
    let expected_bps = match order.order_type {
        SimulatedOrderType::PassiveBuyLimit | SimulatedOrderType::PassiveSellLimit => fees.maker,
        SimulatedOrderType::Market => match fill.side {
            Side::Buy => fees.buy,
            Side::Sell => fees.sell,
        },
    };
    if fill.fee_bps != expected_bps {
        return Err("FILL_FEE_RATE_MISMATCH");
    }
    Ok(())
}

fn within_numeric_tolerance(left: Decimal, right: Decimal) -> bool {
    left.checked_sub(right)
        .is_some_and(|residual| residual.abs() <= backcraft_contracts::NUMERIC_TOLERANCE)
}

impl Replay {
    fn new(initial_cash: Decimal) -> Self {
        Self {
            cash: initial_cash,
            reserved: Decimal::ZERO,
            quantity: Decimal::ZERO,
            basis: Decimal::ZERO,
            realized: Decimal::ZERO,
            fees: Decimal::ZERO,
            peak: initial_cash,
            reservations: BTreeMap::new(),
            orders: BTreeMap::new(),
            after_fill_marks: BTreeMap::new(),
            last_mark: None,
            last_source_event_at: None,
            signals: 0,
            fills: 0,
        }
    }

    fn apply_order_event(&mut self, event: &OrderRecord) -> Result<(), &'static str> {
        match event.status {
            OrderStatus::Created => {
                if self.orders.contains_key(&event.order_id)
                    || event.cumulative_filled_qty.get() != Decimal::ZERO
                    || event.requested_qty.get() < Decimal::ZERO
                    || event.reserved_cash.get() < Decimal::ZERO
                {
                    return Err("ORDER_CREATED_SHAPE");
                }
                if event.requested_qty.get().is_zero() && !event.reserved_cash.get().is_zero() {
                    return Err("ZERO_QUANTITY_RESERVATION");
                }
                if event.side == Side::Sell && !event.reserved_cash.get().is_zero() {
                    return Err("SELL_ORDER_RESERVES_CASH");
                }
                self.reservations
                    .insert(event.order_id.clone(), event.reserved_cash.get());
                self.refresh_reserved()?;
                if self
                    .cash
                    .checked_sub(self.reserved)
                    .ok_or("CASH_OVERFLOW")?
                    < Decimal::ZERO
                {
                    return Err("OVER_RESERVED_CASH");
                }
                self.orders.insert(
                    event.order_id.clone(),
                    OrderReplay {
                        created: event.clone(),
                        latest: event.clone(),
                        filled: Decimal::ZERO,
                        open: true,
                        awaiting_fill: None,
                    },
                );
            }
            OrderStatus::PartiallyFilled | OrderStatus::Filled => {
                let state = self
                    .orders
                    .get_mut(&event.order_id)
                    .ok_or("ORDER_TRANSITION_WITHOUT_CREATED")?;
                if !state.open || state.awaiting_fill.is_some() {
                    return Err("ORDER_TRANSITION_AFTER_CLOSE");
                }
                if !same_order_identity(&state.created, event)
                    || event.cumulative_filled_qty.get() <= state.filled
                    || event.cumulative_filled_qty.get() > state.created.requested_qty.get()
                {
                    return Err("ORDER_FILL_TRANSITION_SHAPE");
                }
                state.awaiting_fill = Some(PendingOrderFill {
                    cumulative: event.cumulative_filled_qty.get(),
                    status: event.status,
                    at: event.context.accounting_event_time,
                });
                state.latest = event.clone();
                if event.status == OrderStatus::Filled {
                    state.open = false;
                }
            }
            OrderStatus::Cancelled | OrderStatus::Rejected | OrderStatus::Expired => {
                {
                    let state = self
                        .orders
                        .get_mut(&event.order_id)
                        .ok_or("ORDER_TERMINAL_WITHOUT_CREATED")?;
                    if !state.open
                        || state.awaiting_fill.is_some()
                        || !same_order_identity(&state.created, event)
                        || event.cumulative_filled_qty.get() != state.filled
                    {
                        return Err("ORDER_TERMINAL_SHAPE");
                    }
                    if event.status == OrderStatus::Rejected && !state.filled.is_zero() {
                        return Err("REJECTED_ORDER_HAS_PRIOR_FILL");
                    }
                    state.open = false;
                    state.latest = event.clone();
                }
                self.release_order_reservation(&event.order_id)?;
            }
        }
        Ok(())
    }

    fn apply_fill(
        &mut self,
        fill: &FillRecord,
        signals: &BTreeMap<SignalId, &SignalRecord>,
        checkpoint: &PaperMarketCheckpoint,
        observations: &ValidatedObservations<'_>,
        findings: &mut Findings,
    ) -> Result<(), &'static str> {
        let (pending, created_order, latest_episode, order_filled) = {
            let order = self
                .orders
                .get_mut(&fill.order_id)
                .ok_or("FILL_WITHOUT_ORDER")?;
            (
                order
                    .awaiting_fill
                    .take()
                    .ok_or("FILL_WITHOUT_ORDER_TRANSITION")?,
                order.created.clone(),
                order.latest.episode_id.clone(),
                order.filled,
            )
        };
        let time = fill.context.accounting_event_time;
        let expected_fill_qty = pending
            .cumulative
            .checked_sub(order_filled)
            .ok_or("FILL_QUANTITY_OVERFLOW")?;
        if pending.at != time
            || fill.qty.get() != expected_fill_qty
            || (pending.status == OrderStatus::Filled
                && pending.cumulative != created_order.requested_qty.get())
            || (pending.status == OrderStatus::PartiallyFilled
                && pending.cumulative >= created_order.requested_qty.get())
        {
            return Err("FILL_ORDER_TRANSITION_MISMATCH");
        }
        if fill.side != created_order.side
            || fill.qty.get() <= Decimal::ZERO
            || fill.price.get() <= Decimal::ZERO
            || fill.fee.get() < Decimal::ZERO
            || fill.fee_bps.get() < Decimal::ZERO
            || fill.qty.get() > created_order.requested_qty.get()
        {
            return Err("FILL_SHAPE");
        }
        if latest_episode
            .as_ref()
            .is_some_and(|episode| episode != &fill.episode_id)
        {
            return Err("FILL_EPISODE");
        }
        if fill.fee_currency != "KRW"
            || fill.execution_origin != "SIMULATED_ONLY"
            || fill.fill_observed
        {
            return Err("FILL_SIMULATED_ONLY");
        }
        verify_fill_fee_terms(fill, &created_order, checkpoint)?;
        verify_fill_references(
            fill,
            &created_order,
            signals,
            observations,
            checkpoint,
            findings,
        );
        self.apply_exact_economic_fill(&created_order, fill)?;
        {
            let order = self
                .orders
                .get_mut(&fill.order_id)
                .ok_or("FILL_WITHOUT_ORDER")?;
            order.filled = pending.cumulative;
            if pending.status == OrderStatus::PartiallyFilled {
                order.open = true;
            }
        }
        if pending.status == OrderStatus::Filled {
            self.release_order_reservation(&fill.order_id)?;
        }
        self.fills = self.fills.saturating_add(1);
        Ok(())
    }

    fn apply_exact_economic_fill(
        &mut self,
        order: &OrderRecord,
        fill: &FillRecord,
    ) -> Result<(), &'static str> {
        let qty = fill.qty.get();
        let price = fill.price.get();
        let fee = fill.fee.get();
        if qty <= Decimal::ZERO || price <= Decimal::ZERO || fee < Decimal::ZERO {
            return Err("FILL_SHAPE");
        }
        let notional = price.checked_mul(qty).ok_or("FILL_NOTIONAL_OVERFLOW")?;
        if fill.notional.get() != notional {
            return Err("FILL_NOTIONAL_MISMATCH");
        }
        let fee_rate = fill
            .fee_bps
            .get()
            .checked_div(Decimal::from(10_000_u32))
            .ok_or("FEE_RATE_OVERFLOW")?;
        let expected_fee = notional.checked_mul(fee_rate).ok_or("FILL_FEE_OVERFLOW")?;
        if fee != expected_fee {
            return Err("FILL_FEE_MISMATCH");
        }

        match fill.side {
            Side::Buy => {
                let debit = notional.checked_add(fee).ok_or("BUY_DEBIT_OVERFLOW")?;
                if debit > order.reserved_cash.get() {
                    return Err("BUY_FILL_EXCEEDS_CREATED_RESERVATION");
                }
                if self.reservations.contains_key(&order.order_id) {
                    {
                        let reserved = self
                            .reservations
                            .get_mut(&order.order_id)
                            .ok_or("ORDER_RESERVATION_MISSING")?;
                        if debit > *reserved {
                            return Err("BUY_FILL_EXCEEDS_RESERVATION");
                        }
                        *reserved = reserved.checked_sub(debit).ok_or("RESERVATION_OVERFLOW")?;
                    }
                    self.refresh_reserved()?;
                }
                self.cash = self.cash.checked_sub(debit).ok_or("BUY_CASH_OVERFLOW")?;
                self.quantity = self
                    .quantity
                    .checked_add(qty)
                    .ok_or("BUY_QUANTITY_OVERFLOW")?;
                self.basis = self
                    .basis
                    .checked_add(notional)
                    .ok_or("BUY_BASIS_OVERFLOW")?;
            }
            Side::Sell => {
                if qty > self.quantity || self.quantity.is_zero() {
                    return Err("SELL_EXCEEDS_POSITION");
                }
                let removed_basis = if qty == self.quantity {
                    self.basis
                } else {
                    let sold_fraction = qty
                        .checked_div(self.quantity)
                        .ok_or("SELL_BASIS_OVERFLOW")?;
                    self.basis
                        .checked_mul(sold_fraction)
                        .ok_or("SELL_BASIS_OVERFLOW")?
                };
                let proceeds = notional.checked_sub(fee).ok_or("SELL_PROCEEDS_OVERFLOW")?;
                self.cash = self
                    .cash
                    .checked_add(proceeds)
                    .ok_or("SELL_CASH_OVERFLOW")?;
                self.quantity = self
                    .quantity
                    .checked_sub(qty)
                    .ok_or("SELL_QUANTITY_OVERFLOW")?;
                self.basis = self
                    .basis
                    .checked_sub(removed_basis)
                    .ok_or("SELL_BASIS_OVERFLOW")?;
                self.realized = self
                    .realized
                    .checked_add(
                        notional
                            .checked_sub(removed_basis)
                            .ok_or("REALIZED_OVERFLOW")?,
                    )
                    .ok_or("REALIZED_OVERFLOW")?;
                if self.quantity.is_zero() {
                    self.basis = Decimal::ZERO;
                }
            }
        }
        self.fees = self.fees.checked_add(fee).ok_or("FEE_TOTAL_OVERFLOW")?;
        if self.cash < Decimal::ZERO || self.quantity < Decimal::ZERO || self.basis < Decimal::ZERO
        {
            return Err("NEGATIVE_ACCOUNT_STATE");
        }
        Ok(())
    }

    fn apply_mark(
        &mut self,
        mark: &AccountMark,
        checkpoint: &PaperMarketCheckpoint,
        observations: &ValidatedObservations<'_>,
        fill_by_mark_sequence: &BTreeMap<u64, &FillRecord>,
        findings: &mut Findings,
    ) -> Result<(), &'static str> {
        verify_mark_reference(
            mark,
            checkpoint,
            observations,
            fill_by_mark_sequence,
            findings,
        );
        let position = self
            .quantity
            .checked_mul(mark.mark_price.get())
            .ok_or("MARK_POSITION_OVERFLOW")?;
        let unrealized = position
            .checked_sub(self.basis)
            .ok_or("MARK_UNREALIZED_OVERFLOW")?;
        let equity = self
            .cash
            .checked_add(position)
            .ok_or("MARK_EQUITY_OVERFLOW")?;
        self.peak = self.peak.max(equity);
        let drawdown = if self.peak.is_zero() {
            Decimal::ZERO
        } else {
            self.peak
                .checked_sub(equity)
                .and_then(|v| v.checked_div(self.peak))
                .ok_or("MARK_DRAWDOWN_OVERFLOW")?
        };
        let free = self
            .cash
            .checked_sub(self.reserved)
            .ok_or("MARK_FREE_CASH_OVERFLOW")?;
        compare(
            mark.state.cash_total.get(),
            self.cash,
            "MARK_CASH_TOTAL",
            findings,
        );
        compare(mark.state.cash_free.get(), free, "MARK_CASH_FREE", findings);
        compare(
            mark.state.cash_reserved.get(),
            self.reserved,
            "MARK_CASH_RESERVED",
            findings,
        );
        compare(
            mark.state.qty.get(),
            self.quantity,
            "MARK_QUANTITY",
            findings,
        );
        compare(
            mark.state.price_basis.get(),
            self.basis,
            "MARK_BASIS",
            findings,
        );
        compare(
            mark.state.gross_realized.get(),
            self.realized,
            "MARK_REALIZED",
            findings,
        );
        compare(
            mark.state.cumulative_fees.get(),
            self.fees,
            "MARK_FEES",
            findings,
        );
        compare(
            mark.position_value.get(),
            position,
            "MARK_POSITION",
            findings,
        );
        compare(
            mark.gross_unrealized.get(),
            unrealized,
            "MARK_UNREALIZED",
            findings,
        );
        compare(mark.equity.get(), equity, "MARK_EQUITY", findings);
        compare(mark.peak_equity.get(), self.peak, "MARK_PEAK", findings);
        compare(mark.drawdown.get(), drawdown, "MARK_DRAWDOWN", findings);
        let identity = checkpoint
            .initial_cash
            .get()
            .checked_add(self.realized)
            .and_then(|v| v.checked_add(unrealized))
            .and_then(|v| v.checked_sub(self.fees))
            .ok_or("MARK_IDENTITY_OVERFLOW")?;
        if !within_numeric_tolerance(mark.equity.get(), identity) {
            findings.fail("MARK_EQUITY_IDENTITY");
        }
        if mark.kind == MarkKind::AfterFill {
            self.after_fill_marks
                .insert(mark.context.event_seq, mark.clone());
        }
        self.last_mark = Some(mark.clone());
        Ok(())
    }

    fn register_signal(&mut self, _signal: &SignalRecord) {
        self.signals = self.signals.saturating_add(1);
    }

    fn release_order_reservation(&mut self, order_id: &OrderId) -> Result<(), &'static str> {
        if self.reservations.remove(order_id).is_none() {
            return Err("TERMINAL_ORDER_WITHOUT_RESERVATION");
        }
        self.refresh_reserved()
    }

    fn refresh_reserved(&mut self) -> Result<(), &'static str> {
        self.reserved = self
            .reservations
            .values()
            .try_fold(Decimal::ZERO, |sum, value| sum.checked_add(*value))
            .ok_or("RESERVATION_TOTAL_OVERFLOW")?;
        Ok(())
    }

    pub(super) fn has_incomplete_order_transition(&self) -> bool {
        self.orders
            .values()
            .any(|order| order.awaiting_fill.is_some())
    }
}

#[cfg(test)]
mod tests;
