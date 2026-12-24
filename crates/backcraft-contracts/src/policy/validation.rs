//! Policy validation, AST resource bounds, and indicator/source warmup analysis.

use super::ast::{
    BoolExpr, CompareOp, NumericExpr, PolicyConditionRole, PolicyIndicatorKind, PolicySignalExpiry,
    PolicyTarget, RulesProgram,
};
use super::trace::exact_entry_count;
use super::{POLICY_SCHEMA_VERSION, PolicyDefinition, PolicyProgram};
use crate::LabError;
use std::collections::{BTreeMap, BTreeSet};

const MAX_DEFINITION_BYTES: usize = 256 * 1024;
const MAX_AST_NODES: usize = 512;
pub(super) const MAX_AST_DEPTH: usize = 20;
const MAX_INDICATORS: usize = 48;
const MAX_RULES: usize = 48;
const MAX_STATES: usize = 24;
const MAX_WINDOW: usize = 5_000;
const MAX_WINDOW_SLOTS: usize = 60_000;

impl PolicyDefinition {
    /// Validate the complete persisted policy definition and all bounded references.
    ///
    /// # Errors
    /// Rejects invalid schemas, names, programs, references, finite values or resource bounds.
    pub fn validate(&self) -> Result<(), LabError> {
        if self.schema_version != POLICY_SCHEMA_VERSION
            || !(1..=64).contains(&self.name.chars().count())
            || self.description.len() > 512
        {
            return Err(LabError::InvalidConfig(
                "policy requires schema 1.0, a 1..=64 character name and <=512 byte description"
                    .into(),
            ));
        }

        let PolicyProgram::Rules { program } = &self.program;
        program.validate()?;

        let serialized = serde_json::to_vec(self)?;
        if serialized.len() > MAX_DEFINITION_BYTES {
            return Err(LabError::ResourceLimit(
                "serialized policy definition exceeds 64 KiB".into(),
            ));
        }
        Ok(())
    }

    /// Every declared cross-interval indicator source of this definition.
    #[must_use]
    pub fn declared_source_intervals(&self) -> Vec<crate::CandleInterval> {
        let PolicyProgram::Rules { program } = &self.program;
        program
            .indicators
            .iter()
            .filter_map(|indicator| indicator.source_interval)
            .collect()
    }

    /// True when any indicator explicitly targets a market other than `evaluated_market`.
    #[must_use]
    pub fn has_external_market_sources(&self, evaluated_market: &crate::MarketId) -> bool {
        let PolicyProgram::Rules { program } = &self.program;
        program.has_external_market_sources(evaluated_market)
    }

    /// Every declared `(source_market, source_interval)` feed for indicators that
    /// specify a `source_interval`, falling back to `default_market` when
    /// `source_market` is absent. Returned deduplicated and sorted deterministically.
    #[must_use]
    pub fn declared_source_feeds(
        &self,
        default_market: &crate::MarketId,
    ) -> Vec<(crate::MarketId, crate::CandleInterval)> {
        let PolicyProgram::Rules { program } = &self.program;
        program.declared_source_feeds(default_market)
    }

    /// Exact causal source requirements for indicators whose stream differs
    /// from `decision_interval`. Duplicate interval declarations collapse to
    /// the largest indicator warmup and the result is stably ordered by width.
    #[must_use]
    pub fn source_requirements(
        &self,
        decision_interval: crate::CandleInterval,
    ) -> Vec<(crate::CandleInterval, usize)> {
        let PolicyProgram::Rules { program } = &self.program;
        program.source_requirements(decision_interval)
    }

    /// Exact causal external source requirements for one target `evaluated_market`
    /// and `decision_interval`. Includes both cross-interval and cross-market
    /// feeds, collapses duplicate `(market, interval)` keys to the maximum warmup,
    /// and sorts deterministically by `(market.code(), interval duration)`.
    #[must_use]
    pub fn source_requirements_for_market(
        &self,
        evaluated_market: &crate::MarketId,
        decision_interval: crate::CandleInterval,
    ) -> Vec<(crate::MarketId, crate::CandleInterval, usize)> {
        let PolicyProgram::Rules { program } = &self.program;
        program.source_requirements_for_market(evaluated_market, decision_interval)
    }

    /// Required completed decision-stream bars before policy evaluation.
    /// Indicators with an explicit `source_market` or a `source_interval`
    /// different from `decision_interval` are warmed on their own streams and
    /// therefore do not inflate this count.
    ///
    /// # Errors
    /// Rejects an invalid definition or warmup arithmetic overflow.
    pub fn decision_warmup_bars(
        &self,
        decision_interval: crate::CandleInterval,
    ) -> Result<usize, LabError> {
        self.validate()?;
        let PolicyProgram::Rules { program } = &self.program;
        program.decision_warmup_bars(decision_interval)
    }

