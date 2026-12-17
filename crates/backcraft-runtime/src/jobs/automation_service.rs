//! JobRuntime-owned strategy automation orchestration.
//!
//! This module consumes the frozen policy and durable SQLite projections. It
//! never uses paper-session execution or the simulated engine account.

mod account;
pub use account::AccountReadReceipt;
mod admission;
mod cancel;
mod commands;
mod cycle;
mod decision;
mod entry_guard;
mod orders;
mod private_stream;
mod recovery;

use super::JobService;
use crate::contracts::venue::{VenueClientError, VenueOrderChance};
use crate::contracts::{
    AutomationOrderIdentifier, AutomationOrderState, AutomationSessionMode,
    AutomationSessionRequestReadback, LabError, RequestId, UtcTimestamp,
};
use backcraft_engine::automation::{
    AutomationPendingIntent, AutomationPendingOrder, AutomationRuntimeRecord, VenueAdapter,
    VerifiedMarketRules, verify_market_rules,
};

const AUTOMATION_LIVE_DISABLED_REASON: &str = "LIVE_TRADING_DISABLED";
const ACCOUNT_FLOW_FENCE_REASON: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";
const ORDER_READBACK_FENCE_REASON: &str = "ORDER_READBACK_REQUIRED";

/// Storage's protective-exit scope (`protective_exit::protective_scope`): a
/// LIVE session under the account-flow fence (held or paused under it) or
/// PAUSED with no recovery reason keeps its hard stop and nothing else.
fn in_protective_scope(view: &crate::contracts::AutomationSessionView) -> bool {
    use crate::contracts::AutomationSessionState::{NeedsReconciliation, Paused};
    view.mode == AutomationSessionMode::Live
        && matches!(
            (view.state, view.recovery_reason.as_deref()),
            (
                NeedsReconciliation | Paused,
                Some(ACCOUNT_FLOW_FENCE_REASON)
            ) | (Paused, None)
        )
}

/// The clock that stamps an account read (its request and its observation)
/// and an order reconciliation. Outside tests it is the wall clock.
fn read_and_reconcile_clock() -> UtcTimestamp {
    #[cfg(test)]
    if let Some(pinned) = pinned_read_and_reconcile_clock::get() {
        return pinned;
    }
    UtcTimestamp::now()
}

/// Test seam: pins [`read_and_reconcile_clock`] on the current thread, so the
/// effects a single pass records share one second by construction.
#[cfg(test)]
pub(crate) mod pinned_read_and_reconcile_clock {
    use crate::contracts::UtcTimestamp;
    use std::cell::Cell;

    thread_local! {
        static PINNED: Cell<Option<UtcTimestamp>> = const { Cell::new(None) };
    }

    pub(crate) fn get() -> Option<UtcTimestamp> {
        PINNED.with(Cell::get)
    }

    /// Pins the clock at `at` until the returned guard drops.
    pub(crate) fn pin(at: UtcTimestamp) -> Pinned {
        PINNED.with(|pinned| pinned.set(Some(at)));
        Pinned
    }

    pub(crate) struct Pinned;

    impl Drop for Pinned {
        fn drop(&mut self) {
            PINNED.with(|pinned| pinned.set(None));
        }
    }
}

fn automation_mode_enabled(
    mode: AutomationSessionMode,
    live_execution_policy: backcraft_upbit::upbit::execution::LiveExecutionPolicy,
) -> bool {
    match mode {
        #[cfg(any(test, feature = "test-support"))]
        AutomationSessionMode::Mock => true,
        #[cfg(not(any(test, feature = "test-support")))]
        AutomationSessionMode::Mock => false,
        AutomationSessionMode::Live => live_execution_policy.is_enabled(),
    }
}

fn verify_venue_mode(
    venue: &dyn VenueAdapter,
    mode: AutomationSessionMode,
) -> Result<(), LabError> {
    if venue.is_live() == (mode == AutomationSessionMode::Live) {
        Ok(())
    } else {
        Err(LabError::BlockedEvidence(
            "automation session mode does not match its selected venue adapter".into(),
        ))
    }
}

/// A durable order fact the venue no longer changes.
const fn is_terminal_order_state(state: AutomationOrderState) -> bool {
    matches!(
        state,
        AutomationOrderState::Filled
            | AutomationOrderState::Cancelled
            | AutomationOrderState::Rejected
    )
}

