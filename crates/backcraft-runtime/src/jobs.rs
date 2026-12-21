//! Durable SQLite queue, one owned runner, and explicit cancellation acknowledgements.

mod automation_service;
mod build_identity;
mod collection_reason;
mod coordinator;
mod market_microstructure;
#[cfg(any(test, feature = "test-support"))]
mod mock_venue;
mod operations_dashboard;
mod pnl_waveform;
mod portfolio_overview;
mod realtime_runtime;
mod research_control;
mod review_control;
mod session_chart;
mod shadow;

pub use automation_service::AccountReadReceipt;
pub use build_identity::install_build_identity;

const AUTOMATION_REVIEW_WORK_CAPACITY: usize = 2;
const MAX_LIVE_MARKET_RULES_CACHE: usize = 64;

#[derive(Clone)]
pub(super) enum LiveMarketRulesState {
    Verified(Box<backcraft_engine::automation::VerifiedMarketRules>),
    Invalidated { observed_at_utc: UtcTimestamp },
}

#[derive(Clone)]
struct LiveMarketRulesCacheEntry {
    state: Option<LiveMarketRulesState>,
    last_attempt_at: UtcTimestamp,
}

use crate::contracts::{
    AccountMark, AdmissionStatus, ArtifactId, AttemptId, AttemptState, ContentHash,
    DatasetSnapshot, DatasetStatus, ENGINE_VERSION, EvidenceSnapshot, FailureRecord, FillRecord,
    INDICATOR_VERSION, JobAttempt, JobControl, JobId, JobOutput, JobPayload, JobProgress,
    JobRecord, JobStatus, JobSubmission, LabError, MAX_RUN_EVENTS, MarketDataOrigin,
    ModelAdmission, ModelLedger, ModelStatus, OrderRecord, ProgressCountUnit, ROUNDING_VERSION,
    RealtimeStatus, ResolvedPlan, RunBundle, RunHeader, RunId, RunManifest, RunRequest,
    SCHEMA_VERSION, SignalRecord, UtcTimestamp, ValidationStatus,
};
use crate::control_services::TradingControlService;
use backcraft_engine::automation::{AutomationDueSessionCursor, VenueAdapter};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_storage::storage::{AttemptPublication, ModelFactBatch, RootReservation};
use backcraft_upbit::upbit::client::UpbitPrivateClient;
use backcraft_upbit::upbit::control::ExchangeReadMode;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use backcraft_upbit::upbit::risk::{RiskConfig, RiskGuard, RiskGuardController};
#[cfg(any(test, feature = "test-support"))]
use mock_venue::PersistentMockVenue;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

#[derive(Clone)]
pub struct JobService {
    inner: Arc<Inner>,
}
#[derive(Clone, Copy)]
enum CancellationAuthority {
    Client,
    RuntimeOwner,
}

struct ActiveGuard<'a> {
    inner: &'a Inner,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.active.lock() {
            *guard = None;
        }
    }
}

struct StopOnDrop(CancellationToken);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct Inner {
    database: DatabaseHandle,
    upbit: UpbitClient,
    public_market_feed: Option<crate::realtime::PublicMarketFeed>,
    automation_live_venue: UpbitPrivateClient,
    #[cfg(any(test, feature = "test-support"))]
    automation_mock_venue: PersistentMockVenue,
    risk_guard: RiskGuard,
    automation_due_cursor: Mutex<Option<AutomationDueSessionCursor>>,
    live_market_rules: Mutex<
        std::collections::BTreeMap<(String, crate::contracts::MarketId), LiveMarketRulesCacheEntry>,
    >,
    market_catalog_cache: Mutex<Option<market_microstructure::CachedMarketCatalog>>,
    market_catalog_refresh_gate: tokio::sync::Mutex<()>,
    /// When each account identity last took an owner-requested venue read.
    account_read_claims: Mutex<std::collections::BTreeMap<String, std::time::Instant>>,
    instrument_rule_cache: Mutex<
        std::collections::BTreeMap<
            crate::contracts::MarketId,
            (crate::contracts::UpbitInstrumentRule, std::time::Instant),
        >,
    >,
    #[cfg(any(test, feature = "test-support"))]
    automation_mock_venue_override: Option<Arc<dyn VenueAdapter>>,
    #[cfg(any(test, feature = "test-support"))]
    automation_live_venue_override: Option<Arc<dyn VenueAdapter>>,
    #[cfg(any(test, feature = "test-support"))]
    seeded_orderbooks: Mutex<
        std::collections::BTreeMap<crate::contracts::MarketId, crate::contracts::OrderbookSnapshot>,
    >,
    #[cfg(any(test, feature = "test-support"))]
    seeded_market_catalog:
        Mutex<Option<(Vec<crate::contracts::UpbitKrwMarketEntry>, UtcTimestamp)>>,
    #[cfg(any(test, feature = "test-support"))]
    seeded_instrument_rules: Mutex<
        std::collections::BTreeMap<
            crate::contracts::MarketId,
            crate::contracts::UpbitInstrumentRule,
        >,
    >,
    root: PathBuf,
    revision: Option<String>,
    build_identity: &'static backcraft_reporting::reporting::BuildIdentity,
    wake: Notify,
    realtime_status: tokio::sync::watch::Sender<RealtimeStatus>,
    private_restart_tx: mpsc::Sender<PrivateRealtimeRestartRequest>,
    private_restart_admission: Arc<Semaphore>,
    stop: CancellationToken,
    admitting: AtomicBool,
    admission_gate: Arc<tokio::sync::Mutex<()>>,
    automation_review_budget: Arc<tokio::sync::Semaphore>,
    runner_available: AtomicBool,
    active: Mutex<Option<(JobId, CancellationToken)>>,
}

struct PrivateRealtimeRestartRequest {
    acknowledgement: oneshot::Sender<Result<(), LabError>>,
    _admission: OwnedSemaphorePermit,
}

fn new_realtime_status_channel() -> tokio::sync::watch::Sender<RealtimeStatus> {
    realtime_runtime::status_channel()
}

fn insert_live_market_rules_entry(
    cache: &mut std::collections::BTreeMap<
        (String, crate::contracts::MarketId),
        LiveMarketRulesCacheEntry,
    >,
    key: (String, crate::contracts::MarketId),
    entry: LiveMarketRulesCacheEntry,
) {
    if !cache.contains_key(&key)
        && cache.len() >= MAX_LIVE_MARKET_RULES_CACHE
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, existing)| existing.last_attempt_at)
            .map(|(existing_key, _)| existing_key.clone())
    {
        cache.remove(&oldest);
    }
    cache.insert(key, entry);
}

/// Point-in-time runtime ownership and persisted queue counts.
#[derive(Debug, serde::Serialize)]
pub struct JobServiceStatus {
    pub admission_open: bool,
    pub runner_available: bool,
    pub active_job_id: Option<JobId>,
    pub queued_attempts: u32,
    pub running_attempts: u32,
    pub compute_inflight_limit: u32,
    pub durable_queue_limit: u32,
}

struct PreparedOutcome {
    output: JobOutput,
    status: JobStatus,
    publication: AttemptPublication,
    reservation: Option<RootReservation>,
}

pub struct JobRuntime {
    service: JobService,
    runner: JoinHandle<Result<(), LabError>>,
}

impl JobRuntime {
    /// Recover interrupted attempts, then start the sole process-owned job runner.
    /// # Errors
    /// Reports persisted-state or storage-owner failures.
    pub async fn start(
        database: DatabaseHandle,
        upbit: UpbitClient,
        root: PathBuf,
        revision: Option<String>,
    ) -> Result<Self, LabError> {
        Self::start_with_venue(
            database,
            upbit,
            UpbitPrivateClient::new_mock(),
            root,
            revision,
        )
        .await
    }