    /// Required completed decision-stream bars for a known `evaluated_market`.
    /// An indicator sits on the decision stream iff its effective interval
    /// matches `decision_interval` AND its `source_market` is absent or equals
    /// `evaluated_market`.
    ///
    /// # Errors
    /// Rejects an invalid definition or warmup arithmetic overflow.
    pub fn decision_warmup_bars_for_market(
        &self,
        evaluated_market: &crate::MarketId,
        decision_interval: crate::CandleInterval,
    ) -> Result<usize, LabError> {
        self.validate()?;
        let PolicyProgram::Rules { program } = &self.program;
        program.decision_warmup_bars_for_market(evaluated_market, decision_interval)
    }

    /// Required completed decision bars before evaluating this policy.
    ///
    /// # Errors
    /// Rejects invalid policy definitions or a warmup calculation overflow.
    pub fn warmup_bars(&self) -> Result<usize, LabError> {
        self.validate()?;
        let PolicyProgram::Rules { program } = &self.program;
        program.warmup_bars()
    }
}

impl RulesProgram {
    fn validate(&self) -> Result<(), LabError> {
        if self.indicators.len() > MAX_INDICATORS
            || self.rules.len() > MAX_RULES
            || self.states.len() > MAX_STATES
        {
            return Err(LabError::ResourceLimit(format!(
                "policy exceeds {MAX_INDICATORS} indicators, {MAX_RULES} rules or {MAX_STATES} states"
            )));
        }
        if let PolicySignalExpiry::DecisionBars { bars } = self.signal_expiry
            && !(1..=MAX_WINDOW).contains(
                &usize::try_from(bars).map_err(|_| {
                    LabError::InvalidConfig("expiry exceeds platform capacity".into())
                })?,
            )
        {
            return Err(LabError::InvalidConfig(
                "decision-bar expiry must be in 1..=5000".into(),
            ));
        }

        let indicator_ids = unique_ids(self.indicators.iter().map(|item| item.id.as_str()))?;
        let state_ids = unique_ids(self.states.iter().map(|item| item.id.as_str()))?;
        unique_ids(self.rules.iter().map(|item| item.id.as_str()))?;

        let mut window_slots = 0_usize;
        for indicator in &self.indicators {
            let slots = indicator.indicator.validate_and_window_slots()?;
            window_slots = window_slots.checked_add(slots).ok_or_else(|| {
                LabError::ResourceLimit("aggregate policy window slots overflow".into())
            })?;
        }
        if window_slots > MAX_WINDOW_SLOTS {
            return Err(LabError::ResourceLimit(format!(
                "aggregate policy window slots exceed {MAX_WINDOW_SLOTS}"
            )));
        }

        let mut limits = AstLimits::default();
        for state in &self.states {
            if !state.initial.is_finite() {
                return Err(LabError::InvalidConfig(
                    "policy state initial value must be finite".into(),
                ));
            }
            state
                .next
                .validate(&indicator_ids, &state_ids, &mut limits, 1)?;
        }
        for rule in &self.rules {
            rule.condition
                .validate(&indicator_ids, &state_ids, &mut limits, 1)?;
            rule.target
                .validate(&indicator_ids, &state_ids, &mut limits, 1)?;
        }
        self.fallback
            .validate(&indicator_ids, &state_ids, &mut limits, 1)?;
        validate_condition_roles(self)
    }

    fn warmup_bars(&self) -> Result<usize, LabError> {
        let base = self
            .indicators
            .iter()
            .map(|indicator| indicator.indicator.warmup_bars())
            .max()
            .unwrap_or(1);
        base.checked_add(usize::from(self.has_cross()))
            .ok_or_else(|| LabError::ResourceLimit("policy warmup calculation overflow".into()))
    }

    fn decision_warmup_bars(
        &self,
        decision_interval: crate::CandleInterval,
    ) -> Result<usize, LabError> {
        let base = self
            .indicators
            .iter()
            .filter(|indicator| {
                indicator.source_interval.unwrap_or(decision_interval) == decision_interval
                    && indicator.source_market.is_none()
            })
            .map(|indicator| indicator.indicator.warmup_bars())
            .max()
            .unwrap_or(1);
        base.checked_add(usize::from(self.has_cross()))
            .ok_or_else(|| LabError::ResourceLimit("policy warmup calculation overflow".into()))
    }

