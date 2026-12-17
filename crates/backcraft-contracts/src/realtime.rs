//! Safe connection projections; durable market and financial facts live elsewhere.

use super::{
    CandleInterval, MarketId, ProviderAbsenceSpan, ProviderFeedRecoveryProgress, UtcTimestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Provenance of one received WebSocket data message, excluding auth/control frames.
/// Epoch and message sequence are scoped to the managed connection owner; they
/// are evidence coordinates, not a durable business-event or SSE replay cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RawWebSocketTransport {
    pub connection_epoch: u64,
    pub message_sequence: u64,
    pub provider_at: Option<UtcTimestamp>,
    pub received_at: UtcTimestamp,
}

/// Latest connection state, never proof that a market observation is finalized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RealtimeConnectionState {
    Unavailable,
    Idle,
    Connecting,
    Recovering,
    Ready,
    Stale,
    Stopped,
    Error,
}

/// Safe, bounded reason that a feed or one market/timeframe is not ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RealtimeReadinessBlocker {
    ConnectionMissing,
    HeartbeatUnconfirmed,
    SubscriptionsNotReady,
    FeedStateNotReady,
    RestBootstrapRequired,
    RecoveryRequired,
    RestOnlyInputUnavailable,
    WebsocketCandleMissing,
    WebsocketCandleStale,
    ProviderClockInvalid,
    StreamNotConfirmed,
    ReconciliationPending,
    RestConfirmationMissing,
    CacheUnavailable,
}

/// Compact public view of one durable provider-absence proof.
/// Full raw witnesses and anchor identities remain in the evidence store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderAbsenceSummary {
    pub proof_id: super::ContentHash,
    pub start_utc: UtcTimestamp,
    pub end_utc: UtcTimestamp,
}

impl From<&ProviderAbsenceSpan> for ProviderAbsenceSummary {
    fn from(span: &ProviderAbsenceSpan) -> Self {
        Self {
            proof_id: span.proof_id.clone(),
            start_utc: span.start_utc,
            end_utc: span.end_utc,
        }
    }
}

/// Compact public view of bounded backwards recovery progress.
/// The accepted anchor and its full identity stay in the durable cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderRecoveryProgressSummary {
    pub next_page_to_utc: Option<UtcTimestamp>,
    pub pages_scanned: u32,
    pub rows_scanned: u64,
    pub page_limit: u32,
    pub row_limit: u64,
    pub pending_absence_confirmation: bool,
}

impl From<&ProviderFeedRecoveryProgress> for ProviderRecoveryProgressSummary {
    fn from(progress: &ProviderFeedRecoveryProgress) -> Self {
        Self {
            next_page_to_utc: progress.next_page_to_utc,
            pages_scanned: progress.pages_scanned,
            rows_scanned: progress.rows_scanned,
            page_limit: progress.page_limit,
            row_limit: progress.row_limit,
            pending_absence_confirmation: progress.pending_absence_confirmation,
        }
    }
}

/// Read-only readiness facts for one active public market/timeframe pair.
/// Economic prices and raw provider payloads are intentionally excluded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RealtimeSubscriptionReadiness {
    pub market: MarketId,
    pub interval: CandleInterval,
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<RealtimeReadinessBlocker>,
    /// A new REST tip is awaiting a second identical economic snapshot.
    #[serde(default, skip_serializing_if = "is_false")]
    pub pending_rest_confirmation: bool,
    /// Number of distinct provider-revision snapshot shapes pinned in this process.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub revision_snapshot_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_revision_open_time_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_revision_detected_at_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_received_at_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_at_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_websocket_open_time_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_rest_close_time_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rest_fetched_at_utc: Option<UtcTimestamp>,
    /// Confirmed provider-response omissions for this market/timeframe. Spans
    /// refer to raw evidence and never represent synthetic candle rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub confirmed_provider_absence_spans: Vec<ProviderAbsenceSummary>,
    /// Bounded progress across backwards REST pages, when recovery is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_recovery_progress: Option<ProviderRecoveryProgressSummary>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde's skip_serializing_if predicate requires a borrowed argument"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde's skip_serializing_if predicate requires a borrowed argument"
)]
const fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// Maximum number of recent reconnect duration samples retained per feed.
pub const MAX_RECENT_RECONNECT_SAMPLES: usize = 8;

/// Maximum number of 10-second throughput history samples retained per feed.
pub const MAX_THROUGHPUT_HISTORY_SAMPLES: usize = 30;

/// One bounded disconnect-to-reconnect duration sample for feed health telemetry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RealtimeReconnectSample {
    pub disconnected_at_utc: UtcTimestamp,
    pub reconnected_at_utc: UtcTimestamp,
    pub duration_ms: u64,
    pub reason: String,
}

/// One bounded 10-second throughput history sample for feed health telemetry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RealtimeThroughputSample {
    pub at_utc: UtcTimestamp,
    pub events_per_min: u64,
    pub disconnected: bool,
}

/// Allowlisted current failure categories, never arbitrary provider text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RealtimeFeedFailureCode {
    Authentication,
    AuthenticationIp,
    AuthenticationScope,
    AuthenticationKey,
    AuthenticationExpired,
    AuthenticationToken,
}

/// Automatic reconnect scheduled while a feed waits between attempts. Retries
/// have no attempt cap; terminal failures (`ERROR` with a `failure_code`) never
/// carry one because they are not retried automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RealtimeRetryView {
    /// Consecutive failed attempts since the last stable connection.
    pub attempt: u32,
    /// Jittered delay before the next attempt.
    pub backoff_ms: u64,
    pub next_retry_at_utc: UtcTimestamp,
}

