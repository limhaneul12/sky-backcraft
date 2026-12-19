//! Bounded public HTTP transport admission and lifecycle controls.
//!
//! This module owns connection/request resource limits only. Durable job
//! admission, idempotency and shutdown ordering remain with their application
//! owners.

use axum::{
    Router,
    body::{Body, BodyDataStream, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use std::{
    collections::VecDeque,
    future::Future as _,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{Notify, OwnedSemaphorePermit, Semaphore},
    time::{Instant, Sleep},
};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

pub const MAX_OPEN_CONNECTIONS: usize = 16;
pub const MAX_INFLIGHT_REQUESTS: usize = 8;
pub const MAX_REQUESTS_PER_SECOND: u64 = 20;
pub const MAX_DESKTOP_INFLIGHT_REQUESTS: usize = 32;
pub const MAX_DESKTOP_REQUESTS_PER_SECOND: u64 = 200;
/// One `backcraft call|tools|tool-schema` invocation costs at least three requests
/// (initialize, initialized, one list/call). A sequential shell loop is bounded by
/// process start plus initialize at roughly 50 invocations/s, i.e. ~150 requests/s.
pub const MAX_CLI_REQUESTS_PER_SECOND: u64 = 200;
pub const MAX_REQUEST_BODY_BYTES: usize = 262_144;
pub const MAX_RESPONSE_BYTES: usize = 524_288;
pub const CONNECTION_IDLE: Duration = Duration::from_secs(30);
pub const ABSOLUTE_CONNECTION_LIFETIME: Duration = Duration::from_secs(120);
pub const REQUEST_DEADLINE: Duration = Duration::from_secs(20);
pub const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(30);

const REQUEST_ID_HEADER: header::HeaderName = header::HeaderName::from_static("x-request-id");
const LOG_EVENTS_PER_SECOND: u64 = 20;

/// Fixed public transport ceilings. Public requests cannot raise these limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportLimits {
    pub max_open_connections: usize,
    pub max_inflight_requests: usize,
    pub max_requests_per_second: u64,
    pub max_request_body_bytes: usize,
    pub max_response_bytes: usize,
    pub connection_idle: Duration,
    pub absolute_connection_lifetime: Duration,
    pub request_deadline: Duration,
    pub shutdown_deadline: Duration,
}

impl TransportLimits {
    /// Dedicated loopback desktop workstation limits.
    #[must_use]
    pub fn desktop_loopback() -> Self {
        Self {
            max_open_connections: 64,
            max_inflight_requests: MAX_DESKTOP_INFLIGHT_REQUESTS,
            max_requests_per_second: MAX_DESKTOP_REQUESTS_PER_SECOND,
            max_request_body_bytes: 4 * 1024 * 1024,
            max_response_bytes: 16 * 1024 * 1024,
            connection_idle: Duration::from_secs(300),
            absolute_connection_lifetime: Duration::from_hours(24),
            request_deadline: Duration::from_secs(120),
            shutdown_deadline: SHUTDOWN_DEADLINE,
        }
    }

    /// Loopback, token-gated CLI lane: the public connection, in-flight, size and
    /// time bounds, with a request rate sized for scripted local invocations.
    #[must_use]
    pub fn cli_loopback() -> Self {
        Self {
            max_requests_per_second: MAX_CLI_REQUESTS_PER_SECOND,
            ..Self::default()
        }
    }
}

impl Default for TransportLimits {
    fn default() -> Self {
        Self {
            max_open_connections: MAX_OPEN_CONNECTIONS,
            max_inflight_requests: MAX_INFLIGHT_REQUESTS,
            max_requests_per_second: MAX_REQUESTS_PER_SECOND,
            max_request_body_bytes: MAX_REQUEST_BODY_BYTES,
            max_response_bytes: MAX_RESPONSE_BYTES,
            connection_idle: CONNECTION_IDLE,
            absolute_connection_lifetime: ABSOLUTE_CONNECTION_LIFETIME,
            request_deadline: REQUEST_DEADLINE,
            shutdown_deadline: SHUTDOWN_DEADLINE,
        }
    }
}

/// Low-cardinality native counters for capacity and shutdown evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransportSnapshot {
    pub active_connections: u64,
    pub active_requests: u64,
    pub accepted_requests: u64,
    pub rejected_connections: u64,
    pub rejected_requests: u64,
    pub timed_out_connections: u64,
    pub timed_out_requests: u64,
    pub response_limit_rejections: u64,
    pub admission_stopped: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainOutcome {
    Drained,
    TimedOut(TransportSnapshot),
}

#[derive(Debug)]
struct WindowCounter {
    events: VecDeque<Instant>,
}

impl WindowCounter {
    fn new() -> Self {
        Self {
            events: VecDeque::new(),
        }
    }

    fn try_take(&mut self, now: Instant, limit: u64) -> bool {
        while self
            .events
            .front()
            .is_some_and(|started_at| now.duration_since(*started_at) >= Duration::from_secs(1))
        {
            self.events.pop_front();
        }
        if u64::try_from(self.events.len()).unwrap_or(u64::MAX) >= limit {
            return false;
        }
        self.events.push_back(now);
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestLane {
    Public,
    Desktop,
}

impl RequestLane {
    fn from_path(path: &str) -> Self {
        if path.starts_with("/desktop/") {
            Self::Desktop
        } else {
            Self::Public
        }
    }
}

/// Shared process-wide transport admission state.
pub struct TransportState {
    limits: TransportLimits,
    connection_slots: Arc<Semaphore>,
    request_slots: Arc<Semaphore>,
    status_stream_slots: Arc<Semaphore>,
    request_rate: Mutex<WindowCounter>,
    desktop_request_slots: Arc<Semaphore>,
    desktop_status_stream_slots: Arc<Semaphore>,
    desktop_request_rate: Mutex<WindowCounter>,
    log_budget: Mutex<WindowCounter>,
    connection_shutdown: CancellationToken,
    admission_stopped: AtomicBool,
    next_request_id: AtomicU64,
    active_connections: AtomicU64,
    active_requests: AtomicU64,
    accepted_requests: AtomicU64,
    rejected_connections: AtomicU64,
    rejected_requests: AtomicU64,
    timed_out_connections: AtomicU64,
    timed_out_requests: AtomicU64,
    response_limit_rejections: AtomicU64,
    drain_notify: Notify,
}

impl TransportState {
    #[must_use]
    fn new(limits: TransportLimits) -> Self {
        Self {
            limits,
            connection_slots: Arc::new(Semaphore::new(limits.max_open_connections)),
            request_slots: Arc::new(Semaphore::new(limits.max_inflight_requests)),
            // Long-lived status observers must leave one slot for ordinary RPC.
            status_stream_slots: Arc::new(Semaphore::new(
                limits.max_inflight_requests.saturating_sub(1),
            )),
            request_rate: Mutex::new(WindowCounter::new()),
            desktop_request_slots: Arc::new(Semaphore::new(MAX_DESKTOP_INFLIGHT_REQUESTS)),
            desktop_status_stream_slots: Arc::new(Semaphore::new(
                MAX_DESKTOP_INFLIGHT_REQUESTS.saturating_sub(1),
            )),
            desktop_request_rate: Mutex::new(WindowCounter::new()),
            log_budget: Mutex::new(WindowCounter::new()),
            connection_shutdown: CancellationToken::new(),
            admission_stopped: AtomicBool::new(false),
            next_request_id: AtomicU64::new(1),
            active_connections: AtomicU64::new(0),
            active_requests: AtomicU64::new(0),
            accepted_requests: AtomicU64::new(0),
            rejected_connections: AtomicU64::new(0),
            rejected_requests: AtomicU64::new(0),
            timed_out_connections: AtomicU64::new(0),
            timed_out_requests: AtomicU64::new(0),
            response_limit_rejections: AtomicU64::new(0),
            drain_notify: Notify::new(),
        }
    }

    #[must_use]
    pub fn limits(&self) -> TransportLimits {
        self.limits
    }

    #[must_use]
    pub fn snapshot(&self) -> TransportSnapshot {
        TransportSnapshot {
            active_connections: self.active_connections.load(Ordering::Relaxed),
            active_requests: self.active_requests.load(Ordering::Relaxed),
            accepted_requests: self.accepted_requests.load(Ordering::Relaxed),
            rejected_connections: self.rejected_connections.load(Ordering::Relaxed),
            rejected_requests: self.rejected_requests.load(Ordering::Relaxed),
            timed_out_connections: self.timed_out_connections.load(Ordering::Relaxed),
            timed_out_requests: self.timed_out_requests.load(Ordering::Relaxed),
            response_limit_rejections: self.response_limit_rejections.load(Ordering::Relaxed),
            admission_stopped: self.admission_stopped.load(Ordering::Acquire),
        }
    }

    pub fn stop_admission(&self) {
        self.admission_stopped.store(true, Ordering::Release);
        self.connection_shutdown.cancel();
        let snapshot = self.snapshot();
        tracing::info!(
            target: "backcraft::transport",
            event = "stop_admission",
            active_connections = snapshot.active_connections,
            active_requests = snapshot.active_requests,
        );
    }

    #[must_use]
    pub fn admission_stopped(&self) -> bool {
        self.admission_stopped.load(Ordering::Acquire)
    }

    pub async fn wait_for_drain(&self, deadline: Duration) -> DrainOutcome {
        let expires_at = Instant::now() + deadline;
        loop {
            let snapshot = self.snapshot();
            if snapshot.active_connections == 0 && snapshot.active_requests == 0 {
                return DrainOutcome::Drained;
            }

            let notified = self.drain_notify.notified();
            let snapshot = self.snapshot();
            if snapshot.active_connections == 0 && snapshot.active_requests == 0 {
                return DrainOutcome::Drained;
            }
            if tokio::time::timeout_at(expires_at, notified).await.is_err() {
                return DrainOutcome::TimedOut(self.snapshot());
            }
        }
    }

    fn next_correlation_id(&self) -> RequestCorrelationId {
        let sequence = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        RequestCorrelationId(Arc::from(format!("req-{sequence:016x}")))
    }

    #[cfg(test)]
    fn try_admit_request(self: &Arc<Self>) -> Result<RequestPermit, AdmissionRejection> {
        self.try_admit_lane(RequestLane::Public)
    }

    fn try_admit_lane(
        self: &Arc<Self>,
        lane: RequestLane,
    ) -> Result<RequestPermit, AdmissionRejection> {
        if self.admission_stopped() {
            self.reject_request("admission_stopped");
            return Err(AdmissionRejection::Stopped);
        }
        let (rate_window, rate_limit, slot_pool) = match lane {
            RequestLane::Public => (
                &self.request_rate,
                self.limits.max_requests_per_second,
                &self.request_slots,
            ),
            RequestLane::Desktop => (
                &self.desktop_request_rate,
                MAX_DESKTOP_REQUESTS_PER_SECOND,
                &self.desktop_request_slots,
            ),
        };
        if !lock_unpoisoned(rate_window).try_take(Instant::now(), rate_limit) {
            self.reject_request("rate_limit");
            return Err(AdmissionRejection::Rate);
        }
        let permit = slot_pool.clone().try_acquire_owned().map_err(|_| {
            self.reject_request("inflight_limit");
            AdmissionRejection::Inflight
        })?;
        self.active_requests.fetch_add(1, Ordering::Relaxed);
        self.accepted_requests.fetch_add(1, Ordering::Relaxed);
        Ok(RequestPermit {
            state: Arc::clone(self),
            lane,
            _permit: permit,
        })
    }

    fn reject_connection(&self) {
        self.rejected_connections.fetch_add(1, Ordering::Relaxed);
        self.emit_bounded_rejection("connection_limit");
    }

    fn connection_opened(&self) {
        if lock_unpoisoned(&self.log_budget).try_take(Instant::now(), LOG_EVENTS_PER_SECOND) {
            tracing::info!(
                target: "backcraft::transport",
                event = "connection_open",
                active_connections = self.active_connections.load(Ordering::Relaxed),
            );
        }
    }

    fn connection_closed(&self, close_category: &'static str) {
        if lock_unpoisoned(&self.log_budget).try_take(Instant::now(), LOG_EVENTS_PER_SECOND) {
            tracing::info!(
                target: "backcraft::transport",
                event = "connection_close",
                close_category,
                active_connections = self.active_connections.load(Ordering::Relaxed),
            );
        }
    }

    fn reject_request(&self, reason: &'static str) {
        self.rejected_requests.fetch_add(1, Ordering::Relaxed);
        self.emit_bounded_rejection(reason);
    }

    fn emit_bounded_rejection(&self, reason: &'static str) {
        if lock_unpoisoned(&self.log_budget).try_take(Instant::now(), LOG_EVENTS_PER_SECOND) {
            let snapshot = self.snapshot();
            tracing::warn!(
                target: "backcraft::transport",
                event = "transport_rejected",
                rejection_reason = reason,
                active_connections = snapshot.active_connections,
                active_requests = snapshot.active_requests,
            );
        }
    }

    fn connection_timed_out(&self, reason: &'static str) {
        self.timed_out_connections.fetch_add(1, Ordering::Relaxed);
        if lock_unpoisoned(&self.log_budget).try_take(Instant::now(), LOG_EVENTS_PER_SECOND) {
            tracing::warn!(
                target: "backcraft::transport",
                event = "connection_timeout",
                error_category = reason,
            );
        }
    }
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

struct RequestPermit {
    state: Arc<TransportState>,
    lane: RequestLane,
    _permit: OwnedSemaphorePermit,
}

impl Drop for RequestPermit {
    fn drop(&mut self) {
        self.state.active_requests.fetch_sub(1, Ordering::Relaxed);
        self.state.drain_notify.notify_waiters();
    }
}

/// Server-only proof that the realtime owner already bounds messages and clients.
#[derive(Clone, Copy)]
struct BoundedStatusStream;

pub(crate) fn mark_bounded_status_stream(response: &mut Response) {
    response.extensions_mut().insert(BoundedStatusStream);
}

struct StreamingRequestBody {
    inner: BodyDataStream,
    permits: Option<(RequestPermit, OwnedSemaphorePermit)>,
}

impl futures_util::Stream for StreamingRequestBody {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let next = Pin::new(&mut self.inner).poll_next(context);
        if matches!(next, Poll::Ready(None | Some(Err(_)))) {
            self.permits.take();
        }
        next
    }
}

/// Process-local diagnostic correlation only; this is never authentication.
#[derive(Debug, Clone)]
pub struct RequestCorrelationId(pub Arc<str>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdmissionRejection {
    Stopped,
    Rate,
    Inflight,
}

impl AdmissionRejection {
    fn status(self) -> StatusCode {
        match self {
            Self::Stopped => StatusCode::SERVICE_UNAVAILABLE,
            Self::Rate | Self::Inflight => StatusCode::TOO_MANY_REQUESTS,
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::Stopped => "admission_stopped",
            Self::Rate => "rate_limit",
            Self::Inflight => "inflight_limit",
        }
    }
}

/// Apply bounded admission, response-size and deadline policy to any Axum router.
pub fn apply_limits<S>(router: Router<S>, state: Arc<TransportState>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router.layer(middleware::from_fn_with_state(state, request_limits))
}

async fn request_limits(
    State(state): State<Arc<TransportState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let correlation_id = state.next_correlation_id();
    request.extensions_mut().insert(correlation_id.clone());
    let path = request.uri().path();
    let lane = RequestLane::from_path(path);
    let route_category = route_category(path);
    let method = method_category(request.method());
    let started_at = Instant::now();

    let permit = match state.try_admit_lane(lane) {
        Ok(permit) => permit,
        Err(rejection) => {
            let mut response = sanitized_response(
                rejection.status(),
                "RESOURCE_LIMIT",
                "request admission rejected",
                &correlation_id,
            );
            add_request_id_header(&mut response, &correlation_id);
            record_request(
                &state,
                RequestObservation {
                    event: "request_rejected",
                    correlation_id: &correlation_id,
                    route_category,
                    method,
                    status: response.status(),
                    elapsed: started_at.elapsed(),
                    error_category: rejection.reason(),
                },
            );
            return response;
        }
    };

    let executed = execute_bounded_response(request, next, &state);
    let (event, error_category, mut response) =
        match tokio::time::timeout(state.limits.request_deadline, executed).await {
            Ok(Ok(response)) => {
                let error_category = response_error_category(response.status());
                ("request_complete", error_category, response)
            }
            Ok(Err(ResponseFailure::UnavailableOrTooLarge)) => {
                state
                    .response_limit_rejections
                    .fetch_add(1, Ordering::Relaxed);
                (
                    "request_rejected",
                    "response_limit",
                    sanitized_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "RESOURCE_LIMIT",
                        "response exceeded configured limit",
                        &correlation_id,
                    ),
                )
            }
            Err(_) => {
                state.timed_out_requests.fetch_add(1, Ordering::Relaxed);
                (
                    "request_timeout",
                    "deadline",
                    sanitized_response(
                        StatusCode::GATEWAY_TIMEOUT,
                        "TIMEOUT",
                        "request deadline exceeded; reconcile mutations by request_id",
                        &correlation_id,
                    ),
                )
            }
        };
    let initial_status = response.status();
    response = attach_status_stream_permits(response, permit, &state, &correlation_id);
    let (event, error_category) = if response.status() == initial_status {
        (event, error_category)
    } else {
        ("request_rejected", "inflight_limit")
    };
    add_request_id_header(&mut response, &correlation_id);
    record_request(
        &state,
        RequestObservation {
            event,
            correlation_id: &correlation_id,
            route_category,
            method,
            status: response.status(),
            elapsed: started_at.elapsed(),
            error_category,
        },
    );
    response
}

fn attach_status_stream_permits(
    mut response: Response,
    permit: RequestPermit,
    state: &TransportState,
    correlation: &RequestCorrelationId,
) -> Response {
    if response
        .extensions_mut()
        .remove::<BoundedStatusStream>()
        .is_none()
    {
        drop(permit);
        return response;
    }
    let stream_slots = match permit.lane {
        RequestLane::Public => &state.status_stream_slots,
        RequestLane::Desktop => &state.desktop_status_stream_slots,
    };
    let Ok(stream_permit) = stream_slots.clone().try_acquire_owned() else {
        state.rejected_requests.fetch_add(1, Ordering::Relaxed);
        return sanitized_response(
            StatusCode::TOO_MANY_REQUESTS,
            "RESOURCE_LIMIT",
            "status stream capacity reserved for ordinary requests",
            correlation,
        );
    };
    let (parts, body) = response.into_parts();
    Response::from_parts(
        parts,
        Body::from_stream(StreamingRequestBody {
            inner: body.into_data_stream(),
            permits: Some((permit, stream_permit)),
        }),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponseFailure {
    UnavailableOrTooLarge,
}

async fn execute_bounded_response(
    request: Request,
    next: Next,
    state: &TransportState,
) -> Result<Response, ResponseFailure> {
    let response = next.run(request).await;
    if response.extensions().get::<BoundedStatusStream>().is_some() {
        return Ok(response);
    }
    collect_bounded_response(response, state.limits.max_response_bytes).await
}

async fn collect_bounded_response(
    response: Response,
    max_response_bytes: usize,
) -> Result<Response, ResponseFailure> {
    let (parts, body) = response.into_parts();
    match to_bytes(body, max_response_bytes).await {
        Ok(bytes) => Ok(Response::from_parts(parts, Body::from(bytes))),
        Err(_) => Err(ResponseFailure::UnavailableOrTooLarge),
    }
}

fn sanitized_response(
    status: StatusCode,
    category: &'static str,
    message: &'static str,
    correlation_id: &RequestCorrelationId,
) -> Response {
    let value = serde_json::json!({
        "error": {
            "category": category,
            "message": message,
            "request_id": correlation_id.0.as_ref(),
        }
    });
    let body = match serde_json::to_vec(&value) {
        Ok(body) => body,
        Err(_) => {
            b"{\"error\":{\"category\":\"INTERNAL\",\"message\":\"response serialization failed\"}}"
                .to_vec()
        }
    };
    (status, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

fn add_request_id_header(response: &mut Response, correlation_id: &RequestCorrelationId) {
    if let Ok(value) = HeaderValue::from_str(&correlation_id.0) {
        response.headers_mut().insert(REQUEST_ID_HEADER, value);
    }
}

fn method_category(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::DELETE => "DELETE",
        Method::PATCH => "PATCH",
        Method::HEAD => "HEAD",
        Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    }
}

fn status_class(status: StatusCode) -> &'static str {
    match status.as_u16() / 100 {
        2 => "2xx",
        3 => "3xx",
        4 => "4xx",
        5 => "5xx",
        _ => "other",
    }
}

fn route_category(path: &str) -> &'static str {
    match path {
        "/mcp" | "/public/mcp" => "mcp",
        "/desktop/mcp" => "desktop_mcp",
        "/desktop/realtime/events" => "desktop_realtime_events",
        "/desktop/ui/oauth-grants"
        | "/desktop/ui/oauth-revoke"
        | "/desktop/ui/run-chart-bundle"
        | "/desktop/ui/run-ledger-csv"
        | "/desktop/ui/policy-detail"
        | "/desktop/ui/paper-overview"
        | "/desktop/ui/paper-stop-all"
        | "/desktop/ui/live-ops-bundle"
        | "/desktop/ui/portfolio-overview"
        | "/desktop/ui/session-chart"
        | "/desktop/ui/pnl-waveform"
        | "/desktop/ui/datasets-catalog"
        | "/desktop/ui/storage-prune"
        | "/desktop/ui/resource-delete"
        | "/desktop/ui/policies-overview" => "desktop_ui",
        "/realtime/events" | "/public/realtime/events" => "realtime_events",
        "/token" => "oauth_token",
        "/register" => "oauth_register",
        "/authorize" | "/authorize/approve" => "oauth_authorize",
        "/.well-known/oauth-protected-resource" | "/.well-known/oauth-protected-resource/mcp" => {
            "protected_resource"
        }
        "/.well-known/oauth-authorization-server" => "oauth_server",
        _ => "other",
    }
}

fn response_error_category(status: StatusCode) -> &'static str {
    match status.as_u16() / 100 {
        4 => "client_error",
        5 => "server_error",
        _ => "none",
    }
}

#[derive(Clone, Copy)]
struct RequestObservation<'observation> {
    event: &'static str,
    correlation_id: &'observation RequestCorrelationId,
    route_category: &'static str,
    method: &'static str,
    status: StatusCode,
    elapsed: Duration,
    error_category: &'static str,
}

fn record_request(state: &TransportState, observation: RequestObservation<'_>) {
    let snapshot = state.snapshot();
    let elapsed_ms = u64::try_from(observation.elapsed.as_millis()).unwrap_or(u64::MAX);
    tracing::info!(
        target: "backcraft::transport",
        event = observation.event,
        request_id = %observation.correlation_id.0,
        route_category = observation.route_category,
        method = observation.method,
        status_class = status_class(observation.status),
        status_code = observation.status.as_u16(),
        elapsed_ms,
        error_category = observation.error_category,
        active_connections = snapshot.active_connections,
        active_requests = snapshot.active_requests,
    );
}

/// Axum listener that owns process-wide connection admission.
pub struct BoundedListener {
    listener: TcpListener,
    state: Arc<TransportState>,
}

impl BoundedListener {
    #[must_use]
    pub fn new(listener: TcpListener, limits: TransportLimits) -> Self {
        Self {
            listener,
            state: Arc::new(TransportState::new(limits)),
        }
    }

    #[must_use]
    pub fn state(&self) -> Arc<TransportState> {
        Arc::clone(&self.state)
    }
}

impl axum::serve::Listener for BoundedListener {
    type Io = BoundedIo<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let accepted = self.listener.accept().await;
            let (stream, address) = match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::error!(
                        target: "backcraft::transport",
                        event = "listener_accept_error",
                        error_category = ?error.kind(),
                    );
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            if self.state.admission_stopped() {
                self.state.reject_connection();
                drop(stream);
                continue;
            }
            let Ok(permit) = self.state.connection_slots.clone().try_acquire_owned() else {
                self.state.reject_connection();
                drop(stream);
                continue;
            };
            self.state
                .active_connections
                .fetch_add(1, Ordering::Relaxed);
            self.state.connection_opened();
            return (BoundedIo::new(stream, &self.state, Some(permit)), address);
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

pub struct BoundedIo<I> {
    inner: I,
    state: Arc<TransportState>,
    permit: Option<OwnedSemaphorePermit>,
    idle: Pin<Box<Sleep>>,
    absolute: Pin<Box<Sleep>>,
    shutdown: Pin<Box<WaitForCancellationFutureOwned>>,
    close_category: &'static str,
}

impl<I> BoundedIo<I> {
    fn new(inner: I, state: &Arc<TransportState>, permit: Option<OwnedSemaphorePermit>) -> Self {
        let now = Instant::now();
        Self {
            inner,
            state: Arc::clone(state),
            permit,
            idle: Box::pin(tokio::time::sleep_until(now + state.limits.connection_idle)),
            absolute: Box::pin(tokio::time::sleep_until(
                now + state.limits.absolute_connection_lifetime,
            )),
            shutdown: Box::pin(state.connection_shutdown.clone().cancelled_owned()),
            close_category: "closed",
        }
    }

    fn poll_termination(&mut self, context: &mut Context<'_>) -> Option<&'static str> {
        let category = if self.shutdown.as_mut().poll(context).is_ready() {
            Some("shutdown")
        } else if self.absolute.as_mut().poll(context).is_ready() {
            Some("absolute_lifetime")
        } else if self.idle.as_mut().poll(context).is_ready() {
            Some("idle")
        } else {
            None
        };
        if let Some(category) = category
            && self.close_category == "closed"
        {
            self.close_category = category;
            if category != "shutdown" {
                self.state.connection_timed_out(category);
            }
        }
        category
    }

    fn reset_idle(&mut self) {
        self.idle
            .as_mut()
            .reset(Instant::now() + self.state.limits.connection_idle);
    }
}

impl<I> Drop for BoundedIo<I> {
    fn drop(&mut self) {
        if self.permit.is_some() {
            self.state
                .active_connections
                .fetch_sub(1, Ordering::Relaxed);
            self.state.connection_closed(self.close_category);
            self.state.drain_notify.notify_waiters();
        }
    }
}

impl<I> AsyncRead for BoundedIo<I>
where
    I: AsyncRead + Unpin,
{
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if let Some(category) = this.poll_termination(context) {
            return Poll::Ready(Err(termination_error(category)));
        }
        let filled_before = buffer.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(context, buffer);
        if matches!(result, Poll::Ready(Ok(()))) && buffer.filled().len() > filled_before {
            this.reset_idle();
        }
        result
    }
}

impl<I> AsyncWrite for BoundedIo<I>
where
    I: AsyncWrite + Unpin,
{
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        let this = self.get_mut();
        if let Some(category) = this.poll_termination(context) {
            return Poll::Ready(Err(termination_error(category)));
        }
        let result = Pin::new(&mut this.inner).poll_write(context, buffer);
        if matches!(result, Poll::Ready(Ok(written)) if written > 0) {
            this.reset_idle();
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        let this = self.get_mut();
        if let Some(category) = this.poll_termination(context) {
            return Poll::Ready(Err(termination_error(category)));
        }
        Pin::new(&mut this.inner).poll_flush(context)
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_shutdown(context)
    }
}

fn termination_error(category: &'static str) -> io::Error {
    let kind = if category == "shutdown" {
        io::ErrorKind::Interrupted
    } else {
        io::ErrorKind::TimedOut
    };
    io::Error::new(kind, category)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod desktop_lane_tests {
    use super::*;
    use axum::{routing::post, serve::Listener as _};

    #[tokio::test]
    async fn public_rate_burst_does_not_starve_desktop_and_wait_for_drain_tracks_all_lanes()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let listener = BoundedListener::new(tcp, TransportLimits::default());
        let state = listener.state();
        let endpoint = format!("http://{}", listener.local_addr()?);

        let hold_desktop = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let handler_hold = Arc::clone(&hold_desktop);
        let handler_entered = Arc::clone(&entered);
        let handler_release = Arc::clone(&release);

        let app = Router::new()
            .route("/public/mcp", post(|| async { "public-ok" }))
            .route(
                "/desktop/mcp",
                post(move || {
                    let hold = Arc::clone(&handler_hold);
                    let entered = Arc::clone(&handler_entered);
                    let release = Arc::clone(&handler_release);
                    async move {
                        if hold.swap(false, Ordering::AcqRel) {
                            entered.notify_one();
                            release.notified().await;
                        }
                        "desktop-ok"
                    }
                }),
            );
        let app = apply_limits(app, Arc::clone(&state));
        let stop = CancellationToken::new();
        let server_stop = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(server_stop.cancelled_owned())
                .await
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()?;

        for _ in 0..MAX_REQUESTS_PER_SECOND {
            let response = client.post(format!("{endpoint}/public/mcp")).send().await?;
            assert_eq!(response.status(), StatusCode::OK);
        }
        let throttled = client.post(format!("{endpoint}/public/mcp")).send().await?;
        assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);

        let desktop_ok = client
            .post(format!("{endpoint}/desktop/mcp"))
            .send()
            .await?;
        assert_eq!(desktop_ok.status(), StatusCode::OK);

        hold_desktop.store(true, Ordering::Release);
        let inflight_client = client.clone();
        let inflight_endpoint = endpoint.clone();
        let inflight = tokio::spawn(async move {
            inflight_client
                .post(format!("{inflight_endpoint}/desktop/mcp"))
                .send()
                .await
        });
        entered.notified().await;
        assert_eq!(state.snapshot().active_requests, 1);
        assert!(matches!(
            state.wait_for_drain(Duration::from_millis(20)).await,
            DrainOutcome::TimedOut(snapshot) if snapshot.active_requests == 1
        ));

        release.notify_one();
        let held_response = inflight.await??;
        assert_eq!(held_response.status(), StatusCode::OK);
        drop(held_response);
        drop(client);

        state.stop_admission();
        stop.cancel();
        server.await??;

        assert_eq!(
            state.wait_for_drain(Duration::from_secs(1)).await,
            DrainOutcome::Drained
        );
        assert!(matches!(
            state.try_admit_lane(RequestLane::Desktop),
            Err(AdmissionRejection::Stopped)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn dedicated_desktop_listener_is_unblocked_when_public_connections_are_saturated()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        use tokio::io::AsyncWriteExt as _;

        let public_tcp = TcpListener::bind("127.0.0.1:0").await?;
        let public_listener = BoundedListener::new(public_tcp, TransportLimits::default());
        let public_state = public_listener.state();
        let public_addr = public_listener.local_addr()?;

        let desktop_tcp = TcpListener::bind("127.0.0.1:0").await?;
        let desktop_listener = BoundedListener::new(desktop_tcp, TransportLimits::default());
        let desktop_state = desktop_listener.state();
        let desktop_addr = desktop_listener.local_addr()?;

        let public_app = apply_limits(
            Router::new().route("/mcp", post(|| async { "public-ok" })),
            Arc::clone(&public_state),
        );
        let desktop_app = apply_limits(
            Router::new().route("/desktop/mcp", post(|| async { "desktop-isolated-ok" })),
            Arc::clone(&desktop_state),
        );

        let stop = CancellationToken::new();
        let public_stop = stop.clone();
        let desktop_stop = stop.clone();
        let public_server = tokio::spawn(async move {
            axum::serve(public_listener, public_app)
                .with_graceful_shutdown(public_stop.cancelled_owned())
                .await
        });
        let desktop_server = tokio::spawn(async move {
            axum::serve(desktop_listener, desktop_app)
                .with_graceful_shutdown(desktop_stop.cancelled_owned())
                .await
        });

        // Hold all MAX_OPEN_CONNECTIONS (16) sockets open on the public listener.
        let mut saturated = Vec::with_capacity(MAX_OPEN_CONNECTIONS);
        for _ in 0..MAX_OPEN_CONNECTIONS {
            let mut stream = TcpStream::connect(public_addr).await?;
            // Send partial HTTP request line so hyper holds the connection open.
            stream.write_all(b"POST /mcp HTTP/1.1\r\n").await?;
            saturated.push(stream);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while public_state.snapshot().active_connections < MAX_OPEN_CONNECTIONS as u64 {
            assert!(Instant::now() < deadline, "public slots did not saturate");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Dedicated desktop listener must still respond immediately with zero contention.
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()?;
        let response = client
            .post(format!("http://{desktop_addr}/desktop/mcp"))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.text().await?, "desktop-isolated-ok");
        assert_eq!(route_category("/desktop/ui/oauth-grants"), "desktop_ui");
        assert_eq!(route_category("/desktop/ui/run-chart-bundle"), "desktop_ui");
        assert_eq!(route_category("/desktop/ui/run-ledger-csv"), "desktop_ui");
        assert_eq!(route_category("/desktop/ui/policy-detail"), "desktop_ui");
        assert_eq!(route_category("/desktop/ui/paper-overview"), "desktop_ui");
        assert_eq!(route_category("/desktop/ui/paper-stop-all"), "desktop_ui");
        assert_eq!(route_category("/desktop/ui/live-ops-bundle"), "desktop_ui");
        assert_eq!(route_category("/desktop/ui/resource-delete"), "desktop_ui");
        assert_eq!(
            route_category("/desktop/ui/policies-overview"),
            "desktop_ui"
        );

        drop(saturated);
        drop(client);
        public_state.stop_admission();
        desktop_state.stop_admission();
        stop.cancel();
        public_server.await??;
        desktop_server.await??;
        assert_eq!(
            public_state.wait_for_drain(Duration::from_secs(1)).await,
            DrainOutcome::Drained
        );
        assert_eq!(
            desktop_state.wait_for_drain(Duration::from_secs(1)).await,
            DrainOutcome::Drained
        );
        Ok(())
    }
}
