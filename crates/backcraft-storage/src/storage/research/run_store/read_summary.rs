//! Terminal model reconstruction and immutable run bundle loading.

use crate::storage::research::ledger_seal::{
    BorrowedLedgerLine, ModelFactVectors, RunLedgerSource, RunLedgerState, read_run_ledger_state,
    records_of_kind, sequenced_from_lines,
};
use crate::storage::{Store, json_error, nonnegative_u64, sql_error, timestamp_ms};
use backcraft_contracts::{
    AccountMark, EpisodeRecord, FillRecord, JobStatus, LabError, LedgerSection, ModelId,
    ModelLedger, ModelStatus, OrderRecord, RunBundle, RunId, SignalRecord,
};
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeMap;

pub(super) struct StoredSequenced {
    pub(super) signals: Vec<SignalRecord>,
    pub(super) order_events: Vec<OrderRecord>,
    pub(super) fills: Vec<FillRecord>,
    pub(super) marks: Vec<AccountMark>,
    pub(super) last_seq: u64,
}

#[derive(Default)]
struct StreamedModelFacts {
    signals: Vec<(u64, SignalRecord)>,
    signal_error: Option<LabError>,
    order_events: Vec<(u64, OrderRecord)>,
    order_event_error: Option<LabError>,
    fills: Vec<(u64, FillRecord)>,
    fill_error: Option<LabError>,
    marks: Vec<(u64, AccountMark)>,
    mark_error: Option<LabError>,
    orders: Vec<(u64, OrderRecord)>,
    order_error: Option<LabError>,
}

impl StreamedModelFacts {
    fn observe(&mut self, line: &BorrowedLedgerLine<'_>) {
        let BorrowedLedgerLine {
            section,
            event_seq,
            ref liquidity_source_bar_id,
            liquidity_source_close_time_ms,
            record_json,
            ..
        } = *line;
        match section {
            LedgerSection::Signals if self.signal_error.is_none() => {
                match serde_json::from_str(record_json)
                    .map(|signal| (event_seq, signal))
                    .map_err(json_error)
                {
                    Ok(signal) => self.signals.push(signal),
                    Err(error) => self.signal_error = Some(error),
                }
            }
            LedgerSection::OrderEvents if self.order_event_error.is_none() => {
                match serde_json::from_str(record_json)
                    .map(|order| (event_seq, order))
                    .map_err(json_error)
                {
                    Ok(order) => self.order_events.push(order),
                    Err(error) => self.order_event_error = Some(error),
                }
            }
            LedgerSection::Fills if self.fill_error.is_none() => {
                let result = serde_json::from_str::<FillRecord>(record_json)
                    .map_err(json_error)
                    .and_then(|fill| {
                        if liquidity_source_bar_id.as_deref()
                            != Some(fill.liquidity_source_bar_id.as_str())
                        {
                            return Err(LabError::DataCorrupt(
                                "sealed fill liquidity source mismatch".into(),
                            ));
                        }
                        if liquidity_source_close_time_ms
                            != Some(fill.liquidity_source_close_time.0.timestamp_millis())
                        {
                            return Err(LabError::DataCorrupt(
                                "sealed fill liquidity close time mismatch".into(),
                            ));
                        }
                        Ok((event_seq, fill))
                    });
                match result {
                    Ok(fill) => self.fills.push(fill),
                    Err(error) => self.fill_error = Some(error),
                }
            }
            LedgerSection::Equity if self.mark_error.is_none() => {
                match serde_json::from_str(record_json)
                    .map(|mark| (event_seq, mark))
                    .map_err(json_error)
                {
                    Ok(mark) => self.marks.push(mark),
                    Err(error) => self.mark_error = Some(error),
                }
            }
            LedgerSection::Orders if self.order_error.is_none() => {
                match serde_json::from_str(record_json)
                    .map(|order| (event_seq, order))
                    .map_err(json_error)
                {
                    Ok(order) => self.orders.push(order),
                    Err(error) => self.order_error = Some(error),
                }
            }
            _ => {}
        }
    }

