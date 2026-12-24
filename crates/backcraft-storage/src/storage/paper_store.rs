//! SQLite persistence and single-transaction state transitions for persistent paper sessions.

use super::{
    Store, TEMP_SEQUENCE, enum_text, insert_observation, insert_raw, json_error, sql_error,
    timestamp_ms, u64_to_i64, usize_to_i64,
};
use backcraft_contracts::{
    CandleInterval, CandleObservation, ContentHash, ENGINE_VERSION, LabError, MarketId,
    ObservationId, PaperCandleReference, PaperCommandOutcome, PaperControlEvent, PaperEventKind,
    PaperRecoveryCause, PaperSessionCommandAction, PaperSessionCommandResponse, PaperSessionCursor,
    PaperSessionEvent, PaperSessionEventPage, PaperSessionGetResponse, PaperSessionId,
    PaperSessionPage, PaperSessionReceipt, PaperSessionRequestReadback, PaperSessionStartOptions,
    PaperSessionState, PaperSessionView, PaperSessionWrite, PaperVerification,
    PaperVerificationStatus, PolicyId, PolicyRevisionId, PolicyRevisionRef, RawObjectRef,
    RequestId, UtcTimestamp,
};
use backcraft_paper::paper::{
    MAX_PAPER_MARKETS_PER_SESSION, MAX_PAPER_RECOVERY_BARS,
    MAX_PAPER_SESSION_VERIFICATION_EVENT_BYTES, MAX_PAPER_SESSION_VERIFICATION_EVENTS,
    MAX_PAPER_SESSION_VERIFICATION_JSON_BYTES, MAX_PAPER_SESSION_VERIFICATION_OBSERVATION_BYTES,
    MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS, PAPER_CHECKPOINT_SCHEMA_VERSION,
    PaperMarketCheckpoint, PaperSourceBars, PaperStepOutcome, StoredCheckpointRow, StoredEventRow,
    default_start_options, materialize_candle_event, policy_option_from_revision,
    request_payload_digest, verify_paper_session,
};
use rusqlite::{OptionalExtension, Transaction, params, params_from_iter};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

const MAX_SESSION_LIST_LIMIT: u32 = 50;
const MAX_EVENT_LIST_LIMIT: u32 = 100;

mod decision_preparation;
mod persistence;
mod pnl_waveform;
mod provider_recovery;
mod reconcile;
mod review;
mod review_audit;
mod review_counterfactual;
mod review_decision;
mod session_chart;
pub(crate) mod shadow;
mod start;
#[cfg(any(test, feature = "test-support"))]
mod test_support;

use persistence::{
    PAPER_SESSION_EVENT_INSERT_SQL, execute_paper_session_event_row, insert_event_row,
    insert_receipt_row, mark_session_recovery_required, update_session_row, upsert_checkpoint_row,
};
pub use pnl_waveform::{
    LivePnlWaveformSource, PaperPnlWaveformSource, keep_newest_live_fills, live_pnl_waveform,
};
use reconcile::recovery_poll_requirements;
pub use session_chart::{PaperChartWindow, PaperSessionChartSource};
use start::{PreStartSourceRows, pre_start_decision_rows, pre_start_source_requirement};

/// Market/interval polling requirement for an active `RUNNING` paper session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaperPollRequirement {
    pub market: MarketId,
    pub interval: CandleInterval,
    pub last_bar_close_utc: Option<UtcTimestamp>,
}

