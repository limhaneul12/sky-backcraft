//! Run fact-batch ingestion, model completion, and publication preparation.

use super::read_summary::derive_run_state;
use super::{CachedPlanBatchBounds, ModelFactBatch, ModelFactSlices, PreparedRunPublication};
use crate::storage::research::ledger_seal::run_ledger_source;
use crate::storage::{
    Store, canonical_decimal, enum_text, json_error, sql_error, timestamp_ms, u64_to_i64,
    usize_to_i64,
};
use backcraft_contracts::{
    AccountMark, ArtifactRef, AttemptState, FillRecord, JobStatus, LabError, ModelId, ModelLedger,
    ModelStatus, OrderRecord, RunId, RunModelComparison, SignalRecord, UtcTimestamp,
    ValidationReport, ValidationStatus,
};
use rusqlite::{OptionalExtension, Transaction, params};
use std::collections::{BTreeMap, BTreeSet};

const MAX_FACTS_PER_BATCH: usize = 256;

impl Store {
    /// Append one bounded, causally contiguous batch of sequenced model facts.
    ///
    /// # Errors
    /// Rejects wrong run/model/time/sequence, unpaired fills and marks, or SQLite failure.
    pub fn append_model_facts(
        &mut self,
        run_id: &RunId,
        model_id: &ModelId,
        batch: &ModelFactBatch,
    ) -> Result<u64, LabError> {
        self.append_model_facts_slices(run_id, model_id, batch.as_slices())
    }

