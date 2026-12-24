//! Bounded, sequence-fenced saved inputs for PAPER shadow evaluation.

use super::{load_completed_bars_after, sql_error};
use crate::storage::Store;
use backcraft_contracts::{
    CandleInterval, CandleObservation, LabError, ObservationId, PaperEventKind, PaperSessionMode,
    PaperSessionStartRequest, PaperSessionState, PaperShadowRequest, PaperVerificationStatus,
    RawObjectId, RawObjectRef,
};
use backcraft_paper::paper::shadow::{
    PaperShadowContext, PaperShadowReadPlan, PaperShadowSourceObservation,
};
use backcraft_paper::paper::{
    MAX_PAPER_SESSION_VERIFICATION_EVENTS, MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS,
    PaperShadowInput,
};
use rusqlite::OptionalExtension;
use std::collections::{BTreeMap, BTreeSet};

const REVIEW_PAGE_LIMIT: u32 = 100;

impl Store {
    /// Load a verified, sequence-fenced PAPER context before candidate source requirements exist.
    ///
    /// # Errors
    /// Rejects stale session/policy/cutoff identities, unavailable verification, incomplete saved
    /// events, non-running sessions, and event-prefix resource overages.
    #[allow(
        clippy::too_many_lines,
        reason = "one fixed review snapshot binds session sequence, frozen policies, configuration and observed events"
    )]
    pub fn paper_shadow_context(
        &self,
        request: &PaperShadowRequest,
    ) -> Result<PaperShadowContext, LabError> {
        request.validate()?;
        let session = self
            .paper_get_session(&request.session_id, request.cutoff)?
            .session;
        validate_session_fence(&session, request)?;

        let baseline_market = session
            .markets
            .iter()
            .find(|snapshot| snapshot.market == request.market)
            .cloned()
            .ok_or_else(|| {
                LabError::InvalidConfig(format!(
                    "market {} is not part of paper session {}",
                    request.market.code(),
                    request.session_id.as_str()
                ))
            })?;
        if baseline_market.last_finalized_candle_at != Some(request.cutoff) {
            return Err(LabError::Conflict(format!(
                "paper shadow cutoff must equal the selected market's latest finalized close ({:?})",
                baseline_market.last_finalized_candle_at
            )));
        }
        if baseline_market.verification.status != PaperVerificationStatus::Pass {
            return Err(LabError::BlockedEvidence(format!(
                "paper shadow baseline verification is {:?}: {}",
                baseline_market.verification.status, baseline_market.verification.reason
            )));
        }
        if request.cutoff <= session.started_at {
            return Err(LabError::DataGap(
                "paper shadow has no post-start finalized observation".into(),
            ));
        }

        let baseline_policy = self
            .load_policy_revision(&session.policy_ref)?
            .ok_or_else(|| {
                LabError::DataCorrupt("persisted PAPER baseline policy revision is missing".into())
            })?
            .snapshot;
        if baseline_policy.reference != session.policy_ref {
            return Err(LabError::InputHashMismatch(
                "persisted PAPER baseline frozen policy identity mismatch".into(),
            ));
        }
        let candidate_policy = self
            .load_policy_revision(&request.candidate_policy_ref)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!(
                    "candidate policy revision {}:{} is unavailable",
                    request.candidate_policy_ref.policy_id,
                    request.candidate_policy_ref.revision_id
                ))
            })?
            .snapshot;
        if candidate_policy.reference != request.candidate_policy_ref {
            return Err(LabError::InputHashMismatch(
                "candidate frozen policy identity mismatch".into(),
            ));
        }

        let (configuration, baseline_events) = self.load_shadow_event_prefix(request)?;
        if configuration.policy_ref != session.policy_ref
            || configuration.decision_interval != session.decision_interval
            || configuration.execution_resolution != session.execution_resolution
            || configuration.protection != session.protection
        {
            return Err(LabError::DataCorrupt(
                "paper shadow review configuration differs from the session identity".into(),
            ));
        }
        let market_start = configuration
            .markets
            .iter()
            .find(|start| start.market == request.market)
            .ok_or_else(|| {
                LabError::DataCorrupt("paper shadow market configuration is missing".into())
            })?;
        if market_start.initial_cash != baseline_market.initial_cash
            || market_start.costs != baseline_market.costs
            || market_start.market_rules != baseline_market.market_rules
        {
            return Err(LabError::DataCorrupt(
                "paper shadow market configuration differs from its persisted snapshot".into(),
            ));
        }
        validate_event_cutoff(&baseline_events, request)?;

        Ok(PaperShadowContext {
            request: request.clone(),
            session,
            configuration,
            baseline_market,
            baseline_policy,
            candidate_policy,
            baseline_events,
            decision_bars: Vec::new(),
        })
    }

    /// Load only the decision interval and frozen candidate's required source intervals.
    ///
    /// # Errors
    /// Rejects changed snapshot fences, missing source availability witnesses, corrupt observation
    /// identities, and saved-history resource overages.
    pub fn paper_shadow_observations(
        &self,
        plan: PaperShadowReadPlan,
    ) -> Result<PaperShadowInput, LabError> {
        let context = &plan.context;
        self.validate_shadow_snapshot(context)?;
        let decision_bars = load_event_decision_bars(
            &self.connection,
            &context.baseline_events,
            &context.request.market,
            context.session.decision_interval,
            context.request.cutoff,
        )?;
        let mut decision_availability = BTreeMap::new();
        let mut raw_availability = BTreeMap::new();
        for bar in &decision_bars {
            if let Some(available_at) = observation_available_at(
                &self.connection,
                bar,
                &mut raw_availability,
                0,
                &mut BTreeSet::new(),
            )? {
                decision_availability.insert(bar.id.clone(), available_at);
            }
        }
        let reconcile_read_bounds = backcraft_paper::paper::shadow::reconcile_read_bounds(
            &context.baseline_events,
            &decision_availability,
        );
        // A session running the candidate had to be warm when the session's first deciding
        // reconcile read its rows, so a row persisted after that read (a revision or a late
        // backfill) could not have warmed it.
        let warmup_available_by =
            reconcile_read_bounds
                .values()
                .next()
                .copied()
                .ok_or_else(|| {
                    LabError::DataGap("paper shadow has no processed decision event".into())
                })?;
        let source_bars =
            self.load_shadow_source_bars(&plan, &decision_bars, warmup_available_by)?;
        let mut context = plan.context;
        context.decision_bars = decision_bars;
        Ok(PaperShadowInput {
            plan: PaperShadowReadPlan { context, ..plan },
            source_bars,
            reconcile_read_bounds,
        })
    }

    fn validate_shadow_snapshot(&self, context: &PaperShadowContext) -> Result<(), LabError> {
        let latest = self
            .paper_get_session(&context.request.session_id, context.request.cutoff)?
            .session;
        validate_session_fence(&latest, &context.request)?;
        let latest_market = latest
            .markets
            .iter()
            .find(|snapshot| snapshot.market == context.request.market)
            .ok_or_else(|| {
                LabError::DataCorrupt("paper shadow market snapshot disappeared".into())
            })?;
        if latest_market.last_finalized_candle_at != Some(context.request.cutoff)
            || latest_market.verification.status != PaperVerificationStatus::Pass
        {
            return Err(LabError::Conflict(
                "paper shadow baseline cutoff or verification changed during input loading".into(),
            ));
        }
        Ok(())
    }

    fn load_shadow_source_bars(
        &self,
        plan: &PaperShadowReadPlan,
        decision_bars: &[CandleObservation],
        warmup_available_by: backcraft_contracts::UtcTimestamp,
    ) -> Result<BTreeMap<CandleInterval, Vec<PaperShadowSourceObservation>>, LabError> {
        self.load_shadow_source_bars_within(
            plan,
            decision_bars,
            warmup_available_by,
            MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS,
        )
    }

    /// [`Self::load_shadow_source_bars`] under an explicit observation bound.
    #[expect(
        clippy::too_many_lines,
        reason = "one bounded read keeps each causal interval and availability witness in the same SQLite owner turn"
    )]
    fn load_shadow_source_bars_within(
        &self,
        plan: &PaperShadowReadPlan,
        decision_bars: &[CandleObservation],
        warmup_available_by: backcraft_contracts::UtcTimestamp,
        observation_bound: usize,
    ) -> Result<BTreeMap<CandleInterval, Vec<PaperShadowSourceObservation>>, LabError> {
        let context = &plan.context;
        let started_at = context.session.started_at;
        // The rows a session running the candidate loads before start, sized by the session's
        // own functions: decision rows, and for each source stream the larger of those and the
        // stream's seed window ending at the first warm-up decision close.
        let checkpoint = &plan.candidate_checkpoint;
        let decision_rows = super::pre_start_decision_rows(checkpoint);
        let mut warmup_by_interval = BTreeMap::<CandleInterval, usize>::new();
        warmup_by_interval.insert(context.configuration.decision_interval, decision_rows);
        for stream in checkpoint.source_streams() {
            let rows = match super::pre_start_source_requirement(
                checkpoint,
                &stream.market,
                stream.interval,
                stream.required_bars,
                started_at,
            )? {
                super::PreStartSourceRows::Load(rows) => decision_rows.max(rows),
                super::PreStartSourceRows::AboveBound(reason) => {
                    return Err(LabError::ResourceLimit(reason));
                }
            };
            warmup_by_interval
                .entry(stream.interval)
                .and_modify(|current| *current = (*current).max(rows))
                .or_insert(rows);
        }
        let required_warmup = warmup_by_interval
            .values()
            .try_fold(0_usize, |total, count| {
                total.checked_add(*count).ok_or_else(|| {
                    LabError::ResourceLimit("paper shadow warmup count overflow".into())
                })
            })?;
        let required_total = decision_bars
            .len()
            .checked_add(required_warmup)
            .ok_or_else(|| LabError::ResourceLimit("paper shadow input count overflow".into()))?;
        if required_total > observation_bound {
            return Err(LabError::ResourceLimit(
                "paper shadow required decision and warmup observations exceed the verification bound"
                    .into(),
            ));
        }

        let mut source_bars = BTreeMap::new();
        let mut unique_observations = decision_bars
            .iter()
            .map(|bar| bar.id.clone())
            .collect::<BTreeSet<_>>();
        let mut raw_availability =
            BTreeMap::<RawObjectId, backcraft_contracts::UtcTimestamp>::new();
        // Every interval's required warm-up first, in full: the bound check above reserved it,
        // so post-start rows below can only fail the request, never shorten a warm-up.
        for (interval, warmup_bars) in &warmup_by_interval {
            let rows = load_pre_start_rows_available_by(
                &self.connection,
                &mut raw_availability,
                &context.request.market,
                *interval,
                started_at,
                warmup_available_by,
                *warmup_bars,
            )?;
            for source in &rows {
                if !unique_observations.insert(source.observation.id.clone()) {
                    return Err(LabError::DataCorrupt(
                        "duplicate pre-start observation in paper shadow input".into(),
                    ));
                }
            }
            source_bars.insert(*interval, rows);
        }
        for (interval, rows) in &mut source_bars {
            let interval = *interval;
            if interval != context.configuration.decision_interval {
                let remaining = observation_bound.saturating_sub(unique_observations.len());
                let limit = remaining.saturating_add(1);
                let session_rows = load_completed_bars_after(
                    &self.connection,
                    &context.request.market,
                    interval,
                    context.session.started_at,
                    context.request.cutoff,
                    limit,
                )?;
                if session_rows.len() > remaining {
                    return Err(LabError::ResourceLimit(
                        "paper shadow candidate source observations exceed the verification bound"
                            .into(),
                    ));
                }
                for observation in session_rows {
                    if !unique_observations.insert(observation.id.clone()) {
                        return Err(LabError::DataCorrupt(
                            "duplicate saved observation in paper shadow input".into(),
                        ));
                    }
                    let available_at = observation_available_at(
                        &self.connection,
                        &observation,
                        &mut raw_availability,
                        0,
                        &mut BTreeSet::new(),
                    )?
                    .ok_or_else(|| {
                        LabError::BlockedEvidence(format!(
                            "candidate MTF source {} has no persisted availability witness",
                            observation.id
                        ))
                    })?;
                    rows.push(PaperShadowSourceObservation {
                        observation,
                        available_at,
                    });
                }
            }
            rows.sort_by(|left, right| {
                left.observation
                    .candle
                    .close_time_utc
                    .cmp(&right.observation.candle.close_time_utc)
                    .then_with(|| left.observation.id.cmp(&right.observation.id))
            });
        }

        Ok(source_bars)
    }

    fn load_shadow_event_prefix(
        &self,
        request: &PaperShadowRequest,
    ) -> Result<
        (
            PaperSessionStartRequest,
            Vec<backcraft_contracts::PaperSessionEvent>,
        ),
        LabError,
    > {
        let mut after_sequence = None;
        let mut configuration: Option<PaperSessionStartRequest> = None;
        let mut events = Vec::new();
        loop {
            let page = self.paper_review_events(
                &request.session_id,
                after_sequence,
                Some(request.expected_session_sequence),
                REVIEW_PAGE_LIMIT,
            )?;
            if page.as_of_sequence != request.expected_session_sequence
                || page.page.session_id != request.session_id
                || page.page.total_count != request.expected_session_sequence
            {
                return Err(LabError::Conflict(
                    "paper shadow saved review snapshot does not match the sequence fence".into(),
                ));
            }
            if let Some(previous) = &configuration {
                if previous.policy_ref != page.configuration.policy_ref
                    || previous.decision_interval != page.configuration.decision_interval
                    || previous.execution_resolution != page.configuration.execution_resolution
                    || previous.latency_ms != page.configuration.latency_ms
                {
                    return Err(LabError::DataCorrupt(
                        "paper shadow review configuration changed within a fixed prefix".into(),
                    ));
                }
            } else {
                configuration = Some(page.configuration.clone());
            }
            let returned = page.page.items.len();
            if events.len().saturating_add(returned) > MAX_PAPER_SESSION_VERIFICATION_EVENTS {
                return Err(LabError::ResourceLimit(
                    "paper shadow saved event prefix exceeds its bound".into(),
                ));
            }
            events.extend(page.page.items);
            after_sequence = page.page.next_cursor.map(|cursor| cursor.sequence);
            if after_sequence.is_none() {
                break;
            }
        }
        let expected = usize::try_from(request.expected_session_sequence)
            .map_err(|_| LabError::ResourceLimit("paper shadow sequence exceeds usize".into()))?;
        if events.len() != expected {
            return Err(LabError::DataCorrupt(
                "paper shadow saved event prefix is incomplete".into(),
            ));
        }
        let configuration = configuration.ok_or_else(|| {
            LabError::DataCorrupt("paper shadow review configuration is missing".into())
        })?;
        let target_events = events
            .into_iter()
            .filter(|event| event.market.as_ref() == Some(&request.market))
            .collect();
        Ok((configuration, target_events))
    }
}

