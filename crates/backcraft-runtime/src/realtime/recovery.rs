//! Provider-gap recovery and bounded backfill: durable absence spans, staged
//! page merges, recovery-cursor context and the accepted-anchor decisions that
//! bound one recovery scan.

use super::{
    PublicFeedErrorCategory, PublicMarketFeed, PublicMarketSubscription,
    awaiting_provider_absence_confirmation,
};
use crate::contracts::{
    CandleInterval, CandleObservation, LabError, MarketId, ProviderAbsenceAnchor,
    ProviderAbsenceSpan, ProviderFeedRecoveryProgress, RawObjectRef, UtcTimestamp,
};
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_storage::storage::{PersistedProviderRecoveryPage, ProviderFeedRecoveryCursor};
use std::collections::BTreeMap;

/// One fetched provider page staged for recovery merge and coverage checks.
pub(super) struct ProviderRecoveryPage<'a> {
    pub(super) subscription: &'a PublicMarketSubscription,
    pub(super) raw: &'a RawObjectRef,
    pub(super) observations: &'a [CandleObservation],
    pub(super) cursor_before: Option<ProviderFeedRecoveryCursor>,
    pub(super) seed_anchor: Option<ProviderAbsenceAnchor>,
    pub(super) requested_to: Option<UtcTimestamp>,
    pub(super) target_count: u32,
}

