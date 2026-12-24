//! Feed-driven poll requirements and forward reconciliation of `RUNNING` paper sessions,
//! including verified feed-gap recovery reads.

use super::persistence::compact_aged_session_idle_traces;
use super::{
    BTreeMap, BTreeSet, CandleInterval, CandleObservation, ContentHash, LabError,
    MAX_PAPER_RECOVERY_BARS, MarketId, PaperEventKind, PaperMarketCheckpoint, PaperPollRequirement,
    PaperRecoveryCause, PaperSessionId, PaperSessionState, PaperSessionView, PreStartSourceRows,
    RawObjectRef, Store, UtcTimestamp, decision_preparation, enum_text, insert_event_row,
    insert_observation, insert_raw, load_completed_bars_after, load_completed_bars_up_to,
    load_session_checkpoints, load_session_view, load_source_bars_after,
    mark_session_recovery_required, materialize_candle_event, params, pre_start_decision_rows,
    pre_start_source_requirement, provider_recovery, sql_error, timestamp_ms, u64_to_i64,
    update_session_row, upsert_checkpoint_row, verify_recovery_checkpoint_identity,
};
use backcraft_paper::paper::PreparedPaperSourceFrame;

impl Store {
    /// Return the distinct `(market, interval)` pairs required by all currently `RUNNING`
    /// paper sessions (`PAUSED`, `STOPPED`, and `RECOVERY_REQUIRED` sessions are never polled).
    ///
    /// # Errors
    /// Returns an error if SQLite queries or checkpoint deserialization fail.
    pub fn active_running_paper_polls(&self) -> Result<Vec<PaperPollRequirement>, LabError> {
        let session_ids = self.active_running_paper_session_ids()?;
        Ok(self.active_running_paper_polls_for_ids(&session_ids, &BTreeSet::new()))
    }

