//! Private, persisted-fact automation review and portable export contracts.

use super::{
    AssetQuantity, AutomationEvent, AutomationFillView, AutomationIntentId,
    AutomationOrderIdentifier, AutomationOrderView, AutomationRiskPolicy, AutomationSessionId,
    AutomationSessionMode, AutomationSessionState, CandleInterval, CandleObservation, ContentHash,
    FrozenPolicyRevision, LabError, MarketId, ObservationId, PolicyRevisionRef, PriceKrw,
    QuoteAmount, RequestId, SignedAmount, UtcTimestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Hard bounded whole-session snapshot, never a silently truncated export.
pub const MAX_AUTOMATION_REVIEW_FACTS: usize = 50_000;
/// Encoded snapshot/export file ceiling.
pub const MAX_AUTOMATION_REVIEW_BYTES: usize = 32 * 1024 * 1024;
/// HEX transport expansion remains below the existing MCP response cap.
pub const AUTOMATION_REVIEW_CHUNK_BYTES: usize = 65_536;
/// Schema version for bounded period automation review responses.
pub const AUTOMATION_PERIOD_REVIEW_SCHEMA_VERSION: &str = "spot-lab-automation-period-review-v1";
/// Schema version for session trade episode journals and strategy statistics.
pub const AUTOMATION_TRADE_EPISODES_SCHEMA_VERSION: &str = "spot-lab-automation-trade-episodes-v1";
/// Default per-stream page limit for `AutomationSessionQuery::PeriodReview`.
pub const DEFAULT_AUTOMATION_PERIOD_REVIEW_LIMIT: u32 = 100;
/// Maximum per-stream page limit for `AutomationSessionQuery::PeriodReview`.
pub const MAX_AUTOMATION_PERIOD_REVIEW_LIMIT: u32 = 500;
/// Fixed Korea Standard Time UTC offset (+09:00, no DST).
const PERIOD_REVIEW_KST_OFFSET_SECONDS: i64 = 9 * 3_600;

/// Frozen metadata without time-dependent account/authorization projections.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewSession {
    pub session_id: AutomationSessionId,
    pub mode: AutomationSessionMode,
    pub state: AutomationSessionState,
    pub policy_ref: PolicyRevisionRef,
    pub market: MarketId,
    pub decision_interval: CandleInterval,
    pub risk: AutomationRiskPolicy,
    pub created_at_utc: UtcTimestamp,
    pub updated_at_utc: UtcTimestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationReviewAction {
    Buy,
    Sell,
    Hold,
}

/// Exact saved evaluation. Never reruns an evaluator against today's data.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationDecisionRecord {
    pub session_id: AutomationSessionId,
    pub intent_id: AutomationIntentId,
    pub observation_id: ObservationId,
    pub decision_time_utc: UtcTimestamp,
    pub recorded_at_utc: UtcTimestamp,
    pub action: AutomationReviewAction,
    pub state: String,
    pub candle: CandleObservation,
    pub evaluation: serde_json::Value,
    pub evaluation_digest: ContentHash,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationDecisionSummary {
    pub intent_id: AutomationIntentId,
    pub observation_id: ObservationId,
    pub decision_time_utc: UtcTimestamp,
    pub action: AutomationReviewAction,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationDecisionPage {
    pub session_id: AutomationSessionId,
    pub mode: AutomationSessionMode,
    pub policy_ref: PolicyRevisionRef,
    pub items: Vec<AutomationDecisionSummary>,
    pub returned_count: u64,
    pub total_count: u64,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u32>,
    /// Deprecated: the same value as `next_cursor`.
    pub next_offset: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationDecisionDetail {
    pub session: AutomationReviewSession,
    pub frozen_policy: FrozenPolicyRevision,
    pub decision: AutomationDecisionRecord,
    pub context_candles: Vec<CandleObservation>,
    pub orders: Vec<AutomationOrderView>,
    pub events: Vec<AutomationEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_decision: Option<super::RecordedDecisionExplanation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewOrder {
    pub order: AutomationOrderView,
    pub decision_mark_krw: PriceKrw,
    pub venue_created_at_utc: Option<UtcTimestamp>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewFill {
    pub fill: AutomationFillView,
    pub stored_trade_time_utc: UtcTimestamp,
    pub recorded_at_utc: UtcTimestamp,
    pub source_digest: ContentHash,
    /// Durable local receipt sequence, not an exchange execution sequence.
    /// Absent only on snapshots exported before receipt ordering was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_sequence: Option<u64>,
    /// Migration could not prove ordering from the two stored clocks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub receipt_order_inferred: bool,
}

impl AutomationReviewFill {
    /// For legacy snapshots a stable sort preserves supplied order when both
    /// clocks tie. Trade UUIDs identify duplicates, never economic ordering.
    #[must_use]
    pub fn execution_order(&self) -> (UtcTimestamp, Option<u64>, UtcTimestamp) {
        (
            self.stored_trade_time_utc,
            self.receipt_sequence,
            self.recorded_at_utc,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewFee {
    pub client_identifier: AutomationOrderIdentifier,
    pub sequence: u64,
    pub delta_paid_fee_krw: QuoteAmount,
    pub cumulative_paid_fee_krw: QuoteAmount,
    pub observed_at_utc: UtcTimestamp,
}

/// Account evidence observed before the first owned order, not a current balance guess.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewOpeningInventory {
    pub snapshot_sequence: u64,
    pub source_mode: AutomationSessionMode,
    pub observed_at_utc: UtcTimestamp,
    pub base_quantity: AssetQuantity,
    pub balances_digest: ContentHash,
}

/// The sole Store owner reads this consistent bounded snapshot in one command.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewSnapshot {
    pub session: AutomationReviewSession,
    pub frozen_policy: FrozenPolicyRevision,
    /// Includes warmup/catchup observations even when no decision was emitted.
    pub candles: Vec<CandleObservation>,
    pub decisions: Vec<AutomationDecisionRecord>,
    pub orders: Vec<AutomationReviewOrder>,
    pub fills: Vec<AutomationReviewFill>,
    pub fee_accruals: Vec<AutomationReviewFee>,
    pub events: Vec<AutomationEvent>,
    #[serde(default)]
    pub opening_inventory: Option<AutomationReviewOpeningInventory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub position_releases: Vec<AutomationReviewPositionRelease>,
}

/// Session quantity the operator released after a sale outside the app: no fill, no price.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewPositionRelease {
    pub request_id: RequestId,
    pub quantity: AssetQuantity,
    pub released_at_utc: UtcTimestamp,
    pub reason: String,
}

/// An episode summary written before `profit_factor` existed: unknown, never zero.
fn profit_factor_not_reported() -> AutomationReviewMetric {
    AutomationReviewMetric {
        value: None,
        unit: "RATIO".into(),
        unavailable_reason: Some("PROFIT_FACTOR_NOT_REPORTED".into()),
    }
}

/// Nullable numeric metric with a mandatory explanation when unavailable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewMetric {
    pub value: Option<SignedAmount>,
    pub unit: String,
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPerformanceReport {
    pub schema_version: String,
    pub session: AutomationReviewSession,
    pub snapshot_digest: ContentHash,
    pub snapshot_at_utc: UtcTimestamp,
    pub decision_count: u64,
    /// Persisted replay warmup records, excluded from policy signal counts.
    pub warmup_record_count: u64,
    pub buy_signal_count: u64,
    pub sell_signal_count: u64,
    pub hold_signal_count: u64,
    pub rejected_intent_count: u64,
    pub order_count: u64,
    pub fill_count: u64,
    pub buy_funds_krw: QuoteAmount,
    pub sell_funds_krw: QuoteAmount,
    pub paid_fees_krw: QuoteAmount,
    pub net_quote_cashflow_krw: SignedAmount,
    pub realized_pnl_krw: AutomationReviewMetric,
    pub unrealized_pnl_krw: AutomationReviewMetric,
    pub total_pnl_krw: AutomationReviewMetric,
    pub return_ratio: AutomationReviewMetric,
    pub max_drawdown_ratio: AutomationReviewMetric,
    pub remaining_volume: Option<AssetQuantity>,
    pub remaining_cost_krw: Option<QuoteAmount>,
    pub mark_price_krw: Option<PriceKrw>,
    pub mark_at_utc: Option<UtcTimestamp>,
    pub mark_observation_id: Option<ObservationId>,
    pub mark_content_digest: Option<ContentHash>,
    pub opening_inventory: Option<AutomationReviewOpeningInventory>,
    /// Released, unpriced quantity: excluded from the position, no exit and no realized P&L.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub position_releases: Vec<AutomationReviewPositionRelease>,
    pub methodology: String,
    pub warnings: Vec<String>,
    /// Roll-forward additive summary of closed/open trade episodes and strategy statistics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_summary: Option<AutomationStrategyEpisodeSummary>,
}

/// Lifecycle classification for one `0 -> >0 -> 0` strategy trade episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationTradeEpisodeStatus {
    /// Returned to zero remaining base quantity purely via priced fills.
    Closed,
    /// Still holding positive base quantity at snapshot end without unpriced release.
    Open,
    /// Touched by an unpriced operator position release; excluded from closed-trade stats.
    ExternallyReleased,
}

/// Causal ordering between holding-period peak MFE and trough MAE at candle resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationIntrabarExcursionSequence {
    MfeBeforeMae,
    MaeBeforeMfe,
    UnknownIntrabarResolution,
}

/// One strategy inventory lifecycle episode (`0 -> >0 -> 0`, or open / externally released).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationTradeEpisode {
    /// 1-based deterministic sequence number in fill execution order.
    pub episode_index: u64,
    pub status: AutomationTradeEpisodeStatus,
    pub policy_ref: PolicyRevisionRef,
    pub market: MarketId,
    pub opened_at_utc: UtcTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holding_duration_seconds: Option<u64>,
    pub entry_intent_ids: Vec<AutomationIntentId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exit_intent_ids: Vec<AutomationIntentId>,
    pub entry_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exit_reasons: Vec<String>,
    pub order_ids: Vec<AutomationOrderIdentifier>,
    pub trade_uuids: Vec<String>,
    pub bought_volume: AssetQuantity,
    pub sold_volume: AssetQuantity,
    pub released_volume: AssetQuantity,
    pub remaining_volume: AssetQuantity,
    pub buy_funds_krw: QuoteAmount,
    pub sell_funds_krw: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_entry_price_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_exit_price_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_fees_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gross_realized_pnl_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_realized_pnl_krw: Option<SignedAmount>,
    /// Net realized P&L from partial sells inside a non-closed (`Open` or `ExternallyReleased`)
    /// episode. Always `None` on `Closed` episodes so fees and realized P&L are never double-counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial_realized_net_pnl_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_entry_price_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_price_diff_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_price_diff_bps: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_exit_price_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_price_diff_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_price_diff_bps: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mfe_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mfe_bps: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mae_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mae_bps: Option<SignedAmount>,
    pub excursion_sequence: AutomationIntrabarExcursionSequence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excursion_unavailable_reason: Option<String>,
}

/// Strategy-level closed-episode statistics, period return, drawdown, and capital basis disclosure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationStrategyEpisodeSummary {
    pub total_episode_count: u64,
    pub closed_episode_count: u64,
    pub winning_episode_count: u64,
    pub losing_episode_count: u64,
    pub breakeven_episode_count: u64,
    pub open_episode_count: u64,
    pub excluded_external_release_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_gross_realized_pnl_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_paid_fees_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_net_realized_pnl_krw: Option<SignedAmount>,
    /// Sum of winning closed episodes' net results; folded across sessions by the overview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winning_net_total_krw: Option<QuoteAmount>,
    /// Absolute sum of losing closed episodes' net results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub losing_net_abs_total_krw: Option<QuoteAmount>,
    pub period_return_ratio: AutomationReviewMetric,
    pub max_drawdown_ratio: AutomationReviewMetric,
    pub win_rate_ratio: AutomationReviewMetric,
    pub payoff_ratio: AutomationReviewMetric,
    pub expectancy_krw: AutomationReviewMetric,
    /// `winning_net_total / losing_net_abs_total`; null with a reason when nothing lost.
    /// A payload from before this field reads as null with `PROFIT_FACTOR_NOT_REPORTED`.
    #[serde(default = "profit_factor_not_reported")]
    pub profit_factor: AutomationReviewMetric,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_denominator_krw: Option<QuoteAmount>,
    pub return_denominator_basis: String,
    pub capital_flow_adjustment_method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// Complete private strategy trade-episode journal and performance statistics over saved facts.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationTradeEpisodesReport {
    pub schema_version: String,
    pub session: AutomationReviewSession,
    pub snapshot_digest: ContentHash,
    pub snapshot_at_utc: UtcTimestamp,
    pub summary: AutomationStrategyEpisodeSummary,
    pub episodes: Vec<AutomationTradeEpisode>,
    pub return_denominator_basis: String,
    pub capital_flow_adjustment_method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    pub methodology: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutomationReviewFile {
    DecisionsCsv,
    OrdersCsv,
    FillsCsv,
    ReportJson,
    ReportMarkdown,
    SnapshotJson,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewExportFile {
    pub file: AutomationReviewFile,
    pub file_name: String,
    pub media_type: String,
    pub bytes: u64,
    pub sha256: ContentHash,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewExportManifest {
    pub schema_version: String,
    pub session_id: AutomationSessionId,
    pub mode: AutomationSessionMode,
    pub snapshot_digest: ContentHash,
    pub files: Vec<AutomationReviewExportFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewExportChunk {
    pub session_id: AutomationSessionId,
    pub mode: AutomationSessionMode,
    pub snapshot_digest: ContentHash,
    pub file: AutomationReviewFile,
    pub file_name: String,
    pub media_type: String,
    pub total_bytes: u64,
    pub sha256: ContentHash,
    pub offset: u64,
    pub bytes: u64,
    pub chunk_sha256: ContentHash,
    pub encoding: String,
    pub data_hex: String,
    pub next_offset: Option<u64>,
}

/// Monotonic durable ledger watermark pinning a bounded period review across pages.
///
/// Late-arriving fills or events recorded after these watermarks never mutate a pinned
/// response; instead the server preserves the pinned version and surfaces `latest_ledger_version`
/// with `correction_available = true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationReviewLedgerVersion {
    /// Highest local recording timestamp observed across session facts in this version.
    pub as_of_recorded_at_utc: UtcTimestamp,
    /// Highest durable `automation_fills.receipt_sequence` included (`0` when no fills).
    pub max_receipt_sequence: u64,
    /// Highest durable `automation_session_events.sequence` included (`0` when no events).
    pub max_event_sequence: u64,
    /// Deterministic SHA-256 digest binding the session, period bounds, watermarks,
    /// carried-forward checkpoints, and period totals.
    pub version_digest: ContentHash,
}

/// Completeness classification for a bounded period review.
///
/// Explicitly separates verified zero-trade periods, periods with trades, in-progress
/// windows, and periods lacking verified baseline or evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationPeriodCompleteness {
    CompleteWithTrades,
    CompleteZeroTrades,
    PartialWindow,
    InsufficientEvidence,
}

/// Carried-forward verified position and cumulative accounting state at a period boundary.
///
/// When prior history lacks verified opening inventory, has an unpriced position release,
/// has uncertain mixed-side fill receipt order, or has unreconciled orders/fees, every
/// affected economic field is `None` and `unavailable_reason` explains why — never guessed as `0`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPeriodCarryForwardState {
    pub boundary_utc: UtcTimestamp,
    pub cumulative_fill_count: u64,
    pub quantity: Option<AssetQuantity>,
    pub cost_krw: Option<QuoteAmount>,
    pub cumulative_fees_krw: Option<QuoteAmount>,
    pub cumulative_realized_pnl_krw: Option<SignedAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// Period-scoped signal, order, fill, cashflow, fee, and realized P&L summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPeriodSummary {
    pub decision_count: u64,
    pub warmup_record_count: u64,
    pub buy_signal_count: u64,
    pub sell_signal_count: u64,
    pub hold_signal_count: u64,
    pub rejected_intent_count: u64,
    pub order_count: u64,
    pub fill_count: u64,
    /// Fills belonging to this period by exchange `stored_trade_time_utc` whose local
    /// `recorded_at_utc` arrived on or after `period_end_utc`.
    pub late_received_fill_count: u64,
    pub buy_funds_krw: QuoteAmount,
    pub sell_funds_krw: QuoteAmount,
    /// Sum of exact order-allocated fees for fills whose `stored_trade_time_utc` falls in
    /// this period (`None` when fee coverage is unresolved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paid_fees_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_quote_cashflow_krw: Option<SignedAmount>,
    pub realized_pnl_krw: AutomationReviewMetric,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_volume: Option<AssetQuantity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_cost_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_price_krw: Option<PriceKrw>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_at_utc: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_observation_id: Option<ObservationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark_content_digest: Option<ContentHash>,
    pub unrealized_pnl_krw: AutomationReviewMetric,
}

/// Bounded decision journal row within the queried period (selected by `decision_time_utc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPeriodDecisionItem {
    pub intent_id: AutomationIntentId,
    pub observation_id: ObservationId,
    pub decision_time_utc: UtcTimestamp,
    pub recorded_at_utc: UtcTimestamp,
    pub action: AutomationReviewAction,
    pub state: String,
    pub is_warmup: bool,
    pub evaluation_digest: ContentHash,
}

/// Bounded fill ledger row within the queried period (selected by `stored_trade_time_utc`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPeriodFillItem {
    pub fill: AutomationFillView,
    pub stored_trade_time_utc: UtcTimestamp,
    pub recorded_at_utc: UtcTimestamp,
    pub source_digest: ContentHash,
    pub receipt_sequence: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub receipt_order_inferred: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allocated_fee_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub late_received: bool,
}