    /// Start the joined `JobRuntime` with the selected private venue adapter.
    /// The adapter's real POST/DELETE implementation remains independently hard-gated.
    /// # Errors
    /// Reports durable recovery, mock venue seed, storage, or runtime admission failures.
    pub async fn start_with_venue(
        database: DatabaseHandle,
        upbit: UpbitClient,
        automation_live_venue: UpbitPrivateClient,
        root: PathBuf,
        revision: Option<String>,
    ) -> Result<Self, LabError> {
        // No control service shares this guard; its controller is used only
        // for the start-up readback below, so nothing else can latch it.
        let (_risk_guard, risk_control) = RiskGuard::new(RiskConfig::default());
        Self::start_with_venue_and_risk_control(
            database,
            upbit,
            automation_live_venue,
            Arc::new(risk_control),
            root,
            revision,
        )
        .await
    }

    /// Start the joined runtime using the same process-local safety latch as
    /// the exchange control service. The controller restores the latch from
    /// durable state once at start; the runtime keeps only the shared guard.
    /// # Errors
    /// Reports durable recovery, mock venue seed, storage, or runtime admission failures.
    pub async fn start_with_venue_and_risk_control(
        database: DatabaseHandle,
        upbit: UpbitClient,
        automation_live_venue: UpbitPrivateClient,
        risk_control: Arc<RiskGuardController>,
        root: PathBuf,
        revision: Option<String>,
    ) -> Result<Self, LabError> {
        #[cfg(any(test, feature = "test-support"))]
        let feed_config = None;
        #[cfg(not(any(test, feature = "test-support")))]
        let feed_config = Some(crate::realtime::PublicMarketFeedConfig::upbit_production()?);
        Self::start_with_market_feed_config(
            database,
            upbit,
            automation_live_venue,
            risk_control,
            root,
            revision,
            feed_config,
        )
        .await
    }

    /// Test-only entrypoint that keeps the runtime owner and coordinator in
    /// place while pointing the public feed at a validated loopback fixture.
    #[cfg(test)]
    pub(crate) async fn start_with_test_market_feed_config(
        database: DatabaseHandle,
        upbit: UpbitClient,
        automation_live_venue: UpbitPrivateClient,
        risk_control: Arc<RiskGuardController>,
        root: PathBuf,
        revision: Option<String>,
        feed_config: crate::realtime::PublicMarketFeedConfig,
    ) -> Result<Self, LabError> {
        Self::start_with_market_feed_config(
            database,
            upbit,
            automation_live_venue,
            risk_control,
            root,
            revision,
            Some(feed_config),
        )
        .await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "startup seeds MOCK, fences restart recovery, builds the owned service and joins both runtime tasks"
    )]
    async fn start_with_market_feed_config(
        database: DatabaseHandle,
        upbit: UpbitClient,
        automation_live_venue: UpbitPrivateClient,
        risk_control: Arc<RiskGuardController>,
        root: PathBuf,
        revision: Option<String>,
        feed_config: Option<crate::realtime::PublicMarketFeedConfig>,
    ) -> Result<Self, LabError> {
        let build_identity = build_identity::build_identity()?;
        let risk_guard = risk_control.guard().clone();
        let (private_restart_tx, private_restart_requests) = mpsc::channel(1);
        let private_restart_admission = Arc::new(Semaphore::new(1));
        let exchange_read_mode = if automation_live_venue.is_live() {
            ExchangeReadMode::LiveRead
        } else {
            ExchangeReadMode::Mock
        };
        // OAuth owner-consent is process-local. Fence any durable LIVE control
        // grant before the coordinator can recover or admit automation work.
        TradingControlService::production(database.clone(), risk_control, exchange_read_mode)
            .synchronize_from_storage()
            .await?;
        #[cfg(any(test, feature = "test-support"))]
        let automation_mock_venue = PersistentMockVenue::new(database.clone());
        // Seed idempotently without snapshotting: a prior process may have a
        // committed MOCK venue fill whose durable order is still UNKNOWN. The
        // coordinator must GET its identifier and book the fill before the
        // next account snapshot is validated against the ledger.
        #[cfg(any(test, feature = "test-support"))]
        {
            let mock_seed_at = UtcTimestamp::now();
            database
                .call("seed_automation_mock_venue", move |store| {
                    store.automation_seed_mock_venue(mock_seed_at)
                })
                .await?;
        }
        database
            .call("recover_interrupted", |store| {
                store.recover_interrupted(UtcTimestamp::now())
            })
            .await?;
        let mut service = JobService {
            inner: Arc::new(Inner {
                database,
                upbit,
                public_market_feed: None,
                automation_live_venue,
                #[cfg(any(test, feature = "test-support"))]
                automation_mock_venue,
                risk_guard,
                automation_due_cursor: Mutex::new(None),
                live_market_rules: Mutex::new(std::collections::BTreeMap::new()),
                market_catalog_cache: Mutex::new(None),
                market_catalog_refresh_gate: tokio::sync::Mutex::new(()),
                account_read_claims: Mutex::new(std::collections::BTreeMap::new()),
                instrument_rule_cache: Mutex::new(std::collections::BTreeMap::new()),
                #[cfg(any(test, feature = "test-support"))]
                automation_mock_venue_override: None,
                #[cfg(any(test, feature = "test-support"))]
                automation_live_venue_override: None,
                #[cfg(any(test, feature = "test-support"))]
                seeded_orderbooks: Mutex::new(std::collections::BTreeMap::new()),
                #[cfg(any(test, feature = "test-support"))]
                seeded_market_catalog: Mutex::new(None),
                #[cfg(any(test, feature = "test-support"))]
                seeded_instrument_rules: Mutex::new(std::collections::BTreeMap::new()),
                root,
                revision,
                build_identity,
                wake: Notify::new(),
                realtime_status: new_realtime_status_channel(),
                private_restart_tx,
                private_restart_admission,
                stop: CancellationToken::new(),
                admitting: AtomicBool::new(true),
                admission_gate: Arc::new(tokio::sync::Mutex::new(())),
                automation_review_budget: Arc::new(tokio::sync::Semaphore::new(
                    AUTOMATION_REVIEW_WORK_CAPACITY,
                )),
                runner_available: AtomicBool::new(true),
                active: Mutex::new(None),
            }),
        };
        service.recover_pending_automation_requests().await?;
        // A durable user Pause/Stop may have been committed before the previous
        // process crashed. Apply those exact CAS commands against their original
        // sequence before the internal restart fence advances any RUNNING row.
        // Otherwise the fence would invalidate the user's intent and a later
        // start could resume the session with its RESERVED orders still eligible.
        service
            .inner
            .database
            .call("automation_restart_reconciliation", |store| {
                store.automation_require_restart_reconciliation(UtcTimestamp::now())
            })
            .await?;
        let (public_market_feed, market_owner) = match feed_config {
            Some(config) => {
                let (feed, owner) = realtime_runtime::start_public_feed(
                    service.inner.upbit.clone(),
                    service.inner.database.clone(),
                    config,
                )?;
                (Some(feed), Some(owner))
            }
            None => (None, None),
        };
        let Some(inner) = Arc::get_mut(&mut service.inner) else {
            if let Some(owner) = market_owner {
                let _joined = owner.shutdown().await;
            }
            return Err(LabError::Internal(
                "job service was cloned before realtime startup".into(),
            ));
        };
        inner.public_market_feed = public_market_feed;
        let private_channels =
            match realtime_runtime::private_channels(&service.inner.automation_live_venue) {
                Ok(channels) => channels,
                Err(error) => {
                    if let Some(owner) = market_owner {
                        let _joined = owner.shutdown().await;
                    }
                    return Err(error);
                }
            };
        let (private_producer, private_consumer) = match private_channels {
            Some((producer, consumer)) => (Some(producer), Some(consumer)),
            None => (None, None),
        };
        let private_stop = private_producer
            .as_ref()
            .map(|_| service.inner.stop.child_token());
        let private_task =
            private_producer
                .as_ref()
                .zip(private_stop.as_ref())
                .map(|(producer, stop)| {
                    realtime_runtime::spawn_private_stream(
                        service.inner.automation_live_venue.clone(),
                        stop.clone(),
                        producer.clone(),
                    )
                });
        realtime_runtime::publish_status_if_changed(&service);
        let owned_realtime = realtime_runtime::OwnedRealtimeRuntime {
            market_owner,
            private_consumer,
            private_producer,
            private_stop,
            private_task,
            private_restart_requests,
        };
        let runtime_service = service.clone();
        let runner = tokio::spawn(async move {
            let _stop_guard = StopOnDrop(runtime_service.inner.stop.clone());
            realtime_runtime::run_owned_runtime(runtime_service, owned_realtime).await
        });
        Ok(Self { service, runner })
    }
    #[must_use]
    pub fn service(&self) -> JobService {
        self.service.clone()
    }
    /// Stop submissions, cancel active work cooperatively, and join the runner.
    /// Queued work remains durably queued for the next explicit server start.
    /// # Errors
    /// Reports worker failures/panics; this never treats an abort as cancellation proof.
    pub async fn shutdown(self) -> Result<(), LabError> {
        self.service.inner.admitting.store(false, Ordering::Release);
        {
            let _admitted = self.service.inner.admission_gate.lock().await;
        }
        self.service.inner.stop.cancel();
        let active = match self.service.inner.active.lock() {
            Ok(mut guard) => Ok(guard.take()),
            Err(_) => Err(LabError::Internal("job control lock poisoned".into())),
        };
        let cancellation = match active {
            Ok(Some((job_id, token))) => {
                let persisted = self
                    .service
                    .persist_cancel(job_id, CancellationAuthority::RuntimeOwner)
                    .await;
                if persisted.is_ok() {
                    token.cancel();
                }
                persisted.map(|_| ())
            }
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        let mut runner = self.runner;
        // A started blocking computation cannot safely be aborted. On deadline,
        // report failed graceful shutdown, retain ownership, and finish joining.
        let (joined, timed_out) = if let Ok(result) =
            tokio::time::timeout(std::time::Duration::from_secs(30), &mut runner).await
        {
            (result, false)
        } else {
            tracing::error!(
                target: crate::log_target::JOBS,
                event = "job_shutdown_timeout",
                outcome = "JOINING_BEFORE_FAILURE"
            );
            (runner.await, true)
        };
        if let Ok(mut guard) = self.service.inner.active.lock() {
            *guard = None;
        }
        joined.map_err(|_| LabError::Internal("job runner panicked".into()))??;
        cancellation?;
        if timed_out {
            return Err(LabError::ResourceLimit(
                "job shutdown exceeded 30 seconds; owner joined".into(),
            ));
        }
        Ok(())
    }
}