    /// Parse every ordered RUNNING SQL identity before checkpoint loading.
    pub(in crate::storage) fn active_running_paper_session_ids(
        &self,
    ) -> Result<Vec<PaperSessionId>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT session_id FROM paper_sessions WHERE state = 'RUNNING' ORDER BY session_id ASC",
            )
            .map_err(sql_error)?;
        let session_ids = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        session_ids.into_iter().map(PaperSessionId::new).collect()
    }

    /// Load tolerant poll requirements for IDs not covered by the strict observer scan.
    pub(in crate::storage) fn active_running_paper_polls_for_ids(
        &self,
        session_ids: &[PaperSessionId],
        strict_loaded_ids: &BTreeSet<PaperSessionId>,
    ) -> Vec<PaperPollRequirement> {
        let mut requirements: BTreeMap<(MarketId, CandleInterval), Option<UtcTimestamp>> =
            BTreeMap::new();
        for session_id in session_ids {
            if strict_loaded_ids.contains(session_id) {
                continue;
            }
            let Ok(checkpoints) = load_session_checkpoints(&self.connection, session_id) else {
                continue;
            };
            for checkpoint in checkpoints {
                merge_poll_cursor(
                    &mut requirements,
                    checkpoint.market.clone(),
                    checkpoint.plan.spec.decision_interval,
                    checkpoint.last_finalized_candle_at,
                );
                merge_source_poll_cursors(&mut requirements, &checkpoint);
            }
        }
        requirements
            .into_iter()
            .map(
                |((market, interval), last_bar_close_utc)| PaperPollRequirement {
                    market,
                    interval,
                    last_bar_close_utc,
                },
            )
            .collect()
    }

    /// Return `(market, interval)` pairs required by `RUNNING` paper sessions whose
    /// latest completed candle boundary at `now` is not yet stored in `candle_observations`.
    ///
    /// # Errors
    /// Returns an error if SQLite queries or boundary calculations fail.
    pub fn due_paper_network_polls(
        &self,
        now: UtcTimestamp,
    ) -> Result<Vec<PaperPollRequirement>, LabError> {
        let active = self.active_running_paper_polls()?;
        let mut due = Vec::new();
        for req in active {
            let Ok(boundary) =
                backcraft_engine::scheduling::latest_completed_boundary(now, req.interval)
            else {
                continue;
            };
            if req.last_bar_close_utc.is_some_and(|last| last >= boundary) {
                continue;
            }
            let interval_str = enum_text(&req.interval)?;
            let max_stored_close: Option<i64> = self
                .connection
                .query_row(
                    "SELECT MAX(close_time_ms) FROM candle_observations \
                     WHERE market = ?1 AND interval = ?2 AND completed = 1 AND close_time_ms <= ?3",
                    params![req.market.code(), interval_str, timestamp_ms(now)],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            if max_stored_close.is_none_or(|stored_ms| stored_ms < timestamp_ms(boundary)) {
                due.push(req);
            }
        }
        Ok(due)
    }

    /// Return exact per-session cursors for an explicit recoverable paper feed-gap resume.
    ///
    /// `None` means the session follows the ordinary lifecycle path. A legacy or unclassified
    /// recovery state is rejected; only a verified `FEED_GAP` checkpoint may request reads.
    ///
    /// # Errors
    /// Rejects stale sequence, non-resumable recovery causes, or invalid frozen checkpoints.
    pub fn paper_recovery_poll_requirements(
        &self,
        session_id: &PaperSessionId,
        expected_sequence: u64,
    ) -> Result<Option<Vec<PaperPollRequirement>>, LabError> {
        let session_view = load_session_view(&self.connection, session_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown paper session: {}", session_id.as_str()))
        })?;
        if session_view.sequence != expected_sequence {
            return Err(LabError::Conflict(format!(
                "paper session sequence conflict for {}: expected {expected_sequence}, current {}",
                session_id.as_str(),
                session_view.sequence
            )));
        }
        if session_view.state != PaperSessionState::RecoveryRequired {
            return Ok(None);
        }
        if session_view.recovery_cause != Some(PaperRecoveryCause::FeedGap) {
            return Err(LabError::Conflict(
                "paper recovery cause is not eligible for feed-gap resume".into(),
            ));
        }

        let checkpoints = load_session_checkpoints(&self.connection, session_id)?;
        verify_recovery_checkpoint_identity(&self.connection, &session_view, &checkpoints)?;
        let stored_revision = self
            .load_policy_revision(&session_view.policy_ref)?
            .ok_or_else(|| {
                LabError::DataCorrupt("frozen paper policy revision is missing".into())
            })?;
        verify_frozen_policy_revision(&session_view, &checkpoints, &stored_revision.snapshot)?;
        Ok(Some(recovery_poll_requirements(&checkpoints)))
    }

    /// List distinct markets belonging to `RUNNING` paper sessions that have
    /// real-time `orderbook_execution` enabled.
    ///
    /// # Errors
    /// Propagates SQLite or corrupt session JSON failures.
    pub fn active_orderbook_paper_markets(&self) -> Result<Vec<MarketId>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT view_json FROM paper_sessions \
                 WHERE state = 'RUNNING' \
                 AND json_extract(view_json, '$.orderbook_execution') IS NOT NULL \
                 ORDER BY created_at_utc ASC, session_id ASC",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let mut unique = BTreeSet::new();
        for view_json in rows {
            let view: PaperSessionView = serde_json::from_str(&view_json)
                .map_err(|error| LabError::DataCorrupt(format!("paper view JSON: {error}")))?;
            for market in view.markets {
                unique.insert(market.market);
            }
        }
        Ok(unique.into_iter().collect())
    }

    /// Persist any newly fetched completed candle batches and reconcile all `RUNNING` paper sessions
    /// forward in causal bar order.
    ///
    /// # Errors
    /// Persists session-local strategy data gaps as `RECOVERY_REQUIRED`. Propagates storage
    /// capacity, SQLite, and other non-data-gap errors.
    pub fn reconcile_running_paper_sessions(
        &mut self,
        fetched_batches: &[(RawObjectRef, Vec<CandleObservation>)],
        now: UtcTimestamp,
    ) -> Result<u32, LabError> {
        self.reconcile_running_paper_sessions_with_orderbooks(
            fetched_batches,
            &BTreeMap::new(),
            now,
        )
    }

    /// Persist any newly fetched completed candle batches and reconcile all `RUNNING` paper sessions
    /// with optional live [`backcraft_contracts::OrderbookSnapshot`] snapshots for sessions configured
    /// with `orderbook_execution`.
    ///
    /// # Errors
    /// Persists session-local strategy data gaps as `RECOVERY_REQUIRED`. Propagates storage
    /// capacity, SQLite, and other non-data-gap errors.
    pub fn reconcile_running_paper_sessions_with_orderbooks(
        &mut self,
        fetched_batches: &[(RawObjectRef, Vec<CandleObservation>)],
        live_orderbooks: &BTreeMap<MarketId, backcraft_contracts::OrderbookSnapshot>,
        now: UtcTimestamp,
    ) -> Result<u32, LabError> {
        if !fetched_batches.is_empty() {
            self.enforce_storage_pressure()?;
            let tx = self.connection.transaction().map_err(sql_error)?;
            for (raw_object, observations) in fetched_batches {
                self.raw.verify(raw_object)?;
                insert_raw(&tx, raw_object)?;
                for obs in observations {
                    if obs.candle.completed && obs.candle.close_time_utc <= now {
                        insert_observation(&tx, obs)?;
                    }
                }
            }
            tx.commit().map_err(sql_error)?;
        }

        let mut statement = self
            .connection
            .prepare(
                "SELECT session_id FROM paper_sessions WHERE state = 'RUNNING' \
                 OR (state = 'RECOVERY_REQUIRED' AND json_extract(view_json, '$.recovery_cause') IN ('FEED_GAP','PROVIDER_GAP')) \
                 ORDER BY created_at_utc ASC, session_id ASC",
            )
            .map_err(sql_error)?;
        let running_ids = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        drop(statement);

        let mut advanced_sessions = 0_u32;
        for session_id_str in running_ids {
            let session_id = PaperSessionId::new(session_id_str)?;
            match self.reconcile_one_running_session(&session_id, live_orderbooks, now) {
                Ok(true) => advanced_sessions = advanced_sessions.saturating_add(1),
                Ok(false) => {}
                Err(LabError::DataGap(reason)) => {
                    let transaction = self.connection.transaction().map_err(sql_error)?;
                    if let Some(session_view) = load_session_view(&transaction, &session_id)?
                        && session_view.state == PaperSessionState::Running
                    {
                        let expected_sequence = session_view.sequence;
                        let recovery_reason = format!("DATA_GAP: {reason}");
                        mark_session_recovery_required(
                            transaction,
                            session_view,
                            expected_sequence,
                            Some(PaperRecoveryCause::FeedGap),
                            &recovery_reason,
                            now,
                        )?;
                        advanced_sessions = advanced_sessions.saturating_add(1);
                    }
                }
                Err(error) => return Err(error),
            }
        }
        Ok(advanced_sessions)
    }

    #[allow(clippy::too_many_lines)]
    fn reconcile_one_running_session(
        &mut self,
        session_id: &PaperSessionId,
        live_orderbooks: &BTreeMap<MarketId, backcraft_contracts::OrderbookSnapshot>,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let Some(mut session_view) = load_session_view(&transaction, session_id)? else {
            return Ok(false);
        };
        let running = session_view.state == PaperSessionState::Running;
        let awaiting_gap_evidence = session_view.state == PaperSessionState::RecoveryRequired
            && matches!(
                session_view.recovery_cause,
                Some(PaperRecoveryCause::FeedGap | PaperRecoveryCause::ProviderGap)
            );
        if !running && !awaiting_gap_evidence {
            return Ok(false);
        }
        let expected_sequence = session_view.sequence;
        let mut checkpoints = match load_session_checkpoints(&transaction, session_id) {
            Ok(cps) => cps,
            Err(err) => {
                mark_session_recovery_required(
                    transaction,
                    session_view,
                    expected_sequence,
                    None,
                    &checkpoint_load_failure_detail(err),
                    now,
                )?;
                return Ok(true);
            }
        };

        let coverage = match provider_recovery::session_coverage(
            &transaction,
            &self.raw,
            &session_view,
            &checkpoints,
            now,
        ) {
            Ok(coverage) => coverage,
            Err(LabError::Conflict(reason)) => {
                let detail = format!("PROVIDER_RECOVERY_PROOF_CONFLICT: {reason}");
                if session_view.state == PaperSessionState::RecoveryRequired
                    && session_view.recovery_detail.as_ref() == Some(&detail)
                {
                    return Ok(false);
                }
                mark_session_recovery_required(
                    transaction,
                    session_view,
                    expected_sequence,
                    Some(PaperRecoveryCause::ProviderGap),
                    &detail,
                    now,
                )?;
                return Ok(true);
            }
            Err(error) => return Err(error),
        };
        if provider_recovery::needs_recovery(&session_view, &checkpoints, &coverage) {
            return provider_recovery::recover(
                transaction,
                session_view,
                checkpoints,
                &coverage,
                now,
            );
        }

        if !running {
            return Ok(false);
        }

        let mut pending_events = Vec::new();
        let mut recovery_reason: Option<String> = None;
        let mut recovery_cause: Option<PaperRecoveryCause> = None;
        let mut warmup_changed = false;

        for checkpoint in &mut checkpoints {
            let decision_interval = checkpoint.plan.spec.decision_interval;
            if checkpoint.last_finalized_candle_at.is_none()
                && checkpoint.warmup_completed_bars < checkpoint.warmup_required_bars
            {
                let decision_rows = pre_start_decision_rows(checkpoint);
                let mut source_rows = Vec::new();
                let mut above_bound = false;
                for stream in checkpoint.source_streams() {
                    match pre_start_source_requirement(
                        checkpoint,
                        &stream.market,
                        stream.interval,
                        stream.required_bars,
                        session_view.started_at,
                    )? {
                        PreStartSourceRows::Load(rows) => {
                            source_rows.push((stream.market, stream.interval, rows));
                        }
                        PreStartSourceRows::AboveBound(reason) => {
                            above_bound = true;
                            warn_above_pre_start_bound_once(
                                session_id,
                                &stream.market,
                                stream.interval,
                                &reason,
                            );
                        }
                    }
                }
                // Start rejects an above-bound stream; only an older binary
                // could have stored one. No load can warm it, so the checkpoint
                // loads nothing and stays as stored, and the pass continues for
                // every other checkpoint and session.
                if !above_bound {
                    let pre_decision = load_completed_bars_up_to(
                        &transaction,
                        &checkpoint.market,
                        decision_interval,
                        None,
                        session_view.started_at,
                        decision_rows,
                    )?;
                    let mut pre_sources = BTreeMap::new();
                    for (market, interval, rows) in source_rows {
                        let bars = load_completed_bars_up_to(
                            &transaction,
                            &market,
                            interval,
                            None,
                            session_view.started_at,
                            decision_rows.max(rows),
                        )?;
                        pre_sources.insert((market, interval), bars);
                    }
                    let before = checkpoint.checkpoint_digest()?;
                    checkpoint.warm_up_pre_start(
                        &pre_decision,
                        &pre_sources,
                        session_view.started_at,
                    )?;
                    if checkpoint.checkpoint_digest()? != before {
                        warmup_changed = true;
                    }
                }
            }

            if let Some(gap) = checkpoint.pre_start_warmup_gap(session_view.started_at)? {
                if matches!(
                    gap,
                    backcraft_paper::paper::PreStartWarmupGap::SourceHistory { .. }
                ) {
                    tracing::debug!(target: crate::storage::log_target::PAPER_STORE,
                        market = %checkpoint.market.code(), sources = ?checkpoint.source_cursors,
                        external_sources = ?checkpoint.external_source_cursors,
                        "paper first decision waiting for causal source warmup");
                }
                checkpoint.refresh_freshness(now);
                continue;
            }

            let after_close = checkpoint
                .last_finalized_candle_at
                .unwrap_or(session_view.started_at);
            let decision_bars = load_completed_bars_after(
                &transaction,
                &checkpoint.market,
                decision_interval,
                after_close,
                now,
                MAX_PAPER_RECOVERY_BARS as usize,
            )?;
            if decision_bars.is_empty() {
                checkpoint.last_heartbeat_at = Some(now);
                checkpoint.refresh_freshness(now);
                continue;
            }
            let source_bars =
                load_source_bars_after(&transaction, checkpoint, session_view.started_at, now)?;

            let mut source_frame =
                PreparedPaperSourceFrame::new(checkpoint.evaluator(), &source_bars)
                    .with_provider_coverage(&coverage);
            let live_book = live_orderbooks.get(&checkpoint.market);
            for bar in &decision_bars {
                let outcome = checkpoint.step_bar_with_prepared_sources_and_orderbook(
                    bar,
                    &mut source_frame,
                    live_book,
                    now,
                )?;
                if let Some(preparation) = outcome.preparation.as_ref()
                    && let Some(event) = decision_preparation::deferred_event(
                        &transaction,
                        session_id,
                        bar,
                        preparation,
                        now,
                    )?
                {
                    pending_events.push(event);
                }
                if !outcome.did_advance
                    && outcome.recovery_required.is_none()
                    && checkpoint
                        .last_finalized_candle_at
                        .is_none_or(|last| bar.candle.close_time_utc > last)
                {
                    break;
                }
                if outcome.did_advance {
                    pending_events.extend(outcome.events);
                }
                if let Some(reason) = outcome.recovery_required {
                    recovery_reason = Some(reason);
                    recovery_cause = outcome.recovery_cause;
                    break;
                }
            }
            if recovery_reason.is_some() {
                break;
            }
        }

        if pending_events.is_empty() && recovery_reason.is_none() && !warmup_changed {
            return Ok(false);
        }

        let checkpoint_progress = warmup_changed
            || recovery_reason.is_some()
            || pending_events
                .iter()
                .any(|event| event.kind != PaperEventKind::DecisionDeferred);

        let mut next_sequence = session_view.sequence;
        let mut materialized_events = Vec::with_capacity(pending_events.len());
        for pending in pending_events {
            next_sequence = next_sequence
                .checked_add(1)
                .ok_or_else(|| LabError::ResourceLimit("paper session sequence overflow".into()))?;
            let event = materialize_candle_event(next_sequence, pending);
            materialized_events.push(event);
        }

        session_view.sequence = next_sequence;
        session_view.event_count = session_view
            .event_count
            .saturating_add(u64::try_from(materialized_events.len()).unwrap_or(0));
        if checkpoint_progress {
            session_view.last_evaluated_at = Some(now);
        }
        if recovery_reason.is_some() {
            session_view.state = PaperSessionState::RecoveryRequired;
            session_view.recovery_cause = recovery_cause;
            session_view.recovery_detail.clone_from(&recovery_reason);
        }

        if checkpoint_progress {
            let mut snapshots = Vec::with_capacity(checkpoints.len());
            for (order, cp) in checkpoints.iter_mut().enumerate() {
                cp.refresh_freshness(now);
                snapshots.push(cp.to_market_snapshot()?);
                upsert_checkpoint_row(&transaction, order, next_sequence, now, cp)?;
            }
            session_view.markets = snapshots;
        } else {
            // Preparation is observable, but a failed source check must not
            // commit its staged evaluator/source cursors or account state.
            transaction
                .execute(
                    "UPDATE paper_market_checkpoints SET sequence=?1 WHERE session_id=?2",
                    params![u64_to_i64(next_sequence)?, session_id.as_str()],
                )
                .map_err(sql_error)?;
        }

        update_session_row(
            &transaction,
            expected_sequence,
            recovery_reason.as_deref(),
            &session_view,
        )?;
        for event in &materialized_events {
            insert_event_row(&transaction, session_id, event, now)?;
        }
        compact_aged_session_idle_traces(
            &transaction,
            session_id,
            expected_sequence,
            next_sequence,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(true)
    }
}

