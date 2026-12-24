//! Authenticated, bounded Upbit private account/order stream.
//!
//! REST snapshots and exact order readbacks remain authoritative. WebSocket
//! observations only trigger Rust-side reconciliation and update private
//! projections; the stream never applies fills or balances to financial state.

mod readiness;
pub mod reconnect_policy;
mod session;
mod wire;

use crate::upbit::client::{UpbitAccountBalance, UpbitOrderDetail, UpbitPrivateClient};
use backcraft_contracts::{
    MarketId, RealtimeFeedFailureCode, RealtimeReconnectSample, RealtimeRetryView,
    RealtimeThroughputSample, UtcTimestamp,
};
use backcraft_market::telemetry::FeedTelemetry;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

#[cfg(any(test, feature = "test-support"))]
pub use session::run_private_account_stream_for_test;
pub use session::{
    SessionTiming, run_private_account_stream, run_private_account_stream_for_generation,
};
pub use wire::authorization_failure;

// A queue holds at most four bounded snapshots (4 MiB each) plus their parsed
// representation; saturation closes readiness and forces a fresh REST baseline.
const PRIVATE_EVENT_CAPACITY: usize = 4;
const MAX_BOOTSTRAP_EVENTS: usize = 256;
const MAX_PRIVATE_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_SUBSCRIPTION_BYTES: usize = 1_024;
const MAX_ASSETS_PER_EVENT: usize = 512;
const MAX_RECENT_ORDER_IDENTITIES: usize = 1_024;
const PRIVATE_BASELINE_TIMEOUT: Duration = Duration::from_secs(120);
const PRIVATE_BOOTSTRAP_DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
const PRIVATE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PRIVATE_SEND_TIMEOUT: Duration = Duration::from_secs(5);
const PRIVATE_MIN_CONNECTION_SPACING: Duration = Duration::from_millis(500);
const PRIVATE_PING_INTERVAL: Duration = Duration::from_secs(30);
const PRIVATE_PONG_TIMEOUT: Duration = Duration::from_secs(15);
const PRIVATE_MIN_BACKOFF: Duration = Duration::from_millis(500);
const PRIVATE_MAX_BACKOFF: Duration = Duration::from_secs(30);

/// State suitable for a bounded status projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrivateRealtimeState {
    Idle,
    Connecting,
    Recovering,
    Ready,
    Stopped,
    Error,
}

/// Safe failure category; provider text and credentials are never retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrivateRealtimeFailure {
    Connect,
    Authentication,
    AuthorizationRejected(RealtimeFeedFailureCode),
    Subscription,
    Protocol,
    Baseline,
    BaselineByteLimit,
    BaselineRecordLimit,
    BootstrapByteLimit,
    Reconciliation,
    OutputBackpressure,
    PongTimeout,
    ConsumerClosed,
    InternalState,
}

impl PrivateRealtimeFailure {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "CONNECT",
            Self::Authentication | Self::AuthorizationRejected(_) => "AUTHENTICATION",
            Self::Subscription => "SUBSCRIPTION",
            Self::Protocol => "PROTOCOL",
            Self::Baseline => "BASELINE",
            Self::BaselineByteLimit => "BASELINE_BYTE_LIMIT",
            Self::BaselineRecordLimit => "BASELINE_RECORD_LIMIT",
            Self::BootstrapByteLimit => "BOOTSTRAP_BYTE_LIMIT",
            Self::Reconciliation => "RECONCILIATION",
            Self::OutputBackpressure => "OUTPUT_BACKPRESSURE",
            Self::PongTimeout => "PONG_TIMEOUT",
            Self::ConsumerClosed => "CONSUMER_CLOSED",
            Self::InternalState => "INTERNAL_STATE",
        }
    }
}

