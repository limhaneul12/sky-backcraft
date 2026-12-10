//! Finalized-candle cursor discontinuities judged against durable provider
//! evidence. The service's pre-check and every candle write use this one
//! classifier, so both accept exactly the same confirmed-absent evidence and
//! storage never trusts the runtime's word for it.
//!
//! Evidence that cannot be trusted (corrupt, over its bound, future-dated or
//! withdrawn) is no evidence: the session fails closed to recovery with a
//! reason naming the cause, never a retried error. A wait for an independent
//! confirming read is bounded by the session's own `max_feed_age_seconds`,
//! measured from when the wait began: the durable `RECOVERY_BLOCKED` event of
//! that gap, never earlier than the close of the candle the wait blocks.

use super::super::RawObjectStore;
use super::super::public_feed_recovery::{
    ConsumedProofStanding, ProviderAbsenceDecodeMemo, consumed_provider_absence_proof_standing,
    load_verified_provider_absence_spans, load_verified_provider_absence_spans_with_memo,
    provider_absence_pending_uncontradicted,
};
use super::{
    AutomationEventKind, Store, insert_event, json_error, next_event_sequence, parse_interval,
    sql_error,
};
use backcraft_contracts::{
    AutomationRiskPolicy, AutomationSessionId, CandleInterval, CandleObservation, ContentHash,
    LabError, MarketId, ProviderAbsenceSpan, UtcTimestamp, VerifiedProviderCoverage,
};
use backcraft_engine::automation::{AutomationCursorGap, AutomationProofRecheck};
use rusqlite::{Connection, OptionalExtension, params};

pub(super) const MISSING_FINALIZED_CANDLE_GAP: &str = "MISSING_FINALIZED_CANDLE_GAP";
pub(super) const FIRST_POST_START_CANDLE_MISSING: &str = "FIRST_POST_START_CANDLE_MISSING";
pub(super) const PROVIDER_ABSENCE_PROOF_CONTRADICTED: &str = "PROVIDER_ABSENCE_PROOF_CONTRADICTED";
pub(super) const PROVIDER_ABSENCE_EVIDENCE_CORRUPT: &str = "PROVIDER_ABSENCE_EVIDENCE_CORRUPT";
pub(super) const PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT: &str =
    "PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT";
pub(super) const PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED: &str =
    "PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED";
pub(super) const PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT: &str =
    "PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT";
pub(super) const AWAITING_PROVIDER_ABSENCE_CONFIRMATION: &str =
    "AWAITING_PROVIDER_ABSENCE_CONFIRMATION";
/// The bounded provider page holds only real candles newer than the cursor:
/// more finalized bars elapsed (downtime) than one page can reach back over.
pub(super) const CANDLE_BACKLOG_EXCEEDS_FEED_PAGE: &str = "CANDLE_BACKLOG_EXCEEDS_FEED_PAGE";
/// `stage` of the one `RECOVERY_BLOCKED` record a session writes when bad
/// consumed evidence found reserved exits still to send: it enters recovery,
/// under the record's `reason`, once none remains.
pub(super) const RESERVED_EXITS_BEFORE_RECOVERY: &str = "RESERVED_EXITS_BEFORE_RECOVERY";
/// A gap a session fenced for an account flow cannot cross: its cursor stops,
/// so it supplies no fresh mark for the acknowledgement any more.
const FEED_GAP_DURING_ACCOUNT_FLOW_FENCE: &str = "FEED_GAP_DURING_ACCOUNT_FLOW_FENCE";

