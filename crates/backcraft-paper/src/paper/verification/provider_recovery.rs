//! Provider-recovery history: absence-proof epochs, catch-up targets and the
//! checkpoint transitions a recovery records.

use std::collections::{BTreeMap, BTreeSet};

use backcraft_contracts::{
    ContentHash, MarketId, OrderStatus, PaperEventKind, PaperProviderRecovery,
    PaperProviderRecoveryPhase, PaperSessionEvent, PaperSessionState, PaperSessionView,
    UtcTimestamp, VerifiedProviderCoverage,
};

use super::{Findings, PaperMarketCheckpoint, StoredEventRow, provider_recovery_target_valid};

#[derive(Default)]
struct ProviderRecoveryEpoch {
    target_completed_at: Option<UtcTimestamp>,
    proof_ids: BTreeSet<String>,
    last_processed_at: Option<UtcTimestamp>,
    last_transitions: BTreeMap<MarketId, (ContentHash, Option<UtcTimestamp>)>,
}

pub(super) fn verify_provider_recovery_history(
    session: &PaperSessionView,
    event_rows: &[StoredEventRow],
    checkpoints: &BTreeMap<MarketId, &PaperMarketCheckpoint>,
    coverage: &VerifiedProviderCoverage,
    findings: &mut Findings,
) {
    let verifier = ProviderRecoveryVerifier::new(session, checkpoints, coverage);
    let mut referenced_proofs = BTreeSet::new();
    let mut epoch: Option<ProviderRecoveryEpoch> = None;

    for (index, row) in event_rows.iter().enumerate() {
        let event = &row.event;
        if let Some(recovery) = event.provider_recovery.as_ref() {
            referenced_proofs.extend(
                recovery
                    .proof_ids
                    .iter()
                    .map(|proof_id| proof_id.as_str().to_owned()),
            );
        }
        verifier.verify_event(event, index + 1 == event_rows.len(), &mut epoch, findings);
    }

    verifier.finish(
        epoch.as_ref(),
        event_rows.last().map(|row| &row.event),
        &referenced_proofs,
        findings,
    );
}

struct ProviderRecoveryVerifier<'a> {
    session: &'a PaperSessionView,
    checkpoints: &'a BTreeMap<MarketId, &'a PaperMarketCheckpoint>,
    coverage: &'a VerifiedProviderCoverage,
    available_proofs: BTreeSet<String>,
}

impl<'a> ProviderRecoveryVerifier<'a> {
    fn new(
        session: &'a PaperSessionView,
        checkpoints: &'a BTreeMap<MarketId, &'a PaperMarketCheckpoint>,
        coverage: &'a VerifiedProviderCoverage,
    ) -> Self {
        let available_proofs = coverage
            .proof_ids()
            .into_iter()
            .map(|proof_id| proof_id.as_str().to_owned())
            .collect();
        Self {
            session,
            checkpoints,
            coverage,
            available_proofs,
        }
    }

    fn verify_event(
        &self,
        event: &PaperSessionEvent,
        is_last_event: bool,
        epoch: &mut Option<ProviderRecoveryEpoch>,
        findings: &mut Findings,
    ) {
        match (event.kind, event.provider_recovery.as_ref()) {
            (PaperEventKind::CandleProcessed, Some(recovery))
                if recovery.phase == PaperProviderRecoveryPhase::CatchUp =>
            {
                self.verify_catchup(event, recovery, epoch, findings);
            }
            (PaperEventKind::CandleProcessed, Some(_)) => {
                findings.fail("PROVIDER_RECOVERY_PHASE_EVENT_KIND");
            }
            (PaperEventKind::CandleProcessed, None) if epoch.is_some() => {
                findings.fail("PROVIDER_RECOVERY_UNMARKED_CATCHUP_EVENT");
            }
            (PaperEventKind::ProviderRecovery, Some(recovery)) => match recovery.phase {
                PaperProviderRecoveryPhase::Started => {
                    self.verify_started(event, recovery, epoch, findings);
                }
                PaperProviderRecoveryPhase::Progress | PaperProviderRecoveryPhase::Completed => {
                    self.verify_progress(event, recovery, is_last_event, epoch, findings);
                }
                PaperProviderRecoveryPhase::CatchUp => {
                    findings.fail("PROVIDER_RECOVERY_MARKER_PHASE");
                }
            },
            (PaperEventKind::ProviderRecovery, None) => {
                findings.fail("PROVIDER_RECOVERY_MARKER_MISSING_METADATA");
            }
            (_, Some(_)) => {
                findings.fail("PROVIDER_RECOVERY_METADATA_ON_UNRELATED_EVENT");
            }
            (_, None) => {}
        }
    }