/// Bounded aggregate health. This contains no prices, account identifiers or secrets.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RealtimeFeedStatus {
    pub state: RealtimeConnectionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_code: Option<RealtimeFeedFailureCode>,
    pub connection_count: u32,
    pub subscription_count: u32,
    pub last_received_at_utc: Option<UtcTimestamp>,
    pub last_reconciled_at_utc: Option<UtcTimestamp>,
    pub reconnect_count: u64,
    pub dropped_messages: u64,
    pub ready_for_decisions: bool,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub received_event_count: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub events_last_60s: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub disconnect_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_disconnected_at_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reconnect_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub total_downtime_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_reconnects: Vec<RealtimeReconnectSample>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub throughput_history: Vec<RealtimeThroughputSample>,
    /// Empty for absent/private feeds. The public list is bounded by the active
    /// feed union limit and may be coalesced in SSE latest-state snapshots.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub readiness_blockers: Vec<RealtimeReadinessBlocker>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscription_readiness: Vec<RealtimeSubscriptionReadiness>,
    /// Present only while the owner waits for its next automatic attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<RealtimeRetryView>,
}

impl RealtimeFeedStatus {
    /// An absent feed is explicitly unavailable, never a healthy empty stream.
    #[must_use]
    pub const fn unavailable() -> Self {
        Self {
            state: RealtimeConnectionState::Unavailable,
            failure_code: None,
            connection_count: 0,
            subscription_count: 0,
            last_received_at_utc: None,
            last_reconciled_at_utc: None,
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
            readiness_blockers: Vec::new(),
            subscription_readiness: Vec::new(),
            retry: None,
        }
    }
}

/// A latest-state snapshot. SSE may coalesce snapshots; history uses durable APIs.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RealtimeStatus {
    pub observed_at_utc: UtcTimestamp,
    pub market: RealtimeFeedStatus,
    pub private: RealtimeFeedStatus,
}

/// Session-scoped operations readback. Feed and financial timestamps remain
/// separate because connection health cannot establish valuation freshness.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationOperationalDashboard {
    pub session: super::AutomationSessionView,
    pub observed_at_utc: UtcTimestamp,
    pub feed_observed_at_utc: UtcTimestamp,
    pub market_readiness: Option<RealtimeSubscriptionReadiness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub market_regime: Option<AutomationMarketRegime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_readiness: Option<super::TradableReadinessBreakdown>,
    /// LIVE only. The observed stop-loss prerequisites at `observed_at_utc`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protection_availability: Option<AutomationProtectionAvailability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily_debrief: Option<super::AutomationDailyDebrief>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_alexandria_receipt: Option<super::AlexandriaDebriefReceipt>,
    pub review: Option<AutomationOperationalReview>,
    pub review_limit_reached: bool,
}

/// Session-owned exposure only. READY does not imply a standing exchange
/// order, a trigger, or a guaranteed submission or fill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationProtectionAvailability {
    pub status: AutomationProtectionStatus,
    pub strategy_quantity: Option<super::AssetQuantity>,
    pub hard_stop_configured: bool,
    pub blockers: Vec<AutomationProtectionBlocker>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationProtectionStatus {
    NoPosition,
    Unknown,
    Blocked,
    Ready,
}

/// Stable categories only. No account identifiers or provider messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationProtectionBlocker {
    PositionUnknown,
    HardStopNotConfigured,
    TriggerUnavailable,
    SessionNotRunning,
    ReconciliationRequired,
    UnresolvedOrders,
    AccountUnavailable,
    BalanceNotFresh,
    InsufficientFreeBalance,
    FeedNotFresh,
    MarketNotReady,
    PrivateNotReady,
    EmergencyStop,
    AdmissionBlocked,
    LiveSendDisabled,
    OrderLimit,
    OrderBounds,
    OrderRulesUnknown,
    AdmissionUnknown,
}

/// Observation of the finalized market stream for the session's market and interval.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationMarketRegime {
    pub status: AutomationMarketRegimeStatus,
    pub source_cutoff_utc: Option<UtcTimestamp>,
    pub observation: Option<super::RegimeObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationMarketRegimeStatus {
    Ready,
    Stale,
    InsufficientHistory,
    DataGap,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationOperationalReview {
    pub snapshot_digest: super::ContentHash,
    pub snapshot_at_utc: UtcTimestamp,
    pub mark_at_utc: Option<UtcTimestamp>,
    pub strategy_quantity: Option<super::AssetQuantity>,
    pub strategy_cost_krw: Option<super::QuoteAmount>,
    pub cumulative_net_pnl_krw: super::AutomationReviewMetric,
    pub max_drawdown_ratio: super::AutomationReviewMetric,
    /// Operator releases: quantities the app no longer manages, never sold by it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub position_releases: Vec<super::AutomationReviewPositionRelease>,
}

/// Audit observations do not themselves settle balances, orders or fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrivateStreamObservationKind {
    Baseline,
    OrderObserved,
    AssetObserved,
    BootstrapComplete,
    RestReconciled,
    RestOrderObserved,
}

/// Provider facts are separate from connection/receipt metadata. A repeated
/// `account/event_key` binds the same kind, provider clock and canonical payload.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrivateStreamObservation {
    pub account_identity: String,
    pub generation: u64,
    pub kind: PrivateStreamObservationKind,
    pub event_key: String,
    pub provider_at_utc: Option<UtcTimestamp>,
    pub received_at_utc: UtcTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<RawWebSocketTransport>,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StoredPrivateStreamObservation {
    pub sequence: u64,
    pub observation: PrivateStreamObservation,
}
