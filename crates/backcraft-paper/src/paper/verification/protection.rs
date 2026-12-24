//! Independent verification of intrabar OCO position protection (hard stop-loss,
//! trailing stop, take-profit) and hard-stop re-entry cooldown over persisted
//! paper-session events.

use std::collections::BTreeMap;

use backcraft_engine::engine::{
    effective_costs,
    execution::market_price,
    protection::{ProtectionTriggerKind, evaluate_bar_oco_protection},
};
use rust_decimal::Decimal;

use backcraft_contracts::{
    CandleObservation, FillRecord, FillTiming, OrderId, OrderRecord, OrderStatus, PaperEventKind,
    PaperProviderRecoveryPhase, PaperSessionEvent, PriceKrw, Side, SignalId, SignalRecord, Weight,
};

use super::{Findings, PaperMarketCheckpoint, StoredEventRow, ValidatedObservations};

#[derive(Default)]
struct ProtectionState<'a> {
    qty: Decimal,
    basis: Decimal,
    running_peak: Option<PriceKrw>,
    prior_exec_bar: Option<&'a CandleObservation>,
    cooldown_remaining: u32,
}

impl ProtectionState<'_> {
    fn apply_non_protection_fill(&mut self, fill: &FillRecord) {
        let fill_qty = fill.qty.get();
        match fill.side {
            Side::Buy => {
                if let (Some(next_qty), Some(next_basis)) = (
                    self.qty.checked_add(fill_qty),
                    self.basis.checked_add(fill.notional.get()),
                ) {
                    self.qty = next_qty;
                    self.basis = next_basis;
                    self.running_peak = Some(
                        self.running_peak
                            .map_or(fill.price, |peak| peak.max(fill.price)),
                    );
                }
            }
            Side::Sell => {
                if fill_qty >= self.qty || self.qty.is_zero() {
                    self.qty = Decimal::ZERO;
                    self.basis = Decimal::ZERO;
                    self.running_peak = None;
                } else if let Some(next_qty) = self.qty.checked_sub(fill_qty)
                    && let Some(sold_fraction) = fill_qty.checked_div(self.qty)
                    && let Some(removed_basis) = self.basis.checked_mul(sold_fraction)
                    && let Some(next_basis) = self.basis.checked_sub(removed_basis)
                {
                    self.qty = next_qty;
                    self.basis = next_basis;
                }
            }
        }
    }

    fn verify_strategy_signals(
        &mut self,
        signals: &[&SignalRecord],
        at_time: backcraft_contracts::UtcTimestamp,
        findings: &mut Findings,
    ) {
        let mut matching: Vec<&SignalRecord> = signals
            .iter()
            .copied()
            .filter(|signal| !signal.is_protection_exit() && signal.signal_time == at_time)
            .collect();
        matching.sort_by_key(|signal| signal.context.event_seq);
        for signal in matching {
            if self.cooldown_remaining > 0 {
                self.cooldown_remaining -= 1;
                let held_weight = signal
                    .actual_weight_at_decision
                    .map_or(Decimal::ZERO, Weight::get);
                if signal.constrained_target_weight.get() > held_weight {
                    findings.fail("PROTECTION_COOLDOWN_VIOLATION");
                }
            }
        }
    }
}