/// Immutable transport health view. Event receive clocks are local; provider
/// event clocks live on each typed observation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivateRealtimeHealth {
    pub state: PrivateRealtimeState,
    pub generation: u64,
    pub connection_count: u32,
    pub subscription_count: u32,
    pub reconnect_count: u64,
    pub dropped_messages: u64,
    pub ready_for_decisions: bool,
    pub received_event_count: u64,
    pub events_last_60s: u64,
    pub disconnect_count: u64,
    pub last_disconnected_at_utc: Option<UtcTimestamp>,
    pub last_reconnect_duration_ms: Option<u64>,
    pub total_downtime_ms: u64,
    pub recent_reconnects: Vec<RealtimeReconnectSample>,
    pub throughput_history: Vec<RealtimeThroughputSample>,
    pub last_received_at_utc: Option<UtcTimestamp>,
    pub(crate) last_order_received_at_utc: Option<UtcTimestamp>,
    pub(crate) last_asset_received_at_utc: Option<UtcTimestamp>,
    pub last_reconciled_at_utc: Option<UtcTimestamp>,
    pub(crate) last_pong_at_utc: Option<UtcTimestamp>,
    pub(crate) order_stream_seen: bool,
    pub(crate) asset_stream_seen: bool,
    pub(crate) last_error: Option<PrivateRealtimeFailure>,
    /// Present only while the stream waits for its next automatic attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RealtimeRetryView>,
}

impl PrivateRealtimeHealth {
    /// Expose only a current, allowlisted reason. Never return the provider body.
    #[must_use]
    pub fn authentication_failure_code(&self) -> Option<RealtimeFeedFailureCode> {
        if self.state != PrivateRealtimeState::Error {
            return None;
        }
        match self.last_error? {
            PrivateRealtimeFailure::Authentication => Some(RealtimeFeedFailureCode::Authentication),
            PrivateRealtimeFailure::AuthorizationRejected(code) => Some(code),
            _ => None,
        }
    }
}

impl Default for PrivateRealtimeHealth {
    fn default() -> Self {
        Self {
            state: PrivateRealtimeState::Idle,
            generation: 0,
            connection_count: 0,
            subscription_count: 0,
            reconnect_count: 0,
            dropped_messages: 0,
            ready_for_decisions: false,
            received_event_count: 0,
            events_last_60s: 0,
            disconnect_count: 0,
            last_disconnected_at_utc: None,
            last_reconnect_duration_ms: None,
            total_downtime_ms: 0,
            recent_reconnects: Vec::new(),
            throughput_history: Vec::new(),
            last_received_at_utc: None,
            last_order_received_at_utc: None,
            last_asset_received_at_utc: None,
            last_reconciled_at_utc: None,
            last_pong_at_utc: None,
            order_stream_seen: false,
            asset_stream_seen: false,
            last_error: None,
            retry: None,
        }
    }
}

struct PrivateReadinessState {
    health: PrivateRealtimeHealth,
    telemetry: FeedTelemetry,
}

struct PrivateReadinessShared {
    gate: AtomicU64,
    stream_owner: AtomicBool,
    readiness_controller_issued: AtomicBool,
    manual_restart_generation: AtomicU64,
    generation_sender: watch::Sender<u64>,
    health: Mutex<PrivateReadinessState>,
    health_sender: watch::Sender<PrivateRealtimeHealth>,
}

/// Synchronous generation fence shared by every clone of one private client.
/// The stream invalidates it before reconnect/resync; Main opens it only after
/// durable baseline publication and exact readbacks for buffered orders.
#[derive(Clone)]
pub struct PrivateReadinessFence {
    shared: Arc<PrivateReadinessShared>,
}

/// Provider identity for one order/trade observation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrivateOrderEventIdentity {
    Trade {
        trade_uuid: String,
    },
    OrderState {
        order_uuid: String,
        state: PrivateOrderState,
        provider_timestamp_ms: u64,
        event_payload_hash: String,
    },
}

/// Normalized side from a private provider order event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrivateOrderSide {
    Bid,
    Ask,
}

