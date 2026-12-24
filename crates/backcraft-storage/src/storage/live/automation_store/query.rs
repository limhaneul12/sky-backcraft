//! Read side of the automation store: request readback, session and runtime views,
//! due-session scan, event/ledger pages, baseline status, pending intent/order queues,
//! order readback targets, and the `load_view` session projection.

use super::{
    AccountRiskProjectionInput, MAX_AUTOMATION_PAGE, Store, account_flow, account_market_episode,
    adoption_approval, from_sql_u64, json_error, load_account_day_baseline_view,
    load_account_risk_projection, load_fills, load_legacy_mock_baseline_view, load_order_view,
    load_orders, parse_decimal, parse_event_kind, parse_interval, parse_mode, parse_order_state,
    parse_request_state, parse_state, protective_exit, sql_error, terminal_state_names_json,
    to_sql_u64,
};
use backcraft_contracts::{
    AssetQuantity, AutomationAccountDayBaselineStatus, AutomationEvent, AutomationEventPage,
    AutomationIntentId, AutomationLedgerPage, AutomationOrderIdentifier, AutomationOrderRequest,
    AutomationOrderView, AutomationRiskPolicy, AutomationSessionMode, AutomationSessionPage,
    AutomationSessionQuery, AutomationSessionRequestReadback, AutomationSessionState,
    AutomationSessionView, AutomationSessionWrite, CandleObservation, FrozenPolicyRevision,
    LabError, MarketId, ObservationId, PolicyRevisionRef, RequestId, UtcTimestamp,
    observation_digest, parse_day_start_utc, validate_frozen_policy,
};
use backcraft_engine::automation::{
    AutomationDueSessionCursor, AutomationDueSessionPage, AutomationPendingIntent,
    AutomationPendingLifecycleRequest, AutomationPendingOrder, AutomationRuntimeRecord,
};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{Connection, OptionalExtension, params};
use rust_decimal::Decimal;

