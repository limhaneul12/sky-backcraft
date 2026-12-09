//! Causal regime classification contracts: OHLCV-only features, deterministic
//! rule labels and frozen gating policies. Labels use only data at or before
//! each decision time — never the future path.

use super::{ContentHash, LabError, MarketId, UtcTimestamp, Weight};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const CLASSIFIER_REVISION: &str = "rule-v1-ohlcv-sma-slope-vol";
pub const MAX_CLASSIFIER_LOOKBACK: usize = 5_000;
pub const MAX_REGIME_HYSTERESIS_BARS: u32 = 5_000;

/// Deterministic, frozen rule classifier parameters.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegimeClassifierSpec {
    /// Frozen identity of this rule set; changes invalidate comparability.
    pub revision: String,
    /// Slowest SMA window. Required ordering: `sma_long >= sma_short >= sma_mid`.
    pub sma_long: usize,
    /// Fastest SMA window despite its name. Required ordering:
    /// `sma_long >= sma_short >= sma_mid`.
    pub sma_mid: usize,
    /// Middle SMA window, also used for the slope. Required ordering:
    /// `sma_long >= sma_short >= sma_mid`.
    pub sma_short: usize,
    /// Bars between SMA samples for the short-average slope.
    pub slope_lookback: usize,
    /// Realized-volatility window (sample std of per-bar returns).
    pub vol_lookback: usize,
    /// ATR window for the ATR/price feature.
    pub atr_lookback: usize,
    /// Optional annualized realized-vol thresholds for the volatility overlay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub high_vol_annualized: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_vol_annualized: Option<f64>,
}

impl RegimeClassifierSpec {
    /// # Errors
    /// Rejects unbounded lookbacks, unordered averages and crossed vol bounds.
    pub fn validate(&self) -> Result<(), LabError> {
        if self.revision.is_empty() || self.revision.len() > 64 {
            return Err(LabError::InvalidConfig(
                "classifier revision must be 1..=64 characters".into(),
            ));
        }
        for length in [
            self.sma_long,
            self.sma_mid,
            self.sma_short,
            self.slope_lookback,
            self.vol_lookback,
            self.atr_lookback,
        ] {
            if !(2..=MAX_CLASSIFIER_LOOKBACK).contains(&length) {
                return Err(LabError::InvalidConfig(format!(
                    "classifier lookback {length} must be in 2..={MAX_CLASSIFIER_LOOKBACK}"
                )));
            }
        }
        if self.sma_long < self.sma_short || self.sma_short < self.sma_mid {
            return Err(LabError::InvalidConfig(
                "classifier requires sma_long >= sma_short >= sma_mid".into(),
            ));
        }
        if let (Some(high), Some(low)) = (self.high_vol_annualized, self.low_vol_annualized) {
            if !high.is_finite() || !low.is_finite() || high <= low || high <= 0.0 {
                return Err(LabError::InvalidConfig(
                    "vol thresholds require 0 <= low < high and finite values".into(),
                ));
            }
        } else if self.high_vol_annualized.is_some() || self.low_vol_annualized.is_some() {
            return Err(LabError::InvalidConfig(
                "both vol thresholds must be set together".into(),
            ));
        }
        Ok(())
    }

    /// Completed bars needed before the first non-unknown label.
    #[must_use]
    pub fn warmup_bars(&self) -> usize {
        self.sma_long.max(self.vol_lookback).max(self.atr_lookback) + self.slope_lookback
    }
}

/// Trend regime label; `Unknown` marks insufficient warmup, never a guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RegimeLabel {
    TrendUp,
    TrendDown,
    Chop,
    Unknown,
}

/// Orthogonal volatility state; only set when both thresholds are frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VolState {
    HighVol,
    NormalVol,
    LowVol,
}

/// OHLCV-only features at one decision time; all values are PIT.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegimeFeatures {
    /// `close / SMA(long) - 1`.
    pub close_vs_sma_long: f64,
    /// `SMA(mid) / SMA(short) - 1`.
    pub sma_mid_vs_short: f64,
    /// Per-bar slope of the short SMA over `slope_lookback` bars.
    pub sma_short_slope: f64,
    /// `ATR / close` over the ATR window.
    pub atr_ratio: f64,
    /// Annualized realized volatility over the volatility window.
    pub realized_vol_annualized: f64,
    /// Volume relative to its rolling average (>= 0).
    pub volume_expansion: f64,
    /// Fraction of up closes over the slope lookback window.
    pub directional_persistence: f64,
}