impl PublicMarketFeed {
    pub(super) async fn prepare_provider_observations(
        &self,
        page: ProviderRecoveryPage<'_>,
    ) -> Result<
        (
            Vec<CandleObservation>,
            Vec<ProviderAbsenceSpan>,
            ProviderFeedRecoveryProgress,
        ),
        LabError,
    > {
        let result = self.prepare_provider_observations_inner(&page).await;
        if let Err(error) = &result
            && !matches!(error, LabError::BlockedEvidence(_))
        {
            self.mark_rest_failure(page.subscription, PublicFeedErrorCategory::Recovery, false)?;
        }
        result
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one recovery transition separates unfinished backfill from confirmed rolling-window refresh before publishing coverage"
    )]
    async fn prepare_provider_observations_inner(
        &self,
        page: &ProviderRecoveryPage<'_>,
    ) -> Result<
        (
            Vec<CandleObservation>,
            Vec<ProviderAbsenceSpan>,
            ProviderFeedRecoveryProgress,
        ),
        LabError,
    > {
        let subscription = page.subscription;
        let raw = page.raw;
        let page_observations = page.observations;
        let cursor_before = &page.cursor_before;
        let seed_anchor = &page.seed_anchor;
        let requested_to = page.requested_to;
        // One market/timeframe owns its admitted scan. Another consumer's
        // smaller output limit cannot replace that in-progress scan identity.
        let target_count = cursor_before
            .as_ref()
            .filter(|cursor| !cursor.is_complete())
            .map_or(page.target_count, |cursor| cursor.target_count);
        let (page_spans, pending_absence) = self
            .observe_and_load_provider_spans(subscription, raw, page_observations)
            .await?;
        let cursor_was_complete = cursor_before
            .as_ref()
            .is_some_and(ProviderFeedRecoveryCursor::is_complete);
        let previously_confirmed_tip = cursor_before
            .as_ref()
            .and_then(|cursor| cursor.last_recovered_tip.as_ref());
        let seed_covers_prior_tip = seed_anchor.as_ref().is_some_and(|required| {
            previously_confirmed_tip
                .is_none_or(|watermark| watermark.open_time_utc >= required.open_time_utc)
        });
        let mut source_window_repair = if cursor_was_complete
            && seed_covers_prior_tip
            && !self.with_cache(|cache| Ok(cache.is_bootstrapped(subscription)))?
        {
            let market = subscription.market.clone();
            let interval = subscription.interval;
            let started_at = cursor_before
                .as_ref()
                .map(|cursor| cursor.started_at_utc)
                .ok_or_else(|| LabError::Internal("complete source cursor vanished".into()))?;
            let as_of = UtcTimestamp::now();
            self.database
                .call("repair_cold_public_feed_source_window", move |store| {
                    store.repair_provider_feed_recovery_window(&market, interval, started_at, as_of)
                })
                .await?
        } else {
            None
        };
        let missing_history_anchor = if cursor_was_complete
            && !self.with_cache(|cache| Ok(cache.is_bootstrapped(subscription)))?
            && let (Some(accepted), Some(watermark)) = (seed_anchor, previously_confirmed_tip)
        {
            let market = subscription.market.clone();
            let interval = subscription.interval;
            let accepted = accepted.clone();
            let watermark = watermark.clone();
            let needs_backfill = self
                .database
                .call("check_cold_consumer_source_history", move |store| {
                    store.provider_feed_history_needs_backfill(
                        &market, interval, &accepted, &watermark,
                    )
                })
                .await?;
            needs_backfill.then(|| seed_anchor.clone()).flatten()
        } else {
            None
        };
        let tip_aged_out = cursor_was_complete
            && previously_confirmed_tip
                .is_some_and(|anchor| !page_contains_anchor(page_observations, anchor));
        let should_record = cursor_before.is_none()
            || !cursor_was_complete
            || pending_absence
            || tip_aged_out
            || missing_history_anchor.is_some();

        let mut cursor = cursor_before.clone();
        if should_record {
            let current_seed = missing_history_anchor.or_else(|| {
                let required = seed_anchor.as_ref()?;
                cursor
                    .as_ref()
                    .filter(|_| cursor_was_complete)
                    .and_then(|cursor| {
                        cursor
                            .last_recovered_tip
                            .clone()
                            .or_else(|| cursor.progress.accepted_anchor.clone())
                    })
                    .filter(|watermark| watermark.open_time_utc >= required.open_time_utc)
                    .or_else(|| Some(required.clone()))
            });
            let market = subscription.market.clone();
            let interval = subscription.interval;
            let raw = raw.clone();
            let observations = page_observations.to_vec();
            let as_of = UtcTimestamp::now();
            cursor = Some(
                self.database
                    .call("advance_public_feed_recovery_page", move |store| {
                        store.record_provider_feed_recovery_page(PersistedProviderRecoveryPage {
                            raw,
                            market,
                            interval,
                            requested_to,
                            seed_anchor: current_seed,
                            target_count,
                            observations,
                            pending_absence_confirmation: pending_absence,
                            as_of_utc: as_of,
                        })
                    })
                    .await?,
            );
        }

        let Some(cursor) = cursor else {
            return Err(LabError::Internal(
                "public-feed recovery cursor was not initialized".into(),
            ));
        };
        if !cursor.is_complete() {
            self.with_cache(|cache| {
                cache.set_provider_recovery_evidence(
                    subscription,
                    page_spans,
                    Some(cursor.progress.clone()),
                )
            })?;
            self.mark_recovery(subscription, PublicFeedErrorCategory::Recovery, false)?;
            return Err(if cursor.progress.pending_absence_confirmation {
                awaiting_provider_absence_confirmation(&subscription.market, subscription.interval)
            } else {
                awaiting_provider_backfill(&subscription.market, subscription.interval)
            });
        }

        let observations =
            if cursor_was_complete && !should_record && previously_confirmed_tip.is_some() {
                if let Some(repaired_window) = source_window_repair.take() {
                    merge_recovery_observations(repaired_window, page_observations)?
                } else {
                    // Bootstrap pages stay archived instead of being appended to every
                    // rolling refresh when their source rows are already canonical.
                    page_observations.to_vec()
                }
            } else {
                let market = subscription.market.clone();
                let interval = subscription.interval;
                let started_at = cursor.started_at_utc;
                let staged = self
                    .database
                    .call("read_public_feed_recovery_pages", move |store| {
                        store.provider_feed_recovery_observations(&market, interval, started_at)
                    })
                    .await?;
                let current_window = if cursor_was_complete && !should_record {
                    merge_recovery_observations(staged, page_observations)?
                } else {
                    staged
                };
                if let Some(repaired_window) = source_window_repair.take() {
                    merge_recovery_observations(repaired_window, &current_window)?
                } else {
                    current_window
                }
            };
        let spans =
            load_provider_spans_for_observations(&self.database, subscription, &observations)
                .await?;
        Ok((observations, spans, cursor.progress))
    }

    async fn observe_and_load_provider_spans(
        &self,
        subscription: &PublicMarketSubscription,
        raw: &RawObjectRef,
        observations: &[CandleObservation],
    ) -> Result<(Vec<crate::contracts::ProviderAbsenceSpan>, bool), LabError> {
        let market = subscription.market.clone();
        let interval = subscription.interval;
        let raw_for_observation = raw.clone();
        let rows_for_observation = observations.to_vec();
        let as_of = UtcTimestamp::now();
        let outcome = self
            .database
            .call("observe_public_provider_page", move |store| {
                store.observe_provider_absence_snapshot(
                    &raw_for_observation,
                    &market,
                    interval,
                    &rows_for_observation,
                    as_of,
                )
            })
            .await?;
        let Some(first) = observations.first() else {
            return Ok((Vec::new(), outcome.pending_confirmation));
        };
        let Some(last) = observations.last() else {
            return Ok((Vec::new(), outcome.pending_confirmation));
        };
        let market = subscription.market.clone();
        let start = first.candle.open_time_utc;
        let end = last.candle.close_time_utc;
        let spans = self
            .database
            .call("load_confirmed_public_provider_spans", move |store| {
                store.load_provider_absence_spans(&market, interval, start, end)
            })
            .await?;
        if outcome
            .confirmed_spans
            .iter()
            .any(|confirmed| !spans.iter().any(|span| span.proof_id == confirmed.proof_id))
        {
            return Err(LabError::DataCorrupt(
                "confirmed provider-absence proof was not visible in durable readback".into(),
            ));
        }
        Ok((spans, outcome.pending_confirmation))
    }

    pub(super) async fn provider_recovery_context(
        &self,
        subscription: &PublicMarketSubscription,
    ) -> Result<
        (
            Option<ProviderFeedRecoveryCursor>,
            Option<ProviderAbsenceAnchor>,
            Option<UtcTimestamp>,
            Option<CandleObservation>,
        ),
        LabError,
    > {
        let cached_anchor = self.with_cache(|cache| Ok(cache.accepted_anchor(subscription)))?;
        let market_for_cursor = subscription.market.clone();
        let interval = subscription.interval;
        let (cursor, consumer_boundary) = self
            .database
            .call("load_public_feed_recovery_context", move |store| {
                Ok((
                    store.provider_feed_recovery_cursor(&market_for_cursor, interval)?,
                    store.active_feed_consumer_boundary(&market_for_cursor, interval)?,
                ))
            })
            .await?;
        if !matches!(
            consumer_boundary,
            backcraft_storage::storage::ActiveFeedConsumerBoundary::NoActiveConsumers
        ) {
            return self
                .active_consumer_recovery_context(
                    subscription,
                    cursor,
                    consumer_boundary,
                    cached_anchor,
                )
                .await;
        }
        if let Some(cursor) = cursor.as_ref() {
            self.restore_distinct_source_watermark(subscription, cursor)
                .await?;
        }
        if let Some(cursor) = cursor.as_ref()
            && !cursor.is_complete()
        {
            let anchor = cursor_backfill_anchor(cursor);
            let accepted_pin = self
                .load_provider_anchor_observation(subscription, anchor.as_ref())
                .await?;
            return Ok((
                Some(cursor.clone()),
                anchor,
                cursor.progress.next_page_to_utc,
                accepted_pin,
            ));
        }
        if let Some(completed) = cursor.as_ref() {
            let anchor = completed_provider_backfill_anchor(completed, cached_anchor)?;
            let accepted_pin = self
                .load_provider_anchor_observation(subscription, anchor.as_ref())
                .await?;
            return Ok((cursor, anchor, None, accepted_pin));
        }
        Ok((None, cached_anchor, None, None))
    }

    async fn active_consumer_recovery_context(
        &self,
        subscription: &PublicMarketSubscription,
        cursor: Option<ProviderFeedRecoveryCursor>,
        consumer_boundary: backcraft_storage::storage::ActiveFeedConsumerBoundary,
        cached_anchor: Option<ProviderAbsenceAnchor>,
    ) -> Result<
        (
            Option<ProviderFeedRecoveryCursor>,
            Option<ProviderAbsenceAnchor>,
            Option<UtcTimestamp>,
            Option<CandleObservation>,
        ),
        LabError,
    > {
        let durable_anchor = match consumer_boundary {
            backcraft_storage::storage::ActiveFeedConsumerBoundary::UnbootstrappedConsumers
                if cached_anchor.is_none() =>
            {
                if let Some(in_progress) = cursor.as_ref()
                    && !in_progress.is_complete()
                    && in_progress.progress.accepted_anchor.is_none()
                {
                    return Ok((
                        Some(in_progress.clone()),
                        None,
                        in_progress.progress.next_page_to_utc,
                        None,
                    ));
                }
                let reusable_cursor = cursor.filter(ProviderFeedRecoveryCursor::is_complete);
                return Ok((reusable_cursor, None, None, None));
            }
            backcraft_storage::storage::ActiveFeedConsumerBoundary::Accepted(anchor) => {
                Some(anchor)
            }
            backcraft_storage::storage::ActiveFeedConsumerBoundary::UnbootstrappedConsumers
            | backcraft_storage::storage::ActiveFeedConsumerBoundary::NoActiveConsumers => None,
        };
        let required_anchor = earliest_provider_anchor(cached_anchor.clone(), durable_anchor)?;
        if let Some(cursor) = cursor.as_ref()
            && cursor.last_recovered_tip.as_ref().is_some_and(|watermark| {
                required_anchor
                    .as_ref()
                    .is_none_or(|required| watermark.open_time_utc >= required.open_time_utc)
            })
        {
            self.restore_distinct_source_watermark(subscription, cursor)
                .await?;
        }
        if let Some(in_progress) = cursor.as_ref()
            && !in_progress.is_complete()
        {
            let orphaned_incomplete =
                in_progress
                    .progress
                    .accepted_anchor
                    .as_ref()
                    .is_some_and(|old| {
                        required_anchor
                            .as_ref()
                            .is_none_or(|required| old.open_time_utc < required.open_time_utc)
                    });
            if !orphaned_incomplete {
                let anchor = cursor_backfill_anchor(in_progress);
                let accepted_pin = self
                    .load_provider_anchor_observation(subscription, anchor.as_ref())
                    .await?;
                return Ok((
                    Some(in_progress.clone()),
                    anchor,
                    in_progress.progress.next_page_to_utc,
                    accepted_pin,
                ));
            }
            let accepted_pin = if required_anchor.as_ref() == cached_anchor.as_ref() {
                None
            } else {
                self.load_provider_anchor_observation(subscription, required_anchor.as_ref())
                    .await?
            };
            return Ok((None, required_anchor, None, accepted_pin));
        }
        if let Some(completed) = cursor.as_ref() {
            let anchor = completed_provider_backfill_anchor(completed, required_anchor)?;
            let accepted_pin = if anchor.as_ref() == cached_anchor.as_ref() {
                None
            } else {
                self.load_provider_anchor_observation(subscription, anchor.as_ref())
                    .await?
            };
            return Ok((Some(completed.clone()), anchor, None, accepted_pin));
        }
        let accepted_pin = if required_anchor.as_ref() == cached_anchor.as_ref() {
            None
        } else {
            self.load_provider_anchor_observation(subscription, required_anchor.as_ref())
                .await?
        };
        Ok((None, required_anchor, None, accepted_pin))
    }

    async fn restore_distinct_source_watermark(
        &self,
        subscription: &PublicMarketSubscription,
        cursor: &ProviderFeedRecoveryCursor,
    ) -> Result<(), LabError> {
        let (Some(consumer), Some(watermark)) = (
            cursor.progress.accepted_anchor.as_ref(),
            cursor.last_recovered_tip.as_ref(),
        ) else {
            return Ok(());
        };
        if consumer == watermark
            || self.with_cache(|cache| Ok(cache.is_bootstrapped(subscription)))?
        {
            return Ok(());
        }
        let observation = self
            .load_provider_anchor_observation(subscription, Some(watermark))
            .await?
            .ok_or_else(|| {
                LabError::DataCorrupt("durable source watermark row is missing".into())
            })?;
        self.with_cache(|cache| cache.seed_source_watermark(subscription, observation))
    }

    async fn load_provider_anchor_observation(
        &self,
        subscription: &PublicMarketSubscription,
        anchor: Option<&ProviderAbsenceAnchor>,
    ) -> Result<Option<CandleObservation>, LabError> {
        let Some(anchor) = anchor else {
            return Ok(None);
        };
        let market = subscription.market.clone();
        let interval = subscription.interval;
        let anchor = anchor.clone();
        self.database
            .call("load_immutable_provider_feed_anchor", move |store| {
                store.provider_feed_accepted_observation(&market, interval, &anchor)
            })
            .await
            .map(Some)
    }

    pub(super) async fn canonical_provider_feed_pins(
        &self,
        subscription: &PublicMarketSubscription,
        observations: &[CandleObservation],
    ) -> Result<Vec<CandleObservation>, LabError> {
        let market = subscription.market.clone();
        let interval = subscription.interval;
        let observations = observations.to_vec();
        self.database
            .call("load_canonical_public_feed_window_rows", move |store| {
                store.canonical_provider_feed_observations(&market, interval, &observations)
            })
            .await
    }

    pub(super) async fn confirm_provider_recovery_window(
        &self,
        subscription: &PublicMarketSubscription,
        observations: &[CandleObservation],
    ) -> Result<(), LabError> {
        let market = subscription.market.clone();
        let interval = subscription.interval;
        let observations = observations.to_vec();
        let as_of = UtcTimestamp::now();
        self.database
            .call("confirm_public_feed_recovery_window", move |store| {
                store.confirm_provider_feed_recovery_window(&market, interval, &observations, as_of)
            })
            .await
    }
}