fn merge_poll_cursor(
    map: &mut BTreeMap<(MarketId, CandleInterval), Option<UtcTimestamp>>,
    market: MarketId,
    interval: CandleInterval,
    cursor: Option<UtcTimestamp>,
) {
    map.entry((market, interval))
        .and_modify(|existing| {
            *existing = match (*existing, cursor) {
                (Some(a), Some(b)) => Some(a.min(b)),
                _ => None,
            };
        })
        .or_insert(cursor);
}

/// Source streams of stored sessions this process has already reported as
/// above the pre-start bound. Start rejects such streams, so only sessions an
/// older binary stored can enter: the set never exceeds the above-bound streams
/// stored before the process started.
static REPORTED_ABOVE_PRE_START_BOUND: std::sync::Mutex<
    BTreeSet<(PaperSessionId, MarketId, CandleInterval)>,
> = std::sync::Mutex::new(BTreeSet::new());

/// Warn once per process for a stored stream that can never warm, rather than
/// on every reconcile pass.
fn warn_above_pre_start_bound_once(
    session_id: &PaperSessionId,
    market: &MarketId,
    interval: CandleInterval,
    reason: &str,
) {
    let first = REPORTED_ABOVE_PRE_START_BOUND
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert((session_id.clone(), market.clone(), interval));
    if first {
        tracing::warn!(
            target: crate::storage::log_target::PAPER_STORE,
            session_id = session_id.as_str(),
            market = %market.code(),
            interval = ?interval,
            %reason,
            "paper session can never reach a first decision"
        );
    }
}