/// One causal regime observation with its exact input identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegimeObservation {
    pub market: MarketId,
    pub decision_time: UtcTimestamp,
    /// Classification features are absent only during frozen classifier
    /// warmup. UNKNOWN never carries fabricated zero features.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<RegimeFeatures>,
    pub regime: RegimeLabel,
    pub vol_state: VolState,
    pub classifier_revision: String,
    /// Digest binding the classifier revision, dataset identity, decision time
    /// and window geometry; the observation never re-hashes whole bars.
    pub causal_input_digest: ContentHash,
}

/// Gating action derived from one regime label.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum RegimeGateAction {
    Enabled,
    Disabled,
    ReducedExposure {
        max_weight: Weight,
    },
    /// Opt-in v1 policy that separates entry permission, position management,
    /// and the account-wide gross-exposure budget.
    AdaptiveV1 {
        entry: RegimeEntryAction,
        position: RegimePositionAction,
        risk_budget: RegimeRiskBudgetAction,
        /// Consecutive candidate labels required before changing the applied
        /// regime. `1` disables temporal hysteresis.
        hysteresis_bars: u32,
        /// Completed bars the applied regime must remain active before the
        /// next non-UNKNOWN transition can take effect.
        min_dwell_bars: u32,
    },
}

/// Whether an adaptive regime permits increasing a position from cash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RegimeEntryAction {
    Allow,
    Block,
}

/// Independent policy for managing an existing position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum RegimePositionAction {
    /// Apply the strategy's target as evaluated, including strategy exits.
    FollowStrategy,
    /// Keep or reduce exposure; a larger strategy target cannot add exposure.
    HoldExisting,
    /// Reduce an existing position to this ceiling, never increase it.
    ReduceTo { max_weight: Weight },
    /// Explicitly close the existing position on this applied regime.
    Liquidate,
}

/// Independent account-level gross exposure policy for one applied regime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum RegimeRiskBudgetAction {
    /// Use only the portfolio's frozen gross exposure limit.
    PortfolioDefault,
    /// Further cap gross account exposure; sells remain available above it.
    MaxGrossExposure { max_weight: Weight },
}

impl RegimeRiskBudgetAction {
    /// Additional account-wide gross exposure ceiling, if configured.
    #[must_use]
    pub const fn max_gross_exposure(self) -> Option<Weight> {
        match self {
            Self::PortfolioDefault => None,
            Self::MaxGrossExposure { max_weight } => Some(max_weight),
        }
    }
}

impl RegimeGateAction {
    /// Whether strategy entries are permitted under this action.
    #[must_use]
    pub fn allows_entries(&self) -> bool {
        match self {
            Self::Disabled => false,
            Self::AdaptiveV1 { entry, .. } => *entry == RegimeEntryAction::Allow,
            Self::Enabled | Self::ReducedExposure { .. } => true,
        }
    }

    /// Exposure ceiling implied by this action; `None` means uncapped.
    #[must_use]
    pub fn exposure_cap(&self) -> Option<Weight> {
        match self {
            Self::Enabled => None,
            Self::Disabled => Some(Weight::new(rust_decimal::Decimal::ZERO).ok()?),
            Self::ReducedExposure { max_weight } => Some(*max_weight),
            Self::AdaptiveV1 { position, .. } => match position {
                RegimePositionAction::FollowStrategy | RegimePositionAction::HoldExisting => None,
                RegimePositionAction::ReduceTo { max_weight } => Some(*max_weight),
                RegimePositionAction::Liquidate => {
                    Some(Weight::new(rust_decimal::Decimal::ZERO).ok()?)
                }
            },
        }
    }
}

/// Frozen per-label gating rules for one strategy family.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegimeGateRule {
    pub trend_up: RegimeGateAction,
    pub trend_down: RegimeGateAction,
    pub chop: RegimeGateAction,
    pub unknown: RegimeGateAction,
}

