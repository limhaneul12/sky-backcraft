//! The managed live-order send gate that only a fresh owner-approved
//! `trading:control` code exchange may open.

use super::OAuthState;
use super::permissions::OAuthConsentPolicy;
use backcraft_runtime::control_services::LiveOrderControlService;
use backcraft_upbit::upbit::live_order_control::{
    LiveOrderControlAction, LiveOrderControlOutcome, LiveOrderControlRequest,
};
use sha2::{Digest, Sha256};

// This must match the private confirmation enforced by LiveOrderControlService.
const LIVE_ORDER_ENABLE_CONFIRMATION: &str = "ENABLE_LIVE_ORDER_SENDING";

impl OAuthState {
    /// Bind the process-owned durable control service used after fresh,
    /// owner-approved OAuth authorization-code exchanges.
    ///
    /// This is available only under the production full-consent policy and may
    /// be bound once. The service retains the existing database and shared
    /// order-send gate authority; OAuth stores no gate state.
    ///
    /// # Errors
    /// Returns an error if the state uses another consent policy, the service
    /// is already bound, or its owner mutex has been poisoned.
    pub fn bind_managed_live_order_control(
        &self,
        service: LiveOrderControlService,
    ) -> Result<(), String> {
        if self.inner.consent_policy != OAuthConsentPolicy::FullTradingOnOwnerApproval {
            return Err("managed OAuth order sending requires full-trading owner consent".into());
        }
        let mut bound = self
            .inner
            .managed_live_order_control
            .lock()
            .map_err(|_| "managed OAuth order control is unavailable".to_owned())?;
        if bound.is_some() {
            return Err("managed OAuth order control was already bound".into());
        }
        *bound = Some(service);
        Ok(())
    }
}

/// Hash the one-use, owner-approved code into a fresh durable CAS identity.
/// The authorization code and bearer tokens never appear in the request ID.
pub(super) fn consent_live_order_request_id(client_id: &str, code: &str, resource: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"sky-backcraft-oauth-live-order-consent-v1\0");
    digest.update(client_id.as_bytes());
    digest.update([0]);
    digest.update(resource.as_bytes());
    digest.update([0]);
    digest.update(code.as_bytes());
    format!(
        "oauth-consent-{}",
        backcraft_upbit::upbit::auth::base64url_encode(&digest.finalize())
    )
}

pub(super) async fn enable_managed_live_order_sending_after_consent(
    state: &OAuthState,
    client_id: &str,
    code: &str,
    resource: &str,
) -> Result<(), ()> {
    let service = {
        let bound = state
            .inner
            .managed_live_order_control
            .lock()
            .map_err(|_| ())?;
        bound.clone()
    };
    let Some(service) = service else {
        // Standalone OAuth without the managed gate remains operator hard-off.
        return Ok(());
    };
    let status = service
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await
        .map_err(|_| ())?;
    if !status.live_order_control_available || !status.confirmation_required {
        return Err(());
    }
    if status.live_trading_enabled {
        return Ok(());
    }

    let request_id = consent_live_order_request_id(client_id, code, resource);
    let request = LiveOrderControlRequest {
        action: LiveOrderControlAction::Enable,
        request_id: Some(request_id.clone()),
        expected_sequence: Some(status.sequence),
        expected_epoch: Some(status.boot_epoch),
        confirmation: Some(LIVE_ORDER_ENABLE_CONFIRMATION.to_owned()),
    };
    match service.execute(request).await {
        Ok(response) if response.live_order_control_available && response.live_trading_enabled => {
            Ok(())
        }
        Ok(_) => Err(()),
        Err(_) => {
            // Reconcile one uncertain result by its exact durable ID. Never
            // retry the mutation from an authorization/token request.
            let readback = service
                .execute(LiveOrderControlRequest {
                    action: LiveOrderControlAction::Request,
                    request_id: Some(request_id.clone()),
                    expected_sequence: None,
                    expected_epoch: None,
                    confirmation: None,
                })
                .await
                .map_err(|_| ())?;
            let acknowledged = readback.receipt.as_ref().is_some_and(|receipt| {
                receipt.request_id == request_id
                    && receipt.action == LiveOrderControlAction::Enable
                    && receipt.outcome == LiveOrderControlOutcome::Acknowledged
            });
            if readback.live_order_control_available
                && readback.live_trading_enabled
                && acknowledged
            {
                Ok(())
            } else {
                Err(())
            }
        }
    }
}