impl JobService {
    /// Verify `chance` against the exchange market rules and keep the LIVE
    /// rules cache in step with that verdict.
    fn verify_and_cache_market_rules(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        chance: &VenueOrderChance,
        mode: AutomationSessionMode,
    ) -> Result<VerifiedMarketRules, LabError> {
        let observed_at = UtcTimestamp::now();
        let verified = verify_market_rules(market, chance, mode, observed_at);
        if mode == AutomationSessionMode::Live {
            match &verified {
                Ok(rules) => self.record_live_market_rules(account_identity, market, rules.clone()),
                Err(_) => self.invalidate_live_market_rules(account_identity, market, observed_at),
            }
        }
        verified
    }

    async fn load_pending_orders(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
    ) -> Result<Vec<AutomationPendingOrder>, LabError> {
        let id = session_id.clone();
        self.inner
            .database
            .call("automation_pending_orders", move |store| {
                store.automation_pending_orders(&id)
            })
            .await
    }

    async fn load_pending_intents(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
    ) -> Result<Vec<AutomationPendingIntent>, LabError> {
        let id = session_id.clone();
        self.inner
            .database
            .call("automation_pending_intents", move |store| {
                store.automation_pending_intents(&id)
            })
            .await
    }

    async fn load_runtime_record(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationRuntimeRecord, LabError> {
        let id = session_id.clone();
        let live_execution_policy = self.live_execution_policy();
        self.inner
            .database
            .call("automation_runtime_record", move |store| {
                store.automation_runtime_record_with_policy(&id, now, live_execution_policy)
            })
            .await
    }

    async fn read_automation_request(
        &self,
        request_id: &RequestId,
    ) -> Result<AutomationSessionRequestReadback, LabError> {
        let id = request_id.clone();
        self.inner
            .database
            .call("automation_readback_request", move |store| {
                store.automation_readback_request(&id)
            })
            .await
    }

    async fn read_order_view(
        &self,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<Option<crate::contracts::AutomationOrderView>, LabError> {
        let id = identifier.clone();
        self.inner
            .database
            .call("automation_order_readback", move |store| {
                store.automation_order_readback(&id)
            })
            .await
    }
}

fn age_seconds(now: UtcTimestamp, at: UtcTimestamp) -> Result<i64, LabError> {
    let age = now.0.signed_duration_since(at.0);
    if age < chrono::Duration::zero() {
        return Err(LabError::DataCorrupt(
            "automation source timestamp is in the future".into(),
        ));
    }
    Ok(age.num_seconds())
}

fn client_error(error: impl Into<VenueClientError>) -> LabError {
    match error.into() {
        VenueClientError::LiveTradingDisabled => {
            LabError::BlockedEvidence("LIVE_TRADING_DISABLED".into())
        }
        VenueClientError::LiveOrderControlDenied => {
            LabError::BlockedEvidence("LIVE_ORDER_SENDING_DISABLED".into())
        }
        VenueClientError::PrivateAccountNotReady => {
            LabError::BlockedEvidence("PRIVATE_ACCOUNT_RECOVERY_REQUIRED".into())
        }
        VenueClientError::PrivateBaselineLimit { limit } => LabError::ResourceLimit(format!(
            "private REST baseline exceeds the {limit} order limit"
        )),
        VenueClientError::PrivateBaselineByteLimit { observed, limit } => LabError::ResourceLimit(
            format!("private REST baseline size {observed} exceeds {limit} bytes"),
        ),
        VenueClientError::RateLimited {
            retry_after_seconds,
        } => LabError::RateLimited(format!(
            "UPBIT_RATE_LIMITED_RETRY_AFTER_SECONDS:{retry_after_seconds}"
        )),
        VenueClientError::ProviderBlocked => LabError::TemporarilyBlocked(
            "UPBIT_PROVIDER_BLOCKED_WITHOUT_VERIFIED_RETRY_TIME".into(),
        ),
        VenueClientError::Network(message) => LabError::NetworkUnavailable(message),
        VenueClientError::Api { status, body } => LabError::NetworkUnavailable(format!(
            "Upbit API HTTP {status}; body length {}",
            body.len()
        )),
        VenueClientError::Auth(error) => {
            LabError::NetworkUnavailable(format!("private adapter auth: {error}"))
        }
        VenueClientError::Json(error) => LabError::DataCorrupt(format!("venue JSON: {error}")),
        VenueClientError::InvalidParams(message) => LabError::InvalidConfig(message),
        VenueClientError::ResponseTooLarge { observed, limit } => {
            LabError::ResourceLimit(format!("venue response size {observed} exceeds {limit}"))
        }
    }
}

fn bounded_reason(reason: &str) -> String {
    if reason.len() <= 2_048 {
        reason.to_owned()
    } else {
        // The store bounds reasons in bytes: cut on a char boundary.
        reason[..reason.floor_char_boundary(1_900)].to_owned()
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod gap_tests;
#[cfg(test)]
mod orderbook_guard_tests;
#[cfg(test)]
mod position_journey_tests;