    fn verify_catchup(
        &self,
        event: &PaperSessionEvent,
        recovery: &PaperProviderRecovery,
        epoch: &mut Option<ProviderRecoveryEpoch>,
        findings: &mut Findings,
    ) {
        let Some(active) = epoch.as_mut() else {
            findings.fail("PROVIDER_RECOVERY_CATCHUP_WITHOUT_START");
            return;
        };
        let recovery_proofs = recovery_proof_ids(recovery, &self.available_proofs);
        let target_valid = provider_recovery_target_valid(
            recovery.target_completed_at,
            active.target_completed_at,
            self.session.decision_interval,
            recovery.processed_at,
        );
        let catchup_valid = recovery_proofs.as_ref().is_some_and(|proofs| {
            active
                .proof_ids
                .iter()
                .all(|proof_id| proofs.contains(proof_id))
        }) && recovery_proofs_precede_processing(recovery, self.coverage)
            && target_valid
            && active
                .last_processed_at
                .is_none_or(|at| recovery.processed_at >= at)
            && event.source_event_at == Some(recovery.processed_at)
            && event
                .candle
                .as_ref()
                .is_some_and(|candle| candle.close_time <= recovery.target_completed_at);
        if !catchup_valid {
            findings.fail("PROVIDER_RECOVERY_CATCHUP_IDENTITY_OR_TIME");
            return;
        }
        if let Some(proofs) = recovery_proofs {
            active.proof_ids.extend(proofs);
        }
        active.last_processed_at = Some(recovery.processed_at);
        active.target_completed_at = Some(recovery.target_completed_at);
    }

    fn verify_started(
        &self,
        event: &PaperSessionEvent,
        recovery: &PaperProviderRecovery,
        epoch: &mut Option<ProviderRecoveryEpoch>,
        findings: &mut Findings,
    ) {
        if epoch.is_some()
            || !provider_recovery_marker_shape(event, recovery, true)
            || !recovery_proofs_precede_processing(recovery, self.coverage)
            || !provider_recovery_target_valid(
                recovery.target_completed_at,
                None,
                self.session.decision_interval,
                recovery.processed_at,
            )
        {
            findings.fail("PROVIDER_RECOVERY_STARTED_SHAPE");
        }
        let Some(proof_ids) = recovery_proof_ids(recovery, &self.available_proofs) else {
            findings.fail("PROVIDER_RECOVERY_PROOF_REFERENCE");
            *epoch = None;
            return;
        };
        if proof_ids.is_empty() {
            findings.fail("PROVIDER_RECOVERY_PROOF_REFERENCE");
        }
        if !verify_checkpoint_transitions(
            self.session,
            recovery,
            &BTreeMap::new(),
            self.checkpoints,
            false,
            findings,
        ) {
            findings.fail("PROVIDER_RECOVERY_CHECKPOINT_TRANSITION");
        }
        *epoch = Some(ProviderRecoveryEpoch {
            target_completed_at: Some(recovery.target_completed_at),
            proof_ids,
            last_processed_at: Some(recovery.processed_at),
            last_transitions: recovery
                .checkpoint_transitions
                .iter()
                .map(|transition| {
                    (
                        transition.market.clone(),
                        (transition.after_digest.clone(), transition.to_close),
                    )
                })
                .collect(),
        });
    }

    fn verify_progress(
        &self,
        event: &PaperSessionEvent,
        recovery: &PaperProviderRecovery,
        is_last_event: bool,
        epoch: &mut Option<ProviderRecoveryEpoch>,
        findings: &mut Findings,
    ) {
        let Some(active) = epoch.as_mut() else {
            findings.fail("PROVIDER_RECOVERY_MARKER_WITHOUT_START");
            return;
        };
        let completed = recovery.phase == PaperProviderRecoveryPhase::Completed;
        let recovery_proofs = recovery_proof_ids(recovery, &self.available_proofs);
        let proof_set_is_monotonic = recovery_proofs.as_ref().is_some_and(|proofs| {
            active
                .proof_ids
                .iter()
                .all(|proof_id| proofs.contains(proof_id))
        });
        let target_valid = provider_recovery_target_valid(
            recovery.target_completed_at,
            active.target_completed_at,
            self.session.decision_interval,
            recovery.processed_at,
        );
        let marker_valid = provider_recovery_marker_shape(event, recovery, false)
            && proof_set_is_monotonic
            && recovery_proofs_precede_processing(recovery, self.coverage)
            && target_valid
            && active
                .last_processed_at
                .is_none_or(|at| recovery.processed_at >= at);
        if !marker_valid {
            findings.fail("PROVIDER_RECOVERY_PROGRESS_SHAPE");
        }
        let transitions_valid = verify_checkpoint_transitions(
            self.session,
            recovery,
            &active.last_transitions,
            self.checkpoints,
            is_last_event,
            findings,
        );
        if !transitions_valid {
            findings.fail("PROVIDER_RECOVERY_CHECKPOINT_TRANSITION");
        }
        if !marker_valid || !transitions_valid {
            return;
        }
        active.last_processed_at = Some(recovery.processed_at);
        active.target_completed_at = Some(recovery.target_completed_at);
        if let Some(proofs) = recovery_proofs {
            active.proof_ids.extend(proofs);
        }
        active.last_transitions = recovery
            .checkpoint_transitions
            .iter()
            .map(|transition| {
                (
                    transition.market.clone(),
                    (transition.after_digest.clone(), transition.to_close),
                )
            })
            .collect();
        if completed {
            *epoch = None;
        }
    }

