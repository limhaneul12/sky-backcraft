//! Rules-program AST types, indicator definitions, and expression trees.

use crate::PositionState;
use crate::experiment::finite_statistic;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RulesProgram {
    pub indicators: Vec<PolicyIndicator>,
    pub states: Vec<PolicyState>,
    pub rules: Vec<PolicyRule>,
    pub fallback: PolicyTarget,
    pub signal_expiry: PolicySignalExpiry,
    /// Explicit semantic roles for rule-condition nodes. Empty preserves the
    /// original policy definition bytes and leaves observed roles unspecified.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub condition_roles: Vec<PolicyConditionRoleDeclaration>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyIndicator {
    pub id: String,
    pub indicator: PolicyIndicatorKind,
    /// Source candle interval for this indicator. Absent (or equal to the
    /// decision interval) uses the decision stream; a different interval
    /// declares a multi-timeframe source fed from completed bars of that
    /// interval whose close time is at or before each decision time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_interval: Option<crate::CandleInterval>,
    /// Source market for this indicator. Absent (or equal to the evaluated
    /// market) uses the evaluated market's stream; a different market declares
    /// a cross-market reference feed fed from completed bars of that market
    /// whose close time is at or before each decision time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market: Option<crate::MarketId>,
}

/// Input candle series fed into a single-series rolling indicator.
///
/// Serialized only when it differs from the indicator's legacy default
/// (`Close`, or `High`/`Low` for `PriorHigh`/`PriorLow`) so existing policy
/// definitions retain byte-identical JSON and SHA-256 digests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicySeries {
    Open,
    High,
    Low,
    #[default]
    Close,
    Volume,
    QuoteTurnover,
}