impl Store {
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_baseline_status_with_policy(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        day_utc: Option<&str>,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationAccountDayBaselineStatus, LabError> {
        let view =
            self.automation_get_session_with_policy(session_id, now, live_execution_policy)?;
        let current_day = now.0.format("%Y-%m-%d").to_string();
        let target_day = match day_utc {
            Some(day) => {
                parse_day_start_utc(day)?;
                day.to_owned()
            }
            None => current_day.clone(),
        };
        let baseline =
            load_account_day_baseline_view(&self.connection, &view.account_identity, &target_day)?;
        let legacy_mock_baseline = if baseline.is_none() {
            if target_day == current_day {
                view.account_risk
                    .as_ref()
                    .and_then(|risk| risk.legacy_mock_baseline.clone())
            } else {
                load_legacy_mock_baseline_view(
                    &self.connection,
                    &view.account_identity,
                    view.mode,
                    &target_day,
                    now,
                )?
            }
        } else {
            None
        };
        let mut block_reasons = Vec::new();
        if target_day == current_day
            && let Some(risk) = &view.account_risk
        {
            block_reasons.extend(risk.admission_block_reasons.clone());
        }
        match &baseline {
            None => {
                if legacy_mock_baseline.is_none()
                    && !block_reasons
                        .iter()
                        .any(|r| r == "DAILY_START_BASELINE_MISSING")
                {
                    block_reasons.push("DAILY_START_BASELINE_MISSING".into());
                }
            }
            Some(record) if !record.sufficient_for_risk_admission => {
                if !block_reasons
                    .iter()
                    .any(|r| r == "DAILY_START_BASELINE_BLOCKED")
                {
                    block_reasons.push("DAILY_START_BASELINE_BLOCKED".into());
                }
                for reason in &record.block_reasons {
                    let prefixed = format!("BASELINE:{reason}");
                    if !block_reasons.contains(&prefixed) {
                        block_reasons.push(prefixed);
                    }
                }
            }
            Some(_) => {}
        }
        let has_risk_baseline = baseline
            .as_ref()
            .is_some_and(|record| record.sufficient_for_risk_admission)
            || legacy_mock_baseline.is_some();
        let admission_blocked = !block_reasons.is_empty() || !has_risk_baseline;
        Ok(AutomationAccountDayBaselineStatus {
            session_id: view.session_id,
            account_identity: view.account_identity,
            mode: view.mode,
            day_utc: target_day,
            admission_blocked,
            block_reasons,
            baseline,
            legacy_mock_baseline,
        })
    }

    /// Read the exact persisted response for a lifecycle request after an unknown reply.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_readback_request(
        &self,
        request_id: &RequestId,
    ) -> Result<AutomationSessionRequestReadback, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT state,response_json,reason FROM automation_session_requests WHERE request_id=?1",
                [request_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,Option<String>>(2)?)),
            )
            .optional()
            .map_err(sql_error)?;
        let Some((state, response_json, reason)) = row else {
            return Ok(AutomationSessionRequestReadback {
                request_id: request_id.clone(),
                state: backcraft_contracts::AutomationRequestReadbackState::NotRecorded,
                response: None,
                reason: Some("request is not durably recorded; outcome is unconfirmed".into()),
            });
        };
        let state = parse_request_state(&state)?;
        let response = response_json
            .map(|json| serde_json::from_str(&json).map_err(json_error))
            .transpose()?;
        Ok(AutomationSessionRequestReadback {
            request_id: request_id.clone(),
            state,
            response,
            reason,
        })
    }

    /// Recover bounded, locally applied lifecycle commands by their exact stored
    /// payload. Cancellation requests are deliberately excluded from this replay path,
    /// and so are account-flow acknowledgements: an operator-confirmed amount is never
    /// applied later on its own. A PENDING acknowledgement stays retryable by its
    /// request id and re-reads the account when retried.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_pending_lifecycle_requests(
        &self,
        limit: u32,
    ) -> Result<Vec<AutomationPendingLifecycleRequest>, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(
                "invalid pending automation lifecycle request limit".into(),
            ));
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT request_json,account_identity FROM automation_session_requests \
                 WHERE state='PENDING' AND action NOT IN ('CANCEL_ORDER','ACKNOWLEDGE_ACCOUNT_FLOW') \
                 ORDER BY created_at_utc,request_id LIMIT ?1",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([i64::from(limit)], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (write_json, account_identity) = row.map_err(sql_error)?;
            let write: AutomationSessionWrite =
                serde_json::from_str(&write_json).map_err(json_error)?;
            if matches!(
                write,
                AutomationSessionWrite::CancelOrder { .. }
                    | AutomationSessionWrite::AcknowledgeAccountFlow { .. }
            ) {
                return Err(LabError::DataCorrupt(
                    "cancel or account-flow acknowledgement appeared in local lifecycle request recovery"
                        .into(),
                ));
            }
            Ok(AutomationPendingLifecycleRequest {
                write,
                account_identity,
            })
        })
        .collect()
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_get_session(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationSessionView, LabError> {
        self.automation_get_session_with_policy(session_id, now, LiveExecutionPolicy::Disabled)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_session_mode(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
    ) -> Result<Option<AutomationSessionMode>, LabError> {
        let mode: Option<String> = self
            .connection
            .query_row(
                "SELECT mode FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        mode.as_deref().map(parse_mode).transpose()
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_get_session_with_policy(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionView, LabError> {
        load_view_with_policy(&self.connection, session_id, now, live_execution_policy)?.ok_or_else(
            || LabError::InvalidConfig(format!("unknown automation session: {session_id}")),
        )
    }

    /// LIVE sessions only, at most `limit` of them, with the flag true when
    /// more LIVE sessions exist. Sessions that are not terminal come first
    /// (see `super::is_terminal_session_state`), then newest first, so newer
    /// stopped sessions never push a running one past the bound. The ids are
    /// selected by `automation_sessions.mode` and the views built in one read
    /// transaction, so the roster is one snapshot and no MOCK session costs a
    /// view build.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_live_session_views(
        &self,
        limit: usize,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<(Vec<AutomationSessionView>, bool), LabError> {
        let fetch = i64::try_from(limit)
            .ok()
            .and_then(|limit| limit.checked_add(1))
            .ok_or_else(|| LabError::ResourceLimit("live session bound overflow".into()))?;
        let snapshot = self.connection.unchecked_transaction().map_err(sql_error)?;
        let mut ids = {
            let mut statement = snapshot
                .prepare(
                    "SELECT session_id FROM automation_sessions WHERE mode='LIVE' \
                     ORDER BY state IN (SELECT value FROM json_each(?2)), \
                     created_at_utc DESC, session_id ASC LIMIT ?1",
                )
                .map_err(sql_error)?;
            statement
                .query_map(params![fetch, terminal_state_names_json()?], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?
        };
        let truncated = ids.len() > limit;
        ids.truncate(limit);
        let views = ids
            .into_iter()
            .map(|id| {
                let id = backcraft_contracts::AutomationSessionId::new(id)?;
                load_view_with_policy(&snapshot, &id, now, live_execution_policy)?.ok_or_else(
                    || LabError::DataCorrupt(format!("automation session {id} vanished")),
                )
            })
            .collect::<Result<Vec<_>, LabError>>()?;
        snapshot.commit().map_err(sql_error)?;
        Ok((views, truncated))
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_list_sessions_with_policy(
        &self,
        offset: u32,
        limit: u32,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionPage, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(format!(
                "automation session page limit must be 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let total_i64: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM automation_sessions", [], |row| {
                row.get(0)
            })
            .map_err(sql_error)?;
        let total_count = u64::try_from(total_i64)
            .map_err(|_| LabError::DataCorrupt("negative automation session count".into()))?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT session_id FROM automation_sessions \
                 ORDER BY created_at_utc DESC, session_id ASC LIMIT ?1 OFFSET ?2",
            )
            .map_err(sql_error)?;
        let ids = statement
            .query_map(params![i64::from(limit) + 1, i64::from(offset)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        drop(statement);
        let has_more = ids.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        let mut ids = ids;
        if has_more {
            ids.truncate(usize::try_from(limit).map_err(|_| {
                LabError::ResourceLimit("automation page limit exceeds usize".into())
            })?);
        }
        let items = ids
            .into_iter()
            .map(|id| {
                let id = backcraft_contracts::AutomationSessionId::new(id)?;
                self.automation_get_session_with_policy(&id, now, live_execution_policy)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let returned_count = u64::try_from(items.len())
            .map_err(|_| LabError::ResourceLimit("automation page count overflow".into()))?;
        let next_offset =
            if has_more {
                Some(offset.checked_add(limit).ok_or_else(|| {
                    LabError::ResourceLimit("automation page offset overflow".into())
                })?)
            } else {
                None
            };
        Ok(AutomationSessionPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }

    pub(crate) fn automation_events(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        after_sequence: Option<u64>,
        limit: u32,
        tail: bool,
    ) -> Result<AutomationEventPage, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(format!(
                "automation event page limit must be 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        if !session_exists(&self.connection, session_id)? {
            return Err(LabError::InvalidConfig(format!(
                "unknown automation session: {session_id}"
            )));
        }
        let after = to_sql_u64(after_sequence.unwrap_or(0))?;
        let mut statement = self
            .connection
            .prepare(if tail {
                // The last `limit` events, still oldest first; never a further page.
                "SELECT sequence,kind,at_utc,detail_json FROM (SELECT * FROM \
                 automation_session_events WHERE session_id=?1 AND sequence>?2 \
                 ORDER BY sequence DESC LIMIT ?3) ORDER BY sequence ASC"
            } else {
                "SELECT sequence,kind,at_utc,detail_json FROM automation_session_events \
                 WHERE session_id=?1 AND sequence>?2 ORDER BY sequence ASC LIMIT ?3"
            })
            .map_err(sql_error)?;
        let fetch = i64::from(limit) + i64::from(!tail);
        let rows = statement
            .query_map(params![session_id.as_str(), after, fetch], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .map_err(sql_error)?;
        let rows = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
        drop(statement);
        let has_more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
        let mut events = rows
            .into_iter()
            .take(usize::try_from(limit).map_err(|_| {
                LabError::ResourceLimit("automation event limit exceeds usize".into())
            })?)
            .map(|(sequence, kind, at, detail)| {
                Ok(AutomationEvent {
                    session_id: session_id.clone(),
                    sequence: from_sql_u64(sequence)?,
                    kind: parse_event_kind(&kind)?,
                    at_utc: UtcTimestamp::parse_rfc3339(&at)?,
                    detail: serde_json::from_str(&detail).map_err(json_error)?,
                })
            })
            .collect::<Result<Vec<_>, LabError>>()?;
        let next_sequence = if has_more {
            events.last().map(|event| event.sequence)
        } else {
            None
        };
        Ok(AutomationEventPage {
            returned_count: u64::try_from(events.len())
                .map_err(|_| LabError::ResourceLimit("automation event count overflow".into()))?,
            total_count: None,
            items: std::mem::take(&mut events),
            next_cursor: next_sequence,
            next_sequence,
        })
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_runtime_record(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationRuntimeRecord, LabError> {
        self.automation_runtime_record_with_policy(session_id, now, LiveExecutionPolicy::Disabled)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_runtime_record_with_policy(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationRuntimeRecord, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT account_identity,frozen_policy_json,checkpoint_json \
                 FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(format!("unknown automation session: {session_id}"))
            })?;
        let frozen_policy: FrozenPolicyRevision =
            serde_json::from_str(&row.1).map_err(json_error)?;
        validate_frozen_policy(&frozen_policy)?;
        Ok(AutomationRuntimeRecord {
            view: self.automation_get_session_with_policy(
                session_id,
                now,
                live_execution_policy,
            )?,
            frozen_policy,
            account_identity: row.0,
            checkpoint_json: row.2,
        })
    }

    /// Return sessions requiring processing or venue reconciliation in stable order.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_due_sessions_with_policy(
        &self,
        now: UtcTimestamp,
        limit: u32,
        after: Option<&AutomationDueSessionCursor>,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationDueSessionPage, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(
                "invalid automation due-session limit".into(),
            ));
        }
        // A PAUSED session (also one paused under the account-flow fence) is
        // due for its hard stop only: it records no other trade decision.
        let due_predicate = "s.state IN ('RUNNING','NEEDS_RECONCILIATION') \
            OR (s.state='PAUSED' AND (s.recovery_reason IS NULL \
                OR s.recovery_reason='LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION')) \
            OR (s.state IN ('PAUSED','STOPPED') AND s.recovery_reason IN ( \
                'ORDER_READBACK_REQUIRED','PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK')) \
            OR EXISTS (SELECT 1 FROM automation_orders o WHERE o.session_id=s.session_id \
                       AND o.state NOT IN ('FILLED','CANCELLED','REJECTED'))";
        let count_sql = format!("SELECT COUNT(*) FROM automation_sessions s WHERE {due_predicate}");
        let total_count = self
            .connection
            .query_row(&count_sql, [], |row| row.get::<_, i64>(0))
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_count)?;
        let (query, params) = if let Some(cursor) = after {
            (
                format!(
                    "SELECT s.session_id FROM automation_sessions s WHERE ({due_predicate}) \
                     AND (s.updated_at_utc>?1 OR (s.updated_at_utc=?1 AND s.session_id>?2)) \
                     ORDER BY s.updated_at_utc ASC,s.session_id ASC LIMIT ?3"
                ),
                Some((
                    cursor.updated_at_utc.to_rfc3339(),
                    cursor.session_id.as_str().to_owned(),
                )),
            )
        } else {
            (
                format!(
                    "SELECT s.session_id FROM automation_sessions s WHERE ({due_predicate}) \
                     ORDER BY s.updated_at_utc ASC,s.session_id ASC LIMIT ?1"
                ),
                None,
            )
        };
        let mut statement = self.connection.prepare(&query).map_err(sql_error)?;
        let ids = match params {
            Some((timestamp, session_id)) => statement
                .query_map(params![timestamp, session_id, i64::from(limit)], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?,
            None => statement
                .query_map([i64::from(limit)], |row| row.get::<_, String>(0))
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?,
        };
        drop(statement);
        let sessions = ids
            .into_iter()
            .map(|raw| {
                let id = backcraft_contracts::AutomationSessionId::new(raw)?;
                self.automation_runtime_record_with_policy(&id, now, live_execution_policy)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let next_cursor = sessions.last().map(|record| AutomationDueSessionCursor {
            updated_at_utc: record.view.updated_at_utc,
            session_id: record.view.session_id.clone(),
        });
        Ok(AutomationDueSessionPage {
            sessions,
            total_count,
            next_cursor,
        })
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_ledger(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        after_sequence: Option<u64>,
        limit: u32,
    ) -> Result<AutomationLedgerPage, LabError> {
        if !(1..=MAX_AUTOMATION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(format!(
                "automation ledger page limit must be 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        if !session_exists(&self.connection, session_id)? {
            return Err(LabError::InvalidConfig(format!(
                "unknown automation session: {session_id}"
            )));
        }
        let offset = i64::try_from(after_sequence.unwrap_or(0))
            .map_err(|_| LabError::InvalidConfig("automation ledger offset is too large".into()))?;
        let orders = load_orders(&self.connection, session_id, limit, offset)?;
        let fills = load_fills(&self.connection, session_id, limit, offset)?;
        let next_sequence = if orders.len() == usize::try_from(limit).unwrap_or(usize::MAX)
            || fills.len() == usize::try_from(limit).unwrap_or(usize::MAX)
        {
            Some(after_sequence.unwrap_or(0).saturating_add(u64::from(limit)))
        } else {
            None
        };
        Ok(AutomationLedgerPage {
            orders,
            fills,
            next_cursor: next_sequence,
            next_sequence,
        })
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_query(
        &mut self,
        query: AutomationSessionQuery,
        now: UtcTimestamp,
    ) -> Result<serde_json::Value, LabError> {
        self.automation_query_with_policy(query, now, LiveExecutionPolicy::Disabled)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[allow(clippy::too_many_lines)] // One exhaustive dispatch over every AutomationSessionQuery action.
    pub fn automation_query_with_policy(
        &mut self,
        query: AutomationSessionQuery,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<serde_json::Value, LabError> {
        let value = match query {
            AutomationSessionQuery::List { cursor, limit } => {
                serde_json::to_value(self.automation_list_sessions_with_policy(
                    cursor.unwrap_or(0),
                    limit,
                    now,
                    live_execution_policy,
                )?)?
            }
            AutomationSessionQuery::Get { session_id } => serde_json::to_value(
                self.automation_get_session_with_policy(&session_id, now, live_execution_policy)?,
            )?,
            AutomationSessionQuery::Request { request_id } => {
                serde_json::to_value(self.automation_readback_request(&request_id)?)?
            }
            AutomationSessionQuery::Events {
                session_id,
                cursor,
                limit,
                tail,
            } => serde_json::to_value(self.automation_events(&session_id, cursor, limit, tail)?)?,
            AutomationSessionQuery::Ledger {
                session_id,
                cursor,
                limit,
            } => serde_json::to_value(self.automation_ledger(&session_id, cursor, limit)?)?,
            AutomationSessionQuery::Baseline {
                session_id,
                day_utc,
            } => serde_json::to_value(self.automation_baseline_status_with_policy(
                &session_id,
                day_utc.as_deref(),
                now,
                live_execution_policy,
            )?)?,
            AutomationSessionQuery::Decisions {
                session_id,
                cursor,
                limit,
            } => serde_json::to_value(self.automation_review_decisions(
                &session_id,
                cursor.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::Decision {
                session_id,
                intent_id,
            } => serde_json::to_value(self.automation_review_detail(&session_id, &intent_id)?)?,
            AutomationSessionQuery::PeriodReview {
                session_id,
                kst_date,
                period_start_utc,
                period_end_utc,
                ledger_version,
                offset,
                limit,
            } => serde_json::to_value(self.automation_review_period(
                &session_id,
                kst_date.as_deref(),
                period_start_utc,
                period_end_utc,
                ledger_version.as_ref(),
                offset,
                limit,
            )?)?,
            AutomationSessionQuery::ApprovalCheck {
                session_id,
                approval_id,
            } => serde_json::to_value(self.automation_approval_check(
                &session_id,
                approval_id.as_ref(),
                now,
            )?)?,
            AutomationSessionQuery::ApprovalGet { approval_id } => serde_json::to_value(
                self.automation_get_approval(&approval_id)?.ok_or_else(|| {
                    LabError::InvalidConfig(format!(
                        "unknown strategy adoption approval: {approval_id}"
                    ))
                })?,
            )?,
            AutomationSessionQuery::Approvals {
                account_identity,
                mode,
                cursor,
                limit,
            } => serde_json::to_value(self.automation_list_approvals(
                account_identity.as_deref(),
                mode,
                cursor.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::AdoptionPolicy {
                account_identity,
                mode,
            } => serde_json::to_value(self.automation_adoption_policy(&account_identity, mode)?)?,
            AutomationSessionQuery::AdoptionAudit {
                account_identity,
                session_id,
                cursor,
                limit,
            } => serde_json::to_value(self.automation_list_adoption_audit(
                account_identity.as_deref(),
                session_id.as_ref(),
                cursor.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::RejectedAdoptionRequests {
                account_identity,
                cursor,
                limit,
            } => serde_json::to_value(self.automation_list_rejected_adoption_requests(
                account_identity.as_deref(),
                cursor.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::AccountCapitalCap {
                account_identity,
                mode,
            } => serde_json::to_value(self.automation_account_capital_summary(
                &account_identity,
                mode,
                now,
            )?)?,
            AutomationSessionQuery::SessionCapital { session_id } => {
                serde_json::to_value(self.automation_session_capital_status(&session_id, now)?)?
            }
            AutomationSessionQuery::CapitalAllocations {
                account_identity,
                mode,
                include_recalled,
                cursor,
                limit,
            } => serde_json::to_value(self.automation_list_capital_allocations(
                account_identity.as_deref(),
                mode,
                include_recalled,
                cursor.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::CapitalEvents {
                account_identity,
                allocation_id,
                session_id,
                cursor,
                limit,
            } => serde_json::to_value(self.automation_list_capital_events(
                account_identity.as_deref(),
                allocation_id.as_ref(),
                session_id.as_ref(),
                cursor.unwrap_or(0),
                limit,
            )?)?,
            AutomationSessionQuery::Performance { .. }
            | AutomationSessionQuery::TradeEpisodes { .. }
            | AutomationSessionQuery::Dashboard { .. }
            | AutomationSessionQuery::DailySettlement { .. }
            | AutomationSessionQuery::ExportManifest { .. }
            | AutomationSessionQuery::ExportRead { .. } => {
                return Err(LabError::Internal(
                    "automation review reporting must run through JobService".into(),
                ));
            }
        };
        Ok(value)
    }

    pub(super) fn latest_account_market_mark(
        &self,
        account_identity: &str,
        market: &MarketId,
        now: UtcTimestamp,
        max_age_seconds: u32,
    ) -> Result<Decimal, LabError> {
        latest_account_market_mark_with_time(
            &self.connection,
            account_identity,
            market,
            now,
            max_age_seconds,
        )
        .map(|observation| observation.candle.close.get())
    }

    /// Return bounded, exact durable intents that still need risk admission.
    /// The caller must fetch fresh account/rules evidence before reserving them.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_pending_intents(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
    ) -> Result<Vec<AutomationPendingIntent>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT i.session_id,i.observation_id,i.intent_id,i.action,i.decision_time_utc, \
                        i.evaluation_json,c.candle_json \
                 FROM automation_intents i JOIN automation_candles c \
                   ON c.session_id=i.session_id AND c.observation_id=i.observation_id \
                 WHERE i.session_id=?1 AND i.state='PENDING' \
                 ORDER BY i.decision_time_utc,i.intent_id LIMIT 100",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([session_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (
                session,
                observation_id,
                intent_id,
                action,
                decision_time,
                evaluation_json,
                candle_json,
            ) = row.map_err(sql_error)?;
            if !matches!(action.as_str(), "BUY" | "SELL") {
                return Err(LabError::DataCorrupt(
                    "pending automation intent has a non-order action".into(),
                ));
            }
            let observation: CandleObservation =
                serde_json::from_str(&candle_json).map_err(json_error)?;
            let observation_id = ObservationId::new(observation_id)?;
            if observation.id != observation_id {
                return Err(LabError::DataCorrupt(
                    "pending intent source candle identity does not match".into(),
                ));
            }
            let decision_time = UtcTimestamp::parse_rfc3339(&decision_time)?;
            if decision_time != observation.candle.close_time_utc {
                return Err(LabError::DataCorrupt(
                    "pending intent decision time differs from source candle close".into(),
                ));
            }
            Ok(AutomationPendingIntent {
                session_id: backcraft_contracts::AutomationSessionId::new(session)?,
                observation_id,
                intent_id: AutomationIntentId::new(intent_id)?,
                action,
                decision_time,
                evaluation_json: serde_json::from_str(&evaluation_json).map_err(json_error)?,
                decision_mark: backcraft_contracts::PriceKrw::new(observation.candle.close.get())?,
                observation,
            })
        })
        .collect()
    }

    /// Load every nonterminal owned order for one session in durable creation order.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_pending_orders(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
    ) -> Result<Vec<AutomationPendingOrder>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT session_id,account_identity,state,order_request_json,decision_mark_krw \
                 FROM automation_orders WHERE session_id=?1 \
                 AND state NOT IN ('FILLED','CANCELLED','REJECTED') \
                 ORDER BY created_at_utc,client_identifier",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([session_id.as_str()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (session, account, state, request, mark) = row.map_err(sql_error)?;
            Ok(AutomationPendingOrder {
                session_id: backcraft_contracts::AutomationSessionId::new(session)?,
                account_identity: account,
                state: parse_order_state(&state)?,
                request: serde_json::from_str(&request).map_err(json_error)?,
                decision_mark: backcraft_contracts::PriceKrw::new(parse_decimal(&mark)?)?,
            })
        })
        .collect()
    }

    /// Exact idempotent readback by the durable Upbit client identifier.
    /// This includes terminal orders and is the recovery path when a mutation
    /// reply was lost; a missing row does not authorize a new venue identifier.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_order_readback(
        &self,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<Option<AutomationOrderView>, LabError> {
        load_order_view(&self.connection, identifier)
    }

    /// Resolve a streamed identifier against durable local account/session scope
    /// before the runtime is permitted to issue an exact private REST readback.
    /// Terminal orders remain resolvable for duplicate and late provider events.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_order_readback_target(
        &self,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<Option<AutomationPendingOrder>, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT session_id,account_identity,state,order_request_json,decision_mark_krw \
             FROM automation_orders WHERE client_identifier=?1",
                [identifier.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        row.map(|(session, account, state, request, mark)| {
            let request: AutomationOrderRequest =
                serde_json::from_str(&request).map_err(json_error)?;
            if &request.client_identifier != identifier {
                return Err(LabError::DataCorrupt(
                    "durable order identifier mismatch".into(),
                ));
            }
            Ok(AutomationPendingOrder {
                session_id: backcraft_contracts::AutomationSessionId::new(session)?,
                account_identity: account,
                state: parse_order_state(&state)?,
                request,
                decision_mark: backcraft_contracts::PriceKrw::new(parse_decimal(&mark)?)?,
            })
        })
        .transpose()
    }

    /// Bounded account recovery targets include uncertain orders in every session.
    /// RESERVED intents have no provider effect and remain on the admission path.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_account_order_readback_targets(
        &self,
        account_identity: &str,
    ) -> Result<Vec<AutomationPendingOrder>, LabError> {
        const LIMIT: usize = 1_000;
        if account_identity.is_empty() || account_identity.len() > 256 {
            return Err(LabError::InvalidConfig(
                "invalid private order recovery account".into(),
            ));
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT client_identifier FROM automation_orders WHERE account_identity=?1 \
             AND state IN ('SUBMITTED_UNKNOWN','OPEN','PARTIALLY_FILLED','NEEDS_RECONCILIATION') \
             ORDER BY client_identifier LIMIT 1001",
            )
            .map_err(sql_error)?;
        let identifiers = statement
            .query_map([account_identity], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        if identifiers.len() > LIMIT {
            return Err(LabError::ResourceLimit(
                "private order recovery target limit exceeded".into(),
            ));
        }
        identifiers
            .into_iter()
            .map(|raw| {
                let identifier = AutomationOrderIdentifier::new(raw)?;
                let target = self
                    .automation_order_readback_target(&identifier)?
                    .ok_or_else(|| {
                        LabError::DataCorrupt("private order recovery target disappeared".into())
                    })?;
                if target.account_identity != account_identity {
                    return Err(LabError::DataCorrupt(
                        "private order recovery account mismatch".into(),
                    ));
                }
                Ok(target)
            })
            .collect()
    }

    /// Whether any non-stopped LIVE automation session currently holds a
    /// strategy position or has a pending intent or non-terminal order,
    /// requiring the local host to inhibit macOS idle/system sleep.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures.
    pub fn has_active_live_sleep_guard_scope(&self) -> Result<bool, LabError> {
        let has_pending_work: bool = self
            .connection
            .query_row(
                "SELECT EXISTS( \
                    SELECT 1 FROM automation_orders o \
                    JOIN automation_sessions s USING(session_id) \
                    WHERE s.mode='LIVE' AND s.state!='STOPPED' \
                      AND o.state NOT IN ('FILLED','CANCELLED','REJECTED') \
                 ) OR EXISTS( \
                    SELECT 1 FROM automation_intents i \
                    JOIN automation_sessions s USING(session_id) \
                    WHERE s.mode='LIVE' AND s.state!='STOPPED' \
                      AND i.state='PENDING' \
                 )",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        if has_pending_work {
            return Ok(true);
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT session_id,account_identity,market FROM automation_sessions \
                 WHERE mode='LIVE' AND state!='STOPPED'",
            )
            .map_err(sql_error)?;
        let rows = statement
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
        for (session_id, account_identity, raw_market) in rows {
            let market = MarketId::parse_upbit(&raw_market)?;
            let own = super::account_flow::session_releasable_quantity(
                &self.connection,
                &account_identity,
                &market,
                &session_id,
            )?;
            if own > Decimal::ZERO {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn session_exists(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT 1 FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
        .map_err(sql_error)
}

pub(super) fn latest_account_market_mark_with_time(
    connection: &Connection,
    account_identity: &str,
    market: &MarketId,
    now: UtcTimestamp,
    max_age_seconds: u32,
) -> Result<CandleObservation, LabError> {
    let (raw_id, raw_digest, raw_close, json) = connection
        .query_row(
            "SELECT c.observation_id,c.content_digest,c.close_time_utc,c.candle_json FROM automation_candles c \
             JOIN automation_sessions s USING(session_id) \
             WHERE s.account_identity=?1 AND s.market=?2 \
             AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                             WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) \
             AND c.close_time_utc=(SELECT MAX(c2.close_time_utc) FROM automation_candles c2 \
                                   WHERE c2.session_id=s.session_id AND c2.close_time_utc<=?3 \
                                   AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                                                   WHERE so.session_id=c2.session_id AND so.observation_id=c2.observation_id)) \
             ORDER BY c.close_time_utc DESC,s.session_id ASC LIMIT 1",
            params![account_identity, market.code(), now.to_rfc3339()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                       row.get::<_, String>(2)?, row.get::<_, String>(3)?)),
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| {
            LabError::BlockedEvidence(format!("no current mark for {}", market.code()))
        })?;
    let observation: CandleObservation = serde_json::from_str(&json).map_err(json_error)?;
    if observation.id.as_str() != raw_id
        || observation.content_digest.as_str() != raw_digest
        || observation.content_digest != observation_digest(&observation.candle)?
        || observation.candle.market != market.code()
        || observation.candle.close_time_utc != UtcTimestamp::parse_rfc3339(&raw_close)?
        || !observation.candle.completed
    {
        return Err(LabError::DataCorrupt(
            "automation account mark identity mismatch".into(),
        ));
    }
    let age = (now.0 - observation.candle.close_time_utc.0).num_seconds();
    if observation.candle.close_time_utc > now || age < 0 || age > i64::from(max_age_seconds) {
        return Err(LabError::BlockedEvidence(format!(
            "stale mark for {}",
            market.code()
        )));
    }
    Ok(observation)
}

pub(super) fn load_view(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    now: UtcTimestamp,
) -> Result<Option<AutomationSessionView>, LabError> {
    load_view_with_policy(connection, session_id, now, LiveExecutionPolicy::Disabled)
}

#[allow(clippy::too_many_lines)] // This read projection assembles one coherent session snapshot from durable sources.
pub(super) fn load_view_with_policy(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    now: UtcTimestamp,
    live_execution_policy: LiveExecutionPolicy,
) -> Result<Option<AutomationSessionView>, LabError> {
    let row = connection
        .query_row(
            "SELECT mode,account_identity,state,sequence,policy_ref_json,market,decision_interval,risk_json, \
                    created_at_utc,updated_at_utc,last_finalized_candle_at_utc, \
                    last_feed_received_at_utc,last_balance_observed_at_utc,recovery_reason, \
                    active_from_utc,active_until_utc \
             FROM automation_sessions LEFT JOIN automation_session_windows USING(session_id) \
             WHERE session_id=?1",
            [session_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, Option<String>>(11)?,
                    row.get::<_, Option<String>>(12)?,
                    row.get::<_, Option<String>>(13)?,
                    row.get::<_, Option<String>>(14)?,
                    row.get::<_, Option<String>>(15)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mode = parse_mode(&row.0)?;
    let projection_live_execution_policy = if mode == AutomationSessionMode::Live
        && live_execution_policy.is_enabled()
    {
        let runtime_control: Option<(bool, bool)> = connection
            .query_row(
                "SELECT available,live_trading_enabled FROM live_order_control_state WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        if runtime_control.is_some_and(|(available, enabled)| available && !enabled) {
            LiveExecutionPolicy::Disabled
        } else {
            live_execution_policy
        }
    } else {
        live_execution_policy
    };
    let account_identity = row.1.clone();
    let state = parse_state(&row.2)?;
    let policy_ref: PolicyRevisionRef = serde_json::from_str(&row.4).map_err(json_error)?;
    let market = MarketId::parse_upbit(&row.5)?;
    let decision_interval = parse_interval(&row.6)?;
    let risk: AutomationRiskPolicy = serde_json::from_str(&row.7).map_err(json_error)?;
    risk.validate_for_mode(mode)?;
    let unresolved = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1 \
             AND state NOT IN ('FILLED','CANCELLED','REJECTED')",
            [session_id.as_str()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(sql_error)?;
    let fills = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_fills WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(sql_error)?;
    let last_finalized = row
        .10
        .map(|value| UtcTimestamp::parse_rfc3339(&value))
        .transpose()?;
    let feed_received = row
        .11
        .map(|value| UtcTimestamp::parse_rfc3339(&value))
        .transpose()?;
    let last_balance = latest_balance_times(connection, &account_identity)?
        .map(|(observed, _)| observed)
        .or(row
            .12
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?);
    let unresolved_order_count = u32::try_from(unresolved)
        .map_err(|_| LabError::DataCorrupt("negative automation unresolved order count".into()))?;
    let fill_count = u64::try_from(fills)
        .map_err(|_| LabError::DataCorrupt("negative automation fill count".into()))?;
    let created_at_utc = UtcTimestamp::parse_rfc3339(&row.8)?;
    let updated_at_utc = UtcTimestamp::parse_rfc3339(&row.9)?;
    let account_risk = load_account_risk_projection(
        connection,
        AccountRiskProjectionInput {
            session_id,
            account_identity: &account_identity,
            mode,
            session_state: state,
            recovery_reason: row.13.as_deref(),
            market: &market,
            interval: decision_interval,
            risk: &risk,
            feed_close: last_finalized,
            feed_received,
            now,
            live_execution_policy: projection_live_execution_policy,
        },
    )?;
    let protection = if let Some(base_qty) = account_risk.balance.base_total
        && base_qty.get() > Decimal::ZERO
    {
        match account_market_episode(connection, &account_identity, &market, base_qty.get()) {
            Ok(episode) => {
                let mark = latest_account_market_mark_with_time(
                    connection,
                    &account_identity,
                    &market,
                    now,
                    risk.max_feed_age_seconds,
                )
                .ok()
                .map(|bar| bar.candle.close);
                let mut protection = episode.protection(risk.hard_stop_loss_bps, mark)?;
                // Active while the stop is judged: RUNNING, or held with the
                // protective exit still in scope (`protective_exit`). Entry
                // eligibility is read from the session state, never from this.
                protection.protection_active &= state == AutomationSessionState::Running
                    || protective_exit::in_protective_scope(mode, &row.2, row.13.as_deref());
                Some(protection)
            }
            Err(LabError::Conflict(_)) => None,
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let releasable_quantity = if mode == AutomationSessionMode::Live {
        Some(AssetQuantity::new(
            account_flow::session_releasable_quantity(
                connection,
                &account_identity,
                &market,
                session_id.as_str(),
            )?,
        )?)
    } else {
        None
    };
    let approval_id = adoption_approval::load_session_approval_id_in_tx(connection, session_id)?;
    Ok(Some(AutomationSessionView {
        session_id: session_id.clone(),
        mode,
        state,
        account_identity,
        sequence: from_sql_u64(row.3)?,
        policy_ref,
        market,
        decision_interval,
        risk,
        created_at_utc,
        updated_at_utc,
        last_finalized_candle_at: last_finalized,
        last_balance_observed_at: last_balance,
        unresolved_order_count,
        fill_count,
        recovery_reason: row.13,
        account_risk: Some(account_risk),
        protection,
        releasable_quantity,
        active_from: row
            .14
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?,
        active_until: row
            .15
            .map(|value| UtcTimestamp::parse_rfc3339(&value))
            .transpose()?,
        approval_id,
    }))
}

fn latest_balance_times(
    connection: &Connection,
    account_identity: &str,
) -> Result<Option<(UtcTimestamp, UtcTimestamp)>, LabError> {
    let row = connection
        .query_row(
            "SELECT observed_at_utc,created_at_utc FROM automation_account_snapshots \
             WHERE account_identity=?1 ORDER BY snapshot_sequence DESC LIMIT 1",
            [account_identity],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_error)?;
    row.map(|(observed, received)| {
        Ok((
            UtcTimestamp::parse_rfc3339(&observed)?,
            UtcTimestamp::parse_rfc3339(&received)?,
        ))
    })
    .transpose()
}
