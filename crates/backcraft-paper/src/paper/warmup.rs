//! Pre-start warm-up: seeding decision and source history before the first
//! decision, and the gap that keeps a session waiting until it is complete.

use backcraft_contracts::{CandleObservation, LabError, UtcTimestamp};
use backcraft_engine::strategy::PositionView;

use super::{
    PaperMarketCheckpoint, PaperSourceBars, PreStartWarmupGap, PreparedPaperSourceFrame,
    usable_before_start,
};

impl PaperMarketCheckpoint {
    /// Feed a contiguous pre-start seed ending at the immediately preceding completed boundary
    /// without creating pre-start signals, orders, fills, or marks. An incomplete or stale seed
    /// remains untouched so a later owner-published poll can supply the missing history.
    ///
    /// # Errors
    /// Returns an error if warmup bars violate causal ordering.
    pub fn warm_up_pre_start(
        &mut self,
        decision_bars: &[CandleObservation],
        source_bars: &PaperSourceBars,
        started_at: UtcTimestamp,
    ) -> Result<(), LabError> {
        if self.last_finalized_candle_at.is_some() || self.evaluator.completed_bars_seen() > 0 {
            return Ok(());
        }
        let max_pre_start = (self.warmup_required_bars as usize).saturating_sub(1);
        if max_pre_start == 0 {
            // Decision indicators need no pre-start bars, but cross-interval
            // indicators still need their own completed source history. Seed
            // those streams without observing a decision candle or emitting
            // any pre-start economic effects.
            let mut source_frame = PreparedPaperSourceFrame::new(&self.evaluator, source_bars);
            let _ = self.feed_sources_until_prepared(&mut source_frame, started_at)?;
            return Ok(());
        }
        let eligible = decision_bars
            .iter()
            .filter(|bar| usable_before_start(bar, started_at))
            .collect::<Vec<_>>();
        if eligible.is_empty() {
            return Ok(());
        }
        let mut contiguous_start = eligible.len() - 1;
        while contiguous_start > 0 {
            let prev = eligible[contiguous_start - 1];
            let curr = eligible[contiguous_start];
            if prev.candle.close_time_utc == curr.candle.open_time_utc {
                contiguous_start -= 1;
            } else {
                break;
            }
        }
        let contiguous = &eligible[contiguous_start..];
        let expected_last_close = backcraft_engine::scheduling::latest_completed_boundary(
            started_at,
            self.plan.spec.decision_interval,
        )?;
        if contiguous.len() < max_pre_start
            || contiguous
                .last()
                .is_none_or(|bar| bar.candle.close_time_utc != expected_last_close)
        {
            return Ok(());
        }
        let warmup_slice = &contiguous[contiguous.len() - max_pre_start..];
        let cash = PositionView::cash()?;
        let mut source_frame = PreparedPaperSourceFrame::new(&self.evaluator, source_bars);
        for bar in warmup_slice {
            if !self.feed_sources_until_prepared(&mut source_frame, bar.candle.close_time_utc)? {
                return Ok(());
            }
            self.evaluator.observe_with_provider_coverage(
                bar,
                cash,
                &source_frame.provider_coverage,
            )?;
        }
        let seen = u32::try_from(self.evaluator.completed_bars_seen()).unwrap_or(u32::MAX);
        self.warmup_completed_bars = seen.min(self.warmup_required_bars);
        Ok(())
    }

    /// The first cross-interval source stream without enough pre-start history,
    /// as a warm-up gap. A cursor must lie between the latest source boundary
    /// available to the last completed decision bar and the latest boundary
    /// available at session start. This admits finer source streams that warm
    /// only through the decision boundary while still rejecting future or stale
    /// cursors.
    fn pre_start_source_gap(
        &self,
        started_at: UtcTimestamp,
    ) -> Result<Option<PreStartWarmupGap>, LabError> {
        let decision_boundary = backcraft_engine::scheduling::latest_completed_boundary(
            started_at,
            self.plan.spec.decision_interval,
        )?;
        for stream in self.source_streams() {
            let earliest_causal_close = backcraft_engine::scheduling::latest_completed_boundary(
                decision_boundary,
                stream.interval,
            )?;
            let latest_available_close = backcraft_engine::scheduling::latest_completed_boundary(
                started_at,
                stream.interval,
            )?;
            let required_bars = u64::try_from(stream.required_bars)
                .map_err(|_| LabError::ResourceLimit("source warmup count overflow".into()))?;
            let gap = PreStartWarmupGap::SourceHistory {
                interval: stream.interval,
                required: required_bars,
                warmed: stream.cursor.map_or(0, |cursor| cursor.completed_bars),
            };
            let Some(cursor) = stream.cursor else {
                return Ok(Some(gap));
            };
            if cursor.last_bar_close_utc.is_none_or(|last_close| {
                last_close < earliest_causal_close || last_close > latest_available_close
            }) || cursor.completed_bars < required_bars
            {
                return Ok(Some(gap));
            }
        }
        Ok(None)
    }

    /// Pre-start warm-up a checkpoint still lacks before its first decision, or `None` once it
    /// may decide. A session waits while this returns a gap; the shadow replay applies the same
    /// test to its candidate.
    ///
    /// # Errors
    /// Propagates source-boundary calculation errors.
    pub fn pre_start_warmup_gap(
        &self,
        started_at: UtcTimestamp,
    ) -> Result<Option<PreStartWarmupGap>, LabError> {
        if self.last_finalized_candle_at.is_some() {
            return Ok(None);
        }
        let required = self.warmup_required_bars.saturating_sub(1);
        if self.warmup_completed_bars < required {
            return Ok(Some(PreStartWarmupGap::DecisionBars {
                interval: self.plan.spec.decision_interval,
                required,
                warmed: self.warmup_completed_bars,
            }));
        }
        self.pre_start_source_gap(started_at)
    }
}