fn validate_session_fence(
    session: &backcraft_contracts::PaperSessionView,
    request: &PaperShadowRequest,
) -> Result<(), LabError> {
    if session.sequence != request.expected_session_sequence {
        return Err(LabError::Conflict(format!(
            "paper shadow sequence changed: expected {}, found {}",
            request.expected_session_sequence, session.sequence
        )));
    }
    if session.state != PaperSessionState::Running {
        return Err(LabError::Conflict(
            "paper shadow requires a RUNNING persisted PAPER baseline".into(),
        ));
    }
    if session.mode != PaperSessionMode::Simulated {
        return Err(LabError::InvalidConfig(
            "paper shadow baseline must be SIMULATED".into(),
        ));
    }
    if session.policy_ref != request.expected_baseline_policy_ref {
        return Err(LabError::Conflict(
            "paper shadow baseline policy reference changed".into(),
        ));
    }
    if request.expected_session_sequence > MAX_PAPER_SESSION_VERIFICATION_EVENTS as u64 {
        return Err(LabError::ResourceLimit(format!(
            "paper shadow session prefix exceeds {MAX_PAPER_SESSION_VERIFICATION_EVENTS} events"
        )));
    }
    Ok(())
}

fn validate_event_cutoff(
    events: &[backcraft_contracts::PaperSessionEvent],
    request: &PaperShadowRequest,
) -> Result<(), LabError> {
    let decision_events = events
        .iter()
        .filter(|event| event.kind == PaperEventKind::CandleProcessed)
        .collect::<Vec<_>>();
    let mut seen_decisions = BTreeSet::new();
    let mut last_close = None;
    for event in &decision_events {
        let candle = event.candle.as_ref().ok_or_else(|| {
            LabError::DataCorrupt("paper candle event lost its observation reference".into())
        })?;
        if candle.close_time > request.cutoff
            || last_close.is_some_and(|previous| candle.close_time <= previous)
            || !seen_decisions.insert(candle.observation_id.clone())
        {
            return Err(LabError::DataCorrupt(
                "paper shadow decision event order or cutoff is invalid".into(),
            ));
        }
        last_close = Some(candle.close_time);
    }
    if last_close != Some(request.cutoff) {
        return Err(LabError::Conflict(
            "paper shadow cutoff has no matching persisted decision event".into(),
        ));
    }
    Ok(())
}