impl RegimeGateRule {
    /// # Errors
    /// Rejects invalid exposure caps and mixed or inconsistent adaptive rules.
    pub fn validate(&self) -> Result<(), LabError> {
        let mut adaptive_mode = None;
        let mut transition_controls = None;
        for (name, action) in [
            ("trend_up", &self.trend_up),
            ("trend_down", &self.trend_down),
            ("chop", &self.chop),
            ("unknown", &self.unknown),
        ] {
            let is_adaptive = matches!(action, RegimeGateAction::AdaptiveV1 { .. });
            if adaptive_mode.is_some_and(|adaptive| adaptive != is_adaptive) {
                return Err(LabError::InvalidConfig(
                    "regime gate must use either legacy actions or ADAPTIVE_V1 for all labels"
                        .into(),
                ));
            }
            adaptive_mode = Some(is_adaptive);

            if let RegimeGateAction::ReducedExposure { max_weight } = action
                && (max_weight.get() <= rust_decimal::Decimal::ZERO
                    || max_weight.get() > rust_decimal::Decimal::ONE)
            {
                return Err(LabError::InvalidConfig(format!(
                    "{name} reduced exposure must be in (0,1]"
                )));
            }

            if let RegimeGateAction::AdaptiveV1 {
                position,
                risk_budget,
                hysteresis_bars,
                min_dwell_bars,
                ..
            } = action
            {
                if !(1..=MAX_REGIME_HYSTERESIS_BARS).contains(hysteresis_bars)
                    || *min_dwell_bars > MAX_REGIME_HYSTERESIS_BARS
                {
                    return Err(LabError::InvalidConfig(format!(
                        "{name} adaptive hysteresis and dwell must be in bounded bar ranges"
                    )));
                }
                if let RegimePositionAction::ReduceTo { max_weight } = position
                    && (max_weight.get() <= rust_decimal::Decimal::ZERO
                        || max_weight.get() > rust_decimal::Decimal::ONE)
                {
                    return Err(LabError::InvalidConfig(format!(
                        "{name} position reduction must be in (0,1]"
                    )));
                }
                if let RegimeRiskBudgetAction::MaxGrossExposure { max_weight } = risk_budget
                    && (max_weight.get() < rust_decimal::Decimal::ZERO
                        || max_weight.get() > rust_decimal::Decimal::ONE)
                {
                    return Err(LabError::InvalidConfig(format!(
                        "{name} account risk budget must be in [0,1]"
                    )));
                }
                let controls = (*hysteresis_bars, *min_dwell_bars);
                if transition_controls.is_some_and(|current| current != controls) {
                    return Err(LabError::InvalidConfig(
                        "ADAPTIVE_V1 hysteresis and dwell must match across all labels".into(),
                    ));
                }
                transition_controls = Some(controls);
            }
        }
        Ok(())
    }

    /// Shared timing controls for a validated adaptive rule, if enabled.
    #[must_use]
    pub(crate) fn adaptive_controls(&self) -> Option<(u32, u32)> {
        match self.action(RegimeLabel::TrendUp) {
            RegimeGateAction::AdaptiveV1 {
                hysteresis_bars,
                min_dwell_bars,
                ..
            } => Some((*hysteresis_bars, *min_dwell_bars)),
            RegimeGateAction::Enabled
            | RegimeGateAction::Disabled
            | RegimeGateAction::ReducedExposure { .. } => None,
        }
    }

    /// The action for one label.
    #[must_use]
    pub fn action(&self, regime: RegimeLabel) -> &RegimeGateAction {
        match regime {
            RegimeLabel::TrendUp => &self.trend_up,
            RegimeLabel::TrendDown => &self.trend_down,
            RegimeLabel::Chop => &self.chop,
            RegimeLabel::Unknown => &self.unknown,
        }
    }
}

/// Frozen classifier plus gating rules for a portfolio run.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegimeGateSpec {
    pub classifier: RegimeClassifierSpec,
    pub rules: RegimeGateRule,
}

impl RegimeGateSpec {
    /// # Errors
    /// Propagates classifier and rule validation failures.
    pub fn validate(&self) -> Result<(), LabError> {
        self.classifier.validate()?;
        self.rules.validate()
    }
}

/// Aggregate regime share summary for one gated run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegimeSummary {
    /// Decision-bar count per label.
    pub bars: std::collections::BTreeMap<String, u64>,
    /// Label-transition count along the decision timeline.
    pub transitions: u64,
}