impl PolicySeries {
    #[must_use]
    pub const fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }

    #[must_use]
    pub const fn is_high(&self) -> bool {
        matches!(self, Self::High)
    }

    #[must_use]
    pub const fn is_low(&self) -> bool {
        matches!(self, Self::Low)
    }

    #[must_use]
    pub const fn default_high() -> Self {
        Self::High
    }

    #[must_use]
    pub const fn default_low() -> Self {
        Self::Low
    }

    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::High => "high",
            Self::Low => "low",
            Self::Close => "close",
            Self::Volume => "volume",
            Self::QuoteTurnover => "quote_turnover",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyIndicatorKind {
    Open,
    High,
    Low,
    Close,
    Volume,
    QuoteTurnover,
    Sma {
        window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    Ema {
        window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    Rsi {
        window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    SampleVol {
        window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    AnnualVol {
        window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    PriorHigh {
        window: usize,
        #[serde(
            default = "PolicySeries::default_high",
            skip_serializing_if = "PolicySeries::is_high"
        )]
        series: PolicySeries,
    },
    PriorLow {
        window: usize,
        #[serde(
            default = "PolicySeries::default_low",
            skip_serializing_if = "PolicySeries::is_low"
        )]
        series: PolicySeries,
    },
    Atr {
        window: usize,
    },
    Vwap {
        window: usize,
    },
    BollingerUpper {
        window: usize,
        #[serde(deserialize_with = "finite_statistic")]
        multiplier: f64,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    BollingerLower {
        window: usize,
        #[serde(deserialize_with = "finite_statistic")]
        multiplier: f64,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    BollingerBandwidth {
        window: usize,
        #[serde(deserialize_with = "finite_statistic")]
        multiplier: f64,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    BollingerPercentB {
        window: usize,
        #[serde(deserialize_with = "finite_statistic")]
        multiplier: f64,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    MacdLine {
        fast_window: usize,
        slow_window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    MacdSignal {
        fast_window: usize,
        slow_window: usize,
        signal_window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    MacdHistogram {
        fast_window: usize,
        slow_window: usize,
        signal_window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    ZScore {
        window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    Roc {
        window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
    DrawdownFromHigh {
        window: usize,
        #[serde(default, skip_serializing_if = "PolicySeries::is_close")]
        series: PolicySeries,
    },
}

/// Lifecycle scope for a policy state slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyStateScope {
    /// Persistent across bars and holding episodes (legacy default).
    #[default]
    Global,
    /// Scoped to the active holding episode: automatically resets to `initial`
    /// while `PositionState::Cash` or when a new episode opens, and evaluates
    /// sequentially on `PositionState::Long` bars so subsequent `Episode` states
    /// and rules on the same bar observe updated values.
    Episode,
}

impl PolicyStateScope {
    /// True when the scope is the default [`Self::Global`], used to omit the field
    /// when serializing legacy policy definitions so their canonical digests remain identical.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Global)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyState {
    pub id: String,
    #[serde(deserialize_with = "finite_statistic")]
    pub initial: f64,
    #[serde(default, skip_serializing_if = "PolicyStateScope::is_default")]
    pub scope: PolicyStateScope,
    pub next: NumericExpr,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum NumericExpr {
    Constant {
        #[serde(deserialize_with = "finite_statistic")]
        value: f64,
    },
    Indicator {
        id: String,
    },
    State {
        id: String,
    },
    ActualWeight,
    ActualQty,
    HeldBars,
    HeldSeconds,
    EntryPrice,
    UnrealizedReturnBps,
    TrailingDrawdownBps,
    AvgEntryPrice,
    AvgCostPrice,
    CostBasisKrw,
    AllocatedEntryFeeKrw,
    TotalCostBasisKrw,
    CostReturnBps,
    GrossUnrealizedPnlKrw,
    NetUnrealizedPnlKrw,
    NetUnrealizedReturnBps,
    LiquidationNetPnlKrw,
    LiquidationNetReturnBps,
    RoundTripCostKrw,
    RoundTripCostBps,
    EpisodePeakClose,
    EpisodeTroughClose,
    PeakCostReturnBps,
    CostTrailingDrawdownBps,
    PeakLiquidationNetPnlKrw,
    PeakLiquidationReturnBps,
    BarRangeBps,
    BarBodyBps,
    CloseLocation,
    EpisodeFillCount,
    LastFillPrice,
    SecondsSinceLastFill,
    MoveSinceLastFillBps,
    UtcHour,
    UtcMinute,
    Add {
        left: Box<Self>,
        right: Box<Self>,
    },
    Sub {
        left: Box<Self>,
        right: Box<Self>,
    },
    Mul {
        left: Box<Self>,
        right: Box<Self>,
    },
    Div {
        left: Box<Self>,
        right: Box<Self>,
    },
    Min {
        left: Box<Self>,
        right: Box<Self>,
    },
    Max {
        left: Box<Self>,
        right: Box<Self>,
    },
    Abs {
        value: Box<Self>,
    },
    Clamp {
        value: Box<Self>,
        min: Box<Self>,
        max: Box<Self>,
    },
    If {
        condition: Box<BoolExpr>,
        then_value: Box<Self>,
        else_value: Box<Self>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CompareOp {
    Gt,
    Gte,
    Lt,
    Lte,
    Eq,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum BoolExpr {
    Compare {
        comparison: CompareOp,
        left: NumericExpr,
        right: NumericExpr,
    },
    And {
        conditions: Vec<Self>,
    },
    Or {
        conditions: Vec<Self>,
    },
    Not {
        condition: Box<Self>,
    },
    CrossesAbove {
        left: NumericExpr,
        right: NumericExpr,
    },
    CrossesBelow {
        left: NumericExpr,
        right: NumericExpr,
    },
    PositionIs {
        state: PositionState,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyRule {
    pub id: String,
    pub condition: BoolExpr,
    pub target: PolicyTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyConditionRole {
    /// No explicit role metadata was supplied for this AST node.
    Unspecified,
    Entry,
    /// A declared exclusive entry-count ceiling evaluated as `used < limit`.
    EntryQuota,
    Filter,
    Exit,
    Classification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyConditionRoleDeclaration {
    /// Stable evaluator AST path, rooted at `rule:{id}:when`.
    pub ast_path: String,
    /// Role labels are metadata only; the evaluator never branches on them.
    pub role: PolicyConditionRole,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyTarget {
    Hold,
    Weight { value: NumericExpr },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicySignalExpiry {
    EndOfRange,
    DecisionBars { bars: u32 },
}