fn load_event_decision_bars(
    connection: &rusqlite::Connection,
    events: &[backcraft_contracts::PaperSessionEvent],
    market: &backcraft_contracts::MarketId,
    interval: CandleInterval,
    cutoff: backcraft_contracts::UtcTimestamp,
) -> Result<Vec<CandleObservation>, LabError> {
    let mut bars = Vec::new();
    let mut seen = BTreeSet::new();
    let mut last_close = None;
    for event in events {
        if event.kind != PaperEventKind::CandleProcessed {
            continue;
        }
        let candle = event.candle.as_ref().ok_or_else(|| {
            LabError::DataCorrupt("paper candle event lost its observation reference".into())
        })?;
        if candle.interval != interval
            || candle.close_time > cutoff
            || last_close.is_some_and(|previous| candle.close_time <= previous)
            || !seen.insert(candle.observation_id.clone())
        {
            return Err(LabError::DataCorrupt(
                "paper shadow decision event order or cutoff is invalid".into(),
            ));
        }
        let observation =
            load_observation(connection, &candle.observation_id)?.ok_or_else(|| {
                LabError::DataGap(format!(
                    "saved PAPER decision observation {} is unavailable",
                    candle.observation_id
                ))
            })?;
        if !observation.candle.completed
            || observation.candle.market != market.code()
            || observation.candle.interval != candle.interval
            || observation.candle.open_time_utc != candle.open_time
            || observation.candle.close_time_utc != candle.close_time
            || observation.content_digest != candle.content_digest
        {
            return Err(LabError::InputHashMismatch(
                "saved PAPER decision observation does not match its event fence".into(),
            ));
        }
        last_close = Some(candle.close_time);
        bars.push(observation);
    }
    if last_close != Some(cutoff) {
        return Err(LabError::Conflict(
            "paper shadow cutoff has no matching persisted decision event".into(),
        ));
    }
    Ok(bars)
}