impl JobService {
    /// Current secret-free market/private connection health snapshot.
    #[must_use]
    pub fn realtime_status(&self) -> RealtimeStatus {
        realtime_runtime::status_snapshot(self)
    }

    /// Restart only the owner-supervised private account WebSocket.
    ///
    /// The acknowledgement means the owner accepted and started a new stream
    /// generation. `realtime_status` reports when its REST baseline is ready.
    /// # Errors
    /// Rejects MOCK feeds, shutdown runtimes, and concurrent restart requests.
    /// The owner rejects a restart within 15 seconds of the last accepted one
    /// with `RateLimited` carrying `retry_after_ms`.
    pub async fn restart_private_realtime(&self) -> Result<(), LabError> {
        if !self.inner.automation_live_venue.is_live() {
            return Err(LabError::BlockedEvidence(
                "private account WebSocket requires a configured LIVE account".into(),
            ));
        }
        if !self.inner.admitting.load(Ordering::Acquire) || self.inner.stop.is_cancelled() {
            return Err(LabError::Cancelled(
                "private account WebSocket owner is stopping".into(),
            ));
        }
        let admission = self
            .inner
            .private_restart_admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| {
                LabError::Conflict("private account WebSocket restart is already pending".into())
            })?;
        let (acknowledgement, accepted) = oneshot::channel();
        self.inner
            .private_restart_tx
            .try_send(PrivateRealtimeRestartRequest {
                acknowledgement,
                _admission: admission,
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => LabError::ResourceLimit(
                    "private account WebSocket restart queue is full".into(),
                ),
                mpsc::error::TrySendError::Closed(_) => LabError::NetworkUnavailable(
                    "private account WebSocket owner is unavailable".into(),
                ),
            })?;
        accepted.await.map_err(|_| {
            LabError::NetworkUnavailable(
                "private account WebSocket owner stopped before accepting the restart".into(),
            )
        })?
    }

    /// Subscribe to coalesced connection-health transitions.
    #[must_use]
    pub fn subscribe_realtime_status(&self) -> tokio::sync::watch::Receiver<RealtimeStatus> {
        self.inner.realtime_status.subscribe()
    }

    /// Cancellation token that fires when the owned `JobRuntime` stops.
    #[must_use]
    pub fn stopped(&self) -> CancellationToken {
        self.inner.stop.child_token()
    }

    pub(super) fn live_execution_policy(&self) -> LiveExecutionPolicy {
        self.inner.automation_live_venue.live_execution_policy()
    }

    pub(super) fn live_market_rules_state(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
    ) -> Option<LiveMarketRulesState> {
        let guard = self.inner.live_market_rules.lock().ok()?;
        guard
            .get(&(account_identity.to_owned(), market.clone()))
            .and_then(|entry| entry.state.clone())
    }

    pub(super) fn record_live_market_rules(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        rules: backcraft_engine::automation::VerifiedMarketRules,
    ) {
        let Ok(mut guard) = self.inner.live_market_rules.lock() else {
            return;
        };
        let observed_at = rules.observed_at_utc;
        insert_live_market_rules_entry(
            &mut guard,
            (account_identity.to_owned(), market.clone()),
            LiveMarketRulesCacheEntry {
                state: Some(LiveMarketRulesState::Verified(Box::new(rules))),
                last_attempt_at: observed_at,
            },
        );
    }

    pub(super) fn invalidate_live_market_rules(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        observed_at_utc: UtcTimestamp,
    ) {
        let Ok(mut guard) = self.inner.live_market_rules.lock() else {
            return;
        };
        insert_live_market_rules_entry(
            &mut guard,
            (account_identity.to_owned(), market.clone()),
            LiveMarketRulesCacheEntry {
                state: Some(LiveMarketRulesState::Invalidated { observed_at_utc }),
                last_attempt_at: observed_at_utc,
            },
        );
    }

    pub(super) fn record_live_market_rules_attempt(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        attempted_at: UtcTimestamp,
    ) {
        let Ok(mut guard) = self.inner.live_market_rules.lock() else {
            return;
        };
        let key = (account_identity.to_owned(), market.clone());
        if let Some(entry) = guard.get_mut(&key) {
            entry.last_attempt_at = attempted_at;
        } else {
            insert_live_market_rules_entry(
                &mut guard,
                key,
                LiveMarketRulesCacheEntry {
                    state: None,
                    last_attempt_at: attempted_at,
                },
            );
        }
    }

    pub(super) fn should_refresh_live_market_rules(
        &self,
        account_identity: &str,
        market: &crate::contracts::MarketId,
        max_balance_age_seconds: u32,
        now: UtcTimestamp,
    ) -> bool {
        let Ok(guard) = self.inner.live_market_rules.lock() else {
            return false;
        };
        let Some(entry) = guard.get(&(account_identity.to_owned(), market.clone())) else {
            return true;
        };
        let refresh_after = i64::from(max_balance_age_seconds / 2).max(1);
        let retry_cooldown = (refresh_after / 2).clamp(1, 10);
        if entry.last_attempt_at <= now
            && (now.0 - entry.last_attempt_at.0).num_seconds() < retry_cooldown
        {
            return false;
        }
        match &entry.state {
            Some(LiveMarketRulesState::Verified(rules)) => {
                rules.observed_at_utc > now
                    || (now.0 - rules.observed_at_utc.0).num_seconds() >= refresh_after
            }
            Some(LiveMarketRulesState::Invalidated { .. }) | None => true,
        }
    }

    pub(super) fn automation_venue(
        &self,
        mode: crate::contracts::AutomationSessionMode,
    ) -> &dyn VenueAdapter {
        #[cfg(any(test, feature = "test-support"))]
        match mode {
            crate::contracts::AutomationSessionMode::Mock => {
                if let Some(venue) = self.inner.automation_mock_venue_override.as_deref() {
                    return venue;
                }
                &self.inner.automation_mock_venue
            }
            crate::contracts::AutomationSessionMode::Live => {
                if let Some(venue) = self.inner.automation_live_venue_override.as_deref() {
                    return venue;
                }
                &self.inner.automation_live_venue
            }
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            // Production compiles without PersistentMockVenue; returning the live
            // adapter ensures `verify_venue_mode` rejects any MOCK session fail-closed.
            let _ = mode;
            &self.inner.automation_live_venue
        }
    }
}

