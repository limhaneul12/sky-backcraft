//! Fact collection: folds one market's stored event rows into typed signal,
//! order, fill and mark facts, checking each against its event context.

use std::collections::BTreeSet;

use backcraft_contracts::{
    EventContext, MarketId, OrderStatus, PaperEventKind, PaperProviderRecoveryPhase,
    PaperSessionEvent, PaperSessionView, SignalRecord, VerifiedProviderCoverage,
};

use super::event_shape::verify_event_shape;
use super::{
    Fact, Findings, MarketFacts, PaperMarketCheckpoint, StoredEventRow, ValidatedObservations,
    verify_observation,
};

pub(super) fn collect_market_facts<'a>(
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &'a PaperMarketCheckpoint,
    event_rows: &'a [StoredEventRow],
    observations: &ValidatedObservations<'_>,
    provider_coverage: &VerifiedProviderCoverage,
    findings: &mut Findings,
) -> MarketFacts<'a> {
    let mut facts = MarketFacts::default();
    if let Some(initial) = &checkpoint.initial_mark {
        validate_context(&initial.context, checkpoint, None, findings);
        facts.facts.push(Fact::Mark(initial));
    }

    for row in event_rows {
        let event = &row.event;
        if event
            .market
            .as_ref()
            .is_some_and(|market| market != &snapshot.market)
        {
            continue;
        }
        if event.market.as_ref() == Some(&snapshot.market)
            && matches!(
                event.kind,
                PaperEventKind::CandleProcessed | PaperEventKind::RecoveryRequired
            )
        {
            facts.processed_event_count = facts.processed_event_count.saturating_add(1);
        }
        verify_event_shape(
            event,
            session,
            snapshot,
            observations,
            provider_coverage,
            &mut facts.candle_sequence,
            findings,
        );
        collect_event_facts(
            event,
            session,
            snapshot,
            checkpoint,
            observations,
            &mut facts,
            findings,
        );
        if event.kind == PaperEventKind::CandleProcessed {
            facts.last_source_event_at = event.source_event_at;
        }
    }
    facts
}

fn collect_event_facts<'a>(
    event: &'a PaperSessionEvent,
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    observations: &ValidatedObservations<'_>,
    facts: &mut MarketFacts<'a>,
    findings: &mut Findings,
) {
    collect_signals_and_orders(
        event,
        session,
        snapshot,
        checkpoint,
        observations,
        facts,
        findings,
    );
    collect_fills_and_marks(event, snapshot, checkpoint, facts, findings);
    verify_event_episode_control(event, snapshot, checkpoint, findings);
}

fn collect_signals_and_orders<'a>(
    event: &'a PaperSessionEvent,
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    observations: &ValidatedObservations<'_>,
    facts: &mut MarketFacts<'a>,
    findings: &mut Findings,
) {
    for signal in &event.signals {
        if signal.context.market != snapshot.market {
            continue;
        }
        validate_context(&signal.context, checkpoint, event.market.as_ref(), findings);
        if facts
            .signal_by_id
            .insert(signal.signal_id.clone(), signal)
            .is_some()
        {
            findings.fail("DUPLICATE_SIGNAL_ID");
        }
        verify_signal(signal, session, observations, findings);
        facts.facts.push(Fact::Signal(signal));
        facts.signal_count = facts.signal_count.saturating_add(1);
    }
    for order in &event.order_events {
        if order.context.market != snapshot.market {
            continue;
        }
        validate_context(&order.context, checkpoint, event.market.as_ref(), findings);
        facts.facts.push(Fact::Order(order));
        if event.kind == PaperEventKind::ProviderRecovery
            && event
                .provider_recovery
                .as_ref()
                .is_some_and(|recovery| recovery.phase == PaperProviderRecoveryPhase::Started)
            && order.status == OrderStatus::Cancelled
        {
            facts.order_projections.push(order);
        }
    }
    for order in &event.orders {
        if order.context.market != snapshot.market {
            continue;
        }
        validate_context(&order.context, checkpoint, event.market.as_ref(), findings);
        facts.order_projections.push(order);
    }
    if let Some(control) = &event.control {
        for cancelled in &control.cancelled_pending_orders {
            if cancelled.context.market != snapshot.market {
                continue;
            }
            validate_context(
                &cancelled.context,
                checkpoint,
                event.market.as_ref(),
                findings,
            );
            facts.order_projections.push(cancelled);
        }
    }
}