/// The latest `limit` completed rows closing at or before `started_at`, among those persisted by
/// `available_by`, in close order: the session's pre-start load (`load_completed_bars_up_to`) as
/// of `available_by`, a time its read provably reached. A slot is eligible by close time; of
/// several revisions of one slot only those persisted by then take part, as for the session.
fn load_pre_start_rows_available_by(
    connection: &rusqlite::Connection,
    raw_availability: &mut BTreeMap<RawObjectId, backcraft_contracts::UtcTimestamp>,
    market: &backcraft_contracts::MarketId,
    interval: CandleInterval,
    started_at: backcraft_contracts::UtcTimestamp,
    available_by: backcraft_contracts::UtcTimestamp,
    limit: usize,
) -> Result<Vec<PaperShadowSourceObservation>, LabError> {
    let mut rows = Vec::new();
    if limit == 0 {
        return Ok(rows);
    }
    let interval_text = super::enum_text(&interval)?;
    let page_size = super::usize_to_i64(limit)?;
    let mut statement = connection
        .prepare(
            "SELECT observation_json FROM candle_observations \
             WHERE market = ?1 AND interval = ?2 AND completed = 1 AND close_time_ms <= ?3 \
             ORDER BY close_time_ms DESC, open_time_ms, rowid LIMIT ?4 OFFSET ?5",
        )
        .map_err(sql_error)?;
    let mut scanned = 0_usize;
    while rows.len() < limit {
        let page = statement
            .query_map(
                rusqlite::params![
                    market.code(),
                    interval_text,
                    super::timestamp_ms(started_at),
                    page_size,
                    super::usize_to_i64(scanned)?,
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let page_len = page.len();
        for json in page {
            let observation: CandleObservation =
                serde_json::from_str(&json).map_err(super::json_error)?;
            let available_at = observation_available_at(
                connection,
                &observation,
                raw_availability,
                0,
                &mut BTreeSet::new(),
            )?
            .ok_or_else(|| {
                LabError::BlockedEvidence(format!(
                    "pre-start shadow source {} has no persisted availability witness",
                    observation.id
                ))
            })?;
            if available_at <= available_by && rows.len() < limit {
                rows.push(PaperShadowSourceObservation {
                    observation,
                    available_at,
                });
            }
        }
        scanned = scanned.saturating_add(page_len);
        if page_len < limit {
            break;
        }
        if scanned > MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS {
            return Err(LabError::ResourceLimit(
                "paper shadow pre-start rows persisted after the warm-up bound exceed the verification bound"
                    .into(),
            ));
        }
    }
    rows.reverse();
    Ok(rows)
}

fn observation_available_at(
    connection: &rusqlite::Connection,
    observation: &CandleObservation,
    raw_availability: &mut BTreeMap<RawObjectId, backcraft_contracts::UtcTimestamp>,
    depth: usize,
    active: &mut BTreeSet<ObservationId>,
) -> Result<Option<backcraft_contracts::UtcTimestamp>, LabError> {
    if depth > 8 || !active.insert(observation.id.clone()) {
        return Err(LabError::DataCorrupt(
            "paper shadow source provenance is cyclic or too deep".into(),
        ));
    }
    let result = if !observation.constituent_ids.is_empty() {
        let mut latest_constituent: Option<backcraft_contracts::UtcTimestamp> = None;
        for constituent_id in &observation.constituent_ids {
            let constituent = load_observation(connection, constituent_id)?.ok_or_else(|| {
                LabError::DataCorrupt(format!(
                    "paper shadow constituent observation {} is missing",
                    constituent_id.as_str()
                ))
            })?;
            let Some(available_at) = observation_available_at(
                connection,
                &constituent,
                raw_availability,
                depth + 1,
                active,
            )?
            else {
                active.remove(&observation.id);
                return Ok(None);
            };
            latest_constituent =
                Some(latest_constituent.map_or(available_at, |current| current.max(available_at)));
        }
        latest_constituent
    } else if !observation.raw_object_ids.is_empty() {
        let mut earliest: Option<backcraft_contracts::UtcTimestamp> = None;
        for raw_id in &observation.raw_object_ids {
            let persisted_at = if let Some(persisted_at) = raw_availability.get(raw_id) {
                *persisted_at
            } else {
                let json = connection
                    .query_row(
                        "SELECT object_json FROM raw_objects WHERE id=?1",
                        [raw_id.as_str()],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(sql_error)?
                    .ok_or_else(|| {
                        LabError::DataCorrupt("paper shadow source raw witness is missing".into())
                    })?;
                let object: RawObjectRef =
                    serde_json::from_str(&json).map_err(super::json_error)?;
                if &object.id != raw_id {
                    return Err(LabError::DataCorrupt(
                        "paper shadow raw witness identity mismatch".into(),
                    ));
                }
                raw_availability.insert(raw_id.clone(), object.persisted_at);
                object.persisted_at
            };
            earliest = Some(earliest.map_or(persisted_at, |current| current.min(persisted_at)));
        }
        earliest
    } else {
        None
    };
    active.remove(&observation.id);
    Ok(result)
}

fn load_observation(
    connection: &rusqlite::Connection,
    observation_id: &ObservationId,
) -> Result<Option<CandleObservation>, LabError> {
    let json = connection
        .query_row(
            "SELECT observation_json FROM candle_observations WHERE id=?1",
            [observation_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    json.map(|json| serde_json::from_str(&json).map_err(super::json_error))
        .transpose()
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod warmup_tests;
