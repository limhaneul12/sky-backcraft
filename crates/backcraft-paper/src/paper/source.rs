//! Source streams: the policy's non-decision source requirements, their
//! persisted cursors, and the per-operation prepared frame that plans and feeds
//! source bars up to a decision close.

use std::collections::BTreeMap;

use backcraft_contracts::{
    CandleInterval, CandleObservation, ContentHash, LabError, MarketId, UtcTimestamp,
    VerifiedProviderCoverage, observation_digest,
};
use backcraft_engine::policy_engine::PolicyEvaluator;

use super::{PaperMarketCheckpoint, PaperSourceBars, PaperSourceCursor};

/// One non-decision source stream the compiled policy requires, with its
/// persisted cursor. `market` is the effective source market: the checkpoint
/// market for same-market streams, the explicit `source_market` otherwise.
pub struct PaperSourceStream<'a> {
    pub market: MarketId,
    pub interval: CandleInterval,
    pub required_bars: usize,
    pub cursor: Option<&'a PaperSourceCursor>,
}

struct PlannedPaperSourceBar<'a> {
    bar: &'a CandleObservation,
    digest: ContentHash,
}

struct PlannedPaperSourceFeed<'a> {
    market: MarketId,
    interval: CandleInterval,
    bars: Vec<PlannedPaperSourceBar<'a>>,
}

struct PreparedPaperSourceRow<'a> {
    bar: &'a CandleObservation,
    original_index: usize,
    digest: Option<ContentHash>,
}

struct PreparedPaperSourceStream<'a> {
    indicator_ids: Vec<String>,
    rows_by_close: Vec<PreparedPaperSourceRow<'a>>,
    validated_prefix_len: usize,
    ordered_prefix: Vec<usize>,
}

/// Per-operation view over one immutable source map; never persisted in a checkpoint.
pub struct PreparedPaperSourceFrame<'a> {
    requirements: Vec<(MarketId, CandleInterval, usize)>,
    streams: BTreeMap<(MarketId, CandleInterval), PreparedPaperSourceStream<'a>>,
    pub(super) provider_coverage: VerifiedProviderCoverage,
}

impl<'a> PreparedPaperSourceFrame<'a> {
    #[must_use]
    pub fn new(evaluator: &PolicyEvaluator, source_bars: &'a PaperSourceBars) -> Self {
        let indicators = evaluator.cross_source_indicators();
        let requirements = evaluator.cross_source_requirements();
        let mut streams = BTreeMap::new();
        for (market, interval, _) in &requirements {
            let indicator_ids = indicators
                .iter()
                .filter(|(_, source_market, source_interval, _)| {
                    source_market == market && source_interval == interval
                })
                .map(|(indicator_id, _, _, _)| indicator_id.clone())
                .collect();
            let stream_key = (market.clone(), *interval);
            let mut rows_by_close = source_bars
                .get(&stream_key)
                .into_iter()
                .flatten()
                .enumerate()
                .filter(|(_, bar)| bar.candle.completed)
                .map(|(original_index, bar)| PreparedPaperSourceRow {
                    bar,
                    original_index,
                    digest: None,
                })
                .collect::<Vec<_>>();
            rows_by_close.sort_by(|left, right| {
                left.bar
                    .candle
                    .close_time_utc
                    .cmp(&right.bar.candle.close_time_utc)
                    .then_with(|| left.original_index.cmp(&right.original_index))
            });
            streams.insert(
                stream_key,
                PreparedPaperSourceStream {
                    indicator_ids,
                    rows_by_close,
                    validated_prefix_len: 0,
                    ordered_prefix: Vec::new(),
                },
            );
        }
        Self {
            requirements,
            streams,
            provider_coverage: VerifiedProviderCoverage::empty(),
        }
    }

    #[must_use]
    pub fn with_provider_coverage(mut self, coverage: &VerifiedProviderCoverage) -> Self {
        self.provider_coverage = coverage.clone();
        self
    }
}

