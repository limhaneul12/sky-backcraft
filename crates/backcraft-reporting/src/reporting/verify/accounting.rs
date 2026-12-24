//! Episode, execution-close mark and exact cash/position accounting reconstruction.

use super::Verifier;
use super::within_numeric_tolerance;
use crate::contracts::{AccountMark, FillRecord, ModelLedger, Side};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

impl Verifier<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "one independent chronological episode reconstruction keeps conservation checks with its state"
    )]
    pub(super) fn verify_episode_accounting(
        &mut self,
        model: &ModelLedger,
        episode: &crate::contracts::EpisodeRecord,
        fills: &BTreeMap<&str, &FillRecord>,
    ) {
        let mut qty = Decimal::ZERO;
        let mut basis = Decimal::ZERO;
        let mut fees = Decimal::ZERO;
        let mut sequential_realized = Decimal::ZERO;
        let mut sell_notional = Decimal::ZERO;
        let mut removed_basis_total = Decimal::ZERO;
        let mut previous_event_seq = None;
        let mut valid = true;
        for fill_id in &episode.fill_ids {
            let Some(fill) = fills.get(fill_id.as_str()).copied() else {
                valid = false;
                break;
            };
            if fill.episode_id != episode.episode_id
                || previous_event_seq.is_some_and(|sequence| sequence >= fill.context.event_seq)
            {
                valid = false;
                break;
            }
            previous_event_seq = Some(fill.context.event_seq);
            let Some(next_fees) = fees.checked_add(fill.fee.get()) else {
                valid = false;
                break;
            };
            fees = next_fees;
            match fill.side {
                Side::Buy => {
                    let Some(next_qty) = qty.checked_add(fill.qty.get()) else {
                        valid = false;
                        break;
                    };
                    let Some(next_basis) = basis.checked_add(fill.notional.get()) else {
                        valid = false;
                        break;
                    };
                    qty = next_qty;
                    basis = next_basis;
                }
                Side::Sell => {
                    if qty == Decimal::ZERO || fill.qty.get() > qty {
                        valid = false;
                        break;
                    }
                    let removed = if fill.qty.get() == qty {
                        basis
                    } else {
                        let Some(removed) = fill
                            .qty
                            .get()
                            .checked_div(qty)
                            .and_then(|fraction| basis.checked_mul(fraction))
                        else {
                            valid = false;
                            break;
                        };
                        removed
                    };
                    let Some(realized) = fill.notional.get().checked_sub(removed) else {
                        valid = false;
                        break;
                    };
                    let Some(next_realized) = sequential_realized.checked_add(realized) else {
                        valid = false;
                        break;
                    };
                    let Some(next_sell) = sell_notional.checked_add(fill.notional.get()) else {
                        valid = false;
                        break;
                    };
                    let Some(next_removed) = removed_basis_total.checked_add(removed) else {
                        valid = false;
                        break;
                    };
                    let Some(next_qty) = qty.checked_sub(fill.qty.get()) else {
                        valid = false;
                        break;
                    };
                    let Some(next_basis) = basis.checked_sub(removed) else {
                        valid = false;
                        break;
                    };
                    sequential_realized = next_realized;
                    sell_notional = next_sell;
                    removed_basis_total = next_removed;
                    qty = next_qty;
                    basis = if qty == Decimal::ZERO {
                        Decimal::ZERO
                    } else {
                        next_basis
                    };
                }
            }
        }
        let conserved_realized = sell_notional.checked_sub(removed_basis_total);
        if !valid
            || episode.residual_qty.get() != qty
            || episode.residual_basis.get() != basis
            || episode.fees.get() != fees
            || !within_numeric_tolerance(episode.realized_price_pnl.get(), sequential_realized)
            || conserved_realized.is_none_or(|conserved| {
                !within_numeric_tolerance(episode.realized_price_pnl.get(), conserved)
            })
        {
            self.finding(format!(
                "{} episode {} fill/basis/PnL conservation mismatch",
                model.model_id, episode.episode_id
            ));
        }
    }

    pub(super) fn verify_execution_close_marks(
        &mut self,
        model: &ModelLedger,
        observations: &BTreeMap<&str, &crate::contracts::CandleObservation>,
    ) {
        let range = self.bundle.plan.spec.range;
        let mut required: BTreeMap<
            (
                String,
                crate::contracts::UtcTimestamp,
                crate::contracts::UtcTimestamp,
            ),
            BTreeSet<&str>,
        > = BTreeMap::new();
        for observation in observations.values().copied().filter(|observation| {
            observation.candle.market == model.market.code()
                && observation.candle.interval == self.bundle.plan.spec.execution_resolution
                && observation.candle.open_time_utc >= range.start()
                && observation.candle.close_time_utc <= range.end()
        }) {
            required
                .entry((
                    observation.candle.market.clone(),
                    observation.candle.open_time_utc,
                    observation.candle.close_time_utc,
                ))
                .or_default()
                .insert(observation.id.as_str());
        }
        let covered_marks: BTreeSet<(crate::contracts::UtcTimestamp, &str)> = model
            .account_marks
            .iter()
            .filter(|mark| {
                matches!(
                    mark.kind,
                    crate::contracts::MarkKind::ExecutionClose
                        | crate::contracts::MarkKind::Terminal
                )
            })
            .map(|mark| {
                (
                    mark.context.accounting_event_time,
                    mark.source_bar_id.as_str(),
                )
            })
            .collect();
        for ((_, _, close_time), source_ids) in required {
            let covered = source_ids
                .iter()
                .any(|source_id| covered_marks.contains(&(close_time, *source_id)));
            if !covered {
                self.finding(format!(
                    "{} lacks execution-close mark at {}",
                    model.model_id, close_time
                ));
            }
        }
    }

    pub(super) fn verify_accounting(&mut self, model: &ModelLedger) {
        let initial_cash = self.bundle.plan.spec.initial_cash.get();
        let mut state = ExactState::new(initial_cash);
        let mut events = Vec::with_capacity(
            model
                .fills
                .len()
                .saturating_add(model.order_events.len())
                .saturating_add(model.account_marks.len()),
        );
        events.extend(
            model
                .order_events
                .iter()
                .map(|order| (order.context.event_seq, LedgerEvent::Order(order))),
        );
        events.extend(
            model
                .fills
                .iter()
                .map(|fill| (fill.context.event_seq, LedgerEvent::Fill(fill))),
        );
        events.extend(
            model
                .account_marks
                .iter()
                .map(|mark| (mark.context.event_seq, LedgerEvent::Mark(mark))),
        );
        events.sort_by_key(|(sequence, _)| *sequence);
        for (_, event) in events {
            match event {
                LedgerEvent::Order(order) => {
                    if let Err(error) = state.apply_order_event(order) {
                        self.finding(format!(
                            "{} order {} reservation failure: {error}",
                            model.model_id, order.order_id
                        ));
                    }
                }
                LedgerEvent::Fill(fill) => {
                    if let Err(error) = state.apply(fill) {
                        self.finding(format!(
                            "{} fill {} accounting failure: {error}",
                            model.model_id, fill.fill_id
                        ));
                    }
                }
                LedgerEvent::Mark(mark) => self.verify_mark(model, mark, &mut state),
            }
        }
        let after_fill_seqs: BTreeSet<u64> = model
            .account_marks
            .iter()
            .filter(|mark| mark.kind == crate::contracts::MarkKind::AfterFill)
            .map(|mark| mark.context.event_seq)
            .collect();
        for fill in &model.fills {
            if !after_fill_seqs.contains(&fill.accounting_mark_seq) {
                self.finding(format!(
                    "{} fill {} lacks its committed after-fill mark",
                    model.model_id, fill.fill_id
                ));
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one mark boundary compares every exact account identity component"
    )]
    fn verify_mark(&mut self, model: &ModelLedger, mark: &AccountMark, state: &mut ExactState) {
        let Some(position) = state.qty.checked_mul(mark.mark_price.get()) else {
            self.finding(format!(
                "{} mark {} position overflow",
                model.model_id, mark.context.event_seq
            ));
            return;
        };
        let Some(unrealized) = position.checked_sub(state.basis) else {
            self.finding(format!(
                "{} mark {} unrealized PnL overflow",
                model.model_id, mark.context.event_seq
            ));
            return;
        };
        let Some(equity) = state.cash.checked_add(position) else {
            self.finding(format!(
                "{} mark {} equity overflow",
                model.model_id, mark.context.event_seq
            ));
            return;
        };
        state.peak = state.peak.max(equity);
        let drawdown = if state.peak == Decimal::ZERO {
            Decimal::ZERO
        } else {
            let Some(value) = state
                .peak
                .checked_sub(equity)
                .and_then(|value| value.checked_div(state.peak))
            else {
                self.finding(format!(
                    "{} mark {} drawdown overflow",
                    model.model_id, mark.context.event_seq
                ));
                return;
            };
            value
        };
        let Some(identity) = self
            .bundle
            .plan
            .spec
            .initial_cash
            .get()
            .checked_add(state.gross_realized)
            .and_then(|value| value.checked_add(unrealized))
            .and_then(|value| value.checked_sub(state.fees))
        else {
            self.finding(format!(
                "{} mark {} accounting identity overflow",
                model.model_id, mark.context.event_seq
            ));
            return;
        };
        let cash_partition = mark
            .state
            .cash_free
            .get()
            .checked_add(mark.state.cash_reserved.get());
        let expected_reserved = state.reserved_cash();
        let expected_free = expected_reserved.and_then(|reserved| state.cash.checked_sub(reserved));
        let checks = [
            (mark.state.cash_total.get() == state.cash, "cash_total"),
            (
                cash_partition == Some(mark.state.cash_total.get()),
                "cash free/reserved partition",
            ),
            (
                expected_reserved == Some(mark.state.cash_reserved.get()),
                "cash reservation lifecycle",
            ),
            (
                expected_free == Some(mark.state.cash_free.get()),
                "free cash after reservations",
            ),
            (mark.state.qty.get() == state.qty, "quantity"),
            (mark.state.price_basis.get() == state.basis, "price basis"),
            (
                mark.state.gross_realized.get() == state.gross_realized,
                "gross realized",
            ),
            (
                mark.state.cumulative_fees.get() == state.fees,
                "cumulative fees",
            ),
            (mark.position_value.get() == position, "position value"),
            (
                mark.gross_unrealized.get() == unrealized,
                "gross unrealized",
            ),
            (mark.equity.get() == equity, "equity"),
            (
                within_numeric_tolerance(mark.equity.get(), identity),
                "equity identity / fee debit exactly once",
            ),
            (mark.peak_equity.get() == state.peak, "peak equity"),
            (mark.drawdown.get() == drawdown, "sampled drawdown"),
        ];
        for (passed, label) in checks {
            if !passed {
                self.finding(format!(
                    "{} mark {} mismatched {label}",
                    model.model_id, mark.context.event_seq
                ));
            }
        }
    }
}

