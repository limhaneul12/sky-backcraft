//! Per-indicator runtime state fed from the decision or an external stream.

use super::{RulesEvaluator, nonnegative_decimal_f64};
use crate::strategy::indicators::{
    Atr, Bollinger, BollingerOutput, DrawdownFromHigh, Ema, Macd, MacdOutput, Roc, RollingExtreme,
    RollingVol, Rsi, Sma, Vwap, ZScore, finite,
};
use crate::strategy::{annualize, decimal_f64};
use backcraft_contracts::policy::{PolicyIndicator, PolicyIndicatorKind, PolicySeries};
use backcraft_contracts::{CandleInterval, CandleObservation, LabError, MarketId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct IndicatorRuntime {
    pub(super) id: String,
    kind: IndicatorState,
    /// Optional input series override for single-series indicators. Absent
    /// preserves legacy checkpoint bytes and resolves to the indicator default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    series: Option<PolicySeries>,
    /// Optional cross-market source feed. Absent means the evaluator's own market.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_market: Option<MarketId>,
    /// Effective source stream: the declared interval or the decision one.
    pub(super) source_interval: CandleInterval,
    /// The declared indicator kind's own warmup (window) in source bars.
    pub(super) kind_warmup: usize,
}

impl IndicatorRuntime {
    pub(super) fn effective_market<'a>(&'a self, decision_market: &'a MarketId) -> &'a MarketId {
        self.source_market.as_ref().unwrap_or(decision_market)
    }

    pub(super) fn is_decision_stream(
        &self,
        decision_market: &MarketId,
        decision_interval: CandleInterval,
    ) -> bool {
        self.source_interval == decision_interval
            && self.effective_market(decision_market) == decision_market
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CandlePrices {
    open: f64,
    high: f64,
    low: f64,
    pub(super) close: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum IndicatorState {
    Open,
    High,
    Low,
    Close,
    Volume,
    QuoteTurnover,
    Sma(Sma),
    Ema(Ema),
    Rsi(Rsi),
    SampleVol(RollingVol),
    AnnualVol(RollingVol),
    PriorHigh(RollingExtreme),
    PriorLow(RollingExtreme),
    Atr(Atr),
    Vwap(Vwap),
    Bollinger(Bollinger),
    Macd(Macd),
    ZScore(ZScore),
    Roc(Roc),
    DrawdownFromHigh(DrawdownFromHigh),
}

impl RulesEvaluator {
    pub(super) fn update_decision_indicators(
        &mut self,
        observation: &CandleObservation,
        prices: &CandlePrices,
    ) -> Result<BTreeMap<String, f64>, LabError> {
        let mut values = BTreeMap::new();
        if !self.indicators.is_empty() {
            self.ensure_source_provenance();
            let source_provenance = self.source_provenance.as_mut().ok_or_else(|| {
                LabError::Internal(
                    "policy source provenance map is absent after initialization".into(),
                )
            })?;
            for indicator in &mut self.indicators {
                if !indicator.is_decision_stream(&self.market, self.interval) {
                    // External-source indicators (cross-interval or cross-market) hold
                    // their latest fed value; they are updated only through observe_source.
                    if let Some(value) = self.cross_latest.get(&indicator.id) {
                        values.insert(indicator.id.clone(), *value);
                    }
                    continue;
                }
                let value = indicator.update(observation, prices, self.interval)?;
                if let Some(value) = value {
                    values.insert(indicator.id.clone(), value);
                }
                let provenance = source_provenance.get_mut(&indicator.id).ok_or_else(|| {
                    LabError::Internal(format!(
                        "policy source provenance state is absent: {}",
                        indicator.id
                    ))
                })?;
                provenance.record(observation)?;
            }
        }
        Ok(values)
    }
}

fn close_override(series: PolicySeries) -> Option<PolicySeries> {
    (!series.is_close()).then_some(series)
}

fn bollinger_state(
    window: usize,
    multiplier: f64,
    output: BollingerOutput,
    series: PolicySeries,
) -> (IndicatorState, Option<PolicySeries>) {
    (
        IndicatorState::Bollinger(Bollinger::new(window, multiplier, output)),
        close_override(series),
    )
}

fn macd_state(
    fast: usize,
    slow: usize,
    signal: Option<usize>,
    output: MacdOutput,
    series: PolicySeries,
) -> (IndicatorState, Option<PolicySeries>) {
    (
        IndicatorState::Macd(Macd::new(fast, slow, signal, output)),
        close_override(series),
    )
}

fn build_window_indicator(
    indicator: &PolicyIndicatorKind,
) -> Option<(IndicatorState, Option<PolicySeries>)> {
    use PolicyIndicatorKind as K;
    let pair = match indicator {
        K::BollingerUpper {
            window,
            multiplier,
            series,
        } => bollinger_state(*window, *multiplier, BollingerOutput::Upper, *series),
        K::BollingerLower {
            window,
            multiplier,
            series,
        } => bollinger_state(*window, *multiplier, BollingerOutput::Lower, *series),
        K::BollingerBandwidth {
            window,
            multiplier,
            series,
        } => bollinger_state(*window, *multiplier, BollingerOutput::Bandwidth, *series),
        K::BollingerPercentB {
            window,
            multiplier,
            series,
        } => bollinger_state(*window, *multiplier, BollingerOutput::PercentB, *series),
        K::MacdLine {
            fast_window,
            slow_window,
            series,
        } => macd_state(*fast_window, *slow_window, None, MacdOutput::Line, *series),
        K::MacdSignal {
            fast_window,
            slow_window,
            signal_window,
            series,
        } => macd_state(
            *fast_window,
            *slow_window,
            Some(*signal_window),
            MacdOutput::Signal,
            *series,
        ),
        K::MacdHistogram {
            fast_window,
            slow_window,
            signal_window,
            series,
        } => macd_state(
            *fast_window,
            *slow_window,
            Some(*signal_window),
            MacdOutput::Histogram,
            *series,
        ),
        _ => return None,
    };
    Some(pair)
}

impl IndicatorRuntime {
    pub(super) fn new(spec: &PolicyIndicator, decision_interval: CandleInterval) -> Self {
        use PolicyIndicatorKind as K;
        let (kind, series) =
            build_window_indicator(&spec.indicator).unwrap_or_else(|| match &spec.indicator {
                K::Open => (IndicatorState::Open, None),
                K::High => (IndicatorState::High, None),
                K::Low => (IndicatorState::Low, None),
                K::Close => (IndicatorState::Close, None),
                K::Volume => (IndicatorState::Volume, None),
                K::QuoteTurnover => (IndicatorState::QuoteTurnover, None),
                K::Sma { window, series } => (
                    IndicatorState::Sma(Sma::new(*window)),
                    close_override(*series),
                ),
                K::Ema { window, series } => (
                    IndicatorState::Ema(Ema::new(*window)),
                    close_override(*series),
                ),
                K::Rsi { window, series } => (
                    IndicatorState::Rsi(Rsi::new(*window)),
                    close_override(*series),
                ),
                K::SampleVol { window, series } => (
                    IndicatorState::SampleVol(RollingVol::new(*window)),
                    close_override(*series),
                ),
                K::AnnualVol { window, series } => (
                    IndicatorState::AnnualVol(RollingVol::new(*window)),
                    close_override(*series),
                ),
                K::PriorHigh { window, series } => (
                    IndicatorState::PriorHigh(RollingExtreme::new(*window)),
                    (!series.is_high()).then_some(*series),
                ),
                K::PriorLow { window, series } => (
                    IndicatorState::PriorLow(RollingExtreme::new(*window)),
                    (!series.is_low()).then_some(*series),
                ),
                K::Atr { window } => (IndicatorState::Atr(Atr::new(*window)), None),
                K::Vwap { window } => (IndicatorState::Vwap(Vwap::new(*window)), None),
                K::ZScore { window, series } => (
                    IndicatorState::ZScore(ZScore::new(*window)),
                    close_override(*series),
                ),
                K::Roc { window, series } => (
                    IndicatorState::Roc(Roc::new(*window)),
                    close_override(*series),
                ),
                K::DrawdownFromHigh { window, series } => (
                    IndicatorState::DrawdownFromHigh(DrawdownFromHigh::new(*window)),
                    close_override(*series),
                ),
                K::BollingerUpper { .. }
                | K::BollingerLower { .. }
                | K::BollingerBandwidth { .. }
                | K::BollingerPercentB { .. }
                | K::MacdLine { .. }
                | K::MacdSignal { .. }
                | K::MacdHistogram { .. } => unreachable!("handled by build_window_indicator"),
            });
        Self {
            id: spec.id.clone(),
            kind,
            series,
            source_market: spec.source_market.clone(),
            source_interval: spec.source_interval.unwrap_or(decision_interval),
            kind_warmup: spec.indicator.warmup_bars(),
        }
    }

    pub(super) fn update(
        &mut self,
        observation: &CandleObservation,
        prices: &CandlePrices,
        interval: CandleInterval,
    ) -> Result<Option<f64>, LabError> {
        let candle = &observation.candle;
        let selected = |default_series: PolicySeries| -> Result<f64, LabError> {
            extract_series(self.series.unwrap_or(default_series), observation, prices)
        };
        match &mut self.kind {
            IndicatorState::Open => Ok(Some(prices.open)),
            IndicatorState::High => Ok(Some(prices.high)),
            IndicatorState::Low => Ok(Some(prices.low)),
            IndicatorState::Close => Ok(Some(prices.close)),
            IndicatorState::Volume => Ok(Some(nonnegative_decimal_f64(
                candle.volume.get(),
                "policy volume",
            )?)),
            IndicatorState::QuoteTurnover => Ok(Some(nonnegative_decimal_f64(
                candle.quote_turnover.get(),
                "policy quote turnover",
            )?)),
            IndicatorState::Sma(state) => state.update(selected(PolicySeries::Close)?),
            IndicatorState::Ema(state) => state.update(selected(PolicySeries::Close)?),
            IndicatorState::Rsi(state) => state.update(selected(PolicySeries::Close)?),
            IndicatorState::SampleVol(state) => state.update(selected(PolicySeries::Close)?),
            IndicatorState::AnnualVol(state) => state
                .update(selected(PolicySeries::Close)?)?
                .map(|sigma| annualize(sigma, interval))
                .transpose(),
            IndicatorState::PriorHigh(state) => {
                if let Some(series) = self.series {
                    let value = extract_series(series, observation, prices)?;
                    Ok(state.prior_then_update(value, value)?.0)
                } else {
                    Ok(state.prior_then_update(prices.high, prices.low)?.0)
                }
            }
            IndicatorState::PriorLow(state) => {
                if let Some(series) = self.series {
                    let value = extract_series(series, observation, prices)?;
                    Ok(state.prior_then_update(value, value)?.1)
                } else {
                    Ok(state.prior_then_update(prices.high, prices.low)?.1)
                }
            }
            IndicatorState::Atr(state) => state.update(prices.high, prices.low, prices.close),
            IndicatorState::Vwap(state) => {
                let turnover =
                    nonnegative_decimal_f64(candle.quote_turnover.get(), "policy quote turnover")?;
                let volume = nonnegative_decimal_f64(candle.volume.get(), "policy volume")?;
                state.update(turnover, volume)
            }
            IndicatorState::Bollinger(state) => state.update(selected(PolicySeries::Close)?),
            IndicatorState::Macd(state) => state.update(selected(PolicySeries::Close)?),
            IndicatorState::ZScore(state) => state.update(selected(PolicySeries::Close)?),
            IndicatorState::Roc(state) => state.update(selected(PolicySeries::Close)?),
            IndicatorState::DrawdownFromHigh(state) => state.update(selected(PolicySeries::Close)?),
        }
    }
}

fn extract_series(
    series: PolicySeries,
    observation: &CandleObservation,
    prices: &CandlePrices,
) -> Result<f64, LabError> {
    let candle = &observation.candle;
    match series {
        PolicySeries::Open => Ok(prices.open),
        PolicySeries::High => Ok(prices.high),
        PolicySeries::Low => Ok(prices.low),
        PolicySeries::Close => Ok(prices.close),
        PolicySeries::Volume => nonnegative_decimal_f64(candle.volume.get(), "policy volume"),
        PolicySeries::QuoteTurnover => {
            nonnegative_decimal_f64(candle.quote_turnover.get(), "policy quote turnover")
        }
    }
}

impl CandlePrices {
    pub(super) fn from_observation(observation: &CandleObservation) -> Result<Self, LabError> {
        let candle = &observation.candle;
        Ok(Self {
            open: decimal_f64(candle.open.get(), "policy open")?,
            high: decimal_f64(candle.high.get(), "policy high")?,
            low: decimal_f64(candle.low.get(), "policy low")?,
            close: decimal_f64(candle.close.get(), "policy close")?,
        })
    }

    pub(super) fn microstructure_metrics(&self) -> Result<(f64, f64, f64), LabError> {
        if self.open <= 0.0 || self.close <= 0.0 {
            return Err(LabError::DataCorrupt(
                "policy observation open and close must be positive".into(),
            ));
        }
        let bar_range_bps = (((self.high - self.low) / self.close) * 10_000.0).max(0.0);
        let bar_body_bps = ((self.close - self.open) / self.open) * 10_000.0;
        let close_location = if self.high > self.low {
            ((self.close - self.low) / (self.high - self.low)).clamp(0.0, 1.0)
        } else {
            0.5
        };
        finite(bar_range_bps, "policy bar range bps")?;
        finite(bar_body_bps, "policy bar body bps")?;
        finite(close_location, "policy close location")?;
        Ok((bar_range_bps, bar_body_bps, close_location))
    }
}