impl JobService {
    /// Read durable queue counts and current process ownership without returning job payloads.
    /// # Errors
    /// Reports storage or ownership-lock failure.
    pub async fn status(&self) -> Result<JobServiceStatus, LabError> {
        let queue = self
            .inner
            .database
            .call("job_queue_status", |store| store.job_queue_status())
            .await?;
        let mut active_guard = self
            .inner
            .active
            .lock()
            .map_err(|_| LabError::Internal("job control lock poisoned".into()))?;
        let active_job_id = match active_guard.as_ref() {
            Some((id, _)) if queue.running_attempts == 0 => {
                *active_guard = None;
                None
            }
            Some((id, _)) => Some(id.clone()),
            None => None,
        };
        Ok(JobServiceStatus {
            admission_open: self.inner.admitting.load(Ordering::Acquire),
            runner_available: self.inner.runner_available.load(Ordering::Acquire),
            active_job_id,
            queued_attempts: queue.queued_attempts,
            running_attempts: queue.running_attempts,
            compute_inflight_limit: 1,
            durable_queue_limit: 8,
        })
    }

    /// Enqueue a bounded idempotent request without awaiting computation.
    /// # Errors
    /// Rejects invalid/conflicting inputs, full queues or shutdown admission.
    pub async fn submit(&self, submission: JobSubmission) -> Result<JobRecord, LabError> {
        if !self.inner.admitting.load(Ordering::Acquire) {
            return Err(LabError::ResourceLimit("job submission stopped".into()));
        }
        match &submission.payload {
            JobPayload::Collect { request } => {
                request.validate(UtcTimestamp::now())?;
                if request.request_id != submission.request_id {
                    return Err(LabError::InvalidConfig(
                        "collection request identity mismatch".into(),
                    ));
                }
            }
            JobPayload::Backtest { request } => {
                if request.request_id != submission.request_id {
                    return Err(LabError::InvalidConfig(
                        "backtest request identity mismatch".into(),
                    ));
                }
                let id = request.plan_id.clone();
                let plan = self
                    .inner
                    .database
                    .call("admit_backtest", move |store| store.load_plan(&id))
                    .await?
                    .ok_or_else(|| LabError::InvalidConfig("unknown frozen plan".into()))?;
                if plan.resolved.input_digest != request.input_digest {
                    return Err(LabError::InputHashMismatch(
                        "submitted plan digest mismatch".into(),
                    ));
                }
                if let Some(split_at) = request.split_at_utc {
                    backcraft_engine::engine::validate_split(&plan.resolved, split_at)?;
                }
            }
            JobPayload::PortfolioBacktest { request } => {
                request.portfolio.validate()?;
                if let Some(regime) = &request.regime {
                    regime.validate()?;
                }
                if request.request_id != submission.request_id {
                    return Err(LabError::InvalidConfig(
                        "portfolio request identity mismatch".into(),
                    ));
                }
                let id = request.plan_id.clone();
                let plan = self
                    .inner
                    .database
                    .call("admit_portfolio", move |store| store.load_plan(&id))
                    .await?
                    .ok_or_else(|| LabError::InvalidConfig("unknown frozen plan".into()))?;
                if plan.resolved.input_digest != request.input_digest {
                    return Err(LabError::InputHashMismatch(
                        "submitted plan digest mismatch".into(),
                    ));
                }
                if let Some(split_at) = request.split_at_utc {
                    backcraft_research::portfolio::validate_split(&plan.resolved, split_at)?;
                }
            }
            JobPayload::Export { .. } | JobPayload::Verify { .. } => {}
        }
        let job = self
            .admitted("submit_job", move |store| {
                // Mutating submissions refuse under hard storage pressure;
                // soft pressure is allowed and only logged.
                store.enforce_storage_pressure()?;
                store.submit_job(&submission, UtcTimestamp::now())
            })
            .await?;
        self.inner.wake.notify_one();
        tracing::info!(target: crate::log_target::JOBS, event = "job_submitted", job_id = %job.id, attempts = job.attempts.len());
        Ok(job)
    }

    /// Query or explicitly cancel/retry one durable job.
    /// # Errors
    /// Reports unknown IDs, conflicts or storage failures.
    pub async fn control(&self, control: JobControl) -> Result<JobRecord, LabError> {
        match control {
            JobControl::Get { job_id } => self.get(job_id).await,
            JobControl::Cancel { job_id } => {
                let job = self
                    .persist_cancel(job_id.clone(), CancellationAuthority::Client)
                    .await?;
                let mut active = self
                    .inner
                    .active
                    .lock()
                    .map_err(|_| LabError::Internal("job control lock poisoned".into()))?;
                if let Some((active_id, token)) = active.as_ref().filter(|(id, _)| id == &job_id) {
                    tracing::info!(target: crate::log_target::JOBS, event = "job_cancel_requested", job_id = %active_id);
                    token.cancel();
                }
                if job.attempts.last().is_some_and(|a| a.state.is_terminal())
                    && active.as_ref().is_some_and(|(id, _)| id == &job_id)
                {
                    *active = None;
                }
                Ok(job)
            }
            JobControl::Retry { job_id } => {
                if !self.inner.admitting.load(Ordering::Acquire) {
                    return Err(LabError::ResourceLimit("job retry stopped".into()));
                }
                let job = self
                    .admitted("retry_job", move |store| {
                        store.retry_job(&job_id, UtcTimestamp::now())
                    })
                    .await?;
                self.inner.wake.notify_one();
                Ok(job)
            }
        }
    }