/// Provider order states accepted by the current Upbit private stream contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivateOrderState {
    Wait,
    Watch,
    Trade,
    Done,
    Cancel,
    Prevented,
}

/// Typed provider order observation. It is never a fill/accounting fact: Main
/// exact-reads known identifiers before durable reconciliation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivateOrderObservation {
    pub generation: u64,
    pub stream_sequence: u64,
    pub identity: PrivateOrderEventIdentity,
    pub order_uuid: String,
    pub client_identifier: Option<String>,
    pub market: MarketId,
    pub side: PrivateOrderSide,
    pub order_type: String,
    pub state: PrivateOrderState,
    pub price: Option<Decimal>,
    pub average_price: Option<Decimal>,
    pub volume: Option<Decimal>,
    pub remaining_volume: Option<Decimal>,
    pub executed_volume: Option<Decimal>,
    pub trades_count: Option<u64>,
    pub reserved_fee: Option<Decimal>,
    pub remaining_fee: Option<Decimal>,
    pub paid_fee: Option<Decimal>,
    pub locked: Option<Decimal>,
    pub executed_funds: Option<Decimal>,
    pub trade_fee: Option<Decimal>,
    pub is_maker: Option<bool>,
    pub smp_type: Option<String>,
    pub prevented_volume: Option<Decimal>,
    pub prevented_locked: Option<Decimal>,
    pub provider_order_at_utc: UtcTimestamp,
    pub provider_trade_at_utc: Option<UtcTimestamp>,
    pub provider_at_utc: UtcTimestamp,
    pub received_at_utc: UtcTimestamp,
}

/// Exact-decimal balance observation carried by a myAsset update.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivateAssetBalance {
    pub currency: String,
    pub balance: Decimal,
    pub locked: Decimal,
}

/// A myAsset event is a change signal; REST refresh supplies the authoritative balance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivateAssetObservation {
    pub generation: u64,
    pub stream_sequence: u64,
    pub asset_uuid: String,
    pub event_payload_hash: String,
    pub assets: Vec<PrivateAssetBalance>,
    pub provider_asset_at_utc: UtcTimestamp,
    pub provider_at_utc: UtcTimestamp,
    pub received_at_utc: UtcTimestamp,
}

/// Full bounded REST baseline sent before buffered private stream observations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivateAccountBaseline {
    pub generation: u64,
    pub observed_at_utc: UtcTimestamp,
    pub(crate) rest_response_bytes: usize,
    pub(crate) buffered_event_bytes: usize,
    pub(crate) aggregate_bytes_used: usize,
    pub(crate) aggregate_byte_limit: usize,
    pub open_orders_complete: bool,
    pub closed_order_history_complete: bool,
    pub gap_reconciliation_required: bool,
    pub balances: Vec<UpbitAccountBalance>,
    pub open_orders: Vec<UpbitOrderDetail>,
}

/// The current REST snapshot proves the active open-order set only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivateOrderHistoryScope {
    OpenOrdersOnly,
}

/// Immutable event ordering contract for the single configured live account.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrivateAccountEvent {
    Baseline {
        baseline: PrivateAccountBaseline,
        history_scope: PrivateOrderHistoryScope,
    },
    OrderObserved(Box<PrivateOrderObservation>),
    AssetObserved(PrivateAssetObservation),
    BootstrapComplete {
        generation: u64,
        gap_reconciliation_required: bool,
        known_order_readbacks_required: bool,
        closed_order_history_complete: bool,
    },
}

/// Caller-owned producer half. Main retains the async task and joins it through
/// `JobRuntime`; this type owns only bounded channels and the shared fence.
#[derive(Clone)]
pub struct PrivateRealtimeProducer {
    events: mpsc::Sender<PrivateAccountEvent>,
    readiness: PrivateReadinessFence,
}

/// Read-only projections consumed by Main and the durable owner, with the
/// ready side of the fence for the component that publishes the baseline.
pub struct PrivateRealtimeConsumer {
    pub events: mpsc::Receiver<PrivateAccountEvent>,
    pub health: watch::Receiver<PrivateRealtimeHealth>,
    pub readiness: PrivateReadinessController,
}

