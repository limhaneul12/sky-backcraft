//! Durable SQLite queue, one owned runner, and explicit cancellation acknowledgements.

mod automation_service;
mod build_identity;
mod collection_reason;
mod coordinator;
mod live_rules_cache;
mod market_microstructure;
#[cfg(any(test, feature = "test-support"))]
mod mock_venue;
mod operations_dashboard;
mod pnl_waveform;
mod portfolio_overview;
mod realtime_runtime;
mod research_control;
mod review_control;
mod run_execution;
mod session_chart;
mod shadow;
mod sleep_guard;

pub use automation_service::AccountReadReceipt;
pub use build_identity::install_build_identity;
pub(super) use live_rules_cache::LiveMarketRulesState;

const AUTOMATION_REVIEW_WORK_CAPACITY: usize = 2;

use crate::contracts::{
    AttemptState, JobControl, JobId, JobPayload, JobRecord, JobSubmission, LabError,
    RealtimeStatus, UtcTimestamp,
};
use crate::control_services::TradingControlService;
use backcraft_engine::automation::{AutomationDueSessionCursor, VenueAdapter};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_upbit::upbit::client::UpbitPrivateClient;
use backcraft_upbit::upbit::control::ExchangeReadMode;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use backcraft_upbit::upbit::risk::{RiskGuard, RiskGuardController};
use live_rules_cache::LiveMarketRulesCacheEntry;
#[cfg(any(test, feature = "test-support"))]
use mock_venue::PersistentMockVenue;
use run_execution::{estimate_plan_sqlite_bytes, failure_record};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct JobService {
    inner: Arc<Inner>,
}
#[derive(Clone, Copy)]
enum CancellationAuthority {
    Client,
    RuntimeOwner,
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
    sleep_inhibitor: Mutex<sleep_guard::SleepInhibitor>,
    live_market_rules: Mutex<
        std::collections::BTreeMap<(String, crate::contracts::MarketId), LiveMarketRulesCacheEntry>,
    >,
    market_catalog_cache: Mutex<Option<market_microstructure::CachedMarketCatalog>>,
    market_catalog_refresh_gate: tokio::sync::Mutex<()>,
    market_ticker_cache: Mutex<Option<market_microstructure::CachedMarketTickers>>,
    market_ticker_refresh_gate: tokio::sync::Mutex<()>,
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
    seeded_trades:
        Mutex<std::collections::BTreeMap<crate::contracts::MarketId, crate::contracts::TradeTick>>,
    #[cfg(any(test, feature = "test-support"))]
    seeded_market_catalog:
        Mutex<Option<(Vec<crate::contracts::UpbitKrwMarketEntry>, UtcTimestamp)>>,
    #[cfg(any(test, feature = "test-support"))]
    seeded_market_tickers:
        Mutex<Option<(Vec<crate::contracts::UpbitTickerSnapshot>, UtcTimestamp)>>,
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
        let (_risk_guard, risk_control) = RiskGuard::new();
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
        // Live order sending starts disabled per process. Fence any durable LIVE
        // control grant before the coordinator can recover or admit automation work.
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
                sleep_inhibitor: Mutex::new(sleep_guard::SleepInhibitor::new()),
                live_market_rules: Mutex::new(std::collections::BTreeMap::new()),
                market_catalog_cache: Mutex::new(None),
                market_catalog_refresh_gate: tokio::sync::Mutex::new(()),
                market_ticker_cache: Mutex::new(None),
                market_ticker_refresh_gate: tokio::sync::Mutex::new(()),
                account_read_claims: Mutex::new(std::collections::BTreeMap::new()),
                instrument_rule_cache: Mutex::new(std::collections::BTreeMap::new()),
                #[cfg(any(test, feature = "test-support"))]
                automation_mock_venue_override: None,
                #[cfg(any(test, feature = "test-support"))]
                automation_live_venue_override: None,
                #[cfg(any(test, feature = "test-support"))]
                seeded_orderbooks: Mutex::new(std::collections::BTreeMap::new()),
                #[cfg(any(test, feature = "test-support"))]
                seeded_trades: Mutex::new(std::collections::BTreeMap::new()),
                #[cfg(any(test, feature = "test-support"))]
                seeded_market_catalog: Mutex::new(None),
                #[cfg(any(test, feature = "test-support"))]
                seeded_market_tickers: Mutex::new(None),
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
        let mut estimated_sqlite_bytes: Option<u64> = None;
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
                estimated_sqlite_bytes = Some(estimate_plan_sqlite_bytes(&plan.resolved)?);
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
                estimated_sqlite_bytes = Some(estimate_plan_sqlite_bytes(&plan.resolved)?);
            }
            JobPayload::Export { .. } | JobPayload::Verify { .. } => {}
        }
        let job = self
            .admitted("submit_job", move |store| {
                // Mutating submissions refuse under hard storage pressure;
                // soft pressure is allowed and only logged.
                store.enforce_storage_pressure()?;
                if let Some(estimated_bytes) = estimated_sqlite_bytes {
                    store.enforce_backtest_storage_headroom(estimated_bytes)?;
                }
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
}

#[cfg(test)]
mod paper_feed_gap_tests;
#[cfg(test)]
mod tests;
