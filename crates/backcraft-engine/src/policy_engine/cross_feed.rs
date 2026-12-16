//! Incremental causal feed of external-source bars into a compiled policy.

use super::PolicyEvaluator;
use super::source_bars::{
    PreparedBarCache, SourceWindow, prepare_interval_bars_cached, source_causal_range,
};
use backcraft_contracts::{CandleInterval, CandleObservation, DatasetSnapshot, LabError, MarketId};
use std::sync::Arc;

type ExternalFeedBars = ((MarketId, CandleInterval), Arc<[CandleObservation]>);

/// Bounded incremental external-source feed: per-`(market, interval)` cursors
/// over frozen causal source bars. Feeding is O(new bars per decision), never a
/// full history reaggregation.
#[derive(Debug)]
pub struct CrossIntervalFeed {
    /// One bounded causal bar list per declared external `(market, interval)` stream.
    bars: Vec<ExternalFeedBars>,
    /// Cached indicator order, source `(market, interval)`, and independent next-bar cursor.
    sources: Vec<(String, MarketId, CandleInterval, usize)>,
}

impl CrossIntervalFeed {
    /// Load the causal source bars for every cross-interval or cross-market
    /// indicator of one compiled policy. Empty when all indicators read the
    /// decision stream.
    /// # Errors
    /// Rejects missing, gapped or incomplete source bars for any declared
    /// external source stream (fail closed; never interpolated).
    pub fn new_with_cache(
        evaluator: &PolicyEvaluator,
        datasets: &[DatasetSnapshot],
        _market: &MarketId,
        range: backcraft_contracts::UtcRange,
        cache: Option<&PreparedBarCache>,
    ) -> Result<Self, LabError> {
        let mut bars: Vec<ExternalFeedBars> = Vec::new();
        for (source_market, interval, kind_warmup) in evaluator.cross_source_requirements() {
            let causal_range =
                source_causal_range(range, evaluator.decision_interval, interval, kind_warmup)?;
            let loaded = prepare_interval_bars_cached(
                datasets,
                &source_market,
                interval,
                SourceWindow::declared_warmup(causal_range, range.start()),
                cache,
            )?;
            bars.push(((source_market, interval), loaded));
        }
        let sources = evaluator
            .cross_source_indicators()
            .into_iter()
            .map(|(id, source_market, interval, _)| (id, source_market, interval, 0_usize))
            .collect();
        Ok(Self { bars, sources })
    }

    /// Feed every source bar that closed at or before `decision_time` to its
    /// indicator. `source_bar.close_time <= decision_time` is the strict
    /// causal alignment invariant.
    /// # Errors
    /// Propagates evaluator validation failures.
    pub fn feed_until(
        &mut self,
        evaluator: &mut PolicyEvaluator,
        decision_time: backcraft_contracts::UtcTimestamp,
    ) -> Result<(), LabError> {
        for (id, source_market, interval, cursor) in &mut self.sources {
            let Some((_, bars)) =
                self.bars
                    .iter()
                    .find(|((declared_market, declared_interval), _)| {
                        *declared_market == *source_market && *declared_interval == *interval
                    })
            else {
                continue;
            };
            for bar in bars.iter().skip(*cursor) {
                if bar.candle.close_time_utc > decision_time {
                    break;
                }
                evaluator.observe_source(id, bar)?;
                *cursor += 1;
            }
        }
        Ok(())
    }
}