    async fn persist_cancel(
        &self,
        job_id: JobId,
        authority: CancellationAuthority,
    ) -> Result<JobRecord, LabError> {
        let id = job_id.clone();
        match self
            .inner
            .database
            .call("cancel_job", move |store| match authority {
                CancellationAuthority::Client => store.request_cancel(&id, UtcTimestamp::now()),
                CancellationAuthority::RuntimeOwner => {
                    store.request_cancel_owned(&id, UtcTimestamp::now())
                }
            })
            .await
        {
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let job = self.get(job_id).await?;
                let confirmed = job.attempts.last().is_some_and(|attempt| {
                    attempt.state.is_terminal()
                        || matches!(
                            attempt.state,
                            AttemptState::Running {
                                cancel_requested_at: Some(_),
                                ..
                            }
                        )
                });
                if confirmed { Ok(job) } else { Err(error) }
            }
            result => result,
        }
    }

    async fn get(&self, id: JobId) -> Result<JobRecord, LabError> {
        self.inner
            .database
            .call("get_job", move |store| store.get_job(&id))
            .await?
            .ok_or_else(|| LabError::InvalidConfig("unknown job ID".into()))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one owned claim, execute, cancellation reconciliation and terminal publication loop"
    )]
    async fn run(self) -> Result<(), LabError> {
        let mut poll = tokio::time::interval(std::time::Duration::from_secs(1));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Published runs whose ledger a stopped or refused seal left DETAIL or
        // SEALED are finished by the re-seal pass. It runs only when a claim
        // finds no job (first at start-up, then after each job), and yields
        // to any job that arrives; see `reseal_while_idle`.
        let mut ledger_resealer = backcraft_storage::storage::LedgerResealer::default();
        let mut reseal_when_idle = true;
        loop {
            if self.inner.stop.is_cancelled() {
                break;
            }
            let attempt = match self
                .inner
                .database
                .call("claim_next", |store| store.claim_next(UtcTimestamp::now()))
                .await
            {
                Ok(attempt) => attempt,
                Err(error) if backcraft_storage::storage::owner::is_command_queue_full(&error) => {
                    tracing::warn!(target: crate::log_target::JOBS, event = "job_claim_deferred_queue_full", error = %error);
                    None
                }
                Err(error) => return Err(error),
            };
            let Some(attempt) = attempt else {
                if std::mem::take(&mut reseal_when_idle) {
                    reseal_when_idle = self.reseal_while_idle(&mut ledger_resealer).await;
                    continue;
                }
                tokio::select! { () = self.inner.stop.cancelled() => break, () = self.inner.wake.notified() => {}, _tick = poll.tick() => {} }
                continue;
            };
            reseal_when_idle = true;
            let cancellation = CancellationToken::new();
            *self
                .inner
                .active
                .lock()
                .map_err(|_| LabError::Internal("job control lock poisoned".into()))? =
                Some((attempt.job_id.clone(), cancellation.clone()));
            let active_guard = ActiveGuard { inner: &self.inner };
            // Active token is installed BEFORE re-reading persisted cancellation,
            // closing the claim/cancel race without losing a durable request.
            let job = self.get(attempt.job_id.clone()).await?;
            if self.inner.stop.is_cancelled() {
                let id = job.id.clone();
                self.inner
                    .database
                    .call("cancel_claim_during_shutdown", move |store| {
                        store.request_cancel_owned(&id, UtcTimestamp::now())
                    })
                    .await?;
                cancellation.cancel();
            } else if job.attempts.last().is_some_and(|attempt| {
                matches!(
                    attempt.state,
                    AttemptState::Running {
                        cancel_requested_at: Some(_),
                        ..
                    }
                )
            }) {
                cancellation.cancel();
            }
            let span = tracing::info_span!(target: crate::log_target::JOBS, "job_attempt", job_id = %job.id, attempt_id = %attempt.id);
            let result = self
                .execute(&job, &attempt, &cancellation)
                .instrument(span)
                .await;
            let ended_at = UtcTimestamp::now();
            let (terminal, publication, _reservation) = match result {
                Ok(prepared) => {
                    let mut terminal = terminal_state(prepared.output, prepared.status, ended_at);
                    if let (
                        AttemptState::Blocked { reason, .. },
                        AttemptPublication::Dataset(dataset),
                    ) = (&mut terminal, &prepared.publication)
                    {
                        *reason = collection_reason::collection_blocked_reason(
                            &dataset.manifest.request,
                            &dataset.manifest.quality_issues,
                        );
                    }
                    (terminal, prepared.publication, prepared.reservation)
                }
                Err(LabError::Cancelled(message)) => (
                    AttemptState::Cancelled {
                        ended_at,
                        reason: message,
                    },
                    AttemptPublication::None,
                    None,
                ),
                Err(error) => (
                    AttemptState::Failed {
                        ended_at,
                        error: failure_record(&error),
                    },
                    AttemptPublication::None,
                    None,
                ),
            };
            let sealed_run_id = match &publication {
                AttemptPublication::Run { run_id, .. } => Some(run_id.clone()),
                _ => None,
            };
            let expected_terminal = ContentHash::of_value(&terminal)?;
            let id = attempt.id.clone();
            let finished = self
                .inner
                .database
                .call("finish_attempt", move |store| {
                    store.publish_attempt(&id, terminal, publication)
                })
                .await;
            let finished_ok = match finished {
                Ok(()) => true,
                Err(error) => {
                    let refreshed = self.get(job.id.clone()).await?;
                    let published = refreshed
                        .attempts
                        .last()
                        .filter(|record| record.id == attempt.id && record.state.is_terminal())
                        .map(|record| ContentHash::of_value(&record.state))
                        .transpose()?;
                    if published.as_ref() == Some(&expected_terminal) {
                        tracing::warn!(target: crate::log_target::JOBS, event = "terminal_publication_reconciled", attempt_id = %attempt.id);
                        true
                    } else if refreshed.attempts.last().is_some_and(|a| {
                        matches!(
                            a.state,
                            AttemptState::Running {
                                cancel_requested_at: Some(_),
                                ..
                            }
                        )
                    }) {
                        let id = attempt.id.clone();
                        self.inner
                            .database
                            .call("acknowledge_cancel", move |store| {
                                store.finish_attempt(
                                    &id,
                                    AttemptState::Cancelled {
                                        ended_at: UtcTimestamp::now(),
                                        reason: "cancellation won terminal publication".into(),
                                    },
                                )
                            })
                            .await?;
                        false
                    } else {
                        let id = attempt.id.clone();
                        let failed_terminal = AttemptState::Failed {
                            ended_at: UtcTimestamp::now(),
                            error: failure_record(&error),
                        };
                        let recorded = self
                            .inner
                            .database
                            .call("finish_failed_attempt", move |store| {
                                match store.finish_attempt(&id, failed_terminal) {
                                    Err(LabError::Cancelled(_)) => store.finish_attempt(
                                        &id,
                                        AttemptState::Cancelled {
                                            ended_at: UtcTimestamp::now(),
                                            reason: "cancellation won failed terminal publication"
                                                .into(),
                                        },
                                    ),
                                    other => other,
                                }
                            })
                            .await;
                        if let Err(record_err) = recorded {
                            tracing::error!(
                                target: crate::log_target::JOBS,
                                event = "failed_attempt_publication_unrecorded",
                                attempt_id = %attempt.id,
                                error = %record_err
                            );
                            return Err(record_err);
                        }
                        false
                    }
                }
            };
            // Seal the run's detailed ledger into content-addressed chunks and
            // compact the SQLite rows. Compression, hashing, chunk files and
            // their verification run off the storage owner; only row reads and
            // the two compare-and-swap commits use it, so reads stay served.
            // A failure or shutdown here never invalidates the completed run:
            // it stays DETAIL or SEALED with its detail rows readable, and the
            // re-seal pass (`reseal_while_idle`) resumes it from that state the
            // next time the runner is idle. A failing seal is retried by that
            // pass after a back-off.
            if let Some(run_id) = sealed_run_id.filter(|_| finished_ok) {
                let sealed = backcraft_storage::storage::seal_and_compact_run_ledger_off_owner(
                    &self.inner.database,
                    &run_id,
                    &self.inner.stop,
                )
                .await;
                match sealed {
                    Ok(stats) => tracing::info!(
                        target: crate::log_target::JOBS,
                        event = "run_ledger_sealed",
                        chunks = stats.chunks,
                        events = stats.events,
                        compressed_bytes = stats.compressed_bytes,
                        uncompressed_bytes = stats.uncompressed_bytes,
                    ),
                    Err(error) => tracing::warn!(
                        target: crate::log_target::JOBS,
                        event = "run_ledger_seal_failed",
                        error = %error,
                        outcome = "run_detail_rows_kept"
                    ),
                }
            }
            let completed_attempt_id = attempt.id.clone();
            self.inner
                .database
                .call("release_terminal_job_inputs", move |store| {
                    store.release_terminal_job_input_hold(&completed_attempt_id)
                })
                .await?;
            drop(active_guard);
            tracing::info!(target: crate::log_target::JOBS, event = "job_attempt_finished", job_id = %job.id, attempt_id = %attempt.id);
        }
        Ok(())
    }

    /// Run one re-seal pass while the runner is idle, interrupting it as soon
    /// as a job is submitted (the wake signal) or the runner stops. The pass
    /// also refuses to start a run while any job attempt is queued, so a
    /// job waits at most for the seal step in progress to reach its next
    /// checkpoint. Returns whether another pass should follow at the next
    /// idle moment.
    async fn reseal_while_idle(
        &self,
        resealer: &mut backcraft_storage::storage::LedgerResealer,
    ) -> bool {
        let interrupt = self.inner.stop.child_token();
        let pass = resealer.run_pass(&self.inner.database, &interrupt);
        tokio::pin!(pass);
        let report = loop {
            tokio::select! {
                report = &mut pass => break report,
                () = self.inner.wake.notified(), if !interrupt.is_cancelled() => {
                    interrupt.cancel();
                }
            }
        };
        // The caller claims right after this returns, so a consumed wake
        // loses no job. A pass that yielded to a queued job is not re-armed:
        // that job's completion re-arms it.
        report.deferred || (report.stopped && !self.inner.stop.is_cancelled())
    }

    async fn execute(
        &self,
        job: &JobRecord,
        attempt: &JobAttempt,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        check_cancel(cancellation)?;
        match &job.payload {
            JobPayload::Collect { request } => {
                let dataset = crate::ingest::prepare_collection(
                    &self.inner.upbit,
                    &self.inner.database,
                    request.clone(),
                    cancellation,
                )
                .await?;
                let status = if dataset.manifest.status == DatasetStatus::Ready {
                    JobStatus::Completed
                } else {
                    JobStatus::Blocked
                };
                Ok(PreparedOutcome {
                    output: JobOutput::Dataset {
                        dataset_id: dataset.manifest.id.clone(),
                    },
                    status,
                    publication: AttemptPublication::Dataset(Box::new(dataset)),
                    reservation: None,
                })
            }
            JobPayload::Backtest { request } => {
                self.backtest(job, attempt, request, cancellation).await
            }
            JobPayload::PortfolioBacktest { request } => {
                self.portfolio_backtest(job, attempt, request, cancellation)
                    .await
            }
            JobPayload::Export { run_id, market } => {
                self.export(
                    run_id,
                    market.as_ref().map(|market| market.base.clone()),
                    cancellation,
                )
                .await
            }
            JobPayload::Verify {
                artifact_id,
                replay,
            } => self.verify(artifact_id, *replay, cancellation).await,
        }
    }

    async fn export(
        &self,
        run_id: &RunId,
        asset: Option<crate::contracts::Asset>,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        let id = run_id.clone();
        let bundle = self
            .inner
            .database
            .call("export_input", move |store| store.load_run_bundle(&id))
            .await?
            .ok_or_else(|| LabError::InvalidConfig("unknown run".into()))?;
        let reservation = self
            .inner
            .database
            .call("reserve_export_capacity", |store| {
                store.reserve_root_bytes(backcraft_storage::storage::MAX_EXPORT_RESERVATION_BYTES)
            })
            .await?;
        let root = self.inner.root.join("exports");
        let result = tokio::task::spawn_blocking(move || {
            backcraft_reporting::reporting::export_run(&bundle, &root, asset)
        })
        .await
        .map_err(|_| LabError::Internal("export worker panicked".into()))??;
        check_cancel(cancellation)?;
        let artifacts = result.into_catalog_artifacts()?;
        let artifact_ids = artifacts
            .iter()
            .map(|artifact| artifact.id.clone())
            .collect();
        Ok(PreparedOutcome {
            output: JobOutput::Artifacts { artifact_ids },
            status: JobStatus::Completed,
            publication: AttemptPublication::Artifacts(artifacts),
            reservation: Some(reservation),
        })
    }

    async fn verify(
        &self,
        artifact_id: &ArtifactId,
        replay: bool,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        let id = artifact_id.clone();
        let path = self
            .inner
            .database
            .call("resolve_artifact", move |store| {
                store.resolve_artifact_path(&id)
            })
            .await?;
        let directory = path
            .parent()
            .ok_or_else(|| LabError::DataCorrupt("artifact has no export parent".into()))?
            .to_path_buf();
        let replay_cancellation = cancellation.clone();
        let build_identity = self.inner.build_identity;
        let report = tokio::task::spawn_blocking(move || {
            let package = backcraft_reporting::reporting::export::read_export_package(&directory)?;
            if replay {
                backcraft_reporting::replay::replay_package_with_cancel(
                    &package,
                    build_identity,
                    &|| replay_cancellation.is_cancelled(),
                )
            } else {
                Ok(package.validation)
            }
        })
        .await
        .map_err(|_| LabError::Internal("verification worker panicked".into()))??;
        check_cancel(cancellation)?;
        if report.status != ValidationStatus::Pass {
            return Err(LabError::AccountingInvariant(report.findings.join("; ")));
        }
        Ok(PreparedOutcome {
            output: JobOutput::Validation {
                report: report.clone(),
            },
            status: JobStatus::Completed,
            publication: AttemptPublication::Validation(report),
            reservation: None,
        })
    }

    /// Execute one shared-capital portfolio run and publish it atomically.
    /// # Errors
    /// Rejects unknown plans, mismatched digests, execution or invariant failures.
    async fn portfolio_backtest(
        &self,
        _job: &JobRecord,
        attempt: &JobAttempt,
        request: &crate::contracts::PortfolioRunRequest,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        let id = request.plan_id.clone();
        let stored = self
            .inner
            .database
            .call("portfolio_plan", move |store| store.load_plan(&id))
            .await?
            .ok_or_else(|| LabError::InvalidConfig("unknown plan".into()))?;
        if stored.resolved.input_digest != request.input_digest {
            return Err(LabError::InputHashMismatch("frozen plan mismatch".into()));
        }
        if let Some(split_at) = request.split_at_utc {
            backcraft_research::portfolio::validate_split(&stored.resolved, split_at)?;
        }
        let (datasets, _evidence) =
            crate::plan_preparation::load_inputs(&self.inner.database, &stored.resolved.spec)
                .await?;
        let run_id = RunId::from_seed(attempt.id.as_str());
        let plan = stored.resolved.clone();
        let spec = request.portfolio.clone();
        let regime = request.regime.clone();
        let split_at = request.split_at_utc;
        let worker_run = run_id.clone();
        let token = cancellation.clone();
        let (ledger, benchmarks) = tokio::task::spawn_blocking(move || {
            let cancelled = || token.is_cancelled();
            let ledger = if let Some(split_at) = split_at {
                backcraft_research::portfolio::run_portfolio_split_continuous(
                    &plan,
                    &datasets,
                    &spec,
                    regime.as_ref(),
                    &worker_run,
                    1,
                    &cancelled,
                    split_at,
                )?
            } else {
                backcraft_research::portfolio::run_portfolio(
                    &plan,
                    &datasets,
                    &spec,
                    regime.as_ref(),
                    &worker_run,
                    1,
                    &cancelled,
                )?
            };
            let benchmarks = backcraft_research::portfolio::portfolio_benchmarks(
                &plan, &datasets, &spec, &ledger,
            )?;
            Ok::<_, LabError>((
                ledger,
                serde_json::to_value(&benchmarks).map_err(|error| {
                    LabError::Internal(format!("benchmark serialization: {error}"))
                })?,
            ))
        })
        .await
        .map_err(|_| LabError::Internal("portfolio worker panicked".into()))??;
        check_cancel(cancellation)?;
        let published = ledger;
        let fill_count = published.fills.len();
        let rejection_count = published.rejections.len();
        let publish_request = crate::contracts::PortfolioRunRequest {
            request_id: request.request_id.clone(),
            plan_id: request.plan_id.clone(),
            input_digest: request.input_digest.clone(),
            portfolio: published.spec.clone(),
            regime: request.regime.clone(),
            split_at_utc: request.split_at_utc,
        };
        self.inner
            .database
            .call("publish_portfolio", move |store| {
                store.publish_portfolio_run(&publish_request, &published, &benchmarks)
            })
            .await?;
        tracing::info!(
            target: crate::log_target::JOBS,
            event = "portfolio_published",
            run_id = %run_id,
            fills = fill_count,
            rejections = rejection_count
        );
        Ok(PreparedOutcome {
            output: JobOutput::Portfolio {
                run_id: run_id.clone(),
            },
            status: JobStatus::Completed,
            publication: AttemptPublication::None,
            reservation: None,
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "ordered model computation and bounded durable publication share one cancellation owner"
    )]
    async fn backtest(
        &self,
        job: &JobRecord,
        attempt: &JobAttempt,
        request: &RunRequest,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        let id = request.plan_id.clone();
        let stored = self
            .inner
            .database
            .call("run_plan", move |store| store.load_plan(&id))
            .await?
            .ok_or_else(|| LabError::InvalidConfig("unknown plan".into()))?;
        if stored.resolved.input_digest != request.input_digest {
            return Err(LabError::InputHashMismatch("frozen plan mismatch".into()));
        }
        if let Some(split_at) = request.split_at_utc {
            backcraft_engine::engine::validate_split(&stored.resolved, split_at)?;
        }
        let (datasets, evidence) =
            crate::plan_preparation::load_inputs(&self.inner.database, &stored.resolved.spec)
                .await?;
        let run_id = RunId::from_seed(attempt.id.as_str());
        let manifest = manifest(
            job,
            attempt,
            run_id.clone(),
            datasets[0].manifest.origin,
            self.inner.revision.clone(),
            self.inner.build_identity,
        )?;
        let header = RunHeader {
            manifest: manifest.clone(),
            plan_id: stored.resolved.id.clone(),
            state: JobStatus::Running,
            last_committed_event_seq: 0,
            semantic_digest: None,
        };
        self.inner
            .database
            .call("begin_run", move |store| store.begin_run(&header))
            .await?;
        let plan = Arc::new(stored.resolved);
        let datasets = Arc::new(datasets);
        let evidence = Arc::new(evidence);
        let prewarm_plan = plan.clone();
        let prewarm_data = datasets.clone();
        let prewarm_token = cancellation.clone();
        let bar_cache = Arc::new(
            tokio::task::spawn_blocking(move || {
                backcraft_engine::policy_engine::PreparedBarCache::prewarm_for_plan(
                    &prewarm_plan,
                    &prewarm_data,
                    &|| prewarm_token.is_cancelled(),
                )
            })
            .await
            .map_err(|_| LabError::Internal("bar prewarm worker panicked".into()))?,
        );
        let mut models = Vec::with_capacity(plan.admissions.len());
        let mut next_seq = 1_u64;
        let mut total_records = 0usize;
        let mut admissions = plan.admissions.iter();
        let mut pending_compute = if let Some(first) = admissions.next() {
            check_cancel(cancellation)?;
            let compute_token = cancellation.child_token();
            let handle = spawn_backtest_model(BacktestComputeJob {
                plan: plan.clone(),
                datasets: datasets.clone(),
                evidence: evidence.clone(),
                bar_cache: bar_cache.clone(),
                run_id: run_id.clone(),
                admission: first.clone(),
                next_seq,
                split_at: request.split_at_utc,
                token: compute_token.clone(),
            });
            Some((compute_token, handle))
        } else {
            None
        };

        while let Some((_token, compute_handle)) = pending_compute.take() {
            let (model, batches) = compute_handle
                .await
                .map_err(|_| LabError::Internal("model worker panicked".into()))??;
            check_cancel(cancellation)?;
            total_records = total_records
                .checked_add(
                    model.signals.len()
                        + model.orders.len()
                        + model.order_events.len()
                        + model.fills.len()
                        + model.account_marks.len()
                        + model.episodes.len(),
                )
                .ok_or_else(|| LabError::ResourceLimit("run records overflow".into()))?;
            if total_records > MAX_RUN_EVENTS {
                return Err(LabError::ResourceLimit("run record budget exceeded".into()));
            }
            next_seq = model
                .last_event_seq
                .checked_add(1)
                .ok_or_else(|| LabError::ResourceLimit("run sequence overflow".into()))?;

            // Compute the next admission concurrently once its deterministic
            // seq_start is known while persisting this model's facts to SQLite.
            if let Some(next_admission) = admissions.next() {
                let compute_token = cancellation.child_token();
                let handle = spawn_backtest_model(BacktestComputeJob {
                    plan: plan.clone(),
                    datasets: datasets.clone(),
                    evidence: evidence.clone(),
                    bar_cache: bar_cache.clone(),
                    run_id: run_id.clone(),
                    admission: next_admission.clone(),
                    next_seq,
                    split_at: request.split_at_utc,
                    token: compute_token.clone(),
                });
                pending_compute = Some((compute_token, handle));
            }

            let persist_result = self
                .persist_backtest_model(&run_id, &attempt.id, model, batches, cancellation)
                .await;
            let model = match persist_result {
                Ok(model) => model,
                Err(error) => {
                    if let Some((compute_token, handle)) = pending_compute.take() {
                        compute_token.cancel();
                        let _joined = handle.await;
                    }
                    return Err(error);
                }
            };
            models.push(model);
        }
        check_cancel(cancellation)?;
        let (digest, report, completed, blocked, count, comparisons) =
            tokio::task::spawn_blocking(move || {
                let mut bundle = RunBundle {
                    manifest,
                    plan: Arc::try_unwrap(plan).map_err(|_| {
                        LabError::Internal("plan worker reference remains after join".into())
                    })?,
                    datasets: Arc::try_unwrap(datasets).map_err(|_| {
                        LabError::Internal("dataset worker reference remains after join".into())
                    })?,
                    evidence: Arc::try_unwrap(evidence).map_err(|_| {
                        LabError::Internal("Evidence worker reference remains after join".into())
                    })?,
                    models,
                    semantic_digest: ContentHash::of_bytes(b"not-published"),
                };
                bundle.semantic_digest = backcraft_reporting::reporting::semantic_digest(&bundle)?;
                let report = backcraft_reporting::reporting::verify_run(&bundle);
                if report.status != ValidationStatus::Pass {
                    return Err(LabError::AccountingInvariant(report.findings.join("; ")));
                }
                let completed = bundle
                    .models
                    .iter()
                    .filter(|m| m.status == ModelStatus::Completed)
                    .count();
                let blocked = bundle.models.len() - completed;
                let count = u64::try_from(bundle.models.len())
                    .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?;
                let causal_digest = backcraft_research::research::causal_input_digest_with_cache(
                    &bundle.plan,
                    &bundle.datasets,
                    bundle.evidence.as_ref(),
                    Some(bar_cache.as_ref()),
                )?;
                let comparisons =
                    backcraft_reporting::reporting::build_comparisons(&bundle, &causal_digest)?;
                Ok((
                    bundle.semantic_digest,
                    report,
                    completed,
                    blocked,
                    count,
                    comparisons,
                ))
            })
            .await
            .map_err(|_| LabError::Internal("verification worker panicked".into()))??;
        check_cancel(cancellation)?;
        let status = if completed == 0 {
            JobStatus::Blocked
        } else if blocked == 0 {
            JobStatus::Completed
        } else {
            JobStatus::Partial
        };
        let output = JobOutput::Run {
            run_id: run_id.clone(),
            completed_models: u64::try_from(completed)
                .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?,
            blocked_models: u64::try_from(blocked)
                .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?,
        };
        Ok(PreparedOutcome {
            output,
            status,
            publication: AttemptPublication::Run {
                run_id,
                semantic_digest: digest,
                expected_models: count,
                validation: report,
                comparisons,
            },
            reservation: None,
        })
    }

    async fn persist_backtest_model(
        &self,
        run_id: &RunId,
        attempt_id: &AttemptId,
        model: ModelLedger,
        batches: Vec<ModelFactBatch>,
        cancellation: &CancellationToken,
    ) -> Result<ModelLedger, LabError> {
        let batch_count = batches.len();
        for (index, batch) in batches.into_iter().enumerate() {
            check_cancel(cancellation)?;
            let run = run_id.clone();
            let model_id = model.model_id.clone();
            let attempt_id = attempt_id.clone();
            // Update durable progress every 8th batch and on each model's final batch.
            let should_update_progress = index + 1 == batch_count || index % 8 == 7;
            self.inner
                .database
                .call("append_facts", move |store| {
                    let seq = store.append_model_facts(&run, &model_id, &batch)?;
                    if should_update_progress {
                        store.update_progress(
                            &attempt_id,
                            &JobProgress {
                                stage: "facts_committed".into(),
                                committed_records: Some(seq),
                                count_unit: Some(ProgressCountUnit::LedgerFacts),
                                last_committed_event_seq: Some(seq),
                            },
                        )?;
                    }
                    Ok(seq)
                })
                .await?;
        }
        check_cancel(cancellation)?;
        let run = run_id.clone();
        self.inner
            .database
            .call("finish_model", move |store| {
                store.finish_model(&run, &model)?;
                Ok(model)
            })
            .await
    }
}