fn collect_fills_and_marks<'a>(
    event: &'a PaperSessionEvent,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    facts: &mut MarketFacts<'a>,
    findings: &mut Findings,
) {
    for fill in &event.fills {
        if fill.context.market != snapshot.market {
            continue;
        }
        validate_context(&fill.context, checkpoint, event.market.as_ref(), findings);
        if !facts.fill_ids.insert(fill.fill_id.clone()) {
            findings.fail("DUPLICATE_FILL_ID");
        }
        if facts
            .fill_by_mark_sequence
            .insert(fill.accounting_mark_seq, fill)
            .is_some()
        {
            findings.fail("DUPLICATE_FILL_MARK_SEQUENCE");
        }
        facts.facts.push(Fact::Fill(fill));
    }
    for mark in &event.account_marks {
        if mark.context.market != snapshot.market {
            continue;
        }
        validate_context(&mark.context, checkpoint, event.market.as_ref(), findings);
        facts.facts.push(Fact::Mark(mark));
    }
}

fn verify_event_episode_control(
    event: &PaperSessionEvent,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    findings: &mut Findings,
) {
    for episode in &event.episodes {
        if episode.model_id != snapshot.model_id
            || episode.market != snapshot.market
            || episode.run_id != checkpoint.engine_state.run_id
        {
            findings.fail("EPISODE_IDENTITY");
        }
    }
    if let Some(control) = &event.control
        && (control.cancelled_pending_orders.len() != event.order_events.len()
            || control.cancelled_pending_orders.iter().any(|cancelled| {
                !event.order_events.iter().any(|record| {
                    record.order_id == cancelled.order_id
                        && record.context.event_seq == cancelled.context.event_seq
                        && record.status == cancelled.status
                        && record.cumulative_filled_qty == cancelled.cumulative_filled_qty
                })
            }))
    {
        findings.fail("CONTROL_ORDER_EVENT_PARITY");
    }
}

fn verify_signal(
    signal: &SignalRecord,
    session: &PaperSessionView,
    observations: &ValidatedObservations<'_>,
    findings: &mut Findings,
) {
    if signal.policy_ref.as_ref() != Some(&session.policy_ref)
        || signal.source_bar_ids.is_empty()
        || signal.signal_time != signal.decision_available_at
        || signal.context.accounting_event_time != signal.decision_available_at
        || signal.valid_until < signal.decision_available_at
    {
        findings.fail("SIGNAL_IDENTITY_OR_TIME");
    }
    let mut seen = BTreeSet::new();
    for source_id in &signal.source_bar_ids {
        if !seen.insert(source_id) {
            findings.fail("DUPLICATE_SIGNAL_SOURCE");
        }
        if let Some(validated) = observations.get(source_id) {
            verify_observation(
                validated,
                source_id,
                &signal.context.market,
                None,
                Some(signal.decision_available_at),
                findings,
            );
        } else {
            findings.unavailable("SIGNAL_SOURCE_NOT_CAPTURED");
        }
    }
    if let Some(decision_id) = signal.source_bar_ids.last()
        && let Some(decision) = observations.get(decision_id)
        && (decision.observation.candle.interval != session.decision_interval
            || decision.observation.candle.close_time_utc != signal.decision_available_at)
    {
        findings.fail("SIGNAL_DECISION_REFERENCE");
    }
}

fn validate_context(
    context: &EventContext,
    checkpoint: &PaperMarketCheckpoint,
    event_market: Option<&MarketId>,
    findings: &mut Findings,
) {
    if context.run_id != checkpoint.engine_state.run_id
        || context.model_id != checkpoint.model_id
        || context.market != checkpoint.market
        || event_market.is_some_and(|market| market != &context.market)
    {
        findings.fail("FACT_CONTEXT_IDENTITY");
    }
}