/// Merge every policy source stream of one checkpoint, keyed by its own market.
fn merge_source_poll_cursors(
    map: &mut BTreeMap<(MarketId, CandleInterval), Option<UtcTimestamp>>,
    checkpoint: &PaperMarketCheckpoint,
) {
    for stream in checkpoint.source_streams() {
        merge_poll_cursor(
            map,
            stream.market,
            stream.interval,
            stream.cursor.and_then(|cursor| cursor.last_bar_close_utc),
        );
    }
}

pub(super) fn recovery_poll_requirements(
    checkpoints: &[PaperMarketCheckpoint],
) -> Vec<PaperPollRequirement> {
    let mut requirements = BTreeMap::new();
    for checkpoint in checkpoints {
        merge_poll_cursor(
            &mut requirements,
            checkpoint.market.clone(),
            checkpoint.plan.spec.decision_interval,
            checkpoint.last_finalized_candle_at,
        );
        merge_source_poll_cursors(&mut requirements, checkpoint);
    }
    requirements
        .into_iter()
        .map(
            |((market, interval), last_bar_close_utc)| PaperPollRequirement {
                market,
                interval,
                last_bar_close_utc,
            },
        )
        .collect()
}

fn verify_frozen_policy_revision(
    session_view: &PaperSessionView,
    checkpoints: &[PaperMarketCheckpoint],
    stored_revision: &backcraft_contracts::FrozenPolicyRevision,
) -> Result<(), LabError> {
    if stored_revision.reference != session_view.policy_ref
        || ContentHash::of_value(&stored_revision.definition)?
            != session_view.policy_ref.definition_digest
    {
        return Err(LabError::DataCorrupt(
            "stored paper policy revision does not match session reference".into(),
        ));
    }
    for checkpoint in checkpoints {
        let planned_revision = checkpoint
            .plan
            .policy_revisions
            .iter()
            .find(|revision| revision.reference == session_view.policy_ref)
            .ok_or_else(|| {
                LabError::DataCorrupt("paper plan is missing its frozen policy revision".into())
            })?;
        if planned_revision.revision_number != stored_revision.revision_number
            || planned_revision.parent_revision_id != stored_revision.parent_revision_id
            || planned_revision.family != stored_revision.family
            || planned_revision.origin != stored_revision.origin
            || ContentHash::of_value(&planned_revision.definition)?
                != session_view.policy_ref.definition_digest
        {
            return Err(LabError::DataCorrupt(
                "paper recovery frozen policy revision does not match stored revision".into(),
            ));
        }
    }
    Ok(())
}

/// The recovery detail of a session whose checkpoints cannot be loaded: the
/// engine refusal as it stands, anything else as an integrity failure.
fn checkpoint_load_failure_detail(error: LabError) -> String {
    match error {
        LabError::Conflict(refusal) => refusal,
        error => format!("checkpoint integrity failure: {error}"),
    }
}