    fn decision_warmup_bars_for_market(
        &self,
        evaluated_market: &crate::MarketId,
        decision_interval: crate::CandleInterval,
    ) -> Result<usize, LabError> {
        let base = self
            .indicators
            .iter()
            .filter(|indicator| {
                indicator.source_interval.unwrap_or(decision_interval) == decision_interval
                    && indicator
                        .source_market
                        .as_ref()
                        .is_none_or(|market| market == evaluated_market)
            })
            .map(|indicator| indicator.indicator.warmup_bars())
            .max()
            .unwrap_or(1);
        base.checked_add(usize::from(self.has_cross()))
            .ok_or_else(|| LabError::ResourceLimit("policy warmup calculation overflow".into()))
    }

    fn has_external_market_sources(&self, evaluated_market: &crate::MarketId) -> bool {
        self.indicators.iter().any(|indicator| {
            indicator
                .source_market
                .as_ref()
                .is_some_and(|market| market != evaluated_market)
        })
    }

    fn declared_source_feeds(
        &self,
        default_market: &crate::MarketId,
    ) -> Vec<(crate::MarketId, crate::CandleInterval)> {
        let mut feeds = Vec::<(crate::MarketId, crate::CandleInterval)>::new();
        for indicator in &self.indicators {
            let Some(interval) = indicator.source_interval else {
                continue;
            };
            let market = indicator
                .source_market
                .clone()
                .unwrap_or_else(|| default_market.clone());
            if !feeds.contains(&(market.clone(), interval)) {
                feeds.push((market, interval));
            }
        }
        feeds.sort_by(|(m1, i1), (m2, i2)| {
            m1.code().cmp(&m2.code()).then_with(|| {
                i1.duration()
                    .num_seconds()
                    .cmp(&i2.duration().num_seconds())
            })
        });
        feeds
    }

    fn source_requirements(
        &self,
        decision_interval: crate::CandleInterval,
    ) -> Vec<(crate::CandleInterval, usize)> {
        let mut requirements = Vec::<(crate::CandleInterval, usize)>::new();
        for indicator in &self.indicators {
            let source = indicator.source_interval.unwrap_or(decision_interval);
            if source == decision_interval {
                continue;
            }
            let warmup = indicator.indicator.warmup_bars();
            if let Some((_, current)) = requirements
                .iter_mut()
                .find(|(interval, _)| *interval == source)
            {
                *current = (*current).max(warmup);
            } else {
                requirements.push((source, warmup));
            }
        }
        requirements.sort_by_key(|(interval, _)| interval.duration().num_seconds());
        requirements
    }

    fn source_requirements_for_market(
        &self,
        evaluated_market: &crate::MarketId,
        decision_interval: crate::CandleInterval,
    ) -> Vec<(crate::MarketId, crate::CandleInterval, usize)> {
        let mut requirements = Vec::<(crate::MarketId, crate::CandleInterval, usize)>::new();
        for indicator in &self.indicators {
            let source_market = indicator.source_market.as_ref().unwrap_or(evaluated_market);
            let source_interval = indicator.source_interval.unwrap_or(decision_interval);
            if source_market == evaluated_market && source_interval == decision_interval {
                continue;
            }
            let warmup = indicator.indicator.warmup_bars();
            if let Some((_, _, current)) = requirements.iter_mut().find(|(market, interval, _)| {
                market == source_market && *interval == source_interval
            }) {
                *current = (*current).max(warmup);
            } else {
                requirements.push((source_market.clone(), source_interval, warmup));
            }
        }
        requirements.sort_by(|(m1, i1, _), (m2, i2, _)| {
            m1.code().cmp(&m2.code()).then_with(|| {
                i1.duration()
                    .num_seconds()
                    .cmp(&i2.duration().num_seconds())
            })
        });
        requirements
    }

    fn any_expr(
        &self,
        num_pred: fn(&NumericExpr) -> bool,
        bool_pred: fn(&BoolExpr) -> bool,
    ) -> bool {
        self.states
            .iter()
            .any(|state| state.next.any_expr(num_pred, bool_pred))
            || self.rules.iter().any(|rule| {
                rule.condition.any_expr(num_pred, bool_pred)
                    || rule.target.any_expr(num_pred, bool_pred)
            })
            || self.fallback.any_expr(num_pred, bool_pred)
    }

    fn has_cross(&self) -> bool {
        self.any_expr(|_| false, BoolExpr::is_cross_op)
    }