/// Bounded, version-pinned period ledger and decision review response.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPeriodReviewPage {
    pub schema_version: String,
    pub session: AutomationReviewSession,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kst_date: Option<String>,
    pub period_start_utc: UtcTimestamp,
    pub period_end_utc: UtcTimestamp,
    /// Exact ledger version bound to this page's totals and paginated slices.
    pub ledger_version: AutomationReviewLedgerVersion,
    /// Latest durable ledger version covering this period. Equal to `ledger_version`
    /// unless newer facts affecting `< period_end_utc` arrived after the pinned version.
    pub latest_ledger_version: AutomationReviewLedgerVersion,
    /// True when late-arriving facts affecting `< period_end_utc` arrived after `ledger_version`.
    pub correction_available: bool,
    /// Number of fills with `stored_trade_time_utc < period_end_utc` received after `ledger_version`.
    pub late_fill_count_after_version: u64,
    pub completeness: AutomationPeriodCompleteness,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub insufficient_evidence_reasons: Vec<String>,
    pub opening_state: AutomationPeriodCarryForwardState,
    pub closing_state: AutomationPeriodCarryForwardState,
    pub summary: AutomationPeriodSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opening_inventory: Option<AutomationReviewOpeningInventory>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub position_releases: Vec<AutomationReviewPositionRelease>,
    pub offset: u32,
    pub limit: u32,
    pub decisions: Vec<AutomationPeriodDecisionItem>,
    pub decisions_total_count: u64,
    pub fills: Vec<AutomationPeriodFillItem>,
    pub fills_total_count: u64,
    pub next_offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Validated half-open UTC bounds and pagination controls for a `PeriodReview` query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPeriodReviewRequest {
    pub kst_date: Option<String>,
    pub period_start_utc: UtcTimestamp,
    pub period_end_utc: UtcTimestamp,
    pub offset: u32,
    pub limit: u32,
}

