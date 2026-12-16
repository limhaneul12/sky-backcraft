//! Startup recovery of durable lifecycle and cancellation requests.

use super::commands::automation_request_id;
use crate::contracts::{
    AutomationCommandOutcome, AutomationRequestReadbackState, AutomationSessionCommandResponse,
    AutomationSessionMode, AutomationSessionWrite, LabError, RequestId,
};
use crate::jobs::JobService;
use std::collections::BTreeSet;

const AUTOMATION_RECOVERY_LIMIT: u32 = 100;
const AUTOMATION_RECOVERY_MAX_WORK: usize = 10_000;

impl JobService {
    /// Recover only persisted local requests, then let the owned coordinator
    /// reconcile venue identifiers before it can resume any session.
    /// # Errors
    /// Reports storage-owner failures that prevent exact request readback.
    pub(in crate::jobs) async fn recover_pending_automation_requests(
        &self,
    ) -> Result<(), LabError> {
        let mut recovered = 0_usize;
        let mut prior_batch = BTreeSet::new();
        loop {
            let lifecycle = self
                .inner
                .database
                .call("automation_pending_lifecycle_requests", |store| {
                    store.automation_pending_lifecycle_requests(AUTOMATION_RECOVERY_LIMIT)
                })
                .await?;
            if lifecycle.is_empty() {
                break;
            }
            if recovered.saturating_add(lifecycle.len()) > AUTOMATION_RECOVERY_MAX_WORK {
                return Err(LabError::ResourceLimit(
                    "pending automation lifecycle recovery exceeded its bounded startup work"
                        .into(),
                ));
            }
            let batch_ids = lifecycle
                .iter()
                .map(|pending| automation_request_id(&pending.write).clone())
                .collect::<BTreeSet<_>>();
            if batch_ids
                .iter()
                .any(|request_id| prior_batch.contains(request_id))
            {
                return Err(LabError::BlockedEvidence(
                    "automation lifecycle recovery made no progress; runtime startup remains closed"
                        .into(),
                ));
            }
            for pending in lifecycle {
                if self.inner.stop.is_cancelled() {
                    return Err(LabError::Cancelled(
                        "automation lifecycle recovery stopped before admission".into(),
                    ));
                }
                if matches!(
                    pending.write,
                    AutomationSessionWrite::Start {
                        mode: AutomationSessionMode::Live,
                        ..
                    }
                ) {
                    // The caller was told it failed, and trading is paused after
                    // a restart: drop it instead of opening a session late.
                    self.inner
                        .database
                        .call("automation_reject_stale_live_start", move |store| {
                            store.automation_reject_lifecycle_request(
                                &pending.write,
                                pending.account_identity.as_deref(),
                                "LIVE_START_NOT_APPLIED_BEFORE_RESTART",
                            )
                        })
                        .await?;
                    recovered += 1;
                    continue;
                }
                let request_id = automation_request_id(&pending.write).clone();
                let Some(response) = Box::pin(self.replay_pending_lifecycle(
                    pending.write,
                    pending.account_identity,
                    &request_id,
                ))
                .await?
                else {
                    recovered += 1;
                    continue;
                };
                if matches!(
                    response.receipt.outcome,
                    AutomationCommandOutcome::Denied | AutomationCommandOutcome::Pending
                ) {
                    return Err(LabError::BlockedEvidence(
                        "pending automation lifecycle command did not apply before runtime startup"
                            .into(),
                    ));
                }
                let readback = self.read_automation_request(&request_id).await?;
                if readback.state != AutomationRequestReadbackState::Applied {
                    return Err(LabError::OutcomeUnknown(
                        "automation lifecycle recovery lacks a terminal exact request readback"
                            .into(),
                    ));
                }
                recovered += 1;
            }
            prior_batch = batch_ids;
        }

        self.recover_pending_cancel_requests(true).await
    }

    /// Replay one pending lifecycle request. A `set_window` that lapsed (or
    /// no longer fits) while the app was down is durably rejected and yields
    /// `None`: it must not keep the runtime, and every stop-loss, from starting.
    async fn replay_pending_lifecycle(
        &self,
        write: AutomationSessionWrite,
        account_identity: Option<String>,
        request_id: &RequestId,
    ) -> Result<Option<AutomationSessionCommandResponse>, LabError> {
        let set_window = matches!(write, AutomationSessionWrite::SetWindow { .. });
        match Box::pin(self.write_automation_session_with_scope(write, account_identity)).await {
            Ok(response) => Ok(Some(response)),
            Err(error)
                if set_window
                    && self.read_automation_request(request_id).await?.state
                        == AutomationRequestReadbackState::Rejected =>
            {
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_set_window_rejected_on_recovery",
                    request_id = %request_id,
                    error = %error
                );
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Reconcile claimed cancellation requests through identifier GET only.
    /// Unclaimed requests are recovered during startup, when no live command
    /// can race the command's durable begin/claim sequence.
    pub(super) async fn recover_pending_cancel_requests(
        &self,
        include_unclaimed: bool,
    ) -> Result<(), LabError> {
        let cancellations = self
            .inner
            .database
            .call("automation_pending_cancel_requests", |store| {
                store.automation_pending_cancel_requests(AUTOMATION_RECOVERY_LIMIT)
            })
            .await?;
        for pending in cancellations {
            if self.inner.stop.is_cancelled() {
                return Ok(());
            }
            if !include_unclaimed && !pending.claimed {
                continue;
            }
            if let Err(error) = self.recover_pending_cancel(pending).await {
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_cancel_cycle_recovery_pending",
                    error = %error,
                    outcome = "IDENTIFIER_READBACK_REQUIRED"
                );
            }
        }
        Ok(())
    }
}