    /// Persist one bounded fact batch directly from borrowed `ModelLedger` slices.
    ///
    /// # Errors
    /// Rejects wrong run/model/time/sequence, unpaired fills and marks, or SQLite failure.
    pub fn append_model_facts_slices(
        &mut self,
        run_id: &RunId,
        model_id: &ModelId,
        batch: ModelFactSlices<'_>,
    ) -> Result<u64, LabError> {
        let events = batch_events(batch)?;
        if events.is_empty() || events.len() > MAX_FACTS_PER_BATCH {
            return Err(LabError::ResourceLimit(format!(
                "fact batch requires 1..={MAX_FACTS_PER_BATCH} events"
            )));
        }
        let run = self
            .load_run_header(run_id)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run".into()))?;
        if run.state != JobStatus::Running {
            return Err(LabError::Conflict(
                "facts can only append to RUNNING run".into(),
            ));
        }
        self.ensure_attempt_uncancelled(&run.manifest.attempt_id)?;
        let bounds = self.plan_batch_bounds(&run.plan_id)?;
        validate_batch(run_id, model_id, batch, &events, bounds)?;
        let expected = run
            .last_committed_event_seq
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("run event sequence overflow".into()))?;
        if events[0].seq != expected || events.windows(2).any(|pair| pair[1].seq != pair[0].seq + 1)
        {
            return Err(LabError::Conflict(
                "fact batch is not globally contiguous".into(),
            ));
        }
        let last = events
            .last()
            .ok_or_else(|| LabError::Internal("validated batch empty".into()))?
            .seq;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        insert_fact_batch_events(&transaction, run_id, model_id, &events)?;
        let mut json_buf = Vec::with_capacity(1_024);
        insert_signals(&transaction, run_id, model_id, batch.signals, &mut json_buf)?;
        insert_order_events(
            &transaction,
            run_id,
            model_id,
            batch.order_events,
            &mut json_buf,
        )?;
        insert_fills(&transaction, run_id, model_id, batch.fills, &mut json_buf)?;
        insert_marks(
            &transaction,
            run_id,
            model_id,
            batch.account_marks,
            &mut json_buf,
        )?;
        let model_changed = transaction
            .prepare(
                "UPDATE run_models SET last_committed_event_seq=?1,signal_count=signal_count+?2,order_event_count=order_event_count+?3,fill_count=fill_count+?4,account_mark_count=account_mark_count+?5 WHERE run_id=?6 AND model_id=?7 AND status IS NULL",
            )
            .map_err(sql_error)?
            .execute(params![
                u64_to_i64(last)?,
                usize_to_i64(batch.signals.len())?,
                usize_to_i64(batch.order_events.len())?,
                usize_to_i64(batch.fills.len())?,
                usize_to_i64(batch.account_marks.len())?,
                run_id.as_str(),
                model_id.as_str()
            ])
            .map_err(sql_error)?;
        if model_changed != 1 {
            return Err(LabError::Conflict(
                "run model is unknown or already terminal".into(),
            ));
        }
        let run_changed = transaction
            .prepare(
                "UPDATE runs SET last_committed_event_seq=?1 WHERE id=?2 AND state=?3 AND last_committed_event_seq=?4",
            )
            .map_err(sql_error)?
            .execute(params![
                u64_to_i64(last)?,
                run_id.as_str(),
                enum_text(&JobStatus::Running)?,
                u64_to_i64(run.last_committed_event_seq)?
            ])
            .map_err(sql_error)?;
        if run_changed != 1 {
            return Err(LabError::Conflict("run event append CAS failed".into()));
        }
        transaction.commit().map_err(sql_error)?;
        Ok(last)
    }

    /// Finish one model after proving its final projections match persisted append-only facts.
    ///
    /// # Errors
    /// Rejects mismatched facts/projections/links/state or SQLite failure.
    pub fn finish_model(&mut self, run_id: &RunId, ledger: &ModelLedger) -> Result<(), LabError> {
        let run = self
            .load_run_header(run_id)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run".into()))?;
        if run.state != JobStatus::Running {
            return Err(LabError::Conflict("run is not RUNNING".into()));
        }
        self.ensure_attempt_uncancelled(&run.manifest.attempt_id)?;
        let source = run_ledger_source(self, run_id)?;
        let stored = self.load_sequenced_model(run_id, &ledger.model_id, &source)?;
        let empty_facts = ledger.signals.is_empty()
            && ledger.order_events.is_empty()
            && ledger.fills.is_empty()
            && ledger.account_marks.is_empty();
        let expected_last_seq = if empty_facts && ledger.status != ModelStatus::Completed {
            run.last_committed_event_seq
        } else {
            stored.last_seq
        };
        let terminal_sections = [
            ("signals", stored.signals != ledger.signals),
            ("order_events", stored.order_events != ledger.order_events),
            ("fills", stored.fills != ledger.fills),
            ("account_marks", stored.marks != ledger.account_marks),
        ];
        for (section, mismatched) in terminal_sections {
            if mismatched {
                return Err(LabError::InputHashMismatch(format!(
                    "model terminal {section} do not match committed sequenced facts"
                )));
            }
        }
        if expected_last_seq != ledger.last_event_seq {
            return Err(LabError::InputHashMismatch(
                "model terminal last_event_seq does not match committed sequence".into(),
            ));
        }
        validate_final_projections(ledger)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        if !ledger.orders.is_empty() {
            let mut insert_order = transaction
                .prepare(
                    "INSERT INTO orders(run_id,model_id,order_id,final_status,event_seq,accounting_event_time_ms,record_json) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                )
                .map_err(sql_error)?;
            for order in &ledger.orders {
                insert_order
                    .execute(params![
                        run_id.as_str(),
                        ledger.model_id.as_str(),
                        order.order_id.as_str(),
                        enum_text(&order.status)?,
                        u64_to_i64(order.context.event_seq)?,
                        timestamp_ms(order.context.accounting_event_time),
                        serde_json::to_string(order).map_err(json_error)?
                    ])
                    .map_err(sql_error)?;
            }
        }
        insert_episodes(&transaction, run_id, ledger)?;
        let fact_digest = backcraft_contracts::ContentHash::of_value(&(
            &ledger.signals,
            &ledger.order_events,
            &ledger.fills,
            &ledger.account_marks,
        ))?;
        let final_digest = backcraft_contracts::ContentHash::of_value(ledger)?;
        let changed = transaction.execute(
            "UPDATE run_models SET status=?1,status_reason=?2,episode_count=?3,fact_digest=?4,final_digest=?5,last_committed_event_seq=?6 WHERE run_id=?7 AND model_id=?8 AND status IS NULL AND market=?9 AND strategy_json=?10",
            params![enum_text(&ledger.status)?, ledger.status_reason, usize_to_i64(ledger.episodes.len())?, fact_digest.as_str(), final_digest.as_str(), u64_to_i64(expected_last_seq)?, run_id.as_str(), ledger.model_id.as_str(), ledger.market.code(), serde_json::to_string(&ledger.strategy).map_err(json_error)?],
        ).map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "model terminal CAS or identity check failed".into(),
            ));
        }
        transaction.commit().map_err(sql_error)
    }

    pub(in crate::storage::research) fn prepare_run_publication(
        &self,
        run_id: &RunId,
        semantic_digest: &backcraft_contracts::ContentHash,
        expected_models: u64,
        comparisons: &[RunModelComparison],
    ) -> Result<PreparedRunPublication, LabError> {
        let header = self
            .load_run_header(run_id)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run".into()))?;
        if header.state != JobStatus::Running {
            return Err(LabError::Conflict("run is not RUNNING".into()));
        }
        self.ensure_attempt_uncancelled(&header.manifest.attempt_id)?;
        let plan = self
            .load_plan(&header.plan_id)?
            .ok_or_else(|| LabError::DataCorrupt("run plan missing".into()))?;
        let expected: BTreeSet<_> = plan
            .resolved
            .admissions
            .iter()
            .map(|admission| admission.model_id.to_string())
            .collect();
        let actual = self.finished_model_ids(run_id)?;
        let expected_count = u64::try_from(expected.len())
            .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?;
        if expected_count != expected_models || actual != expected {
            return Err(LabError::Conflict(
                "finished model identities differ from frozen admissions".into(),
            ));
        }
        let mut bundle = self.load_run_bundle_internal(run_id, Some(semantic_digest.clone()))?;
        let computed = backcraft_reporting::reporting::semantic_digest(&bundle)?;
        if computed != *semantic_digest {
            return Err(LabError::InputHashMismatch(
                "run semantic digest mismatch".into(),
            ));
        }
        bundle.semantic_digest = computed;
        let verification = backcraft_reporting::reporting::verify_run(&bundle);
        if verification.status != ValidationStatus::Pass {
            return Err(LabError::AccountingInvariant(format!(
                "run verification failed: {}",
                verification.findings.join("; ")
            )));
        }
        let completed_models = u64::try_from(
            bundle
                .models
                .iter()
                .filter(|model| model.status == ModelStatus::Completed)
                .count(),
        )
        .map_err(|_| LabError::ResourceLimit("completed model count overflow".into()))?;
        let total_models = u64::try_from(bundle.models.len())
            .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?;
        let causal_input_digest =
            backcraft_research::research::causal_input_digest(&bundle.plan, &bundle.datasets)?;
        let expected_comparisons =
            backcraft_reporting::reporting::build_comparisons(&bundle, &causal_input_digest)?;
        if serde_json::to_vec(comparisons).map_err(json_error)?
            != serde_json::to_vec(&expected_comparisons).map_err(json_error)?
        {
            return Err(LabError::InputHashMismatch(
                "run comparisons differ from the verified run projection".into(),
            ));
        }
        Ok(PreparedRunPublication {
            final_state: derive_run_state(&bundle.models),
            validation: verification,
            completed_models,
            blocked_models: total_models.saturating_sub(completed_models),
        })
    }

    fn ensure_attempt_uncancelled(
        &self,
        attempt_id: &backcraft_contracts::AttemptId,
    ) -> Result<(), LabError> {
        let attempt = self.load_attempt(attempt_id)?;
        match attempt.state {
            AttemptState::Running {
                cancel_requested_at: None,
                ..
            } => Ok(()),
            AttemptState::Running {
                cancel_requested_at: Some(_),
                ..
            } => Err(LabError::Cancelled(
                "attempt cancellation was requested".into(),
            )),
            _ => Err(LabError::Conflict(
                "run attempt is no longer RUNNING".into(),
            )),
        }
    }

    fn finished_model_ids(&self, run_id: &RunId) -> Result<BTreeSet<String>, LabError> {
        let mut statement = self.connection.prepare(
            "SELECT model_id FROM run_models WHERE run_id=?1 AND status IS NOT NULL ORDER BY model_id",
        ).map_err(sql_error)?;
        statement
            .query_map([run_id.as_str()], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<BTreeSet<_>, _>>()
            .map_err(sql_error)
    }
}

