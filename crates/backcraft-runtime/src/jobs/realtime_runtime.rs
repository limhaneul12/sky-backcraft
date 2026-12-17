use super::JobService;
use crate::contracts::LabError;
use crate::contracts::{RealtimeConnectionState, RealtimeFeedStatus, RealtimeStatus, UtcTimestamp};
use crate::realtime::{PublicMarketFeed, PublicMarketFeedConfig, PublicMarketFeedRuntime};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_upbit::upbit::client::UpbitPrivateClient;
use backcraft_upbit::upbit::realtime::{
    PrivateRealtimeConsumer, PrivateRealtimeError, PrivateRealtimeProducer,
    private_account_realtime_channels, run_private_account_stream,
    run_private_account_stream_for_generation,
};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
const PRIVATE_RESTART_JOIN_TIMEOUT: Duration = Duration::from_secs(5);
/// Every accepted restart signs a new upgrade and REST baseline; a repeated
/// operator request must not hammer the provider.
const PRIVATE_RESTART_COOLDOWN: Duration = Duration::from_secs(15);

pub(super) struct OwnedRealtimeRuntime {
    pub(super) market_owner: Option<PublicMarketFeedRuntime>,
    pub(super) private_consumer: Option<PrivateRealtimeConsumer>,
    pub(super) private_producer: Option<PrivateRealtimeProducer>,
    pub(super) private_stop: Option<CancellationToken>,
    pub(super) private_task: Option<JoinHandle<Result<(), PrivateRealtimeError>>>,
    pub(super) private_restart_requests: mpsc::Receiver<super::PrivateRealtimeRestartRequest>,
}

enum RuntimeCompletion {
    Worker(Result<Result<(), LabError>, tokio::task::JoinError>),
    Coordinator(Result<Result<(), LabError>, tokio::task::JoinError>),
    Market(Result<(), LabError>),
}

pub(super) fn initial_status() -> RealtimeStatus {
    RealtimeStatus {
        observed_at_utc: UtcTimestamp::now(),
        market: RealtimeFeedStatus::unavailable(),
        private: RealtimeFeedStatus::unavailable(),
    }
}

pub(super) fn status_channel() -> watch::Sender<RealtimeStatus> {
    watch::channel(initial_status()).0
}

pub(super) fn status_snapshot(service: &JobService) -> RealtimeStatus {
    let market = service
        .inner
        .public_market_feed
        .as_ref()
        .map_or_else(RealtimeFeedStatus::unavailable, |feed| feed.health().status);
    let private = if service.inner.automation_live_venue.is_live() {
        private_status(&service.inner.automation_live_venue)
    } else {
        RealtimeFeedStatus::unavailable()
    };
    RealtimeStatus {
        observed_at_utc: UtcTimestamp::now(),
        market,
        private,
    }
}

pub(super) fn publish_status_if_changed(service: &JobService) {
    let mut next = status_snapshot(service);
    let previous = service.inner.realtime_status.borrow().clone();
    let observed_at = UtcTimestamp::now();
    if same_material_health(&previous, &next)
        && observed_at
            .0
            .signed_duration_since(previous.observed_at_utc.0)
            < chrono::Duration::seconds(5)
    {
        return;
    }
    next.observed_at_utc = observed_at;
    service.inner.realtime_status.send_replace(next);
}

pub(super) fn live_private_readiness_required(
    service: &JobService,
    mode: crate::contracts::AutomationSessionMode,
) -> bool {
    mode == crate::contracts::AutomationSessionMode::Live
        && service.inner.automation_live_venue.is_live()
}

pub(super) fn live_private_readiness_is_open(
    service: &JobService,
    mode: crate::contracts::AutomationSessionMode,
) -> bool {
    !live_private_readiness_required(service, mode)
        || service
            .inner
            .automation_live_venue
            .private_readiness_fence()
            .is_ready()
}

pub(super) fn start_public_feed(
    upbit: UpbitClient,
    database: DatabaseHandle,
    config: PublicMarketFeedConfig,
) -> Result<(PublicMarketFeed, PublicMarketFeedRuntime), LabError> {
    PublicMarketFeed::start(upbit, database, config)
}

pub(super) fn private_channels(
    client: &UpbitPrivateClient,
) -> Result<Option<(PrivateRealtimeProducer, PrivateRealtimeConsumer)>, LabError> {
    if !client.is_live() {
        return Ok(None);
    }
    private_account_realtime_channels(client)
        .map(Some)
        .map_err(|error| LabError::Internal(format!("private realtime channels: {error}")))
}

