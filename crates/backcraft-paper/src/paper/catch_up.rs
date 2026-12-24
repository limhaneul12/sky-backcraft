//! Paused-bar catch-up: fast-forwards indicator and source state across bars
//! that closed while the session was paused, without retroactive trading.

use backcraft_contracts::{
    CandleObservation, LabError, MarkKind, PaperFreshness, PaperRecoveryCause, UtcTimestamp,
    VerifiedProviderCoverage, observation_digest,
};

use super::{PaperMarketCheckpoint, PaperSourceBars, PaperStepOutcome, PreparedPaperSourceFrame};

enum PausedSourceFeed {
    Ready(bool),
    Recovery(PaperStepOutcome),
}

impl PaperMarketCheckpoint {
    /// Fast-forward indicator and cross-interval state across bars that closed while the
    /// session was `PAUSED` without emitting retroactive signals, orders, or fills.
    /// Marks any held inventory at the latest finalized close.
    ///
    /// # Errors
    /// Propagates bar validation or accounting errors.
    pub fn catch_up_paused_bars(
        &mut self,
        decision_bars: &[CandleObservation],
        source_bars: &PaperSourceBars,
        now_utc: UtcTimestamp,
    ) -> Result<PaperStepOutcome, LabError> {
        self.catch_up_with_provider_coverage(
            decision_bars,
            source_bars,
            now_utc,
            &VerifiedProviderCoverage::empty(),
        )
    }