pub(in crate::storage::research) fn insert_run_comparisons(
    transaction: &Transaction<'_>,
    comparisons: &[RunModelComparison],
) -> Result<(), LabError> {
    if comparisons.is_empty() {
        return Ok(());
    }
    let mut insert_comparison = transaction
        .prepare(
            "INSERT INTO run_model_comparisons(run_id,model_id,comparison_json) VALUES (?1,?2,?3)",
        )
        .map_err(sql_error)?;
    for comparison in comparisons {
        insert_comparison
            .execute(params![
                comparison.run_id.as_str(),
                comparison.model_id.as_str(),
                serde_json::to_string(comparison).map_err(json_error)?
            ])
            .map_err(sql_error)?;
    }
    Ok(())
}

pub(in crate::storage::research) fn insert_artifact_row(
    transaction: &Transaction<'_>,
    artifact: &ArtifactRef,
) -> Result<(), LabError> {
    let json = serde_json::to_string(artifact).map_err(json_error)?;
    if let Some(existing) = transaction
        .query_row(
            "SELECT artifact_json FROM run_artifacts WHERE id=?1",
            [artifact.id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?
    {
        return if existing == json {
            Ok(())
        } else {
            Err(LabError::Conflict(
                "artifact id already has different content".into(),
            ))
        };
    }
    transaction.execute(
        "INSERT INTO run_artifacts(id,run_id,relative_path,media_type,bytes,sha256,uncompressed_sha256,uncompressed_bytes,complete,artifact_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![artifact.id.as_str(), artifact.run_id.as_str(), artifact.relative_path, artifact.media_type, u64_to_i64(artifact.bytes)?, artifact.sha256.as_str(), artifact.uncompressed_sha256.as_ref().map(backcraft_contracts::ContentHash::as_str), artifact.uncompressed_bytes.map(u64_to_i64).transpose()?, artifact.complete, json],
    ).map_err(sql_error)?;
    Ok(())
}

pub(in crate::storage::research) fn insert_validation_row(
    transaction: &Transaction<'_>,
    report: &ValidationReport,
) -> Result<(), LabError> {
    let json = serde_json::to_string(report).map_err(json_error)?;
    let identity_key = format!(
        "{}:{}",
        report.check_id,
        report.run_id.as_ref().map_or("none", RunId::as_str)
    );
    transaction.execute(
        "INSERT INTO validation_results(identity_key,check_id,run_id,status,input_digest,report_json) VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(identity_key) DO UPDATE SET status=excluded.status,input_digest=excluded.input_digest,report_json=excluded.report_json",
        params![identity_key, report.check_id, report.run_id.as_ref().map(RunId::as_str), enum_text(&report.status)?, report.input_digest.as_str(), json],
    ).map_err(sql_error)?;
    Ok(())
}

#[derive(Debug)]
struct BatchEvent {
    seq: u64,
    at: UtcTimestamp,
    kind: &'static str,
    record_id: String,
}

fn batch_events(batch: ModelFactSlices<'_>) -> Result<Vec<BatchEvent>, LabError> {
    let mut events = Vec::with_capacity(
        batch
            .signals
            .len()
            .saturating_add(batch.order_events.len())
            .saturating_add(batch.fills.len())
            .saturating_add(batch.account_marks.len()),
    );
    events.extend(batch.signals.iter().map(|record| BatchEvent {
        seq: record.context.event_seq,
        at: record.context.accounting_event_time,
        kind: "SIGNAL",
        record_id: record.signal_id.to_string(),
    }));
    events.extend(batch.order_events.iter().map(|record| BatchEvent {
        seq: record.context.event_seq,
        at: record.context.accounting_event_time,
        kind: "ORDER_EVENT",
        record_id: record.order_id.to_string(),
    }));
    events.extend(batch.fills.iter().map(|record| BatchEvent {
        seq: record.context.event_seq,
        at: record.context.accounting_event_time,
        kind: "FILL",
        record_id: record.fill_id.to_string(),
    }));
    events.extend(batch.account_marks.iter().map(|record| BatchEvent {
        seq: record.context.event_seq,
        at: record.context.accounting_event_time,
        kind: "ACCOUNT_MARK",
        record_id: format!("mark-{}", record.context.event_seq),
    }));
    events.sort_by_key(|event| event.seq);
    if events.windows(2).any(|pair| pair[0].seq == pair[1].seq) {
        return Err(LabError::Conflict(
            "duplicate event sequence in fact batch".into(),
        ));
    }
    Ok(events)
}

fn validate_batch(
    run_id: &RunId,
    model_id: &ModelId,
    batch: ModelFactSlices<'_>,
    events: &[BatchEvent],
    bounds: &CachedPlanBatchBounds,
) -> Result<(), LabError> {
    if events
        .iter()
        .any(|event| event.at < bounds.start || event.at > bounds.end)
    {
        return Err(LabError::Conflict(
            "fact time is outside frozen plan range".into(),
        ));
    }
    let contexts = batch
        .signals
        .iter()
        .map(|v| &v.context)
        .chain(batch.order_events.iter().map(|v| &v.context))
        .chain(batch.fills.iter().map(|v| &v.context))
        .chain(batch.account_marks.iter().map(|v| &v.context));
    let expected_market = bounds
        .model_markets
        .get(model_id)
        .ok_or_else(|| LabError::Conflict("fact model is absent from frozen admissions".into()))?;
    if contexts.into_iter().any(|context| {
        &context.run_id != run_id
            || &context.model_id != model_id
            || &context.market != expected_market
    }) {
        return Err(LabError::Conflict("fact context run/model mismatch".into()));
    }
    let marks: BTreeMap<_, _> = batch
        .account_marks
        .iter()
        .map(|mark| (mark.context.event_seq, mark))
        .collect();
    let mut used_marks = BTreeSet::new();
    for fill in batch.fills {
        if fill.accounting_mark_seq <= fill.context.event_seq
            || !used_marks.insert(fill.accounting_mark_seq)
        {
            return Err(LabError::AccountingInvariant(
                "each fill requires a distinct later after-fill account mark".into(),
            ));
        }
        let mark = marks.get(&fill.accounting_mark_seq).ok_or_else(|| {
            LabError::AccountingInvariant(
                "fill and exact after-fill account mark must share a fact batch".into(),
            )
        })?;
        if mark.kind != backcraft_contracts::MarkKind::AfterFill {
            return Err(LabError::AccountingInvariant(
                "fill accounting mark is not AFTER_FILL".into(),
            ));
        }
        if fill.liquidity_source_close_time > fill.context.accounting_event_time {
            return Err(LabError::Conflict(
                "fill liquidity source closes after accounting event time".into(),
            ));
        }
    }
    Ok(())
}

fn insert_fact_batch_events(
    transaction: &Transaction<'_>,
    run_id: &RunId,
    model_id: &ModelId,
    events: &[BatchEvent],
) -> Result<(), LabError> {
    let mut insert_event = transaction
        .prepare(
            "INSERT INTO run_events(run_id,event_seq,model_id,event_kind,accounting_event_time_ms,record_id) VALUES (?1,?2,?3,?4,?5,?6)",
        )
        .map_err(sql_error)?;
    for event in events {
        insert_event
            .execute(params![
                run_id.as_str(),
                u64_to_i64(event.seq)?,
                model_id.as_str(),
                event.kind,
                timestamp_ms(event.at),
                event.record_id
            ])
            .map_err(sql_error)?;
    }
    Ok(())
}

fn encode_record_json<'a, T: serde::Serialize>(
    buf: &'a mut Vec<u8>,
    record: &T,
) -> Result<&'a str, LabError> {
    buf.clear();
    serde_json::to_writer(&mut *buf, record).map_err(json_error)?;
    std::str::from_utf8(buf).map_err(|error| LabError::Internal(error.to_string()))
}

