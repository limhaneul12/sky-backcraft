//! Cross-session portfolio overview. LIVE and PAPER are separate books and are never summed;
//! every result is net of fees, and an unknown value is null with a reason, never zero.

use super::{AutomationReviewMetric, QuoteAmount, SignedAmount, UtcTimestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PortfolioOverview {
    pub as_of_utc: UtcTimestamp,
    pub live: ModeOverview,
    pub paper: ModeOverview,
    /// True when at least one session could not be folded in; totals cover the rest only.
    pub partial: bool,
    /// True when more sessions exist than the bounded roster read.
    pub roster_truncated: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModeOverview {
    pub sessions_total: u64,
    pub sessions_running: u64,
    pub sessions_paused: u64,
    pub sessions_needing_attention: u64,
    pub pnl: ModePnl,
    pub trades: TradeStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModePnl {
    pub realized_krw: Option<SignedAmount>,
    pub unrealized_krw: Option<SignedAmount>,
    pub total_krw: Option<SignedAmount>,
    pub unavailable_reason: Option<String>,
}

/// Closed-trade statistics over net-of-fee episode results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TradeStats {
    pub closed: u64,
    pub wins: u64,
    pub losses: u64,
    pub breakeven: u64,
    pub win_rate_ratio: AutomationReviewMetric,
    /// Sum of winning net results.
    pub gross_profit_krw: Option<QuoteAmount>,
    /// Absolute sum of losing net results.
    pub gross_loss_krw: Option<QuoteAmount>,
    pub net_realized_krw: Option<SignedAmount>,
    /// `gross_profit / gross_loss`; null with a reason when there is no loss.
    pub profit_factor: AutomationReviewMetric,
    pub payoff_ratio: AutomationReviewMetric,
    pub expectancy_krw: AutomationReviewMetric,
    pub unavailable_reason: Option<String>,
}