    /// [`Self::catch_up_paused_bars`] with the provider coverage the caller verified.
    ///
    /// # Errors
    /// Has the failure contract of [`Self::catch_up_paused_bars`].
    pub fn catch_up_with_provider_coverage(
        &mut self,
        decision_bars: &[CandleObservation],
        source_bars: &PaperSourceBars,
        now_utc: UtcTimestamp,
        coverage: &VerifiedProviderCoverage,
    ) -> Result<PaperStepOutcome, LabError> {
        if self.pending.is_some() {
            return Err(LabError::Conflict(
                "paper catch-up requires pending orders to be resolved before advancing history"
                    .into(),
            ));
        }
        let mut staged = self.clone();
        let mut source_frame = PreparedPaperSourceFrame::new(&staged.evaluator, source_bars)
            .with_provider_coverage(coverage);
        let outcome =
            staged.catch_up_paused_bars_in_place(decision_bars, &mut source_frame, now_utc)?;
        if outcome.recovery_required.is_none() && staged.recovery_reason.is_none() {
            *self = staged;
        } else if let Some(reason) = staged.recovery_reason {
            self.recovery_reason = Some(reason);
            self.freshness = PaperFreshness::Offline;
        }
        Ok(outcome)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one ordered state-only candle loop keeps validation, causal observation and checkpoint publication together"
    )]
    fn catch_up_paused_bars_in_place(
        &mut self,
        decision_bars: &[CandleObservation],
        source_frame: &mut PreparedPaperSourceFrame<'_>,
        now_utc: UtcTimestamp,
    ) -> Result<PaperStepOutcome, LabError> {
        if let Some(outcome) = self.observe_previous_paused_bar(source_frame, now_utc)? {
            return Ok(outcome);
        }

        let mut events = Vec::new();
        let mut did_advance = false;
        for bar in decision_bars {
            if !bar.candle.completed || bar.candle.close_time_utc > now_utc {
                continue;
            }
            let bar_digest = observation_digest(&bar.candle)?;
            if bar.content_digest != bar_digest {
                return Err(LabError::InputHashMismatch(
                    "paper candle content digest mismatch".into(),
                ));
            }
            if let Some(last_close) = self.last_finalized_candle_at {
                if bar.candle.close_time_utc < last_close {
                    continue;
                }
                if bar.candle.close_time_utc == last_close {
                    if self.last_finalized_candle_digest.as_ref() == Some(&bar_digest) {
                        continue;
                    }
                    return Ok(self.fail_checkpoint(
                        bar,
                        &bar_digest,
                        now_utc,
                        None,
                        format!(
                            "conflicting bar digest at {} for {}",
                            bar.candle.close_time_utc, self.market
                        ),
                    ));
                }
            }
            if let Some(prior) = &self.prior_execution_bar
                && !source_frame.provider_coverage.covers(
                    &self.market,
                    self.plan.spec.decision_interval,
                    prior.candle.close_time_utc,
                    bar.candle.open_time_utc,
                )
            {
                return Ok(self.fail_checkpoint(
                    bar,
                    &bar_digest,
                    now_utc,
                    Some(PaperRecoveryCause::FeedGap),
                    format!(
                        "paused catch-up bar gap on {} between {} and {}",
                        self.market, prior.candle.close_time_utc, bar.candle.open_time_utc
                    ),
                ));
            }
            let source_ready = match self.feed_sources_for_paused_bar(source_frame, bar, now_utc)? {
                PausedSourceFeed::Ready(ready) => ready,
                PausedSourceFeed::Recovery(outcome) => return Ok(outcome),
            };
            if !source_ready {
                // Retry this actual candle after the source suffix is published.
                // Never consume it without updating the policy's observation state.
                break;
            }
            let marked = self.engine_state.account.value_at(bar.candle.close)?;
            let position = self.engine_state.position_view(
                marked,
                bar,
                self.pending.as_ref(),
                &self.plan,
                bar.candle.close_time_utc,
            )?;
            {
                let _ = self.evaluator.observe_with_provider_coverage(
                    bar,
                    position,
                    &source_frame.provider_coverage,
                )?;
                let seen = u32::try_from(self.evaluator.completed_bars_seen()).unwrap_or(u32::MAX);
                self.warmup_completed_bars = seen.min(self.warmup_required_bars);
            }
            if self.plan.spec.protection.is_some()
                && self.engine_state.account.qty() > rust_decimal::Decimal::ZERO
            {
                self.engine_state
                    .advance_protection_peak_without_trading(bar.candle.high);
            }
            if self.initial_mark.is_some() {
                self.engine_state.push_mark(
                    MarkKind::ExecutionClose,
                    bar.candle.close,
                    bar.id.clone(),
                    self.engine_state.last_target(),
                    bar.candle.close_time_utc,
                )?;
                self.mark_benchmark(bar.candle.close)?;
            }
            self.last_finalized_candle_at = Some(bar.candle.close_time_utc);
            self.last_finalized_candle_digest = Some(bar_digest.clone());
            self.last_source_event_at = Some(now_utc);
            self.last_heartbeat_at = Some(now_utc);
            self.prior_passive_liquidity_bar = self.prior_execution_bar.take();
            self.prior_execution_bar = Some(bar.clone());
            // A paused catch-up observes the candle without producing a
            // retroactive decision.
            self.prior_bar_evaluated = true;
            let event = self.drain_candle_event(bar, bar_digest, now_utc);
            events.push(event);
            did_advance = true;
        }
        self.refresh_freshness(now_utc);
        Ok(PaperStepOutcome {
            preparation: None,
            events,
            did_advance,
            recovery_required: None,
            recovery_cause: None,
        })
    }

    fn observe_previous_paused_bar(
        &mut self,
        source_frame: &mut PreparedPaperSourceFrame<'_>,
        now_utc: UtcTimestamp,
    ) -> Result<Option<PaperStepOutcome>, LabError> {
        if self.prior_bar_evaluated {
            return Ok(None);
        }
        let Some(previous) = self.prior_execution_bar.clone() else {
            return Ok(None);
        };
        let source_ready =
            match self.feed_sources_for_paused_bar(source_frame, &previous, now_utc)? {
                PausedSourceFeed::Ready(ready) => ready,
                PausedSourceFeed::Recovery(outcome) => return Ok(Some(outcome)),
            };
        if !source_ready {
            return Ok(Some(PaperStepOutcome {
                preparation: None,
                events: Vec::new(),
                did_advance: false,
                recovery_required: None,
                recovery_cause: None,
            }));
        }
        {
            let marked = self.engine_state.account.value_at(previous.candle.close)?;
            let position = self.engine_state.position_view(
                marked,
                &previous,
                self.pending.as_ref(),
                &self.plan,
                previous.candle.close_time_utc,
            )?;
            let _ = self.evaluator.observe_with_provider_coverage(
                &previous,
                position,
                &source_frame.provider_coverage,
            )?;
            let seen = u32::try_from(self.evaluator.completed_bars_seen()).unwrap_or(u32::MAX);
            self.warmup_completed_bars = seen.min(self.warmup_required_bars);
        }
        self.prior_bar_evaluated = true;
        Ok(None)
    }

    fn feed_sources_for_paused_bar(
        &mut self,
        source_frame: &mut PreparedPaperSourceFrame<'_>,
        bar: &CandleObservation,
        now_utc: UtcTimestamp,
    ) -> Result<PausedSourceFeed, LabError> {
        match self.feed_sources_until_prepared(source_frame, bar.candle.close_time_utc) {
            Ok(ready) => Ok(PausedSourceFeed::Ready(ready)),
            Err(LabError::DataGap(reason)) => {
                let digest = observation_digest(&bar.candle)?;
                Ok(PausedSourceFeed::Recovery(self.fail_checkpoint(
                    bar,
                    &digest,
                    now_utc,
                    Some(PaperRecoveryCause::FeedGap),
                    format!("DATA_GAP: {reason}"),
                )))
            }
            Err(error) => Err(error),
        }
    }
}
