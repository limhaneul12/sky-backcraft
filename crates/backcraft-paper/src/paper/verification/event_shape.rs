//! Per-event shape checks: candle-processed and catch-up sequencing,
//! recovery-required markers, control events and their candle references.

use backcraft_contracts::{
    CandleInterval, MarketId, PaperEventKind, PaperProviderRecoveryPhase,
    PaperSessionCommandAction, PaperSessionEvent, PaperSessionView, UtcTimestamp,
    VerifiedProviderCoverage,
};

use super::{
    CandleSequence, Findings, ValidatedObservations, provider_coverage_covers_event_gap,
    verify_observation,
};

pub(super) fn verify_event_shape(
    event: &PaperSessionEvent,
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    observations: &ValidatedObservations<'_>,
    provider_coverage: &VerifiedProviderCoverage,
    sequence: &mut CandleSequence,
    findings: &mut Findings,
) {
    match event.kind {
        PaperEventKind::DecisionDeferred => {
            let matches_source = event
                .candle
                .as_ref()
                .zip(event.preparation.as_ref())
                .is_some_and(|(candle, preparation)| {
                    preparation.market == snapshot.market
                        && preparation.interval == session.decision_interval
                        && preparation.observation_id == candle.observation_id
                        && preparation.decision_time == candle.close_time
                        && preparation.required_bars > 0
                        && event
                            .source_event_at
                            .is_some_and(|at| at >= candle.close_time)
                });
            if !matches_source
                || event.control.is_some()
                || event.finalized_at.is_some()
                || event.provider_recovery.is_some()
                || !event.signals.is_empty()
                || !event.orders.is_empty()
                || !event.order_events.is_empty()
                || !event.fills.is_empty()
                || !event.account_marks.is_empty()
                || !event.episodes.is_empty()
            {
                findings.fail("DEFERRED_DECISION_EVENT_SHAPE");
            }
        }
        PaperEventKind::CandleProcessed => verify_candle_processed_event_shape(
            event,
            session,
            snapshot,
            observations,
            provider_coverage,
            sequence,
            findings,
        ),
        PaperEventKind::Pause => {
            verify_control_event_shape(event, PaperSessionCommandAction::Pause, findings);
        }
        PaperEventKind::Resume => {
            verify_control_event_shape(event, PaperSessionCommandAction::Resume, findings);
        }
        PaperEventKind::Stop => {
            verify_control_event_shape(event, PaperSessionCommandAction::Stop, findings);
        }
        PaperEventKind::RecoveryRequired => {
            verify_recovery_required_event_shape(event, session, snapshot, observations, findings);
        }
        PaperEventKind::ProviderRecovery => {}
    }
}

fn verify_candle_processed_event_shape(
    event: &PaperSessionEvent,
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    observations: &ValidatedObservations<'_>,
    provider_coverage: &VerifiedProviderCoverage,
    sequence: &mut CandleSequence,
    findings: &mut Findings,
) {
    if event.market.as_ref() != Some(&snapshot.market)
        || event.control.is_some()
        || event.candle.is_none()
        || event.source_event_at.is_none()
        || event.finalized_at.is_none()
    {
        findings.fail("CANDLE_EVENT_SHAPE");
        return;
    }
    let Some(candle) = event.candle.as_ref() else {
        return;
    };
    verify_catchup_event_shape(event, candle, findings);
    validate_candle_reference(
        candle,
        &snapshot.market,
        session.decision_interval,
        event.finalized_at,
        observations,
        findings,
    );
    if event.finalized_at != Some(candle.close_time)
        || event
            .source_event_at
            .is_some_and(|at| at < candle.close_time)
    {
        findings.fail("CANDLE_EVENT_TIME");
    }
    verify_candle_sequence(
        event,
        candle,
        &snapshot.market,
        session.decision_interval,
        provider_coverage,
        sequence,
        findings,
    );
    if !sequence
        .seen_close_ids
        .insert((candle.close_time, candle.observation_id.clone()))
    {
        findings.fail("DUPLICATE_CANDLE_EVENT");
    }
    sequence.last_processed_close = Some(candle.close_time);
    sequence.last_processed_digest = Some(candle.content_digest.clone());
}