async fn load_provider_spans_for_observations(
    database: &DatabaseHandle,
    subscription: &PublicMarketSubscription,
    observations: &[CandleObservation],
) -> Result<Vec<ProviderAbsenceSpan>, LabError> {
    let (Some(first), Some(last)) = (observations.first(), observations.last()) else {
        return Ok(Vec::new());
    };
    let market = subscription.market.clone();
    let interval = subscription.interval;
    let start = first.candle.open_time_utc;
    let end = last.candle.close_time_utc;
    database
        .call("load_confirmed_public_provider_spans", move |store| {
            store.load_provider_absence_spans(&market, interval, start, end)
        })
        .await
}

pub(super) fn merge_recovery_observations(
    staged: Vec<CandleObservation>,
    latest: &[CandleObservation],
) -> Result<Vec<CandleObservation>, LabError> {
    let mut rows: BTreeMap<UtcTimestamp, CandleObservation> = BTreeMap::new();
    for observation in staged {
        let open = observation.candle.open_time_utc;
        if let Some(existing) = rows.get_mut(&open) {
            if existing.id != observation.id
                || existing.content_digest != observation.content_digest
                || existing.candle != observation.candle
            {
                return Err(LabError::Conflict(
                    "staged public-feed recovery pages disagree at a completed candle time".into(),
                ));
            }
            for raw_id in observation.raw_object_ids {
                if !existing.raw_object_ids.contains(&raw_id) {
                    existing.raw_object_ids.push(raw_id);
                }
            }
        } else {
            rows.insert(open, observation);
        }
    }
    // The latest raw page is independently validated before it reaches this
    // merge. Let its economics supersede staged response economics at repeated
    // opens; FeedCache then pins accepted rows and records provider revisions.
    for observation in latest {
        let open = observation.candle.open_time_utc;
        if let Some(existing) = rows.get_mut(&open) {
            if existing.id != observation.id
                || existing.content_digest != observation.content_digest
                || existing.candle != observation.candle
            {
                *existing = observation.clone();
            } else {
                for raw_id in &observation.raw_object_ids {
                    if !existing.raw_object_ids.contains(raw_id) {
                        existing.raw_object_ids.push(raw_id.clone());
                    }
                }
            }
        } else {
            rows.insert(open, observation.clone());
        }
        if rows.len()
            > usize::try_from(backcraft_storage::storage::MAX_PROVIDER_RECOVERY_ROWS)
                .unwrap_or(usize::MAX)
        {
            return Err(LabError::ResourceLimit(
                "public-feed merged recovery row limit".into(),
            ));
        }
    }
    Ok(rows.into_values().collect())
}