impl Store {
    /// Return dynamic start options for the persistent paper-session creation form.
    ///
    /// # Errors
    /// Returns an error if stored policies cannot be read or default options fail validation.
    pub fn paper_start_options(&self) -> Result<PaperSessionStartOptions, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT p.policy_id, pr.revision_id, pr.definition_digest \
                 FROM policies p \
                 JOIN policy_revisions pr ON pr.policy_id = p.policy_id \
                 ORDER BY p.policy_id ASC, pr.revision_number DESC",
            )
            .map_err(sql_error)?;
        let refs = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        drop(statement);

        let mut options = Vec::with_capacity(refs.len());
        for (policy_id, revision_id, digest_str) in refs {
            let reference = PolicyRevisionRef {
                policy_id: PolicyId::new(policy_id)?,
                revision_id: PolicyRevisionId::new(revision_id)?,
                definition_digest: ContentHash::try_from(digest_str)?,
            };
            if let Some(revision) = self.load_policy_revision(&reference)? {
                options.push(policy_option_from_revision(&revision.snapshot));
            }
        }
        default_start_options(options)
    }

    /// List persistent paper sessions ordered newest-first.
    ///
    /// # Errors
    /// Rejects invalid pagination parameters or corrupt stored session rows.
    pub fn paper_list_sessions(
        &self,
        after_session_id: Option<&PaperSessionId>,
        limit: u32,
        now: UtcTimestamp,
    ) -> Result<PaperSessionPage, LabError> {
        if !(1..=MAX_SESSION_LIST_LIMIT).contains(&limit) {
            return Err(LabError::InvalidConfig(format!(
                "paper session list limit must be 1..={MAX_SESSION_LIST_LIMIT}"
            )));
        }
        let total_i64: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM paper_sessions", [], |row| row.get(0))
            .map_err(sql_error)?;
        let total_count = u64::try_from(total_i64)
            .map_err(|_| LabError::DataCorrupt("negative paper session count".into()))?;

        let cursor_tuple: Option<(String, String)> = if let Some(after_id) = after_session_id {
            let created: String = self
                .connection
                .query_row(
                    "SELECT created_at_utc FROM paper_sessions WHERE session_id = ?1",
                    [after_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql_error)?
                .ok_or_else(|| {
                    LabError::InvalidConfig(format!(
                        "unknown after_session_id cursor: {}",
                        after_id.as_str()
                    ))
                })?;
            Some((created, after_id.as_str().to_owned()))
        } else {
            None
        };

        let mut statement = self
            .connection
            .prepare(
                "SELECT view_json FROM paper_sessions \
                 WHERE (?1 IS NULL \
                        OR created_at_utc < ?1 \
                        OR (created_at_utc = ?1 AND session_id > ?2)) \
                 ORDER BY created_at_utc DESC, session_id ASC \
                 LIMIT ?3",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![
                    cursor_tuple.as_ref().map(|(created, _)| created.as_str()),
                    cursor_tuple.as_ref().map(|(_, id)| id.as_str()),
                    i64::from(limit) + 1
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql_error)?;

        let limit_usize = usize::try_from(limit)
            .map_err(|_| LabError::ResourceLimit("limit exceeds usize".into()))?;
        let mut raw_views = Vec::new();
        for row in rows {
            raw_views.push(row.map_err(sql_error)?);
        }
        let has_more = raw_views.len() > limit_usize;
        if has_more {
            raw_views.truncate(limit_usize);
        }
        let mut items = Vec::with_capacity(raw_views.len());
        for view_json in raw_views {
            let mut view: PaperSessionView =
                serde_json::from_str(&view_json).map_err(json_error)?;
            refresh_view_freshness(&mut view, now);
            self.project_paper_verification(&mut view)?;
            items.push(view);
        }
        let next_cursor = if has_more {
            items.last().map(|item| PaperSessionCursor {
                session_id: item.session_id.clone(),
            })
        } else {
            None
        };
        let returned_count = u64::try_from(items.len())
            .map_err(|_| LabError::ResourceLimit("returned_count overflow".into()))?;
        Ok(PaperSessionPage {
            items,
            capital_mode: Some(backcraft_contracts::CapitalMode::IndependentModels),
            returned_count,
            total_count,
            next_cursor,
        })
    }

    /// Load one persistent paper session by ID.
    ///
    /// # Errors
    /// Returns an error if the session does not exist or its stored JSON is corrupt.
    pub fn paper_get_session(
        &self,
        session_id: &PaperSessionId,
        now: UtcTimestamp,
    ) -> Result<PaperSessionGetResponse, LabError> {
        let mut session = load_session_view(&self.connection, session_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown paper session: {}", session_id.as_str()))
        })?;
        refresh_view_freshness(&mut session, now);
        self.project_paper_verification(&mut session)?;
        Ok(PaperSessionGetResponse {
            session,
            capital_mode: Some(backcraft_contracts::CapitalMode::IndependentModels),
        })
    }

    /// Derive bounded, read-only accounting/event verification for the public session projection.
    /// The durable `view_json` remains the persisted source; this method only replaces the
    /// response's verification field.
    #[allow(clippy::too_many_lines)]
    fn project_paper_verification(&self, session: &mut PaperSessionView) -> Result<(), LabError> {
        let session_row = self
            .connection
            .query_row(
                "SELECT sequence, event_count FROM paper_sessions WHERE session_id=?1",
                [session.session_id.as_str()],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        let Some(session_row) = session_row else {
            set_failed_paper_verification(session, "SESSION_ROW_MISSING");
            return Ok(());
        };

        let (event_count, event_bytes): (i64, i64) = self
            .connection
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(length(CAST(event_json AS BLOB))), 0) \
                 FROM paper_session_events WHERE session_id=?1",
                [session.session_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;
        let event_count = usize::try_from(event_count)
            .map_err(|_| LabError::DataCorrupt("negative paper event row count".into()))?;
        let event_bytes = usize::try_from(event_bytes)
            .map_err(|_| LabError::DataCorrupt("negative paper event byte count".into()))?;
        if event_count > MAX_PAPER_SESSION_VERIFICATION_EVENTS {
            set_unavailable_paper_verification(session, "EVENT_HISTORY_OVER_20000");
            return Ok(());
        }
        if event_bytes > MAX_PAPER_SESSION_VERIFICATION_EVENT_BYTES {
            set_unavailable_paper_verification(session, "EVENT_JSON_OVER_64MIB");
            return Ok(());
        }
        let event_rows = match load_session_event_rows(&self.connection, &session.session_id) {
            Ok(rows) => rows,
            Err(LabError::DataCorrupt(_)) => {
                set_failed_paper_verification(session, "EVENT_JSON_CORRUPT");
                return Ok(());
            }
            Err(error) => return Err(error),
        };

        let (checkpoint_count, checkpoint_bytes): (i64, i64) = self
            .connection
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(length(CAST(checkpoint_json AS BLOB))), 0) \
                 FROM paper_market_checkpoints WHERE session_id=?1",
                [session.session_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;
        if checkpoint_count < 0 || checkpoint_count > i64::from(MAX_PAPER_MARKETS_PER_SESSION) {
            set_failed_paper_verification(session, "CHECKPOINT_ROW_COUNT");
            return Ok(());
        }
        let checkpoint_bytes = usize::try_from(checkpoint_bytes)
            .map_err(|_| LabError::DataCorrupt("negative paper checkpoint byte count".into()))?;
        if checkpoint_bytes > MAX_PAPER_SESSION_VERIFICATION_EVENT_BYTES
            || event_bytes
                .checked_add(checkpoint_bytes)
                .is_none_or(|total| total > MAX_PAPER_SESSION_VERIFICATION_JSON_BYTES)
        {
            set_unavailable_paper_verification(session, "CHECKPOINT_JSON_OVER_64MIB");
            return Ok(());
        }
        let checkpoint_rows =
            match load_session_checkpoint_rows(&self.connection, &session.session_id, false) {
                Ok(rows) => rows,
                Err(LabError::Conflict(_)) => {
                    set_unavailable_paper_verification(session, "ENGINE_VERSION_CHANGED");
                    return Ok(());
                }
                Err(LabError::DataCorrupt(_)) => {
                    set_failed_paper_verification(session, "CHECKPOINT_ROW_CORRUPT");
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
        let checkpoints = checkpoint_rows
            .iter()
            .map(|(_, _, checkpoint)| checkpoint.clone())
            .collect::<Vec<_>>();
        if let Err(error) =
            verify_recovery_checkpoint_identity(&self.connection, session, &checkpoints)
        {
            if matches!(error, LabError::DataCorrupt(_)) {
                set_failed_paper_verification(session, "FROZEN_CHECKPOINT_IDENTITY");
                return Ok(());
            }
            return Err(error);
        }

        let observation_ids =
            backcraft_paper::paper::verification_observation_ids(&event_rows, &checkpoint_rows);
        if observation_ids.len() > MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS {
            set_unavailable_paper_verification(session, "OBSERVATION_REFERENCES_OVER_40000");
            return Ok(());
        }
        let observations = match load_verification_observations(
            &self.connection,
            &observation_ids,
            event_bytes,
            checkpoint_bytes,
        ) {
            Ok(VerificationObservationLoad::Loaded(rows)) => rows,
            Ok(VerificationObservationLoad::SizeOverflow) => {
                set_unavailable_paper_verification(session, "OBSERVATION_JSON_SIZE_OVERFLOW");
                return Ok(());
            }
            Ok(VerificationObservationLoad::OverLimit) => {
                set_unavailable_paper_verification(session, "OBSERVATION_JSON_OVER_64MIB");
                return Ok(());
            }
            Err(LabError::DataCorrupt(_)) => {
                set_failed_paper_verification(session, "OBSERVATION_JSON_CORRUPT");
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let proof_ids = event_rows
            .iter()
            .filter_map(|row| row.event.provider_recovery.as_ref())
            .flat_map(|meta| meta.proof_ids.iter().cloned())
            .collect::<BTreeSet<_>>();
        let coverage =
            match provider_recovery::named_coverage(&self.connection, &self.raw, &proof_ids) {
                Ok(coverage) => coverage,
                Err(
                    LabError::DataCorrupt(_)
                    | LabError::Conflict(_)
                    | LabError::InputHashMismatch(_),
                ) => {
                    set_failed_paper_verification(session, "PROVIDER_RECOVERY_PROOF_INVALID");
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
        let projected = verify_paper_session(
            session,
            session_row,
            &event_rows,
            &checkpoint_rows,
            &observations,
            &coverage,
        );
        set_paper_verification(session, &projected);
        Ok(())
    }

    /// List ordered session events for a paper session with optional sequence cursor.
    ///
    /// # Errors
    /// Rejects unknown sessions, invalid limits, or corrupt stored events.
    pub fn paper_list_events(
        &self,
        session_id: &PaperSessionId,
        after_sequence: Option<u64>,
        limit: u32,
    ) -> Result<PaperSessionEventPage, LabError> {
        let exists = self
            .connection
            .query_row(
                "SELECT 1 FROM paper_sessions WHERE session_id = ?1",
                [session_id.as_str()],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?;
        if exists.is_none() {
            return Err(LabError::InvalidConfig(format!(
                "unknown paper session: {}",
                session_id.as_str()
            )));
        }
        review::load_event_page(
            &self.connection,
            session_id,
            after_sequence,
            i64::MAX,
            limit,
            // The tool response is capped; a page ends early with a cursor instead.
            backcraft_contracts::MAX_PAPER_REVIEW_EVENT_BYTES,
            review::OversizedEvent::ReturnAlone,
        )
    }

    /// Read back the durable outcome of a prior `paper_session_write` request by `request_id`.
    ///
    /// # Errors
    /// Returns an error if stored receipt or session JSON is corrupt.
    pub fn paper_readback_request(
        &self,
        request_id: &RequestId,
        now: UtcTimestamp,
    ) -> Result<PaperSessionRequestReadback, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT session_id, receipt_json FROM paper_request_receipts WHERE request_id = ?1",
                [request_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        let Some((session_id_str, receipt_json)) = row else {
            return Ok(PaperSessionRequestReadback {
                request_id: request_id.clone(),
                found: false,
                action: None,
                session_id: None,
                receipt: None,
                session: None,
            });
        };
        let receipt: PaperSessionReceipt =
            serde_json::from_str(&receipt_json).map_err(json_error)?;
        let action = receipt.action;
        let session_id = PaperSessionId::new(session_id_str)?;
        let mut session = load_session_view(&self.connection, &session_id)?;
        if let Some(view) = &mut session {
            refresh_view_freshness(view, now);
            self.project_paper_verification(view)?;
        }
        Ok(PaperSessionRequestReadback {
            request_id: request_id.clone(),
            found: true,
            action: Some(action),
            session_id: Some(session_id),
            receipt: Some(receipt),
            session,
        })
    }

    /// Execute a persistent paper-session lifecycle command (`start`, `pause`, `resume`, `stop`)
    /// with request-id idempotency and compare-and-swap sequence validation.
    ///
    /// # Errors
    /// Rejects conflicting request reuse, stale `expected_sequence`, invalid state transitions,
    /// resource limits, or SQLite failures.
    pub fn paper_write(
        &mut self,
        write: &PaperSessionWrite,
        now: UtcTimestamp,
    ) -> Result<PaperSessionCommandResponse, LabError> {
        self.paper_write_with_recovery_context(write, None, &[], now)
    }

    /// Stop every non-`STOPPED` paper session in a single Store owner turn.
    ///
    /// # Errors
    /// Reports invalid persisted IDs/sequences or SQLite errors.
    pub fn stop_all_active_paper_sessions(&mut self, now: UtcTimestamp) -> Result<usize, LabError> {
        let active: Vec<(String, i64)> = {
            let mut stmt = self
                .connection
                .prepare(
                    "SELECT session_id, sequence FROM paper_sessions \
                     WHERE state != 'STOPPED' ORDER BY created_at_utc DESC, session_id ASC",
                )
                .map_err(sql_error)?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?
        };

        let mut stopped_count = 0_usize;
        let nanos = now
            .0
            .timestamp_nanos_opt()
            .unwrap_or_else(|| timestamp_ms(now));
        for (raw_session_id, raw_sequence) in active {
            let session_id = PaperSessionId::new(raw_session_id)?;
            let expected_sequence = u64::try_from(raw_sequence)
                .map_err(|_| LabError::DataCorrupt("negative paper session sequence".into()))?;
            let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let request_id = RequestId::new(format!("desktop-paper-stop-all-{nanos}-{seq}"))?;
            let _ = self.paper_write(
                &PaperSessionWrite::Stop {
                    request_id,
                    session_id,
                    expected_sequence,
                },
                now,
            )?;
            stopped_count = stopped_count.saturating_add(1);
        }
        Ok(stopped_count)
    }

    /// Commit an explicit feed-gap Resume with batches fetched from the public paper feed.
    /// The expected cursors are rechecked inside the same transaction as observation insertion.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn paper_write_for_feed_gap_resume(
        &mut self,
        write: &PaperSessionWrite,
        expected_requirements: &[PaperPollRequirement],
        fetched_batches: &[(RawObjectRef, Vec<CandleObservation>)],
        now: UtcTimestamp,
    ) -> Result<PaperSessionCommandResponse, LabError> {
        if !matches!(write, PaperSessionWrite::Resume { .. }) {
            return Err(LabError::InvalidConfig(
                "feed-gap recovery data is only valid for a paper Resume".into(),
            ));
        }
        self.paper_write_with_recovery_context(
            write,
            Some(expected_requirements),
            fetched_batches,
            now,
        )
    }

    fn paper_write_with_recovery_context(
        &mut self,
        write: &PaperSessionWrite,
        expected_requirements: Option<&[PaperPollRequirement]>,
        fetched_batches: &[(RawObjectRef, Vec<CandleObservation>)],
        now: UtcTimestamp,
    ) -> Result<PaperSessionCommandResponse, LabError> {
        if expected_requirements.is_none() && !fetched_batches.is_empty() {
            return Err(LabError::InvalidConfig(
                "paper recovery batches require verified feed-gap cursors".into(),
            ));
        }
        self.enforce_storage_pressure()?;
        let action = write.action();
        let action_label = enum_text(&action)?;
        let request_id = write.request_id();
        let payload_digest = request_payload_digest(&action_label, request_id, write)?;

        let response = if let Some(response) =
            self.replay_paper_write_if_present(request_id, &action_label, &payload_digest, now)?
        {
            response
        } else {
            match write {
                PaperSessionWrite::Start {
                    request_id,
                    policy_ref,
                    decision_interval,
                    execution_resolution,
                    latency_ms,
                    execution,
                    orderbook_execution,
                    protection,
                    markets,
                } => self.paper_start_session(
                    request_id,
                    &payload_digest,
                    policy_ref,
                    *decision_interval,
                    *execution_resolution,
                    *latency_ms,
                    execution,
                    orderbook_execution.as_ref(),
                    protection.as_ref(),
                    markets,
                    now,
                )?,
                PaperSessionWrite::Pause { .. } | PaperSessionWrite::Stop { .. } => {
                    self.paper_transition_session(write, &payload_digest, None, &[], now)?
                }
                PaperSessionWrite::Resume { .. } => self.paper_transition_session(
                    write,
                    &payload_digest,
                    expected_requirements,
                    fetched_batches,
                    now,
                )?,
            }
        };
        let mut response = response;
        self.project_paper_verification(&mut response.session)?;
        Ok(response)
    }

    fn replay_paper_write_if_present(
        &self,
        request_id: &RequestId,
        action_label: &str,
        payload_digest: &ContentHash,
        now: UtcTimestamp,
    ) -> Result<Option<PaperSessionCommandResponse>, LabError> {
        let Some((existing_action, existing_digest, session_id_str, receipt_json)) = self
            .connection
            .query_row(
                "SELECT action, payload_digest, session_id, receipt_json \
                 FROM paper_request_receipts WHERE request_id = ?1",
                [request_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
        else {
            return Ok(None);
        };
        if existing_action != action_label || existing_digest != payload_digest.as_str() {
            return Err(LabError::Conflict(format!(
                "request_id {} was already used for a different paper_session_write payload",
                request_id.as_str()
            )));
        }
        let mut receipt: PaperSessionReceipt =
            serde_json::from_str(&receipt_json).map_err(json_error)?;
        receipt.outcome = PaperCommandOutcome::Replayed;
        let session_id = PaperSessionId::new(session_id_str)?;
        let mut session = load_session_view(&self.connection, &session_id)?.ok_or_else(|| {
            LabError::DataCorrupt("paper receipt references missing paper session".into())
        })?;
        refresh_view_freshness(&mut session, now);
        Ok(Some(PaperSessionCommandResponse { receipt, session }))
    }

    #[allow(clippy::too_many_lines)]
    fn paper_transition_session(
        &mut self,
        write: &PaperSessionWrite,
        payload_digest: &ContentHash,
        expected_recovery_requirements: Option<&[PaperPollRequirement]>,
        recovery_batches: &[(RawObjectRef, Vec<CandleObservation>)],
        now: UtcTimestamp,
    ) -> Result<PaperSessionCommandResponse, LabError> {
        let request_id = write.request_id();
        let action = write.action();
        let (session_id, expected_sequence) = match write {
            PaperSessionWrite::Pause {
                session_id,
                expected_sequence,
                ..
            }
            | PaperSessionWrite::Resume {
                session_id,
                expected_sequence,
                ..
            }
            | PaperSessionWrite::Stop {
                session_id,
                expected_sequence,
                ..
            } => (session_id, *expected_sequence),
            PaperSessionWrite::Start { .. } => {
                return Err(LabError::InvalidConfig(
                    "paper session Start is not a transition".into(),
                ));
            }
        };
        if action != PaperSessionCommandAction::Resume
            && (expected_recovery_requirements.is_some() || !recovery_batches.is_empty())
        {
            return Err(LabError::InvalidConfig(
                "paper recovery data is only valid for a Resume command".into(),
            ));
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        if let Some((existing_action, existing_digest, receipt_session_id, receipt_json)) =
            transaction
                .query_row(
                    "SELECT action,payload_digest,session_id,receipt_json \
             FROM paper_request_receipts WHERE request_id=?1",
                    [request_id.as_str()],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    },
                )
                .optional()
                .map_err(sql_error)?
        {
            if existing_action != enum_text(&action)? || existing_digest != payload_digest.as_str()
            {
                return Err(LabError::Conflict(format!(
                    "request_id {} was already used for a different paper_session_write payload",
                    request_id.as_str()
                )));
            }
            let mut receipt: PaperSessionReceipt =
                serde_json::from_str(&receipt_json).map_err(json_error)?;
            receipt.outcome = PaperCommandOutcome::Replayed;
            let receipt_session_id = PaperSessionId::new(receipt_session_id)?;
            let mut session =
                load_session_view(&transaction, &receipt_session_id)?.ok_or_else(|| {
                    LabError::DataCorrupt("paper receipt references missing paper session".into())
                })?;
            refresh_view_freshness(&mut session, now);
            return Ok(PaperSessionCommandResponse { receipt, session });
        }
        let mut session_view = load_session_view(&transaction, session_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown paper session: {}", session_id.as_str()))
        })?;
        if session_view.sequence != expected_sequence {
            return Err(LabError::Conflict(format!(
                "paper session sequence conflict for {}: expected {expected_sequence}, current {}",
                session_id.as_str(),
                session_view.sequence
            )));
        }
        let prior_state = session_view.state;
        // Stopping only cancels pending orders and keeps each checkpoint's own
        // engine label, so a session another engine wrote can still be stopped.
        let mut checkpoints = load_session_checkpoint_rows(
            &transaction,
            session_id,
            action == PaperSessionCommandAction::Stop,
        )?
        .into_iter()
        .map(|(_, _, checkpoint)| checkpoint)
        .collect::<Vec<_>>();

        let mut cancelled_order_events = Vec::new();
        let mut recovery_failure: Option<String> = None;
        let mut recovery_cause: Option<PaperRecoveryCause> = None;
        let mut catch_up_events = Vec::new();

        let (resulting_state, event_kind, action_label) = match (action, prior_state) {
            (PaperSessionCommandAction::Pause, PaperSessionState::Running) => {
                for checkpoint in &mut checkpoints {
                    let mut cancelled = checkpoint.cancel_pending_for_lifecycle(now)?;
                    cancelled_order_events.append(&mut cancelled);
                }
                session_view.paused_at = Some(now);
                (PaperSessionState::Paused, PaperEventKind::Pause, "pause")
            }
            (PaperSessionCommandAction::Resume, PaperSessionState::Paused) => {
                if expected_recovery_requirements.is_some() || !recovery_batches.is_empty() {
                    return Err(LabError::Conflict(
                        "feed-gap recovery preflight no longer matches the paused session".into(),
                    ));
                }
                let mut staged_checkpoints = checkpoints.clone();
                for checkpoint in &mut staged_checkpoints {
                    let outcome = catch_up_checkpoint_from_store(
                        &transaction,
                        &session_view,
                        checkpoint,
                        now,
                    )?;
                    if let Some(reason) = outcome.recovery_required {
                        recovery_failure = Some(reason);
                        recovery_cause = outcome.recovery_cause;
                        break;
                    }
                    if let Some(reason) = &checkpoint.recovery_reason {
                        recovery_failure = Some(reason.clone());
                        break;
                    }
                }
                if recovery_failure.is_some() {
                    session_view.recovery_cause = recovery_cause;
                    (
                        PaperSessionState::RecoveryRequired,
                        PaperEventKind::RecoveryRequired,
                        "resume",
                    )
                } else {
                    checkpoints = staged_checkpoints;
                    session_view.paused_at = None;
                    session_view.last_evaluated_at = Some(now);
                    session_view.recovery_cause = None;
                    (PaperSessionState::Running, PaperEventKind::Resume, "resume")
                }
            }
            (PaperSessionCommandAction::Resume, PaperSessionState::RecoveryRequired) => {
                if session_view.recovery_cause != Some(PaperRecoveryCause::FeedGap) {
                    return Err(LabError::Conflict(
                        "paper recovery cause is not eligible for feed-gap resume".into(),
                    ));
                }
                let Some(expected_requirements) = expected_recovery_requirements else {
                    return Err(LabError::Conflict(
                        "feed-gap resume requires bounded public-feed preflight".into(),
                    ));
                };
                verify_recovery_checkpoint_identity(&transaction, &session_view, &checkpoints)?;
                let current_requirements = recovery_poll_requirements(&checkpoints);
                if expected_requirements != current_requirements.as_slice() {
                    return Err(LabError::Conflict(
                        "paper recovery cursors changed after feed preflight".into(),
                    ));
                }
                if expected_requirements.len() != recovery_batches.len() {
                    return Err(LabError::Conflict(
                        "paper recovery batch count does not match requested cursors".into(),
                    ));
                }
                for (requirement, (raw_object, observations)) in
                    expected_requirements.iter().zip(recovery_batches)
                {
                    self.raw.verify(raw_object)?;
                    insert_raw(&transaction, raw_object)?;
                    for observation in observations {
                        if !observation.candle.completed
                            || observation.candle.close_time_utc > now
                            || observation.candle.market != requirement.market.code()
                            || observation.candle.interval != requirement.interval
                            || !observation.raw_object_ids.contains(&raw_object.id)
                        {
                            return Err(LabError::DataCorrupt(
                                "paper recovery observation does not match its fetched source batch"
                                    .into(),
                            ));
                        }
                        insert_observation(&transaction, observation)?;
                    }
                }
                let mut staged_checkpoints = checkpoints.clone();
                for checkpoint in &mut staged_checkpoints {
                    // The typed FEED_GAP gate above is the only authority that permits clearing
                    // this checkpoint-local explanatory text before bounded catch-up.
                    checkpoint.recovery_reason = None;
                }
                let mut staged_catch_up_events = Vec::new();
                for checkpoint in &mut staged_checkpoints {
                    let outcome = catch_up_checkpoint_from_store(
                        &transaction,
                        &session_view,
                        checkpoint,
                        now,
                    )?;
                    if outcome.events.iter().any(|event| {
                        !event.signals.is_empty()
                            || !event.orders.is_empty()
                            || !event.order_events.is_empty()
                            || !event.fills.is_empty()
                            || !event.episodes.is_empty()
                    }) {
                        return Err(LabError::DataCorrupt(
                            "paper feed-gap catch-up attempted a retroactive economic effect"
                                .into(),
                        ));
                    }
                    let failed_reason = outcome.recovery_required;
                    let failed_cause = outcome.recovery_cause;
                    staged_catch_up_events.extend(outcome.events);
                    if let Some(reason) = failed_reason {
                        recovery_failure = Some(reason);
                        recovery_cause = failed_cause;
                        break;
                    }
                    if let Some(reason) = &checkpoint.recovery_reason {
                        recovery_failure = Some(reason.clone());
                        break;
                    }
                }
                if recovery_failure.is_some() {
                    session_view.recovery_cause = recovery_cause;
                    (
                        PaperSessionState::RecoveryRequired,
                        PaperEventKind::RecoveryRequired,
                        "resume",
                    )
                } else {
                    checkpoints = staged_checkpoints;
                    catch_up_events = staged_catch_up_events;
                    session_view.paused_at = None;
                    session_view.last_evaluated_at = Some(now);
                    session_view.recovery_cause = None;
                    (PaperSessionState::Running, PaperEventKind::Resume, "resume")
                }
            }
            (
                PaperSessionCommandAction::Stop,
                PaperSessionState::Running
                | PaperSessionState::Paused
                | PaperSessionState::RecoveryRequired,
            ) => {
                for checkpoint in &mut checkpoints {
                    let mut cancelled = checkpoint.cancel_pending_for_lifecycle(now)?;
                    cancelled_order_events.append(&mut cancelled);
                }
                session_view.stopped_at = Some(now);
                session_view.recovery_cause = None;
                (PaperSessionState::Stopped, PaperEventKind::Stop, "stop")
            }
            _ => {
                return Err(LabError::Conflict(format!(
                    "cannot apply {action:?} to paper session {} in state {prior_state:?}",
                    session_id.as_str()
                )));
            }
        };

        catch_up_events.sort_by(|left, right| {
            left.finalized_at.cmp(&right.finalized_at).then_with(|| {
                left.market
                    .as_ref()
                    .map(MarketId::code)
                    .cmp(&right.market.as_ref().map(MarketId::code))
            })
        });
        let mut next_sequence = session_view.sequence;
        let mut catch_up_records = Vec::with_capacity(catch_up_events.len());
        for pending in catch_up_events {
            next_sequence = next_sequence
                .checked_add(1)
                .ok_or_else(|| LabError::ResourceLimit("paper session sequence overflow".into()))?;
            catch_up_records.push(materialize_candle_event(next_sequence, pending));
        }
        next_sequence = next_sequence
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("paper session sequence overflow".into()))?;
        session_view.sequence = next_sequence;
        session_view.state = resulting_state;
        session_view.recovery_detail.clone_from(&recovery_failure);
        session_view.event_count = session_view
            .event_count
            .saturating_add(u64::try_from(catch_up_records.len()).unwrap_or(u64::MAX))
            .saturating_add(1);

        let mut snapshots = Vec::with_capacity(checkpoints.len());
        for (order, checkpoint) in checkpoints.iter_mut().enumerate() {
            checkpoint.refresh_freshness(now);
            snapshots.push(checkpoint.to_market_snapshot()?);
            upsert_checkpoint_row(&transaction, order, next_sequence, now, checkpoint)?;
        }
        session_view.markets = snapshots;

        let event = PaperSessionEvent {
            preparation: None,
            sequence: next_sequence,
            kind: event_kind,
            market: None,
            candle: None,
            source_event_at: None,
            finalized_at: None,
            provider_recovery: None,
            control: Some(PaperControlEvent {
                action,
                cancelled_pending_orders: cancelled_order_events.clone(),
            }),
            signals: Vec::new(),
            orders: Vec::new(),
            order_events: cancelled_order_events.clone(),
            fills: Vec::new(),
            account_marks: Vec::new(),
            episodes: Vec::new(),
        };
        let receipt = PaperSessionReceipt {
            request_id: request_id.clone(),
            session_id: session_id.clone(),
            action,
            outcome: PaperCommandOutcome::Applied,
            expected_sequence: Some(expected_sequence),
            sequence: next_sequence,
            created_at: now,
            cancelled_pending_orders: cancelled_order_events,
        };

        update_session_row(
            &transaction,
            expected_sequence,
            recovery_failure.as_deref(),
            &session_view,
        )?;
        for catch_up_event in &catch_up_records {
            insert_event_row(&transaction, session_id, catch_up_event, now)?;
        }
        insert_event_row(&transaction, session_id, &event, now)?;
        insert_receipt_row(&transaction, action_label, payload_digest, &receipt)?;
        transaction.commit().map_err(sql_error)?;

        Ok(PaperSessionCommandResponse {
            receipt,
            session: session_view,
        })
    }
}

/// Load completed bars after each policy source stream's cursor from that stream's market.
fn load_source_bars_after(
    connection: &rusqlite::Connection,
    checkpoint: &PaperMarketCheckpoint,
    started_at: UtcTimestamp,
    now: UtcTimestamp,
) -> Result<PaperSourceBars, LabError> {
    let mut source_bars = BTreeMap::new();
    for stream in checkpoint.source_streams() {
        let after_source = stream
            .cursor
            .and_then(|cursor| cursor.last_bar_close_utc)
            .unwrap_or(started_at);
        let bars = load_completed_bars_after(
            connection,
            &stream.market,
            stream.interval,
            after_source,
            now,
            MAX_PAPER_RECOVERY_BARS as usize * 4,
        )?;
        source_bars.insert((stream.market, stream.interval), bars);
    }
    Ok(source_bars)
}

fn catch_up_checkpoint_from_store(
    transaction: &Transaction<'_>,
    session_view: &PaperSessionView,
    checkpoint: &mut PaperMarketCheckpoint,
    now: UtcTimestamp,
) -> Result<PaperStepOutcome, LabError> {
    let after_close = checkpoint
        .last_finalized_candle_at
        .unwrap_or(session_view.started_at);
    let decision_bars = load_completed_bars_after(
        transaction,
        &checkpoint.market,
        checkpoint.plan.spec.decision_interval,
        after_close,
        now,
        MAX_PAPER_RECOVERY_BARS as usize,
    )?;
    let source_bars =
        load_source_bars_after(transaction, checkpoint, session_view.started_at, now)?;
    checkpoint.catch_up_paused_bars(&decision_bars, &source_bars, now)
}

fn verify_recovery_checkpoint_identity(
    connection: &rusqlite::Connection,
    session_view: &PaperSessionView,
    checkpoints: &[PaperMarketCheckpoint],
) -> Result<(), LabError> {
    if checkpoints.len() != session_view.markets.len() {
        return Err(LabError::DataCorrupt(
            "paper recovery checkpoint count does not match session markets".into(),
        ));
    }
    let stored_policy: Option<(String, String)> = connection
        .query_row(
            "SELECT definition_digest, definition_json FROM policy_revisions \
             WHERE policy_id=?1 AND revision_id=?2",
            params![
                session_view.policy_ref.policy_id.as_str(),
                session_view.policy_ref.revision_id.as_str()
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql_error)?;
    let Some((stored_digest, definition_json)) = stored_policy else {
        return Err(LabError::DataCorrupt(
            "stored paper policy revision is missing".into(),
        ));
    };
    let definition: backcraft_contracts::PolicyDefinition =
        serde_json::from_str(&definition_json).map_err(json_error)?;
    if stored_digest != session_view.policy_ref.definition_digest.as_str()
        || ContentHash::of_value(&definition)? != session_view.policy_ref.definition_digest
    {
        return Err(LabError::DataCorrupt(
            "stored paper policy revision is missing or has a changed digest".into(),
        ));
    }

    let mut seen_markets = BTreeSet::new();
    for checkpoint in checkpoints {
        let snapshot = session_view
            .markets
            .iter()
            .find(|snapshot| snapshot.market == checkpoint.market)
            .ok_or_else(|| {
                LabError::DataCorrupt(
                    "paper recovery checkpoint market is absent from session view".into(),
                )
            })?;
        if !seen_markets.insert(checkpoint.market.clone()) {
            return Err(LabError::DataCorrupt(
                "duplicate paper recovery checkpoint market".into(),
            ));
        }
        checkpoint.verify_integrity(
            &session_view.session_id,
            &snapshot.market,
            &session_view.policy_ref,
            snapshot.initial_cash,
        )?;
        if checkpoint.plan.spec.decision_interval != session_view.decision_interval
            || !checkpoint
                .plan
                .spec
                .policy_selections
                .contains(&session_view.policy_ref)
        {
            return Err(LabError::DataCorrupt(
                "paper recovery plan does not match session policy/interval".into(),
            ));
        }
        let planned_revision = checkpoint
            .plan
            .policy_revisions
            .iter()
            .find(|revision| revision.reference == session_view.policy_ref)
            .ok_or_else(|| {
                LabError::DataCorrupt("paper plan is missing its frozen policy revision".into())
            })?;
        if ContentHash::of_value(&planned_revision.definition)?
            != session_view.policy_ref.definition_digest
        {
            return Err(LabError::DataCorrupt(
                "paper recovery plan policy revision digest changed".into(),
            ));
        }
    }
    Ok(())
}

fn refresh_view_freshness(view: &mut PaperSessionView, now: UtcTimestamp) {
    let interval = view.decision_interval.duration();
    for market in &mut view.markets {
        if view.state == PaperSessionState::RecoveryRequired {
            market.freshness = backcraft_contracts::PaperFreshness::Offline;
            continue;
        }
        let Some(last_close) = market.last_finalized_candle_at else {
            market.freshness = backcraft_contracts::PaperFreshness::Offline;
            continue;
        };
        let age = now.0 - last_close.0;
        market.freshness = if age <= interval + interval / 2 {
            backcraft_contracts::PaperFreshness::Live
        } else if age <= interval * 2 {
            backcraft_contracts::PaperFreshness::Delayed
        } else if age <= interval * 4 {
            backcraft_contracts::PaperFreshness::Stale
        } else {
            backcraft_contracts::PaperFreshness::Offline
        };
    }
}

fn load_session_view(
    connection: &rusqlite::Connection,
    session_id: &PaperSessionId,
) -> Result<Option<PaperSessionView>, LabError> {
    let view_json = connection
        .query_row(
            "SELECT view_json FROM paper_sessions WHERE session_id = ?1",
            [session_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    view_json
        .map(|json| serde_json::from_str::<PaperSessionView>(&json).map_err(json_error))
        .transpose()
}

fn set_paper_verification(
    session: &mut PaperSessionView,
    results: &BTreeMap<MarketId, PaperVerification>,
) {
    for market in &mut session.markets {
        market.verification =
            results
                .get(&market.market)
                .cloned()
                .unwrap_or_else(|| PaperVerification {
                    status: PaperVerificationStatus::Fail,
                    reason: "PAPER_INDEPENDENT_VERIFICATION_FAIL[MARKET_RESULT_MISSING]".into(),
                });
    }
}

fn set_failed_paper_verification(session: &mut PaperSessionView, code: &'static str) {
    let results = backcraft_paper::paper::failed_paper_verification(session, code);
    set_paper_verification(session, &results);
}

fn set_unavailable_paper_verification(session: &mut PaperSessionView, code: &'static str) {
    let results = backcraft_paper::paper::unavailable_paper_verification(session, code);
    set_paper_verification(session, &results);
}

fn load_session_event_rows(
    connection: &rusqlite::Connection,
    session_id: &PaperSessionId,
) -> Result<Vec<StoredEventRow>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT sequence, market, kind, \
                    CASE WHEN kind = 'CANDLE_PROCESSED' AND json_valid(event_json) \
                         THEN json_remove(event_json, '$.signals[0].policy_trace', '$.signals[0].decision_trace') \
                         ELSE event_json \
                    END \
             FROM paper_session_events \
             WHERE session_id=?1 ORDER BY sequence ASC",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([session_id.as_str()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(sql_error)?;
    let mut events = Vec::new();
    for row in rows {
        let (sql_sequence, sql_market, sql_kind, json) = row.map_err(sql_error)?;
        let event = serde_json::from_str(&json).map_err(|error| {
            LabError::DataCorrupt(format!("paper event JSON is not a valid event: {error}"))
        })?;
        events.push(StoredEventRow {
            sql_sequence,
            sql_market,
            sql_kind,
            event,
        });
    }
    Ok(events)
}

enum VerificationObservationLoad {
    Loaded(BTreeMap<ObservationId, CandleObservation>),
    SizeOverflow,
    OverLimit,
}

fn load_verification_observations(
    connection: &rusqlite::Connection,
    ids: &BTreeSet<ObservationId>,
    event_bytes: usize,
    checkpoint_bytes: usize,
) -> Result<VerificationObservationLoad, LabError> {
    let ids = ids.iter().cloned().collect::<Vec<_>>();
    let max_obs_bytes_i64 = usize_to_i64(MAX_PAPER_SESSION_VERIFICATION_OBSERVATION_BYTES)?;
    let mut observation_bytes = 0_usize;
    let mut over_limit = false;
    let mut raw_rows = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(400) {
        if chunk.is_empty() {
            continue;
        }
        let placeholders = (2..=chunk.len() + 1)
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT id, length(CAST(observation_json AS BLOB)), \
             CASE WHEN length(CAST(observation_json AS BLOB)) <= ?1 THEN observation_json END \
             FROM candle_observations WHERE id IN ({placeholders})"
        );
        let mut statement = connection.prepare(&sql).map_err(sql_error)?;
        let mut params: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 1);
        params.push(rusqlite::types::Value::Integer(max_obs_bytes_i64));
        for id in chunk {
            params.push(rusqlite::types::Value::Text(id.as_str().to_owned()));
        }
        let rows = statement
            .query_map(params_from_iter(params.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(sql_error)?;
        for row in rows {
            let (id, size, json) = row.map_err(sql_error)?;
            let id = ObservationId::new(id)?;
            let size = usize::try_from(size)
                .map_err(|_| LabError::DataCorrupt("negative observation JSON length".into()))?;
            let Some(next_total) = observation_bytes.checked_add(size) else {
                return Ok(VerificationObservationLoad::SizeOverflow);
            };
            observation_bytes = next_total;
            if observation_bytes > MAX_PAPER_SESSION_VERIFICATION_OBSERVATION_BYTES
                || event_bytes
                    .checked_add(checkpoint_bytes)
                    .and_then(|total| total.checked_add(observation_bytes))
                    .is_none_or(|total| total > MAX_PAPER_SESSION_VERIFICATION_JSON_BYTES)
            {
                over_limit = true;
            } else if let Some(json) = json {
                raw_rows.push((id, json));
            } else {
                over_limit = true;
            }
        }
    }
    if over_limit {
        return Ok(VerificationObservationLoad::OverLimit);
    }
    let mut observations = BTreeMap::new();
    for (id, json) in raw_rows {
        let observation = serde_json::from_str(&json).map_err(|error| {
            LabError::DataCorrupt(format!("paper source observation JSON is invalid: {error}"))
        })?;
        observations.insert(id, observation);
    }
    Ok(VerificationObservationLoad::Loaded(observations))
}

/// The refusal for a session whose checkpoints another engine version wrote.
/// Its history stays readable and it can be stopped or deleted; continuing it
/// would mix two engines' behaviour in one ledger. The only `Conflict` the
/// checkpoint loaders return.
pub(super) fn other_engine_refusal(found: &str) -> LabError {
    LabError::Conflict(format!(
        "ENGINE_VERSION_CHANGED: paper session was produced by engine {found} and cannot continue \
         under engine {ENGINE_VERSION}; stop or delete it"
    ))
}

fn load_session_checkpoint_rows(
    connection: &rusqlite::Connection,
    session_id: &PaperSessionId,
    accept_other_engine: bool,
) -> Result<Vec<StoredCheckpointRow>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT market, sequence, schema_version, engine_version, checkpoint_digest, checkpoint_json \
             FROM paper_market_checkpoints WHERE session_id=?1 ORDER BY market_order ASC",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([session_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(sql_error)?;
    let mut checkpoints = Vec::new();
    for row in rows {
        let (market, sequence, schema_version, engine_version, expected_digest, json) =
            row.map_err(sql_error)?;
        if schema_version != PAPER_CHECKPOINT_SCHEMA_VERSION {
            return Err(LabError::DataCorrupt(format!(
                "unsupported paper checkpoint schema version: {schema_version}"
            )));
        }
        if engine_version != ENGINE_VERSION && !accept_other_engine {
            return Err(other_engine_refusal(&engine_version));
        }
        if ContentHash::of_bytes(json.as_bytes()).as_str() != expected_digest {
            return Err(LabError::DataCorrupt(
                "paper market checkpoint digest mismatch".into(),
            ));
        }
        let checkpoint = serde_json::from_str(&json).map_err(|error| {
            LabError::DataCorrupt(format!("paper checkpoint JSON is invalid: {error}"))
        })?;
        checkpoints.push((market, sequence, checkpoint));
    }
    if checkpoints.is_empty() {
        return Err(LabError::DataCorrupt(
            "paper session has no market checkpoints".into(),
        ));
    }
    Ok(checkpoints)
}

fn load_session_checkpoints(
    connection: &rusqlite::Connection,
    session_id: &PaperSessionId,
) -> Result<Vec<PaperMarketCheckpoint>, LabError> {
    Ok(load_session_checkpoint_rows(connection, session_id, false)?
        .into_iter()
        .map(|(_, _, checkpoint)| checkpoint)
        .collect())
}

fn load_completed_bars_up_to(
    connection: &rusqlite::Connection,
    market: &MarketId,
    interval: CandleInterval,
    after_close_exclusive: Option<UtcTimestamp>,
    up_to_close_inclusive: UtcTimestamp,
    limit: usize,
) -> Result<Vec<CandleObservation>, LabError> {
    let interval_str = enum_text(&interval)?;
    let after_ms = after_close_exclusive.map(timestamp_ms);
    let up_to_ms = timestamp_ms(up_to_close_inclusive);
    let limit_i64 = usize_to_i64(limit)?;
    // `rowid` keeps revisions of one slot in insertion order; a descending index walk reverses them.
    let mut statement = connection
        .prepare(
            "SELECT observation_json FROM ( \
                SELECT observation_json, close_time_ms \
                FROM candle_observations \
                WHERE market = ?1 AND interval = ?2 AND completed = 1 \
                  AND (?3 IS NULL OR close_time_ms > ?3) \
                  AND close_time_ms <= ?4 \
                ORDER BY close_time_ms DESC, open_time_ms, rowid \
                LIMIT ?5 \
             ) ORDER BY close_time_ms ASC",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(
            params![market.code(), interval_str, after_ms, up_to_ms, limit_i64],
            |row| row.get::<_, String>(0),
        )
        .map_err(sql_error)?;
    let mut bars = Vec::new();
    for row in rows {
        let json = row.map_err(sql_error)?;
        let obs: CandleObservation = serde_json::from_str(&json).map_err(json_error)?;
        bars.push(obs);
    }
    Ok(bars)
}

fn load_completed_bars_after(
    connection: &rusqlite::Connection,
    market: &MarketId,
    interval: CandleInterval,
    after_close_exclusive: UtcTimestamp,
    up_to_close_inclusive: UtcTimestamp,
    limit: usize,
) -> Result<Vec<CandleObservation>, LabError> {
    let interval_str = enum_text(&interval)?;
    let after_ms = timestamp_ms(after_close_exclusive);
    let up_to_ms = timestamp_ms(up_to_close_inclusive);
    let limit_i64 = usize_to_i64(limit)?;
    let mut statement = connection
        .prepare(
            "SELECT observation_json FROM candle_observations \
             WHERE market = ?1 AND interval = ?2 AND completed = 1 \
               AND close_time_ms > ?3 AND close_time_ms <= ?4 \
             ORDER BY close_time_ms ASC, open_time_ms, rowid \
             LIMIT ?5",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(
            params![market.code(), interval_str, after_ms, up_to_ms, limit_i64],
            |row| row.get::<_, String>(0),
        )
        .map_err(sql_error)?;
    let mut bars = Vec::new();
    for row in rows {
        let json = row.map_err(sql_error)?;
        let obs: CandleObservation = serde_json::from_str(&json).map_err(json_error)?;
        bars.push(obs);
    }
    Ok(bars)
}

#[cfg(test)]
mod paper_session_tests;
