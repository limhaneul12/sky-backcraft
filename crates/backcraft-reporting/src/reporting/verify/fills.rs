//! Fill causality and passive-fill admission checks.

use super::is_protection_signal;
use super::{ModelVerifyIndexes, Verifier};
use crate::contracts::{FillRecord, ModelLedger, Side};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

impl Verifier<'_> {
    #[allow(
        clippy::too_many_lines,
        reason = "one independent boundary cross-checks all exported fill causal references"
    )]
    pub(super) fn verify_fill_causality(
        &mut self,
        model: &ModelLedger,
        fill: &FillRecord,
        indexes: &ModelVerifyIndexes<'_>,
        observations: &BTreeMap<&str, &crate::contracts::CandleObservation>,
    ) {
        let Some(order) = indexes.orders.get(fill.order_id.as_str()).copied() else {
            return;
        };
        let Some(signal) = indexes
            .signals
            .get(order.parent_signal_id.as_str())
            .copied()
        else {
            return;
        };
        let Some(source) = observations.get(fill.source_bar_id.as_str()).copied() else {
            return;
        };
        let Some(liquidity_source) = observations
            .get(fill.liquidity_source_bar_id.as_str())
            .copied()
        else {
            self.finding(format!(
                "{} fill {} has missing liquidity source observation",
                model.model_id, fill.fill_id
            ));
            return;
        };
        let decision_bar = signal
            .source_bar_ids
            .last()
            .and_then(|id| observations.get(id.as_str()))
            .copied();
        let is_protection_exit = is_protection_signal(signal);
        let modeled_time = match (&fill.timing, order.order_type) {
            (
                crate::contracts::FillTiming::Exact { at },
                crate::contracts::SimulatedOrderType::Market,
            ) if !is_protection_exit
                && ((!fill.artificial_terminal_exit && *at == source.candle.open_time_utc)
                    || (fill.artificial_terminal_exit && *at == source.candle.close_time_utc)) =>
            {
                Some(*at)
            }
            (
                crate::contracts::FillTiming::Interval {
                    start,
                    end,
                    accounting_at,
                },
                crate::contracts::SimulatedOrderType::Market,
            ) if is_protection_exit
                && !fill.artificial_terminal_exit
                && *start == source.candle.open_time_utc
                && *end == source.candle.close_time_utc
                && *accounting_at == *end =>
            {
                Some(*accounting_at)
            }
            (
                crate::contracts::FillTiming::Interval {
                    start,
                    end,
                    accounting_at,
                },
                crate::contracts::SimulatedOrderType::PassiveBuyLimit
                | crate::contracts::SimulatedOrderType::PassiveSellLimit,
            ) if !is_protection_exit
                && *start == source.candle.open_time_utc
                && *end == source.candle.close_time_utc
                && *accounting_at == *end =>
            {
                Some(*accounting_at)
            }
            _ => None,
        };
        let Some(fill_time) = modeled_time else {
            self.finding(format!(
                "{} fill {} timing does not match its execution source interval",
                model.model_id, fill.fill_id
            ));
            return;
        };
        let normal_time_valid = !fill.artificial_terminal_exit
            && if is_protection_exit {
                self.bundle.plan.spec.protection.is_some()
                    && fill.side == Side::Sell
                    && fill_time == order.created_at
                    && fill_time == order.effective_at
                    && fill_time == order.expires_at
                    && source.candle.open_time_utc >= self.bundle.plan.spec.range.start()
                    && fill_time <= self.bundle.plan.spec.range.end()
            } else {
                match order.order_type {
                    crate::contracts::SimulatedOrderType::Market => {
                        fill_time >= order.effective_at
                            && fill_time < order.expires_at
                            && fill_time < self.bundle.plan.spec.range.end()
                    }
                    crate::contracts::SimulatedOrderType::PassiveBuyLimit
                    | crate::contracts::SimulatedOrderType::PassiveSellLimit => {
                        source.candle.open_time_utc >= order.effective_at
                            && fill_time == order.expires_at
                            && source.candle.open_time_utc < self.bundle.plan.spec.range.end()
                            && fill_time <= self.bundle.plan.spec.range.end()
                    }
                }
            };
        let terminal_time_valid = fill.artificial_terminal_exit
            && self.bundle.plan.spec.terminal_policy
                == crate::contracts::TerminalPolicy::LiquidateScenario
            && fill_time >= order.effective_at
            && fill_time <= order.expires_at
            && fill_time == self.bundle.plan.spec.range.end();
        let source_valid = source.candle.market == model.market.code()
            && source.candle.interval == self.bundle.plan.spec.execution_resolution
            && source.candle.completed
            && (fill.artificial_terminal_exit
                || is_protection_exit
                || !signal.source_bar_ids.contains(&fill.source_bar_id))
            && fill.bar_open_proxy == source.candle.open
            && fill.context.accounting_event_time == fill_time;
        let decision_valid = decision_bar.is_some_and(|observation| {
            fill.decision_reference == observation.candle.close
                && observation.candle.close_time_utc == signal.decision_available_at
        });
        let liquidity_valid = liquidity_source.candle.market == model.market.code()
            && liquidity_source.candle.interval == self.bundle.plan.spec.execution_resolution
            && liquidity_source.candle.completed
            && liquidity_source.candle.close_time_utc == fill.liquidity_source_close_time
            && (fill.artificial_terminal_exit
                || fill.liquidity_source_close_time <= source.candle.open_time_utc);
        let order_valid = fill.side == order.side
            && order.episode_id.as_ref() == Some(&fill.episode_id)
            && fill.qty <= order.requested_qty;
        let order_events = indexes
            .order_events_by_order
            .get(fill.order_id.as_str())
            .map_or(&[][..], Vec::as_slice);
        let transition_time_valid = order_events.iter().any(|event| {
            event.context.accounting_event_time == fill_time
                && event.cumulative_filled_qty >= fill.qty
                && matches!(
                    event.status,
                    crate::contracts::OrderStatus::PartiallyFilled
                        | crate::contracts::OrderStatus::Filled
                )
        });
        if !source_valid
            || !decision_valid
            || !liquidity_valid
            || !order_valid
            || !transition_time_valid
            || !(normal_time_valid || terminal_time_valid)
        {
            self.finding(format!(
                "{} fill {} causal source/order/reference mismatch",
                model.model_id, fill.fill_id
            ));
        }
        if is_protection_exit {
            let fee_valid = self
                .bundle
                .plan
                .spec
                .fee_policy_at(order.created_at)
                .is_ok_and(|fees| fill.fee_bps == fees.sell);
            if !fee_valid || fill.price > source.candle.high {
                self.finding(format!(
                    "{} protection fill {} fee or price bound mismatch",
                    model.model_id, fill.fill_id
                ));
            }
        }
        if matches!(
            order.order_type,
            crate::contracts::SimulatedOrderType::PassiveBuyLimit
                | crate::contracts::SimulatedOrderType::PassiveSellLimit
        ) {
            self.verify_passive_fill(model, fill, order, source, liquidity_source, indexes);
        }
        if indexes
            .signal_time_sequences
            .range((fill_time, 0, "")..(fill_time, fill.context.event_seq, ""))
            .any(|(_, candidate_seq, candidate_id)| {
                // A protection exit decided at this instant before this fill's
                // own decision cannot see this fill; its own fill is held to
                // this rule separately.
                let earlier_protection_exit = *candidate_seq < signal.context.event_seq
                    && indexes
                        .signals
                        .get(candidate_id)
                        .is_some_and(|candidate| is_protection_signal(candidate));
                *candidate_id != signal.signal_id.as_str() && !earlier_protection_exit
            })
        {
            self.finding(format!(
                "{} fill {} does not precede a same-time later decision",
                model.model_id, fill.fill_id
            ));
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "passive proof keeps eligibility, sizing and event order in one auditable boundary"
    )]
    fn verify_passive_fill(
        &mut self,
        model: &ModelLedger,
        fill: &FillRecord,
        order: &crate::contracts::OrderRecord,
        source: &crate::contracts::CandleObservation,
        liquidity_source: &crate::contracts::CandleObservation,
        indexes: &ModelVerifyIndexes<'_>,
    ) {
        let (
            is_buy,
            offset_bps,
            penetration_ticks,
            fill_fraction,
            ttl_execution_bars,
            participation_cap,
        ) = match (&self.bundle.plan.spec.execution, order.order_type) {
            (
                crate::contracts::ExecutionPolicy::PassiveBuy {
                    offset_bps,
                    penetration_ticks,
                    fill_fraction,
                    ttl_execution_bars,
                    participation_cap,
                },
                crate::contracts::SimulatedOrderType::PassiveBuyLimit,
            ) => (
                true,
                *offset_bps,
                *penetration_ticks,
                *fill_fraction,
                *ttl_execution_bars,
                *participation_cap,
            ),
            (
                crate::contracts::ExecutionPolicy::PassiveLimit {
                    buy_offset_bps,
                    penetration_ticks,
                    fill_fraction,
                    ttl_execution_bars,
                    participation_cap,
                    ..
                },
                crate::contracts::SimulatedOrderType::PassiveBuyLimit,
            ) => (
                true,
                *buy_offset_bps,
                *penetration_ticks,
                *fill_fraction,
                *ttl_execution_bars,
                *participation_cap,
            ),
            (
                crate::contracts::ExecutionPolicy::PassiveLimit {
                    sell_offset_bps,
                    penetration_ticks,
                    fill_fraction,
                    ttl_execution_bars,
                    participation_cap,
                    ..
                },
                crate::contracts::SimulatedOrderType::PassiveSellLimit,
            ) => (
                false,
                *sell_offset_bps,
                *penetration_ticks,
                *fill_fraction,
                *ttl_execution_bars,
                *participation_cap,
            ),
            _ => {
                self.finding(format!(
                    "{} passive fill {} was produced under an incompatible execution policy",
                    model.model_id, fill.fill_id
                ));
                return;
            }
        };
        let Some(limit) = order.requested_price else {
            self.finding(format!(
                "{} passive fill {} has no requested limit",
                model.model_id, fill.fill_id
            ));
            return;
        };
        let Ok(rules) = self.bundle.plan.spec.rules_at(order.created_at) else {
            self.finding(format!(
                "{} passive fill {} order time has no covering rule segment",
                model.model_id, fill.fill_id
            ));
            return;
        };
        let tick = rules
            .ticks
            .iter()
            .rev()
            .find(|band| limit.get() >= band.lower_bound.get())
            .map(|band| band.tick.get());
        let expected_limit = offset_bps
            .get()
            .checked_div(Decimal::from(10_000_u32))
            .and_then(|offset| {
                if is_buy {
                    Decimal::ONE.checked_sub(offset)
                } else {
                    Decimal::ONE.checked_add(offset)
                }
            })
            .and_then(|multiplier| fill.decision_reference.get().checked_mul(multiplier))
            .and_then(|unrounded| {
                rules
                    .ticks
                    .iter()
                    .rev()
                    .find(|band| unrounded >= band.lower_bound.get())
                    .and_then(|band| {
                        if is_buy {
                            floor_decimal_step(unrounded, band.tick.get())
                        } else {
                            ceil_decimal_step(unrounded, band.tick.get())
                        }
                    })
            });
        let penetration = tick
            .and_then(|tick| tick.checked_mul(Decimal::from(penetration_ticks)))
            .and_then(|amount| {
                if is_buy {
                    limit.get().checked_sub(amount)
                } else {
                    limit.get().checked_add(amount)
                }
            });
        let price_path_valid = penetration.is_some_and(|threshold| {
            expected_limit == Some(limit.get())
                && fill.price == limit
                && if is_buy {
                    source.candle.open > limit && source.candle.low.get() < threshold
                } else {
                    source.candle.open < limit && source.candle.high.get() > threshold
                }
        });
        let first_eligible = order.effective_at >= source.candle.open_time_utc
            || !indexes
                .min_completed_exec_close_by_open
                .range(order.effective_at..source.candle.open_time_utc)
                .any(|(_, &min_close)| min_close <= order.expires_at);
        let step = rules.quantity_step.get();
        let Ok(fees) = self.bundle.plan.spec.fee_policy_at(order.created_at) else {
            self.finding(format!(
                "{} passive fill {} order time has no resolvable fee schedule",
                model.model_id, fill.fill_id
            ));
            return;
        };
        let fee_rate = fees.maker.get().checked_div(Decimal::from(10_000_u32));
        let fraction_cap = order
            .requested_qty
            .get()
            .checked_mul(fill_fraction.decimal());
        let volume_cap = liquidity_source
            .candle
            .volume
            .get()
            .checked_mul(participation_cap.get());
        let expected_qty = if is_buy {
            let reservation_cap = fee_rate
                .and_then(|rate| Decimal::ONE.checked_add(rate))
                .and_then(|multiplier| limit.get().checked_mul(multiplier))
                .and_then(|per_unit| order.reserved_cash.get().checked_div(per_unit));
            fraction_cap.zip(volume_cap).zip(reservation_cap).and_then(
                |((fraction, volume), reservation)| {
                    floor_decimal_step(fraction.min(volume).min(reservation), step)
                },
            )
        } else {
            fraction_cap
                .zip(volume_cap)
                .and_then(|(fraction, volume)| floor_decimal_step(fraction.min(volume), step))
        };
        let size_valid = expected_qty == Some(fill.qty.get())
            && fill.qty.get() > Decimal::ZERO
            && indexes
                .fill_count_by_order
                .get(fill.order_id.as_str())
                .copied()
                == Some(1);
        let after_fill = indexes
            .first_after_fill_by_seq
            .get(&fill.accounting_mark_seq)
            .copied();
        let order_events = indexes
            .order_events_by_order
            .get(fill.order_id.as_str())
            .map_or(&[][..], Vec::as_slice);
        let cancellation = order_events
            .iter()
            .copied()
            .find(|event| event.status == crate::contracts::OrderStatus::Cancelled);
        let expected_close_seq = cancellation
            .map(|cancelled| cancelled.context.event_seq.saturating_add(1))
            .or_else(|| after_fill.map(|mark| mark.context.event_seq.saturating_add(1)));
        let execution_close = expected_close_seq.and_then(|expected| {
            indexes
                .first_exec_close_mark
                .get(&(
                    expected,
                    fill.source_bar_id.as_str(),
                    fill.context.accounting_event_time,
                ))
                .copied()
        });
        let remainder = order
            .requested_qty
            .get()
            .checked_sub(fill.qty.get())
            .unwrap_or(Decimal::ZERO);
        let partial_order_valid = if remainder > Decimal::ZERO {
            order_events.iter().any(|event| {
                event.status == crate::contracts::OrderStatus::PartiallyFilled
                    && event.cumulative_filled_qty == fill.qty
                    && event.context.event_seq < fill.context.event_seq
                    && event.context.accounting_event_time == fill.context.accounting_event_time
            }) && after_fill.is_some_and(|mark| {
                mark.context.event_seq == fill.context.event_seq.saturating_add(1)
            }) && cancellation.is_some_and(|cancelled| {
                cancelled.context.event_seq == fill.accounting_mark_seq.saturating_add(1)
                    && cancelled.context.accounting_event_time == fill.context.accounting_event_time
            }) && execution_close.is_some()
        } else {
            cancellation.is_none()
                && after_fill.is_some_and(|mark| {
                    mark.context.event_seq == fill.context.event_seq.saturating_add(1)
                })
                && execution_close.is_some()
        };
        let decision_order_valid = execution_close.is_none_or(|close_mark| {
            indexes
                .min_signal_seq_by_time
                .get(&fill.context.accounting_event_time)
                .is_none_or(|&min_seq| min_seq > close_mark.context.event_seq)
        });
        let expected_side = if is_buy { Side::Buy } else { Side::Sell };
        if ttl_execution_bars != 1
            || fill.side != expected_side
            || fill.fee_bps != fees.maker
            || !price_path_valid
            || !first_eligible
            || !size_valid
            || !partial_order_valid
            || !decision_order_valid
        {
            self.finding(format!(
                "{} passive fill {} eligibility/size/lifecycle mismatch",
                model.model_id, fill.fill_id
            ));
        }
    }
}

fn floor_decimal_step(value: Decimal, step: Decimal) -> Option<Decimal> {
    if step <= Decimal::ZERO {
        return None;
    }
    value.checked_div(step)?.floor().checked_mul(step)
}

fn ceil_decimal_step(value: Decimal, step: Decimal) -> Option<Decimal> {
    if step <= Decimal::ZERO {
        return None;
    }
    value.checked_div(step)?.ceil().checked_mul(step)
}