/// Validate `AutomationSessionQuery::PeriodReview` period bounds and pagination.
///
/// Requires either a canonical zero-padded KST date (`YYYY-MM-DD`) OR both
/// `period_start_utc` and `period_end_utc` with `period_start_utc < period_end_utc`.
///
/// # Errors
/// Returns [`LabError::InvalidConfig`] when the window specification is missing,
/// ambiguous, malformed, empty/reversed, or when `limit` is outside `1..=500`.
pub fn validate_period_review_window(
    kst_date: Option<&str>,
    period_start_utc: Option<UtcTimestamp>,
    period_end_utc: Option<UtcTimestamp>,
    offset: u32,
    limit: Option<u32>,
) -> Result<ValidatedPeriodReviewRequest, LabError> {
    let resolved_limit = limit.unwrap_or(DEFAULT_AUTOMATION_PERIOD_REVIEW_LIMIT);
    if !(1..=MAX_AUTOMATION_PERIOD_REVIEW_LIMIT).contains(&resolved_limit) {
        return Err(LabError::InvalidConfig(format!(
            "automation period review limit must be in 1..={MAX_AUTOMATION_PERIOD_REVIEW_LIMIT}, got {resolved_limit}"
        )));
    }
    let (resolved_kst_date, start, end) = match (kst_date, period_start_utc, period_end_utc) {
        (Some(date), None, None) => {
            let (start, end) = parse_kst_day_bounds(date)?;
            (Some(date.to_owned()), start, end)
        }
        (None, Some(start), Some(end)) => {
            if start >= end {
                return Err(LabError::InvalidConfig(
                    "automation period review requires period_start_utc strictly before period_end_utc".into(),
                ));
            }
            (None, start, end)
        }
        (Some(_), Some(_), _) | (Some(_), _, Some(_)) => {
            return Err(LabError::InvalidConfig(
                "automation period review accepts either kst_date or period_start_utc/period_end_utc, not both".into(),
            ));
        }
        _ => {
            return Err(LabError::InvalidConfig(
                "automation period review requires either kst_date or both period_start_utc and period_end_utc".into(),
            ));
        }
    };
    Ok(ValidatedPeriodReviewRequest {
        kst_date: resolved_kst_date,
        period_start_utc: start,
        period_end_utc: end,
        offset,
        limit: resolved_limit,
    })
}