fn checked_sum(values: impl IntoIterator<Item = Decimal>) -> Option<Decimal> {
    values
        .into_iter()
        .try_fold(Decimal::ZERO, Decimal::checked_add)
}

enum LedgerEvent<'a> {
    Order(&'a crate::contracts::OrderRecord),
    Fill(&'a FillRecord),
    Mark(&'a AccountMark),
}

struct ExactState {
    cash: Decimal,
    qty: Decimal,
    basis: Decimal,
    gross_realized: Decimal,
    fees: Decimal,
    peak: Decimal,
    reservations: BTreeMap<String, Decimal>,
}

impl ExactState {
    fn new(initial_cash: Decimal) -> Self {
        Self {
            cash: initial_cash,
            qty: Decimal::ZERO,
            basis: Decimal::ZERO,
            gross_realized: Decimal::ZERO,
            fees: Decimal::ZERO,
            peak: initial_cash,
            reservations: BTreeMap::new(),
        }
    }

    fn apply_order_event(
        &mut self,
        order: &crate::contracts::OrderRecord,
    ) -> Result<(), &'static str> {
        use crate::contracts::OrderStatus::{
            Cancelled, Created, Expired, Filled, PartiallyFilled, Rejected,
        };
        match order.status {
            Created => {
                if self
                    .reservations
                    .insert(
                        order.order_id.as_str().to_owned(),
                        order.reserved_cash.get(),
                    )
                    .is_some()
                {
                    return Err("duplicate CREATED reservation");
                }
            }
            PartiallyFilled => {
                if !self.reservations.contains_key(order.order_id.as_str()) {
                    return Err("partial fill without reservation");
                }
            }
            Filled | Cancelled | Rejected | Expired => {
                if self.reservations.remove(order.order_id.as_str()).is_none() {
                    return Err("terminal order without reservation");
                }
            }
        }
        Ok(())
    }

    fn reserved_cash(&self) -> Option<Decimal> {
        checked_sum(self.reservations.values().copied())
    }

    fn apply(&mut self, fill: &FillRecord) -> Result<(), &'static str> {
        match fill.side {
            Side::Buy => {
                let debit = fill
                    .notional
                    .get()
                    .checked_add(fill.fee.get())
                    .ok_or("buy debit overflow")?;
                self.consume_buy_reservation(fill.order_id.as_str(), debit)?;
                self.cash = self.cash.checked_sub(debit).ok_or("buy cash overflow")?;
                self.qty = self
                    .qty
                    .checked_add(fill.qty.get())
                    .ok_or("buy quantity overflow")?;
                self.basis = self
                    .basis
                    .checked_add(fill.notional.get())
                    .ok_or("buy basis overflow")?;
            }
            Side::Sell => {
                if fill.qty.get() > self.qty || self.qty == Decimal::ZERO {
                    return Err("sell exceeds position");
                }
                let removed_basis = fill
                    .qty
                    .get()
                    .checked_div(self.qty)
                    .and_then(|fraction| self.basis.checked_mul(fraction))
                    .ok_or("basis removal overflow")?;
                let credit = fill
                    .notional
                    .get()
                    .checked_sub(fill.fee.get())
                    .ok_or("sell credit overflow")?;
                self.cash = self.cash.checked_add(credit).ok_or("sell cash overflow")?;
                self.qty = self
                    .qty
                    .checked_sub(fill.qty.get())
                    .ok_or("sell quantity overflow")?;
                self.basis = self
                    .basis
                    .checked_sub(removed_basis)
                    .ok_or("sell basis overflow")?;
                self.gross_realized = self
                    .gross_realized
                    .checked_add(
                        fill.notional
                            .get()
                            .checked_sub(removed_basis)
                            .ok_or("realized PnL overflow")?,
                    )
                    .ok_or("realized PnL overflow")?;
                if self.qty == Decimal::ZERO {
                    self.basis = Decimal::ZERO;
                }
            }
        }
        self.fees = self
            .fees
            .checked_add(fill.fee.get())
            .ok_or("fee overflow")?;
        if self.cash < Decimal::ZERO || self.qty < Decimal::ZERO || self.basis < Decimal::ZERO {
            return Err("negative cash, quantity, or basis");
        }
        Ok(())
    }

    fn consume_buy_reservation(
        &mut self,
        order_id: &str,
        debit: Decimal,
    ) -> Result<(), &'static str> {
        if let Some(reserved) = self.reservations.get_mut(order_id) {
            if debit > *reserved {
                return Err("partial buy debit exceeds remaining reservation");
            }
            *reserved = reserved
                .checked_sub(debit)
                .ok_or("partial reservation consumption overflow")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod reservation_tests {
    use super::ExactState;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    #[test]
    fn partial_buy_consumes_exact_debit_before_cancellation_releases_remainder() {
        let mut state = ExactState::new(Decimal::from(10_000_000_u64));
        state.reservations.insert(
            "actual-g1-order".into(),
            Decimal::from_str("9999999.008233740000").expect("reservation"),
        );
        state
            .consume_buy_reservation(
                "actual-g1-order",
                Decimal::from_str("9999998.434857195").expect("fill debit"),
            )
            .expect("consume partial reservation");
        assert_eq!(
            state.reservations["actual-g1-order"],
            Decimal::from_str("0.573376545").expect("remainder")
        );
        assert_eq!(
            state
                .reservations
                .remove("actual-g1-order")
                .expect("cancelled remainder"),
            Decimal::from_str("0.573376545").expect("remainder")
        );
        assert!(state.reservations.is_empty());
    }
}