struct BacktestComputeJob {
    plan: Arc<ResolvedPlan>,
    datasets: Arc<Vec<DatasetSnapshot>>,
    evidence: Arc<Option<EvidenceSnapshot>>,
    bar_cache: Arc<backcraft_engine::policy_engine::PreparedBarCache>,
    run_id: RunId,
    admission: ModelAdmission,
    next_seq: u64,
    split_at: Option<UtcTimestamp>,
    token: CancellationToken,
}

fn spawn_backtest_model(
    job: BacktestComputeJob,
) -> JoinHandle<Result<(ModelLedger, Vec<ModelFactBatch>), LabError>> {
    tokio::task::spawn_blocking(move || {
        let BacktestComputeJob {
            plan,
            datasets,
            evidence,
            bar_cache,
            run_id,
            admission,
            next_seq,
            split_at,
            token,
        } = job;
        let cancelled = || token.is_cancelled();
        let evidence = evidence.as_ref().as_ref();
        let cache = Some(bar_cache.as_ref());
        let model = if let Some(split_at) =
            split_at.filter(|_| admission.status == AdmissionStatus::Eligible)
        {
            backcraft_engine::engine::run_model_split_with_cache(
                &plan, &datasets, evidence, &run_id, &admission, next_seq, split_at, &cancelled,
                cache,
            )?
            .1
        } else {
            backcraft_engine::engine::run_model_with_cache(
                &plan, &datasets, evidence, &run_id, &admission, next_seq, &cancelled, cache,
            )?
        };
        let batches = fact_batches(&model)?;
        Ok((model, batches))
    })
}