fn page_contains_anchor(
    observations: &[CandleObservation],
    anchor: &ProviderAbsenceAnchor,
) -> bool {
    observations.iter().any(|observation| {
        observation.candle.open_time_utc == anchor.open_time_utc
            && observation.id == anchor.observation_id
            && observation.content_digest == anchor.content_digest
    })
}

fn earliest_provider_anchor(
    left: Option<ProviderAbsenceAnchor>,
    right: Option<ProviderAbsenceAnchor>,
) -> Result<Option<ProviderAbsenceAnchor>, LabError> {
    match (left, right) {
        (None, anchor) | (anchor, None) => Ok(anchor),
        (Some(left), Some(right)) if left.open_time_utc < right.open_time_utc => Ok(Some(left)),
        (Some(left), Some(right)) if right.open_time_utc < left.open_time_utc => Ok(Some(right)),
        (Some(left), Some(right))
            if left.observation_id == right.observation_id
                && left.content_digest == right.content_digest =>
        {
            Ok(Some(left))
        }
        (Some(_), Some(_)) => Err(LabError::Conflict(
            "feed and paper owners disagree at the same accepted candle boundary".into(),
        )),
    }
}

pub(super) fn cursor_backfill_anchor(
    cursor: &ProviderFeedRecoveryCursor,
) -> Option<ProviderAbsenceAnchor> {
    cursor
        .progress
        .accepted_anchor
        .clone()
        .or_else(|| cursor.last_recovered_tip.clone())
}