fn parse_kst_day_bounds(kst_date: &str) -> Result<(UtcTimestamp, UtcTimestamp), LabError> {
    let naive_date = chrono::NaiveDate::parse_from_str(kst_date, "%Y-%m-%d").map_err(|error| {
        LabError::InvalidConfig(format!("kst_date '{kst_date}' must be YYYY-MM-DD: {error}"))
    })?;
    if naive_date.format("%Y-%m-%d").to_string() != kst_date {
        return Err(LabError::InvalidConfig(
            "kst_date must use canonical zero-padded YYYY-MM-DD".into(),
        ));
    }
    let midnight_kst = naive_date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| LabError::InvalidConfig("invalid KST midnight".into()))?;
    let start_utc = midnight_kst
        .and_utc()
        .checked_sub_signed(chrono::Duration::seconds(PERIOD_REVIEW_KST_OFFSET_SECONDS))
        .ok_or_else(|| LabError::InvalidConfig("KST day start exceeds UTC range".into()))?;
    let end_utc = start_utc
        .checked_add_signed(chrono::Duration::days(1))
        .ok_or_else(|| LabError::InvalidConfig("KST day end exceeds UTC range".into()))?;
    Ok((UtcTimestamp(start_utc), UtcTimestamp(end_utc)))
}

#[cfg(test)]
mod period_review_contract_tests {
    use super::*;