pub(super) fn spawn_private_stream(
    client: UpbitPrivateClient,
    stop: CancellationToken,
    producer: PrivateRealtimeProducer,
) -> JoinHandle<Result<(), PrivateRealtimeError>> {
    tokio::spawn(run_private_account_stream(client, stop, producer))
}

pub(super) fn spawn_private_stream_for_generation(
    client: UpbitPrivateClient,
    stop: CancellationToken,
    producer: PrivateRealtimeProducer,
    generation: u64,
) -> JoinHandle<Result<(), PrivateRealtimeError>> {
    tokio::spawn(run_private_account_stream_for_generation(
        client, stop, producer, generation,
    ))
}

pub(super) fn private_task_error(
    result: &Result<Result<(), PrivateRealtimeError>, tokio::task::JoinError>,
) -> LabError {
    match result {
        Ok(Ok(())) => LabError::Internal("private realtime task exited before shutdown".into()),
        Ok(Err(error)) => {
            LabError::NetworkUnavailable(format!("private realtime task ended: {error}"))
        }
        Err(_) => LabError::Internal("private realtime task panicked or was aborted".into()),
    }
}

/// Reject a restart inside the cooldown of the last accepted one, before the
/// running generation is fenced.
fn private_restart_cooldown(
    last_accepted: Option<tokio::time::Instant>,
    now: tokio::time::Instant,
) -> Result<(), LabError> {
    let Some(remaining) = last_accepted
        .and_then(|accepted| (accepted + PRIVATE_RESTART_COOLDOWN).checked_duration_since(now))
        .filter(|remaining| !remaining.is_zero())
    else {
        return Ok(());
    };
    Err(LabError::RateLimited(format!(
        "private account WebSocket restart cooldown; retry_after_ms:{}; no restart was started",
        remaining.as_nanos().div_ceil(1_000_000)
    )))
}