/// The fence keeps its reason (a gap never combines onto it), so the gap is
/// told once per fence as a `RECOVERY_BLOCKED` event, not once per bar.
fn record_gap_under_account_flow_fence(
    transaction: &rusqlite::Transaction<'_>,
    session_id: &AutomationSessionId,
    reason: &str,
    observation: &CandleObservation,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let (state, recovery_reason): (String, Option<String>) = transaction
        .query_row(
            "SELECT state,recovery_reason FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sql_error)?;
    if state != "NEEDS_RECONCILIATION"
        || !matches!(
            recovery_reason.as_deref(),
            Some(super::ACCOUNT_FLOW_RECONCILIATION_REASON | "ORDER_READBACK_REQUIRED")
        )
    {
        return Ok(());
    }
    let told: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_session_events WHERE session_id=?1 \
             AND kind='RECOVERY_BLOCKED' AND json_extract(detail_json,'$.stage')=?2 \
             AND sequence > (SELECT COALESCE(MAX(sequence),0) FROM automation_session_events \
               WHERE session_id=?1 AND kind='NEEDS_RECONCILIATION'))",
            params![session_id.as_str(), FEED_GAP_DURING_ACCOUNT_FLOW_FENCE],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if told {
        return Ok(());
    }
    insert_event(
        transaction,
        session_id,
        next_event_sequence(transaction, session_id)?,
        AutomationEventKind::RecoveryBlocked,
        now,
        serde_json::json!({
            "reason": reason,
            "stage": FEED_GAP_DURING_ACCOUNT_FLOW_FENCE,
            "blocked_candle_open_utc": observation.candle.open_time_utc.to_rfc3339(),
            "note": "The feed has a gap this fenced session cannot cross, so it can no longer \
                     supply a fresh mark for a recovery. Stop this session and start a new one.",
        }),
    )
}

/// Same bound as paper sessions' consumed provider proofs.
pub(super) const MAX_SESSION_PROVIDER_PROOFS: usize = 256;

/// Test readback row: action, intent state, evaluation, latest rejection reason.
#[cfg(any(test, feature = "test-support"))]
pub(crate) type AutomationTestIntentOutcome = (String, String, serde_json::Value, Option<String>);

/// How strongly consumed proofs are re-checked.
#[derive(Clone, Copy)]
enum ProofCheck {
    /// Presence, record digest and contradiction: cheap enough for every
    /// runtime tick and every candle.
    Standing,
    /// Also reopen both raw provider bodies and re-verify the absence in
    /// them, as paper's `named_coverage` does: whenever a gap is judged.
    RawEvidence,
}

/// Map evidence that cannot be trusted to its recovery reason; any other
/// error (SQLite, I/O) stays an error and is retried.
fn untrusted_evidence(error: LabError) -> Result<&'static str, LabError> {
    match error {
        LabError::DataCorrupt(_) => Ok(PROVIDER_ABSENCE_EVIDENCE_CORRUPT),
        LabError::ResourceLimit(_) => Ok(PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT),
        other => Err(other),
    }
}

/// Durable cursor facts of one session row, read inside the caller's transaction.
pub(super) struct CursorBoundary<'a> {
    pub session_id: &'a AutomationSessionId,
    pub market: &'a MarketId,
    pub interval: CandleInterval,
    pub last_close: Option<UtcTimestamp>,
    pub started_at: UtcTimestamp,
}