    #[test]
    fn validates_kst_xor_utc_bounds_and_limit_strictly() -> Result<(), LabError> {
        let kst = validate_period_review_window(Some("2026-10-14"), None, None, 0, None)?;
        assert_eq!(kst.kst_date.as_deref(), Some("2026-10-14"));
        assert_eq!(kst.period_start_utc.to_rfc3339(), "2026-10-13T15:00:00Z");
        assert_eq!(kst.period_end_utc.to_rfc3339(), "2026-10-14T15:00:00Z");
        assert_eq!(kst.limit, DEFAULT_AUTOMATION_PERIOD_REVIEW_LIMIT);

        let start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let end = UtcTimestamp::parse_rfc3339("2026-10-14T06:00:00Z")?;
        let explicit = validate_period_review_window(None, Some(start), Some(end), 10, Some(500))?;
        assert_eq!(explicit.kst_date, None);
        assert_eq!(explicit.offset, 10);
        assert_eq!(explicit.limit, 500);

        // Both, neither, partial, reversed, malformed date, out-of-range limit all fail closed.
        assert!(matches!(
            validate_period_review_window(Some("2026-10-14"), Some(start), Some(end), 0, None),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_period_review_window(None, None, None, 0, None),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_period_review_window(None, Some(start), None, 0, None),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_period_review_window(None, None, Some(end), 0, None),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_period_review_window(None, Some(end), Some(start), 0, None),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_period_review_window(None, Some(start), Some(start), 0, None),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_period_review_window(Some("2026-1-4"), None, None, 0, None),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_period_review_window(Some("2026-10-14"), None, None, 0, Some(0)),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            validate_period_review_window(Some("2026-10-14"), None, None, 0, Some(501)),
            Err(LabError::InvalidConfig(_))
        ));
        Ok(())
    }

