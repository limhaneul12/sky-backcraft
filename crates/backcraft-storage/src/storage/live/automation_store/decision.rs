//! Finalized-candle and decision recording: decision preparation, admission deferrals,
//! candle cursor advance, and the decision/intent write with its rejection path.

use super::{
    ACCOUNT_FLOW_RECONCILIATION_REASON, Store, account_flow, admission_deferred, candle_gap,
    decision_preparation, insert_event, insert_request, is_terminal_automation_rejection,
    json_error, load_view_with_policy, missing_exit_guarantee, next_event_sequence, parse_interval,
    protective_exit, records_candles_while_fenced, request_digest, set_automation_recovery,
    sql_error, to_sql_u64,
};
use backcraft_contracts::{
    AssetQuantity, AutomationAction, AutomationCommandOutcome, AutomationEventKind,
    AutomationIntentId, AutomationSessionCommandResponse, AutomationSessionMode,
    AutomationSessionReceipt, AutomationSessionState, AutomationSessionWrite, AutomationSide,
    CandleInterval, CandleObservation, CandleRecord, ContentHash, LabError, MarketId,
    ObservationId, PriceKrw, QuoteAmount, UtcTimestamp, Weight, inside_active_window,
    observation_digest,
};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{Connection, OptionalExtension, params};
use rust_decimal::Decimal;

/// Evaluation marker for real-time intrabar position protection exits
/// (hard stop, breakeven stop, trailing stop) persisted on an interior whole
/// second without advancing `last_finalized_candle_at_utc`.
pub const INTRABAR_PROTECTION_MARKER: &str = "intrabar_protection";

/// Evaluation marker for AI-directed tactical orders routed through all
/// durable LIVE capital, liquidity, risk, and stop-loss rails.
pub const TACTICAL_ORDER_MARKER: &str = "tactical_order";

/// Whether an intent evaluation represents an intrabar protection stop or
/// tactical order persisted on an interior whole-second timestamp.
#[must_use]
pub fn is_intrabar_or_tactical_evaluation(evaluation: &serde_json::Value) -> bool {
    evaluation
        .get(INTRABAR_PROTECTION_MARKER)
        .is_some_and(serde_json::Value::is_object)
        || evaluation
            .get(TACTICAL_ORDER_MARKER)
            .is_some_and(serde_json::Value::is_object)
}