    /// True when any expression in this rules program references cost-basis, fee,
    /// liquidation `PnL`, or episode accounting watermark operands.
    #[must_use]
    pub fn uses_accounting_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_accounting_operand, |_| false)
    }

    /// True when any expression in this rules program references own-execution
    /// event context operands (`EPISODE_FILL_COUNT`, `LAST_FILL_PRICE`,
    /// `SECONDS_SINCE_LAST_FILL`, or `MOVE_SINCE_LAST_FILL_BPS`).
    #[must_use]
    pub fn uses_execution_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_execution_operand, |_| false)
    }
}

fn validate_condition_roles(program: &RulesProgram) -> Result<(), LabError> {
    if program.condition_roles.len() > MAX_AST_NODES {
        return Err(LabError::ResourceLimit(format!(
            "policy condition role declarations exceed {MAX_AST_NODES} entries"
        )));
    }

    let mut valid_paths = BTreeMap::new();
    for rule in &program.rules {
        collect_condition_paths(
            &rule.condition,
            &format!("rule:{}:when", rule.id),
            &mut valid_paths,
        );
    }

    let mut declared_paths = BTreeSet::new();
    for declaration in &program.condition_roles {
        if declaration.ast_path.len() > 512 {
            return Err(LabError::ResourceLimit(
                "policy condition role AST path exceeds 512 bytes".into(),
            ));
        }
        if declaration.role == PolicyConditionRole::Unspecified {
            return Err(LabError::InvalidConfig(
                "UNSPECIFIED is implicit and cannot be declared as a policy condition role".into(),
            ));
        }
        if !declared_paths.insert(declaration.ast_path.as_str()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate policy condition role path: {}",
                declaration.ast_path
            )));
        }
        let Some(valid_quota) = valid_paths.get(declaration.ast_path.as_str()) else {
            return Err(LabError::InvalidConfig(format!(
                "policy condition role path does not identify a rule condition: {}",
                declaration.ast_path
            )));
        };
        if declaration.role == PolicyConditionRole::EntryQuota && !*valid_quota {
            return Err(LabError::InvalidConfig(
                "ENTRY_QUOTA must identify a state count strictly below a positive integer constant".into(),
            ));
        }
    }
    Ok(())
}

fn collect_condition_paths(expr: &BoolExpr, path: &str, output: &mut BTreeMap<String, bool>) {
    let entry_quota = matches!(expr, BoolExpr::Compare {
        comparison: CompareOp::Lt,
        left: NumericExpr::State { .. },
        right: NumericExpr::Constant { value },
    } if exact_entry_count(*value).is_some_and(|limit| limit > 0));
    output.insert(path.to_owned(), entry_quota);
    match expr {
        BoolExpr::Compare { left, right, .. }
        | BoolExpr::CrossesAbove { left, right }
        | BoolExpr::CrossesBelow { left, right } => {
            collect_numeric_condition_paths(left, &format!("{path}:left"), output);
            collect_numeric_condition_paths(right, &format!("{path}:right"), output);
        }
        BoolExpr::And { conditions } => {
            for (index, condition) in conditions.iter().enumerate() {
                collect_condition_paths(condition, &format!("{path}:and:{index}"), output);
            }
        }
        BoolExpr::Or { conditions } => {
            for (index, condition) in conditions.iter().enumerate() {
                collect_condition_paths(condition, &format!("{path}:or:{index}"), output);
            }
        }
        BoolExpr::Not { condition } => {
            collect_condition_paths(condition, &format!("{path}:not"), output);
        }
        BoolExpr::PositionIs { .. } => {}
    }
}