    #[test]
    fn performance_report_deserializes_legacy_payload_without_episode_summary()
    -> Result<(), LabError> {
        let legacy = serde_json::json!({
            "schema_version": "1.0",
            "session": {
                "session_id": AutomationSessionId::from_seed("legacy-perf"),
                "mode": "MOCK",
                "state": "STOPPED",
                "policy_ref": {
                    "policy_id": crate::PolicyId::from_seed("legacy-pol"),
                    "revision_id": crate::PolicyRevisionId::from_seed("legacy-rev"),
                    "definition_digest": ContentHash::of_bytes(b"legacy-def"),
                },
                "market": "KRW-BTC",
                "decision_interval": "h1",
                "risk": {
                    "max_order_notional_krw": "100000",
                    "max_daily_notional_krw": "500000",
                    "max_asset_exposure_krw": "500000",
                    "max_daily_loss_krw": "50000",
                    "max_open_orders": 2,
                    "max_orders_per_interval": 2,
                    "max_balance_age_seconds": 30,
                    "max_feed_age_seconds": 30
                },
                "created_at_utc": "2026-01-01T00:00:00Z",
                "updated_at_utc": "2026-01-01T01:00:00Z"
            },
            "snapshot_digest": ContentHash::of_bytes(b"legacy-snap"),
            "snapshot_at_utc": "2026-01-01T01:00:00Z",
            "decision_count": 0,
            "warmup_record_count": 0,
            "buy_signal_count": 0,
            "sell_signal_count": 0,
            "hold_signal_count": 0,
            "rejected_intent_count": 0,
            "order_count": 0,
            "fill_count": 0,
            "buy_funds_krw": "0",
            "sell_funds_krw": "0",
            "paid_fees_krw": "0",
            "net_quote_cashflow_krw": "0",
            "realized_pnl_krw": { "value": "0", "unit": "KRW", "unavailable_reason": null },
            "unrealized_pnl_krw": { "value": "0", "unit": "KRW", "unavailable_reason": null },
            "total_pnl_krw": { "value": "0", "unit": "KRW", "unavailable_reason": null },
            "return_ratio": { "value": null, "unit": "RATIO", "unavailable_reason": "NO_ATTRIBUTABLE_SESSION_CAPITAL_BASIS" },
            "max_drawdown_ratio": { "value": null, "unit": "RATIO", "unavailable_reason": "NO_ATTRIBUTABLE_SESSION_EQUITY_SERIES" },
            "remaining_volume": "0",
            "remaining_cost_krw": "0",
            "mark_price_krw": null,
            "mark_at_utc": null,
            "mark_observation_id": null,
            "mark_content_digest": null,
            "opening_inventory": null,
            "methodology": "legacy",
            "warnings": []
        });
        let report: AutomationPerformanceReport = serde_json::from_value(legacy)?;
        assert!(report.episode_summary.is_none());
        let roundtrip = serde_json::to_value(&report)?;
        assert!(roundtrip.get("episode_summary").is_none());
        Ok(())
    }
    #[test]
    fn episode_summary_without_profit_factor_reads_as_unreported() -> Result<(), serde_json::Error>
    {
        let metric = serde_json::json!({ "value": null, "unit": "RATIO", "unavailable_reason": "NO_CLOSED_EPISODES" });
        let summary: AutomationStrategyEpisodeSummary =
            serde_json::from_value(serde_json::json!({
                "total_episode_count": 0,
                "closed_episode_count": 0,
                "winning_episode_count": 0,
                "losing_episode_count": 0,
                "breakeven_episode_count": 0,
                "open_episode_count": 0,
                "excluded_external_release_count": 0,
                "period_return_ratio": metric,
                "max_drawdown_ratio": metric,
                "win_rate_ratio": metric,
                "payoff_ratio": metric,
                "expectancy_krw": metric,
                "return_denominator_basis": "ADJUSTED_REFERENCE_EQUITY",
                "capital_flow_adjustment_method": "NONE",
            }))?;
        assert_eq!(summary.profit_factor.value, None);
        assert_eq!(
            summary.profit_factor.unavailable_reason.as_deref(),
            Some("PROFIT_FACTOR_NOT_REPORTED")
        );
        Ok(())
    }
}
