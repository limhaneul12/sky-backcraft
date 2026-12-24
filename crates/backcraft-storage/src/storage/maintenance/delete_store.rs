//! Common two-step hard deletion over registered resource IDs.
//!
//! Preview computes the exact closure scope (dependents included), discloses
//! blockers/cascade/retained groups and returns a scoped confirmation token.
//! Execution recomputes the scope, refuses stale tokens, then deletes the
//! business rows in one transaction and removes the scope's exclusive files.
//! A minimal journal row drives file-removal recovery after interruption; it
//! never preserves deleted business content. Queued/running jobs always block.

use super::super::{Store, directory_size, json_error, sql_error, timestamp_ms};
use backcraft_contracts::{
    CollectionScheduleStatus, ContentHash, DELETE_PREVIEW_EXAMPLES, DELETE_PREVIEW_TTL_SECONDS,
    DatasetId, DeleteBlocker, DeleteBlockerClass, DeleteCascadeGroup, DeleteEntryKind,
    DeleteOutcome, DeletePreview, DeleteResource, DeleteRetainedGroup, HardDeleteRequest, LabError,
    PaperSessionId, PaperSessionState, PaperSessionWrite, PolicyDeleteItemRequest,
    PolicyDeleteItemStatus, PolicyDeletePreviewEcho, PolicyDeleteWriteRequest, PolicyId, RequestId,
    RunId, ScheduleId, UtcTimestamp,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static DIRECT_DELETE_REQUEST_SEQ: AtomicU64 = AtomicU64::new(0);

/// Result of a single-round-trip Desktop UI resource deletion (`POST /desktop/ui/resource-delete`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectResourceDeleteOutcome {
    pub deleted: bool,
    pub kind: String,
    pub id: String,
    pub reclaimed_bytes: Option<u64>,
}

/// Guard against unbounded closure expansion on corrupt cyclic state.
const SCOPE_FIXPOINT_LIMIT: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScopeFile {
    pub id: String,
    pub relative_path: String,
    pub bytes: u64,
}

/// Exact deletion scope: every business row and file removed by one execution.
#[derive(Debug, Default)]
pub(super) struct DeleteScope {
    policies: Vec<String>,
    policy_revisions: Vec<String>,
    plans: Vec<String>,
    jobs: Vec<String>,
    attempts: Vec<String>,
    runs: Vec<String>,
    datasets: Vec<String>,
    artifacts: Vec<String>,
    suites: Vec<String>,
    suite_cases: Vec<String>,
    schedules: Vec<String>,
    schedule_fires: Vec<String>,
    backups: Vec<String>,
    paper_sessions: Vec<String>,
    artifact_files: Vec<ScopeFile>,
    ledger_files: Vec<ScopeFile>,
    raw_files: Vec<ScopeFile>,
    backup_files: Vec<ScopeFile>,
    observations: u64,
    blockers: Vec<DeleteBlocker>,
    counts: Vec<(DeleteEntryKind, u64)>,
    retained_shared: Vec<DeleteRetainedGroup>,
    file_bytes: u64,
}

