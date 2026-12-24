//! Durable run lifecycle, artifact verification, and paged result queries.

mod ledger_page;
mod publish;
mod read_summary;
#[cfg(test)]
mod tests;

pub(super) use publish::{insert_artifact_row, insert_run_comparisons, insert_validation_row};

use super::super::{
    Store, enum_text, io_error, json_error, nonnegative_u64, reject_symlink_chain, sql_error,
    timestamp_ms, validate_relative_path,
};
use backcraft_contracts::{
    AccountMark, ArtifactId, ArtifactRef, AttemptState, EpisodeRecord, FillRecord, JobPayload,
    JobStatus, LabError, LedgerSection, MarketId, ModelId, OrderRecord, Page, PlanId, ResultQuery,
    RunBundle, RunHeader, RunId, SignalRecord, UtcTimestamp, ValidationReport, strategy_binding,
};
use ledger_page::{QueryTable, query_json_page, resolve_query_model};
use rusqlite::{OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

const MAX_RESULT_LIMIT: u32 = 100;

/// Immutable plan time-range and model-market map cached across consecutive
/// fact-batch appends for the same frozen `PlanId`.
pub(crate) struct CachedPlanBatchBounds {
    pub(crate) plan_id: PlanId,
    pub(crate) start: UtcTimestamp,
    pub(crate) end: UtcTimestamp,
    pub(crate) model_markets: BTreeMap<ModelId, MarketId>,
}

/// Borrowed slice view of one bounded fact batch, avoiding upfront `ModelLedger`
/// deep clones when persisting backtest models.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModelFactSlices<'a> {
    pub signals: &'a [SignalRecord],
    pub order_events: &'a [OrderRecord],
    pub fills: &'a [FillRecord],
    pub account_marks: &'a [AccountMark],
}

#[derive(Debug, Clone, Default)]
pub struct ModelFactBatch {
    pub signals: Vec<SignalRecord>,
    pub order_events: Vec<OrderRecord>,
    pub fills: Vec<FillRecord>,
    pub account_marks: Vec<AccountMark>,
}

