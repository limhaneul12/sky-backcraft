//! Typed, fact-only review projections and F08 metric definitions.

#![allow(
    clippy::cast_precision_loss,
    reason = "report statistics intentionally convert bounded counts and elapsed times to f64"
)]

use backcraft_contracts::{
    ContentHash, EpisodeExitDetails, EpisodeRecord, EpisodeStatus, FillId, LabError, ModelId,
    ModelLedger, ModelStatus, PriceCostAttributionUnit, QuoteAmount, ReasonCode, RunBundle, RunId,
    SignalId, SignalOutcome, SignedAmount, StrategyKind, UtcTimestamp,
};
use chrono::Datelike;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const MAX_SELECTED_SIGNALS: usize = 100;
const SECONDS_PER_YEAR: f64 = 365.2425 * 86_400.0;
const REVIEW_SCHEMA_VERSION: &str = "spot-lab-review-v2";
const PRICE_COST_SCHEMA_VERSION: &str = "quantity-weighted-quote-v2";

fn legacy_price_cost_schema() -> String {
    "legacy-unweighted-per-unit-sum-v1".into()
}

pub use backcraft_contracts::{MetricValue, NullReason};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MetricDefinition {
    pub metric: String,
    pub definition: String,
    pub unit: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuantileMetrics {
    pub p05: MetricValue,
    pub p25: MetricValue,
    pub p50: MetricValue,
    pub p75: MetricValue,
    pub p95: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DrawdownPeriod {
    pub peak_at: UtcTimestamp,
    pub trough_at: UtcTimestamp,
    pub recovered_at: Option<UtcTimestamp>,
    pub censored: bool,
    pub drawdown_fraction: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CalendarReturn {
    pub period: String,
    pub opening_equity: QuoteAmount,
    pub closing_equity: QuoteAmount,
    pub return_fraction: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DailySlice {
    pub utc_date: String,
    pub opening_cash: QuoteAmount,
    pub closing_cash: QuoteAmount,
    pub opening_qty: backcraft_contracts::AssetQuantity,
    pub closing_qty: backcraft_contracts::AssetQuantity,
    pub opening_equity: QuoteAmount,
    pub closing_equity: QuoteAmount,
    pub equity_delta: SignedAmount,
    pub cumulative_fees_open: QuoteAmount,
    pub cumulative_fees_close: QuoteAmount,
    pub fees_delta: QuoteAmount,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RegimeEpisodeMetrics {
    pub regime_label: String,
    pub closed_episodes: u64,
    pub net_realized: SignedAmount,
    pub win_rate: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActiveRegimeMetrics {
    pub regime_label: String,
    pub sampled_intervals: u64,
    pub sampled_seconds: u64,
    pub compounded_account_return: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CostMetrics {
    pub cumulative_fees: QuoteAmount,
    pub gross_price_pnl: SignedAmount,
    pub net_pnl: SignedAmount,
    #[serde(default = "legacy_price_cost_schema")]
    pub price_cost_schema_version: String,
    #[serde(default)]
    pub embedded_price_cost_attribution_unit: PriceCostAttributionUnit,
    pub embedded_price_cost_attribution: SignedAmount,
    pub fees_over_positive_gross: MetricValue,
    pub shadow_zero_cost_return: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EpisodeMetrics {
    pub closed_count: u64,
    pub open_count: u64,
    pub winning_count: u64,
    pub losing_count: u64,
    pub break_even_count: u64,
    pub profit_factor: MetricValue,
    pub win_rate: MetricValue,
    pub net_realized_mean: MetricValue,
    pub net_realized_quantiles: QuantileMetrics,
    pub holding_seconds_quantiles: QuantileMetrics,
    pub mae_fraction_quantiles: QuantileMetrics,
    pub mfe_fraction_quantiles: QuantileMetrics,
    pub longest_winning_streak: u64,
    pub longest_losing_streak: u64,
}

fn default_legacy_metric_value() -> MetricValue {
    MetricValue::null(NullReason::DataNotCaptured)
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EquityMetrics {
    pub initial_equity: Option<QuoteAmount>,
    pub final_equity: Option<QuoteAmount>,
    pub total_return: MetricValue,
    pub cagr: MetricValue,
    pub sharpe: MetricValue,
    pub sortino: MetricValue,
    pub max_drawdown: MetricValue,
    #[serde(default = "default_legacy_metric_value")]
    pub calmar: MetricValue,
    #[serde(default = "default_legacy_metric_value")]
    pub ulcer_index: MetricValue,
    pub exposure: MetricValue,
    pub turnover: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConcentrationMetric {
    pub top_k: u32,
    pub positive_profit_fraction: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EpisodeSummary {
    pub episode_id: backcraft_contracts::EpisodeId,
    pub status: EpisodeStatus,
    pub opened_at: UtcTimestamp,
    pub closed_at: Option<UtcTimestamp>,
    pub holding_seconds: u64,
    pub fill_ids: Vec<FillId>,
    pub realized_price_pnl: SignedAmount,
    pub fees: QuoteAmount,
    pub net_realized: SignedAmount,
    pub residual_qty: backcraft_contracts::AssetQuantity,
    pub marked_unrealized: SignedAmount,
    pub mae_amount: SignedAmount,
    pub mfe_amount: SignedAmount,
    /// Historical field; production facts contain the execution result here.
    pub exit_reason: Option<ReasonCode>,
    #[serde(default)]
    pub exit_details: EpisodeExitDetails,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelectedSignal {
    pub signal_id: SignalId,
    pub event_seq: u64,
    pub at: UtcTimestamp,
    pub outcome: SignalOutcome,
    pub reasons: Vec<ReasonCode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SignalSelection {
    pub rule: String,
    pub total_count: u64,
    pub selected_count: u64,
    pub omitted_count: u64,
    pub signals: Vec<SelectedSignal>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelReview {
    pub model_id: ModelId,
    pub market: backcraft_contracts::MarketId,
    pub strategy: StrategyKind,
    pub status: ModelStatus,
    pub status_reason: Option<String>,
    pub equity: EquityMetrics,
    pub episodes: EpisodeMetrics,
    pub episode_summaries: Vec<EpisodeSummary>,
    pub signal_selection: SignalSelection,
    pub drawdown_periods: Vec<DrawdownPeriod>,
    pub monthly_returns: Vec<CalendarReturn>,
    pub quarterly_returns: Vec<CalendarReturn>,
    pub yearly_returns: Vec<CalendarReturn>,
    pub entry_regime_closed_episodes: Vec<RegimeEpisodeMetrics>,
    pub active_regime_returns: Vec<ActiveRegimeMetrics>,
    pub active_regime_null_reason: Option<NullReason>,
    pub costs: CostMetrics,
    pub positive_pnl_concentration: Vec<ConcentrationMetric>,
    pub daily_slices: Vec<DailySlice>,
}

/// F08 review artifact. It contains facts and definitions, never generated narration.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewPayload {
    pub schema_version: String,
    pub run_id: RunId,
    pub input_digest: ContentHash,
    pub semantic_digest: ContentHash,
    pub definitions: Vec<MetricDefinition>,
    pub models: Vec<ModelReview>,
    pub warnings: Vec<String>,
}

/// Build the portable review projection without reading clocks or external state.
///
/// # Errors
/// Returns an accounting error if exact daily or aggregate deltas violate ledger invariants.
pub fn build_review(bundle: &RunBundle) -> Result<ReviewPayload, LabError> {
    let models = backcraft_engine::policy_engine::ordered_parallel_try_map(
        &bundle.models,
        &|| false,
        |model| model_review(bundle, model),
    )?;
    Ok(ReviewPayload {
        schema_version: REVIEW_SCHEMA_VERSION.into(),
        run_id: bundle.manifest.run_id.clone(),
        input_digest: bundle.plan.input_digest.clone(),
        semantic_digest: bundle.semantic_digest.clone(),
        definitions: definitions(),
        models,
        warnings: bundle.plan.warnings.clone(),
    })
}

fn model_review(bundle: &RunBundle, model: &ModelLedger) -> Result<ModelReview, LabError> {
    let closed: Vec<_> = model
        .episodes
        .iter()
        .filter(|episode| episode.status == EpisodeStatus::Closed)
        .collect();
    let open_count = model.episodes.len().saturating_sub(closed.len());
    let episode_values: Vec<_> = closed
        .iter()
        .filter_map(|episode| decimal_f64(episode.net_realized.get()))
        .collect();
    let holding: Vec<_> = closed
        .iter()
        .map(|episode| episode.holding_seconds as f64)
        .collect();
    let mae: Vec<_> = closed
        .iter()
        .filter_map(|episode| decimal_f64(episode.mae_pct_of_start_equity.get()))
        .collect();
    let mfe: Vec<_> = closed
        .iter()
        .filter_map(|episode| decimal_f64(episode.mfe_pct_of_start_equity.get()))
        .collect();
    let wins = episode_values.iter().filter(|value| **value > 0.0).count();
    let losses = episode_values.iter().filter(|value| **value < 0.0).count();
    let break_even = episode_values.len().saturating_sub(wins + losses);
    let gross_profit: f64 = episode_values
        .iter()
        .copied()
        .filter(|value| *value > 0.0)
        .sum();
    let gross_loss: f64 = episode_values
        .iter()
        .copied()
        .filter(|value| *value < 0.0)
        .map(f64::abs)
        .sum();
    let (win_streak, loss_streak) = streaks(&episode_values);
    let episode_metrics = EpisodeMetrics {
        closed_count: usize_u64(closed.len()),
        open_count: usize_u64(open_count),
        winning_count: usize_u64(wins),
        losing_count: usize_u64(losses),
        break_even_count: usize_u64(break_even),
        profit_factor: if closed.is_empty() {
            MetricValue::null(NullReason::NoClosedEpisodes)
        } else if gross_loss == 0.0 {
            MetricValue::null(NullReason::NoLosingEpisodes)
        } else {
            MetricValue::value(gross_profit / gross_loss)
        },
        win_rate: ratio(wins, closed.len(), NullReason::NoClosedEpisodes),
        net_realized_mean: mean(&episode_values, NullReason::NoClosedEpisodes),
        net_realized_quantiles: quantiles(&episode_values, NullReason::NoClosedEpisodes),
        holding_seconds_quantiles: quantiles(&holding, NullReason::NoClosedEpisodes),
        mae_fraction_quantiles: quantiles(&mae, NullReason::NoClosedEpisodes),
        mfe_fraction_quantiles: quantiles(&mfe, NullReason::NoClosedEpisodes),
        longest_winning_streak: win_streak,
        longest_losing_streak: loss_streak,
    };

    let active_regimes = active_regime_metrics(bundle, model);
    Ok(ModelReview {
        model_id: model.model_id.clone(),
        market: model.market.clone(),
        strategy: model.strategy.kind(),
        status: model.status,
        status_reason: model.status_reason.clone(),
        equity: equity_metrics(bundle, model),
        episodes: episode_metrics,
        episode_summaries: episode_summaries(model)?,
        signal_selection: select_signals(model),
        drawdown_periods: drawdown_periods(model),
        monthly_returns: calendar_returns(model, CalendarKind::Month),
        quarterly_returns: calendar_returns(model, CalendarKind::Quarter),
        yearly_returns: calendar_returns(model, CalendarKind::Year),
        entry_regime_closed_episodes: regime_metrics(bundle, model, &closed)?,
        active_regime_null_reason: active_regimes
            .is_empty()
            .then_some(NullReason::DataNotCaptured),
        active_regime_returns: active_regimes,
        costs: cost_metrics(model)?,
        positive_pnl_concentration: concentration(&episode_values),
        daily_slices: daily_slices(model)?,
    })
}

fn episode_summaries(model: &ModelLedger) -> Result<Vec<EpisodeSummary>, LabError> {
    let fills: BTreeMap<_, _> = model
        .fills
        .iter()
        .map(|fill| (&fill.fill_id, fill))
        .collect();
    let orders: BTreeMap<_, _> = model
        .orders
        .iter()
        .map(|order| (&order.order_id, order))
        .collect();
    let signals: BTreeMap<_, _> = model
        .signals
        .iter()
        .map(|signal| (&signal.signal_id, signal))
        .collect();
    model
        .episodes
        .iter()
        .map(|episode| episode_summary(episode, &fills, &orders, &signals))
        .collect()
}

fn definitions() -> Vec<MetricDefinition> {
    [
        ("total_return", "final marked equity / initial equity - 1", "fraction"),
        ("cagr", "equity ratio annualized over elapsed UTC calendar seconds; null below configured minimum days", "fraction_per_year"),
        ("sharpe", "mean mark-to-mark return minus periodized configured risk-free rate, divided by sample standard deviation and annualized", "ratio"),
        ("sortino", "mean mark-to-mark excess return divided by root-mean-square negative return and annualized", "ratio"),
        ("max_drawdown", "largest peak-to-later-trough loss on the sampled account-equity path", "fraction"),
        ("calmar", "annualized CAGR divided by maximum drawdown; null when CAGR is unavailable or maximum drawdown is zero", "ratio"),
        ("ulcer_index", "root-mean-square fractional drawdown from running peak across sampled account-equity marks", "fraction"),
        ("profit_factor", "sum positive CLOSED episode net realized / absolute sum negative CLOSED episode net realized", "ratio"),
        ("win_rate", "positive-net CLOSED episodes / all CLOSED episodes; break-even remains in denominator", "fraction"),
        ("exposure", "time-weighted sampled position value / equity", "fraction"),
        ("turnover", "sum both-side fill notional / time-weighted average sampled equity", "ratio"),
        ("embedded_price_cost_attribution", "sum of each immutable signed KRW-per-base-unit fill price delta multiplied by that fill's base quantity; diagnostic already embedded in fill price and never debited again", "KRW"),
        ("mae_fraction", "episode sampled minimum net-PnL path / equity immediately before episode", "fraction"),
        ("mfe_fraction", "episode sampled maximum net-PnL path / equity immediately before episode", "fraction"),
        ("positive_pnl_concentration", "top-k positive CLOSED episode net profits / total positive CLOSED episode net profits", "fraction"),
        ("entry_regime_closed_episode", "CLOSED episode facts grouped by the regime label linked through its entry fill's parent signal evidence effect; descriptive, not causal attribution", "group"),
        ("active_regime_return", "compounded account mark-to-mark return for intervals assigned to regime labels through the latest prior recorded signal evidence effect", "fraction"),
    ].into_iter().map(|(metric, definition, unit)| MetricDefinition {
        metric: metric.into(), definition: definition.into(), unit: unit.into(),
    }).collect()
}

fn equity_metrics(bundle: &RunBundle, model: &ModelLedger) -> EquityMetrics {
    let Some(first) = model.account_marks.first() else {
        return EquityMetrics {
            initial_equity: None,
            final_equity: None,
            total_return: MetricValue::null(NullReason::NoAccountMarks),
            cagr: MetricValue::null(NullReason::NoAccountMarks),
            sharpe: MetricValue::null(NullReason::NoAccountMarks),
            sortino: MetricValue::null(NullReason::NoAccountMarks),
            max_drawdown: MetricValue::null(NullReason::NoAccountMarks),
            calmar: MetricValue::null(NullReason::NoAccountMarks),
            ulcer_index: MetricValue::null(NullReason::NoAccountMarks),
            exposure: MetricValue::null(NullReason::NoAccountMarks),
            turnover: MetricValue::null(NullReason::NoAccountMarks),
        };
    };
    let last = model.account_marks.last().unwrap_or(first);
    let initial = decimal_f64(first.equity.get());
    let final_value = decimal_f64(last.equity.get());
    let total_return = match (initial, final_value) {
        (Some(start), Some(end)) if start > 0.0 => MetricValue::value(end / start - 1.0),
        _ => MetricValue::null(NullReason::ZeroDenominator),
    };
    let elapsed = (last.context.accounting_event_time.0 - first.context.accounting_event_time.0)
        .num_milliseconds() as f64
        / 1000.0;
    let min_elapsed = f64::from(bundle.plan.spec.report_clock.min_annualization_days) * 86_400.0;
    let cagr = match (initial, final_value) {
        (Some(start), Some(end)) if elapsed >= min_elapsed && start > 0.0 && end >= 0.0 => {
            MetricValue::value((end / start).powf(SECONDS_PER_YEAR / elapsed) - 1.0)
        }
        _ if elapsed < min_elapsed => MetricValue::null(NullReason::InsufficientCalendarDuration),
        _ => MetricValue::null(NullReason::ZeroDenominator),
    };
    let returns = mark_returns(model);
    let periods_per_year = annual_periods(model);
    let rf_period =
        bundle.plan.spec.report_clock.risk_free_annual / periods_per_year.unwrap_or(1.0);
    let sharpe = risk_ratio(&returns, rf_period, periods_per_year, false);
    let sortino = risk_ratio(&returns, rf_period, periods_per_year, true);
    let max_drawdown = maximum_drawdown(model);
    let calmar = match (cagr.value, max_drawdown.value) {
        (Some(cagr_val), Some(mdd_val)) if mdd_val > 0.0 => MetricValue::value(cagr_val / mdd_val),
        (Some(_), Some(_)) => MetricValue::null(NullReason::ZeroDenominator),
        (None, _) => MetricValue::null(
            cagr.null_reason
                .unwrap_or(NullReason::InsufficientCalendarDuration),
        ),
        (_, None) => MetricValue::null(
            max_drawdown
                .null_reason
                .unwrap_or(NullReason::NoAccountMarks),
        ),
    };
    EquityMetrics {
        initial_equity: Some(first.equity),
        final_equity: Some(last.equity),
        total_return,
        cagr,
        sharpe,
        sortino,
        max_drawdown,
        calmar,
        ulcer_index: ulcer_index(model),
        exposure: exposure(model),
        turnover: turnover(model),
    }
}

fn risk_ratio(
    returns: &[f64],
    rf_period: f64,
    periods_per_year: Option<f64>,
    downside: bool,
) -> MetricValue {
    if returns.len() < 2 {
        return MetricValue::null(NullReason::InsufficientSamples);
    }
    let Some(annual) = periods_per_year else {
        return MetricValue::null(NullReason::InsufficientSamples);
    };
    let excess: Vec<_> = returns.iter().map(|value| value - rf_period).collect();
    let Some(avg) = average(&excess) else {
        return MetricValue::null(NullReason::InsufficientSamples);
    };
    let denominator = if downside {
        let sum: f64 = excess
            .iter()
            .filter(|value| **value < 0.0)
            .map(|value| value * value)
            .sum();
        (sum / excess.len() as f64).sqrt()
    } else {
        sample_std_dev(&excess, avg)
    };
    if denominator == 0.0 {
        MetricValue::null(NullReason::ZeroDenominator)
    } else {
        MetricValue::value(avg / denominator * annual.sqrt())
    }
}

fn mark_returns(model: &ModelLedger) -> Vec<f64> {
    model
        .account_marks
        .windows(2)
        .filter_map(|pair| {
            let before = decimal_f64(pair[0].equity.get())?;
            let after = decimal_f64(pair[1].equity.get())?;
            (before > 0.0).then_some(after / before - 1.0)
        })
        .collect()
}

fn annual_periods(model: &ModelLedger) -> Option<f64> {
    let durations: Vec<_> = model
        .account_marks
        .windows(2)
        .map(|pair| {
            (pair[1].context.accounting_event_time.0 - pair[0].context.accounting_event_time.0)
                .num_milliseconds() as f64
                / 1000.0
        })
        .filter(|duration| *duration > 0.0)
        .collect();
    average(&durations).map(|average_seconds| SECONDS_PER_YEAR / average_seconds)
}

fn maximum_drawdown(model: &ModelLedger) -> MetricValue {
    let mut peak = None::<f64>;
    let mut maximum = 0.0_f64;
    for mark in &model.account_marks {
        let Some(equity) = decimal_f64(mark.equity.get()) else {
            return MetricValue::null(NullReason::NonFiniteResult);
        };
        peak = Some(peak.map_or(equity, |value| value.max(equity)));
        if let Some(high) = peak.filter(|value| *value > 0.0) {
            maximum = maximum.max((high - equity) / high);
        }
    }
    if peak.is_none() {
        MetricValue::null(NullReason::NoAccountMarks)
    } else {
        MetricValue::value(maximum)
    }
}

fn ulcer_index(model: &ModelLedger) -> MetricValue {
    if model.account_marks.is_empty() {
        return MetricValue::null(NullReason::NoAccountMarks);
    }
    let mut peak = None::<f64>;
    let mut sq_drawdown_sum = 0.0_f64;
    let mut count = 0_usize;
    for mark in &model.account_marks {
        let Some(equity) = decimal_f64(mark.equity.get()) else {
            return MetricValue::null(NullReason::NonFiniteResult);
        };
        peak = Some(peak.map_or(equity, |value| value.max(equity)));
        if let Some(high) = peak.filter(|value| *value > 0.0) {
            let drawdown = ((high - equity) / high).max(0.0);
            sq_drawdown_sum += drawdown * drawdown;
            count += 1;
        } else {
            return MetricValue::null(NullReason::ZeroDenominator);
        }
    }
    if count == 0 {
        MetricValue::null(NullReason::NoAccountMarks)
    } else {
        MetricValue::value((sq_drawdown_sum / count as f64).sqrt())
    }
}

fn exposure(model: &ModelLedger) -> MetricValue {
    weighted_mark_average(model, |mark| {
        let equity = decimal_f64(mark.equity.get())?;
        let position = decimal_f64(mark.position_value.get())?;
        (equity > 0.0).then_some(position / equity)
    })
}

fn turnover(model: &ModelLedger) -> MetricValue {
    let Some(notional) = checked_decimal_sum(model.fills.iter().map(|fill| fill.notional.get()))
    else {
        return MetricValue::null(NullReason::NonFiniteResult);
    };
    let average_equity = weighted_mark_average(model, |mark| decimal_f64(mark.equity.get()));
    match (decimal_f64(notional), average_equity.value) {
        (Some(numerator), Some(denominator)) if denominator > 0.0 => {
            MetricValue::value(numerator / denominator)
        }
        _ => MetricValue::null(NullReason::ZeroDenominator),
    }
}

fn weighted_mark_average(
    model: &ModelLedger,
    value: impl Fn(&backcraft_contracts::AccountMark) -> Option<f64>,
) -> MetricValue {
    if model.account_marks.is_empty() {
        return MetricValue::null(NullReason::NoAccountMarks);
    }
    if model.account_marks.len() == 1 {
        return value(&model.account_marks[0]).map_or_else(
            || MetricValue::null(NullReason::ZeroDenominator),
            MetricValue::value,
        );
    }
    let mut weighted = 0.0;
    let mut total_seconds = 0.0;
    for pair in model.account_marks.windows(2) {
        let seconds = (pair[1].context.accounting_event_time.0
            - pair[0].context.accounting_event_time.0)
            .num_milliseconds() as f64
            / 1000.0;
        if seconds > 0.0 {
            let Some(sample) = value(&pair[0]) else {
                return MetricValue::null(NullReason::ZeroDenominator);
            };
            weighted += sample * seconds;
            total_seconds += seconds;
        }
    }
    if total_seconds == 0.0 {
        MetricValue::null(NullReason::InsufficientSamples)
    } else {
        MetricValue::value(weighted / total_seconds)
    }
}

fn drawdown_periods(model: &ModelLedger) -> Vec<DrawdownPeriod> {
    let mut periods = Vec::new();
    let mut peak_index = None;
    let mut trough_index = None;
    let mut peak_equity = Decimal::ZERO;
    for (index, mark) in model.account_marks.iter().enumerate() {
        let equity = mark.equity.get();
        if equity >= peak_equity {
            if let (Some(peak), Some(trough)) = (peak_index, trough_index) {
                periods.push(drawdown(model, peak, trough, Some(index)));
            }
            peak_equity = equity;
            peak_index = Some(index);
            trough_index = None;
        } else if trough_index
            .is_none_or(|trough| equity < model.account_marks[trough].equity.get())
        {
            trough_index = Some(index);
        }
    }
    if let (Some(peak), Some(trough)) = (peak_index, trough_index) {
        periods.push(drawdown(model, peak, trough, None));
    }
    periods
}

fn drawdown(
    model: &ModelLedger,
    peak: usize,
    trough: usize,
    recovery: Option<usize>,
) -> DrawdownPeriod {
    let peak_mark = &model.account_marks[peak];
    let trough_mark = &model.account_marks[trough];
    let fraction = peak_mark
        .equity
        .get()
        .checked_sub(trough_mark.equity.get())
        .map_or_else(
            || MetricValue::null(NullReason::NonFiniteResult),
            |loss| ratio_decimal(loss, peak_mark.equity.get()),
        );
    DrawdownPeriod {
        peak_at: peak_mark.context.accounting_event_time,
        trough_at: trough_mark.context.accounting_event_time,
        recovered_at: recovery
            .map(|index| model.account_marks[index].context.accounting_event_time),
        censored: recovery.is_none(),
        drawdown_fraction: fraction,
    }
}

#[derive(Clone, Copy)]
enum CalendarKind {
    Month,
    Quarter,
    Year,
}

fn calendar_returns(model: &ModelLedger, kind: CalendarKind) -> Vec<CalendarReturn> {
    let mut groups: BTreeMap<
        (i32, u32),
        (
            &backcraft_contracts::AccountMark,
            &backcraft_contracts::AccountMark,
        ),
    > = BTreeMap::new();
    for mark in &model.account_marks {
        let date = mark.context.accounting_event_time.0;
        let key = match kind {
            CalendarKind::Month => (date.year(), date.month()),
            CalendarKind::Quarter => (date.year(), date.month0() / 3 + 1),
            CalendarKind::Year => (date.year(), 0),
        };
        groups
            .entry(key)
            .and_modify(|(_, last)| *last = mark)
            .or_insert((mark, mark));
    }
    groups
        .into_iter()
        .map(|((year, unit), (first, last))| {
            let period = match kind {
                CalendarKind::Month => format!("{year:04}-{unit:02}"),
                CalendarKind::Quarter => format!("{year:04}-Q{unit}"),
                CalendarKind::Year => format!("{year:04}"),
            };
            CalendarReturn {
                period,
                opening_equity: first.equity,
                closing_equity: last.equity,
                return_fraction: ratio_decimal(
                    last.equity.get() - first.equity.get(),
                    first.equity.get(),
                ),
            }
        })
        .collect()
}

fn daily_slices(model: &ModelLedger) -> Result<Vec<DailySlice>, LabError> {
    let mut groups: BTreeMap<
        (i32, u32, u32),
        (
            &backcraft_contracts::AccountMark,
            &backcraft_contracts::AccountMark,
        ),
    > = BTreeMap::new();
    for mark in &model.account_marks {
        let date = mark.context.accounting_event_time.0;
        let key = (date.year(), date.month(), date.day());
        groups
            .entry(key)
            .and_modify(|(_, last)| *last = mark)
            .or_insert((mark, mark));
    }
    groups
        .into_iter()
        .map(|((year, month, day), (first, last))| {
            let utc_date = format!("{year:04}-{month:02}-{day:02}");
            let fees_delta = last
                .state
                .cumulative_fees
                .get()
                .checked_sub(first.state.cumulative_fees.get())
                .ok_or_else(|| {
                    LabError::AccountingInvariant("cumulative fees decreased within a day".into())
                })?;
            Ok(DailySlice {
                utc_date,
                opening_cash: first.state.cash_total,
                closing_cash: last.state.cash_total,
                opening_qty: first.state.qty,
                closing_qty: last.state.qty,
                opening_equity: first.equity,
                closing_equity: last.equity,
                equity_delta: SignedAmount::new(last.equity.get() - first.equity.get())?,
                cumulative_fees_open: first.state.cumulative_fees,
                cumulative_fees_close: last.state.cumulative_fees,
                fees_delta: QuoteAmount::new(fees_delta)?,
            })
        })
        .collect()
}

fn regime_metrics(
    bundle: &RunBundle,
    model: &ModelLedger,
    closed: &[&EpisodeRecord],
) -> Result<Vec<RegimeEpisodeMetrics>, LabError> {
    let Some(evidence) = &bundle.evidence else {
        return Ok(Vec::new());
    };
    let labels: BTreeMap<_, _> = evidence
        .versions
        .iter()
        .filter_map(|version| {
            version
                .regime_label
                .as_ref()
                .map(|label| (version.revision_id.as_str(), label.as_str()))
        })
        .collect();
    let fills: BTreeMap<_, _> = model
        .fills
        .iter()
        .map(|fill| (&fill.fill_id, fill))
        .collect();
    let orders: BTreeMap<_, _> = model
        .orders
        .iter()
        .map(|order| (&order.order_id, order))
        .collect();
    let signals: BTreeMap<_, _> = model
        .signals
        .iter()
        .map(|signal| (&signal.signal_id, signal))
        .collect();
    let mut grouped: BTreeMap<String, Vec<Decimal>> = BTreeMap::new();
    for episode in closed {
        let label = episode
            .fill_ids
            .first()
            .and_then(|fill_id| fills.get(fill_id))
            .and_then(|fill| orders.get(&fill.order_id))
            .and_then(|order| signals.get(&order.parent_signal_id))
            .and_then(|signal| signal.evidence_effect.as_ref())
            .and_then(|effect| effect.eligible.first())
            .and_then(|eligible| labels.get(eligible.revision_id.as_str()))
            .copied()
            .unwrap_or("UNLABELED");
        grouped
            .entry(label.to_owned())
            .or_default()
            .push(episode.net_realized.get());
    }
    grouped
        .into_iter()
        .map(|(regime_label, values)| {
            let wins = values
                .iter()
                .filter(|value| **value > Decimal::ZERO)
                .count();
            let total = values.len();
            Ok(RegimeEpisodeMetrics {
                regime_label,
                closed_episodes: usize_u64(total),
                net_realized: SignedAmount::new(checked_decimal_sum(values).ok_or_else(|| {
                    LabError::AccountingInvariant("regime PnL sum overflow".into())
                })?)?,
                win_rate: ratio(wins, total, NullReason::NoClosedEpisodes),
            })
        })
        .collect()
}

fn active_regime_metrics(bundle: &RunBundle, model: &ModelLedger) -> Vec<ActiveRegimeMetrics> {
    let Some(evidence) = &bundle.evidence else {
        return Vec::new();
    };
    let labels: BTreeMap<_, _> = evidence
        .versions
        .iter()
        .filter_map(|version| {
            version
                .regime_label
                .as_ref()
                .map(|label| (version.revision_id.as_str(), label.as_str()))
        })
        .collect();
    let mut grouped: BTreeMap<String, (u64, u64, f64)> = BTreeMap::new();
    let mut signals: Vec<_> = model.signals.iter().collect();
    signals.sort_by_key(|signal| signal.context.event_seq);
    let mut signal_index = 0;
    let mut active_signal = None;
    for pair in model.account_marks.windows(2) {
        while signal_index < signals.len()
            && signals[signal_index].context.event_seq <= pair[0].context.event_seq
        {
            active_signal = Some(signals[signal_index]);
            signal_index += 1;
        }
        let Some(signal) = active_signal else {
            continue;
        };
        let Some(effect) = signal.evidence_effect.as_ref() else {
            continue;
        };
        let active_labels: BTreeSet<_> = effect
            .eligible
            .iter()
            .filter_map(|eligible| labels.get(eligible.revision_id.as_str()).copied())
            .collect();
        if active_labels.is_empty() {
            continue;
        }
        let Some(opening) = decimal_f64(pair[0].equity.get()).filter(|value| *value > 0.0) else {
            continue;
        };
        let Some(closing) = decimal_f64(pair[1].equity.get()) else {
            continue;
        };
        let growth = closing / opening;
        if !growth.is_finite() || growth < 0.0 {
            continue;
        }
        let Ok(seconds) = u64::try_from(
            (pair[1].context.accounting_event_time.0 - pair[0].context.accounting_event_time.0)
                .num_seconds(),
        ) else {
            continue;
        };
        for label in active_labels {
            let entry = grouped.entry(label.to_owned()).or_insert((0, 0, 1.0));
            entry.0 = entry.0.saturating_add(1);
            entry.1 = entry.1.saturating_add(seconds);
            entry.2 *= growth;
        }
    }
    grouped
        .into_iter()
        .map(
            |(regime_label, (sampled_intervals, sampled_seconds, growth))| ActiveRegimeMetrics {
                regime_label,
                sampled_intervals,
                sampled_seconds,
                compounded_account_return: MetricValue::value(growth - 1.0),
            },
        )
        .collect()
}

fn cost_metrics(model: &ModelLedger) -> Result<CostMetrics, LabError> {
    let fees = checked_decimal_sum(model.fills.iter().map(|fill| fill.fee.get()))
        .ok_or_else(|| LabError::AccountingInvariant("fee sum overflow".into()))?;
    let gross = model
        .episodes
        .iter()
        .try_fold(Decimal::ZERO, |sum, episode| {
            episode
                .realized_price_pnl
                .get()
                .checked_add(episode.marked_unrealized.get())
                .and_then(|component| sum.checked_add(component))
        })
        .ok_or_else(|| LabError::AccountingInvariant("gross PnL sum overflow".into()))?;
    let net = gross
        .checked_sub(fees)
        .ok_or_else(|| LabError::AccountingInvariant("net PnL overflow".into()))?;
    let attribution = model.fills.iter().try_fold(Decimal::ZERO, |sum, fill| {
        crate::reporting::fill_price_cost_quote(fill)?
            .get()
            .checked_add(sum)
            .ok_or_else(|| LabError::ResourceLimit("price attribution quote sum overflow".into()))
    })?;
    Ok(CostMetrics {
        cumulative_fees: QuoteAmount::new(fees)?,
        gross_price_pnl: SignedAmount::new(gross)?,
        net_pnl: SignedAmount::new(net)?,
        price_cost_schema_version: PRICE_COST_SCHEMA_VERSION.into(),
        embedded_price_cost_attribution_unit: PriceCostAttributionUnit::Krw,
        embedded_price_cost_attribution: SignedAmount::new(attribution)?,
        fees_over_positive_gross: if gross > Decimal::ZERO {
            ratio_decimal(fees, gross)
        } else {
            MetricValue::null(NullReason::ZeroDenominator)
        },
        shadow_zero_cost_return: MetricValue::null(NullReason::NotApplicable),
    })
}

fn concentration(values: &[f64]) -> Vec<ConcentrationMetric> {
    let mut positive: Vec<_> = values
        .iter()
        .copied()
        .filter(|value| *value > 0.0)
        .collect();
    positive.sort_by(|left, right| right.total_cmp(left));
    let total: f64 = positive.iter().sum();
    [1_u32, 3, 5]
        .into_iter()
        .map(|top_k| {
            let numerator: f64 = positive.iter().take(top_k as usize).sum();
            ConcentrationMetric {
                top_k,
                positive_profit_fraction: if total > 0.0 {
                    MetricValue::value(numerator / total)
                } else {
                    MetricValue::null(NullReason::NoPositiveProfit)
                },
            }
        })
        .collect()
}

fn episode_summary(
    episode: &EpisodeRecord,
    fills: &BTreeMap<&FillId, &backcraft_contracts::FillRecord>,
    orders: &BTreeMap<&backcraft_contracts::OrderId, &backcraft_contracts::OrderRecord>,
    signals: &BTreeMap<&SignalId, &backcraft_contracts::SignalRecord>,
) -> Result<EpisodeSummary, LabError> {
    let closing = if episode.status == EpisodeStatus::Closed {
        let fill = episode
            .fill_ids
            .last()
            .and_then(|id| fills.get(id))
            .copied();
        let order = fill.and_then(|fill| orders.get(&fill.order_id)).copied();
        let signal = order
            .and_then(|order| signals.get(&order.parent_signal_id))
            .copied();
        match (fill, order, signal) {
            (Some(fill), Some(order), Some(signal)) => Some((fill, order, signal)),
            _ => None,
        }
    } else {
        None
    };
    let exit_details = crate::reporting::episode_exit_details(episode, closing)?;
    Ok(EpisodeSummary {
        episode_id: episode.episode_id.clone(),
        status: episode.status,
        opened_at: episode.opened_at,
        closed_at: episode.closed_at,
        holding_seconds: episode.holding_seconds,
        fill_ids: episode.fill_ids.clone(),
        realized_price_pnl: episode.realized_price_pnl,
        fees: episode.fees,
        net_realized: episode.net_realized,
        residual_qty: episode.residual_qty,
        marked_unrealized: episode.marked_unrealized,
        mae_amount: episode.mae_amount,
        mfe_amount: episode.mfe_amount,
        exit_reason: episode.exit_reason,
        exit_details,
    })
}

fn select_signals(model: &ModelLedger) -> SignalSelection {
    let mut selected = Vec::new();
    let mut ids = BTreeSet::new();
    for signal in model
        .signals
        .iter()
        .filter(|signal| signal.outcome != SignalOutcome::Executed)
        .chain(
            model
                .signals
                .iter()
                .filter(|signal| signal.outcome == SignalOutcome::Executed),
        )
        .take(MAX_SELECTED_SIGNALS)
    {
        if ids.insert(signal.signal_id.as_str()) {
            selected.push(SelectedSignal {
                signal_id: signal.signal_id.clone(),
                event_seq: signal.context.event_seq,
                at: signal.signal_time,
                outcome: signal.outcome,
                reasons: signal.reasons.clone(),
            });
        }
    }
    selected.sort_by_key(|signal| signal.event_seq);
    SignalSelection {
        rule: "all non-executed outcomes first, then executed outcomes; stable event order; maximum 100".into(),
        total_count: usize_u64(model.signals.len()),
        selected_count: usize_u64(selected.len()),
        omitted_count: usize_u64(model.signals.len().saturating_sub(selected.len())),
        signals: selected,
    }
}

fn streaks(values: &[f64]) -> (u64, u64) {
    let (mut current_wins, mut current_losses, mut max_wins, mut max_losses) =
        (0_u64, 0_u64, 0_u64, 0_u64);
    for value in values {
        if *value > 0.0 {
            current_wins += 1;
            current_losses = 0;
            max_wins = max_wins.max(current_wins);
        } else if *value < 0.0 {
            current_losses += 1;
            current_wins = 0;
            max_losses = max_losses.max(current_losses);
        } else {
            current_wins = 0;
            current_losses = 0;
        }
    }
    (max_wins, max_losses)
}

fn quantiles(values: &[f64], empty: NullReason) -> QuantileMetrics {
    QuantileMetrics {
        p05: quantile(values, 5, empty),
        p25: quantile(values, 25, empty),
        p50: quantile(values, 50, empty),
        p75: quantile(values, 75, empty),
        p95: quantile(values, 95, empty),
    }
}

fn quantile(values: &[f64], percentile: usize, empty: NullReason) -> MetricValue {
    if values.is_empty() {
        return MetricValue::null(empty);
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(f64::total_cmp);
    let numerator = percentile.saturating_mul(ordered.len().saturating_sub(1));
    let lower = numerator / 100;
    let upper = numerator.div_ceil(100);
    let fraction = (numerator % 100) as f64 / 100.0;
    let result = ordered[lower] + (ordered[upper] - ordered[lower]) * fraction;
    MetricValue::value(result)
}

fn mean(values: &[f64], empty: NullReason) -> MetricValue {
    average(values).map_or_else(|| MetricValue::null(empty), MetricValue::value)
}

fn average(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

fn sample_std_dev(values: &[f64], average: f64) -> f64 {
    (values
        .iter()
        .map(|value| (value - average).powi(2))
        .sum::<f64>()
        / (values.len() - 1) as f64)
        .sqrt()
}

fn ratio(numerator: usize, denominator: usize, empty: NullReason) -> MetricValue {
    if denominator == 0 {
        MetricValue::null(empty)
    } else {
        MetricValue::value(numerator as f64 / denominator as f64)
    }
}

fn ratio_decimal(numerator: Decimal, denominator: Decimal) -> MetricValue {
    if denominator == Decimal::ZERO {
        return MetricValue::null(NullReason::ZeroDenominator);
    }
    let Some(ratio) = numerator.checked_div(denominator) else {
        return MetricValue::null(NullReason::NonFiniteResult);
    };
    decimal_f64(ratio).map_or_else(
        || MetricValue::null(NullReason::NonFiniteResult),
        MetricValue::value,
    )
}

fn decimal_f64(value: Decimal) -> Option<f64> {
    value.to_f64().filter(|number| number.is_finite())
}

fn usize_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn checked_decimal_sum(values: impl IntoIterator<Item = Decimal>) -> Option<Decimal> {
    values
        .into_iter()
        .try_fold(Decimal::ZERO, Decimal::checked_add)
}

// ===========================================================================
// Requirement 1.2: Result Interpretation Context by Experiment Type
// ===========================================================================

/// Explicit execution mode classification preventing cross-mode misinterpretation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExperimentExecutionMode {
    BacktestSimulated,
    IndependentPaperAccount,
    SharedCapitalPortfolio,
    LiveExecution,
}

impl ExperimentExecutionMode {
    /// Whether this mode represents a shared pool suitable for portfolio returns.
    #[must_use]
    pub const fn can_aggregate_as_shared_portfolio_return(self) -> bool {
        matches!(self, Self::SharedCapitalPortfolio)
    }

    /// Whether the mode represents simulated fills rather than venue fills.
    #[must_use]
    pub const fn uses_virtual_fills(self) -> bool {
        !matches!(self, Self::LiveExecution)
    }
}

/// Metadata accompanying evaluation results to prevent conflating independent accounts
/// with shared-capital portfolios or virtual fills with real fills (Requirement 1.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResultInterpretationContext {
    pub execution_mode: ExperimentExecutionMode,
    pub policy_ref: Option<backcraft_contracts::PolicyRevisionRef>,
    pub initial_capital_krw: QuoteAmount,
    pub total_trading_costs_krw: SignedAmount,
    pub data_period_start: UtcTimestamp,
    pub data_period_end: UtcTimestamp,
}

impl ResultInterpretationContext {
    /// Construct a validated interpretation context enforcing capital-scope invariants.
    ///
    /// # Errors
    /// Rejects zero initial capital or an empty/reversed evaluation period.
    pub fn new(
        execution_mode: ExperimentExecutionMode,
        policy_ref: Option<backcraft_contracts::PolicyRevisionRef>,
        initial_capital_krw: QuoteAmount,
        total_trading_costs_krw: SignedAmount,
        data_period_start: UtcTimestamp,
        data_period_end: UtcTimestamp,
    ) -> Result<Self, LabError> {
        if initial_capital_krw.get() <= Decimal::ZERO {
            return Err(LabError::InvalidConfig(
                "result interpretation requires positive initial capital".into(),
            ));
        }
        if data_period_start >= data_period_end {
            return Err(LabError::InvalidConfig(
                "result interpretation period must have start before end".into(),
            ));
        }
        Ok(Self {
            execution_mode,
            policy_ref,
            initial_capital_krw,
            total_trading_costs_krw,
            data_period_start,
            data_period_end,
        })
    }

    /// Whether aggregation into a shared-capital return is valid for this mode.
    #[must_use]
    pub const fn can_aggregate_as_shared_portfolio_return(&self) -> bool {
        self.execution_mode
            .can_aggregate_as_shared_portfolio_return()
    }

    /// Whether all fills in the result are simulated.
    #[must_use]
    pub const fn uses_virtual_fills(&self) -> bool {
        self.execution_mode.uses_virtual_fills()
    }
}

// ===========================================================================
// Requirement 3.4: KST Daily Debriefing & Alexandria Storage Deduplication
// ===========================================================================

const KST_OFFSET_SECONDS: i64 = 9 * 3600;
pub const KST_DAILY_DEBRIEF_SCHEMA_VERSION: &str = "spot-lab-kst-daily-debrief-v1";

/// Convert a UTC timestamp to its `Asia/Seoul` (`UTC+9`) `YYYY-MM-DD` date string.
///
/// # Errors
/// Rejects timestamps that cannot be shifted into the KST calendar range.
pub fn utc_to_kst_date_string(timestamp: UtcTimestamp) -> Result<String, LabError> {
    let shifted = timestamp
        .0
        .checked_add_signed(chrono::Duration::seconds(KST_OFFSET_SECONDS))
        .ok_or_else(|| {
            LabError::InvalidConfig("UTC timestamp exceeds KST calendar range".into())
        })?;
    Ok(shifted.format("%Y-%m-%d").to_string())
}

/// Compute the half-open UTC `[start, end)` interval corresponding to a `YYYY-MM-DD` KST date.
///
/// For example, `2026-11-10` KST starts at `2026-11-09T15:00:00Z` and ends at `2026-11-10T15:00:00Z`.
///
/// # Errors
/// Rejects malformed `YYYY-MM-DD` date strings.
pub fn kst_day_utc_bounds(kst_date: &str) -> Result<(UtcTimestamp, UtcTimestamp), LabError> {
    let naive_date = chrono::NaiveDate::parse_from_str(kst_date, "%Y-%m-%d").map_err(|error| {
        LabError::InvalidConfig(format!("kst_date '{kst_date}' must be YYYY-MM-DD: {error}"))
    })?;
    if naive_date.format("%Y-%m-%d").to_string() != kst_date {
        return Err(LabError::InvalidConfig(
            "kst_date must use canonical zero-padded YYYY-MM-DD".into(),
        ));
    }
    let midnight_kst_naive = naive_date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| LabError::InvalidConfig("invalid KST midnight".into()))?;
    let start_utc = midnight_kst_naive
        .and_utc()
        .checked_sub_signed(chrono::Duration::seconds(KST_OFFSET_SECONDS))
        .ok_or_else(|| LabError::InvalidConfig("KST day start exceeds UTC range".into()))?;
    let end_utc = start_utc
        .checked_add_signed(chrono::Duration::days(1))
        .ok_or_else(|| LabError::InvalidConfig("KST day end exceeds UTC range".into()))?;
    Ok((UtcTimestamp(start_utc), UtcTimestamp(end_utc)))
}

/// Build the canonical Alexandria logical note deduplication key for a KST daily debrief.
///
/// Format: `backcraft/daily-debrief/{account_id}/{kst_date}`
///
/// # Errors
/// Rejects non-canonical path segments or malformed `kst_date`.
pub fn alexandria_daily_debrief_key(account_id: &str, kst_date: &str) -> Result<String, LabError> {
    let key = backcraft_contracts::alexandria_daily_debrief_logical_key(account_id, kst_date)?;
    let _ = kst_day_utc_bounds(kst_date)?;
    Ok(key)
}

/// Distinguishes zero trades, full trade capture, partial cutoff, and query failure (Requirement 3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "status",
    rename_all = "SCREAMING_SNAKE_CASE",
    deny_unknown_fields
)]
pub enum DebriefDataCompleteness {
    NotCaptured {
        reason: String,
    },
    CompleteWithTrades,
    CompleteZeroTrades,
    PartialCutoff {
        observed_until_utc: UtcTimestamp,
        missing_from_utc: UtcTimestamp,
    },
    QueryFailed {
        reason: String,
    },
}

/// Read-only Alexandria status vocabulary. Report construction performs no external writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AlexandriaStorageStage {
    NotStored,
    Stored,
    Indexed,
    Verified,
}

/// Deterministic KST daily debrief accounting report (Requirement 3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KstDailyDebriefReport {
    pub schema_version: String,
    pub account_id: String,
    pub kst_date: String,
    pub kst_day_start_utc: UtcTimestamp,
    pub kst_day_end_utc: UtcTimestamp,
    pub idempotency_key: String,
    pub opening_equity_krw: Option<QuoteAmount>,
    pub observed_closing_equity_krw: Option<QuoteAmount>,
    pub expected_closing_equity_krw: Option<QuoteAmount>,
    pub closing_equity_krw: Option<QuoteAmount>,
    pub intraday_net_pnl_krw: Option<SignedAmount>,
    pub balance_reconciliation_delta_krw: Option<SignedAmount>,
    pub prior_cumulative_pnl_krw: Option<SignedAmount>,
    pub cumulative_net_pnl_krw: Option<SignedAmount>,
    pub intraday_fees_krw: Option<QuoteAmount>,
    pub executed_fill_count: u64,
    pub late_received_fill_count: u64,
    pub balance_reconciled: Option<bool>,
    pub completeness: DebriefDataCompleteness,
    pub storage_stage: AlexandriaStorageStage,
}

/// Economic trade time and later receipt time for a saved fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DebriefFillTimestamp {
    pub trade_time_utc: UtcTimestamp,
    pub received_at_utc: UtcTimestamp,
}

/// Exact offline inputs for one account's KST daily debrief.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KstDailyDebriefRequest {
    pub schema_version: String,
    pub account_id: String,
    pub kst_date: String,
    pub opening_equity_krw: Option<QuoteAmount>,
    pub observed_closing_equity_krw: Option<QuoteAmount>,
    pub intraday_gross_pnl_krw: Option<SignedAmount>,
    pub intraday_fees_krw: Option<QuoteAmount>,
    pub prior_cumulative_pnl_krw: Option<SignedAmount>,
    pub fills: Vec<DebriefFillTimestamp>,
    pub observed_cutoff_utc: Option<UtcTimestamp>,
    pub query_error: Option<String>,
    /// A supplied status observation; building the request never writes to Alexandria.
    pub alexandria_storage_stage: AlexandriaStorageStage,
}

struct KstDailyAccountingFacts {
    intraday_net_pnl_krw: Option<SignedAmount>,
    expected_closing_equity_krw: Option<QuoteAmount>,
    balance_reconciliation_delta_krw: Option<SignedAmount>,
    cumulative_net_pnl_krw: Option<SignedAmount>,
    balance_reconciled: Option<bool>,
}

fn kst_daily_accounting_facts(
    request: &KstDailyDebriefRequest,
) -> Result<KstDailyAccountingFacts, LabError> {
    let intraday_net = match (request.intraday_gross_pnl_krw, request.intraday_fees_krw) {
        (Some(gross), Some(fees)) => {
            Some(gross.get().checked_sub(fees.get()).ok_or_else(|| {
                LabError::AccountingInvariant("intraday net PnL underflow".into())
            })?)
        }
        _ => None,
    };
    let expected_closing = match (request.opening_equity_krw, intraday_net) {
        (Some(opening), Some(net)) => {
            let closing = opening
                .get()
                .checked_add(net)
                .ok_or_else(|| LabError::AccountingInvariant("closing equity overflow".into()))?;
            if closing < Decimal::ZERO {
                return Err(LabError::AccountingInvariant(
                    "closing equity cannot be negative in spot account".into(),
                ));
            }
            Some(closing)
        }
        _ => None,
    };
    let reconciliation_delta = match (request.observed_closing_equity_krw, expected_closing) {
        (Some(observed), Some(expected)) => Some(SignedAmount::new(
            observed
                .get()
                .checked_sub(expected)
                .ok_or_else(|| LabError::AccountingInvariant("balance delta overflow".into()))?,
        )?),
        _ => None,
    };
    let cumulative = match (request.prior_cumulative_pnl_krw, intraday_net) {
        (Some(prior), Some(net)) => Some(SignedAmount::new(
            prior
                .get()
                .checked_add(net)
                .ok_or_else(|| LabError::AccountingInvariant("cumulative PnL overflow".into()))?,
        )?),
        _ => None,
    };
    let balance_reconciled = reconciliation_delta.map(|delta| delta.get() == Decimal::ZERO);
    Ok(KstDailyAccountingFacts {
        intraday_net_pnl_krw: intraday_net.map(SignedAmount::new).transpose()?,
        expected_closing_equity_krw: expected_closing.map(QuoteAmount::new).transpose()?,
        balance_reconciliation_delta_krw: reconciliation_delta,
        cumulative_net_pnl_krw: cumulative,
        balance_reconciled,
    })
}

fn debrief_fill_counts(
    fills: &[DebriefFillTimestamp],
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
) -> Result<(u64, u64), LabError> {
    let mut executed = 0_u64;
    let mut received_late = 0_u64;
    for fill in fills {
        if fill.trade_time_utc < kst_day_start_utc || fill.trade_time_utc >= kst_day_end_utc {
            continue;
        }
        if fill.received_at_utc < fill.trade_time_utc {
            return Err(LabError::AccountingInvariant(
                "debrief fill receipt predates its trade time".into(),
            ));
        }
        executed = executed
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("debrief fill count overflow".into()))?;
        if fill.received_at_utc >= kst_day_end_utc {
            received_late = received_late.checked_add(1).ok_or_else(|| {
                LabError::ResourceLimit("late debrief fill count overflow".into())
            })?;
        }
    }
    Ok((executed, received_late))
}

fn debrief_completeness(
    request: &KstDailyDebriefRequest,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    executed_fill_count: u64,
) -> Result<DebriefDataCompleteness, LabError> {
    if let Some(reason) = request.query_error.as_ref() {
        if reason.trim().is_empty() {
            return Err(LabError::InvalidConfig(
                "query_error reason cannot be empty".into(),
            ));
        }
        return Ok(DebriefDataCompleteness::QueryFailed {
            reason: reason.clone(),
        });
    }
    if let Some(cutoff) = request.observed_cutoff_utc
        && cutoff < kst_day_end_utc
    {
        return Ok(DebriefDataCompleteness::PartialCutoff {
            observed_until_utc: cutoff,
            missing_from_utc: cutoff.max(kst_day_start_utc),
        });
    }

    let mut missing = Vec::new();
    if request.opening_equity_krw.is_none() {
        missing.push("opening_equity_krw");
    }
    if request.observed_closing_equity_krw.is_none() {
        missing.push("observed_closing_equity_krw");
    }
    if request.intraday_gross_pnl_krw.is_none() {
        missing.push("intraday_gross_pnl_krw");
    }
    if request.intraday_fees_krw.is_none() {
        missing.push("intraday_fees_krw");
    }
    if request.prior_cumulative_pnl_krw.is_none() {
        missing.push("prior_cumulative_pnl_krw");
    }
    if request.observed_cutoff_utc.is_none() {
        missing.push("observed_cutoff_utc");
    }
    if !missing.is_empty() {
        return Ok(DebriefDataCompleteness::NotCaptured {
            reason: format!("missing KST accounting evidence: {}", missing.join(", ")),
        });
    }
    Ok(if executed_fill_count == 0 {
        DebriefDataCompleteness::CompleteZeroTrades
    } else {
        DebriefDataCompleteness::CompleteWithTrades
    })
}

impl KstDailyDebriefReport {
    /// Deterministically compute and reconcile a KST daily debrief report from exact inputs.
    ///
    /// # Errors
    /// Rejects unsupported schema versions, invalid account/date input, empty query errors,
    /// receipts before trade time, or accounting/resource overflow.
    pub fn build(request: &KstDailyDebriefRequest) -> Result<Self, LabError> {
        if request.schema_version != KST_DAILY_DEBRIEF_SCHEMA_VERSION {
            return Err(LabError::InvalidConfig(format!(
                "daily debrief schema_version must be {KST_DAILY_DEBRIEF_SCHEMA_VERSION}"
            )));
        }
        let (kst_day_start_utc, kst_day_end_utc) = kst_day_utc_bounds(&request.kst_date)?;
        let idempotency_key = alexandria_daily_debrief_key(&request.account_id, &request.kst_date)?;
        let accounting = kst_daily_accounting_facts(request)?;
        let (executed_fill_count, late_received_fill_count) =
            debrief_fill_counts(&request.fills, kst_day_start_utc, kst_day_end_utc)?;
        let completeness = debrief_completeness(
            request,
            kst_day_start_utc,
            kst_day_end_utc,
            executed_fill_count,
        )?;

        Ok(Self {
            schema_version: KST_DAILY_DEBRIEF_SCHEMA_VERSION.into(),
            account_id: request.account_id.clone(),
            kst_date: request.kst_date.clone(),
            kst_day_start_utc,
            kst_day_end_utc,
            idempotency_key,
            opening_equity_krw: request.opening_equity_krw,
            observed_closing_equity_krw: request.observed_closing_equity_krw,
            expected_closing_equity_krw: accounting.expected_closing_equity_krw,
            closing_equity_krw: request.observed_closing_equity_krw,
            intraday_net_pnl_krw: accounting.intraday_net_pnl_krw,
            balance_reconciliation_delta_krw: accounting.balance_reconciliation_delta_krw,
            prior_cumulative_pnl_krw: request.prior_cumulative_pnl_krw,
            cumulative_net_pnl_krw: accounting.cumulative_net_pnl_krw,
            intraday_fees_krw: request.intraday_fees_krw,
            executed_fill_count,
            late_received_fill_count,
            balance_reconciled: accounting.balance_reconciled,
            completeness,
            storage_stage: request.alexandria_storage_stage,
        })
    }
}

/// Observed mark endpoints within one KST day; these are not midnight boundary balances.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KstObservedDailySlice {
    pub kst_date: String,
    pub kst_day_start_utc: UtcTimestamp,
    pub kst_day_end_utc: UtcTimestamp,
    pub first_mark_at_utc: UtcTimestamp,
    pub last_mark_at_utc: UtcTimestamp,
    pub first_mark_cash: QuoteAmount,
    pub last_mark_cash: QuoteAmount,
    pub first_mark_qty: backcraft_contracts::AssetQuantity,
    pub last_mark_qty: backcraft_contracts::AssetQuantity,
    pub first_mark_equity: QuoteAmount,
    pub last_mark_equity: QuoteAmount,
    pub observed_equity_change: SignedAmount,
    pub first_mark_cumulative_fees: QuoteAmount,
    pub last_mark_cumulative_fees: QuoteAmount,
    pub fees_between_observed_marks: QuoteAmount,
}

/// Partition a `ModelLedger`'s observed account marks by KST calendar dates.
/// The legacy exported UTC `DailySlice` projection remains unchanged.
///
/// # Errors
/// Returns an accounting error if mark order is invalid or cumulative fees decrease.
pub fn build_kst_daily_slices(model: &ModelLedger) -> Result<Vec<KstObservedDailySlice>, LabError> {
    let mut groups: BTreeMap<String, Vec<&backcraft_contracts::AccountMark>> = BTreeMap::new();
    for mark in &model.account_marks {
        let kst_date = utc_to_kst_date_string(mark.context.accounting_event_time)?;
        groups.entry(kst_date).or_default().push(mark);
    }
    groups
        .into_iter()
        .map(|(kst_date, mut marks)| {
            marks.sort_by_key(|mark| (mark.context.accounting_event_time, mark.context.event_seq));
            if marks.windows(2).any(|pair| {
                pair[1].state.cumulative_fees.get() < pair[0].state.cumulative_fees.get()
            }) {
                return Err(LabError::AccountingInvariant(
                    "cumulative fees decreased within a KST day".into(),
                ));
            }
            let first = marks
                .first()
                .copied()
                .ok_or_else(|| LabError::Internal("empty KST mark group".into()))?;
            let last = marks
                .last()
                .copied()
                .ok_or_else(|| LabError::Internal("empty KST mark group".into()))?;
            let (kst_day_start_utc, kst_day_end_utc) = kst_day_utc_bounds(&kst_date)?;
            let equity_change = last
                .equity
                .get()
                .checked_sub(first.equity.get())
                .ok_or_else(|| {
                    LabError::AccountingInvariant("daily equity change overflow".into())
                })?;
            let fees_delta = last
                .state
                .cumulative_fees
                .get()
                .checked_sub(first.state.cumulative_fees.get())
                .ok_or_else(|| LabError::AccountingInvariant("daily fee delta overflow".into()))?;
            Ok(KstObservedDailySlice {
                kst_date,
                kst_day_start_utc,
                kst_day_end_utc,
                first_mark_at_utc: first.context.accounting_event_time,
                last_mark_at_utc: last.context.accounting_event_time,
                first_mark_cash: first.state.cash_total,
                last_mark_cash: last.state.cash_total,
                first_mark_qty: first.state.qty,
                last_mark_qty: last.state.qty,
                first_mark_equity: first.equity,
                last_mark_equity: last.equity,
                observed_equity_change: SignedAmount::new(equity_change)?,
                first_mark_cumulative_fees: first.state.cumulative_fees,
                last_mark_cumulative_fees: last.state.cumulative_fees,
                fees_between_observed_marks: QuoteAmount::new(fees_delta)?,
            })
        })
        .collect()
}

// ===========================================================================
// Requirement 3.5: Risk-Centric Performance Evaluation
// ===========================================================================

/// Comprehensive risk-centric performance summary prioritizing win/loss magnitudes,
/// payoff ratio, expected value per trade, drawdown recovery duration, repeated re-entry
/// loss, top-win concentration, and MFE/MAE divergence over raw win rate (Requirement 3.5).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RiskCentricPerformanceSummary {
    pub total_closed_trades: u64,
    pub winning_trades: u64,
    pub losing_trades: u64,
    pub winning_net_pnl_krw: QuoteAmount,
    pub losing_net_pnl_abs_krw: QuoteAmount,
    pub average_win_krw: Option<QuoteAmount>,
    pub max_win_krw: Option<QuoteAmount>,
    pub average_loss_krw: Option<QuoteAmount>,
    pub max_loss_krw: Option<QuoteAmount>,
    pub payoff_ratio: MetricValue,
    pub expected_value_per_trade_krw: Option<SignedAmount>,
    pub planned_risk_budget_krw: Option<QuoteAmount>,
    pub net_pnl_vs_risk_budget_ratio: MetricValue,
    pub max_drawdown_recovery_duration_seconds: Option<u64>,
    pub recovered_drawdown_count: u64,
    pub unrecovered_drawdown_count: u64,
    pub repeated_reentry_cumulative_loss_krw: QuoteAmount,
    pub top_win_profit_contribution: MetricValue,
    pub mfe_mae_divergence: MetricValue,
    pub total_trading_costs_krw: SignedAmount,
    /// Invariant: Holding cash during a market decline is never reported as realized profit.
    pub cash_hold_loss_avoidance_counted_as_profit: bool,
}

struct TradePnlMetrics {
    winning_trades: u64,
    losing_trades: u64,
    winning_net_pnl_krw: QuoteAmount,
    losing_net_pnl_abs_krw: QuoteAmount,
    average_win_krw: Option<QuoteAmount>,
    max_win_krw: Option<QuoteAmount>,
    average_loss_krw: Option<QuoteAmount>,
    max_loss_krw: Option<QuoteAmount>,
    payoff_ratio: MetricValue,
    expected_value_per_trade_krw: Option<SignedAmount>,
    planned_risk_budget_krw: Option<QuoteAmount>,
    net_pnl_vs_risk_budget_ratio: MetricValue,
    top_win_profit_contribution: MetricValue,
}

fn trade_pnl_metrics(
    episode_net_pnls: &[Decimal],
    planned_risk_budget_krw: Option<QuoteAmount>,
) -> Result<TradePnlMetrics, LabError> {
    let wins: Vec<Decimal> = episode_net_pnls
        .iter()
        .copied()
        .filter(|pnl| *pnl > Decimal::ZERO)
        .collect();
    let losses: Vec<Decimal> = episode_net_pnls
        .iter()
        .copied()
        .filter(|pnl| *pnl < Decimal::ZERO)
        .map(|pnl| pnl.abs())
        .collect();
    let winning_total = checked_decimal_sum(wins.iter().copied())
        .ok_or_else(|| LabError::AccountingInvariant("winning PnL sum overflow".into()))?;
    let losing_total = checked_decimal_sum(losses.iter().copied())
        .ok_or_else(|| LabError::AccountingInvariant("losing PnL sum overflow".into()))?;
    let average_winner = average_decimal(winning_total, wins.len(), "average win")?;
    let average_loser = average_decimal(losing_total, losses.len(), "average loss")?;
    let max_winner = wins.iter().copied().max();
    let max_loser = losses.iter().copied().max();
    let payoff_ratio = match (average_winner, average_loser) {
        (Some(winner), Some(loser)) if loser > Decimal::ZERO => ratio_decimal(winner, loser),
        (Some(_), Some(_)) => MetricValue::null(NullReason::ZeroDenominator),
        (None, Some(_)) => MetricValue::null(NullReason::NoPositiveProfit),
        (Some(_), None) => MetricValue::null(NullReason::NoLosingEpisodes),
        (None, None) => MetricValue::null(NullReason::NoClosedEpisodes),
    };
    let net_pnl = winning_total
        .checked_sub(losing_total)
        .ok_or_else(|| LabError::AccountingInvariant("net PnL overflow".into()))?;
    let expected_value = if episode_net_pnls.is_empty() {
        None
    } else {
        Some(SignedAmount::new(
            net_pnl
                .checked_div(Decimal::from(episode_net_pnls.len()))
                .ok_or_else(|| LabError::AccountingInvariant("expected value overflow".into()))?,
        )?)
    };
    let risk_budget_ratio = match planned_risk_budget_krw {
        Some(budget) if budget.get() > Decimal::ZERO => ratio_decimal(net_pnl, budget.get()),
        Some(_) => MetricValue::null(NullReason::ZeroDenominator),
        None => MetricValue::null(NullReason::DataNotCaptured),
    };
    let top_winner_contribution = match max_winner {
        Some(winner) if winning_total > Decimal::ZERO => ratio_decimal(winner, winning_total),
        _ => MetricValue::null(NullReason::NoPositiveProfit),
    };
    Ok(TradePnlMetrics {
        winning_trades: usize_u64(wins.len()),
        losing_trades: usize_u64(losses.len()),
        winning_net_pnl_krw: QuoteAmount::new(winning_total)?,
        losing_net_pnl_abs_krw: QuoteAmount::new(losing_total)?,
        average_win_krw: average_winner.map(QuoteAmount::new).transpose()?,
        max_win_krw: max_winner.map(QuoteAmount::new).transpose()?,
        average_loss_krw: average_loser.map(QuoteAmount::new).transpose()?,
        max_loss_krw: max_loser.map(QuoteAmount::new).transpose()?,
        payoff_ratio,
        expected_value_per_trade_krw: expected_value,
        planned_risk_budget_krw,
        net_pnl_vs_risk_budget_ratio: risk_budget_ratio,
        top_win_profit_contribution: top_winner_contribution,
    })
}

fn average_decimal(total: Decimal, count: usize, label: &str) -> Result<Option<Decimal>, LabError> {
    if count == 0 {
        return Ok(None);
    }
    total
        .checked_div(Decimal::from(count))
        .map(Some)
        .ok_or_else(|| LabError::AccountingInvariant(format!("{label} overflow")))
}

struct DrawdownRecoveryMetrics {
    maximum_duration_seconds: Option<u64>,
    recovered_count: u64,
    unrecovered_count: u64,
}

fn drawdown_recovery_metrics(
    drawdown_windows: &[(UtcTimestamp, Option<UtcTimestamp>)],
) -> Result<DrawdownRecoveryMetrics, LabError> {
    let mut maximum_duration_seconds = None;
    let mut recovered_count = 0_u64;
    let mut unrecovered_count = 0_u64;
    for (peak_at, recovered_at) in drawdown_windows {
        let Some(recovered_at) = recovered_at else {
            unrecovered_count = unrecovered_count
                .checked_add(1)
                .ok_or_else(|| LabError::ResourceLimit("drawdown count overflow".into()))?;
            continue;
        };
        let duration = recovered_at
            .0
            .signed_duration_since(peak_at.0)
            .num_seconds();
        let duration = u64::try_from(duration).map_err(|_| {
            LabError::AccountingInvariant("drawdown recovered before its peak".into())
        })?;
        recovered_count = recovered_count
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("drawdown count overflow".into()))?;
        maximum_duration_seconds =
            Some(maximum_duration_seconds.map_or(duration, |current: u64| current.max(duration)));
    }
    Ok(DrawdownRecoveryMetrics {
        maximum_duration_seconds,
        recovered_count,
        unrecovered_count,
    })
}

fn repeated_reentry_loss(episode_net_pnls: &[Decimal]) -> Result<QuoteAmount, LabError> {
    let mut cumulative_loss = Decimal::ZERO;
    let mut consecutive_losses = 0_usize;
    for pnl in episode_net_pnls {
        if *pnl < Decimal::ZERO {
            consecutive_losses += 1;
            if consecutive_losses >= 2 {
                cumulative_loss = cumulative_loss.checked_add(pnl.abs()).ok_or_else(|| {
                    LabError::AccountingInvariant("repeated re-entry loss overflow".into())
                })?;
            }
        } else {
            consecutive_losses = 0;
        }
    }
    QuoteAmount::new(cumulative_loss)
}

fn mfe_mae_divergence(
    favorable_excursions: &[Decimal],
    adverse_excursions: &[Decimal],
) -> Result<MetricValue, LabError> {
    if favorable_excursions.is_empty() {
        return Ok(MetricValue::null(NullReason::NoClosedEpisodes));
    }
    let differences = favorable_excursions
        .iter()
        .zip(adverse_excursions)
        .map(|(favorable, adverse)| {
            favorable
                .checked_add(*adverse)
                .ok_or_else(|| LabError::AccountingInvariant("MFE/MAE divergence overflow".into()))
                .and_then(|value| {
                    decimal_f64(value).ok_or_else(|| {
                        LabError::AccountingInvariant("MFE/MAE divergence is not finite".into())
                    })
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(mean(&differences, NullReason::NoClosedEpisodes))
}

/// Compute risk-centric metrics from closed episodes in chronological order, MFE/MAE fractions,
/// drawdown timestamps, costs, and optional planned risk budget. Re-entry loss means the losses
/// after the first episode in each consecutive losing sequence.
///
/// # Errors
/// Returns an accounting error when excursion counts mismatch, arithmetic overflows, or a
/// recovered drawdown predates its peak; returns a resource error if drawdown counts overflow.
pub fn compute_risk_centric_from_episodes(
    episode_net_pnls: &[Decimal],
    favorable_excursions: &[Decimal],
    adverse_excursions: &[Decimal],
    drawdown_windows: &[(UtcTimestamp, Option<UtcTimestamp>)],
    total_trading_costs_krw: SignedAmount,
    planned_risk_budget_krw: Option<QuoteAmount>,
) -> Result<RiskCentricPerformanceSummary, LabError> {
    if favorable_excursions.len() != episode_net_pnls.len()
        || adverse_excursions.len() != episode_net_pnls.len()
    {
        return Err(LabError::AccountingInvariant(
            "MFE/MAE samples must match closed episode count".into(),
        ));
    }
    let trade_pnl = trade_pnl_metrics(episode_net_pnls, planned_risk_budget_krw)?;
    let drawdowns = drawdown_recovery_metrics(drawdown_windows)?;
    Ok(RiskCentricPerformanceSummary {
        total_closed_trades: usize_u64(episode_net_pnls.len()),
        winning_trades: trade_pnl.winning_trades,
        losing_trades: trade_pnl.losing_trades,
        winning_net_pnl_krw: trade_pnl.winning_net_pnl_krw,
        losing_net_pnl_abs_krw: trade_pnl.losing_net_pnl_abs_krw,
        average_win_krw: trade_pnl.average_win_krw,
        max_win_krw: trade_pnl.max_win_krw,
        average_loss_krw: trade_pnl.average_loss_krw,
        max_loss_krw: trade_pnl.max_loss_krw,
        payoff_ratio: trade_pnl.payoff_ratio,
        expected_value_per_trade_krw: trade_pnl.expected_value_per_trade_krw,
        planned_risk_budget_krw: trade_pnl.planned_risk_budget_krw,
        net_pnl_vs_risk_budget_ratio: trade_pnl.net_pnl_vs_risk_budget_ratio,
        max_drawdown_recovery_duration_seconds: drawdowns.maximum_duration_seconds,
        recovered_drawdown_count: drawdowns.recovered_count,
        unrecovered_drawdown_count: drawdowns.unrecovered_count,
        repeated_reentry_cumulative_loss_krw: repeated_reentry_loss(episode_net_pnls)?,
        top_win_profit_contribution: trade_pnl.top_win_profit_contribution,
        mfe_mae_divergence: mfe_mae_divergence(favorable_excursions, adverse_excursions)?,
        total_trading_costs_krw,
        cash_hold_loss_avoidance_counted_as_profit: false,
    })
}

/// Compute risk-centric performance metrics directly from a `ModelLedger`.
///
/// # Errors
/// Returns an accounting error when exact cost aggregation or metric arithmetic overflows, or a
/// resource error if recovered drawdown counts overflow.
pub fn compute_risk_centric_metrics(
    model: &ModelLedger,
    planned_risk_budget_krw: Option<QuoteAmount>,
) -> Result<RiskCentricPerformanceSummary, LabError> {
    let mut closed: Vec<&EpisodeRecord> = model
        .episodes
        .iter()
        .filter(|ep| ep.status == EpisodeStatus::Closed)
        .collect();
    closed.sort_by(|left, right| {
        left.opened_at
            .cmp(&right.opened_at)
            .then_with(|| left.closed_at.cmp(&right.closed_at))
    });
    let pnls: Vec<Decimal> = closed.iter().map(|ep| ep.net_realized.get()).collect();
    let favorable: Vec<Decimal> = closed
        .iter()
        .map(|ep| ep.mfe_pct_of_start_equity.get())
        .collect();
    let adverse: Vec<Decimal> = closed
        .iter()
        .map(|ep| ep.mae_pct_of_start_equity.get())
        .collect();
    let dd_periods = drawdown_periods(model);
    let dd_windows: Vec<(UtcTimestamp, Option<UtcTimestamp>)> = dd_periods
        .iter()
        .map(|dd| (dd.peak_at, dd.recovered_at))
        .collect();
    let costs = cost_metrics(model)?;
    let total_trading_costs = costs
        .cumulative_fees
        .get()
        .checked_add(costs.embedded_price_cost_attribution.get())
        .ok_or_else(|| LabError::AccountingInvariant("total trading cost overflow".into()))?;
    compute_risk_centric_from_episodes(
        &pnls,
        &favorable,
        &adverse,
        &dd_windows,
        SignedAmount::new(total_trading_costs)?,
        planned_risk_budget_krw,
    )
}

const METRICS_REVIEW_SCHEMA_VERSION: &str = "spot-lab-metrics-review-v1";

/// Versioned M2 metrics projection that leaves existing review exports and their hashes intact.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MetricsReviewProjection {
    pub schema_version: String,
    pub run_id: RunId,
    pub input_digest: ContentHash,
    pub semantic_digest: ContentHash,
    pub models: Vec<ModelMetricsProjection>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelMetricsProjection {
    pub model_id: ModelId,
    pub market: backcraft_contracts::MarketId,
    pub interpretation: ResultInterpretationContext,
    pub risk: RiskCentricPerformanceSummary,
    pub kst_daily_slices: Vec<KstObservedDailySlice>,
}

/// Build deterministic KST and risk metrics from the saved run ledger.
///
/// The result has its own schema identity so existing `ReviewPayload` exports and their
/// deterministic readback hashes remain byte-compatible.
///
/// # Errors
/// Returns an accounting/configuration error when exact ledger arithmetic or metadata
/// invariants fail.
pub fn build_metrics_review_projection(
    bundle: &RunBundle,
) -> Result<MetricsReviewProjection, LabError> {
    if matches!(
        bundle.plan.spec.capital_mode,
        Some(backcraft_contracts::CapitalMode::SharedPortfolio)
    ) {
        return Err(LabError::InvalidConfig(
            "shared-capital results require a PortfolioLedger metrics projection".into(),
        ));
    }
    let execution_mode = ExperimentExecutionMode::BacktestSimulated;
    let models = backcraft_engine::policy_engine::ordered_parallel_try_map(
        &bundle.models,
        &|| false,
        |model| {
            let risk = compute_risk_centric_metrics(model, None)?;
            let interpretation = ResultInterpretationContext::new(
                execution_mode,
                model.strategy.policy_ref().cloned(),
                bundle.plan.spec.initial_cash,
                risk.total_trading_costs_krw,
                bundle.plan.spec.range.start(),
                bundle.plan.spec.range.end(),
            )?;
            Ok(ModelMetricsProjection {
                model_id: model.model_id.clone(),
                market: model.market.clone(),
                interpretation,
                risk,
                kst_daily_slices: build_kst_daily_slices(model)?,
            })
        },
    )?;
    Ok(MetricsReviewProjection {
        schema_version: METRICS_REVIEW_SCHEMA_VERSION.into(),
        run_id: bundle.manifest.run_id.clone(),
        input_digest: bundle.plan.input_digest.clone(),
        semantic_digest: bundle.semantic_digest.clone(),
        models,
    })
}