fn verify_catchup_event_shape(
    event: &PaperSessionEvent,
    candle: &backcraft_contracts::PaperCandleReference,
    findings: &mut Findings,
) {
    if let Some(recovery) = event.provider_recovery.as_ref()
        && (recovery.phase != PaperProviderRecoveryPhase::CatchUp
            || !recovery.checkpoint_transitions.is_empty()
            || recovery.proof_ids.is_empty()
            || !event.signals.is_empty()
            || !event.orders.is_empty()
            || !event.order_events.is_empty()
            || !event.fills.is_empty()
            || !event.episodes.is_empty()
            || event.source_event_at != Some(recovery.processed_at)
            || recovery.processed_at < candle.close_time
            || candle.close_time > recovery.target_completed_at)
    {
        findings.fail("PROVIDER_RECOVERY_CATCHUP_SHAPE");
    }
}

fn verify_candle_sequence(
    event: &PaperSessionEvent,
    candle: &backcraft_contracts::PaperCandleReference,
    market: &MarketId,
    interval: CandleInterval,
    provider_coverage: &VerifiedProviderCoverage,
    sequence: &CandleSequence,
    findings: &mut Findings,
) {
    let Some(previous_close) = sequence.last_processed_close else {
        return;
    };
    let invalid_time_order = candle.close_time <= previous_close;
    let uncovered_gap = candle.open_time != previous_close
        && (candle.open_time < previous_close
            || !provider_coverage_covers_event_gap(
                event,
                market,
                interval,
                previous_close,
                candle.open_time,
                provider_coverage,
            ));
    if invalid_time_order || uncovered_gap {
        findings.fail("CANDLE_SEQUENCE_OR_GAP");
    }
}

fn verify_recovery_required_event_shape(
    event: &PaperSessionEvent,
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    observations: &ValidatedObservations<'_>,
    findings: &mut Findings,
) {
    if !event.signals.is_empty()
        || !event.orders.is_empty()
        || !event.fills.is_empty()
        || !event.account_marks.is_empty()
        || !event.episodes.is_empty()
        || event.provider_recovery.is_some()
    {
        findings.fail("RECOVERY_EVENT_HAS_ECONOMIC_FACTS");
        return;
    }
    match (&event.market, &event.candle, &event.control) {
        (Some(market), Some(candle), None) if market == &snapshot.market => {
            validate_candle_reference(
                candle,
                &snapshot.market,
                session.decision_interval,
                event.finalized_at,
                observations,
                findings,
            );
            if event.finalized_at != Some(candle.close_time)
                || event
                    .source_event_at
                    .is_none_or(|at| at < candle.close_time)
            {
                findings.fail("RECOVERY_CANDLE_TIME");
            }
        }
        (None, None, None) if event.source_event_at.is_some() => {}
        (None, None, Some(control))
            if control.action == PaperSessionCommandAction::Resume
                && event.source_event_at.is_none()
                && event.finalized_at.is_none() => {}
        _ => findings.fail("RECOVERY_EVENT_SHAPE"),
    }
}

fn verify_control_event_shape(
    event: &PaperSessionEvent,
    expected_action: PaperSessionCommandAction,
    findings: &mut Findings,
) {
    if event.market.is_some()
        || event.candle.is_some()
        || event.finalized_at.is_some()
        || event.source_event_at.is_some()
        || event.provider_recovery.is_some()
        || event.control.as_ref().map(|control| control.action) != Some(expected_action)
        || !event.signals.is_empty()
        || !event.orders.is_empty()
        || !event.fills.is_empty()
        || !event.account_marks.is_empty()
        || !event.episodes.is_empty()
    {
        findings.fail("CONTROL_EVENT_SHAPE");
    }
}

fn validate_candle_reference(
    reference: &backcraft_contracts::PaperCandleReference,
    market: &MarketId,
    expected_interval: CandleInterval,
    decision_boundary: Option<UtcTimestamp>,
    observations: &ValidatedObservations<'_>,
    findings: &mut Findings,
) {
    if reference.interval != expected_interval {
        findings.fail("CANDLE_REFERENCE_INTERVAL");
    }
    let Some(validated) = observations.get(&reference.observation_id) else {
        findings.unavailable("CANDLE_OBSERVATION_NOT_CAPTURED");
        return;
    };
    verify_observation(
        validated,
        &reference.observation_id,
        market,
        Some(expected_interval),
        decision_boundary,
        findings,
    );
    let observation = validated.observation;
    if observation.candle.open_time_utc != reference.open_time
        || observation.candle.close_time_utc != reference.close_time
        || observation.content_digest != reference.content_digest
    {
        findings.fail("CANDLE_REFERENCE_MISMATCH");
    }
}