impl ModelFactBatch {
    /// Borrow all four record vectors as a zero-copy [`ModelFactSlices`] view.
    #[must_use]
    pub fn as_slices(&self) -> ModelFactSlices<'_> {
        ModelFactSlices {
            signals: &self.signals,
            order_events: &self.order_events,
            fills: &self.fills,
            account_marks: &self.account_marks,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ResultPage {
    Signals(Page<SignalRecord>),
    Orders(Page<OrderRecord>),
    OrderEvents(Page<OrderRecord>),
    Fills(Page<FillRecord>),
    Episodes(Page<EpisodeRecord>),
    Equity(Page<AccountMark>),
}

pub(super) struct PreparedRunPublication {
    pub final_state: JobStatus,
    pub validation: ValidationReport,
    pub completed_models: u64,
    pub blocked_models: u64,
}

impl Store {
    /// Begin a durable run only for the currently running backtest attempt and frozen plan.
    ///
    /// # Errors
    /// Rejects stale/mismatched identities, illegal state, or SQLite failure.
    pub fn begin_run(&mut self, header: &RunHeader) -> Result<RunId, LabError> {
        if header.state != JobStatus::Running
            || header.last_committed_event_seq != 0
            || header.semantic_digest.is_some()
        {
            return Err(LabError::InvalidConfig(
                "new run header must be RUNNING with no committed facts/digest".into(),
            ));
        }
        let plan = self.load_plan(&header.plan_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown run plan {}", header.plan_id))
        })?;
        let attempt = self.load_attempt(&header.manifest.attempt_id)?;
        if attempt.job_id != header.manifest.job_id
            || !matches!(
                attempt.state,
                AttemptState::Running {
                    cancel_requested_at: None,
                    ..
                }
            )
        {
            return Err(LabError::Conflict(
                "run attempt is not the active uncancelled RUNNING attempt".into(),
            ));
        }
        let job = self
            .get_job(&attempt.job_id)?
            .ok_or_else(|| LabError::DataCorrupt("run job missing".into()))?;
        match &job.payload {
            JobPayload::Backtest { request }
                if request.plan_id == header.plan_id
                    && request.input_digest == plan.resolved.input_digest => {}
            _ => {
                return Err(LabError::Conflict(
                    "run job payload does not match frozen plan".into(),
                ));
            }
        }
        if header.manifest.run_id.as_str().is_empty() {
            return Err(LabError::InvalidConfig("run id is required".into()));
        }
        let header_json = serde_json::to_string(&header.manifest).map_err(json_error)?;
        if let Some(existing) = self
            .connection
            .query_row(
                "SELECT manifest_json,plan_id FROM runs WHERE id=?1",
                [header.manifest.run_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?
        {
            return if existing == (header_json, header.plan_id.to_string()) {
                Ok(header.manifest.run_id.clone())
            } else {
                Err(LabError::Conflict(
                    "run id already has different content".into(),
                ))
            };
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        transaction.execute(
            "INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,last_committed_event_seq,manifest_json) VALUES (?1,?2,?3,?4,?5,?6,0,?7)",
            params![header.manifest.run_id.as_str(), header.manifest.job_id.as_str(), header.manifest.attempt_id.as_str(), header.plan_id.as_str(), enum_text(&JobStatus::Running)?, timestamp_ms(header.manifest.created_at), header_json],
        ).map_err(sql_error)?;
        if !plan.resolved.admissions.is_empty() {
            let mut insert_model = transaction
                .prepare(
                    "INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json,policy_id,policy_revision_id,policy_definition_digest) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                )
                .map_err(sql_error)?;
            for admission in &plan.resolved.admissions {
                let strategy = strategy_binding(&plan.resolved, admission)?;
                let policy = strategy.policy_ref();
                insert_model
                    .execute(params![
                        header.manifest.run_id.as_str(),
                        admission.model_id.as_str(),
                        admission.market.code(),
                        enum_text(&admission.strategy)?,
                        serde_json::to_string(&strategy).map_err(json_error)?,
                        policy.map(|reference| reference.policy_id.as_str()),
                        policy.map(|reference| reference.revision_id.as_str()),
                        policy.map(|reference| reference.definition_digest.as_str())
                    ])
                    .map_err(sql_error)?;
            }
        }
        transaction.commit().map_err(sql_error)?;
        Ok(header.manifest.run_id.clone())
    }

    pub(super) fn plan_batch_bounds(
        &mut self,
        plan_id: &PlanId,
    ) -> Result<&CachedPlanBatchBounds, LabError> {
        let needs_load = self
            .cached_plan_batch_bounds
            .as_ref()
            .is_none_or(|cached| &cached.plan_id != plan_id);
        if needs_load {
            let plan = self
                .load_plan(plan_id)?
                .ok_or_else(|| LabError::DataCorrupt("run plan missing".into()))?;
            let model_markets = plan
                .resolved
                .admissions
                .into_iter()
                .map(|admission| (admission.model_id, admission.market))
                .collect();
            self.cached_plan_batch_bounds = Some(CachedPlanBatchBounds {
                plan_id: plan_id.clone(),
                start: plan.resolved.spec.range.start(),
                end: plan.resolved.spec.range.end(),
                model_markets,
            });
        }
        self.cached_plan_batch_bounds
            .as_ref()
            .ok_or_else(|| LabError::Internal("plan batch bounds cache missing after load".into()))
    }

    /// Load a complete immutable run bundle with all frozen inputs.
    ///
    /// # Errors
    /// Returns an error for incomplete/corrupt references or SQLite failure.
    pub fn load_run_bundle(&self, run_id: &RunId) -> Result<Option<RunBundle>, LabError> {
        let header = self.load_run_header(run_id)?;
        let Some(header) = header else {
            return Ok(None);
        };
        let Some(digest) = header.semantic_digest else {
            return Err(LabError::Conflict("run is not finalized".into()));
        };
        self.load_run_bundle_internal(run_id, Some(digest))
            .map(Some)
    }

    /// Load durable run header/status details.
    ///
    /// # Errors
    /// Returns an error for corrupt serialized state or SQLite failure.
    pub fn load_run_header(&self, run_id: &RunId) -> Result<Option<RunHeader>, LabError> {
        self.connection.query_row(
            "SELECT manifest_json,plan_id,state,last_committed_event_seq,semantic_digest FROM runs WHERE id=?1",
            [run_id.as_str()],
            |row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?,row.get::<_, String>(2)?,row.get::<_, i64>(3)?,row.get::<_, Option<String>>(4)?)),
        ).optional().map_err(sql_error)?.map(|row| Ok(RunHeader {
            manifest: serde_json::from_str(&row.0).map_err(json_error)?,
            plan_id: PlanId::new(row.1)?,
            state: serde_json::from_value(serde_json::Value::String(row.2)).map_err(json_error)?,
            last_committed_event_seq: nonnegative_u64(row.3, "run last event sequence")?,
            semantic_digest: row.4.map(backcraft_contracts::ContentHash::try_from).transpose()?,
        })).transpose()
    }

    pub(super) fn validate_artifact_publication(
        &self,
        artifacts: &[ArtifactRef],
    ) -> Result<(), LabError> {
        let mut ids = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for artifact in artifacts {
            if !ids.insert(artifact.id.as_str()) || !paths.insert(artifact.relative_path.as_str()) {
                return Err(LabError::Conflict(
                    "artifact publication contains duplicate id or path".into(),
                ));
            }
            self.validate_artifact_file(artifact)?;
        }
        Ok(())
    }

    fn validate_artifact_file(&self, artifact: &ArtifactRef) -> Result<(), LabError> {
        validate_relative_path(&artifact.relative_path)?;
        if !artifact.relative_path.starts_with("exports/") {
            return Err(LabError::InvalidConfig(
                "artifact must be below exports/".into(),
            ));
        }
        let path = self.raw_objects().root.join(&artifact.relative_path);
        reject_symlink_chain(&self.raw_objects().root, &path)?;
        let bytes = fs::read(&path).map_err(io_error("read artifact"))?;
        let actual_bytes = u64::try_from(bytes.len()).map_err(|_| {
            LabError::ResourceLimit("artifact size exceeds platform capacity".into())
        })?;
        if actual_bytes != artifact.bytes
            || backcraft_contracts::ContentHash::of_bytes(&bytes) != artifact.sha256
        {
            return Err(LabError::InputHashMismatch(
                "artifact length/hash mismatch".into(),
            ));
        }
        Ok(())
    }

    /// List immutable artifacts for one run.
    ///
    /// # Errors
    /// Returns an error for corrupt serialized state or SQLite failure.
    pub fn list_artifacts(&self, run_id: &RunId) -> Result<Vec<ArtifactRef>, LabError> {
        let mut statement = self
            .connection
            .prepare("SELECT artifact_json FROM run_artifacts WHERE run_id=?1 ORDER BY id")
            .map_err(sql_error)?;
        statement
            .query_map([run_id.as_str()], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .map(|row| serde_json::from_str(&row.map_err(sql_error)?).map_err(json_error))
            .collect()
    }

    /// Load one immutable artifact catalog entry.
    ///
    /// # Errors
    /// Returns an error for corrupt serialized state or SQLite failure.
    pub fn load_artifact(&self, id: &ArtifactId) -> Result<Option<ArtifactRef>, LabError> {
        self.connection
            .query_row(
                "SELECT artifact_json FROM run_artifacts WHERE id=?1",
                [id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?
            .map(|json| serde_json::from_str(&json).map_err(json_error))
            .transpose()
    }

    /// Resolve a catalogued artifact only after root, symlink, size, and hash checks.
    ///
    /// # Errors
    /// Rejects unknown, unsafe, or corrupt artifacts and filesystem failures.
    pub fn resolve_artifact_path(&self, id: &ArtifactId) -> Result<PathBuf, LabError> {
        let artifact = self
            .load_artifact(id)?
            .ok_or_else(|| LabError::InvalidConfig("unknown artifact".into()))?;
        validate_relative_path(&artifact.relative_path)?;
        if !artifact.relative_path.starts_with("exports/") {
            return Err(LabError::DataCorrupt(
                "catalogued artifact escaped exports/".into(),
            ));
        }
        let path = self.raw_objects().root.join(&artifact.relative_path);
        reject_symlink_chain(&self.raw_objects().root, &path)?;
        let bytes = fs::read(&path).map_err(io_error("read resolved artifact"))?;
        let actual_bytes = u64::try_from(bytes.len()).map_err(|_| {
            LabError::ResourceLimit("artifact size exceeds platform capacity".into())
        })?;
        if actual_bytes != artifact.bytes
            || backcraft_contracts::ContentHash::of_bytes(&bytes) != artifact.sha256
        {
            return Err(LabError::DataCorrupt(
                "catalogued artifact length/hash mismatch".into(),
            ));
        }
        Ok(path)
    }

    /// The model a result query reads: its cursor's, its explicit one, or the
    /// run's first terminal model, as [`Self::query_result`] resolves it.
    ///
    /// # Errors
    /// Rejects an unknown model or a run without a terminal model.
    pub fn result_query_model(&self, query: &ResultQuery) -> Result<ModelId, LabError> {
        resolve_query_model(self, query)
    }

    /// Query one indexed result section with a typed bounded page.
    ///
    /// # Errors
    /// Rejects invalid cursors/limits/sections or corrupt SQLite state.
    pub fn query_result(&self, query: &ResultQuery) -> Result<ResultPage, LabError> {
        if query.limit == 0 || query.limit > MAX_RESULT_LIMIT {
            return Err(LabError::ResourceLimit(format!(
                "result limit must be 1..={MAX_RESULT_LIMIT}"
            )));
        }
        let model = resolve_query_model(self, query)?;
        let offset = query.cursor.as_ref().map_or(0, |cursor| cursor.offset);
        if query
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.model_id != model)
        {
            return Err(LabError::InvalidConfig(
                "result cursor model mismatch".into(),
            ));
        }
        match query.section {
            LedgerSection::Signals => {
                query_json_page(self, query, &model, offset, QueryTable::Signals)
                    .map(ResultPage::Signals)
            }
            LedgerSection::Orders => {
                query_json_page(self, query, &model, offset, QueryTable::Orders)
                    .map(ResultPage::Orders)
            }
            LedgerSection::OrderEvents => {
                query_json_page(self, query, &model, offset, QueryTable::OrderEvents)
                    .map(ResultPage::OrderEvents)
            }
            LedgerSection::Fills => query_json_page(self, query, &model, offset, QueryTable::Fills)
                .map(ResultPage::Fills),
            LedgerSection::Episodes => {
                query_json_page(self, query, &model, offset, QueryTable::Episodes)
                    .map(ResultPage::Episodes)
            }
            LedgerSection::Equity => {
                query_json_page(self, query, &model, offset, QueryTable::Marks)
                    .map(ResultPage::Equity)
            }
        }
    }
}