/// Disposition of one new finalized candle against the durable cursor.
pub(super) enum CandleAdmission {
    /// Admit the candle; the spans (empty when contiguous) excuse the step.
    Accept(Vec<ProviderAbsenceSpan>),
    /// An uncontradicted first absence read awaits confirmation: no mutation.
    Await,
    /// Fail closed with this durable recovery reason.
    Recover(&'static str),
}

/// Classify one candle that is newer than the durable cursor.
///
/// A gap is excused only when verified, uncontradicted provider-absence spans
/// cover every missing open time. Consumed proofs are re-checked on every
/// candle (presence, record digest, contradiction) and, raw bodies included,
/// whenever a gap is judged: a later contradiction stops the session before
/// its next decision.
///
/// # Errors
/// Propagates SQLite and raw-store I/O failures. Untrustworthy evidence is a
/// [`CandleAdmission::Recover`], not an error.
pub(super) fn admit_candle(
    connection: &Connection,
    raw: &RawObjectStore,
    boundary: &CursorBoundary<'_>,
    observation: &CandleObservation,
    now: UtcTimestamp,
) -> Result<CandleAdmission, LabError> {
    if let Some(reason) =
        consumed_proof_failure(connection, raw, boundary.session_id, ProofCheck::Standing)?
    {
        return Ok(CandleAdmission::Recover(reason));
    }
    let reason = match boundary.last_close {
        Some(_) => MISSING_FINALIZED_CANDLE_GAP,
        None if observation.candle.close_time_utc > boundary.started_at => {
            FIRST_POST_START_CANDLE_MISSING
        }
        None => return Ok(CandleAdmission::Accept(Vec::new())),
    };
    let required_open = gap_start(boundary.last_close, boundary.started_at, boundary.interval)?;
    let open = observation.candle.open_time_utc;
    if open == required_open {
        return Ok(CandleAdmission::Accept(Vec::new()));
    }
    if open < required_open {
        return Ok(CandleAdmission::Recover(reason));
    }
    if let Some(reason) = consumed_proof_failure(
        connection,
        raw,
        boundary.session_id,
        ProofCheck::RawEvidence,
    )? {
        return Ok(CandleAdmission::Recover(reason));
    }
    let spans = match load_verified_provider_absence_spans(
        connection,
        raw,
        boundary.market,
        boundary.interval,
        required_open,
        open,
    ) {
        Ok(spans) => spans,
        Err(LabError::Conflict(_)) => return Ok(CandleAdmission::Recover(reason)),
        Err(error) => return untrusted_evidence(error).map(CandleAdmission::Recover),
    };
    if spans
        .iter()
        .flat_map(|span| span.snapshots.iter())
        .any(|snapshot| snapshot.fetched_at_utc > now)
    {
        return Ok(CandleAdmission::Recover(
            PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED,
        ));
    }
    let coverage = match VerifiedProviderCoverage::trust_storage_verified_spans(spans.clone()) {
        Ok(coverage) => coverage,
        Err(error) => return untrusted_evidence(error).map(CandleAdmission::Recover),
    };
    if coverage.covers(boundary.market, boundary.interval, required_open, open) {
        return Ok(CandleAdmission::Accept(spans));
    }
    match provider_absence_pending_uncontradicted(
        connection,
        boundary.market,
        boundary.interval,
        required_open,
        open,
    )? {
        Some(true)
            if confirmation_overdue(
                connection,
                boundary.session_id,
                required_open,
                observation,
                now,
            )? =>
        {
            Ok(CandleAdmission::Recover(
                PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT,
            ))
        }
        Some(true) => Ok(CandleAdmission::Await),
        Some(false) | None => Ok(CandleAdmission::Recover(reason)),
    }
}

/// The wait for an independent confirming read ends once it has lasted longer
/// than the session's own feed-age limit. It starts at the durable
/// `RECOVERY_BLOCKED` event recorded for this gap (restart keeps it), never
/// earlier than the close of the candle it blocks; before that event exists
/// it starts now. A stale catch-up candle therefore still gets the full wait:
/// it is never traded on, so waiting costs nothing.
fn confirmation_overdue(
    connection: &Connection,
    session_id: &AutomationSessionId,
    gap_start: UtcTimestamp,
    blocked: &CandleObservation,
    now: UtcTimestamp,
) -> Result<bool, LabError> {
    let risk_json: String = connection
        .query_row(
            "SELECT risk_json FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let risk: AutomationRiskPolicy = serde_json::from_str(&risk_json).map_err(json_error)?;
    let wait_start = wait_started_at(connection, session_id, gap_start)?
        .map_or(now, |recorded| recorded.max(blocked.candle.close_time_utc));
    Ok(now.0.signed_duration_since(wait_start.0)
        > chrono::Duration::seconds(i64::from(risk.max_feed_age_seconds)))
}

/// When the confirmation wait for the gap starting at `gap_start` was first
/// recorded, if it was.
fn wait_started_at(
    connection: &Connection,
    session_id: &AutomationSessionId,
    gap_start: UtcTimestamp,
) -> Result<Option<UtcTimestamp>, LabError> {
    // Matched exactly as the event detail serialized it.
    let gap_start = serde_json::to_value(gap_start).map_err(json_error)?;
    let gap_start = gap_start.as_str().ok_or_else(|| {
        LabError::Internal("UTC timestamp does not serialize as a JSON string".into())
    })?;
    connection
        .query_row(
            "SELECT MIN(at_utc) FROM automation_session_events \
             WHERE session_id=?1 AND kind='RECOVERY_BLOCKED' \
               AND json_extract(detail_json,'$.reason')=?2 \
               AND json_extract(detail_json,'$.gap_start_utc')=?3",
            params![
                session_id.as_str(),
                AWAITING_PROVIDER_ABSENCE_CONFIRMATION,
                gap_start
            ],
            |row| row.get::<_, Option<String>>(0),
        )
        .map_err(sql_error)?
        .map(|at| UtcTimestamp::parse_rfc3339(&at))
        .transpose()
}

/// Stable proof identities recorded on the audited candle event.
pub(super) fn proof_ids(spans: &[ProviderAbsenceSpan]) -> Result<Vec<ContentHash>, LabError> {
    Ok(VerifiedProviderCoverage::trust_storage_verified_spans(spans.to_vec())?.proof_ids())
}

pub(super) fn awaiting_confirmation(market: &MarketId, interval: CandleInterval) -> LabError {
    LabError::BlockedEvidence(format!(
        "{AWAITING_PROVIDER_ABSENCE_CONFIRMATION}: {} {interval:?} automation candle gap awaits an independent provider read",
        market.code()
    ))
}

/// The standing re-check the send claim runs on every BID in its own
/// transaction, so a contradiction committed after the tick's check still
/// stops the entry before it is sent.
pub(super) fn entry_evidence_failure(
    connection: &Connection,
    raw: &RawObjectStore,
    session_id: &AutomationSessionId,
) -> Result<Option<&'static str>, LabError> {
    consumed_proof_failure(connection, raw, session_id, ProofCheck::Standing)
}

/// Proofs this session already stepped across, re-checked so a later
/// contradiction stops it before its next decision. Returns the recovery
/// reason when any consumed proof no longer stands or cannot be trusted.
///
/// The proof identities come from [`consumed_proof_ids`]: a session that
/// consumed none costs two primary-key reads.
fn consumed_proof_failure(
    connection: &Connection,
    raw: &RawObjectStore,
    session_id: &AutomationSessionId,
    check: ProofCheck,
) -> Result<Option<&'static str>, LabError> {
    let proof_ids = consumed_proof_ids(connection, session_id)?;
    if proof_ids.len() > MAX_SESSION_PROVIDER_PROOFS {
        return Ok(Some(PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT));
    }
    let mut decode_memo = ProviderAbsenceDecodeMemo::default();
    for proof_id in proof_ids {
        let Ok(proof_id) = ContentHash::try_from(proof_id) else {
            return Ok(Some(PROVIDER_ABSENCE_EVIDENCE_CORRUPT));
        };
        match consumed_provider_absence_proof_standing(connection, &proof_id)? {
            ConsumedProofStanding::Standing => {}
            ConsumedProofStanding::Withdrawn => {
                return Ok(Some(PROVIDER_ABSENCE_PROOF_CONTRADICTED));
            }
            ConsumedProofStanding::RecordCorrupt => {
                return Ok(Some(PROVIDER_ABSENCE_EVIDENCE_CORRUPT));
            }
        }
        if matches!(check, ProofCheck::Standing) {
            continue;
        }
        let proof_json: String = connection
            .query_row(
                "SELECT proof_json FROM provider_absence_spans WHERE proof_id=?1",
                [proof_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let Ok(span) = serde_json::from_str::<ProviderAbsenceSpan>(&proof_json) else {
            return Ok(Some(PROVIDER_ABSENCE_EVIDENCE_CORRUPT));
        };
        match load_verified_provider_absence_spans_with_memo(
            connection,
            raw,
            &span.market,
            span.interval,
            span.start_utc,
            span.end_utc,
            &mut decode_memo,
        ) {
            Ok(found) if found.iter().any(|candidate| candidate.proof_id == proof_id) => {}
            Ok(_) => return Ok(Some(PROVIDER_ABSENCE_EVIDENCE_CORRUPT)),
            Err(LabError::Conflict(_)) => return Ok(Some(PROVIDER_ABSENCE_PROOF_CONTRADICTED)),
            Err(error) => return untrusted_evidence(error).map(Some),
        }
    }
    Ok(None)
}

/// Distinct proof identities this session's candle events consumed, at most
/// one over [`MAX_SESSION_PROVIDER_PROOFS`].
///
/// The events are the only durable record; a connection-local TEMP table
/// remembers how far they were scanned, so each call reads only events
/// appended since (a primary-key range). It is derived again from the events
/// after every open, writes nothing to the database file, and rolls back with
/// the caller's transaction, so it never runs ahead of committed events.
fn consumed_proof_ids(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<Vec<String>, LabError> {
    connection
        .execute(
            "CREATE TEMP TABLE IF NOT EXISTS automation_consumed_proof_scan(\
                 session_id TEXT PRIMARY KEY, scanned_through INTEGER NOT NULL, \
                 proof_ids_json TEXT NOT NULL)",
            [],
        )
        .map_err(sql_error)?;
    let (scanned_through, known_json) = connection
        .query_row(
            "SELECT scanned_through,proof_ids_json FROM temp.automation_consumed_proof_scan \
             WHERE session_id=?1",
            [session_id.as_str()],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_error)?
        .unwrap_or((0, "[]".into()));
    let mut proof_ids: Vec<String> = serde_json::from_str(&known_json).map_err(json_error)?;
    let latest: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM automation_session_events WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if latest == scanned_through {
        return Ok(proof_ids);
    }
    let mut statement = connection
        .prepare(
            "SELECT j.value FROM automation_session_events e, \
               json_each(e.detail_json,'$.provider_absence_proof_ids') j \
             WHERE e.session_id=?1 AND e.sequence>?2 AND e.sequence<=?3 \
               AND e.kind='CANDLE_OBSERVED' \
               AND e.detail_json LIKE '%provider_absence_proof_ids%'",
        )
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![session_id.as_str(), scanned_through, latest])
        .map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let proof_id = row.get::<_, String>(0).map_err(sql_error)?;
        if !proof_ids.contains(&proof_id) {
            proof_ids.push(proof_id);
        }
        if proof_ids.len() > MAX_SESSION_PROVIDER_PROOFS {
            // Over the bound is terminal; the scan position is not advanced.
            return Ok(proof_ids);
        }
    }
    drop(rows);
    drop(statement);
    connection
        .execute(
            "INSERT INTO temp.automation_consumed_proof_scan(session_id,scanned_through,proof_ids_json) \
             VALUES (?1,?2,?3) ON CONFLICT(session_id) DO UPDATE SET \
             scanned_through=excluded.scanned_through, proof_ids_json=excluded.proof_ids_json",
            params![
                session_id.as_str(),
                latest,
                serde_json::to_string(&proof_ids).map_err(json_error)?
            ],
        )
        .map_err(sql_error)?;
    Ok(proof_ids)
}

/// Durable start of the cursor gap `observation` would close.
fn gap_start(
    boundary_last_close: Option<UtcTimestamp>,
    started_at: UtcTimestamp,
    interval: CandleInterval,
) -> Result<UtcTimestamp, LabError> {
    boundary_last_close.map_or_else(|| first_post_start_open(started_at, interval), Ok)
}

fn first_post_start_open(
    started_at: UtcTimestamp,
    interval: CandleInterval,
) -> Result<UtcTimestamp, LabError> {
    let seconds = interval.duration().num_seconds();
    let open = started_at
        .0
        .timestamp()
        .div_euclid(seconds)
        .checked_mul(seconds)
        .and_then(|open| chrono::DateTime::from_timestamp(open, 0))
        .ok_or_else(|| LabError::ResourceLimit("automation start-boundary overflow".into()))?;
    Ok(UtcTimestamp(open))
}

/// Classify `observation` against one session's durable cursor, returning the
/// recovery reason to persist when it must fail closed.
fn classify_session_candle(
    connection: &Connection,
    raw: &RawObjectStore,
    session_id: &AutomationSessionId,
    observation: &CandleObservation,
    now: UtcTimestamp,
) -> Result<(AutomationCursorGap, Option<&'static str>), LabError> {
    let (state, recovery_reason, market, interval, last_close, started_at) = connection
        .query_row(
            "SELECT state,recovery_reason,market,decision_interval,last_finalized_candle_at_utc,created_at_utc \
             FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::InvalidConfig(format!("unknown automation session {session_id}")))?;
    if !super::records_candles_while_fenced(&state, recovery_reason.as_deref()) {
        return Err(LabError::Conflict(
            "automation session is not running; no candle was processed".into(),
        ));
    }
    let market = MarketId::parse_upbit(&market)?;
    let interval = parse_interval(&interval)?;
    if observation.candle.market != market.code() || observation.candle.interval != interval {
        return Err(LabError::DataCorrupt(
            "automation candle market or interval differs from frozen session".into(),
        ));
    }
    let last_close = last_close
        .map(|value| UtcTimestamp::parse_rfc3339(&value))
        .transpose()?;
    if last_close.is_some_and(|close| observation.candle.close_time_utc <= close) {
        return Err(LabError::Conflict(
            "automation candle is older than the durable close cursor".into(),
        ));
    }
    let boundary = CursorBoundary {
        session_id,
        market: &market,
        interval,
        last_close,
        started_at: UtcTimestamp::parse_rfc3339(&started_at)?,
    };
    Ok(
        match admit_candle(connection, raw, &boundary, observation, now)? {
            CandleAdmission::Accept(spans) if spans.is_empty() => {
                (AutomationCursorGap::Contiguous, None)
            }
            CandleAdmission::Accept(spans) => (
                AutomationCursorGap::ProviderConfirmedAbsent(
                    VerifiedProviderCoverage::trust_storage_verified_spans(spans)?,
                ),
                None,
            ),
            CandleAdmission::Await => (AutomationCursorGap::AwaitingProviderConfirmation, None),
            CandleAdmission::Recover(reason) => {
                (AutomationCursorGap::RecoveryRequired, Some(reason))
            }
        },
    )
}

impl Store {
    /// Read-only pre-check for the runtime: the same classification every
    /// candle write repeats inside its own transaction.
    ///
    /// # Errors
    /// Rejects unknown or non-running sessions, a mismatched candle stream,
    /// corrupt evidence and SQLite failures.
    pub fn automation_cursor_gap(
        &self,
        session_id: &AutomationSessionId,
        observation: &CandleObservation,
        now: UtcTimestamp,
    ) -> Result<AutomationCursorGap, LabError> {
        Ok(classify_session_candle(&self.connection, &self.raw, session_id, observation, now)?.0)
    }

    /// Re-classify and, only if the gap is still unexplained or contradicted,
    /// durably enter recovery in the same transaction. Evidence that changed
    /// since the runtime's pre-check is returned instead, without a write.
    ///
    /// # Errors
    /// As [`Self::automation_cursor_gap`].
    #[cfg(test)]
    pub(crate) fn automation_fail_closed_candle_gap(
        &mut self,
        session_id: &AutomationSessionId,
        observation: &CandleObservation,
        now: UtcTimestamp,
    ) -> Result<AutomationCursorGap, LabError> {
        self.automation_fail_closed_candle_gap_after_page(session_id, observation, now, false)
    }

    /// As [`Self::automation_fail_closed_candle_gap`]. When the runtime's
    /// bounded page held only real candles newer than the cursor
    /// (`page_exceeded`), an unexplained gap is named
    /// `CANDLE_BACKLOG_EXCEEDS_FEED_PAGE` instead: the downtime outgrew the
    /// page; no candle is known to be missing.
    ///
    /// # Errors
    /// As [`Self::automation_cursor_gap`].
    pub fn automation_fail_closed_candle_gap_after_page(
        &mut self,
        session_id: &AutomationSessionId,
        observation: &CandleObservation,
        now: UtcTimestamp,
        page_exceeded: bool,
    ) -> Result<AutomationCursorGap, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let (gap, reason) =
            classify_session_candle(&transaction, &self.raw, session_id, observation, now)?;
        if let Some(reason) = reason {
            let reason = if page_exceeded && reason == MISSING_FINALIZED_CANDLE_GAP {
                CANDLE_BACKLOG_EXCEEDS_FEED_PAGE
            } else {
                reason
            };
            super::set_automation_recovery(&transaction, session_id, reason, now)?;
            record_gap_under_account_flow_fence(
                &transaction,
                session_id,
                reason,
                observation,
                now,
            )?;
        }
        transaction.commit().map_err(sql_error)?;
        Ok(gap)
    }

    /// Runtime tick check, independent of the public feed: a RUNNING session
    /// whose consumed absence proof was since withdrawn, contradicted, made
    /// corrupt or put over its bound stops even while no candle can be read
    /// (a feed page carrying the contradicting candle fails on every poll).
    ///
    /// Orders reserved but not yet sent are settled first, in the same
    /// transaction: a reserved BID (new risk) is rejected with the reason; a
    /// reserved ASK (it can only reduce a spot holding) is left to be sent, and
    /// recovery follows on the first check that finds none left.
    ///
    /// # Errors
    /// Rejects unknown sessions and SQLite failures.
    pub fn automation_fail_closed_withdrawn_absence_proofs(
        &mut self,
        session_id: &AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationProofRecheck, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let state: String = transaction
            .query_row(
                "SELECT state FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session {session_id}"))
            })?;
        if state != "RUNNING" {
            return Ok(AutomationProofRecheck::Standing);
        }
        let Some(reason) =
            consumed_proof_failure(&transaction, &self.raw, session_id, ProofCheck::Standing)?
        else {
            transaction.commit().map_err(sql_error)?;
            return Ok(AutomationProofRecheck::Standing);
        };
        let reserved = {
            let mut statement = transaction
                .prepare(
                    "SELECT client_identifier,side FROM automation_orders \
                     WHERE session_id=?1 AND state='RESERVED' ORDER BY client_identifier",
                )
                .map_err(sql_error)?;
            statement
                .query_map([session_id.as_str()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?
        };
        let mut exits_in_flight = Vec::new();
        for (identifier, side) in reserved {
            if side == "ASK" {
                exits_in_flight.push(identifier);
                continue;
            }
            let identifier = backcraft_contracts::AutomationOrderIdentifier::new(identifier)?;
            if !super::reject_reserved_order_in_transaction(
                &transaction,
                session_id,
                &identifier,
                reason,
                now,
            )? {
                return Err(LabError::Conflict(
                    "reserved entry changed before its evidence rejection".into(),
                ));
            }
        }
        if !exits_in_flight.is_empty() {
            // One durable record per session of why it will stop once its
            // reserved exits clear; it makes no new decision meanwhile.
            let recorded: bool = transaction
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM automation_session_events \
                     WHERE session_id=?1 AND kind='RECOVERY_BLOCKED' \
                     AND json_extract(detail_json,'$.stage')=?2)",
                    params![session_id.as_str(), RESERVED_EXITS_BEFORE_RECOVERY],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            if !recorded {
                insert_event(
                    &transaction,
                    session_id,
                    next_event_sequence(&transaction, session_id)?,
                    AutomationEventKind::RecoveryBlocked,
                    now,
                    serde_json::json!({
                        "reason": reason,
                        "stage": RESERVED_EXITS_BEFORE_RECOVERY,
                        "reserved_exit_identifiers": exits_in_flight,
                    }),
                )?;
            }
            transaction.commit().map_err(sql_error)?;
            return Ok(AutomationProofRecheck::ExitsInFlight(reason));
        }
        super::set_automation_recovery(&transaction, session_id, reason, now)?;
        transaction.commit().map_err(sql_error)?;
        Ok(AutomationProofRecheck::Recovered(reason))
    }

    /// Make a confirmation wait visible: one durable `RECOVERY_BLOCKED` event
    /// per gap (its `at_utc` is when the wait began) naming the gap and the
    /// candle it blocks. Storage re-classifies in the same transaction and
    /// records nothing unless the session is still awaiting confirmation.
    /// Returns whether this call recorded the event.
    ///
    /// # Errors
    /// As [`Self::automation_cursor_gap`].
    pub fn automation_record_absence_confirmation_wait(
        &mut self,
        session_id: &AutomationSessionId,
        observation: &CandleObservation,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let (gap, _) =
            classify_session_candle(&transaction, &self.raw, session_id, observation, now)?;
        if !matches!(gap, AutomationCursorGap::AwaitingProviderConfirmation) {
            transaction.commit().map_err(sql_error)?;
            return Ok(false);
        }
        let (market, interval, last_close, started_at, risk_json): (
            String,
            String,
            Option<String>,
            String,
            String,
        ) = transaction
            .query_row(
                "SELECT market,decision_interval,last_finalized_candle_at_utc,created_at_utc,risk_json \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .map_err(sql_error)?;
        let risk: AutomationRiskPolicy = serde_json::from_str(&risk_json).map_err(json_error)?;
        let start = gap_start(
            last_close
                .as_deref()
                .map(UtcTimestamp::parse_rfc3339)
                .transpose()?,
            UtcTimestamp::parse_rfc3339(&started_at)?,
            parse_interval(&interval)?,
        )?;
        let detail = serde_json::json!({
            "reason": AWAITING_PROVIDER_ABSENCE_CONFIRMATION,
            "market": market,
            "gap_start_utc": start,
            "blocked_candle_open_utc": observation.candle.open_time_utc,
            "blocked_candle_close_utc": observation.candle.close_time_utc,
            "recovery_after_seconds_past_wait_start": risk.max_feed_age_seconds,
        });
        // One record per gap: its `at_utc` is the durable start of the wait.
        if wait_started_at(&transaction, session_id, start)?.is_some() {
            transaction.commit().map_err(sql_error)?;
            return Ok(false);
        }
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::RecoveryBlocked,
            now,
            detail,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(true)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Store {
    /// Test readback: each decision's action and catch-up disposition, in
    /// decision-time order.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_test_intent_actions(
        &self,
        session_id: &AutomationSessionId,
    ) -> Result<Vec<(String, Option<String>)>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT action,json_extract(evaluation_json,'$.recovery_disposition') \
                 FROM automation_intents WHERE session_id=?1 ORDER BY decision_time_utc",
            )
            .map_err(sql_error)?;
        statement
            .query_map([session_id.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)
    }

    /// Test readback: each decision's action, intent state, evaluation and
    /// latest rejection reason, in decision-time order.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_test_intent_outcomes(
        &self,
        session_id: &AutomationSessionId,
    ) -> Result<Vec<AutomationTestIntentOutcome>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT i.action,i.state,i.evaluation_json,(SELECT json_extract(e.detail_json,'$.reason') \
                   FROM automation_session_events e WHERE e.session_id=i.session_id \
                   AND e.kind='INTENT_REJECTED' AND json_extract(e.detail_json,'$.intent_id')=i.intent_id \
                   ORDER BY e.sequence DESC LIMIT 1) \
                 FROM automation_intents i WHERE i.session_id=?1 ORDER BY i.decision_time_utc",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([session_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        rows.into_iter()
            .map(|(action, state, evaluation, rejection)| {
                Ok((
                    action,
                    state,
                    serde_json::from_str(&evaluation).map_err(json_error)?,
                    rejection,
                ))
            })
            .collect()
    }

    /// Test readback: the durable evaluator checkpoint and the details of
    /// every event of `kind`.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_test_checkpoint_and_events(
        &self,
        session_id: &AutomationSessionId,
        kind: &str,
    ) -> Result<(serde_json::Value, Vec<serde_json::Value>), LabError> {
        let checkpoint: String = self
            .connection
            .query_row(
                "SELECT checkpoint_json FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT detail_json FROM automation_session_events \
                 WHERE session_id=?1 AND kind=?2 ORDER BY sequence",
            )
            .map_err(sql_error)?;
        let events = statement
            .query_map(params![session_id.as_str(), kind], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
            .into_iter()
            .map(|json| serde_json::from_str(&json).map_err(json_error))
            .collect::<Result<Vec<_>, LabError>>()?;
        Ok((
            serde_json::from_str(&checkpoint).map_err(json_error)?,
            events,
        ))
    }
}