    fn finish(
        &self,
        epoch: Option<&ProviderRecoveryEpoch>,
        last_event: Option<&PaperSessionEvent>,
        referenced_proofs: &BTreeSet<String>,
        findings: &mut Findings,
    ) {
        if epoch.is_some() {
            let awaiting_later_chunk = self.session.state == PaperSessionState::RecoveryRequired
                && last_event.is_some_and(|event| {
                    event.kind == PaperEventKind::ProviderRecovery
                        && event.provider_recovery.as_ref().is_some_and(|recovery| {
                            recovery.phase == PaperProviderRecoveryPhase::Progress
                        })
                });
            if awaiting_later_chunk {
                findings.unavailable("PROVIDER_RECOVERY_IN_PROGRESS");
            } else {
                findings.fail("PROVIDER_RECOVERY_EPOCH_NOT_CLOSED");
            }
        }
        if referenced_proofs != &self.available_proofs {
            findings.fail("PROVIDER_RECOVERY_PROOF_SET_MISMATCH");
        }
    }
}

fn recovery_proof_ids(
    recovery: &PaperProviderRecovery,
    available_proofs: &BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    let mut proof_ids = BTreeSet::new();
    for proof_id in &recovery.proof_ids {
        if !available_proofs.contains(proof_id.as_str())
            || !proof_ids.insert(proof_id.as_str().to_owned())
        {
            return None;
        }
    }
    Some(proof_ids)
}

fn recovery_proofs_precede_processing(
    recovery: &PaperProviderRecovery,
    coverage: &VerifiedProviderCoverage,
) -> bool {
    recovery.proof_ids.iter().all(|proof_id| {
        coverage
            .spans()
            .iter()
            .find(|span| span.proof_id == *proof_id)
            .is_some_and(|span| {
                span.snapshots
                    .iter()
                    .all(|snapshot| snapshot.fetched_at_utc <= recovery.processed_at)
            })
    })
}

fn provider_recovery_marker_shape(
    event: &PaperSessionEvent,
    recovery: &PaperProviderRecovery,
    started: bool,
) -> bool {
    let marker_shell = event.market.is_none()
        && event.candle.is_none()
        && event.finalized_at.is_none()
        && event.control.is_none()
        && event.source_event_at == Some(recovery.processed_at)
        && event.signals.is_empty()
        && event.orders.is_empty()
        && event.fills.is_empty()
        && event.account_marks.is_empty()
        && event.episodes.is_empty()
        && !recovery.checkpoint_transitions.is_empty();
    let order_events_valid = if started {
        event
            .order_events
            .iter()
            .all(|order| order.status == OrderStatus::Cancelled)
    } else {
        event.order_events.is_empty()
    };
    marker_shell && order_events_valid
}

fn verify_checkpoint_transitions(
    session: &PaperSessionView,
    recovery: &PaperProviderRecovery,
    previous: &BTreeMap<MarketId, (ContentHash, Option<UtcTimestamp>)>,
    checkpoints: &BTreeMap<MarketId, &PaperMarketCheckpoint>,
    is_last_event: bool,
    findings: &mut Findings,
) -> bool {
    let mut transitions = BTreeMap::new();
    for transition in &recovery.checkpoint_transitions {
        if transitions
            .insert(transition.market.clone(), transition)
            .is_some()
            || transition
                .from_close
                .zip(transition.to_close)
                .is_some_and(|(from, to)| to < from)
        {
            return false;
        }
        if let Some((previous_digest, previous_close)) = previous.get(&transition.market)
            && (transition.before_digest != *previous_digest
                || transition.from_close != *previous_close)
        {
            return false;
        }
    }
    let session_markets = session
        .markets
        .iter()
        .map(|snapshot| snapshot.market.clone())
        .collect::<BTreeSet<_>>();
    if transitions.keys().cloned().collect::<BTreeSet<_>>() != session_markets {
        return false;
    }

    if is_last_event {
        for (market, transition) in transitions {
            let Some(checkpoint) = checkpoints.get(&market).copied() else {
                return false;
            };
            let Ok(digest) = checkpoint.checkpoint_digest() else {
                findings.fail("PROVIDER_RECOVERY_CHECKPOINT_DIGEST");
                return false;
            };
            if transition.after_digest != digest
                || transition.to_close != checkpoint.last_finalized_candle_at
            {
                return false;
            }
        }
    }
    true
}
