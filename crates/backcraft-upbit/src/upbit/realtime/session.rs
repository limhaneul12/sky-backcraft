//! The caller-owned private session runner: connect, subscribe, bootstrap the
//! REST baseline, stream live observations with heartbeat, and recover with
//! bounded backoff under the readiness fence.

use super::reconnect_policy::jittered_reconnect_delay;
use super::wire::{DecodeFailure, decode_event};
use super::{
    MAX_BOOTSTRAP_EVENTS, MAX_PRIVATE_MESSAGE_BYTES, MAX_RECENT_ORDER_IDENTITIES,
    MAX_SUBSCRIPTION_BYTES, PRIVATE_BASELINE_TIMEOUT, PRIVATE_BOOTSTRAP_DELIVERY_TIMEOUT,
    PRIVATE_CONNECT_TIMEOUT, PRIVATE_MAX_BACKOFF, PRIVATE_MIN_BACKOFF,
    PRIVATE_MIN_CONNECTION_SPACING, PRIVATE_PING_INTERVAL, PRIVATE_PONG_TIMEOUT,
    PRIVATE_SEND_TIMEOUT, PrivateAccountBaseline, PrivateAccountEvent, PrivateOrderEventIdentity,
    PrivateOrderHistoryScope, PrivateReadinessFence, PrivateRealtimeError, PrivateRealtimeFailure,
    PrivateRealtimeProducer, PrivateRealtimeState, authorization_failure,
};
use crate::upbit::auth::{
    UPBIT_PRIVATE_WEBSOCKET_ENDPOINT, generate_nonce, verify_private_websocket_endpoint,
};
use crate::upbit::client::{
    ClientError, MAX_PRIVATE_BASELINE_BYTES, PrivateBaselineByteBudget, UpbitPrivateClient,
};
use backcraft_contracts::{RealtimeFeedFailureCode, UtcTimestamp};
use futures_util::{SinkExt, StreamExt};
use std::collections::{HashSet, VecDeque};
use std::future::pending;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{Instant, Interval, interval_at, sleep, sleep_until, timeout, timeout_at};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};
use tokio_util::sync::CancellationToken;

type PrivateWebSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct PrivateStreamLease {
    readiness: PrivateReadinessFence,
    generation: AtomicU64,
}

impl PrivateStreamLease {
    fn set_generation(&self, generation: u64) {
        self.generation.store(generation, Ordering::Release);
    }
}

impl Drop for PrivateStreamLease {
    fn drop(&mut self) {
        let health = self.readiness.snapshot();
        let generation = self.generation.load(Ordering::Acquire);
        if health.state != PrivateRealtimeState::Error && health.generation == generation {
            self.readiness.mark_stopped(generation);
        }
        self.readiness
            .shared
            .stream_owner
            .store(false, Ordering::Release);
    }
}

/// Run one account-scoped stream until cancellation. Connection, bootstrap,
/// heartbeat and reconnect work remain inside this caller-owned task.
///
/// # Errors
/// Returns only for a fatal authentication/state error or a closed consumer;
/// transient transport and REST failures are retried with bounded backoff.
pub async fn run_private_account_stream(
    client: UpbitPrivateClient,
    cancellation: CancellationToken,
    producer: PrivateRealtimeProducer,
) -> Result<(), PrivateRealtimeError> {
    run_private_account_stream_at(
        client,
        cancellation,
        producer,
        UPBIT_PRIVATE_WEBSOCKET_ENDPOINT,
        SessionTiming::production(),
    )
    .await
}

/// Run the production private stream starting from an already fenced
/// `generation` (an owner restart).
///
/// # Errors
/// Reports the session failure that ended the stream.
pub async fn run_private_account_stream_for_generation(
    client: UpbitPrivateClient,
    cancellation: CancellationToken,
    producer: PrivateRealtimeProducer,
    generation: u64,
) -> Result<(), PrivateRealtimeError> {
    run_private_account_stream_at_with_generation(
        client,
        cancellation,
        producer,
        UPBIT_PRIVATE_WEBSOCKET_ENDPOINT,
        SessionTiming::production(),
        Some(generation),
    )
    .await
}

/// Run the private stream against a loopback `endpoint` with test timing.
///
/// # Errors
/// Reports the session failure that ended the stream.
#[cfg(any(test, feature = "test-support"))]
pub async fn run_private_account_stream_for_test(
    client: UpbitPrivateClient,
    cancellation: CancellationToken,
    producer: PrivateRealtimeProducer,
    endpoint: String,
    timing: SessionTiming,
) -> Result<(), PrivateRealtimeError> {
    run_private_account_stream_at(client, cancellation, producer, &endpoint, timing).await
}

