//! Fault-injection venue double for automation service tests.

use crate::contracts::venue::{
    VenueAccountBalance, VenueClientError, VenueOrderChance, VenueOrderDetail,
};
use crate::contracts::{AutomationOrderIdentifier, AutomationOrderRequest, MarketId, PriceKrw};
use backcraft_engine::automation::{VenueAdapter, VenueFuture};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::sync::Notify;

/// Fault injection knobs shared by every clone of a [`ChaosMockVenue`]; a
/// venue rebuilt over the same knobs keeps their counters.
#[derive(Debug, Clone, Default)]
pub struct ChaosKnobs {
    /// Drop HTTP response on submit (simulates 504 Gateway Timeout or connection reset).
    pub drop_submit_response: Arc<AtomicBool>,
    /// Answer this many identifier lookups (counted from the first) with "not found".
    pub missing_lookups: Arc<AtomicUsize>,
    /// Hold the next order-chance read until `release_held_read` is notified.
    pub hold_next_order_chance: Arc<AtomicBool>,
    /// Hold the next account-balance read until `release_held_read` is notified.
    pub hold_next_account_read: Arc<AtomicBool>,
    /// Notified when a held read has started.
    pub held_read_entered: Arc<Notify>,
    /// Lets a held read continue.
    pub release_held_read: Arc<Notify>,
    /// Count how many submit calls were attempted.
    pub submit_attempts: Arc<AtomicUsize>,
    /// Count how many identifier lookups were attempted.
    pub lookup_attempts: Arc<AtomicUsize>,
    /// Count how many cancel calls were attempted.
    pub cancel_attempts: Arc<AtomicUsize>,
}

impl ChaosKnobs {
    /// Wait, at most ten seconds, until an armed read is being held.
    pub async fn wait_for_held_read(&self) -> Result<(), tokio::time::error::Elapsed> {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.held_read_entered.notified(),
        )
        .await
    }

    async fn hold_if_armed(&self, armed: &AtomicBool) {
        if armed.swap(false, Ordering::SeqCst) {
            self.held_read_entered.notify_one();
            self.release_held_read.notified().await;
        }
    }
}

/// Venue double over any inner venue (the durable mock or a synthetic LIVE
/// venue) that injects the faults its [`ChaosKnobs`] arm.
#[derive(Clone)]
pub struct ChaosMockVenue {
    pub inner: Arc<dyn VenueAdapter>,
    knobs: ChaosKnobs,
}

impl ChaosMockVenue {
    pub fn new(inner: impl VenueAdapter + 'static, knobs: ChaosKnobs) -> Self {
        Self {
            inner: Arc::new(inner),
            knobs,
        }
    }
}

impl VenueAdapter for ChaosMockVenue {
    fn is_live(&self) -> bool {
        self.inner.is_live()
    }

    fn account_identity(&self) -> String {
        self.inner.account_identity()
    }

    fn account_balances(&self) -> VenueFuture<'_, Vec<VenueAccountBalance>> {
        Box::pin(async move {
            self.knobs
                .hold_if_armed(&self.knobs.hold_next_account_read)
                .await;
            self.inner.account_balances().await
        })
    }

    fn order_chance<'a>(&'a self, market: &'a MarketId) -> VenueFuture<'a, VenueOrderChance> {
        Box::pin(async move {
            self.knobs
                .hold_if_armed(&self.knobs.hold_next_order_chance)
                .await;
            self.inner.order_chance(market).await
        })
    }

    fn submit_order<'a>(
        &'a self,
        request: &'a AutomationOrderRequest,
        decision_mark: PriceKrw,
        send_generation: Option<u64>,
    ) -> VenueFuture<'a, VenueOrderDetail> {
        Box::pin(async move {
            self.knobs.submit_attempts.fetch_add(1, Ordering::SeqCst);
            let detail = self
                .inner
                .submit_order(request, decision_mark, send_generation)
                .await?;
            if self.knobs.drop_submit_response.load(Ordering::SeqCst) {
                return Err(VenueClientError::Network(
                    "simulated network connection reset on submit".into(),
                ));
            }
            Ok(detail)
        })
    }

    fn order_by_identifier<'a>(
        &'a self,
        identifier: &'a AutomationOrderIdentifier,
    ) -> VenueFuture<'a, Option<VenueOrderDetail>> {
        Box::pin(async move {
            let index = self.knobs.lookup_attempts.fetch_add(1, Ordering::SeqCst);
            if index < self.knobs.missing_lookups.load(Ordering::SeqCst) {
                return Ok(None);
            }
            self.inner.order_by_identifier(identifier).await
        })
    }

    fn cancel_order<'a>(&'a self, uuid: &'a str) -> VenueFuture<'a, VenueOrderDetail> {
        Box::pin(async move {
            self.knobs.cancel_attempts.fetch_add(1, Ordering::SeqCst);
            self.inner.cancel_order(uuid).await
        })
    }
}
