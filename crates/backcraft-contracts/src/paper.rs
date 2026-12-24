//! Durable simulated-paper session requests and read projections.

use super::{
    AccountMark, AssetQuantity, CandleInterval, ContentHash, CostPolicy, EpisodeRecord,
    ExecutionPolicy, FillRecord, MarketId, ModelId, OrderRecord, PolicyRevisionRef, PriceKrw,
    QuoteAmount, RequestId, SignalRecord, StrategyKind, TickBand, UtcTimestamp, Weight,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Raw event bytes per review page; leaves room for JSON transport and settings.
pub const MAX_PAPER_REVIEW_EVENT_BYTES: usize = 128 * 1024;
/// Default maximum live orderbook snapshot age for real-time paper VWAP fills.
pub const DEFAULT_PAPER_ORDERBOOK_MAX_AGE_SECONDS: u64 = 15;
/// Hard ceiling for `PaperOrderbookExecutionPolicy::max_orderbook_age_seconds`.
pub const MAX_PAPER_ORDERBOOK_AGE_SECONDS: u64 = 120;

const fn default_paper_orderbook_max_age_seconds() -> u64 {
    DEFAULT_PAPER_ORDERBOOK_MAX_AGE_SECONDS
}

/// Optional real-time live orderbook VWAP execution policy for simulated paper sessions.
///
/// When present, genuinely live finalized candles execute immediately at
/// `candle.close_time_utc` against a fresh `OrderbookSnapshot` VWAP (no synthetic
/// slippage double-counting), while historical catch-up candles automatically
/// fall back to causal `NextBarOpen` execution so current live orderbooks never
/// leak backward into past bars.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperOrderbookExecutionPolicy {
    #[serde(default = "default_paper_orderbook_max_age_seconds")]
    pub max_orderbook_age_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_spread_bps: Option<super::BasisPoints>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_estimated_slippage_bps: Option<super::BasisPoints>,
}

impl Default for PaperOrderbookExecutionPolicy {
    fn default() -> Self {
        Self {
            max_orderbook_age_seconds: default_paper_orderbook_max_age_seconds(),
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
        }
    }
}