async fn accept_private_restart(
    service: &JobService,
    producer: Option<&PrivateRealtimeProducer>,
    private_task: &mut Option<JoinHandle<Result<(), PrivateRealtimeError>>>,
    private_stop: &mut Option<CancellationToken>,
) -> Result<(), LabError> {
    let Some(producer) = producer else {
        return Err(LabError::BlockedEvidence(
            "private account WebSocket is unavailable for this account".into(),
        ));
    };
    if service.inner.stop.is_cancelled() {
        return Err(LabError::Cancelled(
            "private account WebSocket owner is stopping".into(),
        ));
    }

    let readiness = service
        .inner
        .automation_live_venue
        .private_readiness_fence();
    let generation = readiness
        .prepare_manual_restart()
        .map_err(|error| LabError::Internal(format!("prepare private stream restart: {error}")))?;
    publish_status_if_changed(service);

    if let Some(stop) = private_stop.take() {
        stop.cancel();
    }
    if let Some(mut task) = private_task.take() {
        match tokio::time::timeout(PRIVATE_RESTART_JOIN_TIMEOUT, &mut task).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                tracing::info!(
                    target: crate::log_target::REALTIME_RUNTIME,
                    event = "private_realtime_previous_generation_joined",
                    error = %error
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    target: crate::log_target::REALTIME_RUNTIME,
                    event = "private_realtime_previous_generation_panicked",
                    error = %error
                );
            }
            Err(_) => {
                task.abort();
                let joined = task.await;
                tracing::warn!(
                    target: crate::log_target::REALTIME_RUNTIME,
                    event = "private_realtime_previous_generation_force_joined",
                    timeout_seconds = PRIVATE_RESTART_JOIN_TIMEOUT.as_secs(),
                    aborted = joined.is_err()
                );
            }
        }
    }

    if service.inner.stop.is_cancelled() {
        readiness.mark_stopped(generation);
        return Err(LabError::Cancelled(
            "private account WebSocket owner stopped during restart".into(),
        ));
    }

    let stop = service.inner.stop.child_token();
    *private_task = Some(spawn_private_stream_for_generation(
        service.inner.automation_live_venue.clone(),
        stop.clone(),
        producer.clone(),
        generation,
    ));
    *private_stop = Some(stop);
    tracing::info!(
        target: crate::log_target::REALTIME_RUNTIME,
        event = "private_realtime_manual_restart_accepted",
        state = "CONNECTING"
    );
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "one JobRuntime owner observes child exits, closes admission, cancels, and joins every owned task"
)]
pub(super) async fn run_owned_runtime(
    service: JobService,
    realtime: OwnedRealtimeRuntime,
) -> Result<(), LabError> {
    let OwnedRealtimeRuntime {
        market_owner,
        private_consumer,
        private_producer,
        private_stop,
        private_task,
        private_restart_requests,
    } = realtime;
    let owner = service.clone();
    let coordinator_service = service.clone();
    let supervisor = service.clone();
    let mut worker = tokio::spawn(async move { owner.run().await });
    let mut coordinator =
        tokio::spawn(async move { coordinator_service.coordinate(private_consumer).await });
    let mut market_owner = market_owner;
    let private_producer = private_producer;
    let mut private_stop = private_stop;
    let mut private_task = private_task;
    let mut private_restart_requests = Some(private_restart_requests);
    let mut last_private_restart = None;
    let mut private_result = None;
    let mut monitor = tokio::time::interval(std::time::Duration::from_millis(250));
    monitor.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let completion = loop {
        tokio::select! {
            result = &mut worker => break RuntimeCompletion::Worker(result),
            result = &mut coordinator => break RuntimeCompletion::Coordinator(result),
            result = async {
                match private_task.as_mut() {
                    Some(task) => task.await,
                    None => std::future::pending().await,
                }
            }, if private_task.is_some() => {
                if supervisor.inner.stop.is_cancelled() {
                    private_result = Some(Ok(()));
                } else {
                    let error = private_task_error(&result);
                    let readiness = supervisor
                        .inner
                        .automation_live_venue
                        .private_readiness_fence();
                    let health = readiness.snapshot();
                    if health.state != backcraft_upbit::upbit::realtime::PrivateRealtimeState::Error {
                        readiness.mark_owner_failure(
                            health.generation,
                            backcraft_upbit::upbit::realtime::PrivateRealtimeFailure::InternalState,
                        );
                    }
                    tracing::error!(
                        target: crate::log_target::REALTIME_RUNTIME,
                        event = "private_realtime_owner_failed",
                        error = %error,
                        disposition = "PRIVATE_LANE_CLOSED_PUBLIC_AND_MOCK_CONTINUE"
                    );
                    private_result = Some(Err(error));
                    publish_status_if_changed(&supervisor);
                }
                private_task = None;
                private_stop = None;
            }
            request = async {
                match private_restart_requests.as_mut() {
                    Some(requests) => requests.recv().await,
                    None => std::future::pending().await,
                }
            }, if private_restart_requests.is_some() => {
                match request {
                    Some(request) => {
                        let result = match private_restart_cooldown(
                            last_private_restart,
                            tokio::time::Instant::now(),
                        ) {
                            Ok(()) => accept_private_restart(
                                &supervisor,
                                private_producer.as_ref(),
                                &mut private_task,
                                &mut private_stop,
                            ).await,
                            Err(error) => Err(error),
                        };
                        if result.is_ok() {
                            private_result = None;
                            last_private_restart = Some(tokio::time::Instant::now());
                        }
                        publish_status_if_changed(&supervisor);
                        let _ignored = request.acknowledgement.send(result);
                    }
                    None => private_restart_requests = None,
                }
            }
            _ = monitor.tick() => {
                if market_owner.as_ref().is_some_and(PublicMarketFeedRuntime::is_finished) {
                    let result = match market_owner.take() {
                        Some(owner) => owner.join().await,
                        None => Ok(()),
                    };
                    break RuntimeCompletion::Market(result);
                }
            }
        }
    };

    supervisor
        .inner
        .admitting
        .store(false, std::sync::atomic::Ordering::Release);
    supervisor.inner.stop.cancel();
    if let Some(stop) = private_stop.as_ref() {
        stop.cancel();
    }
    if let Some(owner) = market_owner.as_ref() {
        owner.cancel();
    }
    let (active, control_poisoned) = match supervisor.inner.active.lock() {
        Ok(mut active) => (active.take(), false),
        Err(poisoned) => (poisoned.into_inner().take(), true),
    };
    if let Some((id, token)) = active {
        let cancellation = supervisor
            .persist_cancel(id, super::CancellationAuthority::RuntimeOwner)
            .await;
        token.cancel();
        if cancellation.is_err() {
            tracing::error!(
                target: crate::log_target::REALTIME_RUNTIME,
                event = "runtime_cancel_unconfirmed",
                recovery = "DURABLE_READBACK_REQUIRED"
            );
        }
    }
    if let Ok(mut guard) = supervisor.inner.active.lock() {
        *guard = None;
    }

    let mut worker_result = None;
    let mut coordinator_result = None;
    let mut market_result = None;
    match completion {
        RuntimeCompletion::Worker(result) => {
            worker_result = Some(
                result
                    .map_err(|_| LabError::Internal("research runtime worker panicked".into()))
                    .and_then(std::convert::identity),
            );
        }
        RuntimeCompletion::Coordinator(result) => {
            coordinator_result = Some(
                result
                    .map_err(|_| LabError::Internal("research runtime coordinator panicked".into()))
                    .and_then(std::convert::identity),
            );
        }
        RuntimeCompletion::Market(result) => market_result = Some(result),
    }
    if worker_result.is_none() {
        worker_result = Some(
            worker
                .await
                .map_err(|_| LabError::Internal("research runtime worker panicked".into()))
                .and_then(std::convert::identity),
        );
    }
    if coordinator_result.is_none() {
        coordinator_result = Some(
            coordinator
                .await
                .map_err(|_| LabError::Internal("research runtime coordinator panicked".into()))
                .and_then(std::convert::identity),
        );
    }
    if private_result.is_none() {
        private_result = Some(if let Some(task) = private_task.take() {
            match task.await {
                Ok(Ok(())) => Ok(()),
                result => Err(private_task_error(&result)),
            }
        } else {
            Ok(())
        });
    }
    if market_result.is_none() {
        market_result = Some(if let Some(owner) = market_owner.take() {
            owner.shutdown().await
        } else {
            Ok(())
        });
    }
    realtime_status_after_join(&supervisor);

    supervisor
        .inner
        .runner_available
        .store(false, std::sync::atomic::Ordering::Release);
    {
        let _admitted = supervisor.inner.admission_gate.lock().await;
    }
    let worker_result = worker_result.unwrap_or(Ok(()));
    let coordinator_result = coordinator_result.unwrap_or(Ok(()));
    let private_result = private_result.unwrap_or(Ok(()));
    let market_result = market_result.unwrap_or(Ok(()));
    for (role, result) in [
        ("worker", &worker_result),
        ("coordinator", &coordinator_result),
        ("private_realtime", &private_result),
        ("public_realtime", &market_result),
    ] {
        if let Err(error) = result {
            tracing::error!(target: crate::log_target::REALTIME_RUNTIME, event = "research_runtime_child_failed", role, error = %error);
        }
    }
    let result = worker_result.and(coordinator_result).and(market_result);
    let result = if control_poisoned {
        Err(LabError::Internal(
            "job control lock poisoned; children joined".into(),
        ))
    } else {
        result
    };
    if result.is_err() {
        let recovered = supervisor
            .inner
            .database
            .call("recover_failed_runner", |store| {
                store.recover_interrupted(UtcTimestamp::now())
            })
            .await;
        if recovered.is_err() {
            tracing::error!(target: crate::log_target::REALTIME_RUNTIME, event = "runner_interruption_unconfirmed");
        }
    }
    result
}