fn pick_interior_decision_timestamp(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    interval: CandleInterval,
    last_finalized_candle_at: Option<UtcTimestamp>,
    now: UtcTimestamp,
) -> Result<Option<UtcTimestamp>, LabError> {
    let interval_secs = interval.duration().num_seconds();
    if interval_secs <= 1 {
        return Err(LabError::InvalidConfig(
            "automation decision interval must exceed 1 second".into(),
        ));
    }
    let start_ts = now.0.timestamp();
    let max_backtrack = interval_secs.min(120);
    for offset in 0..max_backtrack {
        let Some(candidate_secs) = start_ts.checked_sub(offset) else {
            break;
        };
        if last_finalized_candle_at.is_some_and(|last| candidate_secs <= last.0.timestamp()) {
            break;
        }
        if candidate_secs.rem_euclid(interval_secs) == 0 {
            continue;
        }
        let Some(dt) = chrono::DateTime::from_timestamp(candidate_secs, 0) else {
            continue;
        };
        let candidate = UtcTimestamp(dt.with_timezone(&chrono::Utc));
        let exists = connection
            .query_row(
                "SELECT 1 FROM automation_candles WHERE session_id=?1 AND close_time_utc=?2",
                params![session_id.as_str(), candidate.to_rfc3339()],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?
            .is_some();
        if !exists {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn build_synthetic_intrabar_observation(
    market: &MarketId,
    interval: CandleInterval,
    close_time: UtcTimestamp,
    mark_price: PriceKrw,
) -> Result<CandleObservation, LabError> {
    let open_time = UtcTimestamp(close_time.0 - interval.duration());
    let candle = CandleRecord {
        market: market.code(),
        interval,
        open_time_utc: open_time,
        close_time_utc: close_time,
        open: mark_price,
        high: mark_price,
        low: mark_price,
        close: mark_price,
        volume: AssetQuantity::new(Decimal::ZERO)?,
        quote_turnover: QuoteAmount::new(Decimal::ZERO)?,
        completed: true,
    };
    let digest = observation_digest(&candle)?;
    Ok(CandleObservation {
        id: ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    })
}

impl Store {
    /// Persist a preparation fact without creating a candle, intent or cursor.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_record_preparation(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        preparation: &backcraft_contracts::DecisionPreparation,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        decision_preparation::record(self, session_id, preparation, now)
    }

    /// Persist an original gate deferral without changing intent, order, or session state.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn automation_record_admission_deferral(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        target: &backcraft_contracts::AdmissionDeferredTarget,
        reason: backcraft_contracts::AdmissionDeferredReason,
        reason_detail: Option<&str>,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        admission_deferred::record(self, session_id, target, reason, reason_detail, now)
    }

    /// Persist one causal completed candle and its evaluator checkpoint atomically.
    /// Identical replay is a no-op; conflicting identity or a gap blocks the session.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_lines)] // The preparation is frozen with the same original candle.
    pub fn automation_record_candle_with_preparation(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint_json: &str,
        received_at: UtcTimestamp,
        preparation: Option<&backcraft_contracts::DecisionPreparation>,
    ) -> Result<bool, LabError> {
        if preparation.is_some_and(|fact| {
            fact.observation_id != observation.id
                || fact.market.code() != observation.candle.market
                || fact.interval != observation.candle.interval
                || fact.decision_time != observation.candle.close_time_utc
        }) {
            return Err(LabError::DataCorrupt(
                "warmup preparation differs from its candle".into(),
            ));
        }
        if checkpoint_json.len() > 2_000_000 {
            return Err(LabError::ResourceLimit(
                "automation evaluator checkpoint exceeds 2 MiB".into(),
            ));
        }
        let _: serde_json::Value = serde_json::from_str(checkpoint_json).map_err(json_error)?;
        if !observation.candle.completed
            || observation.candle.close_time_utc > received_at
            || observation.content_digest != observation_digest(&observation.candle)?
            || observation.id != ObservationId::from_seed(observation.content_digest.as_str())
        {
            return Err(LabError::DataCorrupt(
                "automation candle is incomplete, future-dated, or has mismatched identity".into(),
            ));
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let session = transaction
            .query_row(
                "SELECT state,market,decision_interval,last_finalized_candle_at_utc,created_at_utc,recovery_reason \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session {session_id}"))
            })?;
        if !records_candles_while_fenced(&session.0, session.5.as_deref()) {
            return Err(LabError::Conflict(
                "automation session is not running; no candle was processed".into(),
            ));
        }
        let market = MarketId::parse_upbit(&session.1)?;
        let interval = parse_interval(&session.2)?;
        if observation.candle.market != market.code()
            || observation.candle.interval != interval
            || observation.candle.open_time_utc >= observation.candle.close_time_utc
            || observation.candle.close_time_utc.0 - observation.candle.open_time_utc.0
                != interval.duration()
        {
            return Err(LabError::DataCorrupt(
                "automation candle market or interval differs from frozen session".into(),
            ));
        }
        if let Some(existing_digest) = transaction
            .query_row(
                "SELECT content_digest,checkpoint_json FROM automation_candles \
                 WHERE session_id=?1 AND close_time_utc=?2",
                params![
                    session_id.as_str(),
                    observation.candle.close_time_utc.to_rfc3339()
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?
        {
            if existing_digest.0 == observation.content_digest.as_str()
                && existing_digest.1 == checkpoint_json
            {
                return Ok(false);
            }
            set_automation_recovery(
                &transaction,
                session_id,
                "CONFLICTING_CANDLE_AT_SAME_CLOSE_TIME",
                received_at,
            )?;
            transaction.commit().map_err(sql_error)?;
            return Ok(false);
        }
        let last_close = session
            .3
            .as_deref()
            .map(UtcTimestamp::parse_rfc3339)
            .transpose()?;
        if last_close.is_some_and(|close| observation.candle.close_time_utc <= close) {
            return Err(LabError::Conflict(
                "automation candle is older than the durable close cursor".into(),
            ));
        }
        let boundary = candle_gap::CursorBoundary {
            session_id,
            market: &market,
            interval,
            last_close,
            started_at: UtcTimestamp::parse_rfc3339(&session.4)?,
        };
        let absence_spans = match candle_gap::admit_candle(
            &transaction,
            &self.raw,
            &boundary,
            observation,
            received_at,
        )? {
            candle_gap::CandleAdmission::Accept(spans) => spans,
            candle_gap::CandleAdmission::Await => {
                return Err(candle_gap::awaiting_confirmation(&market, interval));
            }
            candle_gap::CandleAdmission::Recover(reason) => {
                set_automation_recovery(&transaction, session_id, reason, received_at)?;
                transaction.commit().map_err(sql_error)?;
                return Ok(false);
            }
        };
        transaction
            .execute(
                "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    session_id.as_str(),
                    observation.id.as_str(),
                    observation.candle.close_time_utc.to_rfc3339(),
                    observation.content_digest.as_str(),
                    serde_json::to_string(&observation).map_err(json_error)?,
                    checkpoint_json,
                ],
            )
            .map_err(sql_error)?;
        transaction
            .execute(
                "UPDATE automation_sessions SET checkpoint_json=?1,last_finalized_candle_at_utc=?2, \
                 last_feed_received_at_utc=?3,updated_at_utc=?3 WHERE session_id=?4 \
                 AND (state='RUNNING' OR (state='PAUSED' AND (recovery_reason IS NULL OR recovery_reason IN ('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK','LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION'))) OR (state='NEEDS_RECONCILIATION' AND recovery_reason IN ('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK','LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION','ORDER_READBACK_REQUIRED')))",
                params![
                    checkpoint_json,
                    observation.candle.close_time_utc.to_rfc3339(),
                    received_at.to_rfc3339(),
                    session_id.as_str(),
                ],
            )
            .map_err(sql_error)?;
        let mut candle_detail = serde_json::json!({
            "observation_id": observation.id,
            "close_time_utc": observation.candle.close_time_utc,
            "content_digest": observation.content_digest
        });
        if let Some(preparation) = preparation {
            candle_detail["preparation"] = serde_json::to_value(preparation)?;
        }
        if !absence_spans.is_empty() {
            candle_detail["provider_absence_proof_ids"] =
                serde_json::to_value(candle_gap::proof_ids(&absence_spans)?)?;
        }
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::CandleObserved,
            received_at,
            candle_detail,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(true)
    }

    /// Commit the completed candle, post-evaluation checkpoint, and resulting
    /// signal/intent in one transaction. A restart can therefore never advance
    /// the causal cursor while losing the decision that belongs to that candle.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // The full causal decision tuple must be validated and committed atomically.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_record_decision(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint_json: &str,
        intent_id: &AutomationIntentId,
        action: &str,
        evaluation_json: &serde_json::Value,
        received_at: UtcTimestamp,
    ) -> Result<bool, LabError> {
        self.automation_record_decision_with_rejection(
            session_id,
            observation,
            checkpoint_json,
            intent_id,
            action,
            evaluation_json,
            received_at,
            None,
        )
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)] // The causal snapshot and terminal disposition share one transaction.
    pub fn automation_record_decision_with_rejection(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint_json: &str,
        intent_id: &AutomationIntentId,
        action: &str,
        evaluation_json: &serde_json::Value,
        received_at: UtcTimestamp,
        rejection_reason: Option<&str>,
    ) -> Result<bool, LabError> {
        if rejection_reason.is_some_and(|reason| reason.is_empty() || reason.len() > 2_048) {
            return Err(LabError::InvalidConfig(
                "automation decision rejection reason exceeds bounds".into(),
            ));
        }
        if checkpoint_json.len() > 2_000_000 {
            return Err(LabError::ResourceLimit(
                "automation evaluator checkpoint exceeds 2 MiB".into(),
            ));
        }
        let _: serde_json::Value = serde_json::from_str(checkpoint_json).map_err(json_error)?;
        if !matches!(action, "BUY" | "SELL" | "HOLD") {
            return Err(LabError::InvalidConfig(
                "invalid automation intent action".into(),
            ));
        }
        if !observation.candle.completed
            || observation.candle.close_time_utc > received_at
            || observation.content_digest != observation_digest(&observation.candle)?
            || observation.id != ObservationId::from_seed(observation.content_digest.as_str())
        {
            return Err(LabError::DataCorrupt(
                "automation candle is incomplete, future-dated, or has mismatched identity".into(),
            ));
        }
        let evaluation_digest = ContentHash::of_value(evaluation_json)?;
        let evaluation_text = serde_json::to_string(evaluation_json).map_err(json_error)?;
        let candle_text = serde_json::to_string(observation).map_err(json_error)?;
        let close_text = observation.candle.close_time_utc.to_rfc3339();
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let session = transaction
            .query_row(
                "SELECT state,market,decision_interval,last_finalized_candle_at_utc,created_at_utc,recovery_reason,mode \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session {session_id}"))
            })?;
        if !records_candles_while_fenced(&session.0, session.5.as_deref()) {
            return Err(LabError::Conflict(
                "automation session is not running; no decision was processed".into(),
            ));
        }
        // A paused or fenced session only keeps its candle cursor current: it
        // never records a trade intent, except a hard-stop sell under the
        // account-flow fence or an unreasoned pause (see `protective_exit`).
        if protective_exit::is_protective_evaluation(evaluation_json) {
            if action != "SELL" {
                return Err(LabError::Conflict(
                    "a protective stop decision is a SELL only".into(),
                ));
            }
            protective_exit::ensure_protective_scope(&transaction, session_id)?;
        } else if (session.0 == "PAUSED"
            || matches!(
                session.5.as_deref(),
                Some(ACCOUNT_FLOW_RECONCILIATION_REASON | "ORDER_READBACK_REQUIRED")
            ) && session.0 != "RUNNING")
            && action != "HOLD"
        {
            return Err(LabError::Conflict(
                "a fenced session records no trade decision".into(),
            ));
        }
        let market = MarketId::parse_upbit(&session.1)?;
        let interval = parse_interval(&session.2)?;
        if observation.candle.market != market.code()
            || observation.candle.interval != interval
            || observation.candle.open_time_utc >= observation.candle.close_time_utc
            || observation.candle.close_time_utc.0 - observation.candle.open_time_utc.0
                != interval.duration()
        {
            return Err(LabError::DataCorrupt(
                "automation candle market or interval differs from frozen session".into(),
            ));
        }

        let existing_candle = transaction
            .query_row(
                "SELECT observation_id,close_time_utc,content_digest,checkpoint_json FROM automation_candles \
                 WHERE session_id=?1 AND (observation_id=?2 OR close_time_utc=?3)",
                params![session_id.as_str(), observation.id.as_str(), close_text],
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
            .map_err(sql_error)?;
        let mut inserted_candle = false;
        if let Some((existing_id, existing_close, existing_digest, existing_checkpoint)) =
            existing_candle
        {
            if existing_id != observation.id.as_str()
                || existing_close != close_text
                || existing_digest != observation.content_digest.as_str()
                || existing_checkpoint != checkpoint_json
            {
                set_automation_recovery(
                    &transaction,
                    session_id,
                    "CONFLICTING_CANDLE_AT_SAME_CLOSE_TIME",
                    received_at,
                )?;
                transaction.commit().map_err(sql_error)?;
                return Ok(false);
            }
        } else {
            let last_close = session
                .3
                .as_deref()
                .map(UtcTimestamp::parse_rfc3339)
                .transpose()?;
            if last_close.is_some_and(|close| observation.candle.close_time_utc <= close) {
                return Err(LabError::Conflict(
                    "automation candle is older than the durable close cursor".into(),
                ));
            }
            let boundary = candle_gap::CursorBoundary {
                session_id,
                market: &market,
                interval,
                last_close,
                started_at: UtcTimestamp::parse_rfc3339(&session.4)?,
            };
            let absence_spans = match candle_gap::admit_candle(
                &transaction,
                &self.raw,
                &boundary,
                observation,
                received_at,
            )? {
                candle_gap::CandleAdmission::Accept(spans) => spans,
                candle_gap::CandleAdmission::Await => {
                    return Err(candle_gap::awaiting_confirmation(&market, interval));
                }
                candle_gap::CandleAdmission::Recover(reason) => {
                    set_automation_recovery(&transaction, session_id, reason, received_at)?;
                    transaction.commit().map_err(sql_error)?;
                    return Ok(false);
                }
            };
            transaction
                .execute(
                    "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                     VALUES (?1,?2,?3,?4,?5,?6)",
                    params![
                        session_id.as_str(),
                        observation.id.as_str(),
                        close_text,
                        observation.content_digest.as_str(),
                        candle_text,
                        checkpoint_json,
                    ],
                )
                .map_err(sql_error)?;
            transaction
                .execute(
                    "UPDATE automation_sessions SET checkpoint_json=?1,last_finalized_candle_at_utc=?2, \
                     last_feed_received_at_utc=?3,updated_at_utc=?3 WHERE session_id=?4 \
                     AND (state='RUNNING' OR (state='PAUSED' AND (recovery_reason IS NULL OR recovery_reason IN ('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK','LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION'))) OR (state='NEEDS_RECONCILIATION' AND recovery_reason IN ('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK','LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION','ORDER_READBACK_REQUIRED')))",
                    params![
                        checkpoint_json,
                        observation.candle.close_time_utc.to_rfc3339(),
                        received_at.to_rfc3339(),
                        session_id.as_str(),
                    ],
                )
                .map_err(sql_error)?;
            let mut candle_detail = serde_json::json!({"observation_id":observation.id,"close_time_utc":observation.candle.close_time_utc,
                "content_digest":observation.content_digest});
            if !absence_spans.is_empty() {
                candle_detail["provider_absence_proof_ids"] =
                    serde_json::to_value(candle_gap::proof_ids(&absence_spans)?)?;
            }
            insert_event(
                &transaction,
                session_id,
                next_event_sequence(&transaction, session_id)?,
                AutomationEventKind::CandleObserved,
                received_at,
                candle_detail,
            )?;
            inserted_candle = true;
        }

        let prior_for_observation = transaction
            .query_row(
                "SELECT intent_id,action,evaluation_json FROM automation_intents \
                 WHERE session_id=?1 AND observation_id=?2",
                params![session_id.as_str(), observation.id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        if let Some((prior_id, prior_action, prior_evaluation)) = prior_for_observation {
            let prior_value: serde_json::Value =
                serde_json::from_str(&prior_evaluation).map_err(json_error)?;
            if prior_id != intent_id.as_str()
                || prior_action != action
                || ContentHash::of_value(&prior_value)? != evaluation_digest
            {
                return Err(LabError::Conflict(
                    "automation observation already has a different durable decision".into(),
                ));
            }
            if inserted_candle {
                return Err(LabError::DataCorrupt(
                    "new candle unexpectedly already had a durable intent".into(),
                ));
            }
            transaction.commit().map_err(sql_error)?;
            return Ok(false);
        }
        let outstanding_intents: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM automation_intents WHERE session_id=?1 AND state='PENDING'",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        if outstanding_intents != 0 {
            return Err(LabError::Conflict(
                "resolve the exact pending strategy intent before advancing this session's candle cursor".into(),
            ));
        }
        let intent_id_exists = transaction
            .query_row(
                "SELECT 1 FROM automation_intents WHERE intent_id=?1",
                [intent_id.as_str()],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?
            .is_some();
        if intent_id_exists {
            return Err(LabError::Conflict(
                "automation intent identifier is already bound to another decision".into(),
            ));
        }
        let rejection_reason = rejection_reason.filter(|_| session.6 == "LIVE");
        let state = if action == "HOLD" {
            "NO_ACTION"
        } else if rejection_reason.is_some() {
            "REJECTED"
        } else {
            "PENDING"
        };
        transaction
            .execute(
                "INSERT INTO automation_intents(intent_id,session_id,observation_id,decision_time_utc,action,state,evaluation_json,created_at_utc) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    intent_id.as_str(),
                    session_id.as_str(),
                    observation.id.as_str(),
                    close_text,
                    action,
                    state,
                    evaluation_text,
                    received_at.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::SignalObserved,
            received_at,
            serde_json::json!({"intent_id":intent_id,"action":action,"decision_time_utc":observation.candle.close_time_utc,
                "evaluation_digest":evaluation_digest}),
        )?;
        if state == "REJECTED" {
            insert_event(
                &transaction,
                session_id,
                next_event_sequence(&transaction, session_id)?,
                AutomationEventKind::IntentRejected,
                received_at,
                serde_json::json!({"intent_id":intent_id,"reason":rejection_reason,"pre_send":true}),
            )?;
        }
        transaction.commit().map_err(sql_error)?;
        Ok(true)
    }

    /// Persist an updated evaluator checkpoint (for example, a ratcheted
    /// `episode_peak_price`) without advancing `last_finalized_candle_at_utc`
    /// or `sequence`.
    ///
    /// # Errors
    /// Rejects oversized or malformed JSON checkpoints and propagates SQLite failures.
    pub fn automation_update_checkpoint_json(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        checkpoint_json: &str,
        now: UtcTimestamp,
    ) -> Result<(), LabError> {
        if checkpoint_json.len() > 2_000_000 {
            return Err(LabError::ResourceLimit(
                "automation evaluator checkpoint exceeds 2 MiB".into(),
            ));
        }
        let _: serde_json::Value = serde_json::from_str(checkpoint_json).map_err(json_error)?;
        let changed = self
            .connection
            .execute(
                "UPDATE automation_sessions SET checkpoint_json=?1,updated_at_utc=?2 \
                 WHERE session_id=?3 AND state!='STOPPED'",
                params![checkpoint_json, now.to_rfc3339(), session_id.as_str()],
            )
            .map_err(sql_error)?;
        if changed == 0 {
            return Err(LabError::Conflict(format!(
                "automation session {session_id} is stopped or missing; checkpoint was not updated"
            )));
        }
        Ok(())
    }

    /// Persist a real-time intrabar protection decision on a strict interior
    /// whole-second timestamp without modifying `last_finalized_candle_at_utc`.
    /// Returns `Ok(None)` when another intent is already pending or no interior
    /// second is available yet.
    ///
    /// # Errors
    /// Propagates validation, scope, and SQLite persistence errors.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn automation_record_intrabar_decision(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        mark_price: PriceKrw,
        checkpoint_json: &str,
        action: &str,
        mut evaluation_json: serde_json::Value,
        received_at: UtcTimestamp,
        rejection_reason: Option<&str>,
    ) -> Result<Option<AutomationIntentId>, LabError> {
        if !is_intrabar_or_tactical_evaluation(&evaluation_json) {
            return Err(LabError::InvalidConfig(
                "intrabar decision requires an intrabar_protection or tactical_order marker".into(),
            ));
        }
        if !matches!(action, "BUY" | "SELL") {
            return Err(LabError::InvalidConfig(
                "intrabar decision action must be BUY or SELL".into(),
            ));
        }
        if rejection_reason.is_some_and(|reason| reason.is_empty() || reason.len() > 2_048) {
            return Err(LabError::InvalidConfig(
                "automation decision rejection reason exceeds bounds".into(),
            ));
        }
        if checkpoint_json.len() > 2_000_000 {
            return Err(LabError::ResourceLimit(
                "automation evaluator checkpoint exceeds 2 MiB".into(),
            ));
        }
        let _: serde_json::Value = serde_json::from_str(checkpoint_json).map_err(json_error)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let session = transaction
            .query_row(
                "SELECT state,market,decision_interval,last_finalized_candle_at_utc,mode \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session {session_id}"))
            })?;
        if session.4 != "LIVE" {
            return Err(LabError::Conflict(
                "intrabar protection decisions apply only to LIVE sessions".into(),
            ));
        }
        if session.0 != "RUNNING" {
            if action == "SELL" && protective_exit::is_protective_evaluation(&evaluation_json) {
                protective_exit::ensure_protective_scope(&transaction, session_id)?;
            } else {
                return Err(LabError::Conflict(
                    "automation session is not running; intrabar decision was not recorded".into(),
                ));
            }
        }
        let outstanding_intents: i64 = transaction
            .query_row(
                "SELECT COUNT(*) FROM automation_intents WHERE session_id=?1 AND state='PENDING'",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        if outstanding_intents != 0 {
            return Ok(None);
        }
        let market = MarketId::parse_upbit(&session.1)?;
        let interval = parse_interval(&session.2)?;
        let last_finalized = session
            .3
            .as_deref()
            .map(UtcTimestamp::parse_rfc3339)
            .transpose()?;
        let Some(interior_time) = pick_interior_decision_timestamp(
            &transaction,
            session_id,
            interval,
            last_finalized,
            received_at,
        )?
        else {
            return Ok(None);
        };
        evaluation_json["decision_time_utc"] = serde_json::json!(interior_time);
        let observation =
            build_synthetic_intrabar_observation(&market, interval, interior_time, mark_price)?;
        let intent_id = AutomationIntentId::from_seed(&format!(
            "{}:{}",
            session_id.as_str(),
            observation.id.as_str()
        ));
        let evaluation_digest = ContentHash::of_value(&evaluation_json)?;
        let evaluation_text = serde_json::to_string(&evaluation_json).map_err(json_error)?;
        let candle_text = serde_json::to_string(&observation).map_err(json_error)?;
        let close_text = interior_time.to_rfc3339();
        let state = if rejection_reason.is_some() {
            "REJECTED"
        } else {
            "PENDING"
        };
        transaction
            .execute(
                "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    session_id.as_str(),
                    observation.id.as_str(),
                    close_text,
                    observation.content_digest.as_str(),
                    candle_text,
                    checkpoint_json,
                ],
            )
            .map_err(sql_error)?;
        transaction
            .execute(
                "INSERT INTO automation_synthetic_observations(session_id,observation_id) \
                 VALUES (?1,?2)",
                params![session_id.as_str(), observation.id.as_str()],
            )
            .map_err(sql_error)?;
        // Intentionally leaves `last_finalized_candle_at_utc` untouched so finalized bar
        // cursors and `verify_checkpoint_cursor` stay strictly invariant.
        transaction
            .execute(
                "UPDATE automation_sessions SET checkpoint_json=?1,last_feed_received_at_utc=?2, \
                 updated_at_utc=?2 WHERE session_id=?3",
                params![
                    checkpoint_json,
                    received_at.to_rfc3339(),
                    session_id.as_str()
                ],
            )
            .map_err(sql_error)?;
        transaction
            .execute(
                "INSERT INTO automation_intents(intent_id,session_id,observation_id,decision_time_utc,action,state,evaluation_json,created_at_utc) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    intent_id.as_str(),
                    session_id.as_str(),
                    observation.id.as_str(),
                    close_text,
                    action,
                    state,
                    evaluation_text,
                    received_at.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::SignalObserved,
            received_at,
            serde_json::json!({
                "intent_id": intent_id,
                "action": action,
                "decision_time_utc": interior_time,
                "evaluation_digest": evaluation_digest,
                "intrabar": true,
            }),
        )?;
        if state == "REJECTED" {
            insert_event(
                &transaction,
                session_id,
                next_event_sequence(&transaction, session_id)?,
                AutomationEventKind::IntentRejected,
                received_at,
                serde_json::json!({"intent_id": intent_id, "reason": rejection_reason, "pre_send": true}),
            )?;
        }
        transaction.commit().map_err(sql_error)?;
        Ok(Some(intent_id))
    }

    /// Atomically commit a `TacticalOrder` command receipt (under `request_id`
    /// idempotency + `expected_sequence` CAS) and persist its interior-timestamp
    /// pending intent for immediate admission through all LIVE risk/liquidity rails.
    ///
    /// # Errors
    /// Rejects non-LIVE/non-RUNNING sessions, stale sequences, concurrent pending
    /// work, sell sizes exceeding session-owned coins, or missing LIVE exit guarantees.
    #[allow(clippy::too_many_lines)]
    pub fn automation_record_tactical_order_with_policy(
        &mut self,
        write: &AutomationSessionWrite,
        mark_price: PriceKrw,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<(AutomationSessionCommandResponse, AutomationIntentId), LabError> {
        let AutomationSessionWrite::TacticalOrder {
            request_id,
            session_id,
            expected_sequence,
            side,
            quote_amount_krw,
            volume,
            sell_fraction,
            rationale,
        } = write
        else {
            return Err(LabError::Internal(
                "automation_record_tactical_order_with_policy received a non-tactical write".into(),
            ));
        };
        let digest = request_digest(write, None)?;
        let result =
            (|| -> Result<(AutomationSessionCommandResponse, AutomationIntentId), LabError> {
                write.validate_tactical_order()?;
                if mark_price.get() <= Decimal::ZERO {
                    return Err(LabError::InvalidConfig(
                        "tactical_order mark price must be positive".into(),
                    ));
                }
                let transaction = self.connection.transaction().map_err(sql_error)?;
                let view =
                    load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
                        .ok_or_else(|| {
                            LabError::InvalidConfig(format!(
                                "unknown automation session: {session_id}"
                            ))
                        })?;
                if view.mode != AutomationSessionMode::Live {
                    return Err(LabError::InvalidConfig(
                        "tactical_order applies only to LIVE automation sessions".into(),
                    ));
                }
                if view.sequence != *expected_sequence {
                    return Err(LabError::Conflict(format!(
                        "automation session sequence conflict for {session_id}: expected {expected_sequence}, current {}",
                        view.sequence
                    )));
                }
                if view.state != AutomationSessionState::Running {
                    return Err(LabError::Conflict(format!(
                        "tactical_order requires a RUNNING LIVE session (current state: {:?})",
                        view.state
                    )));
                }
                let pending_intents: i64 = transaction
                .query_row(
                    "SELECT COUNT(*) FROM automation_intents WHERE session_id=?1 AND state='PENDING'",
                    [session_id.as_str()],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
                if pending_intents != 0 {
                    return Err(LabError::Conflict(
                        "session already has a pending intent awaiting admission".into(),
                    ));
                }
                let open_orders: i64 = transaction
                    .query_row(
                        "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1 \
                     AND state NOT IN ('FILLED','CANCELLED','REJECTED')",
                        [session_id.as_str()],
                        |row| row.get(0),
                    )
                    .map_err(sql_error)?;
                if open_orders != 0 {
                    return Err(LabError::Conflict(
                        "session already has an open or unresolved order".into(),
                    ));
                }
                let planned_sell_volume = match side {
                    AutomationSide::Bid => {
                        if let Some(detail) = missing_exit_guarantee(&view.risk) {
                            return Err(LabError::Conflict(format!(
                                "LIVE_ENTRY_EXIT_GUARANTEE_MISSING: tactical BID {detail}"
                            )));
                        }
                        if !inside_active_window(view.active_from, view.active_until, now) {
                            return Err(LabError::Conflict("OUTSIDE_ACTIVE_WINDOW".into()));
                        }
                        None
                    }
                    AutomationSide::Ask => {
                        let own = account_flow::session_releasable_quantity(
                            &transaction,
                            &view.account_identity,
                            &view.market,
                            session_id.as_str(),
                        )?;
                        if own <= Decimal::ZERO {
                            return Err(LabError::Conflict(
                                "NO_SESSION_OWNED_SELLABLE_QUANTITY".into(),
                            ));
                        }
                        let raw_vol = match (volume, sell_fraction) {
                            (Some(explicit), None) => {
                                if explicit.get() > own {
                                    return Err(LabError::Conflict(format!(
                                        "tactical_order ASK volume {} exceeds session releasable quantity {}",
                                        explicit.get().normalize(),
                                        own.normalize()
                                    )));
                                }
                                explicit.get().round_dp_with_strategy(
                                    8,
                                    rust_decimal::RoundingStrategy::ToZero,
                                )
                            }
                            (None, Some(fraction)) => own
                                .checked_mul(fraction.get())
                                .ok_or_else(|| {
                                    LabError::AccountingInvariant(
                                        "tactical sell volume overflow".into(),
                                    )
                                })?
                                .round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero)
                                .min(own),
                            _ => {
                                return Err(LabError::InvalidConfig(
                                    "tactical_order ASK requires volume XOR sell_fraction".into(),
                                ));
                            }
                        };
                        if raw_vol <= Decimal::ZERO {
                            return Err(LabError::Conflict(
                                "tactical_order ASK sell volume rounded to zero".into(),
                            ));
                        }
                        Some(AssetQuantity::new(raw_vol)?)
                    }
                };
                let Some(interior_time) = pick_interior_decision_timestamp(
                    &transaction,
                    session_id,
                    view.decision_interval,
                    view.last_finalized_candle_at,
                    now,
                )?
                else {
                    return Err(LabError::Conflict(
                    "tactical_order arrived on the exact finalized candle second; retry in 1 second"
                        .into(),
                ));
                };
                let observation = build_synthetic_intrabar_observation(
                    &view.market,
                    view.decision_interval,
                    interior_time,
                    mark_price,
                )?;
                let intent_id = AutomationIntentId::from_seed(&format!(
                    "{}:{}",
                    session_id.as_str(),
                    observation.id.as_str()
                ));
                let action_str = match side {
                    AutomationSide::Bid => "BUY",
                    AutomationSide::Ask => "SELL",
                };
                let target_weight = match side {
                    AutomationSide::Bid => Weight::new(Decimal::ONE)?,
                    AutomationSide::Ask => Weight::new(Decimal::ZERO)?,
                };
                let evaluation_json = serde_json::json!({
                    "decision_time_utc": interior_time,
                    "constrained_target_weight": target_weight,
                    "reasons": ["TACTICAL_ORDER"],
                    TACTICAL_ORDER_MARKER: {
                        "request_id": request_id,
                        "side": side,
                        "quote_amount_krw": quote_amount_krw,
                        "volume": volume,
                        "sell_fraction": sell_fraction,
                        "planned_sell_volume": planned_sell_volume,
                        "mark_price_krw": mark_price,
                        "rationale": rationale.trim(),
                    }
                });
                let evaluation_digest = ContentHash::of_value(&evaluation_json)?;
                let evaluation_text =
                    serde_json::to_string(&evaluation_json).map_err(json_error)?;
                let candle_text = serde_json::to_string(&observation).map_err(json_error)?;
                let close_text = interior_time.to_rfc3339();
                let checkpoint_json: String = transaction
                    .query_row(
                        "SELECT checkpoint_json FROM automation_sessions WHERE session_id=?1",
                        [session_id.as_str()],
                        |row| row.get(0),
                    )
                    .map_err(sql_error)?;
                let next_sequence = view.sequence.checked_add(1).ok_or_else(|| {
                    LabError::ResourceLimit("automation session sequence exhausted".into())
                })?;
                let updated = transaction
                    .execute(
                        "UPDATE automation_sessions SET sequence=?1,last_feed_received_at_utc=?2, \
                     updated_at_utc=?2 WHERE session_id=?3 AND sequence=?4",
                        params![
                            to_sql_u64(next_sequence)?,
                            now.to_rfc3339(),
                            session_id.as_str(),
                            to_sql_u64(*expected_sequence)?,
                        ],
                    )
                    .map_err(sql_error)?;
                if updated != 1 {
                    return Err(LabError::Conflict(
                        "automation session changed during tactical_order compare-and-swap".into(),
                    ));
                }
                transaction
                .execute(
                    "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                     VALUES (?1,?2,?3,?4,?5,?6)",
                    params![
                        session_id.as_str(),
                        observation.id.as_str(),
                        close_text,
                        observation.content_digest.as_str(),
                        candle_text,
                        checkpoint_json,
                    ],
                )
                .map_err(sql_error)?;
                transaction
                    .execute(
                        "INSERT INTO automation_synthetic_observations(session_id,observation_id) \
                     VALUES (?1,?2)",
                        params![session_id.as_str(), observation.id.as_str()],
                    )
                    .map_err(sql_error)?;
                transaction
                .execute(
                    "INSERT INTO automation_intents(intent_id,session_id,observation_id,decision_time_utc,action,state,evaluation_json,created_at_utc) \
                     VALUES (?1,?2,?3,?4,?5,'PENDING',?6,?7)",
                    params![
                        intent_id.as_str(),
                        session_id.as_str(),
                        observation.id.as_str(),
                        close_text,
                        action_str,
                        evaluation_text,
                        now.to_rfc3339(),
                    ],
                )
                .map_err(sql_error)?;
                insert_event(
                    &transaction,
                    session_id,
                    next_event_sequence(&transaction, session_id)?,
                    AutomationEventKind::SignalObserved,
                    now,
                    serde_json::json!({
                        "intent_id": intent_id,
                        "action": action_str,
                        "decision_time_utc": interior_time,
                        "evaluation_digest": evaluation_digest,
                        "tactical_order": true,
                        "request_id": request_id,
                    }),
                )?;
                let updated_view =
                    load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
                        .ok_or_else(|| {
                            LabError::DataCorrupt(
                                "tactical automation session cannot be read back".into(),
                            )
                        })?;
                let receipt = AutomationSessionReceipt {
                    request_id: request_id.clone(),
                    action: AutomationAction::TacticalOrder,
                    outcome: AutomationCommandOutcome::Applied,
                    sequence: next_sequence,
                    observed_at_utc: now,
                    reason: Some(format!(
                        "Tactical {action_str} intent {} queued for immediate admission",
                        intent_id.as_str()
                    )),
                };
                let response = AutomationSessionCommandResponse {
                    session: updated_view,
                    receipt,
                    order: None,
                    baseline: None,
                    stop_report: None,
                    account_flow_acknowledgement: None,
                };
                insert_request(
                    &transaction,
                    request_id,
                    session_id,
                    AutomationAction::TacticalOrder,
                    &digest,
                    &response,
                    now,
                )?;
                transaction.commit().map_err(sql_error)?;
                Ok((response, intent_id))
            })();
        if let Err(error) = &result
            && is_terminal_automation_rejection(error)
        {
            self.automation_reject_request(request_id, &digest, &error.to_string())?;
        }
        result
    }
}