fn terminal_state(output: JobOutput, status: JobStatus, ended_at: UtcTimestamp) -> AttemptState {
    match status {
        JobStatus::Completed => AttemptState::Completed { ended_at, output },
        JobStatus::Partial => AttemptState::Partial {
            ended_at,
            output,
            warnings: vec![
                "some requested models are blocked or failed; inspect per-model states".into(),
            ],
        },
        JobStatus::Blocked => AttemptState::Blocked {
            ended_at,
            output: Some(output),
            reason: FailureRecord {
                code: "BLOCKED_INPUT".into(),
                message: "no admitted completed result".into(),
            },
        },
        _ => AttemptState::Failed {
            ended_at,
            error: FailureRecord {
                code: "INTERNAL".into(),
                message: "worker returned nonterminal outcome".into(),
            },
        },
    }
}

fn manifest(
    job: &JobRecord,
    attempt: &JobAttempt,
    run_id: RunId,
    origin: MarketDataOrigin,
    revision: Option<String>,
    build: &backcraft_reporting::reporting::BuildIdentity,
) -> Result<RunManifest, LabError> {
    Ok(RunManifest { schema_version: SCHEMA_VERSION.into(), run_id, job_id: job.id.clone(), attempt_id: attempt.id.clone(),
        created_at: UtcTimestamp::now(), code_revision: revision,
        source_digest: ContentHash::try_from(build.source_sha256.to_owned())?,
        lockfile_digest: ContentHash::try_from(build.lockfile_sha256.to_owned())?, toolchain: build.toolchain.into(),
        engine_version: ENGINE_VERSION.into(), indicator_version: INDICATOR_VERSION.into(), rounding_version: ROUNDING_VERSION.into(),
        mode: "HISTORICAL_REPLAY".into(), historical_availability_model: "BAR_CLOSE_ASSUMED".into(), execution_origin: "SIMULATED_ONLY".into(),
        fill_observed: false, origin, numeric_tolerance: crate::contracts::NUMERIC_TOLERANCE.to_string(), metric_tolerance: 1e-10,
        start_policy: "START_FROM_CASH".into(), account_mode: "INDEPENDENT_ASSET_STRATEGY".into(),
        assumptions: vec!["fees, spread, slippage, impact and rules are explicit experiment inputs".into(),
            "DECISION_MARK_FIXED_BASE_QUANTITY / next-bar-open-v2-decision-mark-fixed-base-quantity; conservative rounding; no observed fills".into()] })
}