fn realtime_status_after_join(service: &JobService) {
    publish_status_if_changed(service);
}

fn private_status(client: &UpbitPrivateClient) -> RealtimeFeedStatus {
    let health = client.private_readiness_fence().snapshot();
    let state = match health.state {
        backcraft_upbit::upbit::realtime::PrivateRealtimeState::Idle => {
            RealtimeConnectionState::Idle
        }
        backcraft_upbit::upbit::realtime::PrivateRealtimeState::Connecting => {
            RealtimeConnectionState::Connecting
        }
        backcraft_upbit::upbit::realtime::PrivateRealtimeState::Recovering => {
            RealtimeConnectionState::Recovering
        }
        backcraft_upbit::upbit::realtime::PrivateRealtimeState::Ready => {
            RealtimeConnectionState::Ready
        }
        backcraft_upbit::upbit::realtime::PrivateRealtimeState::Stopped => {
            RealtimeConnectionState::Stopped
        }
        backcraft_upbit::upbit::realtime::PrivateRealtimeState::Error => {
            RealtimeConnectionState::Error
        }
    };
    RealtimeFeedStatus {
        state,
        failure_code: health.authentication_failure_code(),
        connection_count: health.connection_count,
        subscription_count: health.subscription_count,
        last_received_at_utc: health.last_received_at_utc,
        last_reconciled_at_utc: health.last_reconciled_at_utc,
        reconnect_count: health.reconnect_count,
        dropped_messages: health.dropped_messages,
        ready_for_decisions: health.ready_for_decisions,
        received_event_count: health.received_event_count,
        events_last_60s: health.events_last_60s,
        disconnect_count: health.disconnect_count,
        last_disconnected_at_utc: health.last_disconnected_at_utc,
        last_reconnect_duration_ms: health.last_reconnect_duration_ms,
        total_downtime_ms: health.total_downtime_ms,
        recent_reconnects: health.recent_reconnects,
        throughput_history: health.throughput_history,
        readiness_blockers: Vec::new(),
        subscription_readiness: Vec::new(),
        retry: health.retry,
    }
}