fn collect_numeric_condition_paths(
    expr: &NumericExpr,
    path: &str,
    output: &mut BTreeMap<String, bool>,
) {
    match expr {
        NumericExpr::Add { left, right }
        | NumericExpr::Sub { left, right }
        | NumericExpr::Mul { left, right }
        | NumericExpr::Div { left, right }
        | NumericExpr::Min { left, right }
        | NumericExpr::Max { left, right } => {
            collect_numeric_condition_paths(left, &format!("{path}:left"), output);
            collect_numeric_condition_paths(right, &format!("{path}:right"), output);
        }
        NumericExpr::Abs { value } => {
            collect_numeric_condition_paths(value, &format!("{path}:value"), output);
        }
        NumericExpr::Clamp { value, min, max } => {
            collect_numeric_condition_paths(value, &format!("{path}:value"), output);
            collect_numeric_condition_paths(min, &format!("{path}:min"), output);
            collect_numeric_condition_paths(max, &format!("{path}:max"), output);
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            collect_condition_paths(condition, &format!("{path}:if"), output);
            collect_numeric_condition_paths(then_value, &format!("{path}:then"), output);
            collect_numeric_condition_paths(else_value, &format!("{path}:else"), output);
        }
        NumericExpr::Constant { .. }
        | NumericExpr::Indicator { .. }
        | NumericExpr::State { .. }
        | NumericExpr::ActualWeight
        | NumericExpr::ActualQty
        | NumericExpr::HeldBars
        | NumericExpr::HeldSeconds
        | NumericExpr::EntryPrice
        | NumericExpr::UnrealizedReturnBps
        | NumericExpr::TrailingDrawdownBps
        | NumericExpr::AvgEntryPrice
        | NumericExpr::AvgCostPrice
        | NumericExpr::CostBasisKrw
        | NumericExpr::AllocatedEntryFeeKrw
        | NumericExpr::TotalCostBasisKrw
        | NumericExpr::CostReturnBps
        | NumericExpr::GrossUnrealizedPnlKrw
        | NumericExpr::NetUnrealizedPnlKrw
        | NumericExpr::NetUnrealizedReturnBps
        | NumericExpr::LiquidationNetPnlKrw
        | NumericExpr::LiquidationNetReturnBps
        | NumericExpr::RoundTripCostKrw
        | NumericExpr::RoundTripCostBps
        | NumericExpr::EpisodePeakClose
        | NumericExpr::EpisodeTroughClose
        | NumericExpr::PeakCostReturnBps
        | NumericExpr::CostTrailingDrawdownBps
        | NumericExpr::PeakLiquidationNetPnlKrw
        | NumericExpr::PeakLiquidationReturnBps
        | NumericExpr::BarRangeBps
        | NumericExpr::BarBodyBps
        | NumericExpr::CloseLocation
        | NumericExpr::EpisodeFillCount
        | NumericExpr::LastFillPrice
        | NumericExpr::SecondsSinceLastFill
        | NumericExpr::MoveSinceLastFillBps
        | NumericExpr::UtcHour
        | NumericExpr::UtcMinute => {}
    }
}

impl PolicyIndicatorKind {
    fn validate_and_window_slots(&self) -> Result<usize, LabError> {
        let check_window = |window: usize| -> Result<usize, LabError> {
            if (1..=MAX_WINDOW).contains(&window) {
                Ok(window)
            } else {
                Err(LabError::InvalidConfig(
                    "indicator window must be in 1..=5000".into(),
                ))
            }
        };
        match self {
            Self::Sma { window, .. }
            | Self::Ema { window, .. }
            | Self::Rsi { window, .. }
            | Self::SampleVol { window, .. }
            | Self::AnnualVol { window, .. }
            | Self::PriorHigh { window, .. }
            | Self::PriorLow { window, .. }
            | Self::Atr { window }
            | Self::Vwap { window }
            | Self::Roc { window, .. }
            | Self::DrawdownFromHigh { window, .. } => check_window(*window),
            Self::ZScore { window, .. } => {
                if (2..=MAX_WINDOW).contains(window) {
                    Ok(*window)
                } else {
                    Err(LabError::InvalidConfig(
                        "z_score indicator window must be in 2..=5000".into(),
                    ))
                }
            }
            Self::BollingerUpper {
                window, multiplier, ..
            }
            | Self::BollingerLower {
                window, multiplier, ..
            }
            | Self::BollingerBandwidth {
                window, multiplier, ..
            }
            | Self::BollingerPercentB {
                window, multiplier, ..
            } => {
                let slots = check_window(*window)?;
                if !multiplier.is_finite() || *multiplier <= 0.0 || *multiplier > 100.0 {
                    return Err(LabError::InvalidConfig(
                        "bollinger multiplier must be in (0, 100]".into(),
                    ));
                }
                Ok(slots)
            }
            Self::MacdLine {
                fast_window,
                slow_window,
                ..
            } => {
                let fast = check_window(*fast_window)?;
                let slow = check_window(*slow_window)?;
                if fast >= slow {
                    return Err(LabError::InvalidConfig(
                        "macd fast_window must be strictly less than slow_window".into(),
                    ));
                }
                fast.checked_add(slow).ok_or_else(|| {
                    LabError::ResourceLimit("aggregate policy window slots overflow".into())
                })
            }
            Self::MacdSignal {
                fast_window,
                slow_window,
                signal_window,
                ..
            }
            | Self::MacdHistogram {
                fast_window,
                slow_window,
                signal_window,
                ..
            } => {
                let fast = check_window(*fast_window)?;
                let slow = check_window(*slow_window)?;
                let signal = check_window(*signal_window)?;
                if fast >= slow {
                    return Err(LabError::InvalidConfig(
                        "macd fast_window must be strictly less than slow_window".into(),
                    ));
                }
                fast.checked_add(slow)
                    .and_then(|sum| sum.checked_add(signal))
                    .ok_or_else(|| {
                        LabError::ResourceLimit("aggregate policy window slots overflow".into())
                    })
            }
            Self::Open
            | Self::High
            | Self::Low
            | Self::Close
            | Self::Volume
            | Self::QuoteTurnover => Ok(0),
        }
    }