impl PaperOrderbookExecutionPolicy {
    /// Validate real-time orderbook paper execution bounds fail-closed.
    ///
    /// # Errors
    /// Rejects `max_orderbook_age_seconds` outside `1..=120` or zero spread/slippage caps.
    pub fn validate(&self) -> Result<(), super::LabError> {
        if !(1..=MAX_PAPER_ORDERBOOK_AGE_SECONDS).contains(&self.max_orderbook_age_seconds) {
            return Err(super::LabError::InvalidConfig(format!(
                "paper orderbook_execution.max_orderbook_age_seconds must be in 1..={MAX_PAPER_ORDERBOOK_AGE_SECONDS}, got {}",
                self.max_orderbook_age_seconds
            )));
        }
        if let Some(cap) = self.max_spread_bps
            && cap.get() <= rust_decimal::Decimal::ZERO
        {
            return Err(super::LabError::InvalidConfig(
                "paper orderbook_execution.max_spread_bps must be positive when set".into(),
            ));
        }
        if let Some(cap) = self.max_estimated_slippage_bps
            && cap.get() <= rust_decimal::Decimal::ZERO
        {
            return Err(super::LabError::InvalidConfig(
                "paper orderbook_execution.max_estimated_slippage_bps must be positive when set"
                    .into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)] // Start carries the full session configuration; boxing would change struct-variant construction across callers.
pub enum PaperSessionWrite {
    Start {
        request_id: RequestId,
        policy_ref: PolicyRevisionRef,
        decision_interval: CandleInterval,
        execution_resolution: CandleInterval,
        latency_ms: u64,
        execution: ExecutionPolicy,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        orderbook_execution: Option<PaperOrderbookExecutionPolicy>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protection: Option<super::PositionProtectionPolicy>,
        markets: Vec<PaperMarketStart>,
    },
    Pause {
        request_id: RequestId,
        session_id: super::PaperSessionId,
        expected_sequence: u64,
    },
    Resume {
        request_id: RequestId,
        session_id: super::PaperSessionId,
        expected_sequence: u64,
    },
    Stop {
        request_id: RequestId,
        session_id: super::PaperSessionId,
        expected_sequence: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperMarketStart {
    pub market: MarketId,
    pub initial_cash: QuoteAmount,
    pub costs: CostPolicy,
    pub market_rules: PaperMarketRuleScenario,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PaperMarketRuleScenario {
    SimulatedScenario {
        min_notional: QuoteAmount,
        quantity_step: AssetQuantity,
        ticks: Vec<TickBand>,
        assumption_label: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PaperSessionQuery {
    StartOptions,
    List {
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<PaperSessionCursor>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    Get {
        session_id: super::PaperSessionId,
    },
    Events {
        session_id: super::PaperSessionId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<PaperEventCursor>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    /// Saved facts only: no feed polling, reconciliation or policy evaluation.
    ReviewEvents {
        session_id: super::PaperSessionId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<PaperEventCursor>,
        /// The fixed prefix; defaults to `cursor.as_of_sequence` so `next_cursor` alone
        /// continues the same view. Pages are cut at 128 KiB, so fewer than `limit`
        /// items with a `next_cursor` is normal.
        as_of_sequence: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    Request {
        request_id: RequestId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperSessionState {
    Running,
    Paused,
    Stopped,
    RecoveryRequired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperRecoveryCause {
    FeedGap,
    /// Provider omission needs proof-authorized state catch-up before live decisions resume.
    ProviderGap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperSessionMode {
    Simulated,
}

/// Feed freshness of a market. `OFFLINE` also covers a session that has not
/// finalized its first candle yet (`last_finalized_candle_at` is empty).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperFreshness {
    Live,
    Delayed,
    Stale,
    Offline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperVerificationStatus {
    Pass,
    Fail,
    NotAvailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperNullReason {
    DataNotCaptured,
    NotApplicable,
    InsufficientHistory,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperBenchmarkKind {
    BuyAndHold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperEventKind {
    CandleProcessed,
    DecisionDeferred,
    Pause,
    Resume,
    Stop,
    RecoveryRequired,
    ProviderRecovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperProviderRecoveryPhase {
    Started,
    CatchUp,
    Progress,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperCheckpointTransition {
    pub market: MarketId,
    pub before_digest: super::ContentHash,
    pub after_digest: super::ContentHash,
    pub from_close: Option<UtcTimestamp>,
    pub to_close: Option<UtcTimestamp>,
}

/// Append-only evidence for non-trading state restoration in the existing session.
/// Proofs refer to verified raw provider omissions; missing slots are never bars.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperProviderRecovery {
    pub phase: PaperProviderRecoveryPhase,
    pub processed_at: UtcTimestamp,
    pub target_completed_at: UtcTimestamp,
    pub proof_ids: Vec<super::ContentHash>,
    pub checkpoint_transitions: Vec<PaperCheckpointTransition>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PaperSessionCommandAction {
    Start,
    Pause,
    Resume,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperCommandOutcome {
    Applied,
    Replayed,
    NoOp,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperPolicyOption {
    pub reference: PolicyRevisionRef,
    pub family: StrategyKind,
    pub name: String,
    /// Whether the policy compiles into a paper checkpoint for a `KRW-BTC`
    /// `H1` probe session with probe costs and market rules; when `false`,
    /// `unavailable_reason` carries the probe failure. `true` does not admit a
    /// start: a start compiles against its own markets and decision interval
    /// and can still be rejected, including with `ResourceLimit` when a source
    /// stream's pre-start warmup, judged at the latest start time in the
    /// session's decision interval, exceeds the 10,000-bar pre-start bound.
    /// That bound depends on the session's decision interval, which the probe
    /// does not know.
    pub supported: bool,
    pub unavailable_reason: Option<String>,
    /// Decision-stream bars required before the first evaluation, computed
    /// against a `KRW-BTC` `H1` probe session. Indicators that read the probe's
    /// own decision stream count toward it, so an indicator with an explicit
    /// `source_market: KRW-BTC` at `H1` (or with no `source_interval`) counts
    /// here even though a session on another market would treat it as an
    /// external source and not count it.
    pub decision_warmup_bars: u32,
    /// Intervals other than `H1` that indicators without a `source_market`
    /// read, as computed against a `KRW-BTC` `H1` probe session. Indicators
    /// with a `source_market`, including `KRW-BTC`, are never listed here.
    /// This is a description of the policy, not a subscription rule: an
    /// unmarketed `H1` indicator reads the probe's decision stream and is not
    /// listed, yet it is a required source stream for a non-`H1` session; and
    /// a listed interval equal to a session's decision interval is that
    /// session's decision stream, not a source.
    pub source_intervals: Vec<CandleInterval>,
    /// Feeds read by indicators with an explicit `source_market`, independent
    /// of the session market. A session subscribes to `(market, interval or the
    /// decision interval)` for each, except a feed that is the session's own
    /// decision stream; one on the session market at another interval is an
    /// ordinary same-market source stream.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_source_feeds: Vec<PaperExternalSourceFeed>,
}

/// One explicit `source_market` feed declared by a policy definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperExternalSourceFeed {
    pub market: MarketId,
    /// Absent when the indicator reads the session decision interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<CandleInterval>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperScenarioPreset {
    pub preset_id: String,
    pub name: String,
    pub initial_cash: QuoteAmount,
    pub costs: CostPolicy,
    pub market_rules: PaperMarketRuleScenario,
    pub execution: ExecutionPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orderbook_execution: Option<PaperOrderbookExecutionPolicy>,
    pub latency_ms: u64,
    pub editable: bool,
    pub source_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionLimits {
    pub active_sessions: u32,
    pub markets_per_session: u32,
    pub recovery_bars_per_market_interval: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionStartOptions {
    pub policy_options: Vec<PaperPolicyOption>,
    pub scenario_presets: Vec<PaperScenarioPreset>,
    pub decision_intervals: Vec<CandleInterval>,
    pub execution_resolutions: Vec<CandleInterval>,
    pub limits: PaperSessionLimits,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperBenchmarkSnapshot {
    pub kind: PaperBenchmarkKind,
    pub initial_cash: QuoteAmount,
    pub equity: QuoteAmount,
    pub pnl: super::SignedAmount,
    pub return_fraction: super::SignedAmount,
    pub base_observation_id: super::ObservationId,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperVerification {
    pub status: PaperVerificationStatus,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperCandleReference {
    pub observation_id: super::ObservationId,
    pub interval: CandleInterval,
    pub open_time: UtcTimestamp,
    pub close_time: UtcTimestamp,
    pub content_digest: ContentHash,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperMarketSnapshot {
    pub market: MarketId,
    pub model_id: ModelId,
    pub initial_cash: QuoteAmount,
    pub cash_total: QuoteAmount,
    pub cash_free: QuoteAmount,
    pub cash_reserved: QuoteAmount,
    pub quantity: AssetQuantity,
    pub mark_price: Option<PriceKrw>,
    pub equity: Option<QuoteAmount>,
    pub realized_pnl: super::SignedAmount,
    pub unrealized_pnl: Option<super::SignedAmount>,
    pub total_fees: QuoteAmount,
    /// Current drawdown from the equity peak at the latest mark, not the maximum drawdown.
    pub drawdown_amount: Option<QuoteAmount>,
    /// Current drawdown fraction from the equity peak at the latest mark, not the maximum drawdown.
    pub drawdown_fraction: Option<Weight>,
    pub signal_count: u64,
    pub fill_count: u64,
    pub event_count: u64,
    pub last_source_event_at: Option<UtcTimestamp>,
    pub last_finalized_candle_at: Option<UtcTimestamp>,
    pub last_account_mark_at: Option<UtcTimestamp>,
    pub last_heartbeat_at: Option<UtcTimestamp>,
    pub freshness: PaperFreshness,
    pub benchmark: Option<PaperBenchmarkSnapshot>,
    pub benchmark_null_reason: Option<PaperNullReason>,
    pub verification: PaperVerification,
    pub costs: CostPolicy,
    pub market_rules: PaperMarketRuleScenario,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionView {
    pub session_id: super::PaperSessionId,
    pub origin_request_id: RequestId,
    pub state: PaperSessionState,
    pub sequence: u64,
    pub policy_ref: PolicyRevisionRef,
    pub decision_interval: CandleInterval,
    pub execution_resolution: CandleInterval,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orderbook_execution: Option<PaperOrderbookExecutionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protection: Option<super::PositionProtectionPolicy>,
    pub mode: PaperSessionMode,
    pub created_at: UtcTimestamp,
    pub started_at: UtcTimestamp,
    pub paused_at: Option<UtcTimestamp>,
    pub stopped_at: Option<UtcTimestamp>,
    pub last_evaluated_at: Option<UtcTimestamp>,
    pub event_count: u64,
    pub markets: Vec<PaperMarketSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_cause: Option<PaperRecoveryCause>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionGetResponse {
    pub session: PaperSessionView,
    /// Each market has its own capital and fees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capital_mode: Option<super::CapitalMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionCursor {
    pub session_id: super::PaperSessionId,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionPage {
    pub items: Vec<PaperSessionView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capital_mode: Option<super::CapitalMode>,
    pub returned_count: u64,
    pub total_count: u64,
    pub next_cursor: Option<PaperSessionCursor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperControlEvent {
    pub action: PaperSessionCommandAction,
    pub cancelled_pending_orders: Vec<OrderRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionEvent {
    pub sequence: u64,
    pub kind: PaperEventKind,
    pub market: Option<MarketId>,
    pub candle: Option<PaperCandleReference>,
    pub source_event_at: Option<UtcTimestamp>,
    pub finalized_at: Option<UtcTimestamp>,
    pub control: Option<PaperControlEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_recovery: Option<PaperProviderRecovery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preparation: Option<super::DecisionPreparation>,
    pub signals: Vec<SignalRecord>,
    pub orders: Vec<OrderRecord>,
    pub order_events: Vec<OrderRecord>,
    pub fills: Vec<FillRecord>,
    pub account_marks: Vec<AccountMark>,
    pub episodes: Vec<EpisodeRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperEventCursor {
    pub sequence: u64,
    /// Review fence: set by `review_events` so the cursor alone continues the
    /// same fixed prefix. Absent on a plain event list cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of_sequence: Option<u64>,
}

impl PaperEventCursor {
    /// The review fence a request names: the cursor's own, or the explicit
    /// `as_of_sequence`; the two may not disagree.
    ///
    /// # Errors
    /// Rejects an explicit fence that differs from the cursor's.
    pub fn review_fence(
        cursor: Option<&Self>,
        explicit: Option<u64>,
    ) -> Result<Option<u64>, super::LabError> {
        match (cursor.and_then(|cursor| cursor.as_of_sequence), explicit) {
            (Some(fenced), Some(explicit)) if fenced != explicit => {
                Err(super::LabError::InvalidConfig(format!(
                    "as_of_sequence {explicit} differs from the cursor's {fenced}; send the cursor alone"
                )))
            }
            (fenced, explicit) => Ok(explicit.or(fenced)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionEventPage {
    pub session_id: super::PaperSessionId,
    pub items: Vec<PaperSessionEvent>,
    pub returned_count: u64,
    pub total_count: u64,
    pub next_cursor: Option<PaperEventCursor>,
}

/// A fixed event prefix and the session's original immutable execution settings.
/// Resolve `configuration.policy_ref` through `policy_query`; no AST is duplicated.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionReviewPage {
    pub schema_version: String,
    pub mode: PaperSessionMode,
    pub configuration: PaperSessionStartRequest,
    pub as_of_sequence: u64,
    pub after_sequence: u64,
    pub page: PaperSessionEventPage,
    /// How each closed episode on this page ended, read from its closing signal
    /// in the database so a page cut cannot separate an exit from its rule.
    /// Episodes whose closing signal cannot be resolved are omitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episode_exits: Vec<PaperEpisodeExit>,
}

/// The strategy decision that closed one episode; derived, not a hashed fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperEpisodeExit {
    pub episode_id: super::EpisodeId,
    pub closing_signal_id: Option<super::SignalId>,
    pub strategy_exit_reasons: Vec<super::ReasonCode>,
    /// The policy rule that fired the closing signal; absent for built-in
    /// strategies, protection exits, the policy fallback and forced liquidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_exit_rule_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionReceipt {
    pub request_id: RequestId,
    pub session_id: super::PaperSessionId,
    pub action: PaperSessionCommandAction,
    pub outcome: PaperCommandOutcome,
    pub expected_sequence: Option<u64>,
    pub sequence: u64,
    pub created_at: UtcTimestamp,
    pub cancelled_pending_orders: Vec<OrderRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionCommandResponse {
    pub receipt: PaperSessionReceipt,
    pub session: PaperSessionView,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionRequestReadback {
    pub request_id: RequestId,
    pub found: bool,
    pub action: Option<PaperSessionCommandAction>,
    pub session_id: Option<super::PaperSessionId>,
    pub receipt: Option<PaperSessionReceipt>,
    pub session: Option<PaperSessionView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionStartRequest {
    pub request_id: RequestId,
    pub policy_ref: PolicyRevisionRef,
    pub decision_interval: CandleInterval,
    pub execution_resolution: CandleInterval,
    pub latency_ms: u64,
    pub execution: ExecutionPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protection: Option<super::PositionProtectionPolicy>,
    pub markets: Vec<PaperMarketStart>,
}

impl PaperSessionWrite {
    #[must_use]
    pub fn request_id(&self) -> &RequestId {
        match self {
            Self::Start { request_id, .. }
            | Self::Pause { request_id, .. }
            | Self::Resume { request_id, .. }
            | Self::Stop { request_id, .. } => request_id,
        }
    }

    #[must_use]
    pub const fn action(&self) -> PaperSessionCommandAction {
        match self {
            Self::Start { .. } => PaperSessionCommandAction::Start,
            Self::Pause { .. } => PaperSessionCommandAction::Pause,
            Self::Resume { .. } => PaperSessionCommandAction::Resume,
            Self::Stop { .. } => PaperSessionCommandAction::Stop,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PaperEventCursor;

    fn cursor(as_of_sequence: Option<u64>) -> PaperEventCursor {
        PaperEventCursor {
            sequence: 1,
            as_of_sequence,
        }
    }

    #[test]
    fn cursor_fence_defaults_and_rejects_a_disagreeing_explicit_fence() {
        let fenced = cursor(Some(7));
        assert_eq!(
            PaperEventCursor::review_fence(Some(&fenced), None).unwrap(),
            Some(7)
        );
        assert_eq!(
            PaperEventCursor::review_fence(Some(&fenced), Some(7)).unwrap(),
            Some(7)
        );
        assert!(PaperEventCursor::review_fence(Some(&fenced), Some(8)).is_err());
        assert_eq!(
            PaperEventCursor::review_fence(Some(&cursor(None)), Some(3)).unwrap(),
            Some(3)
        );
        assert_eq!(PaperEventCursor::review_fence(None, None).unwrap(), None);
    }
}