impl DeleteScope {
    fn total_rows(&self) -> u64 {
        self.counts.iter().map(|(_, count)| count).sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum JournalFileKind {
    RawDir,
    ExportFile,
    LedgerFile,
    ManagedBackup,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct JournalFile {
    kind: JournalFileKind,
    path: String,
    bytes: u64,
}

impl Store {
    /// Compute and disclose the exact hard-delete scope for one resource.
    ///
    /// # Errors
    /// Rejects unknown IDs, corrupt state, or SQLite failure.
    pub fn delete_preview(
        &self,
        resource: &DeleteResource,
        now: UtcTimestamp,
    ) -> Result<DeletePreview, LabError> {
        let scope = self.compute_delete_scope(resource)?;
        let expires_at = UtcTimestamp(
            now.0
                .checked_add_signed(chrono::Duration::seconds(
                    i64::try_from(DELETE_PREVIEW_TTL_SECONDS)
                        .map_err(|_| LabError::Internal("delete TTL overflow".into()))?,
                ))
                .ok_or_else(|| LabError::Internal("delete expiry overflow".into()))?,
        );
        let cascade_required = scope
            .blockers
            .iter()
            .any(|blocker| blocker.class == DeleteBlockerClass::LiveReference);
        let scope_digest = scope_digest(&scope)?;
        let confirmation_token = ContentHash::of_value(&serde_json::json!([
            scope_digest.as_str(),
            timestamp_ms(expires_at),
            cascade_required
        ]))?;
        Ok(DeletePreview {
            resource: resource.clone(),
            cascade_required,
            blockers: scope.blockers.clone(),
            cascade: cascade_groups(&scope),
            retained_shared: scope.retained_shared.clone(),
            reclaimable_file_bytes: Some(scope.file_bytes),
            exclusive_file_count: u64::try_from(
                scope.artifact_files.len()
                    + scope.raw_files.len()
                    + scope.ledger_files.len()
                    + scope.backup_files.len(),
            )
            .map_err(|_| LabError::Internal("file count overflow".into()))?,
            db_row_estimate: scope.total_rows(),
            scope_digest,
            expires_at,
            confirmation_token,
            irreversible: true,
        })
    }

    /// Execute a previewed hard deletion before its confirmation expires.
    ///
    /// The scope is recomputed and must match the preview digest exactly. Live
    /// references refuse without `cascade`; active jobs refuse unconditionally.
    ///
    /// # Errors
    /// Rejects unknown resources, stale/expired previews, live references without
    /// cascade, active jobs, file-removal failure, or SQLite failure.
    pub fn execute_hard_delete(
        &mut self,
        request: &HardDeleteRequest,
        now: UtcTimestamp,
    ) -> Result<DeleteOutcome, LabError> {
        let outcome = self.execute_hard_delete_rows(request, now)?;
        if outcome.deleted_db_rows > 0 {
            let _ = self.checkpoint_after_delete()?;
        }
        Ok(outcome)
    }

    /// Execute one server-validated single-round-trip resource deletion for the Desktop UI.
    ///
    /// - `"schedule"`: pauses an active schedule first, verifies no blockers remain, then hard-deletes.
    /// - `"paper_session"`: stops a non-stopped session first, verifies no blockers remain, then hard-deletes.
    /// - `"policy"`: refuses built-in or referenced policies (`409 CONFLICT`) and deletes unreferenced
    ///   USER policies through the policy-only deletion transaction.
    /// - `"run"` / `"dataset"`: refuses active jobs and protected references (`409 CONFLICT`), and
    ///   hard-deletes with cascade for ordinary live job/lineage links.
    ///
    /// # Errors
    /// Returns [`LabError::InvalidConfig`] for unsupported kinds or unknown IDs, and
    /// [`LabError::Conflict`] when protected references, active jobs, or built-in status block deletion.
    pub fn direct_delete_resource(
        &mut self,
        kind: &str,
        id: &str,
        now: UtcTimestamp,
    ) -> Result<DirectResourceDeleteOutcome, LabError> {
        let kind = kind.trim();
        let id = id.trim();
        if id.is_empty() {
            return Err(LabError::InvalidConfig(
                "resource id must be non-empty".into(),
            ));
        }
        match kind {
            "schedule" => {
                let schedule_id = ScheduleId::new(id)?;
                let schedule = self
                    .get_collection_schedule(&schedule_id)?
                    .ok_or_else(|| LabError::InvalidConfig(format!("unknown schedule: {id}")))?;
                if schedule.status == CollectionScheduleStatus::Active {
                    let _ = self.pause_collection_schedule(&schedule_id, now)?;
                }
                let preview =
                    self.delete_preview(&DeleteResource::Schedule { schedule_id }, now)?;
                if !preview.blockers.is_empty() {
                    return Err(LabError::Conflict(format!(
                        "schedule cannot be deleted: {}",
                        format_delete_blockers(&preview.blockers)
                    )));
                }
                self.cascade_delete_previewed(kind, id, preview, now)
            }
            "paper_session" => {
                let session_id = PaperSessionId::new(id)?;
                let current = self.paper_get_session(&session_id, now)?;
                if current.session.state != PaperSessionState::Stopped {
                    let stop_request_id = next_direct_delete_request_id("desktop-paper-stop", now)?;
                    let _ = self.paper_write(
                        &PaperSessionWrite::Stop {
                            request_id: stop_request_id,
                            session_id: session_id.clone(),
                            expected_sequence: current.session.sequence,
                        },
                        now,
                    )?;
                }
                let preview =
                    self.delete_preview(&DeleteResource::PaperSession { session_id }, now)?;
                if !preview.blockers.is_empty() {
                    return Err(LabError::Conflict(format!(
                        "paper session cannot be deleted: {}",
                        format_delete_blockers(&preview.blockers)
                    )));
                }
                self.cascade_delete_previewed(kind, id, preview, now)
            }
            "policy" => self.direct_delete_policy(id, now),
            "run" => {
                let run_id = RunId::new(id)?;
                self.direct_hard_delete_with_cascade(kind, id, &DeleteResource::Run { run_id }, now)
            }
            "dataset" => {
                let dataset_id = DatasetId::new(id)?;
                self.direct_hard_delete_with_cascade(
                    kind,
                    id,
                    &DeleteResource::Dataset { dataset_id },
                    now,
                )
            }
            _ => Err(LabError::InvalidConfig(format!(
                "unsupported resource delete kind: {kind} (expected policy, run, dataset, schedule, or paper_session)"
            ))),
        }
    }

    fn direct_delete_policy(
        &mut self,
        id: &str,
        now: UtcTimestamp,
    ) -> Result<DirectResourceDeleteOutcome, LabError> {
        let policy_id = PolicyId::new(id)?;
        let preview = self.delete_preview(
            &DeleteResource::Policy {
                policy_id: policy_id.clone(),
            },
            now,
        )?;
        if !preview.blockers.is_empty() {
            return Err(LabError::Conflict(format!(
                "policy cannot be deleted: {}",
                format_delete_blockers(&preview.blockers)
            )));
        }
        let request_id = next_direct_delete_request_id("desktop-policy-del", now)?;
        let write_request = PolicyDeleteWriteRequest {
            request_id: request_id.clone(),
            items: vec![PolicyDeleteItemRequest {
                policy_id: policy_id.clone(),
                preview: Some(PolicyDeletePreviewEcho {
                    scope_digest: Some(preview.scope_digest.clone()),
                    expires_at: Some(preview.expires_at),
                    confirmation_token: Some(preview.confirmation_token.clone()),
                }),
            }],
            confirmation_text: policy_id.as_str().to_owned(),
        };
        match self.begin_policy_delete_request(&write_request)? {
            PolicyDeleteAdmission::Started => {
                self.apply_policy_delete_item(&request_id, &policy_id)?;
                let readback = self.policy_delete_readback(&request_id)?;
                let item = readback
                    .items
                    .as_deref()
                    .and_then(|items| items.first())
                    .ok_or_else(|| {
                        LabError::Internal("policy delete readback omitted item result".into())
                    })?;
                if item.status == PolicyDeleteItemStatus::Deleted {
                    Ok(DirectResourceDeleteOutcome {
                        deleted: true,
                        kind: "policy".to_owned(),
                        id: id.to_owned(),
                        reclaimed_bytes: Some(0),
                    })
                } else {
                    let reason = item
                        .reason_code
                        .map_or_else(|| format!("{:?}", item.status), |code| format!("{code:?}"));
                    Err(LabError::Conflict(format!(
                        "policy cannot be deleted: {reason}"
                    )))
                }
            }
            PolicyDeleteAdmission::Rejected(err) => Err(LabError::Conflict(format!(
                "policy delete rejected: {:?}",
                err.error.code
            ))),
            PolicyDeleteAdmission::Existing(readback) => {
                let deleted = readback
                    .items
                    .as_deref()
                    .and_then(|items| items.first())
                    .is_some_and(|item| item.status == PolicyDeleteItemStatus::Deleted);
                if deleted {
                    Ok(DirectResourceDeleteOutcome {
                        deleted: true,
                        kind: "policy".to_owned(),
                        id: id.to_owned(),
                        reclaimed_bytes: Some(0),
                    })
                } else {
                    Err(LabError::Conflict(
                        "policy delete request already recorded without deletion".into(),
                    ))
                }
            }
        }
    }

    fn direct_hard_delete_with_cascade(
        &mut self,
        kind: &str,
        id: &str,
        resource: &DeleteResource,
        now: UtcTimestamp,
    ) -> Result<DirectResourceDeleteOutcome, LabError> {
        let preview = self.delete_preview(resource, now)?;
        let hard_blockers: Vec<DeleteBlocker> = preview
            .blockers
            .iter()
            .filter(|blocker| {
                matches!(
                    blocker.class,
                    DeleteBlockerClass::ActiveJob | DeleteBlockerClass::ProtectedReference
                )
            })
            .cloned()
            .collect();
        if !hard_blockers.is_empty() {
            return Err(LabError::Conflict(format!(
                "{kind} cannot be deleted: {}",
                format_delete_blockers(&hard_blockers)
            )));
        }
        self.cascade_delete_previewed(kind, id, preview, now)
    }

    /// Cascade-delete a preview whose blockers the caller has already refused.
    fn cascade_delete_previewed(
        &mut self,
        kind: &str,
        id: &str,
        preview: DeletePreview,
        now: UtcTimestamp,
    ) -> Result<DirectResourceDeleteOutcome, LabError> {
        let outcome = self.execute_hard_delete(
            &HardDeleteRequest {
                preview,
                cascade: true,
            },
            now,
        )?;
        Ok(DirectResourceDeleteOutcome {
            deleted: true,
            kind: kind.to_owned(),
            id: id.to_owned(),
            reclaimed_bytes: Some(outcome.deleted_file_bytes),
        })
    }

    /// Execute previewed resources with one final WAL fold, never a per-item VACUUM.
    /// # Errors
    /// Preserves each resource's preview, protection and journal checks.
    pub fn execute_hard_delete_batch(
        &mut self,
        requests: &[HardDeleteRequest],
        now: UtcTimestamp,
    ) -> Result<Vec<DeleteOutcome>, LabError> {
        if requests.is_empty() || requests.len() > backcraft_contracts::MAX_HARD_DELETE_BATCH {
            return Err(LabError::InvalidConfig(format!(
                "hard-delete batch requires 1..={} previewed requests",
                backcraft_contracts::MAX_HARD_DELETE_BATCH,
            )));
        }
        let outcomes = requests
            .iter()
            .map(|request| self.execute_hard_delete_rows(request, now))
            .collect::<Result<Vec<_>, _>>()?;
        if outcomes.iter().any(|outcome| outcome.deleted_db_rows > 0) {
            let _ = self.checkpoint_after_delete()?;
        }
        Ok(outcomes)
    }

    fn execute_hard_delete_rows(
        &mut self,
        request: &HardDeleteRequest,
        now: UtcTimestamp,
    ) -> Result<DeleteOutcome, LabError> {
        let preview = &request.preview;
        if now >= preview.expires_at {
            return Err(LabError::Conflict(
                "delete preview confirmation expired; request a new preview".into(),
            ));
        }
        self.recover_pending_deletions()?;
        let scope = self.compute_delete_scope(&preview.resource)?;
        let scope_digest = scope_digest(&scope)?;
        if scope_digest != preview.scope_digest {
            return Err(LabError::Conflict(
                "delete scope changed since the preview; request a new preview".into(),
            ));
        }
        let cascade_required = scope
            .blockers
            .iter()
            .any(|blocker| blocker.class == DeleteBlockerClass::LiveReference);
        let expected = ContentHash::of_value(&serde_json::json!([
            scope_digest.as_str(),
            timestamp_ms(preview.expires_at),
            cascade_required
        ]))?;
        if expected != preview.confirmation_token {
            return Err(LabError::Conflict(
                "delete confirmation token does not match the preview".into(),
            ));
        }
        if !request.cascade && cascade_required {
            return Err(LabError::Conflict(
                "live references block this delete; pass cascade after reviewing the preview"
                    .into(),
            ));
        }
        if let Some(blocker) = scope.blockers.iter().find(|blocker| {
            matches!(
                blocker.class,
                DeleteBlockerClass::ActiveJob | DeleteBlockerClass::ProtectedReference
            )
        }) {
            return Err(LabError::Conflict(format!(
                "protected state refuses deletion: {} ({})",
                blocker.reference, blocker.reason
            )));
        }
        let deleted_rows = self.delete_scope_rows(&scope, &scope_digest, &preview.resource, now)?;
        let (files, bytes) = remove_scope_files(&self.raw.root, &scope)?;
        if !scope.raw_files.is_empty() {
            self.raw.capacity.invalidate_raw_cache();
        }
        // Deletion never runs a full VACUUM: repeated per-delete rewrites
        // amplify WAL and I/O on batch cleanups. A passive checkpoint folds
        // what it can cheaply; physical compaction is the explicit
        // storage_maintenance action=compact operation.
        Ok(DeleteOutcome {
            resource: preview.resource.clone(),
            deleted_db_rows: deleted_rows,
            deleted_files: u64::try_from(files)
                .map_err(|_| LabError::Internal("deleted file count overflow".into()))?,
            deleted_file_bytes: bytes,
            retained_shared_raw_objects: scope
                .retained_shared
                .iter()
                .find(|group| group.kind == DeleteEntryKind::RawObject)
                .map_or(0, |group| group.count),
        })
    }

    /// Finish pending file removals left by an interrupted deletion.
    ///
    /// # Errors
    /// Returns an error when recorded files cannot be removed or are unsafe paths.
    pub fn recover_pending_deletions(&mut self) -> Result<u64, LabError> {
        let rows = pending_journal_rows(&self.connection)?;
        let mut recovered = 0_u64;
        for (id, files_json) in rows {
            remove_journal_files(&self.raw.root, &files_json)?;
            self.connection
                .execute("DELETE FROM deletion_journal WHERE id=?1", [id])
                .map_err(sql_error)?;
            recovered += 1;
        }
        if recovered > 0 {
            self.raw.capacity.invalidate_raw_cache();
        }
        Ok(recovered)
    }

    /// Cheap post-delete WAL fold. Returns whether a checkpoint ran; this is
    /// never a physical compaction.
    fn checkpoint_after_delete(&self) -> Result<bool, LabError> {
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(PASSIVE);")
            .map_err(sql_error)?;
        Ok(true)
    }

    fn init_scope_tables(&self) -> Result<(), LabError> {
        self.connection
            .execute_batch(SCOPE_TABLE_SQL)
            .map_err(sql_error)
    }

    fn seeded_id(
        &self,
        exists_sql: &str,
        insert_sql: &str,
        id: &str,
        kind: &str,
    ) -> Result<(), LabError> {
        let exists = self
            .connection
            .query_row(exists_sql, params![id], |_| Ok(()))
            .optional()
            .map_err(sql_error)?;
        if exists.is_none() {
            return Err(LabError::InvalidConfig(format!(
                "unknown {kind} ID for deletion: {id}"
            )));
        }
        self.connection
            .execute(insert_sql, params![id])
            .map_err(sql_error)?;
        Ok(())
    }

    fn seed_delete_resource(&self, resource: &DeleteResource) -> Result<(), LabError> {
        use DeleteResource as R;
        match resource {
            R::Policy { policy_id } => self.seeded_id(
                "SELECT 1 FROM policies WHERE policy_id=?1",
                "INSERT OR IGNORE INTO del_policies(id) VALUES (?1)",
                policy_id.as_str(),
                "policy",
            ),
            R::Dataset { dataset_id } => self.seeded_id(
                "SELECT 1 FROM datasets WHERE id=?1",
                "INSERT OR IGNORE INTO del_datasets(id) VALUES (?1)",
                dataset_id.as_str(),
                "dataset",
            ),
            R::Job { job_id } => self.seeded_id(
                "SELECT 1 FROM jobs WHERE id=?1",
                "INSERT OR IGNORE INTO del_jobs(id) VALUES (?1)",
                job_id.as_str(),
                "job",
            ),
            R::Run { run_id } => self.seeded_id(
                "SELECT 1 FROM runs WHERE id=?1 UNION ALL SELECT 1 FROM portfolio_runs WHERE id=?1",
                "INSERT OR IGNORE INTO del_runs(id) VALUES (?1)",
                run_id.as_str(),
                "run",
            ),
            R::Artifact { artifact_id } => self.seeded_id(
                "SELECT 1 FROM run_artifacts WHERE id=?1",
                "INSERT OR IGNORE INTO del_artifacts(id) VALUES (?1)",
                artifact_id.as_str(),
                "artifact",
            ),
            R::Suite { suite_id } => self.seeded_id(
                "SELECT 1 FROM research_suites WHERE id=?1",
                "INSERT OR IGNORE INTO del_suites(id) VALUES (?1)",
                suite_id.as_str(),
                "suite",
            ),
            R::Schedule { schedule_id } => self.seeded_id(
                "SELECT 1 FROM collection_schedules WHERE id=?1",
                "INSERT OR IGNORE INTO del_schedules(id) VALUES (?1)",
                schedule_id.as_str(),
                "schedule",
            ),
            R::Backup { backup_id } => self.seeded_id(
                "SELECT 1 FROM managed_backups WHERE id=?1",
                "INSERT OR IGNORE INTO del_backups(id) VALUES (?1)",
                backup_id.as_str(),
                "backup",
            ),
            R::PaperSession { session_id } => self.seeded_id(
                "SELECT 1 FROM paper_sessions WHERE session_id=?1",
                "INSERT OR IGNORE INTO del_paper_sessions(id) VALUES (?1)",
                session_id.as_str(),
                "paper session",
            ),
        }
    }

    /// Compute the full deletion closure for one resource on the scope tables.
    fn compute_delete_scope(&self, resource: &DeleteResource) -> Result<DeleteScope, LabError> {
        self.init_scope_tables()?;
        self.seed_delete_resource(resource)?;
        for _ in 0..SCOPE_FIXPOINT_LIMIT {
            let mut added = 0_usize;
            for edge in SCOPE_EDGES {
                added += self.connection.execute(edge, []).map_err(sql_error)?;
            }
            if added == 0 {
                break;
            }
        }
        let mut scope = DeleteScope {
            blockers: self.live_reference_blockers(resource)?,
            ..DeleteScope::default()
        };
        scope.policies = self.ordered_ids("del_policies")?;
        scope.plans = self.ordered_ids("del_plans")?;
        scope.jobs = self.ordered_ids("del_jobs")?;
        scope.attempts = self.ordered_ids("del_attempts")?;
        scope.runs = self.ordered_ids("del_runs")?;
        scope.datasets = self.ordered_ids("del_datasets")?;
        scope.artifacts = self.ordered_ids("del_artifacts")?;
        scope.suites = self.ordered_ids("del_suites")?;
        scope.suite_cases = self.ordered_ids("del_suite_cases")?;
        scope.schedules = self.ordered_ids("del_schedules")?;
        scope.schedule_fires = self.ordered_ids("del_schedule_fires")?;
        scope.backups = self.ordered_ids("del_backups")?;
        scope.paper_sessions = self.ordered_ids("del_paper_sessions")?;
        self.connection
            .execute(
                "INSERT OR IGNORE INTO del_revisions SELECT revision_id FROM policy_revisions WHERE policy_id IN (SELECT id FROM del_policies)",
                [],
            )
            .map_err(sql_error)?;
        scope.policy_revisions = self.ordered_ids("del_revisions")?;
        self.protected_automation_blockers(&mut scope)?;
        self.compute_scope_dependencies(&mut scope)?;
        self.check_active_jobs(&mut scope)?;
        self.check_active_job_inputs(&mut scope)?;
        self.compute_scope_counts(&mut scope)?;
        Ok(scope)
    }

    fn ordered_ids(&self, table: &str) -> Result<Vec<String>, LabError> {
        let mut statement = self
            .connection
            .prepare(&format!("SELECT id FROM {table} ORDER BY id"))
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        Ok(rows)
    }

    fn scalar(&self, sql: &str) -> Result<u64, LabError> {
        let value: i64 = self
            .connection
            .query_row(sql, [], |row| row.get(0))
            .map_err(sql_error)?;
        u64::try_from(value).map_err(|_| LabError::DataCorrupt("negative scope count".into()))
    }

    /// Derive collections, exclusive observations and exclusive raw objects.
    #[expect(
        clippy::too_many_lines,
        reason = "one deterministic exclusivity pass over datasets, observations and raw objects"
    )]
    fn compute_scope_dependencies(&self, scope: &mut DeleteScope) -> Result<(), LabError> {
        let connection = &self.connection;
        connection
            .execute(
                "INSERT OR IGNORE INTO del_requests SELECT request_id FROM datasets WHERE id IN (SELECT id FROM del_datasets)",
                [],
            )
            .map_err(sql_error)?;
        // Candidate observations: dataset members, request page rows, and deleted paper session bars.
        connection
            .execute(
                "INSERT OR IGNORE INTO del_obs SELECT observation_id FROM dataset_members WHERE dataset_id IN (SELECT id FROM del_datasets)",
                [],
            )
            .map_err(sql_error)?;
        connection
            .execute(
                "INSERT OR IGNORE INTO del_obs SELECT pm.observation_id FROM collection_page_members pm WHERE pm.request_id IN (SELECT id FROM del_requests)",
                [],
            )
            .map_err(sql_error)?;
        if !scope.paper_sessions.is_empty() {
            connection
                .execute_batch(
                    "INSERT OR IGNORE INTO del_obs
                     SELECT id FROM candle_observations WHERE id IN (
                         SELECT json_extract(event_json, '$.candle.observation_id')
                         FROM paper_session_events
                         WHERE session_id IN (SELECT id FROM del_paper_sessions)
                           AND kind = 'CANDLE_PROCESSED'
                           AND json_extract(event_json, '$.candle.observation_id') IS NOT NULL
                         UNION
                         SELECT j.value
                         FROM paper_session_events e,
                              json_each(e.event_json, '$.signals') s,
                              json_each(s.value, '$.source_bar_ids') j
                         WHERE e.session_id IN (SELECT id FROM del_paper_sessions)
                           AND e.kind = 'CANDLE_PROCESSED'
                           AND j.value IS NOT NULL
                         UNION
                         SELECT json_extract(f.value, '$.source_bar_id')
                         FROM paper_session_events e,
                              json_each(e.event_json, '$.fills') f
                         WHERE e.session_id IN (SELECT id FROM del_paper_sessions)
                           AND e.kind = 'CANDLE_PROCESSED'
                           AND json_extract(f.value, '$.source_bar_id') IS NOT NULL
                         UNION
                         SELECT json_extract(f.value, '$.liquidity_source_bar_id')
                         FROM paper_session_events e,
                              json_each(e.event_json, '$.fills') f
                         WHERE e.session_id IN (SELECT id FROM del_paper_sessions)
                           AND e.kind = 'CANDLE_PROCESSED'
                           AND json_extract(f.value, '$.liquidity_source_bar_id') IS NOT NULL
                         UNION
                         SELECT json_extract(m.value, '$.source_bar_id')
                         FROM paper_session_events e,
                              json_each(e.event_json, '$.account_marks') m
                         WHERE e.session_id IN (SELECT id FROM del_paper_sessions)
                           AND json_extract(m.value, '$.source_bar_id') IS NOT NULL
                         UNION
                         SELECT json_extract(checkpoint_json, '$.initial_mark.source_bar_id')
                         FROM paper_market_checkpoints
                         WHERE session_id IN (SELECT id FROM del_paper_sessions)
                           AND json_extract(checkpoint_json, '$.initial_mark.source_bar_id') IS NOT NULL
                         UNION
                         SELECT json_extract(checkpoint_json, '$.latest_mark.source_bar_id')
                         FROM paper_market_checkpoints
                         WHERE session_id IN (SELECT id FROM del_paper_sessions)
                           AND json_extract(checkpoint_json, '$.latest_mark.source_bar_id') IS NOT NULL
                         UNION
                         SELECT json_extract(checkpoint_json, '$.prior_execution_bar.id')
                         FROM paper_market_checkpoints
                         WHERE session_id IN (SELECT id FROM del_paper_sessions)
                           AND json_extract(checkpoint_json, '$.prior_execution_bar.id') IS NOT NULL
                         UNION
                         SELECT json_extract(checkpoint_json, '$.prior_passive_liquidity_bar.id')
                         FROM paper_market_checkpoints
                         WHERE session_id IN (SELECT id FROM del_paper_sessions)
                           AND json_extract(checkpoint_json, '$.prior_passive_liquidity_bar.id') IS NOT NULL
                     );",
                )
                .map_err(sql_error)?;
        }
        let candidate_observations = connection
            .query_row("SELECT COUNT(*) FROM del_obs", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(sql_error)?;
        // Observations still referenced by survivors are retained, never deleted.
        if candidate_observations > 0 {
            connection
                .execute_batch(PRUNE_SHARED_OBSERVATIONS_SQL)
                .map_err(sql_error)?;
            let check_paper_sessions: i64 = connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM del_obs) AND EXISTS(SELECT 1 FROM paper_sessions WHERE session_id NOT IN (SELECT id FROM del_paper_sessions))",
                    [],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            if check_paper_sessions != 0 {
                connection
                    .execute_batch(
                        "DELETE FROM del_obs WHERE id IN (
                             SELECT json_extract(event_json, '$.candle.observation_id')
                             FROM paper_session_events
                             WHERE session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND kind = 'CANDLE_PROCESSED'
                               AND json_extract(event_json, '$.candle.observation_id') IS NOT NULL
                             UNION
                             SELECT j.value
                             FROM paper_session_events e,
                                  json_each(e.event_json, '$.signals') s,
                                  json_each(s.value, '$.source_bar_ids') j
                             WHERE e.session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND e.kind = 'CANDLE_PROCESSED'
                               AND j.value IS NOT NULL
                             UNION
                             SELECT json_extract(f.value, '$.source_bar_id')
                             FROM paper_session_events e,
                                  json_each(e.event_json, '$.fills') f
                             WHERE e.session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND e.kind = 'CANDLE_PROCESSED'
                               AND json_extract(f.value, '$.source_bar_id') IS NOT NULL
                             UNION
                             SELECT json_extract(f.value, '$.liquidity_source_bar_id')
                             FROM paper_session_events e,
                                  json_each(e.event_json, '$.fills') f
                             WHERE e.session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND e.kind = 'CANDLE_PROCESSED'
                               AND json_extract(f.value, '$.liquidity_source_bar_id') IS NOT NULL
                             UNION
                             SELECT json_extract(m.value, '$.source_bar_id')
                             FROM paper_session_events e,
                                  json_each(e.event_json, '$.account_marks') m
                             WHERE e.session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND json_extract(m.value, '$.source_bar_id') IS NOT NULL
                             UNION
                             SELECT json_extract(checkpoint_json, '$.initial_mark.source_bar_id')
                             FROM paper_market_checkpoints
                             WHERE session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND json_extract(checkpoint_json, '$.initial_mark.source_bar_id') IS NOT NULL
                             UNION
                             SELECT json_extract(checkpoint_json, '$.latest_mark.source_bar_id')
                             FROM paper_market_checkpoints
                             WHERE session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND json_extract(checkpoint_json, '$.latest_mark.source_bar_id') IS NOT NULL
                             UNION
                             SELECT json_extract(checkpoint_json, '$.prior_execution_bar.id')
                             FROM paper_market_checkpoints
                             WHERE session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND json_extract(checkpoint_json, '$.prior_execution_bar.id') IS NOT NULL
                             UNION
                             SELECT json_extract(checkpoint_json, '$.prior_passive_liquidity_bar.id')
                             FROM paper_market_checkpoints
                             WHERE session_id NOT IN (SELECT id FROM del_paper_sessions)
                               AND json_extract(checkpoint_json, '$.prior_passive_liquidity_bar.id') IS NOT NULL
                         );",
                    )
                    .map_err(sql_error)?;
            }
        }
        scope.observations = self.scalar("SELECT COUNT(*) FROM del_obs")?;
        // Candidate raw objects linked by the scope.
        connection
            .execute(
                "INSERT OR IGNORE INTO del_raws SELECT raw_object_id FROM observation_raw_objects WHERE observation_id IN (SELECT id FROM del_obs)",
                [],
            )
            .map_err(sql_error)?;
        connection
            .execute(
                "INSERT OR IGNORE INTO del_raws SELECT raw_object_id FROM dataset_raw_objects WHERE dataset_id IN (SELECT id FROM del_datasets)",
                [],
            )
            .map_err(sql_error)?;
        connection
            .execute(
                "INSERT OR IGNORE INTO del_raws SELECT raw_object_id FROM quality_issue_raw_objects WHERE dataset_id IN (SELECT id FROM del_datasets)",
                [],
            )
            .map_err(sql_error)?;
        connection
            .execute(
                "INSERT OR IGNORE INTO del_raws SELECT raw_object_id FROM collection_raw_objects WHERE request_id IN (SELECT id FROM del_requests)",
                [],
            )
            .map_err(sql_error)?;
        connection
            .execute(
                "INSERT OR IGNORE INTO del_raws SELECT raw_object_id FROM collection_pages WHERE request_id IN (SELECT id FROM del_requests)",
                [],
            )
            .map_err(sql_error)?;
        let candidate_raws = connection
            .query_row("SELECT COUNT(*) FROM del_raws", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(sql_error)?;
        if candidate_raws > 0 {
            connection
                .execute_batch(PRUNE_SHARED_RAWS_SQL)
                .map_err(sql_error)?;
        }
        let retained_raws = self.scalar("SELECT COUNT(*) FROM del_raws")?;
        let retained_raw_count = u64::try_from(candidate_raws)
            .map_err(|_| LabError::DataCorrupt("negative raw candidate count".into()))?
            .saturating_sub(retained_raws);
        if retained_raw_count > 0 {
            scope.retained_shared.push(DeleteRetainedGroup {
                kind: DeleteEntryKind::RawObject,
                count: retained_raw_count,
            });
        }
        let retained_observations = u64::try_from(candidate_observations)
            .map_err(|_| LabError::DataCorrupt("negative observation candidate count".into()))?
            .saturating_sub(scope.observations);
        if retained_observations > 0 {
            scope.retained_shared.push(DeleteRetainedGroup {
                kind: DeleteEntryKind::Observation,
                count: retained_observations,
            });
        }
        // Exclusive files removed by execution.
        scope.artifact_files = scope_files(
            connection,
            "SELECT id,relative_path,bytes FROM run_artifacts WHERE id IN (SELECT id FROM del_artifacts) ORDER BY id",
        )?;
        scope.raw_files = scope_files(
            connection,
            "SELECT id,relative_path,compressed_bytes FROM raw_objects WHERE id IN (SELECT id FROM del_raws) ORDER BY id",
        )?;
        scope.ledger_files = scope_files(
            connection,
            "SELECT sha256,relative_path,compressed_bytes FROM run_ledger_chunks WHERE run_id IN (SELECT id FROM del_runs) ORDER BY run_id,chunk_index",
        )?;
        scope.backup_files = scope_files(
            connection,
            "SELECT id,relative_path,bytes FROM managed_backups WHERE id IN (SELECT id FROM del_backups) ORDER BY id",
        )?;
        // Preview measures the real on-disk size of each exclusive raw directory.
        for file in &mut scope.raw_files {
            file.bytes = directory_size(&self.raw.root.join(&file.relative_path))?;
        }
        let backup_root = super::maintenance_store::managed_backup_root(&self.raw.root)?;
        for file in &mut scope.backup_files {
            backcraft_contracts::BackupId::new(file.relative_path.clone())?;
            if file.relative_path != file.id {
                return Err(LabError::DataCorrupt(
                    "managed backup path does not match its opaque backup ID".into(),
                ));
            }
            let path = backup_root.join(&file.relative_path);
            // A backup directory that is already gone frees nothing but its stale record.
            file.bytes = if path
                .try_exists()
                .map_err(super::super::io_error("inspect managed backup"))?
            {
                directory_size(&path)?
            } else {
                0
            };
        }
        scope.file_bytes = scope
            .artifact_files
            .iter()
            .chain(scope.raw_files.iter())
            .chain(scope.ledger_files.iter())
            .chain(scope.backup_files.iter())
            .map(|file| file.bytes)
            .fold(0_u64, u64::saturating_add);
        Ok(())
    }

    fn compute_scope_counts(&self, scope: &mut DeleteScope) -> Result<(), LabError> {
        let combined_sql = format!(
            "SELECT {}",
            SCOPE_COUNTS
                .iter()
                .map(|sql| format!("({sql})"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let counts = self
            .connection
            .query_row(&combined_sql, [], |row| {
                let mut values = Vec::with_capacity(SCOPE_COUNTS.len());
                for index in 0..SCOPE_COUNTS.len() {
                    values.push(row.get::<_, i64>(index)?.max(0).cast_unsigned());
                }
                Ok(values)
            })
            .map_err(sql_error)?;
        for count in counts {
            scope.counts.push((DeleteEntryKind::Run, count));
        }
        // Retained frozen plans and policy revisions referenced only by scope runs.
        let retained_plans = self.scalar(
            "SELECT COUNT(DISTINCT plan_id) FROM (
                SELECT plan_id FROM runs WHERE id IN (SELECT id FROM del_runs)
                UNION ALL SELECT plan_id FROM portfolio_runs WHERE id IN (SELECT id FROM del_runs)
            ) WHERE plan_id NOT IN (SELECT id FROM del_plans)",
        )?;
        if retained_plans > 0 {
            scope.retained_shared.push(DeleteRetainedGroup {
                kind: DeleteEntryKind::Plan,
                count: retained_plans,
            });
        }
        let retained_policies = self.scalar(
            "SELECT COUNT(DISTINCT policy_id) FROM run_models WHERE run_id IN (SELECT id FROM del_runs) AND policy_id IS NOT NULL AND policy_id NOT IN (SELECT id FROM del_policies)",
        )?;
        if retained_policies > 0 {
            scope.retained_shared.push(DeleteRetainedGroup {
                kind: DeleteEntryKind::Policy,
                count: retained_policies,
            });
        }
        Ok(())
    }

    fn delete_scope_rows(
        &mut self,
        scope: &DeleteScope,
        digest: &ContentHash,
        resource: &DeleteResource,
        now: UtcTimestamp,
    ) -> Result<u64, LabError> {
        let mut journal_files = Vec::new();
        for file in &scope.raw_files {
            journal_files.push(JournalFile {
                kind: JournalFileKind::RawDir,
                path: file.relative_path.clone(),
                bytes: file.bytes,
            });
        }
        for file in &scope.artifact_files {
            journal_files.push(JournalFile {
                kind: JournalFileKind::ExportFile,
                path: file.relative_path.clone(),
                bytes: file.bytes,
            });
        }
        for file in &scope.ledger_files {
            journal_files.push(JournalFile {
                kind: JournalFileKind::LedgerFile,
                path: file.relative_path.clone(),
                bytes: file.bytes,
            });
        }
        for file in &scope.backup_files {
            journal_files.push(JournalFile {
                kind: JournalFileKind::ManagedBackup,
                path: file.relative_path.clone(),
                bytes: file.bytes,
            });
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let mut deleted = 0_u64;
        for sql in SCOPE_DELETES {
            deleted +=
                u64::try_from(transaction.execute(sql, []).map_err(sql_error)?).unwrap_or(u64::MAX);
        }
        if !journal_files.is_empty() {
            transaction
                .execute(
                    "INSERT INTO deletion_journal(resource_kind,resource_id,scope_digest,pending_files_json,created_at_ms) VALUES (?1,?2,?3,?4,?5)",
                    params![
                        resource.label(),
                        resource.label(),
                        digest.as_str(),
                        serde_json::to_string(&journal_files).map_err(json_error)?,
                        timestamp_ms(now)
                    ],
                )
                .map_err(sql_error)?;
        }
        transaction.commit().map_err(sql_error)?;
        Ok(deleted)
    }
}

fn scope_files(connection: &Connection, sql: &str) -> Result<Vec<ScopeFile>, LabError> {
    let mut statement = connection.prepare(sql).map_err(sql_error)?;
    statement
        .query_map([], |row| {
            Ok(ScopeFile {
                id: row.get(0)?,
                relative_path: row.get(1)?,
                bytes: row.get::<_, i64>(2)?.max(0).cast_unsigned(),
            })
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)
}

fn scope_digest(scope: &DeleteScope) -> Result<ContentHash, LabError> {
    ContentHash::of_value(&serde_json::json!({
        "v": 1,
        "policies": sorted(scope.policies.iter()),
        "policy_revisions": sorted(scope.policy_revisions.iter()),
        "plans": sorted(scope.plans.iter()),
        "jobs": sorted(scope.jobs.iter()),
        "attempts": sorted(scope.attempts.iter()),
        "runs": sorted(scope.runs.iter()),
        "datasets": sorted(scope.datasets.iter()),
        "artifacts": sorted(scope.artifacts.iter()),
        "suites": sorted(scope.suites.iter()),
        "suite_cases": sorted(scope.suite_cases.iter()),
        "schedules": sorted(scope.schedules.iter()),
        "schedule_fires": sorted(scope.schedule_fires.iter()),
        "backups": sorted(scope.backups.iter()),
        "paper_sessions": sorted(scope.paper_sessions.iter()),
        "artifact_files": scope.artifact_files.iter().map(|f| (&f.id, &f.relative_path, f.bytes)).collect::<Vec<_>>(),
        "ledger_files": scope.ledger_files.iter().map(|f| (&f.id, &f.relative_path, f.bytes)).collect::<Vec<_>>(),
        "raw_files": scope.raw_files.iter().map(|f| (&f.id, &f.relative_path, f.bytes)).collect::<Vec<_>>(),
        "backup_files": scope.backup_files.iter().map(|f| (&f.id, &f.relative_path, f.bytes)).collect::<Vec<_>>(),
        "observations": scope.observations,
        "counts": scope.counts,
        "retained_shared": scope.retained_shared,
    }))
}

fn sorted<'a, I: Iterator<Item = &'a String>>(values: I) -> Vec<&'a String> {
    let mut values: Vec<_> = values.collect();
    values.sort_unstable();
    values
}

fn cascade_groups(scope: &DeleteScope) -> Vec<DeleteCascadeGroup> {
    let group = |kind, count: usize, examples: &[String]| {
        (count > 0).then(|| DeleteCascadeGroup {
            kind,
            count: u64::try_from(count).unwrap_or(u64::MAX),
            examples: examples
                .iter()
                .take(DELETE_PREVIEW_EXAMPLES)
                .cloned()
                .collect(),
        })
    };
    [
        group(
            DeleteEntryKind::Policy,
            scope.policies.len(),
            &scope.policies,
        ),
        group(
            DeleteEntryKind::PolicyRevision,
            scope.policy_revisions.len(),
            &scope.policy_revisions,
        ),
        group(DeleteEntryKind::Plan, scope.plans.len(), &scope.plans),
        group(DeleteEntryKind::Job, scope.jobs.len(), &scope.jobs),
        group(
            DeleteEntryKind::Attempt,
            scope.attempts.len(),
            &scope.attempts,
        ),
        group(DeleteEntryKind::Run, scope.runs.len(), &scope.runs),
        group(
            DeleteEntryKind::Dataset,
            scope.datasets.len(),
            &scope.datasets,
        ),
        group(
            DeleteEntryKind::Artifact,
            scope.artifacts.len(),
            &scope.artifacts,
        ),
        group(
            DeleteEntryKind::RawObject,
            scope.raw_files.len(),
            &scope
                .raw_files
                .iter()
                .map(|f| f.id.clone())
                .collect::<Vec<_>>(),
        ),
        group(DeleteEntryKind::Suite, scope.suites.len(), &scope.suites),
        group(
            DeleteEntryKind::Schedule,
            scope.schedules.len(),
            &scope.schedules,
        ),
        group(DeleteEntryKind::Backup, scope.backups.len(), &scope.backups),
        group(
            DeleteEntryKind::PaperSession,
            scope.paper_sessions.len(),
            &scope.paper_sessions,
        ),
        group(
            DeleteEntryKind::Artifact,
            scope.ledger_files.len(),
            &scope
                .ledger_files
                .iter()
                .map(|f| f.id.clone())
                .collect::<Vec<_>>(),
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn next_direct_delete_request_id(prefix: &str, now: UtcTimestamp) -> Result<RequestId, LabError> {
    let seq = DIRECT_DELETE_REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = now
        .0
        .timestamp_nanos_opt()
        .unwrap_or_else(|| timestamp_ms(now));
    RequestId::new(format!("{prefix}-{nanos}-{seq}"))
}

fn format_delete_blockers(blockers: &[DeleteBlocker]) -> String {
    blockers
        .iter()
        .map(|blocker| format!("{} ({})", blocker.reference, blocker.reason))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod automation_tests;
#[cfg(test)]
mod input_lifetime_tests;
#[cfg(test)]
mod policy_tests;

mod blockers;
mod journal;
mod policy;
mod scope_sql;

pub(in crate::storage) use journal::recover_pending_file_removals;
use journal::{pending_journal_rows, remove_journal_files, remove_scope_files};
pub use policy::PolicyDeleteAdmission;
pub(in crate::storage) use policy::recover_interrupted_policy_deletes;
use scope_sql::{
    PRUNE_SHARED_OBSERVATIONS_SQL, PRUNE_SHARED_RAWS_SQL, SCOPE_COUNTS, SCOPE_DELETES, SCOPE_EDGES,
    SCOPE_TABLE_SQL,
};