    #[must_use]
    pub fn warmup_bars(&self) -> usize {
        match self {
            Self::Sma { window, .. }
            | Self::Ema { window, .. }
            | Self::Vwap { window }
            | Self::BollingerUpper { window, .. }
            | Self::BollingerLower { window, .. }
            | Self::BollingerBandwidth { window, .. }
            | Self::BollingerPercentB { window, .. }
            | Self::ZScore { window, .. }
            | Self::DrawdownFromHigh { window, .. } => *window,
            Self::Rsi { window, .. }
            | Self::SampleVol { window, .. }
            | Self::AnnualVol { window, .. }
            | Self::PriorHigh { window, .. }
            | Self::PriorLow { window, .. }
            | Self::Atr { window }
            | Self::Roc { window, .. } => window.saturating_add(1),
            Self::MacdLine { slow_window, .. } => *slow_window,
            Self::MacdSignal {
                slow_window,
                signal_window,
                ..
            }
            | Self::MacdHistogram {
                slow_window,
                signal_window,
                ..
            } => slow_window.saturating_add(signal_window.saturating_sub(1)),
            Self::Open
            | Self::High
            | Self::Low
            | Self::Close
            | Self::Volume
            | Self::QuoteTurnover => 1,
        }
    }
}

#[derive(Default)]
struct AstLimits {
    nodes: usize,
}

impl AstLimits {
    fn admit(&mut self, depth: usize) -> Result<(), LabError> {
        self.nodes = self
            .nodes
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("policy AST node count overflow".into()))?;
        if self.nodes > MAX_AST_NODES || depth > MAX_AST_DEPTH {
            return Err(LabError::ResourceLimit(format!(
                "policy AST exceeds {MAX_AST_NODES} nodes or depth {MAX_AST_DEPTH}"
            )));
        }
        Ok(())
    }
}

impl NumericExpr {
    fn validate(
        &self,
        indicators: &BTreeSet<String>,
        states: &BTreeSet<String>,
        limits: &mut AstLimits,
        depth: usize,
    ) -> Result<(), LabError> {
        limits.admit(depth)?;
        match self {
            Self::Constant { value } if !value.is_finite() => Err(LabError::InvalidConfig(
                "policy numeric constants must be finite".into(),
            )),
            Self::Indicator { id } if !indicators.contains(id) => Err(LabError::InvalidConfig(
                format!("unknown policy indicator reference: {id}"),
            )),
            Self::State { id } if !states.contains(id) => Err(LabError::InvalidConfig(format!(
                "unknown policy state reference: {id}"
            ))),
            Self::Add { left, right }
            | Self::Sub { left, right }
            | Self::Mul { left, right }
            | Self::Div { left, right }
            | Self::Min { left, right }
            | Self::Max { left, right } => {
                left.validate(indicators, states, limits, depth + 1)?;
                right.validate(indicators, states, limits, depth + 1)
            }
            Self::Abs { value } => value.validate(indicators, states, limits, depth + 1),
            Self::Clamp { value, min, max } => {
                value.validate(indicators, states, limits, depth + 1)?;
                min.validate(indicators, states, limits, depth + 1)?;
                max.validate(indicators, states, limits, depth + 1)
            }
            Self::If {
                condition,
                then_value,
                else_value,
            } => {
                condition.validate(indicators, states, limits, depth + 1)?;
                then_value.validate(indicators, states, limits, depth + 1)?;
                else_value.validate(indicators, states, limits, depth + 1)
            }
            Self::Constant { .. }
            | Self::Indicator { .. }
            | Self::State { .. }
            | Self::ActualWeight
            | Self::ActualQty
            | Self::HeldBars
            | Self::HeldSeconds
            | Self::EntryPrice
            | Self::UnrealizedReturnBps
            | Self::TrailingDrawdownBps
            | Self::AvgEntryPrice
            | Self::AvgCostPrice
            | Self::CostBasisKrw
            | Self::AllocatedEntryFeeKrw
            | Self::TotalCostBasisKrw
            | Self::CostReturnBps
            | Self::GrossUnrealizedPnlKrw
            | Self::NetUnrealizedPnlKrw
            | Self::NetUnrealizedReturnBps
            | Self::LiquidationNetPnlKrw
            | Self::LiquidationNetReturnBps
            | Self::RoundTripCostKrw
            | Self::RoundTripCostBps
            | Self::EpisodePeakClose
            | Self::EpisodeTroughClose
            | Self::PeakCostReturnBps
            | Self::CostTrailingDrawdownBps
            | Self::PeakLiquidationNetPnlKrw
            | Self::PeakLiquidationReturnBps
            | Self::BarRangeBps
            | Self::BarBodyBps
            | Self::CloseLocation
            | Self::EpisodeFillCount
            | Self::LastFillPrice
            | Self::SecondsSinceLastFill
            | Self::MoveSinceLastFillBps
            | Self::UtcHour
            | Self::UtcMinute => Ok(()),
        }
    }