pub(super) fn verify_market_protection<'a>(
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    event_rows: &'a [StoredEventRow],
    observations: &ValidatedObservations<'a>,
    findings: &mut Findings,
) {
    let Some(policy) = &checkpoint.plan.spec.protection else {
        for row in event_rows {
            let event = &row.event;
            if event.market.as_ref() != Some(&snapshot.market) {
                continue;
            }
            if event.signals.iter().any(SignalRecord::is_protection_exit) {
                findings.fail("UNCONFIGURED_PROTECTION_SIGNAL");
                break;
            }
        }
        return;
    };

    let mut session_running = true;
    let mut in_provider_recovery = false;
    let mut state = ProtectionState::default();
    let mut created_orders: BTreeMap<OrderId, &'a OrderRecord> = BTreeMap::new();
    let mut all_signals: BTreeMap<SignalId, &'a SignalRecord> = BTreeMap::new();

    for row in event_rows {
        let event = &row.event;
        // Track session-wide lifecycle and recovery spans BEFORE market filtering.
        match event.kind {
            PaperEventKind::Pause | PaperEventKind::RecoveryRequired | PaperEventKind::Stop => {
                session_running = false;
            }
            PaperEventKind::Resume => {
                session_running = true;
            }
            PaperEventKind::ProviderRecovery => {
                match event.provider_recovery.as_ref().map(|item| item.phase) {
                    Some(PaperProviderRecoveryPhase::Started) => in_provider_recovery = true,
                    Some(PaperProviderRecoveryPhase::Completed) => in_provider_recovery = false,
                    _ => {}
                }
            }
            PaperEventKind::CandleProcessed | PaperEventKind::DecisionDeferred => {}
        }

        if event.kind != PaperEventKind::CandleProcessed
            || event.market.as_ref() != Some(&snapshot.market)
        {
            continue;
        }
        let Some(candle_ref) = event.candle.as_ref() else {
            continue;
        };
        let Some(bar) = observations
            .get(&candle_ref.observation_id)
            .map(|validated| validated.observation)
        else {
            // Missing observation is already surfaced as NOT_AVAILABLE elsewhere.
            return;
        };

        for signal in &event.signals {
            all_signals.insert(signal.signal_id.clone(), signal);
        }
        for order in &event.order_events {
            if order.status == OrderStatus::Created {
                created_orders.insert(order.order_id.clone(), order);
            }
        }

        let is_catch_up =
            !session_running || in_provider_recovery || event.provider_recovery.is_some();
        verify_candle_protection_step(
            event,
            bar,
            is_catch_up,
            policy,
            checkpoint,
            &created_orders,
            &all_signals,
            &mut state,
            findings,
        );
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn verify_candle_protection_step<'a>(
    event: &'a PaperSessionEvent,
    bar: &'a CandleObservation,
    is_catch_up: bool,
    policy: &backcraft_contracts::PositionProtectionPolicy,
    checkpoint: &PaperMarketCheckpoint,
    created_orders: &BTreeMap<OrderId, &'a OrderRecord>,
    all_signals: &BTreeMap<SignalId, &'a SignalRecord>,
    state: &mut ProtectionState<'a>,
    findings: &mut Findings,
) {
    let is_protection_fill = |fill: &FillRecord| -> bool {
        created_orders
            .get(&fill.order_id)
            .and_then(|order| all_signals.get(&order.parent_signal_id))
            .is_some_and(|signal| signal.is_protection_exit())
    };

    let event_signals: Vec<&SignalRecord> = event.signals.iter().collect();

    // 1. Pre-bar phase (Path A fills & decisions at bar.open_time_utc).
    state.verify_strategy_signals(&event_signals, bar.candle.open_time_utc, findings);
    let mut pre_fills: Vec<&FillRecord> = event
        .fills
        .iter()
        .filter(|fill| {
            !is_protection_fill(fill)
                && fill.context.accounting_event_time == bar.candle.open_time_utc
        })
        .collect();
    pre_fills.sort_by_key(|fill| fill.context.event_seq);
    for fill in pre_fills {
        state.apply_non_protection_fill(fill);
    }

    // 2. Intrabar OCO protection phase across [bar.open_time_utc, bar.close_time_utc).
    let prot_signals: Vec<&SignalRecord> = event
        .signals
        .iter()
        .filter(|signal| signal.is_protection_exit())
        .collect();
    let prot_fills: Vec<&FillRecord> = event
        .fills
        .iter()
        .filter(|fill| is_protection_fill(fill))
        .collect();

    if is_catch_up {
        if !prot_signals.is_empty() || !prot_fills.is_empty() {
            findings.fail("PROTECTION_DURING_CATCHUP");
        }
        if state.qty > Decimal::ZERO {
            state.running_peak = Some(
                state
                    .running_peak
                    .map_or(bar.candle.high, |peak| peak.max(bar.candle.high)),
            );
        }
    } else if state.qty > Decimal::ZERO
        && bar.candle.open_time_utc >= checkpoint.plan.spec.range.start()
    {
        let Ok(avg_entry_dec) = state
            .basis
            .checked_div(state.qty)
            .ok_or("PROTECTION_ENTRY_BASIS")
        else {
            findings.fail("PROTECTION_ENTRY_BASIS");
            state.prior_exec_bar = Some(bar);
            return;
        };
        let Ok(avg_entry) = PriceKrw::new(avg_entry_dec) else {
            findings.fail("PROTECTION_ENTRY_BASIS");
            state.prior_exec_bar = Some(bar);
            return;
        };
        let prior_peak = state.running_peak.unwrap_or(avg_entry).max(avg_entry);
        let Ok(rules) = checkpoint.plan.spec.rules_at(bar.candle.close_time_utc) else {
            findings.fail("PROTECTION_RULES_UNRESOLVABLE");
            state.prior_exec_bar = Some(bar);
            return;
        };
        let Ok(outcome) = evaluate_bar_oco_protection(
            policy,
            avg_entry,
            prior_peak,
            bar.candle.open,
            bar.candle.high,
            bar.candle.low,
            bar.candle.close,
            rules,
        ) else {
            findings.fail("PROTECTION_EVALUATION_FAILED");
            state.prior_exec_bar = Some(bar);
            return;
        };

        if let Some(breach) = outcome.breach
            && rules.tradable_at(bar.candle.close_time_utc)
        {
            if prot_signals.len() != 1 || prot_fills.len() != 1 {
                findings.fail("PROTECTION_EXIT_MISSING");
            } else {
                let prot_signal = prot_signals[0];
                let prot_fill = prot_fills[0];
                if !prot_signal.reasons.contains(&breach.kind.reason_code()) {
                    findings.fail("PROTECTION_TRIGGER_MISMATCH");
                }
                if prot_fill.side != Side::Sell || prot_fill.qty.get() != state.qty {
                    findings.fail("PROTECTION_EXIT_QUANTITY_MISMATCH");
                }
                let created = created_orders.get(&prot_fill.order_id).copied();
                if created.and_then(|order| order.requested_price) != Some(breach.trigger_price) {
                    findings.fail("PROTECTION_TRIGGER_MISMATCH");
                }
                if let Some(prior_bar) = state.prior_exec_bar {
                    if let Some(est_notional) =
                        state.qty.checked_mul(breach.execution_reference.get())
                        && let Ok((costs, _)) = effective_costs(
                            &checkpoint.plan,
                            bar.candle.close_time_utc,
                            prior_bar,
                            est_notional,
                        )
                        && let Ok((expected_price, _)) =
                            market_price(breach.execution_reference, Side::Sell, &costs, rules)
                    {
                        if checkpoint.plan.spec.costs.dynamic.is_none() {
                            if prot_fill.price != expected_price {
                                findings.fail("PROTECTION_FILL_PRICE_MISMATCH");
                            }
                        } else if prot_fill.price > bar.candle.high {
                            findings.fail("PROTECTION_FILL_PRICE_MISMATCH");
                        }
                    } else {
                        findings.fail("PROTECTION_FILL_PRICE_MISMATCH");
                    }
                } else {
                    findings.fail("PROTECTION_LIQUIDITY_BAR_MISSING");
                }
            }
            state.qty = Decimal::ZERO;
            state.basis = Decimal::ZERO;
            state.running_peak = None;
            if breach.kind == ProtectionTriggerKind::HardStopLoss {
                state.cooldown_remaining = policy.reentry_cooldown_bars.unwrap_or(0);
            }
        } else {
            if !prot_signals.is_empty() || !prot_fills.is_empty() {
                findings.fail("SPURIOUS_PROTECTION_EXIT");
            }
            state.running_peak = Some(outcome.updated_peak);
        }
    } else if !prot_signals.is_empty() || !prot_fills.is_empty() {
        findings.fail("SPURIOUS_PROTECTION_EXIT");
    }

    // 3. Post-bar phase (Path B live-orderbook decisions & fills at bar.close_time_utc).
    state.verify_strategy_signals(&event_signals, bar.candle.close_time_utc, findings);
    let mut post_fills: Vec<&FillRecord> = event
        .fills
        .iter()
        .filter(|fill| {
            !is_protection_fill(fill)
                && matches!(fill.timing, FillTiming::Exact { at } if at == bar.candle.close_time_utc)
        })
        .collect();
    post_fills.sort_by_key(|fill| fill.context.event_seq);
    for fill in post_fills {
        state.apply_non_protection_fill(fill);
    }

    state.prior_exec_bar = Some(bar);
}