async fn run_private_account_stream_at(
    client: UpbitPrivateClient,
    cancellation: CancellationToken,
    producer: PrivateRealtimeProducer,
    endpoint: &str,
    timing: SessionTiming,
) -> Result<(), PrivateRealtimeError> {
    run_private_account_stream_at_with_generation(
        client,
        cancellation,
        producer,
        endpoint,
        timing,
        None,
    )
    .await
}

#[cfg(test)]
pub(super) async fn run_private_account_stream_for_generation_test(
    client: UpbitPrivateClient,
    cancellation: CancellationToken,
    producer: PrivateRealtimeProducer,
    endpoint: String,
    timing: SessionTiming,
    generation: u64,
) -> Result<(), PrivateRealtimeError> {
    run_private_account_stream_at_with_generation(
        client,
        cancellation,
        producer,
        &endpoint,
        timing,
        Some(generation),
    )
    .await
}

#[expect(
    clippy::too_many_lines,
    reason = "one reconnect loop owns the private generation fence, handshake, bootstrap, and task cancellation"
)]
async fn run_private_account_stream_at_with_generation(
    client: UpbitPrivateClient,
    cancellation: CancellationToken,
    producer: PrivateRealtimeProducer,
    endpoint: &str,
    timing: SessionTiming,
    initial_generation: Option<u64>,
) -> Result<(), PrivateRealtimeError> {
    let readiness = producer.readiness.clone();
    if !client.is_live() {
        readiness.mark_error(0, PrivateRealtimeFailure::Authentication);
        return Err(PrivateRealtimeError::RequiresLiveAccount);
    }
    if let Some(generation) = initial_generation {
        let health = readiness.snapshot();
        if health.generation != generation || health.state != PrivateRealtimeState::Connecting {
            return Err(PrivateRealtimeError::StaleGeneration);
        }
    }
    if !readiness.try_claim_stream() {
        return Err(PrivateRealtimeError::AlreadyRunning);
    }
    let stream_lease = PrivateStreamLease {
        readiness: readiness.clone(),
        generation: AtomicU64::new(readiness.generation()),
    };
    if let Err(error) = validate_endpoint(endpoint) {
        readiness.mark_error(
            readiness.snapshot().generation,
            PrivateRealtimeFailure::Subscription,
        );
        return Err(error);
    }
    let mut generation = match initial_generation {
        Some(generation) => generation,
        None => readiness.begin_initial()?,
    };
    stream_lease.set_generation(generation);
    let mut backoff_attempt = 0u32;
    let mut next_connection_attempt_at = Instant::now();

    loop {
        if cancellation.is_cancelled() {
            readiness.mark_stopped(generation);
            return Ok(());
        }
        if readiness.snapshot().state == PrivateRealtimeState::Error {
            return Err(PrivateRealtimeError::OwnerDisabled);
        }
        readiness.mark_connecting(generation)?;
        let request = match private_request(&client, endpoint) {
            Ok(request) => request,
            Err(PrivateRealtimeError::Authentication) => {
                readiness.mark_error(generation, PrivateRealtimeFailure::Authentication);
                return Err(PrivateRealtimeError::Authentication);
            }
            Err(error) => {
                readiness.mark_error(generation, PrivateRealtimeFailure::Subscription);
                return Err(error);
            }
        };
        if wait_until_or_cancel(&cancellation, next_connection_attempt_at).await {
            readiness.mark_stopped(generation);
            return Ok(());
        }
        next_connection_attempt_at = Instant::now() + PRIVATE_MIN_CONNECTION_SPACING;
        let connect_result = tokio::select! {
            () = cancellation.cancelled() => {
                readiness.mark_stopped(generation);
                return Ok(());
            }
            result = timeout(
                timing.connect_timeout,
                connect_async_with_config(request, Some(websocket_config()), false),
            ) => result,
        };
        let mut socket = match connect_result {
            Ok(Ok((socket, _response))) => socket,
            Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response)))
                if matches!(response.status().as_u16(), 401 | 403) =>
            {
                let mut code =
                    authorization_failure(response.body().as_deref().unwrap_or_default());
                // Only the user-requested generation may check a rejected upgrade
                // whose error body was absent or inconclusive. Never retry the WS.
                if initial_generation == Some(generation)
                    && matches!(
                        code,
                        RealtimeFeedFailureCode::Authentication
                            | RealtimeFeedFailureCode::AuthenticationKey
                    )
                {
                    code = diagnose_rejected_upgrade(&client, &cancellation, code).await;
                }
                readiness.mark_error(
                    generation,
                    PrivateRealtimeFailure::AuthorizationRejected(code),
                );
                return Err(PrivateRealtimeError::Authentication);
            }
            Ok(Err(_)) | Err(_) => {
                generation =
                    readiness.begin_recovery(generation, PrivateRealtimeFailure::Connect, false)?;
                stream_lease.set_generation(generation);
                backoff_attempt = backoff_attempt.saturating_add(1);
                if wait_backoff(&readiness, generation, &cancellation, backoff_attempt).await {
                    readiness.mark_stopped(generation);
                    return Ok(());
                }
                continue;
            }
        };
        let connected_at = Instant::now();
        readiness.mark_connected(generation)?;
        let mut stream_sequence = 0u64;
        let mut recent_order_ids = RecentOrderIdentities::new(MAX_RECENT_ORDER_IDENTITIES);
        let subscription = tokio::select! {
            () = cancellation.cancelled() => {
                readiness.mark_stopped(generation);
                close_socket(&mut socket).await;
                return Ok(());
            }
            result = timeout(timing.connect_timeout, send_subscription(&mut socket, &cancellation)) => {
                result.unwrap_or(Err(SessionFailure::Subscription))
            }
        };
        if let Err(error) = subscription {
            if error == SessionFailure::Cancelled {
                readiness.mark_stopped(generation);
                close_socket(&mut socket).await;
                return Ok(());
            }
            if let SessionFailure::Authentication(code) = error {
                readiness.mark_error(
                    generation,
                    PrivateRealtimeFailure::AuthorizationRejected(code),
                );
                return Err(PrivateRealtimeError::Authentication);
            }
            generation = recover_from_session(
                &readiness,
                generation,
                error,
                &mut backoff_attempt,
                &cancellation,
            )
            .await?;
            stream_lease.set_generation(generation);
            continue;
        }
        readiness.mark_subscribed(generation)?;

        let heartbeat = match bootstrap(
            &client,
            &mut socket,
            &cancellation,
            &producer,
            generation,
            timing,
            &mut stream_sequence,
            &mut recent_order_ids,
        )
        .await
        {
            Ok(heartbeat) => heartbeat,
            Err(SessionFailure::Cancelled) => {
                readiness.mark_stopped(generation);
                close_socket(&mut socket).await;
                return Ok(());
            }
            Err(SessionFailure::Authentication(code)) => {
                readiness.mark_error(
                    generation,
                    PrivateRealtimeFailure::AuthorizationRejected(code),
                );
                return Err(PrivateRealtimeError::Authentication);
            }
            Err(SessionFailure::OwnerDisabled) => {
                return Err(PrivateRealtimeError::OwnerDisabled);
            }
            Err(SessionFailure::ConsumerClosed) => {
                readiness.mark_error(generation, PrivateRealtimeFailure::ConsumerClosed);
                return Err(PrivateRealtimeError::ConsumerClosed);
            }
            Err(SessionFailure::ExternallyInvalidated) => {
                let next_generation = readiness.snapshot().generation;
                if next_generation <= generation {
                    readiness.mark_error(generation, PrivateRealtimeFailure::InternalState);
                    return Err(PrivateRealtimeError::StaleGeneration);
                }
                if readiness.is_manual_restart_generation(next_generation) {
                    return Err(PrivateRealtimeError::SupersededByManualRestart);
                }
                generation = next_generation;
                stream_lease.set_generation(generation);
                close_socket(&mut socket).await;
                backoff_attempt = backoff_attempt.saturating_add(1);
                if wait_backoff(&readiness, generation, &cancellation, backoff_attempt).await {
                    readiness.mark_stopped(generation);
                    return Ok(());
                }
                continue;
            }
            Err(error) => {
                generation = recover_from_session(
                    &readiness,
                    generation,
                    error,
                    &mut backoff_attempt,
                    &cancellation,
                )
                .await?;
                stream_lease.set_generation(generation);
                continue;
            }
        };

        match stream_live(
            &mut socket,
            &cancellation,
            &producer,
            generation,
            heartbeat,
            &mut stream_sequence,
            &mut recent_order_ids,
        )
        .await
        {
            Ok(()) => {
                readiness.mark_stopped(generation);
                return Ok(());
            }
            Err(SessionFailure::Cancelled) => {
                readiness.mark_stopped(generation);
                close_socket(&mut socket).await;
                return Ok(());
            }
            Err(SessionFailure::Authentication(code)) => {
                readiness.mark_error(
                    generation,
                    PrivateRealtimeFailure::AuthorizationRejected(code),
                );
                return Err(PrivateRealtimeError::Authentication);
            }
            Err(SessionFailure::OwnerDisabled) => {
                return Err(PrivateRealtimeError::OwnerDisabled);
            }
            Err(SessionFailure::ConsumerClosed) => {
                readiness.mark_error(generation, PrivateRealtimeFailure::ConsumerClosed);
                return Err(PrivateRealtimeError::ConsumerClosed);
            }
            Err(SessionFailure::ExternallyInvalidated) => {
                let next_generation = readiness.snapshot().generation;
                if next_generation <= generation {
                    readiness.mark_error(generation, PrivateRealtimeFailure::InternalState);
                    return Err(PrivateRealtimeError::StaleGeneration);
                }
                if readiness.is_manual_restart_generation(next_generation) {
                    return Err(PrivateRealtimeError::SupersededByManualRestart);
                }
                generation = next_generation;
                stream_lease.set_generation(generation);
                close_socket(&mut socket).await;
                backoff_attempt = backoff_attempt.saturating_add(1);
                if wait_backoff(&readiness, generation, &cancellation, backoff_attempt).await {
                    readiness.mark_stopped(generation);
                    return Ok(());
                }
            }
            Err(error) => {
                if connected_at.elapsed() >= timing.stable_connection_period {
                    backoff_attempt = 0;
                }
                generation = recover_from_session(
                    &readiness,
                    generation,
                    error,
                    &mut backoff_attempt,
                    &cancellation,
                )
                .await?;
                stream_lease.set_generation(generation);
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct SessionTiming {
    connect_timeout: Duration,
    baseline_timeout: Duration,
    ping_interval: Duration,
    pong_timeout: Duration,
    stable_connection_period: Duration,
}

impl SessionTiming {
    const fn production() -> Self {
        Self {
            connect_timeout: PRIVATE_CONNECT_TIMEOUT,
            baseline_timeout: PRIVATE_BASELINE_TIMEOUT,
            ping_interval: PRIVATE_PING_INTERVAL,
            pong_timeout: PRIVATE_PONG_TIMEOUT,
            stable_connection_period: Duration::from_secs(60),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn test() -> Self {
        Self {
            connect_timeout: Duration::from_secs(2),
            baseline_timeout: Duration::from_secs(2),
            ping_interval: Duration::from_millis(500),
            pong_timeout: Duration::from_millis(250),
            stable_connection_period: Duration::from_secs(1),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionFailure {
    Disconnected,
    Subscription,
    Protocol,
    Baseline,
    BaselineByteLimit,
    BaselineRecordLimit,
    BootstrapByteLimit,
    OutputBackpressure,
    PongTimeout,
    Authentication(RealtimeFeedFailureCode),
    ConsumerClosed,
    OwnerDisabled,
    ExternallyInvalidated,
    Cancelled,
}

fn map_baseline_error(error: &ClientError) -> SessionFailure {
    match error {
        ClientError::Api {
            status: 401 | 403,
            body,
        } => SessionFailure::Authentication(authorization_failure(body.as_bytes())),
        ClientError::Auth(_) => {
            SessionFailure::Authentication(RealtimeFeedFailureCode::Authentication)
        }
        ClientError::PrivateBaselineByteLimit { .. } => SessionFailure::BaselineByteLimit,
        ClientError::PrivateBaselineLimit { .. } => SessionFailure::BaselineRecordLimit,
        _ => SessionFailure::Baseline,
    }
}

impl SessionFailure {
    const fn health_category(self) -> PrivateRealtimeFailure {
        match self {
            Self::Disconnected => PrivateRealtimeFailure::Connect,
            Self::Subscription => PrivateRealtimeFailure::Subscription,
            Self::Protocol => PrivateRealtimeFailure::Protocol,
            Self::Baseline => PrivateRealtimeFailure::Baseline,
            Self::BaselineByteLimit => PrivateRealtimeFailure::BaselineByteLimit,
            Self::BaselineRecordLimit => PrivateRealtimeFailure::BaselineRecordLimit,
            Self::BootstrapByteLimit => PrivateRealtimeFailure::BootstrapByteLimit,
            Self::OutputBackpressure => PrivateRealtimeFailure::OutputBackpressure,
            Self::PongTimeout => PrivateRealtimeFailure::PongTimeout,
            Self::Authentication(code) => PrivateRealtimeFailure::AuthorizationRejected(code),
            Self::ConsumerClosed => PrivateRealtimeFailure::ConsumerClosed,
            Self::ExternallyInvalidated => PrivateRealtimeFailure::Reconciliation,
            Self::OwnerDisabled | Self::Cancelled => PrivateRealtimeFailure::InternalState,
        }
    }
}

async fn recover_from_session(
    readiness: &PrivateReadinessFence,
    generation: u64,
    failure: SessionFailure,
    backoff_attempt: &mut u32,
    cancellation: &CancellationToken,
) -> Result<u64, PrivateRealtimeError> {
    let dropped = matches!(
        failure,
        SessionFailure::Protocol
            | SessionFailure::OutputBackpressure
            | SessionFailure::BootstrapByteLimit
    );
    let next_generation =
        readiness.begin_recovery(generation, failure.health_category(), dropped)?;
    *backoff_attempt = backoff_attempt.saturating_add(1);
    if wait_backoff(readiness, next_generation, cancellation, *backoff_attempt).await {
        readiness.mark_stopped(next_generation);
        return Ok(next_generation);
    }
    Ok(next_generation)
}

async fn wait_backoff(
    readiness: &PrivateReadinessFence,
    generation: u64,
    cancellation: &CancellationToken,
    attempt: u32,
) -> bool {
    let shift = attempt.saturating_sub(1).min(6);
    let factor = 1u32 << shift;
    let base = PRIVATE_MIN_BACKOFF
        .saturating_mul(factor)
        .min(PRIVATE_MAX_BACKOFF);
    // Every recovery advances the generation, so it varies the seed per attempt.
    let delay = jittered_reconnect_delay(base, PRIVATE_MAX_BACKOFF, generation);
    readiness.record_retry(generation, attempt, delay);
    tokio::select! {
        () = cancellation.cancelled() => true,
        () = sleep(delay) => false,
    }
}

async fn wait_until_or_cancel(cancellation: &CancellationToken, deadline: Instant) -> bool {
    tokio::select! {
        () = cancellation.cancelled() => true,
        () = sleep_until(deadline) => false,
    }
}

fn validate_endpoint(endpoint: &str) -> Result<(), PrivateRealtimeError> {
    if endpoint == UPBIT_PRIVATE_WEBSOCKET_ENDPOINT {
        return verify_private_websocket_endpoint(endpoint)
            .map_err(|_| PrivateRealtimeError::EndpointRejected);
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        let parsed =
            reqwest::Url::parse(endpoint).map_err(|_| PrivateRealtimeError::EndpointRejected)?;
        if parsed.scheme() == "ws"
            && parsed.host_str() == Some("127.0.0.1")
            && parsed.port().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.path() == "/websocket/v1/private"
            && parsed.query().is_none()
            && parsed.fragment().is_none()
        {
            return Ok(());
        }
    }
    Err(PrivateRealtimeError::EndpointRejected)
}

fn private_request(
    client: &UpbitPrivateClient,
    endpoint: &str,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, PrivateRealtimeError> {
    validate_endpoint(endpoint)?;
    let mut request = endpoint
        .into_client_request()
        .map_err(|_| PrivateRealtimeError::EndpointRejected)?;
    let authorization = client
        .private_websocket_authorization_header()
        .map_err(|_| PrivateRealtimeError::Authentication)?;
    request
        .headers_mut()
        .insert(reqwest::header::AUTHORIZATION, authorization);
    Ok(request)
}

fn websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_PRIVATE_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_PRIVATE_MESSAGE_BYTES))
        .read_buffer_size(16 * 1024)
        .write_buffer_size(4 * 1024)
        .max_write_buffer_size(8 * 1024)
}

// The WS client may receive only the rejection headers. Ask the existing
// signed read-only account endpoint once for a specific authorization reason.
// A successful GET cannot reopen the gate or certify a failed WebSocket.
pub(super) async fn diagnose_rejected_upgrade(
    client: &UpbitPrivateClient,
    cancellation: &CancellationToken,
    original: RealtimeFeedFailureCode,
) -> RealtimeFeedFailureCode {
    tokio::select! {
        biased;
        () = cancellation.cancelled() => original,
        result = timeout(Duration::from_secs(3), client.get_accounts()) => {
            if let Ok(Err(ClientError::Api { status: 401 | 403, body })) = result {
                let detail = authorization_failure(body.as_bytes());
                if detail != RealtimeFeedFailureCode::Authentication {
                    return detail;
                }
            }
            original
        }
    }
}

async fn send_subscription(
    socket: &mut PrivateWebSocket,
    cancellation: &CancellationToken,
) -> Result<(), SessionFailure> {
    let ticket = generate_nonce().map_err(|_| SessionFailure::Subscription)?;
    let request = serde_json::json!([
        {"ticket": ticket},
        {"type": "myOrder", "codes": []},
        {"type": "myAsset"},
        {"format": "DEFAULT"}
    ]);
    let payload = serde_json::to_string(&request).map_err(|_| SessionFailure::Subscription)?;
    if payload.len() > MAX_SUBSCRIPTION_BYTES {
        return Err(SessionFailure::Subscription);
    }
    send_or_cancel(socket, Message::Text(payload.into()), cancellation).await
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "one generation-scoped bootstrap transaction couples its bounded REST baseline, socket buffer, and delivery fence"
)]
async fn bootstrap(
    client: &UpbitPrivateClient,
    socket: &mut PrivateWebSocket,
    cancellation: &CancellationToken,
    producer: &PrivateRealtimeProducer,
    generation: u64,
    timing: SessionTiming,
    stream_sequence: &mut u64,
    recent_order_ids: &mut RecentOrderIdentities,
) -> Result<Heartbeat, SessionFailure> {
    let byte_budget = Arc::new(PrivateBaselineByteBudget::new());
    let baseline_budget = Arc::clone(&byte_budget);
    let baseline_client = client.clone();
    let baseline = async move {
        timeout(timing.baseline_timeout, async move {
            let (balances, open_orders, response_bytes) = baseline_client
                .get_private_account_baseline_bounded(baseline_budget)
                .await
                .map_err(|error| map_baseline_error(&error))?;
            Ok::<_, SessionFailure>((balances, open_orders, response_bytes))
        })
        .await
        .map_err(|_| SessionFailure::Baseline)?
    };
    tokio::pin!(baseline);
    let mut buffered = VecDeque::with_capacity(MAX_BOOTSTRAP_EVENTS);
    let mut buffered_event_bytes = 0usize;
    let mut heartbeat = Heartbeat::new(timing.ping_interval, timing.pong_timeout);

    let (balances, open_orders, rest_response_bytes) = loop {
        tokio::select! {
            () = cancellation.cancelled() => return Err(SessionFailure::Cancelled),
            () = producer.events.closed() => return Err(SessionFailure::ConsumerClosed),
            _ = heartbeat.interval.tick() => send_ping(socket, &mut heartbeat, cancellation).await?,
            () = wait_for_pong(heartbeat.pending_pong) => return Err(SessionFailure::PongTimeout),
            result = &mut baseline => break result?,
            incoming = socket.next() => {
                match read_private_message(incoming)? {
                    Incoming::Control(ControlMessage::Ping(payload)) => {
                        send_or_cancel(socket, Message::Pong(payload), cancellation).await?;
                    }
                    Incoming::Control(ControlMessage::Pong) => {
                        heartbeat.pending_pong = None;
                        producer
                            .readiness
                            .record_pong(generation)
                            .map_err(map_readiness_failure)?;
                    }
                    Incoming::Data(bytes) => {
                        byte_budget
                            .record(bytes.len())
                            .map_err(|_| SessionFailure::BootstrapByteLimit)?;
                        buffered_event_bytes = buffered_event_bytes
                            .checked_add(bytes.len())
                            .ok_or(SessionFailure::BootstrapByteLimit)?;
                        *stream_sequence = stream_sequence
                            .checked_add(1)
                            .ok_or(SessionFailure::Protocol)?;
                        let mut event = decode_event(&bytes, generation, UtcTimestamp::now())
                            .map_err(DecodeFailure::session_failure)?;
                        set_stream_sequence(&mut event, *stream_sequence);
                        if buffered.len() >= MAX_BOOTSTRAP_EVENTS {
                            return Err(SessionFailure::OutputBackpressure);
                        }
                        buffered.push_back(event);
                    }
                    Incoming::Control(ControlMessage::Closed) => return Err(SessionFailure::Disconnected),
                }
            }
        }
    };

    let baseline = PrivateAccountEvent::Baseline {
        baseline: PrivateAccountBaseline {
            generation,
            observed_at_utc: UtcTimestamp::now(),
            rest_response_bytes,
            buffered_event_bytes,
            aggregate_bytes_used: byte_budget.used(),
            aggregate_byte_limit: MAX_PRIVATE_BASELINE_BYTES,
            open_orders_complete: true,
            closed_order_history_complete: false,
            gap_reconciliation_required: generation > 1,
            balances,
            open_orders,
        },
        history_scope: PrivateOrderHistoryScope::OpenOrdersOnly,
    };
    let publication_deadline = Instant::now() + PRIVATE_BOOTSTRAP_DELIVERY_TIMEOUT;
    send_bootstrap_event(
        producer,
        generation,
        baseline,
        cancellation,
        publication_deadline,
    )
    .await?;
    for event in buffered {
        if is_duplicate_order(&event, recent_order_ids) {
            continue;
        }
        producer
            .readiness
            .record_message(&event)
            .map_err(map_readiness_failure)?;
        send_bootstrap_event(
            producer,
            generation,
            event,
            cancellation,
            publication_deadline,
        )
        .await?;
    }
    producer
        .readiness
        .mark_recovering(generation)
        .map_err(map_readiness_failure)?;
    send_bootstrap_event(
        producer,
        generation,
        PrivateAccountEvent::BootstrapComplete {
            generation,
            gap_reconciliation_required: generation > 1,
            known_order_readbacks_required: true,
            closed_order_history_complete: false,
        },
        cancellation,
        publication_deadline,
    )
    .await?;
    Ok(heartbeat)
}

async fn stream_live(
    socket: &mut PrivateWebSocket,
    cancellation: &CancellationToken,
    producer: &PrivateRealtimeProducer,
    generation: u64,
    mut heartbeat: Heartbeat,
    stream_sequence: &mut u64,
    recent_order_ids: &mut RecentOrderIdentities,
) -> Result<(), SessionFailure> {
    let mut generations = producer.readiness.subscribe_generation();
    if *generations.borrow() != generation {
        return Err(SessionFailure::ExternallyInvalidated);
    }
    loop {
        tokio::select! {
            () = cancellation.cancelled() => return Err(SessionFailure::Cancelled),
            () = producer.events.closed() => return Err(SessionFailure::ConsumerClosed),
            changed = generations.changed() => {
                if changed.is_err() || *generations.borrow_and_update() != generation {
                    return Err(SessionFailure::ExternallyInvalidated);
                }
            }
            _ = heartbeat.interval.tick() => send_ping(socket, &mut heartbeat, cancellation).await?,
            () = wait_for_pong(heartbeat.pending_pong) => return Err(SessionFailure::PongTimeout),
            incoming = socket.next() => {
                match read_private_message(incoming)? {
                    Incoming::Control(ControlMessage::Ping(payload)) => {
                        send_or_cancel(socket, Message::Pong(payload), cancellation).await?;
                    }
                    Incoming::Control(ControlMessage::Pong) => {
                        heartbeat.pending_pong = None;
                        producer
                            .readiness
                            .record_pong(generation)
                            .map_err(map_readiness_failure)?;
                    }
                    Incoming::Data(bytes) => {
                        *stream_sequence = stream_sequence
                            .checked_add(1)
                            .ok_or(SessionFailure::Protocol)?;
                        let mut event = decode_event(&bytes, generation, UtcTimestamp::now())
                            .map_err(DecodeFailure::session_failure)?;
                        set_stream_sequence(&mut event, *stream_sequence);
                        if is_duplicate_order(&event, recent_order_ids) {
                            continue;
                        }
                        producer
                            .readiness
                            .record_message(&event)
                            .map_err(map_readiness_failure)?;
                        emit_event(producer, generation, event)?;
                    }
                    Incoming::Control(ControlMessage::Closed) => return Err(SessionFailure::Disconnected),
                }
            }
        }
    }
}

fn emit_event(
    producer: &PrivateRealtimeProducer,
    generation: u64,
    event: PrivateAccountEvent,
) -> Result<(), SessionFailure> {
    if producer.readiness.generation() != generation {
        return Err(SessionFailure::ExternallyInvalidated);
    }
    match producer.events.try_send(event) {
        Ok(()) => Ok(()),
        Err(mpsc::error::TrySendError::Full(_)) => Err(SessionFailure::OutputBackpressure),
        Err(mpsc::error::TrySendError::Closed(_)) => Err(SessionFailure::ConsumerClosed),
    }
}

fn map_readiness_failure(error: PrivateRealtimeError) -> SessionFailure {
    match error {
        PrivateRealtimeError::StaleGeneration => SessionFailure::ExternallyInvalidated,
        PrivateRealtimeError::OwnerDisabled => SessionFailure::OwnerDisabled,
        _ => SessionFailure::Protocol,
    }
}

async fn send_bootstrap_event(
    producer: &PrivateRealtimeProducer,
    generation: u64,
    event: PrivateAccountEvent,
    cancellation: &CancellationToken,
    publication_deadline: Instant,
) -> Result<(), SessionFailure> {
    let mut generations = producer.readiness.subscribe_generation();
    if *generations.borrow() != generation {
        return Err(SessionFailure::ExternallyInvalidated);
    }
    tokio::select! {
        () = cancellation.cancelled() => Err(SessionFailure::Cancelled),
        changed = generations.changed() => {
            if changed.is_err() || *generations.borrow_and_update() != generation {
                Err(SessionFailure::ExternallyInvalidated)
            } else {
                Err(SessionFailure::Protocol)
            }
        }
        result = timeout_at(publication_deadline, producer.events.send(event)) => {
            match result {
                Err(_) => Err(SessionFailure::OutputBackpressure),
                Ok(Err(_)) => Err(SessionFailure::ConsumerClosed),
                Ok(Ok(())) => Ok(()),
            }
        }
    }
}

struct Heartbeat {
    interval: Interval,
    timeout: Duration,
    pending_pong: Option<Instant>,
}

impl Heartbeat {
    fn new(interval_duration: Duration, timeout_duration: Duration) -> Self {
        let start = Instant::now() + interval_duration;
        let mut interval = interval_at(start, interval_duration);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            interval,
            timeout: timeout_duration,
            pending_pong: None,
        }
    }
}

async fn send_ping(
    socket: &mut PrivateWebSocket,
    heartbeat: &mut Heartbeat,
    cancellation: &CancellationToken,
) -> Result<(), SessionFailure> {
    if heartbeat.pending_pong.is_some() {
        return Err(SessionFailure::PongTimeout);
    }
    send_or_cancel(socket, Message::Ping(Vec::new().into()), cancellation).await?;
    heartbeat.pending_pong = Some(Instant::now() + heartbeat.timeout);
    Ok(())
}

async fn send_or_cancel(
    socket: &mut PrivateWebSocket,
    message: Message,
    cancellation: &CancellationToken,
) -> Result<(), SessionFailure> {
    tokio::select! {
        () = cancellation.cancelled() => Err(SessionFailure::Cancelled),
        result = timeout(PRIVATE_SEND_TIMEOUT, socket.send(message)) => match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(SessionFailure::Disconnected),
        },
    }
}

async fn close_socket(socket: &mut PrivateWebSocket) {
    let _ = timeout(Duration::from_millis(250), socket.close(None)).await;
}

async fn wait_for_pong(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending::<()>().await,
    }
}

enum ControlMessage {
    Ping(tokio_tungstenite::tungstenite::Bytes),
    Pong,
    Closed,
}

enum Incoming {
    Control(ControlMessage),
    Data(Vec<u8>),
}

fn read_private_message(
    incoming: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
) -> Result<Incoming, SessionFailure> {
    match incoming {
        None | Some(Err(_)) => Err(SessionFailure::Disconnected),
        Some(Ok(Message::Text(text))) => {
            if text.len() > MAX_PRIVATE_MESSAGE_BYTES {
                return Err(SessionFailure::Protocol);
            }
            Ok(Incoming::Data(text.as_bytes().to_vec()))
        }
        Some(Ok(Message::Binary(bytes))) => {
            if bytes.len() > MAX_PRIVATE_MESSAGE_BYTES {
                return Err(SessionFailure::Protocol);
            }
            Ok(Incoming::Data(bytes.to_vec()))
        }
        Some(Ok(Message::Ping(payload))) => Ok(Incoming::Control(ControlMessage::Ping(payload))),
        Some(Ok(Message::Pong(_))) => Ok(Incoming::Control(ControlMessage::Pong)),
        Some(Ok(Message::Close(_))) => Ok(Incoming::Control(ControlMessage::Closed)),
        Some(Ok(Message::Frame(_))) => Err(SessionFailure::Protocol),
    }
}

impl DecodeFailure {
    const fn session_failure(self) -> SessionFailure {
        match self {
            Self::Protocol => SessionFailure::Protocol,
            Self::Authentication(code) => SessionFailure::Authentication(code),
        }
    }
}

fn is_duplicate_order(event: &PrivateAccountEvent, recent: &mut RecentOrderIdentities) -> bool {
    match event {
        PrivateAccountEvent::OrderObserved(observation) => {
            !recent.insert(observation.identity.clone())
        }
        _ => false,
    }
}

fn set_stream_sequence(event: &mut PrivateAccountEvent, sequence: u64) {
    match event {
        PrivateAccountEvent::OrderObserved(observation) => {
            observation.stream_sequence = sequence;
        }
        PrivateAccountEvent::AssetObserved(observation) => {
            observation.stream_sequence = sequence;
        }
        PrivateAccountEvent::Baseline { .. } | PrivateAccountEvent::BootstrapComplete { .. } => {}
    }
}

pub(super) struct RecentOrderIdentities {
    capacity: usize,
    identities: HashSet<PrivateOrderEventIdentity>,
    order: VecDeque<PrivateOrderEventIdentity>,
}

impl RecentOrderIdentities {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            capacity,
            identities: HashSet::with_capacity(capacity),
            order: VecDeque::with_capacity(capacity),
        }
    }

    fn insert(&mut self, identity: PrivateOrderEventIdentity) -> bool {
        if self.identities.contains(&identity) {
            return false;
        }
        if self.order.len() == self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.identities.remove(&oldest);
        }
        self.identities.insert(identity.clone());
        self.order.push_back(identity);
        true
    }
}

#[cfg(test)]
mod tests;
