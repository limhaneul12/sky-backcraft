//! The single-DELETE cancel workflow and its identifier-only recovery.

use super::commands::{
    automation_request_id, replayed_automation_response, response_from_readback,
};
use super::{
    AUTOMATION_LIVE_DISABLED_REASON, automation_mode_enabled, bounded_reason, client_error,
    verify_venue_mode,
};
use crate::contracts::{
    AutomationCommandOutcome, AutomationRequestReadbackState, AutomationSessionCommandResponse,
    AutomationSessionWrite, ContentHash, LabError, UtcTimestamp,
};
use crate::jobs::JobService;
use backcraft_engine::automation::{AutomationCancelPreparation, AutomationPendingCancelRequest};
use backcraft_upbit::upbit::client::UpbitOrderDetail;

impl JobService {
    #[expect(
        clippy::too_many_lines,
        reason = "one cancel workflow keeps durable claim, single DELETE, identifier readback and finalization ordered"
    )]
    pub(super) async fn cancel_automation_order(
        &self,
        write: AutomationSessionWrite,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let AutomationSessionWrite::CancelOrder {
            request_id,
            session_id,
            client_identifier,
            ..
        } = &write
        else {
            return Err(LabError::Internal(
                "cancel workflow received a different command".into(),
            ));
        };
        let request_id = request_id.clone();
        let session_id = session_id.clone();
        let client_identifier = client_identifier.clone();
        let request_digest = ContentHash::of_value(&write)?;
        let now = UtcTimestamp::now();
        let write_for_prepare = write.clone();
        let live_execution_policy = self.live_execution_policy();
        let preparation = self
            .inner
            .database
            .call("automation_prepare_cancel", move |store| {
                store.automation_prepare_cancel_with_policy(
                    &write_for_prepare,
                    now,
                    live_execution_policy,
                )
            })
            .await;
        let preparation = match preparation {
            Ok(preparation) => preparation,
            Err(error) => {
                let readback = self.read_automation_request(&request_id).await?;
                if let Some(response) = response_from_readback(readback.clone(), &write)? {
                    return Ok(replayed_automation_response(response));
                }
                if readback.state == AutomationRequestReadbackState::Pending
                    && readback.response.is_some()
                {
                    let response = readback.response.ok_or_else(|| {
                        LabError::DataCorrupt("pending cancel readback omitted its response".into())
                    })?;
                    let venue_uuid = response
                        .order
                        .as_ref()
                        .and_then(|order| order.venue_order_uuid.clone());
                    AutomationCancelPreparation {
                        response,
                        venue_uuid,
                        should_send: false,
                    }
                } else if matches!(error, LabError::OutcomeUnknown(_)) {
                    return Err(error);
                } else {
                    let id = request_id.clone();
                    let digest = request_digest.clone();
                    let reason = bounded_reason(&error.to_string());
                    let rejected = self
                        .inner
                        .database
                        .call("automation_reject_unclaimed_cancel", move |store| {
                            store.automation_reject_request(&id, &digest, &reason)
                        })
                        .await;
                    rejected?;
                    return Err(error);
                }
            }
        };
        if preparation.response.receipt.request_id != request_id
            || preparation.response.session.session_id != session_id
            || preparation
                .response
                .order
                .as_ref()
                .is_some_and(|order| order.client_identifier != client_identifier)
        {
            return Err(LabError::DataCorrupt(
                "durable cancel preparation does not match its request and order identity".into(),
            ));
        }
        if preparation.should_send && preparation.response.order.is_none() {
            return Err(LabError::OutcomeUnknown(
                "durable cancel claim omitted its order projection; identifier readback is required".into(),
            ));
        }
        match preparation.response.receipt.outcome {
            AutomationCommandOutcome::Applied
            | AutomationCommandOutcome::Replayed
            | AutomationCommandOutcome::NoOp => return Ok(preparation.response),
            AutomationCommandOutcome::Denied => {
                return Err(LabError::Conflict(
                    preparation
                        .response
                        .receipt
                        .reason
                        .unwrap_or_else(|| "cancel request was denied".into()),
                ));
            }
            AutomationCommandOutcome::Pending => {}
        }
        let mode = preparation.response.session.mode;
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            // A claimed cancellation may already have reached the venue. Keep
            // it pending for identifier readback; never infer a no-op or send
            // again just because the production Live gate is currently off.
            return Err(LabError::BlockedEvidence(
                AUTOMATION_LIVE_DISABLED_REASON.into(),
            ));
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        if venue.account_identity() != preparation.response.session.account_identity {
            return Err(LabError::Conflict(
                "cancel adapter identity differs from the durable session account".into(),
            ));
        }
        if preparation.should_send {
            let Some(uuid) = preparation.venue_uuid.as_deref() else {
                return Err(LabError::OutcomeUnknown(
                    "durable cancel claim has no venue UUID; identifier readback is required"
                        .into(),
                ));
            };
            // The request and order CAS are durable before this first and only
            // DELETE. Any error is resolved by identifier GET below.
            if let Err(error) = venue.cancel_order(uuid).await {
                tracing::warn!(
                    target: crate::log_target::AUTOMATION_SERVICE,
                    event = "automation_cancel_reply_unknown",
                    client_identifier = %client_identifier,
                    error = %error
                );
            }
        }
        let identifier = client_identifier.clone();
        let detail = self
            .look_up_order(venue, &identifier)
            .await?
            .map_err(client_error)?;
        let Some(detail) = detail else {
            return Err(LabError::OutcomeUnknown(format!(
                "cancel request {} has no identifier readback; DELETE will not be repeated",
                request_id.as_str()
            )));
        };
        let detail: UpbitOrderDetail = detail.into();
        let request_id = request_id.clone();
        let finalize = self
            .inner
            .database
            .call("automation_finalize_cancel", move |store| {
                store.automation_finalize_cancel(&request_id, &detail, UtcTimestamp::now())
            })
            .await;
        match finalize {
            Ok(response) => Ok(response),
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let readback = self
                    .read_automation_request(automation_request_id(&write))
                    .await?;
                if let Some(response) = response_from_readback(readback.clone(), &write)? {
                    return Ok(response);
                }
                if let Some(response) = readback.response {
                    return Ok(response);
                }
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) async fn recover_pending_cancel(
        &self,
        pending: AutomationPendingCancelRequest,
    ) -> Result<(), LabError> {
        let AutomationSessionWrite::CancelOrder {
            request_id,
            session_id,
            client_identifier,
            ..
        } = &pending.write
        else {
            return Err(LabError::DataCorrupt(
                "pending cancellation recovery contains another command".into(),
            ));
        };
        let record = self
            .load_runtime_record(session_id, UtcTimestamp::now())
            .await?;
        let mode = record.view.mode;
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            if pending.claimed {
                return Err(LabError::BlockedEvidence(
                    AUTOMATION_LIVE_DISABLED_REASON.into(),
                ));
            }
            // The durable recovery projection proves the DELETE claim never
            // happened, so this request can close locally without venue I/O.
            let id = request_id.clone();
            let digest = ContentHash::of_value(&pending.write)?;
            let reason = AUTOMATION_LIVE_DISABLED_REASON;
            return self
                .inner
                .database
                .call(
                    "automation_reject_unclaimed_cancel_live_disabled",
                    move |store| store.automation_reject_request(&id, &digest, reason),
                )
                .await;
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        if venue.account_identity() != record.account_identity {
            return Err(LabError::Conflict(
                "cancel recovery adapter identity differs from the durable session account".into(),
            ));
        }
        let detail = self.look_up_order(venue, client_identifier).await?;
        match detail {
            Ok(Some(detail)) if pending.claimed => {
                let detail: UpbitOrderDetail = detail.into();
                let id = request_id.clone();
                let result = self
                    .inner
                    .database
                    .call("automation_recover_cancel_readback", move |store| {
                        store.automation_finalize_cancel(&id, &detail, UtcTimestamp::now())
                    })
                    .await;
                result.map(|_| ())
            }
            Ok(Some(detail)) => {
                // A pre-claim request is proven never to have crossed DELETE.
                // Read its current order fact, then close the stale request so
                // a new explicit sequence can authorize any later cancel.
                let detail: UpbitOrderDetail = detail.into();
                let identifier = client_identifier.clone();
                let _readback = self
                    .inner
                    .database
                    .call("automation_recover_unclaimed_cancel_order", move |store| {
                        store.automation_reconcile_order(&detail, UtcTimestamp::now())?;
                        store.automation_order_readback(&identifier)
                    })
                    .await?;
                let id = request_id.clone();
                let digest = ContentHash::of_value(&pending.write)?;
                let reason = "cancel request was not claimed before restart; order was read back and no DELETE was repeated";
                self.inner
                    .database
                    .call(
                        "automation_reject_unclaimed_cancel_recovery",
                        move |store| store.automation_reject_request(&id, &digest, reason),
                    )
                    .await
            }
            Ok(None) if pending.claimed => Err(LabError::OutcomeUnknown(format!(
                "claimed cancel {} remains pending after identifier 404; DELETE will not be repeated",
                request_id.as_str()
            ))),
            Ok(None) => {
                let id = request_id.clone();
                let digest = ContentHash::of_value(&pending.write)?;
                let reason = "unclaimed cancel request had no venue identifier readback at restart; no DELETE was sent";
                self.inner
                    .database
                    .call("automation_reject_unclaimed_cancel_404", move |store| {
                        store.automation_reject_request(&id, &digest, reason)
                    })
                    .await
            }
            Err(error) => Err(client_error(error)),
        }
    }
}