fn insert_signals(
    transaction: &Transaction<'_>,
    run_id: &RunId,
    model_id: &ModelId,
    records: &[SignalRecord],
    json_buf: &mut Vec<u8>,
) -> Result<(), LabError> {
    if records.is_empty() {
        return Ok(());
    }
    let mut insert_signal = transaction
        .prepare(
            "INSERT INTO signals(signal_id,run_id,model_id,event_seq,market,signal_time_ms,decision_available_at_ms,valid_until_ms,record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )
        .map_err(sql_error)?;
    let mut insert_source_bar = transaction
        .prepare(
            "INSERT INTO signal_source_bars(run_id,model_id,signal_id,observation_id,position) VALUES (?1,?2,?3,?4,?5)",
        )
        .map_err(sql_error)?;
    for record in records {
        let record_json = encode_record_json(json_buf, record)?;
        insert_signal
            .execute(params![
                record.signal_id.as_str(),
                run_id.as_str(),
                model_id.as_str(),
                u64_to_i64(record.context.event_seq)?,
                record.context.market.code(),
                timestamp_ms(record.signal_time),
                timestamp_ms(record.decision_available_at),
                timestamp_ms(record.valid_until),
                record_json
            ])
            .map_err(sql_error)?;
        for (position, source) in record.source_bar_ids.iter().enumerate() {
            insert_source_bar
                .execute(params![
                    run_id.as_str(),
                    model_id.as_str(),
                    record.signal_id.as_str(),
                    source.as_str(),
                    usize_to_i64(position)?
                ])
                .map_err(sql_error)?;
        }
    }
    Ok(())
}

fn insert_order_events(
    transaction: &Transaction<'_>,
    run_id: &RunId,
    model_id: &ModelId,
    records: &[OrderRecord],
    json_buf: &mut Vec<u8>,
) -> Result<(), LabError> {
    if records.is_empty() {
        return Ok(());
    }
    let mut insert_identity = transaction
        .prepare(
            "INSERT OR IGNORE INTO order_identities(run_id,model_id,order_id,parent_signal_id) VALUES (?1,?2,?3,?4)",
        )
        .map_err(sql_error)?;
    let mut select_identity = transaction
        .prepare(
            "SELECT model_id,parent_signal_id FROM order_identities WHERE run_id=?1 AND model_id=?2 AND order_id=?3",
        )
        .map_err(sql_error)?;
    let mut insert_order_event = transaction
        .prepare(
            "INSERT INTO order_events(run_id,model_id,event_seq,order_id,status,effective_at_ms,record_json) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        )
        .map_err(sql_error)?;
    for record in records {
        insert_identity
            .execute(params![
                run_id.as_str(),
                model_id.as_str(),
                record.order_id.as_str(),
                record.parent_signal_id.as_str()
            ])
            .map_err(sql_error)?;
        let identity: (String, String) = select_identity
            .query_row(
                params![run_id.as_str(), model_id.as_str(), record.order_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;
        if identity.0 != model_id.as_str() || identity.1 != record.parent_signal_id.as_str() {
            return Err(LabError::Conflict(
                "order identity changed across lifecycle events".into(),
            ));
        }
        let record_json = encode_record_json(json_buf, record)?;
        insert_order_event
            .execute(params![
                run_id.as_str(),
                model_id.as_str(),
                u64_to_i64(record.context.event_seq)?,
                record.order_id.as_str(),
                enum_text(&record.status)?,
                timestamp_ms(record.effective_at),
                record_json
            ])
            .map_err(sql_error)?;
    }
    Ok(())
}

fn insert_fills(
    transaction: &Transaction<'_>,
    run_id: &RunId,
    model_id: &ModelId,
    records: &[FillRecord],
    json_buf: &mut Vec<u8>,
) -> Result<(), LabError> {
    if records.is_empty() {
        return Ok(());
    }
    let mut insert_episode_identity = transaction
        .prepare(
            "INSERT OR IGNORE INTO episode_identities(run_id,model_id,episode_id) VALUES (?1,?2,?3)",
        )
        .map_err(sql_error)?;
    let mut select_episode_model = transaction
        .prepare(
            "SELECT model_id FROM episode_identities WHERE run_id=?1 AND model_id=?2 AND episode_id=?3",
        )
        .map_err(sql_error)?;
    let mut select_source_close = transaction
        .prepare("SELECT close_time_ms FROM candle_observations WHERE id=?1")
        .map_err(sql_error)?;
    let mut insert_fill = transaction
        .prepare(
            "INSERT INTO fills(fill_id,run_id,model_id,event_seq,order_id,episode_id,accounting_mark_seq,price_decimal,qty_decimal,notional_decimal,fee_decimal,source_bar_id,record_json,liquidity_source_bar_id,liquidity_source_close_time_ms) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        )
        .map_err(sql_error)?;
    for record in records {
        insert_episode_identity
            .execute(params![
                run_id.as_str(),
                model_id.as_str(),
                record.episode_id.as_str()
            ])
            .map_err(sql_error)?;
        let episode_model: String = select_episode_model
            .query_row(
                params![
                    run_id.as_str(),
                    model_id.as_str(),
                    record.episode_id.as_str()
                ],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        if episode_model != model_id.as_str() {
            return Err(LabError::Conflict("episode identity changed models".into()));
        }
        let source_close: i64 = select_source_close
            .query_row([record.liquidity_source_bar_id.as_str()], |row| row.get(0))
            .map_err(sql_error)?;
        if source_close != timestamp_ms(record.liquidity_source_close_time) {
            return Err(LabError::Conflict(
                "fill liquidity source close time disagrees with observation".into(),
            ));
        }
        let record_json = encode_record_json(json_buf, record)?;
        insert_fill
            .execute(params![
                record.fill_id.as_str(),
                run_id.as_str(),
                model_id.as_str(),
                u64_to_i64(record.context.event_seq)?,
                record.order_id.as_str(),
                record.episode_id.as_str(),
                u64_to_i64(record.accounting_mark_seq)?,
                canonical_decimal(record.price.get()),
                canonical_decimal(record.qty.get()),
                canonical_decimal(record.notional.get()),
                canonical_decimal(record.fee.get()),
                record.source_bar_id.as_str(),
                record_json,
                record.liquidity_source_bar_id.as_str(),
                timestamp_ms(record.liquidity_source_close_time)
            ])
            .map_err(sql_error)?;
    }
    Ok(())
}

fn insert_marks(
    transaction: &Transaction<'_>,
    run_id: &RunId,
    model_id: &ModelId,
    records: &[AccountMark],
    json_buf: &mut Vec<u8>,
) -> Result<(), LabError> {
    if records.is_empty() {
        return Ok(());
    }
    let mut insert_mark = transaction
        .prepare(
            "INSERT INTO account_marks(run_id,model_id,event_seq,kind,cash_total_decimal,cash_free_decimal,cash_reserved_decimal,qty_decimal,price_basis_decimal,cumulative_fees_decimal,equity_decimal,source_bar_id,record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
        )
        .map_err(sql_error)?;
    for record in records {
        let record_json = encode_record_json(json_buf, record)?;
        insert_mark
            .execute(params![
                run_id.as_str(),
                model_id.as_str(),
                u64_to_i64(record.context.event_seq)?,
                enum_text(&record.kind)?,
                canonical_decimal(record.state.cash_total.get()),
                canonical_decimal(record.state.cash_free.get()),
                canonical_decimal(record.state.cash_reserved.get()),
                canonical_decimal(record.state.qty.get()),
                canonical_decimal(record.state.price_basis.get()),
                canonical_decimal(record.state.cumulative_fees.get()),
                canonical_decimal(record.equity.get()),
                record.source_bar_id.as_str(),
                record_json
            ])
            .map_err(sql_error)?;
    }
    Ok(())
}

fn validate_final_projections(ledger: &ModelLedger) -> Result<(), LabError> {
    let mut final_events = BTreeMap::new();
    for event in &ledger.order_events {
        final_events.insert(event.order_id.as_str(), event);
    }
    if ledger.orders.len() != final_events.len() {
        return Err(LabError::Conflict(
            "final order projections are not one-per-order".into(),
        ));
    }
    for projection in &ledger.orders {
        let event = final_events
            .get(projection.order_id.as_str())
            .ok_or_else(|| {
                LabError::Conflict("final order projection lacks lifecycle event".into())
            })?;
        if projection != *event
            || serde_json::to_vec(projection).map_err(json_error)?
                != serde_json::to_vec(event).map_err(json_error)?
        {
            return Err(LabError::Conflict(
                "final order projection is not final lifecycle event".into(),
            ));
        }
    }
    Ok(())
}

fn insert_episodes(
    transaction: &Transaction<'_>,
    run_id: &RunId,
    ledger: &ModelLedger,
) -> Result<(), LabError> {
    if ledger.episodes.is_empty() {
        return Ok(());
    }
    let mut insert_identity = transaction
        .prepare(
            "INSERT OR IGNORE INTO episode_identities(run_id,model_id,episode_id) VALUES (?1,?2,?3)",
        )
        .map_err(sql_error)?;
    let mut insert_episode = transaction
        .prepare(
            "INSERT INTO episodes(run_id,model_id,episode_id,status,opened_at_ms,closed_at_ms,net_realized_decimal,fees_decimal,record_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        )
        .map_err(sql_error)?;
    let mut insert_episode_fill = transaction
        .prepare(
            "INSERT INTO episode_fills(run_id,model_id,episode_id,fill_id,position) VALUES (?1,?2,?3,?4,?5)",
        )
        .map_err(sql_error)?;
    let mut insert_episode_order = transaction
        .prepare(
            "INSERT INTO episode_orders(run_id,model_id,episode_id,order_id,position) VALUES (?1,?2,?3,?4,?5)",
        )
        .map_err(sql_error)?;
    for episode in &ledger.episodes {
        if &episode.run_id != run_id || episode.model_id != ledger.model_id {
            return Err(LabError::Conflict("episode run/model mismatch".into()));
        }
        insert_identity
            .execute(params![
                run_id.as_str(),
                ledger.model_id.as_str(),
                episode.episode_id.as_str()
            ])
            .map_err(sql_error)?;
        insert_episode
            .execute(params![
                run_id.as_str(),
                ledger.model_id.as_str(),
                episode.episode_id.as_str(),
                enum_text(&episode.status)?,
                timestamp_ms(episode.opened_at),
                episode.closed_at.map(timestamp_ms),
                canonical_decimal(episode.net_realized.get()),
                canonical_decimal(episode.fees.get()),
                serde_json::to_string(episode).map_err(json_error)?
            ])
            .map_err(sql_error)?;
        for (position, fill) in episode.fill_ids.iter().enumerate() {
            insert_episode_fill
                .execute(params![
                    run_id.as_str(),
                    ledger.model_id.as_str(),
                    episode.episode_id.as_str(),
                    fill.as_str(),
                    usize_to_i64(position)?
                ])
                .map_err(sql_error)?;
        }
        for (position, order) in episode.order_ids.iter().enumerate() {
            insert_episode_order
                .execute(params![
                    run_id.as_str(),
                    ledger.model_id.as_str(),
                    episode.episode_id.as_str(),
                    order.as_str(),
                    usize_to_i64(position)?
                ])
                .map_err(sql_error)?;
        }
    }
    Ok(())
}