/// The ready side of one [`PrivateReadinessFence`]: the only public way to
/// admit a generation for order effects (`mark_ready`) or to refresh its
/// reconciliation clock (`record_reconciled`).
///
/// It is not `Clone` and has no public constructor.
/// [`private_account_realtime_channels`] issues it inside the consumer it
/// returns, once per fence; a second request for the same fence is refused
/// with [`PrivateRealtimeError::ReadinessControllerAlreadyIssued`]. The
/// consumer belongs to the component that publishes the durable baseline and
/// reads back buffered orders. Reads and the closing transitions stay on the
/// shared fence, reachable through `Deref`.
pub struct PrivateReadinessController {
    fence: PrivateReadinessFence,
}

impl PrivateReadinessController {
    fn issue(fence: PrivateReadinessFence) -> Result<Self, PrivateRealtimeError> {
        if fence
            .shared
            .readiness_controller_issued
            .swap(true, Ordering::AcqRel)
        {
            return Err(PrivateRealtimeError::ReadinessControllerAlreadyIssued);
        }
        Ok(Self { fence })
    }

    /// Admit decisions only for the exact generation whose recovery Main handled.
    #[must_use]
    pub fn mark_ready(&self, generation: u64) -> bool {
        self.fence.mark_ready(generation)
    }

    /// Refresh the reconciliation clock of the admitted generation; see
    /// [`PrivateReadinessFence`] for why this cannot reopen a generation.
    #[must_use]
    pub fn record_reconciled(&self, generation: u64) -> bool {
        self.fence.record_reconciled(generation)
    }
}

impl std::ops::Deref for PrivateReadinessController {
    type Target = PrivateReadinessFence;

    fn deref(&self) -> &PrivateReadinessFence {
        &self.fence
    }
}

/// Create bounded event and latest-health channels for one Upbit client/account.
///
/// # Errors
/// [`PrivateRealtimeError::ReadinessControllerAlreadyIssued`] when channels
/// were already created for this client's readiness fence (clones of a client
/// share it): its one readiness controller belongs to the first consumer.
pub fn private_account_realtime_channels(
    client: &UpbitPrivateClient,
) -> Result<(PrivateRealtimeProducer, PrivateRealtimeConsumer), PrivateRealtimeError> {
    let readiness = client.private_readiness_fence();
    let controller = PrivateReadinessController::issue(readiness.clone())?;
    let (event_sender, events) = mpsc::channel(PRIVATE_EVENT_CAPACITY);
    let health = readiness.subscribe_health();
    Ok((
        PrivateRealtimeProducer {
            events: event_sender,
            readiness,
        },
        PrivateRealtimeConsumer {
            events,
            health,
            readiness: controller,
        },
    ))
}

/// Safe private stream failures. Provider response text, request headers and
/// credentials are intentionally excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PrivateRealtimeError {
    #[error("private stream requires a configured LIVE account")]
    RequiresLiveAccount,
    #[error("private stream endpoint is outside the fixed allowlist")]
    EndpointRejected,
    #[error("private WebSocket authentication was rejected")]
    Authentication,
    #[error("private stream consumer has closed")]
    ConsumerClosed,
    #[error("private stream was disabled by its account-state owner")]
    OwnerDisabled,
    #[error("private stream generation was replaced by a manual restart")]
    SupersededByManualRestart,
    #[error("a private stream already owns this account client")]
    AlreadyRunning,
    #[error("private readiness generation is stale")]
    StaleGeneration,
    #[error("private readiness generation is exhausted")]
    GenerationExhausted,
    #[error("private realtime shared state is unavailable")]
    InternalState,
    #[error("the private readiness controller of this account client was already issued")]
    ReadinessControllerAlreadyIssued,
}

#[cfg(test)]
mod tests;