impl RegimeSummary {
    /// Aggregate one run's observations in decision-time order.
    ///
    /// # Errors
    /// Retains the result shape used by callers while aggregating only typed
    /// labels; no string parsing or fallback participates.
    pub fn from_observations(observations: &[RegimeObservation]) -> Result<Self, LabError> {
        let mut ordered: Vec<&RegimeObservation> = observations.iter().collect();
        ordered.sort_by(|left, right| {
            left.decision_time
                .cmp(&right.decision_time)
                .then_with(|| left.market.code().cmp(&right.market.code()))
        });
        let mut bars = std::collections::BTreeMap::new();
        let mut transitions = 0_u64;
        let mut previous = std::collections::BTreeMap::<String, RegimeLabel>::new();
        for observation in ordered {
            let key = match observation.regime {
                RegimeLabel::TrendUp => "TREND_UP",
                RegimeLabel::TrendDown => "TREND_DOWN",
                RegimeLabel::Chop => "CHOP",
                RegimeLabel::Unknown => "UNKNOWN",
            }
            .to_string();
            bars.entry(key.clone())
                .and_modify(|count: &mut u64| *count = count.saturating_add(1))
                .or_insert(1_u64);
            let market = observation.market.code();
            if previous
                .insert(market, observation.regime)
                .is_some_and(|label| label != observation.regime)
            {
                transitions = transitions.saturating_add(1);
            }
        }
        Ok(Self { bars, transitions })
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn classifier_window_ordering_is_enforced_and_stated_in_the_schema()
    -> Result<(), Box<dyn std::error::Error>> {
        let spec = |sma_long, sma_short, sma_mid| RegimeClassifierSpec {
            revision: "ordering".to_owned(),
            sma_long,
            sma_mid,
            sma_short,
            slope_lookback: 3,
            vol_lookback: 20,
            atr_lookback: 14,
            high_vol_annualized: None,
            low_vol_annualized: None,
        };
        assert!(spec(50, 20, 10).validate().is_ok());
        assert!(
            spec(50, 10, 20).validate().is_err(),
            "sma_mid is the fastest"
        );
        assert!(spec(10, 20, 5).validate().is_err());
        let schema = serde_json::to_value(schemars::schema_for!(RegimeClassifierSpec))?;
        for field in ["sma_long", "sma_mid", "sma_short"] {
            let description = schema["properties"][field]["description"]
                .as_str()
                .unwrap_or_default();
            assert!(
                description.contains("sma_long >= sma_short >= sma_mid"),
                "{field}: {description}"
            );
        }
        Ok(())
    }

    #[test]
    fn regime_summary_counts_bars_and_transitions_per_market()
    -> Result<(), Box<dyn std::error::Error>> {
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let observation = |time: &str,
                           label: RegimeLabel|
         -> Result<RegimeObservation, Box<dyn std::error::Error>> {
            Ok(RegimeObservation {
                market: market.clone(),
                decision_time: UtcTimestamp::parse_rfc3339(time)?,
                features: Some(RegimeFeatures {
                    close_vs_sma_long: 0.0,
                    sma_mid_vs_short: 0.0,
                    sma_short_slope: 0.0,
                    atr_ratio: 0.0,
                    realized_vol_annualized: 0.0,
                    volume_expansion: 0.0,
                    directional_persistence: 0.0,
                }),
                regime: label,
                vol_state: VolState::NormalVol,
                classifier_revision: "test".into(),
                causal_input_digest: ContentHash::of_bytes(time.as_bytes()),
            })
        };
        let observations = vec![
            observation("2025-01-01T02:00:00Z", RegimeLabel::Unknown)?,
            observation("2025-01-01T03:00:00Z", RegimeLabel::TrendUp)?,
            observation("2025-01-01T04:00:00Z", RegimeLabel::TrendUp)?,
            observation("2025-01-01T05:00:00Z", RegimeLabel::Chop)?,
        ];
        let summary = RegimeSummary::from_observations(&observations)?;
        assert_eq!(summary.transitions, 2);
        assert_eq!(summary.bars.get("TREND_UP"), Some(&2));
        assert_eq!(summary.bars.get("UNKNOWN"), Some(&1));
        let shuffled = vec![
            observations[3].clone(),
            observations[0].clone(),
            observations[2].clone(),
            observations[1].clone(),
        ];
        assert_eq!(RegimeSummary::from_observations(&shuffled)?, summary);

        let eth = MarketId::parse_upbit("KRW-ETH")?;
        let mut interleaved = observations.clone();
        for (index, label) in [RegimeLabel::Unknown, RegimeLabel::TrendDown]
            .into_iter()
            .enumerate()
        {
            let mut entry = observations[index].clone();
            entry.market = eth.clone();
            entry.regime = label;
            interleaved.push(entry);
        }
        let interleaved = RegimeSummary::from_observations(&interleaved)?;
        assert_eq!(
            interleaved.transitions, 3,
            "two BTC and one ETH transitions"
        );
        Ok(())
    }
}