impl<'a> PreparedPaperSourceStream<'a> {
    fn prefix_until(
        &mut self,
        market_code: &str,
        interval: CandleInterval,
        decision_close: UtcTimestamp,
    ) -> Result<usize, LabError> {
        let eligible_end = self
            .rows_by_close
            .partition_point(|row| row.bar.candle.close_time_utc <= decision_close);
        if eligible_end > self.validated_prefix_len {
            let mut newly_eligible = (self.validated_prefix_len..eligible_end).collect::<Vec<_>>();
            newly_eligible.sort_by_key(|row_index| self.rows_by_close[*row_index].original_index);
            for row_index in newly_eligible {
                let bar = self.rows_by_close[row_index].bar;
                if bar.candle.interval != interval || bar.candle.market != market_code {
                    return Err(LabError::DataCorrupt(format!(
                        "paper source row identity mismatch for {interval:?}"
                    )));
                }
                let expected_close = bar
                    .candle
                    .open_time_utc
                    .0
                    .checked_add_signed(interval.duration())
                    .map(UtcTimestamp)
                    .ok_or_else(|| {
                        LabError::DataCorrupt("paper source boundary overflow".into())
                    })?;
                if bar.candle.close_time_utc != expected_close
                    || backcraft_engine::scheduling::latest_completed_boundary(
                        bar.candle.close_time_utc,
                        interval,
                    )? != bar.candle.close_time_utc
                {
                    return Err(LabError::DataCorrupt(format!(
                        "paper source row is off the {interval:?} boundary grid"
                    )));
                }
                let digest = observation_digest(&bar.candle)?;
                if bar.content_digest != digest {
                    return Err(LabError::InputHashMismatch(
                        "paper source candle content digest mismatch".into(),
                    ));
                }
                self.rows_by_close[row_index].digest = Some(digest);
            }

            for row_index in self.validated_prefix_len..eligible_end {
                if let Some(previous_index) = self.ordered_prefix.last().copied() {
                    let previous = &self.rows_by_close[previous_index];
                    let current = &self.rows_by_close[row_index];
                    if previous.bar.candle.close_time_utc == current.bar.candle.close_time_utc {
                        let previous_digest = previous.digest.as_ref().ok_or_else(|| {
                            LabError::Internal("validated paper source digest missing".into())
                        })?;
                        let current_digest = current.digest.as_ref().ok_or_else(|| {
                            LabError::Internal("validated paper source digest missing".into())
                        })?;
                        if previous_digest != current_digest {
                            return Err(LabError::DataCorrupt(format!(
                                "conflicting paper source rows at {}",
                                current.bar.candle.close_time_utc
                            )));
                        }
                        continue;
                    }
                }
                self.ordered_prefix.push(row_index);
            }
            self.validated_prefix_len = eligible_end;
        }

        let ordered_end = self.ordered_prefix.partition_point(|row_index| {
            self.rows_by_close[*row_index].bar.candle.close_time_utc <= decision_close
        });
        Ok(ordered_end)
    }

    fn planned_row(&self, row_index: usize) -> Result<PlannedPaperSourceBar<'a>, LabError> {
        let row = self
            .rows_by_close
            .get(row_index)
            .ok_or_else(|| LabError::Internal("prepared paper source row missing".into()))?;
        let digest = row
            .digest
            .clone()
            .ok_or_else(|| LabError::Internal("validated paper source digest missing".into()))?;
        Ok(PlannedPaperSourceBar {
            bar: row.bar,
            digest,
        })
    }
}