fn same_material_health(left: &RealtimeStatus, right: &RealtimeStatus) -> bool {
    same_feed_health(&left.market, &right.market) && same_feed_health(&left.private, &right.private)
}

#[cfg(test)]
#[test]
fn private_status_only_reports_an_active_authentication_failure()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_upbit::upbit::realtime::PrivateRealtimeFailure;

    let client = UpbitPrivateClient::new_mock();
    let fence = client.private_readiness_fence();
    let generation = fence.prepare_manual_restart()?;
    assert!(fence.mark_owner_failure(generation, PrivateRealtimeFailure::Authentication));
    let failed = private_status(&client);
    assert_eq!(failed.state, RealtimeConnectionState::Error);
    assert_eq!(
        serde_json::to_value(&failed)?["failure_code"],
        "AUTHENTICATION"
    );

    fence.mark_stopped(generation);
    assert!(
        serde_json::to_value(private_status(&client))?
            .get("failure_code")
            .is_none()
    );
    let next = fence.prepare_manual_restart()?;
    assert!(fence.mark_owner_failure(next, PrivateRealtimeFailure::InternalState));
    let other = private_status(&client);
    assert_eq!(other.state, RealtimeConnectionState::Error);
    assert!(other.failure_code.is_none());
    assert!(!same_feed_health(&failed, &other));
    let retry = fence.prepare_manual_restart()?;
    assert!(fence.mark_owner_failure(
        retry,
        PrivateRealtimeFailure::AuthorizationRejected(
            crate::contracts::RealtimeFeedFailureCode::AuthenticationIp,
        )
    ));
    let denied = private_status(&client);
    assert_eq!(
        serde_json::to_value(&denied)?["failure_code"],
        "AUTHENTICATION_IP"
    );
    assert!(!same_feed_health(&failed, &denied));
    fence.prepare_manual_restart()?;
    assert!(private_status(&client).failure_code.is_none());
    Ok(())
}

#[cfg(test)]
#[test]
fn private_restart_cooldown_rejects_inside_the_window_and_admits_after() {
    let accepted = tokio::time::Instant::now();
    assert!(private_restart_cooldown(None, accepted).is_ok());
    let early = private_restart_cooldown(
        Some(accepted),
        accepted + PRIVATE_RESTART_COOLDOWN - Duration::from_millis(1_500),
    );
    assert!(
        matches!(&early, Err(LabError::RateLimited(message)) if message.contains("retry_after_ms:1500")),
        "{early:?}"
    );
    assert!(private_restart_cooldown(Some(accepted), accepted + PRIVATE_RESTART_COOLDOWN).is_ok());
}

fn same_feed_health(left: &RealtimeFeedStatus, right: &RealtimeFeedStatus) -> bool {
    left.state == right.state
        && left.failure_code == right.failure_code
        && left.connection_count == right.connection_count
        && left.subscription_count == right.subscription_count
        && left.last_reconciled_at_utc == right.last_reconciled_at_utc
        && left.reconnect_count == right.reconnect_count
        && left.dropped_messages == right.dropped_messages
        && left.ready_for_decisions == right.ready_for_decisions
        && left.disconnect_count == right.disconnect_count
        && left.last_disconnected_at_utc == right.last_disconnected_at_utc
        && left.last_reconnect_duration_ms == right.last_reconnect_duration_ms
        && left.total_downtime_ms == right.total_downtime_ms
        && left.recent_reconnects == right.recent_reconnects
        && left.readiness_blockers == right.readiness_blockers
        && left.retry == right.retry
        && left.subscription_readiness.len() == right.subscription_readiness.len()
        && left
            .subscription_readiness
            .iter()
            .zip(&right.subscription_readiness)
            .all(|(left, right)| {
                left.market == right.market
                    && left.interval == right.interval
                    && left.ready == right.ready
                    && left.blockers == right.blockers
                    && left.pending_rest_confirmation == right.pending_rest_confirmation
                    && left.revision_snapshot_count == right.revision_snapshot_count
                    && left.last_revision_open_time_utc == right.last_revision_open_time_utc
                    && left.confirmed_provider_absence_spans
                        == right.confirmed_provider_absence_spans
                    && left.provider_recovery_progress == right.provider_recovery_progress
            })
}