    fn is_accounting_operand(&self) -> bool {
        matches!(
            self,
            Self::AvgEntryPrice
                | Self::AvgCostPrice
                | Self::CostBasisKrw
                | Self::AllocatedEntryFeeKrw
                | Self::TotalCostBasisKrw
                | Self::CostReturnBps
                | Self::GrossUnrealizedPnlKrw
                | Self::NetUnrealizedPnlKrw
                | Self::NetUnrealizedReturnBps
                | Self::LiquidationNetPnlKrw
                | Self::LiquidationNetReturnBps
                | Self::RoundTripCostKrw
                | Self::RoundTripCostBps
                | Self::EpisodePeakClose
                | Self::EpisodeTroughClose
                | Self::PeakCostReturnBps
                | Self::CostTrailingDrawdownBps
                | Self::PeakLiquidationNetPnlKrw
                | Self::PeakLiquidationReturnBps
        )
    }

    fn is_execution_operand(&self) -> bool {
        matches!(
            self,
            Self::EpisodeFillCount
                | Self::LastFillPrice
                | Self::SecondsSinceLastFill
                | Self::MoveSinceLastFillBps
        )
    }

    fn any_expr(&self, num_pred: fn(&Self) -> bool, bool_pred: fn(&BoolExpr) -> bool) -> bool {
        if num_pred(self) {
            return true;
        }
        match self {
            Self::Add { left, right }
            | Self::Sub { left, right }
            | Self::Mul { left, right }
            | Self::Div { left, right }
            | Self::Min { left, right }
            | Self::Max { left, right } => {
                left.any_expr(num_pred, bool_pred) || right.any_expr(num_pred, bool_pred)
            }
            Self::Abs { value } => value.any_expr(num_pred, bool_pred),
            Self::Clamp { value, min, max } => {
                value.any_expr(num_pred, bool_pred)
                    || min.any_expr(num_pred, bool_pred)
                    || max.any_expr(num_pred, bool_pred)
            }
            Self::If {
                condition,
                then_value,
                else_value,
            } => {
                condition.any_expr(num_pred, bool_pred)
                    || then_value.any_expr(num_pred, bool_pred)
                    || else_value.any_expr(num_pred, bool_pred)
            }
            Self::Constant { .. }
            | Self::Indicator { .. }
            | Self::State { .. }
            | Self::ActualWeight
            | Self::ActualQty
            | Self::HeldBars
            | Self::HeldSeconds
            | Self::EntryPrice
            | Self::UnrealizedReturnBps
            | Self::TrailingDrawdownBps
            | Self::AvgEntryPrice
            | Self::AvgCostPrice
            | Self::CostBasisKrw
            | Self::AllocatedEntryFeeKrw
            | Self::TotalCostBasisKrw
            | Self::CostReturnBps
            | Self::GrossUnrealizedPnlKrw
            | Self::NetUnrealizedPnlKrw
            | Self::NetUnrealizedReturnBps
            | Self::LiquidationNetPnlKrw
            | Self::LiquidationNetReturnBps
            | Self::RoundTripCostKrw
            | Self::RoundTripCostBps
            | Self::EpisodePeakClose
            | Self::EpisodeTroughClose
            | Self::PeakCostReturnBps
            | Self::CostTrailingDrawdownBps
            | Self::PeakLiquidationNetPnlKrw
            | Self::PeakLiquidationReturnBps
            | Self::BarRangeBps
            | Self::BarBodyBps
            | Self::CloseLocation
            | Self::EpisodeFillCount
            | Self::LastFillPrice
            | Self::SecondsSinceLastFill
            | Self::MoveSinceLastFillBps
            | Self::UtcHour
            | Self::UtcMinute => false,
        }
    }