impl PaperMarketCheckpoint {
    /// Every source stream the compiled policy requires, same-market and
    /// cross-market alike, ordered by `(market code, interval duration)`.
    /// Enumeration follows the policy, never the cursor maps, so a stored
    /// cursor the policy does not read is never subscribed, loaded or recovered.
    #[must_use]
    pub fn source_streams(&self) -> Vec<PaperSourceStream<'_>> {
        self.evaluator
            .cross_source_requirements()
            .into_iter()
            .map(|(market, interval, required_bars)| PaperSourceStream {
                cursor: self.source_cursor(&market, interval),
                market,
                interval,
                required_bars,
            })
            .collect()
    }

    /// Cursor of one policy source stream: same-market streams live in
    /// `source_cursors`, cross-market streams in `external_source_cursors`.
    fn source_cursor(
        &self,
        market: &MarketId,
        interval: CandleInterval,
    ) -> Option<&PaperSourceCursor> {
        if *market == self.market {
            self.source_cursors.get(&interval)
        } else {
            self.external_source_cursors.get(market)?.get(&interval)
        }
    }

    fn source_cursor_mut(
        &mut self,
        market: &MarketId,
        interval: CandleInterval,
    ) -> &mut PaperSourceCursor {
        let cursors = if *market == self.market {
            &mut self.source_cursors
        } else {
            self.external_source_cursors
                .entry(market.clone())
                .or_default()
        };
        cursors
            .entry(interval)
            .or_insert_with(|| PaperSourceCursor::empty(interval))
    }

    pub(super) fn feed_sources_until_prepared(
        &mut self,
        source_frame: &mut PreparedPaperSourceFrame<'_>,
        decision_close: UtcTimestamp,
    ) -> Result<bool, LabError> {
        if source_frame.requirements.is_empty() {
            return Ok(true);
        }

        let mut plans = Vec::with_capacity(source_frame.requirements.len());
        let mut cold_deferred = false;
        for requirement in &source_frame.requirements {
            let (market, interval, _) = requirement;
            let stream = source_frame
                .streams
                .get_mut(&(market.clone(), *interval))
                .ok_or_else(|| {
                    LabError::DataCorrupt(format!(
                        "prepared paper source stream missing for {market} {interval:?}"
                    ))
                })?;
            if stream.indicator_ids.is_empty() {
                return Err(LabError::DataCorrupt(format!(
                    "source requirement {market} {interval:?} has no declared indicators"
                )));
            }
            let ordered_end = stream.prefix_until(&market.code(), *interval, decision_close)?;
            let ordered_prefix = &stream.ordered_prefix[..ordered_end];
            if let Some(plan) = self.plan_source_interval(
                requirement,
                stream,
                ordered_prefix,
                decision_close,
                &source_frame.provider_coverage,
            )? {
                plans.push(plan);
            } else {
                cold_deferred = true;
            }
        }
        if cold_deferred {
            return Ok(false);
        }

        for plan in plans {
            let PlannedPaperSourceFeed {
                market,
                interval,
                bars,
            } = plan;
            let indicator_ids = &source_frame
                .streams
                .get(&(market.clone(), interval))
                .ok_or_else(|| {
                    LabError::DataCorrupt(format!(
                        "prepared paper source stream missing for {market} {interval:?}"
                    ))
                })?
                .indicator_ids;
            for planned_bar in bars {
                for indicator_id in indicator_ids {
                    self.evaluator.observe_source_with_provider_coverage(
                        indicator_id,
                        planned_bar.bar,
                        &source_frame.provider_coverage,
                    )?;
                }
                let cursor = self.source_cursor_mut(&market, interval);
                cursor.last_bar_close_utc = Some(planned_bar.bar.candle.close_time_utc);
                cursor.last_bar_digest = Some(planned_bar.digest);
                cursor.completed_bars = cursor.completed_bars.saturating_add(1);
            }
        }

        for (market, interval, required_bars) in &source_frame.requirements {
            let expected =
                backcraft_engine::scheduling::latest_completed_boundary(decision_close, *interval)?;
            let Some(cursor) = self.source_cursor(market, *interval) else {
                return Ok(false);
            };
            if cursor.last_bar_close_utc.is_none_or(|last| {
                !source_frame
                    .provider_coverage
                    .covers(market, *interval, last, expected)
            }) {
                return Err(LabError::DataGap(format!(
                    "paper source cursor for {market} {interval:?} does not reach completed boundary {expected}"
                )));
            }
            let required_bars = u64::try_from(*required_bars)
                .map_err(|_| LabError::ResourceLimit("source warmup count overflow".into()))?;
            if cursor.completed_bars < required_bars {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one source interval plan keeps cursor, warmup and successor checks in their original error order"
    )]
    fn plan_source_interval<'a>(
        &self,
        (market, interval, required_bars): &(MarketId, CandleInterval, usize),
        stream: &PreparedPaperSourceStream<'a>,
        ordered_prefix: &[usize],
        decision_close: UtcTimestamp,
        coverage: &VerifiedProviderCoverage,
    ) -> Result<Option<PlannedPaperSourceFeed<'a>>, LabError> {
        let (interval, required_bars) = (*interval, *required_bars);
        let expected =
            backcraft_engine::scheduling::latest_completed_boundary(decision_close, interval)?;
        let cursor = self.source_cursor(market, interval);
        let last_close = cursor.and_then(|cursor| cursor.last_bar_close_utc);
        if let Some(cursor) = cursor
            && (cursor.interval != interval
                || (cursor.last_bar_close_utc.is_none() != cursor.last_bar_digest.is_none())
                || (cursor.last_bar_close_utc.is_none() && cursor.completed_bars != 0)
                || (cursor.last_bar_close_utc.is_some() && cursor.completed_bars == 0))
        {
            return Err(LabError::DataCorrupt(format!(
                "paper source cursor integrity mismatch for {market} {interval:?}"
            )));
        }
        let last_fed = self.evaluator.cross_last_close();
        if stream
            .indicator_ids
            .iter()
            .any(|indicator_id| last_fed.get(indicator_id).copied() != last_close)
        {
            return Err(LabError::DataCorrupt(format!(
                "paper source evaluator/cursor mismatch for {market} {interval:?}"
            )));
        }

        let Some(last_close) = last_close else {
            let Some(last_index) = ordered_prefix.last().copied() else {
                return Ok(None);
            };
            if !coverage.covers(
                market,
                interval,
                stream.rows_by_close[last_index].bar.candle.close_time_utc,
                expected,
            ) {
                return Ok(None);
            }
            let mut contiguous_start = ordered_prefix.len() - 1;
            while contiguous_start > 0 {
                let previous = &stream.rows_by_close[ordered_prefix[contiguous_start - 1]].bar;
                let current = &stream.rows_by_close[ordered_prefix[contiguous_start]].bar;
                if coverage.covers(
                    market,
                    interval,
                    previous.candle.close_time_utc,
                    current.candle.open_time_utc,
                ) {
                    contiguous_start -= 1;
                } else {
                    break;
                }
            }
            let suffix = &ordered_prefix[contiguous_start..];
            if suffix.len() < required_bars {
                return Ok(None);
            }
            let bars = suffix[suffix.len() - required_bars..]
                .iter()
                .map(|row_index| stream.planned_row(*row_index))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Some(PlannedPaperSourceFeed {
                market: market.clone(),
                interval,
                bars,
            }));
        };

        if last_close > expected {
            return Err(LabError::DataCorrupt(format!(
                "paper source cursor for {market} {interval:?} is ahead of completed boundary {expected}"
            )));
        }
        if let Some(cursor) = cursor {
            let cursor_position = ordered_prefix.partition_point(|row_index| {
                stream.rows_by_close[*row_index].bar.candle.close_time_utc < last_close
            });
            if let Some(row_index) = ordered_prefix.get(cursor_position)
                && stream.rows_by_close[*row_index].bar.candle.close_time_utc == last_close
            {
                let digest = stream.rows_by_close[*row_index]
                    .digest
                    .as_ref()
                    .ok_or_else(|| {
                        LabError::Internal("validated paper source digest missing".into())
                    })?;
                if Some(digest) != cursor.last_bar_digest.as_ref() {
                    return Err(LabError::InputHashMismatch(format!(
                        "paper source row conflicts with persisted {market} {interval:?} cursor"
                    )));
                }
            }
        }

        let mut expected_open = last_close;
        let successor_start = ordered_prefix.partition_point(|row_index| {
            stream.rows_by_close[*row_index].bar.candle.close_time_utc <= last_close
        });
        let mut successors = Vec::with_capacity(ordered_prefix.len() - successor_start);
        for row_index in &ordered_prefix[successor_start..] {
            let source_row = &stream.rows_by_close[*row_index];
            let bar = source_row.bar;
            if bar.candle.close_time_utc > expected {
                return Err(LabError::DataCorrupt(format!(
                    "paper source row for {market} {interval:?} exceeds completed boundary {expected}"
                )));
            }
            if !coverage.covers(market, interval, expected_open, bar.candle.open_time_utc) {
                return Err(LabError::DataGap(format!(
                    "paper source gap for {market} {interval:?} after {expected_open}"
                )));
            }
            expected_open = bar.candle.close_time_utc;
            successors.push(stream.planned_row(*row_index)?);
        }
        if !coverage.covers(market, interval, expected_open, expected) {
            // There is no later eligible observed row beyond this edge. An
            // asynchronous source publication may still provide the suffix.
            // Interior holes before observed successors were rejected above.
            return Ok(None);
        }
        Ok(Some(PlannedPaperSourceFeed {
            market: market.clone(),
            interval,
            bars: successors,
        }))
    }
}
