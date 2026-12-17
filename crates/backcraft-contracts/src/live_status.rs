//! Server-computed LIVE status: the one answer to "what state is this and what do I do now"
//! that the desktop band and an AI agent both read. Unknown values stay null with a reason.

use super::{AssetQuantity, AutomationSessionId, MarketId, SignedAmount, UtcTimestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// `live_status` tool input. Without `session_id` the account's LIVE view is projected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveStatusQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<AutomationSessionId>,
}

/// Status kind. The builder evaluates, highest priority first: `EMERGENCY_STOPPED`;
/// `NO_SESSION` (or `STOPPED_HOLDING_RECORD` when another session holds a record);
/// `ACCOUNT_FEED_DOWN` for a running, paused or reconciling session; `NEEDS_RECONCILIATION`;
/// `PAUSED`; `FAULTED` (session FAULTED) or `NEEDS_ATTENTION` (approval wait);
/// `STOPPED_HOLDING_RECORD` or `STOPPED` for a stopped session; then, for a running session,
/// `NEEDS_ATTENTION` (unmanaged or at-risk position), `UNKNOWN` (send switch or readiness
/// unread), `OUTSIDE_WINDOW` (held outside the window with no stop), `STOPPED_HOLDING_RECORD`
/// (another session's leftover record), `ENTRY_BLOCKED`, `WINDOW_ENDED_GUARDING_STOP` (ended,
/// held, stop armed) or `OUTSIDE_WINDOW`, and last `RUNNING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LiveStatusState {
    Running,
    Paused,
    NeedsReconciliation,
    AccountFeedDown,
    NoSession,
    WindowEndedGuardingStop,
    OutsideWindow,
    StoppedHoldingRecord,
    Stopped,
    Faulted,
    NeedsAttention,
    EntryBlocked,
    EmergencyStopped,
    Unknown,
}

/// The one next step the status names. Every step is an existing, separately confirmed flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LiveNextActionId {
    None,
    Release,
    Ack,
    Refresh,
    Resume,
    /// Restart the private account connection: a desktop-only operator route.
    RestartAccountFeed,
}

/// Who can take the next step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LiveActionWho {
    None,
    Ai,
    AiOrOwner,
    OwnerDesktop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveNextAction {
    pub id: LiveNextActionId,
    pub label_ko: String,
    pub enabled: bool,
    /// Plain-language reason beside a disabled step; never a raw code.
    pub disabled_reason_ko: Option<String>,
    pub who: LiveActionWho,
    /// MCP tool and action an AI would call, e.g. `automation_session_write resume`.
    pub tool_hint: Option<String>,
    pub target_session_id: Option<AutomationSessionId>,
}

/// Read-only strategy window of the projected session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveStrategyWindow {
    pub active_from: Option<UtcTimestamp>,
    pub active_until: Option<UtcTimestamp>,
    pub ended: bool,
}

/// Exactly two holding numbers: what the account really holds and what the strategy bought.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveHoldingsFacts {
    /// Base asset code of the projected market, e.g. `BTC`.
    pub symbol: String,
    /// Account balance of `symbol` including locked quantity; null when not freshly read.
    pub account_total_quantity: Option<AssetQuantity>,
    /// Sum of strategy-owned quantity over the account's LIVE sessions on this market.
    pub strategy_bought_quantity: Option<AssetQuantity>,
    pub unavailable_reason: Option<String>,
}

/// What one amount beside the sentence measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LiveStatusAmountKind {
    /// Observed minus expected KRW of an unexplained account flow; positive is money in.
    AccountFlowDifferenceKrw,
    /// Observed minus expected quantity of one coin in an unexplained account flow.
    AccountFlowDifferenceAsset,
    /// The latest KRW deposit the server acknowledged on its own.
    LastAutoAcknowledgedDepositKrw,
    LossUsedKrw,
    LossLimitKrw,
    /// Limit minus used, never below zero.
    LossRemainingKrw,
    /// KRW the exchange holds locked for open orders.
    OpenOrderLockedKrw,
    /// KRW allocated to this session's strategy, named while the allocation admits no new risk.
    CapitalAllocatedKrw,
    /// What of the allocation a buy could use now.
    CapitalAvailableForBuyKrw,
    /// What the account really holds of the market's base asset, including locked.
    AccountHoldingQuantity,
    /// What the account's LIVE strategies bought on this market.
    StrategyBoughtQuantity,
}

/// One amount the cause sentence names, for a client that reads numbers rather than prose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveStatusAmount {
    pub kind: LiveStatusAmountKind,
    pub label_ko: String,
    /// Exact decimal, signed for an account-flow difference.
    pub value: SignedAmount,
    /// `KRW`, or the asset code of a quantity.
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LiveStatusProjection {
    pub as_of_utc: UtcTimestamp,
    pub session_id: Option<AutomationSessionId>,
    pub market: Option<MarketId>,
    pub state: LiveStatusState,
    pub headline_ko: String,
    pub cause_ko: String,
    /// A held position that nothing is protecting: the band announces it as an alert.
    pub alert: bool,
    pub strategy_window: Option<LiveStrategyWindow>,
    pub next_action: LiveNextAction,
    pub holdings: Option<LiveHoldingsFacts>,
    /// Raw reason codes and ids, for the "details" disclosure only.
    pub detail_codes: Vec<String>,
    /// The amounts `cause_ko` names, on the `live_status` tool only. The desktop bundle omits
    /// them and keeps its sentences amount-free, because the desktop can mask balances and a
    /// sentence cannot be masked. Absent when the cause names no amount; unknown is never zero.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amounts: Vec<LiveStatusAmount>,
}