    /// True when this expression uses any cost-basis, fee, liquidation `PnL`, or
    /// episode accounting watermark operand.
    #[must_use]
    pub fn uses_accounting_operands(&self) -> bool {
        self.any_expr(Self::is_accounting_operand, |_| false)
    }

    /// True when this expression uses any own-execution event context operand.
    #[must_use]
    pub fn uses_execution_operands(&self) -> bool {
        self.any_expr(Self::is_execution_operand, |_| false)
    }
}

impl BoolExpr {
    fn validate(
        &self,
        indicators: &BTreeSet<String>,
        states: &BTreeSet<String>,
        limits: &mut AstLimits,
        depth: usize,
    ) -> Result<(), LabError> {
        limits.admit(depth)?;
        match self {
            Self::Compare { left, right, .. }
            | Self::CrossesAbove { left, right }
            | Self::CrossesBelow { left, right } => {
                left.validate(indicators, states, limits, depth + 1)?;
                right.validate(indicators, states, limits, depth + 1)
            }
            Self::And { conditions } | Self::Or { conditions } => {
                for condition in conditions {
                    condition.validate(indicators, states, limits, depth + 1)?;
                }
                Ok(())
            }
            Self::Not { condition } => condition.validate(indicators, states, limits, depth + 1),
            Self::PositionIs { .. } => Ok(()),
        }
    }

    fn is_cross_op(&self) -> bool {
        matches!(self, Self::CrossesAbove { .. } | Self::CrossesBelow { .. })
    }

    fn any_expr(&self, num_pred: fn(&NumericExpr) -> bool, bool_pred: fn(&Self) -> bool) -> bool {
        if bool_pred(self) {
            return true;
        }
        match self {
            Self::Compare { left, right, .. }
            | Self::CrossesAbove { left, right }
            | Self::CrossesBelow { left, right } => {
                left.any_expr(num_pred, bool_pred) || right.any_expr(num_pred, bool_pred)
            }
            Self::And { conditions } | Self::Or { conditions } => conditions
                .iter()
                .any(|condition| condition.any_expr(num_pred, bool_pred)),
            Self::Not { condition } => condition.any_expr(num_pred, bool_pred),
            Self::PositionIs { .. } => false,
        }
    }

    /// True when this boolean condition uses any cost-basis or episode accounting operand.
    #[must_use]
    pub fn uses_accounting_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_accounting_operand, |_| false)
    }

    /// True when this boolean condition uses any own-execution event context operand.
    #[must_use]
    pub fn uses_execution_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_execution_operand, |_| false)
    }
}

impl PolicyTarget {
    fn validate(
        &self,
        indicators: &BTreeSet<String>,
        states: &BTreeSet<String>,
        limits: &mut AstLimits,
        depth: usize,
    ) -> Result<(), LabError> {
        match self {
            Self::Hold => Ok(()),
            Self::Weight { value } => value.validate(indicators, states, limits, depth),
        }
    }

    fn any_expr(
        &self,
        num_pred: fn(&NumericExpr) -> bool,
        bool_pred: fn(&BoolExpr) -> bool,
    ) -> bool {
        match self {
            Self::Hold => false,
            Self::Weight { value } => value.any_expr(num_pred, bool_pred),
        }
    }

    /// True when this target expression uses any cost-basis or episode accounting operand.
    #[must_use]
    pub fn uses_accounting_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_accounting_operand, |_| false)
    }

    /// True when this target expression uses any own-execution event context operand.
    #[must_use]
    pub fn uses_execution_operands(&self) -> bool {
        self.any_expr(NumericExpr::is_execution_operand, |_| false)
    }
}

fn unique_ids<'a>(ids: impl Iterator<Item = &'a str>) -> Result<BTreeSet<String>, LabError> {
    let mut unique = BTreeSet::new();
    for id in ids {
        if !valid_local_id(id) || !unique.insert(id.to_owned()) {
            return Err(LabError::InvalidConfig(
                "policy IDs must be unique 1..=64 character ASCII alphanumeric, hyphen or underscore names"
                    .into(),
            ));
        }
    }
    Ok(unique)
}

fn valid_local_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}