fn completed_provider_backfill_anchor(
    cursor: &ProviderFeedRecoveryCursor,
    active_consumer: Option<ProviderAbsenceAnchor>,
) -> Result<Option<ProviderAbsenceAnchor>, LabError> {
    if !cursor.is_complete() {
        return Err(LabError::Conflict(
            "cannot replace an incomplete recovery boundary".into(),
        ));
    }
    // Current checkpoints own the active consumer boundary. A completed epoch's
    // historical seed is not a reason to rescan months of already-consumed data.
    let source = if active_consumer.is_some() {
        cursor
            .last_recovered_tip
            .clone()
            .or_else(|| cursor.progress.accepted_anchor.clone())
    } else {
        cursor_backfill_anchor(cursor)
    };
    if let (Some(source), Some(consumer)) = (source.as_ref(), active_consumer.as_ref()) {
        if source.open_time_utc == consumer.open_time_utc
            && (source.observation_id != consumer.observation_id
                || source.content_digest != consumer.content_digest)
        {
            return Err(LabError::Conflict(
                "feed and paper owners disagree at the same accepted candle boundary".into(),
            ));
        }
        return Ok(Some(consumer.clone()));
    }
    earliest_provider_anchor(source, active_consumer)
}

fn awaiting_provider_backfill(market: &MarketId, interval: CandleInterval) -> LabError {
    LabError::BlockedEvidence(format!(
        "PUBLIC_FEED_BACKFILL_IN_PROGRESS: {} {:?} is advancing one bounded historical page",
        market.code(),
        interval
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_cold_seed_tracks_current_consumers_without_rescanning_old_bootstrap()
    -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let anchor = |at: &str| -> Result<ProviderAbsenceAnchor, LabError> {
            Ok(ProviderAbsenceAnchor {
                observation_id: crate::contracts::ObservationId::from_seed(at),
                open_time_utc: UtcTimestamp::parse_rfc3339(at)?,
                content_digest: crate::contracts::ContentHash::of_bytes(at.as_bytes()),
            })
        };
        let historical = anchor("2025-01-01T00:00:00Z")?;
        let current = anchor("2025-04-01T00:00:00Z")?;
        let watermark = anchor("2025-04-01T00:05:00Z")?;
        let cursor = ProviderFeedRecoveryCursor {
            market: MarketId::parse_upbit("KRW-BTC")?,
            interval: CandleInterval::M5,
            progress: crate::contracts::ProviderFeedRecoveryProgress {
                accepted_anchor: Some(historical.clone()),
                next_page_to_utc: None,
                pages_scanned: 1,
                rows_scanned: 200,
                page_limit: 64,
                row_limit: 12_800,
                pending_absence_confirmation: false,
            },
            target_count: 199,
            started_at_utc: historical.open_time_utc,
            last_recovered_tip: Some(watermark),
        };
        let selected = completed_provider_backfill_anchor(&cursor, Some(current.clone()))?
            .ok_or("missing current consumer boundary")?;
        assert_eq!(selected, current);
        assert_eq!(
            completed_provider_backfill_anchor(&cursor, Some(historical.clone()))?,
            Some(historical.clone())
        );
        assert_eq!(
            completed_provider_backfill_anchor(&cursor, None)?,
            Some(historical.clone())
        );
        let mut incomplete = cursor.clone();
        incomplete.progress.next_page_to_utc = Some(current.open_time_utc);
        assert_eq!(cursor_backfill_anchor(&incomplete), Some(historical));
        assert!(matches!(
            completed_provider_backfill_anchor(&incomplete, Some(current)),
            Err(LabError::Conflict(_))
        ));
        Ok(())
    }
}
