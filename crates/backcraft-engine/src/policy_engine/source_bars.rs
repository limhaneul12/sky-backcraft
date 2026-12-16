//! Validated, causally bounded interval bar streams and their shared cache.

use super::PolicyEvaluator;
use super::parallel::ordered_parallel_try_map;
use backcraft_contracts::{
    AdmissionStatus, CandleInterval, CandleObservation, CausalExecutionPolicy, DatasetSnapshot,
    LabError, MarketId, QualityKind, QualitySeverity, ResolvedPlan, UtcRange, UtcTimestamp,
    strategy_binding,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError, RwLock};

/// Range of source bars a policy needs, warm-up included, ending before the decision range.
///
/// # Errors
/// [`LabError::InsufficientWarmup`], [`LabError::InvalidConfig`] or [`LabError::ResourceLimit`].
pub fn source_causal_range(
    range: UtcRange,
    decision_interval: CandleInterval,
    source_interval: CandleInterval,
    warmup_bars: usize,
) -> Result<UtcRange, LabError> {
    let warmup = i64::try_from(warmup_bars)
        .map_err(|_| LabError::ResourceLimit("source warmup overflow".into()))?;
    let last_decision = range
        .end()
        .0
        .checked_sub_signed(decision_interval.duration())
        .ok_or_else(|| LabError::InvalidConfig("decision range underflow".into()))?;
    let source_seconds = source_interval.duration().num_seconds();
    let first_source_close_seconds = range
        .start()
        .0
        .timestamp()
        .div_euclid(source_seconds)
        .checked_mul(source_seconds)
        .ok_or_else(|| LabError::InvalidConfig("source boundary overflow".into()))?;
    let warmup_seconds = source_seconds
        .checked_mul(warmup)
        .ok_or_else(|| LabError::InvalidConfig("source warmup overflow".into()))?;
    let source_start_seconds = first_source_close_seconds
        .checked_sub(warmup_seconds)
        .ok_or_else(|| LabError::InvalidConfig("source warmup underflow".into()))?;
    let source_end_seconds = last_decision
        .timestamp()
        .div_euclid(source_seconds)
        .checked_mul(source_seconds)
        .ok_or_else(|| LabError::InvalidConfig("source boundary overflow".into()))?;
    let source_end = chrono::DateTime::from_timestamp(source_end_seconds, 0)
        .map(UtcTimestamp)
        .ok_or_else(|| LabError::InvalidConfig("source boundary is not representable".into()))?;
    let source_start = chrono::DateTime::from_timestamp(source_start_seconds, 0)
        .map(UtcTimestamp)
        .ok_or_else(|| LabError::InvalidConfig("source warmup is not representable".into()))?;
    UtcRange::new(source_start, source_end).map_err(|error| {
        LabError::InsufficientWarmup(format!(
            "source interval {source_interval:?} has no completed bar before the final decision: {error}"
        ))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SourceWindow {
    Complete(UtcRange),
    DeclaredWarmup {
        range: UtcRange,
        evaluation_start: UtcTimestamp,
    },
}

impl SourceWindow {
    #[must_use]
    pub fn declared_warmup(range: UtcRange, evaluation_start: UtcTimestamp) -> Self {
        Self::DeclaredWarmup {
            range,
            evaluation_start,
        }
    }

    #[must_use]
    pub fn range(self) -> UtcRange {
        match self {
            Self::Complete(range) | Self::DeclaredWarmup { range, .. } => range,
        }
    }

    fn missing_leading_bar(self) -> LabError {
        match self {
            Self::DeclaredWarmup {
                range,
                evaluation_start,
            } if range.start() < evaluation_start => LabError::InsufficientWarmup(
                "source window starts after the declared warmup boundary".into(),
            ),
            Self::Complete(_) | Self::DeclaredWarmup { .. } => {
                LabError::DataGap("source window starts after its required boundary".into())
            }
        }
    }
}

impl From<UtcRange> for SourceWindow {
    fn from(range: UtcRange) -> Self {
        Self::Complete(range)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PreparedBarKey {
    market: MarketId,
    interval: CandleInterval,
    window: SourceWindow,
}

/// Thread-safe cache of validated, resampled interval bar streams shared across
/// multi-policy admissions, cross-interval feeds, and causal input digesting.
#[derive(Debug, Default)]
pub struct PreparedBarCache {
    inner: RwLock<BTreeMap<PreparedBarKey, Arc<[CandleObservation]>>>,
}

impl PreparedBarCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, key: &PreparedBarKey) -> Option<Arc<[CandleObservation]>> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .cloned()
    }

    fn get_or_prepare(
        &self,
        datasets: &[DatasetSnapshot],
        market: &MarketId,
        target: CandleInterval,
        window: SourceWindow,
    ) -> Result<Arc<[CandleObservation]>, LabError> {
        let key = PreparedBarKey {
            market: market.clone(),
            interval: target,
            window,
        };
        if let Some(hit) = self.get(&key) {
            return Ok(hit);
        }
        let prepared: Arc<[CandleObservation]> =
            prepare_interval_bars(datasets, market, target, window)?.into();
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        Ok(guard.entry(key).or_insert_with(|| prepared.clone()).clone())
    }

    /// Best-effort parallel pre-warming across all distinct `(market, interval, window)`
    /// streams required by eligible admissions in `plan`.
    ///
    /// Failures, panics, or cancellations during pre-warming leave keys cold in the
    /// cache and never surface early, guaranteeing that sequential `run_model`
    /// evaluation preserves exact admission-order error semantics.
    #[must_use]
    pub fn prewarm_for_plan(
        plan: &ResolvedPlan,
        datasets: &[DatasetSnapshot],
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Self {
        let cache = Self::new();
        if plan.spec.causal_execution != Some(CausalExecutionPolicy::DeclaredPolicyWarmup) {
            return cache;
        }
        let mut keys = BTreeSet::new();
        for admission in &plan.admissions {
            if admission.status != AdmissionStatus::Eligible {
                continue;
            }
            let Ok(binding) = strategy_binding(plan, admission) else {
                continue;
            };
            let Ok(evaluator) = PolicyEvaluator::compile(
                binding,
                plan,
                admission.market.clone(),
                plan.spec.decision_interval,
            ) else {
                continue;
            };
            let Ok(decision_warmup) = u32::try_from(evaluator.decision_warmup_bars()) else {
                continue;
            };
            let Ok(decision_range) = plan
                .spec
                .range
                .with_warmup(decision_warmup, plan.spec.decision_interval)
            else {
                continue;
            };
            let Ok(execution_range) = plan
                .spec
                .range
                .with_warmup(1, plan.spec.execution_resolution)
            else {
                continue;
            };
            keys.insert(PreparedBarKey {
                market: admission.market.clone(),
                interval: plan.spec.decision_interval,
                window: SourceWindow::declared_warmup(decision_range, plan.spec.range.start()),
            });
            keys.insert(PreparedBarKey {
                market: admission.market.clone(),
                interval: plan.spec.execution_resolution,
                window: SourceWindow::Complete(execution_range),
            });
            for (source_market, source_interval, source_warmup) in
                evaluator.cross_source_requirements()
            {
                if let Ok(source_range) = source_causal_range(
                    plan.spec.range,
                    plan.spec.decision_interval,
                    source_interval,
                    source_warmup,
                ) {
                    keys.insert(PreparedBarKey {
                        market: source_market,
                        interval: source_interval,
                        window: SourceWindow::declared_warmup(
                            source_range,
                            plan.spec.range.start(),
                        ),
                    });
                }
            }
        }
        let key_list: Vec<PreparedBarKey> = keys.into_iter().collect();
        let _ = ordered_parallel_try_map(&key_list, cancelled, |key| {
            if let Ok(bars) = prepare_interval_bars(datasets, &key.market, key.interval, key.window)
            {
                let arc_bars: Arc<[CandleObservation]> = bars.into();
                let mut guard = cache.inner.write().unwrap_or_else(PoisonError::into_inner);
                guard.entry(key.clone()).or_insert(arc_bars);
            }
            Ok(())
        });
        cache
    }
}

/// [`prepare_interval_bars`] through a shared cache.
///
/// # Errors
/// Propagates the errors of [`prepare_interval_bars`].
pub fn prepare_interval_bars_cached(
    datasets: &[DatasetSnapshot],
    market: &MarketId,
    target: CandleInterval,
    window: impl Into<SourceWindow>,
    cache: Option<&PreparedBarCache>,
) -> Result<Arc<[CandleObservation]>, LabError> {
    let window = window.into();
    if let Some(cache) = cache {
        cache.get_or_prepare(datasets, market, target, window)
    } else {
        prepare_interval_bars(datasets, market, target, window).map(Arc::from)
    }
}

/// Resolve one complete immutable interval stream. Exact native observations
/// take precedence. When absent, the closest divisible finer stream is
/// resampled through the collection authority using fixed UTC buckets and all
/// constituents. The selected path is validated against the actual rows, not
/// only manifest coverage.
///
/// # Errors
/// [`LabError::DataGap`] when the stream cannot be completed.
pub fn prepare_interval_bars(
    datasets: &[DatasetSnapshot],
    market: &MarketId,
    target: CandleInterval,
    window: impl Into<SourceWindow>,
) -> Result<Vec<CandleObservation>, LabError> {
    let window = window.into();
    let range = window.range();
    let native_declared = datasets.iter().any(|dataset| {
        dataset.manifest.request.data_resolution == target
            && dataset.manifest.request.markets.contains(market)
    });
    if native_declared {
        let exact = collect_interval_rows(datasets, market, target, range);
        reject_quality_issues(datasets, market, target, range)?;
        validate_interval_bars(&exact, market, target, window, datasets)?;
        return Ok(exact);
    }

    let target_seconds = target.duration().num_seconds();
    let source = datasets
        .iter()
        .flat_map(|dataset| dataset.observations.iter())
        .filter(|row| row.candle.market == market.code())
        .map(|row| row.candle.interval)
        .filter(|interval| {
            let seconds = interval.duration().num_seconds();
            seconds < target_seconds && target_seconds % seconds == 0
        })
        .max_by_key(|interval| interval.duration().num_seconds())
        .ok_or_else(|| {
            LabError::DataGap(format!(
                "no native {target:?} or divisible finer observations for {market}"
            ))
        })?;
    reject_quality_issues(datasets, market, source, range)?;
    let source_rows = collect_interval_rows(datasets, market, source, range);
    validate_interval_bars(&source_rows, market, source, window, datasets)?;
    let derived = backcraft_contracts::resample(&source_rows, target)?;
    validate_interval_bars(&derived, market, target, window, datasets)?;
    Ok(derived)
}

fn reject_quality_issues(
    datasets: &[DatasetSnapshot],
    market: &MarketId,
    interval: CandleInterval,
    range: UtcRange,
) -> Result<(), LabError> {
    let issue = datasets
        .iter()
        .filter(|dataset| {
            dataset.manifest.request.data_resolution == interval
                && dataset.manifest.request.markets.contains(market)
        })
        .flat_map(|dataset| &dataset.manifest.quality_issues)
        .find(|issue| {
            issue.market == *market
                && issue.severity == backcraft_contracts::QualitySeverity::Error
                && issue.start < range.end()
                && issue.end > range.start()
        });
    if let Some(issue) = issue {
        return Err(LabError::DataGap(format!(
            "{interval:?} source for {market} has {} over [{}..{}) ({} affected)",
            issue.kind.as_str(),
            issue.start,
            issue.end,
            issue.count,
        )));
    }
    Ok(())
}

fn collect_interval_rows(
    datasets: &[DatasetSnapshot],
    market: &MarketId,
    interval: CandleInterval,
    range: UtcRange,
) -> Vec<CandleObservation> {
    let mut rows = datasets
        .iter()
        .flat_map(|dataset| dataset.observations.iter())
        .filter(|row| {
            row.candle.market == market.code()
                && row.candle.interval == interval
                && range.contains(row.candle.open_time_utc)
                && row.candle.close_time_utc <= range.end()
        })
        .cloned()
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        left.candle
            .open_time_utc
            .cmp(&right.candle.open_time_utc)
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });
    rows
}

fn validate_interval_bars(
    rows: &[CandleObservation],
    market: &MarketId,
    interval: CandleInterval,
    window: SourceWindow,
    datasets: &[DatasetSnapshot],
) -> Result<(), LabError> {
    let range = window.range();
    let Some(first) = rows.first() else {
        return Err(LabError::DataGap(format!(
            "no {interval:?} observations for {market}"
        )));
    };
    let Some(last) = rows.last() else {
        return Err(LabError::DataGap(
            "prepared interval unexpectedly empty".into(),
        ));
    };
    if first.candle.open_time_utc > range.start() {
        return Err(window.missing_leading_bar());
    }
    let seconds = interval.duration().num_seconds();
    if first.candle.open_time_utc != range.start()
        || last.candle.close_time_utc != range.end()
        || rows.iter().any(|row| {
            row.candle.market != market.code()
                || row.candle.interval != interval
                || !row.candle.completed
                || row.candle.open_time_utc.0.timestamp_subsec_nanos() != 0
                || row.candle.close_time_utc.0.timestamp_subsec_nanos() != 0
                || row.candle.open_time_utc.0.timestamp().rem_euclid(seconds) != 0
                || row.candle.close_time_utc.0 - row.candle.open_time_utc.0 != interval.duration()
        })
    {
        return Err(LabError::DataGap(format!(
            "{interval:?} source window for {market} is incomplete, duplicated or misaligned"
        )));
    }

    let zero_volume_spans: Vec<(UtcTimestamp, UtcTimestamp)> = datasets
        .iter()
        .flat_map(|d| &d.manifest.quality_issues)
        .filter(|issue| {
            issue.market == *market
                && issue.kind == QualityKind::ZeroVolume
                && issue.severity == QualitySeverity::Warning
        })
        .map(|issue| (issue.start, issue.end))
        .collect();

    for pair in rows.windows(2) {
        let prev_close = pair[0].candle.close_time_utc;
        let next_open = pair[1].candle.open_time_utc;
        if prev_close < next_open {
            let covered = zero_volume_spans
                .iter()
                .any(|(start, end)| *start <= prev_close && *end >= next_open);
            if !covered {
                return Err(LabError::DataGap(format!(
                    "{interval:?} source window for {market} is incomplete, duplicated or misaligned"
                )));
            }
        } else if prev_close > next_open {
            return Err(LabError::DataGap(format!(
                "{interval:?} source window for {market} is incomplete, duplicated or misaligned"
            )));
        }
    }

    Ok(())
}

/// Describe the missing bars `[start, end)` of one interval stream for a
/// `DATA_GAP` message: the span, its bar count, and the frozen dataset whose
/// quality issues record it (for Upbit no-trade minutes, `ZERO_VOLUME`).
#[must_use]
pub fn describe_missing_bars(
    datasets: &[DatasetSnapshot],
    market: &str,
    interval: CandleInterval,
    start: UtcTimestamp,
    end: UtcTimestamp,
) -> String {
    let step = interval.duration().num_seconds();
    let missing = (end.0 - start.0)
        .num_seconds()
        .checked_div(step)
        .unwrap_or(0);
    let recorded = datasets
        .iter()
        .filter(|dataset| dataset.manifest.request.data_resolution == interval)
        .find_map(|dataset| {
            dataset
                .manifest
                .quality_issues
                .iter()
                .find(|issue| {
                    issue.market.code() == market && issue.start <= start && issue.end >= end
                })
                .map(|issue| (&dataset.manifest.id, issue))
        });
    match recorded {
        Some((dataset, issue)) => format!(
            "{market} has no {interval:?} bar over [{start}..{end}) ({missing} missing; dataset {dataset} records {} over [{}..{}))",
            issue.kind.as_str(),
            issue.start,
            issue.end,
        ),
        None => format!(
            "{market} has no {interval:?} bar over [{start}..{end}) ({missing} missing; no frozen dataset records this span)"
        ),
    }
}

/// First hole in a prepared interval stream, as `(last close, next open)`.
#[must_use]
pub fn first_stream_gap(rows: &[CandleObservation]) -> Option<(UtcTimestamp, UtcTimestamp)> {
    rows.windows(2)
        .map(|pair| (pair[0].candle.close_time_utc, pair[1].candle.open_time_utc))
        .find(|(close, open)| close < open)
}

#[cfg(test)]
mod tests;