fn check_cancel(token: &CancellationToken) -> Result<(), LabError> {
    if token.is_cancelled() {
        Err(LabError::Cancelled(
            "job cancelled at a safe checkpoint".into(),
        ))
    } else {
        Ok(())
    }
}

fn failure_record(error: &LabError) -> FailureRecord {
    let code = match error {
        LabError::InvalidConfig(_) => "INVALID_CONFIG",
        LabError::InsufficientWarmup(_) => "INSUFFICIENT_WARMUP",
        LabError::DataGap(_) => "DATA_GAP",
        LabError::InputHashMismatch(_) => "INPUT_HASH_MISMATCH",
        LabError::BlockedEvidence(_) => "BLOCKED_EVIDENCE",
        LabError::NetworkUnavailable(_) => "NETWORK_UNAVAILABLE",
        LabError::RateLimited(_) => "RATE_LIMITED",
        LabError::TemporarilyBlocked(_) => "TEMPORARILY_BLOCKED",
        LabError::CapacityExceeded(_) => "CAPACITY_EXCEEDED",
        LabError::Conflict(_) => "CONFLICT",
        LabError::DataCorrupt(_) => "DATA_CORRUPT",
        LabError::ResourceLimit(_) | LabError::RequestLimit(_) => "RESOURCE_LIMIT",
        LabError::StoragePressure(_) => "STORAGE_PRESSURE",
        LabError::Cancelled(_) => "CANCELLED",
        LabError::UnverifiedMarketRules(_) => "UNVERIFIED_MARKET_RULES",
        LabError::AccountingInvariant(_) => "ACCOUNTING_INVARIANT_FAILURE",
        LabError::OutcomeUnknown(_) => "OUTCOME_UNKNOWN",
        LabError::ContractParse(_) => "CONTRACT_PARSE",
        LabError::Internal(_) => "INTERNAL",
        LabError::Refused(refusal) => refusal.category().label(),
    };
    // Durable local diagnostic; MCP projects the category and bounded message.
    FailureRecord {
        code: code.into(),
        message: error.to_string().chars().take(1024).collect(),
    }
}

fn fact_batches(model: &ModelLedger) -> Result<Vec<ModelFactBatch>, LabError> {
    enum Fact<'a> {
        Signal(&'a SignalRecord),
        Order(&'a OrderRecord),
        Fill(&'a FillRecord),
        Mark(&'a AccountMark),
    }
    let total_facts = model.signals.len()
        + model.order_events.len()
        + model.fills.len()
        + model.account_marks.len();
    if total_facts == 0 {
        return Ok(Vec::new());
    }
    let mut facts = Vec::with_capacity(total_facts);
    facts.extend(
        model
            .signals
            .iter()
            .map(|r| (r.context.event_seq, Fact::Signal(r))),
    );
    facts.extend(
        model
            .order_events
            .iter()
            .map(|r| (r.context.event_seq, Fact::Order(r))),
    );
    facts.extend(
        model
            .fills
            .iter()
            .map(|r| (r.context.event_seq, Fact::Fill(r))),
    );
    facts.extend(
        model
            .account_marks
            .iter()
            .map(|r| (r.context.event_seq, Fact::Mark(r))),
    );
    facts.sort_by_key(|(seq, _)| *seq);
    let mut batches = Vec::with_capacity(total_facts.div_ceil(256));
    let mut start = 0;
    while start < facts.len() {
        let mut end = (start + 256).min(facts.len());
        loop {
            let boundary = facts[end - 1].0;
            let crossing = facts[start..end].iter().position(
                |(_, fact)| matches!(fact, Fact::Fill(fill) if fill.accounting_mark_seq > boundary),
            );
            let Some(offset) = crossing else {
                break;
            };
            end = start + offset;
            if end == start {
                return Err(LabError::AccountingInvariant(
                    "fill/accounting pair exceeds bounded fact batch".into(),
                ));
            }
        }
        let mut batch = ModelFactBatch::default();
        for (_, fact) in &facts[start..end] {
            match fact {
                Fact::Signal(r) => batch.signals.push((*r).clone()),
                Fact::Order(r) => batch.order_events.push((*r).clone()),
                Fact::Fill(r) => batch.fills.push((*r).clone()),
                Fact::Mark(r) => batch.account_marks.push((*r).clone()),
            }
        }
        batches.push(batch);
        start = end;
    }
    Ok(batches)
}

#[cfg(test)]
mod compatibility_journey_tests;
#[cfg(test)]
mod paper_feed_gap_tests;
#[cfg(test)]
mod self_naming_tests;
#[cfg(test)]
mod tests;