    fn finish_sequenced(&mut self) -> Result<ModelFactVectors, LabError> {
        let signals =
            finish_streamed_records(std::mem::take(&mut self.signals), self.signal_error.take())?;
        let order_events = finish_streamed_records(
            std::mem::take(&mut self.order_events),
            self.order_event_error.take(),
        )?;
        let fills =
            finish_streamed_records(std::mem::take(&mut self.fills), self.fill_error.take())?;
        let account_marks =
            finish_streamed_records(std::mem::take(&mut self.marks), self.mark_error.take())?;
        Ok(ModelFactVectors {
            signals,
            order_events,
            fills,
            account_marks,
        })
    }

    fn finish_orders(&mut self) -> Result<Vec<OrderRecord>, LabError> {
        finish_streamed_records(std::mem::take(&mut self.orders), self.order_error.take())
    }
}

fn finish_streamed_records<T>(
    mut records: Vec<(u64, T)>,
    error: Option<LabError>,
) -> Result<Vec<T>, LabError> {
    if let Some(error) = error {
        return Err(error);
    }
    records.sort_by_key(|(event_seq, _)| *event_seq);
    Ok(records.into_iter().map(|(_, record)| record).collect())
}

impl Store {
    pub(super) fn load_sequenced_model(
        &self,
        run_id: &RunId,
        model_id: &ModelId,
        source: &RunLedgerSource,
    ) -> Result<StoredSequenced, LabError> {
        if let RunLedgerSource::Sealed(lines) = source {
            let crate::storage::research::ledger_seal::ModelFactVectors {
                signals,
                order_events,
                fills,
                account_marks: marks,
            } = sequenced_from_lines(lines, model_id)?;
            let last: i64 = self
                .connection
                .query_row(
                    "SELECT last_committed_event_seq FROM run_models WHERE run_id=?1 AND model_id=?2",
                    params![run_id.as_str(), model_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql_error)?
                .ok_or_else(|| LabError::InvalidConfig("unknown run model".into()))?;
            return Ok(StoredSequenced {
                signals,
                order_events,
                fills,
                marks,
                last_seq: nonnegative_u64(last, "model last event sequence")?,
            });
        }
        let signals: Vec<SignalRecord> = load_json_records(
            &self.connection,
            "SELECT record_json FROM signals WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
            run_id,
            model_id,
        )?;
        let order_events: Vec<OrderRecord> = load_json_records(
            &self.connection,
            "SELECT record_json FROM order_events WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
            run_id,
            model_id,
        )?;
        let fills = load_fills(&self.connection, run_id, model_id)?;
        let marks: Vec<AccountMark> = load_json_records(
            &self.connection,
            "SELECT record_json FROM account_marks WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
            run_id,
            model_id,
        )?;
        let last: i64 = self
            .connection
            .query_row(
                "SELECT last_committed_event_seq FROM run_models WHERE run_id=?1 AND model_id=?2",
                params![run_id.as_str(), model_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run model".into()))?;
        Ok(StoredSequenced {
            signals,
            order_events,
            fills,
            marks,
            last_seq: nonnegative_u64(last, "model last event sequence")?,
        })
    }
}

fn load_json_records<T: serde::de::DeserializeOwned>(
    connection: &rusqlite::Connection,
    sql: &'static str,
    run_id: &RunId,
    model_id: &ModelId,
) -> Result<Vec<T>, LabError> {
    let mut statement = connection.prepare(sql).map_err(sql_error)?;
    let rows = statement
        .query_map(params![run_id.as_str(), model_id.as_str()], |row| {
            row.get::<_, String>(0)
        })
        .map_err(sql_error)?;
    rows.map(|row| serde_json::from_str(&row.map_err(sql_error)?).map_err(json_error))
        .collect()
}

fn load_fills(
    connection: &rusqlite::Connection,
    run_id: &RunId,
    model_id: &ModelId,
) -> Result<Vec<FillRecord>, LabError> {
    let mut statement = connection.prepare(
        "SELECT record_json,liquidity_source_bar_id,liquidity_source_close_time_ms FROM fills WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
    ).map_err(sql_error)?;
    let rows = statement
        .query_map(params![run_id.as_str(), model_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .map_err(sql_error)?;
    let mut fills = Vec::new();
    for row in rows {
        let (json, source_id, close_time) = row.map_err(sql_error)?;
        let fill: FillRecord = serde_json::from_str(&json).map_err(json_error)?;
        if source_id.as_deref() != Some(fill.liquidity_source_bar_id.as_str())
            || close_time != Some(timestamp_ms(fill.liquidity_source_close_time))
        {
            return Err(LabError::DataCorrupt(format!(
                "fill liquidity source columns disagree with record: {}",
                fill.fill_id
            )));
        }
        fills.push(fill);
    }
    Ok(fills)
}

struct StoredModelRow {
    market: String,
    strategy_json: String,
    status: String,
    status_reason: Option<String>,
    last_committed_event_seq: i64,
    final_digest: Option<String>,
}

fn query_terminal_model_row(
    store: &Store,
    run_id: &RunId,
    model_id: &ModelId,
) -> Result<Option<StoredModelRow>, LabError> {
    store
        .connection
        .query_row(
            "SELECT market,strategy_json,status,status_reason,last_committed_event_seq,final_digest FROM run_models WHERE run_id=?1 AND model_id=?2 AND status IS NOT NULL",
            params![run_id.as_str(), model_id.as_str()],
            |row| {
                Ok(StoredModelRow {
                    market: row.get(0)?,
                    strategy_json: row.get(1)?,
                    status: row.get(2)?,
                    status_reason: row.get(3)?,
                    last_committed_event_seq: row.get(4)?,
                    final_digest: row.get(5)?,
                })
            },
        )
        .optional()
        .map_err(sql_error)
}

fn load_model_from_row(
    store: &Store,
    run_id: &RunId,
    model_id: &ModelId,
    row: StoredModelRow,
    source: &RunLedgerSource,
) -> Result<ModelLedger, LabError> {
    let sequenced = store.load_sequenced_model(run_id, model_id, source)?;
    let orders: Vec<OrderRecord> = if let RunLedgerSource::Sealed(lines) = source {
        records_of_kind(lines, model_id, backcraft_contracts::LedgerSection::Orders)?
    } else {
        load_json_records(
            &store.connection,
            "SELECT record_json FROM orders WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
            run_id,
            model_id,
        )?
    };
    let episodes: Vec<EpisodeRecord> = load_json_records(
        &store.connection,
        "SELECT record_json FROM episodes WHERE run_id=?1 AND model_id=?2 ORDER BY opened_at_ms,episode_id",
        run_id,
        model_id,
    )?;
    build_model_from_parts(model_id, row, sequenced, orders, episodes)
}

fn build_model_from_parts(
    model_id: &ModelId,
    row: StoredModelRow,
    sequenced: StoredSequenced,
    orders: Vec<OrderRecord>,
    episodes: Vec<EpisodeRecord>,
) -> Result<ModelLedger, LabError> {
    let ledger = ModelLedger {
        model_id: model_id.clone(),
        market: backcraft_contracts::MarketId::parse_upbit(&row.market)?,
        strategy: serde_json::from_str(&row.strategy_json).map_err(json_error)?,
        status: serde_json::from_value(serde_json::Value::String(row.status))
            .map_err(json_error)?,
        status_reason: row.status_reason,
        signals: sequenced.signals,
        orders,
        order_events: sequenced.order_events,
        fills: sequenced.fills,
        episodes,
        account_marks: sequenced.marks,
        last_event_seq: nonnegative_u64(row.last_committed_event_seq, "model last event sequence")?,
    };
    if row.final_digest.as_deref()
        != Some(backcraft_contracts::ContentHash::of_value(&ledger)?.as_str())
    {
        return Err(LabError::DataCorrupt(format!(
            "model final digest mismatch: {model_id}"
        )));
    }
    Ok(ledger)
}

fn load_streamed_model_from_row(
    store: &Store,
    run_id: &RunId,
    model_id: &ModelId,
    row: StoredModelRow,
    mut facts: StreamedModelFacts,
) -> Result<ModelLedger, LabError> {
    let ModelFactVectors {
        signals,
        order_events,
        fills,
        account_marks,
    } = facts.finish_sequenced()?;
    let last: i64 = store
        .connection
        .query_row(
            "SELECT last_committed_event_seq FROM run_models WHERE run_id=?1 AND model_id=?2",
            params![run_id.as_str(), model_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::InvalidConfig("unknown run model".into()))?;
    let sequenced = StoredSequenced {
        signals,
        order_events,
        fills,
        marks: account_marks,
        last_seq: nonnegative_u64(last, "model last event sequence")?,
    };
    let orders = facts.finish_orders()?;
    let episodes: Vec<EpisodeRecord> = load_json_records(
        &store.connection,
        "SELECT record_json FROM episodes WHERE run_id=?1 AND model_id=?2 ORDER BY opened_at_ms,episode_id",
        run_id,
        model_id,
    )?;
    build_model_from_parts(model_id, row, sequenced, orders, episodes)
}

impl Store {
    pub(super) fn load_run_bundle_internal(
        &self,
        run_id: &RunId,
        semantic_digest: Option<backcraft_contracts::ContentHash>,
    ) -> Result<RunBundle, LabError> {
        let header = self
            .load_run_header(run_id)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run".into()))?;
        let plan = self
            .load_plan(&header.plan_id)?
            .ok_or_else(|| LabError::DataCorrupt("run plan missing".into()))?;
        let mut datasets = Vec::with_capacity(plan.resolved.dataset_digests.len());
        for (dataset_id, digest) in &plan.resolved.dataset_digests {
            let dataset = self.load_dataset(dataset_id)?.ok_or_else(|| {
                LabError::DataCorrupt(format!("run dataset missing: {dataset_id}"))
            })?;
            if &dataset.manifest.semantic_digest != digest {
                return Err(LabError::DataCorrupt(format!(
                    "run dataset digest mismatch: {dataset_id}"
                )));
            }
            datasets.push(dataset);
        }
        let mut models = Vec::with_capacity(plan.resolved.admissions.len());
        let ledger_state = read_run_ledger_state(self, run_id)?;
        if ledger_state == RunLedgerState::Compacted {
            let mut streamed_facts: BTreeMap<_, _> = plan
                .resolved
                .admissions
                .iter()
                .map(|admission| (admission.model_id.clone(), StreamedModelFacts::default()))
                .collect();
            if !self.visit_run_ledger_lines_borrowed(run_id, |line| {
                if let Some(facts) = streamed_facts.get_mut(line.model_id.as_ref()) {
                    facts.observe(&line);
                }
            })? {
                return Err(LabError::DataCorrupt(
                    "compacted run has no ledger chunks".into(),
                ));
            }
            for admission in &plan.resolved.admissions {
                let model_id = admission.model_id.clone();
                let row = query_terminal_model_row(self, run_id, &model_id)?.ok_or_else(|| {
                    LabError::Conflict(format!("run model is not terminal: {model_id}"))
                })?;
                let facts = streamed_facts.remove(&model_id).ok_or_else(|| {
                    LabError::Internal("streamed facts missing for plan admission".into())
                })?;
                models.push(load_streamed_model_from_row(
                    self, run_id, &model_id, row, facts,
                )?);
            }
        } else {
            let ledger_source = RunLedgerSource::Detail;
            for admission in &plan.resolved.admissions {
                let model_id = admission.model_id.clone();
                let row = query_terminal_model_row(self, run_id, &model_id)?.ok_or_else(|| {
                    LabError::Conflict(format!("run model is not terminal: {model_id}"))
                })?;
                models.push(load_model_from_row(
                    self,
                    run_id,
                    &model_id,
                    row,
                    &ledger_source,
                )?);
            }
        }
        Ok(RunBundle {
            manifest: header.manifest,
            plan: plan.resolved,
            datasets,
            models,
            semantic_digest: semantic_digest.unwrap_or_else(|| {
                backcraft_contracts::ContentHash::of_bytes(b"pending-run-semantic")
            }),
        })
    }
}

pub(super) fn derive_run_state(models: &[ModelLedger]) -> JobStatus {
    let completed = models
        .iter()
        .filter(|model| model.status == ModelStatus::Completed)
        .count();
    let failed = models
        .iter()
        .any(|model| model.status == ModelStatus::Failed);
    if failed {
        JobStatus::Failed
    } else if completed == models.len() {
        JobStatus::Completed
    } else if completed > 0 {
        JobStatus::Partial
    } else {
        JobStatus::Blocked
    }
}
