use super::{
    DATABASE_FILE, MAX_DATABASE_BYTES, Store, directory_size, file_size, io_error, json_error,
    reject_symlink, reject_symlink_chain, sql_error, timestamp_from_ms, timestamp_ms,
    validate_relative_path,
};
use backcraft_contracts::{
    BackupId, ContentHash, DatabaseHealthDiagnostics, DeleteResource, IndexStorageStats, LabError,
    MAX_MANAGED_BACKUP_BYTES, MAX_MANAGED_BACKUP_SOURCE_BYTES, MAX_MANAGED_BACKUPS,
    MAX_RETENTION_PAGE, ManagedBackupReceipt, ManagedBackupUnverifiableReason, MetricValue,
    NullReason, RequestId, ResearchPage, RetentionCandidate, SealedLedgerHealthStats,
    SqliteStorageUsage, StorageGrowthComparison, StorageGrowthMetric, StorageGrowthObservation,
    StorageGrowthSample, StorageGrowthUsage, StorageUsage, TableStorageStats, UtcTimestamp,
    WalHealthStats,
};
use rusqlite::{OptionalExtension, params};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug)]
struct VerifiedBackup {
    bytes: u64,
    manifest_digest: ContentHash,
    source_identity_digest: ContentHash,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetCatalogEntry {
    pub dataset_id: String,
    pub markets: Vec<String>,
    pub data_resolution: backcraft_contracts::CandleInterval,
    pub row_count: u64,
    pub status: backcraft_contracts::DatasetStatus,
    pub range_start: UtcTimestamp,
    pub range_end: UtcTimestamp,
    pub quality_issue_count: u64,
    pub referenced: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetCatalogPage {
    pub total_count: u64,
    pub unreferenced_count: u64,
    pub items: Vec<DatasetCatalogEntry>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoragePruneOutcome {
    pub target: String,
    pub compacted: bool,
    pub pruned_schedule_fires: u64,
    pub deleted_datasets: u64,
    pub deleted_jobs: u64,
    pub deleted_runs: u64,
    pub deleted_policies: u64,
    pub deleted_paper_sessions: u64,
    pub deleted_schedules: u64,
    pub reclaimed_bytes: u64,
    pub before: SqliteStorageUsage,
    pub after: SqliteStorageUsage,
}

struct CatalogEntry {
    entry_type: String,
    name: String,
    table_name: String,
}

type DbstatStorageLookup = std::collections::HashMap<String, (u64, u64)>;

#[derive(Debug)]
struct CandidateSeed {
    resource: DeleteResource,
    created_at: UtcTimestamp,
}

impl Store {
    /// Typed storage accounting including the separately capped backup namespace.
    ///
    /// # Errors
    /// Returns corrupt-accounting, unsafe-filesystem or SQLite failures.
    pub fn maintenance_usage(&self) -> Result<StorageUsage, LabError> {
        let accounting = self.storage_accounting()?;
        let sqlite = accounting
            .get("sqlite")
            .ok_or_else(|| LabError::DataCorrupt("storage accounting omitted sqlite".into()))?;
        let allocated = json_u64(sqlite, "allocated_bytes")?;
        let live = json_u64(sqlite, "live_bytes")?;
        let reusable = json_u64(sqlite, "reusable_bytes")?;
        let wal = json_u64(sqlite, "wal_bytes")?;
        let limit = json_u64(sqlite, "limit_bytes")?;
        let raw = json_u64(&accounting, "raw_bytes")?;
        let ledgers = json_u64(&accounting, "sealed_ledger_bytes")?;
        let exports = json_u64(&accounting, "exports_bytes")?;
        let total = json_u64(&accounting, "total_managed_bytes")?;
        let (backup_count, backup_bytes) =
            inspect_backup_namespace(&managed_backup_root(&self.raw.root)?, false)?;
        let effective = allocated.saturating_add(wal);
        Ok(StorageUsage {
            sqlite: SqliteStorageUsage {
                allocated_bytes: allocated,
                live_bytes: live,
                reusable_bytes: reusable,
                wal_bytes: wal,
                limit_bytes: limit,
                utilization: ratio(effective, limit),
                main_db_utilization: ratio(allocated, limit),
                effective_db_bytes: effective,
                effective_utilization: ratio(effective, limit),
            },
            raw_bytes: raw,
            sealed_ledger_bytes: ledgers,
            exports_bytes: exports,
            managed_backup_bytes: backup_bytes,
            managed_backup_count: backup_count,
            managed_backup_limit_bytes: MAX_MANAGED_BACKUP_BYTES,
            managed_backup_limit_count: MAX_MANAGED_BACKUPS,
            total_managed_bytes: total.saturating_add(backup_bytes),
            data_root_utilization: ratio(total, MAX_MANAGED_BACKUP_SOURCE_BYTES),
            managed_backup_utilization: ratio(backup_bytes, MAX_MANAGED_BACKUP_BYTES),
        })
    }

    /// Read one exact-byte storage sample and optionally compare an earlier
    /// sample from the same database and managed-backup scope.
    ///
    /// The earlier sample is caller-held; this method does not persist a
    /// sampler or change SQLite/WAL state.
    ///
    /// # Errors
    /// Returns storage errors, a different-scope conflict, or an invalid
    /// timestamp order when the earlier sample cannot be compared.
    pub fn storage_growth(
        &self,
        earlier: Option<&StorageGrowthSample>,
        observed_at_utc: UtcTimestamp,
    ) -> Result<StorageGrowthObservation, LabError> {
        let usage = self.maintenance_usage()?;
        let sample = StorageGrowthSample {
            observed_at_utc,
            database_scope_digest: storage_scope_digest(&self.raw.root)?,
            usage: StorageGrowthUsage {
                sqlite_allocated_bytes: usage.sqlite.allocated_bytes,
                sqlite_live_bytes: usage.sqlite.live_bytes,
                sqlite_reusable_bytes: usage.sqlite.reusable_bytes,
                sqlite_wal_bytes: usage.sqlite.wal_bytes,
                sqlite_effective_bytes: usage.sqlite.effective_db_bytes,
                raw_bytes: usage.raw_bytes,
                sealed_ledger_bytes: usage.sealed_ledger_bytes,
                exports_bytes: usage.exports_bytes,
                managed_backup_bytes: usage.managed_backup_bytes,
                total_managed_bytes: usage.total_managed_bytes,
            },
        };
        let comparison = earlier
            .map(|earlier| storage_growth_comparison(earlier, &sample))
            .transpose()?;
        Ok(StorageGrowthObservation { sample, comparison })
    }

    fn sqlite_storage_usage(&self) -> Result<SqliteStorageUsage, LabError> {
        let page_size: i64 = self
            .connection
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .map_err(sql_error)?;
        let page_count: i64 = self
            .connection
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .map_err(sql_error)?;
        let freelist: i64 = self
            .connection
            .pragma_query_value(None, "freelist_count", |row| row.get(0))
            .map_err(sql_error)?;
        let allocated =
            u64::try_from(page_count.saturating_mul(page_size).max(0)).unwrap_or(u64::MAX);
        let reusable = u64::try_from(freelist.saturating_mul(page_size).max(0)).unwrap_or(u64::MAX);
        let live = allocated.saturating_sub(reusable);
        let wal_path = self.raw.root.join(format!("{DATABASE_FILE}-wal"));
        let wal = if wal_path
            .try_exists()
            .map_err(io_error("inspect SQLite WAL"))?
        {
            file_size(&wal_path)?
        } else {
            0
        };
        let limit = MAX_DATABASE_BYTES;
        let effective = allocated.saturating_add(wal);
        Ok(SqliteStorageUsage {
            allocated_bytes: allocated,
            live_bytes: live,
            reusable_bytes: reusable,
            wal_bytes: wal,
            limit_bytes: limit,
            utilization: ratio(effective, limit),
            main_db_utilization: ratio(allocated, limit),
            effective_db_bytes: effective,
            effective_utilization: ratio(effective, limit),
        })
    }

    /// Non-destructive database physical health diagnostics.
    ///
    /// Never executes VACUUM, DELETE, TRUNCATE, or schema mutations.
    /// Safely introspects table/index page counts, WAL lag, and sealed ledger headroom.
    ///
    /// # Errors
    ///
    /// Returns [`LabError`] if internal SQLite pragma queries fail.
    pub fn database_health_diagnostics(&self) -> Result<DatabaseHealthDiagnostics, LabError> {
        let page_size: i64 = self
            .connection
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .map_err(sql_error)?;
        let page_count: i64 = self
            .connection
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .map_err(sql_error)?;
        let freelist_count: i64 = self
            .connection
            .pragma_query_value(None, "freelist_count", |row| row.get(0))
            .map_err(sql_error)?;

        let page_size_u64 = storage_count(page_size, "SQLite page size")?;
        let total_pages_u64 = storage_count(page_count, "SQLite page count")?;
        let freelist_pages_u64 = storage_count(freelist_count, "SQLite freelist page count")?;

        let tables = self.collect_table_storage_stats(page_size_u64)?;
        let wal_health = self.collect_wal_health_stats(page_size_u64)?;
        let ledger_health = self.collect_sealed_ledger_health_stats(page_size_u64)?;

        Ok(DatabaseHealthDiagnostics {
            page_size: page_size_u64,
            total_pages: total_pages_u64,
            freelist_pages: freelist_pages_u64,
            tables,
            wal_health,
            ledger_health,
            observed_at_utc: UtcTimestamp::now(),
        })
    }

    fn collect_table_storage_stats(
        &self,
        page_size: u64,
    ) -> Result<Vec<TableStorageStats>, LabError> {
        let dbstat_lookup = self.collect_dbstat_storage_stats()?;

        let mut stmt = self
            .connection
            .prepare(
                "SELECT type, name, tbl_name FROM sqlite_schema \
                 WHERE type IN ('table', 'index') AND name NOT LIKE 'sqlite_%' \
                 ORDER BY tbl_name, type DESC, name",
            )
            .map_err(sql_error)?;

        let entries = stmt
            .query_map([], |row| {
                Ok(CatalogEntry {
                    entry_type: row.get(0)?,
                    name: row.get(1)?,
                    table_name: row.get(2)?,
                })
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;

        let mut table_map: std::collections::BTreeMap<String, TableStorageStats> =
            std::collections::BTreeMap::new();
        let mut index_entries: Vec<CatalogEntry> = Vec::new();

        for entry in entries {
            if entry.entry_type == "table" {
                let escaped_table = entry.name.replace('"', "\"\"");
                let row_count: i64 = self
                    .connection
                    .query_row(
                        &format!("SELECT count(*) FROM \"{escaped_table}\""),
                        [],
                        |row| row.get(0),
                    )
                    .map_err(sql_error)?;
                let row_count_u64 = storage_count(row_count, "table row count")?;

                let (page_count, estimated_bytes) = if let Some(ref dbstat) = dbstat_lookup {
                    dbstat.get(&entry.name).copied().unwrap_or((0, 0))
                } else {
                    let payload = row_count_u64.saturating_mul(128);
                    let pages =
                        (payload.saturating_add(page_size.saturating_sub(1))) / page_size.max(1);
                    (pages, payload)
                };

                table_map.insert(
                    entry.name.clone(),
                    TableStorageStats {
                        name: entry.name,
                        row_count: row_count_u64,
                        page_count,
                        estimated_bytes,
                        indexes: Vec::new(),
                    },
                );
            } else if entry.entry_type == "index" {
                index_entries.push(entry);
            }
        }

        for idx in index_entries {
            let (page_count, estimated_bytes) = if let Some(ref dbstat) = dbstat_lookup {
                dbstat.get(&idx.name).copied().unwrap_or((0, 0))
            } else {
                (0, 0)
            };
            if let Some(tbl) = table_map.get_mut(&idx.table_name) {
                tbl.indexes.push(IndexStorageStats {
                    name: idx.name,
                    page_count,
                    estimated_bytes,
                });
            }
        }

        Ok(table_map.into_values().collect())
    }

    fn collect_dbstat_storage_stats(&self) -> Result<Option<DbstatStorageLookup>, LabError> {
        let dbstat_statement = self.connection.prepare(
            "SELECT name, count(*) AS pages, coalesce(sum(payload), 0) AS bytes FROM dbstat GROUP BY name",
        );
        let mut statement = match dbstat_statement {
            Ok(statement) => statement,
            Err(error)
                if error.to_string().contains("no such table: dbstat")
                    || error.to_string().contains("no such module: dbstat") =>
            {
                return Ok(None);
            }
            Err(error) => return Err(sql_error(error)),
        };
        let rows = statement
            .query_map([], |row| {
                let name: String = row.get(0)?;
                let pages: i64 = row.get(1)?;
                let bytes: i64 = row.get(2)?;
                Ok((name, pages, bytes))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let values = rows
            .into_iter()
            .map(|(name, pages, bytes)| {
                Ok((
                    name,
                    (
                        storage_count(pages, "dbstat page count")?,
                        storage_count(bytes, "dbstat payload bytes")?,
                    ),
                ))
            })
            .collect::<Result<DbstatStorageLookup, LabError>>()?;
        Ok(Some(values))
    }

    fn collect_wal_health_stats(&self, page_size: u64) -> Result<WalHealthStats, LabError> {
        let wal_path = self.raw.root.join(format!("{DATABASE_FILE}-wal"));
        if !wal_path
            .try_exists()
            .map_err(io_error("inspect SQLite WAL"))?
        {
            return Ok(WalHealthStats {
                wal_bytes: 0,
                page_size,
                total_frames: 0,
                checkpointed_frames: 0,
                uncheckpointed_frame_lag: 0,
                busy: false,
            });
        }

        let bytes = file_size(&wal_path)?;
        let (busy, log, checkpointed): (i64, i64, i64) = self
            .connection
            .query_row("PRAGMA wal_checkpoint(NOOP);", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .map_err(sql_error)?;

        if busy != 0 {
            return Err(LabError::Conflict(
                "WAL health snapshot unavailable because the read-only NOOP probe is busy".into(),
            ));
        }
        if log < 0 || checkpointed < 0 {
            return Err(LabError::DataCorrupt(
                "WAL health snapshot returned unavailable frame counts".into(),
            ));
        }

        let total_frames = u64::try_from(log)
            .map_err(|_| LabError::DataCorrupt("negative WAL frame count".into()))?;
        let checkpointed_frames = u64::try_from(checkpointed)
            .map_err(|_| LabError::DataCorrupt("negative checkpointed frame count".into()))?;
        let lag = total_frames.saturating_sub(checkpointed_frames);

        Ok(WalHealthStats {
            wal_bytes: bytes,
            page_size,
            total_frames,
            checkpointed_frames,
            uncheckpointed_frame_lag: lag,
            busy: busy != 0,
        })
    }

    fn collect_sealed_ledger_health_stats(
        &self,
        _page_size: u64,
    ) -> Result<SealedLedgerHealthStats, LabError> {
        let mut stmt = self
            .connection
            .prepare("SELECT ledger_state, count(*) FROM runs GROUP BY ledger_state")
            .map_err(sql_error)?;

        let mut detail_count: u64 = 0;
        let mut sealed_count: u64 = 0;
        let mut compacted_count: u64 = 0;

        let rows = stmt
            .query_map([], |row| {
                let state: String = row.get(0)?;
                let count: i64 = row.get(1)?;
                Ok((state, count))
            })
            .map_err(sql_error)?;

        for row in rows {
            let (state, raw_count) = row.map_err(sql_error)?;
            let count = storage_count(raw_count, "ledger run count")?;
            match state.as_str() {
                "DETAIL" => detail_count = count,
                "SEALED" => sealed_count = count,
                "COMPACTED" => compacted_count = count,
                _ => {}
            }
        }

        let (chunk_count, total_comp_bytes, total_uncomp_bytes): (i64, i64, i64) = self
            .connection
            .query_row(
                "SELECT count(*), coalesce(sum(compressed_bytes), 0), coalesce(sum(uncompressed_bytes), 0) FROM run_ledger_chunks",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(sql_error)?;

        let (reclaimable_rows, reclaimable_uncomp_bytes): (i64, i64) = self
            .connection
            .query_row(
                "SELECT coalesce(sum(event_count), 0), coalesce(sum(uncompressed_bytes), 0) \
                 FROM run_ledger_chunks \
                 WHERE run_id IN (SELECT id FROM runs WHERE ledger_state = 'SEALED')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;

        Ok(SealedLedgerHealthStats {
            runs_detail_count: detail_count,
            runs_sealed_count: sealed_count,
            runs_compacted_count: compacted_count,
            sealed_chunk_files_count: storage_count(chunk_count, "sealed chunk count")?,
            sealed_chunk_total_bytes: storage_count(total_comp_bytes, "sealed chunk bytes")?,
            sealed_chunk_uncompressed_bytes: storage_count(
                total_uncomp_bytes,
                "uncompressed sealed chunk bytes",
            )?,
            uncompacted_sealed_runs: sealed_count,
            reclaimable_detail_rows: storage_count(reclaimable_rows, "reclaimable detail rows")?,
            reclaimable_estimated_bytes: storage_count(
                reclaimable_uncomp_bytes,
                "reclaimable uncompressed bytes",
            )?,
            runs_awaiting_seal_count: self.count_runs_awaiting_ledger_seal()?,
        })
    }

    /// Fold the WAL into the main database with one explicit checkpoint.
    ///
    /// Rows are never deleted and the database file is never rewritten; busy
    /// readers only leave frames unconvered and are reported, not forced.
    /// # Errors
    /// Returns corrupt-accounting or SQLite failures.
    pub fn checkpoint_wal(
        &self,
        mode: backcraft_contracts::CheckpointMode,
    ) -> Result<backcraft_contracts::WalCheckpointOutcome, LabError> {
        let before = self.sqlite_storage_usage()?;
        let (busy, log, checkpointed): (i64, i64, i64) = self
            .connection
            .query_row(
                &format!("PRAGMA wal_checkpoint({});", mode.as_str()),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(sql_error)?;
        let after = self.sqlite_storage_usage()?;
        let to_u64 = |value: i64| u64::try_from(value.max(0)).unwrap_or(u64::MAX);
        Ok(backcraft_contracts::WalCheckpointOutcome {
            mode,
            busy: busy != 0,
            busy_reason: (busy != 0)
                .then_some(backcraft_contracts::CheckpointBusyReason::SqliteBusy),
            log_frames: to_u64(log),
            checkpointed_frames: to_u64(checkpointed),
            before,
            after,
        })
    }

    /// Explicit physical compaction: checkpoint, `VACUUM`, final checkpoint
    /// and an integrity check. Deletion stays a separate operation so batch
    /// cleanups never amplify WAL and I/O per deleted resource.
    /// # Errors
    /// Returns corrupt-accounting, integrity or SQLite failures.
    pub fn compact_database(&mut self) -> Result<backcraft_contracts::CompactOutcome, LabError> {
        let before = self.sqlite_storage_usage()?;
        self.recover_pending_deletions()?;
        let _ = self.prune_unreferenced_raw_objects()?;
        let _ = self.compact_aged_idle_paper_event_traces()?;
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(sql_error)?;
        self.connection
            .execute_batch("VACUUM;")
            .map_err(sql_error)?;
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(sql_error)?;
        let integrity: String = self
            .connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .map_err(sql_error)?;
        if integrity != "ok" {
            return Err(LabError::DataCorrupt(format!(
                "post-compaction integrity check failed: {integrity}"
            )));
        }
        let after = self.sqlite_storage_usage()?;
        Ok(backcraft_contracts::CompactOutcome {
            reclaimed_bytes: before
                .effective_db_bytes
                .saturating_sub(after.effective_db_bytes),
            before,
            after,
            integrity,
        })
    }

    /// Lightweight dataset catalog projection for the Desktop UI Data Hub.
    ///
    /// # Errors
    /// Rejects invalid limits or malformed stored manifests.
    pub fn list_datasets_catalog(&self, limit: usize) -> Result<DatasetCatalogPage, LabError> {
        let clamped = limit.clamp(1, 500);
        let total_i64: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM datasets", [], |row| row.get(0))
            .map_err(sql_error)?;
        let unreferenced_i64: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM datasets d \
                 WHERE NOT EXISTS (SELECT 1 FROM plan_datasets p WHERE p.dataset_id = d.id) \
                   AND NOT EXISTS (SELECT 1 FROM collection_schedules s WHERE s.last_success_dataset_id = d.id) \
                   AND NOT EXISTS (SELECT 1 FROM dataset_derivations dv WHERE dv.source_dataset_id = d.id)",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let mut stmt = self
            .connection
            .prepare(
                "SELECT d.id, d.manifest_json, \
                        EXISTS(SELECT 1 FROM plan_datasets p WHERE p.dataset_id = d.id) \
                        OR EXISTS(SELECT 1 FROM collection_schedules s WHERE s.last_success_dataset_id = d.id) \
                        OR EXISTS(SELECT 1 FROM dataset_derivations dv WHERE dv.source_dataset_id = d.id) \
                 FROM datasets d ORDER BY d.rowid DESC LIMIT ?1",
            )
            .map_err(sql_error)?;
        let rows = stmt
            .query_map([i64::try_from(clamped).unwrap_or(100)], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            })
            .map_err(sql_error)?;
        let mut items = Vec::with_capacity(clamped);
        for row in rows {
            let (id, raw_manifest, referenced) = row.map_err(sql_error)?;
            let manifest: backcraft_contracts::DatasetManifest =
                serde_json::from_str(&raw_manifest).map_err(json_error)?;
            items.push(DatasetCatalogEntry {
                dataset_id: id,
                markets: manifest
                    .request
                    .markets
                    .iter()
                    .map(|m| m.code().clone())
                    .collect(),
                data_resolution: manifest.request.data_resolution,
                row_count: manifest.row_count,
                status: manifest.status,
                range_start: manifest.coverage.start(),
                range_end: manifest.coverage.end(),
                quality_issue_count: u64::try_from(manifest.quality_issues.len())
                    .unwrap_or(u64::MAX),
                referenced,
            });
        }
        Ok(DatasetCatalogPage {
            total_count: storage_count(total_i64, "datasets total")?,
            unreferenced_count: storage_count(unreferenced_i64, "datasets unreferenced")?,
            items,
        })
    }

    /// Safely prune unreferenced historical schedule fires, datasets, jobs, runs, user policies,
    /// or stopped paper sessions, then optionally compact (`VACUUM`) the database.
    ///
    /// # Errors
    /// Rejects unknown target strings or SQLite / integrity failures.
    #[expect(
        clippy::too_many_lines,
        reason = "single bounded storage prune coordinates FK-safe unreferenced deletes and optional VACUUM"
    )]
    pub fn prune_unreferenced_storage(
        &mut self,
        target: &str,
        keep_recent: u32,
        compact: bool,
    ) -> Result<StoragePruneOutcome, LabError> {
        if !matches!(
            target,
            "all"
                | "datasets"
                | "jobs"
                | "runs"
                | "policies"
                | "strategies_and_runs"
                | "paper_stopped"
                | "schedules_inactive"
        ) {
            return Err(LabError::InvalidConfig(format!(
                "unsupported prune target: {target}"
            )));
        }
        let before = self.sqlite_storage_usage()?;
        let now = UtcTimestamp::now();
        let keep_i64 = i64::from(keep_recent);

        let mut pruned_schedule_fires = 0_u64;
        let mut deleted_datasets = 0_u64;
        let mut deleted_jobs = 0_u64;
        let mut deleted_runs = 0_u64;
        let mut deleted_policies = 0_u64;
        let mut deleted_paper_sessions = 0_u64;
        let mut deleted_schedules = 0_u64;

        if matches!(target, "all" | "datasets" | "jobs") {
            let fires_keep = keep_i64.max(3);
            let removed = self
                .connection
                .execute(
                    "DELETE FROM schedule_fires \
                     WHERE id IN ( \
                         SELECT f.id FROM ( \
                             SELECT id, schedule_id, dataset_id, status, \
                                    ROW_NUMBER() OVER (PARTITION BY schedule_id ORDER BY created_at_ms DESC, id DESC) AS rn \
                             FROM schedule_fires \
                         ) f \
                         WHERE f.rn > ?1 \
                           AND f.status IN ('completed', 'blocked', 'cancelled') \
                           AND NOT EXISTS ( \
                               SELECT 1 FROM collection_schedules s \
                               WHERE s.id = f.schedule_id AND s.last_success_dataset_id = f.dataset_id \
                           ) \
                     )",
                    [fires_keep],
                )
                .map_err(sql_error)?;
            pruned_schedule_fires = u64::try_from(removed).unwrap_or(0);
        }

        if matches!(target, "all" | "datasets") {
            let tx = self.connection.transaction().map_err(sql_error)?;
            tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS tmp_prune_datasets(id TEXT PRIMARY KEY); DELETE FROM tmp_prune_datasets;")
                .map_err(sql_error)?;
            let selected = tx
                .execute(
                    "INSERT INTO tmp_prune_datasets(id) \
                     SELECT id FROM ( \
                         SELECT d.id, ROW_NUMBER() OVER (ORDER BY d.rowid DESC) AS rn \
                         FROM datasets d \
                         WHERE NOT EXISTS (SELECT 1 FROM plan_datasets p WHERE p.dataset_id = d.id) \
                           AND NOT EXISTS (SELECT 1 FROM collection_schedules s WHERE s.last_success_dataset_id = d.id) \
                           AND NOT EXISTS (SELECT 1 FROM schedule_fires f WHERE f.dataset_id = d.id) \
                           AND NOT EXISTS (SELECT 1 FROM dataset_derivations dv WHERE dv.source_dataset_id = d.id) \
                           AND NOT EXISTS ( \
                               SELECT 1 FROM job_attempt_dataset_outputs o \
                               JOIN job_attempts a ON a.id = o.attempt_id \
                               WHERE o.dataset_id = d.id AND a.status IN ('QUEUED', 'RUNNING') \
                           ) \
                     ) WHERE rn > ?1",
                    [keep_i64],
                )
                .map_err(sql_error)?;
            if selected > 0 {
                for stmt in [
                    "DELETE FROM job_attempt_dataset_outputs WHERE dataset_id IN (SELECT id FROM tmp_prune_datasets)",
                    "DELETE FROM quality_issue_raw_objects WHERE dataset_id IN (SELECT id FROM tmp_prune_datasets)",
                    "DELETE FROM quality_issues WHERE dataset_id IN (SELECT id FROM tmp_prune_datasets)",
                    "DELETE FROM dataset_observation_raw_objects WHERE dataset_id IN (SELECT id FROM tmp_prune_datasets)",
                    "DELETE FROM dataset_observation_constituents WHERE dataset_id IN (SELECT id FROM tmp_prune_datasets)",
                    "DELETE FROM dataset_raw_objects WHERE dataset_id IN (SELECT id FROM tmp_prune_datasets)",
                    "DELETE FROM dataset_members WHERE dataset_id IN (SELECT id FROM tmp_prune_datasets)",
                    "DELETE FROM dataset_derivations WHERE derived_dataset_id IN (SELECT id FROM tmp_prune_datasets)",
                    "DELETE FROM datasets WHERE id IN (SELECT id FROM tmp_prune_datasets)",
                ] {
                    tx.execute(stmt, []).map_err(sql_error)?;
                }
            }
            tx.execute_batch("DROP TABLE IF EXISTS tmp_prune_datasets;")
                .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            deleted_datasets = u64::try_from(selected).unwrap_or(0);
        }

        if matches!(target, "all" | "jobs") {
            let tx = self.connection.transaction().map_err(sql_error)?;
            tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS tmp_prune_jobs(id TEXT PRIMARY KEY); DELETE FROM tmp_prune_jobs;")
                .map_err(sql_error)?;
            let selected = tx
                .execute(
                    "INSERT INTO tmp_prune_jobs(id) \
                     SELECT id FROM ( \
                         SELECT j.id, ROW_NUMBER() OVER (ORDER BY j.created_at_ms DESC, j.id DESC) AS rn \
                         FROM jobs j \
                         WHERE j.current_status NOT IN ('QUEUED', 'RUNNING') \
                           AND NOT EXISTS (SELECT 1 FROM research_suite_cases c WHERE c.job_id = j.id) \
                           AND NOT EXISTS (SELECT 1 FROM schedule_fires f WHERE f.job_id = j.id) \
                           AND NOT EXISTS ( \
                               SELECT 1 FROM job_attempt_dataset_outputs o \
                               JOIN job_attempts a ON a.id = o.attempt_id WHERE a.job_id = j.id \
                           ) \
                           AND NOT EXISTS ( \
                               SELECT 1 FROM job_attempt_run_outputs r \
                               JOIN job_attempts a ON a.id = r.attempt_id WHERE a.job_id = j.id \
                           ) \
                           AND NOT EXISTS ( \
                               SELECT 1 FROM job_attempt_artifact_outputs ar \
                               JOIN job_attempts a ON a.id = ar.attempt_id WHERE a.job_id = j.id \
                           ) \
                     ) WHERE rn > ?1",
                    [keep_i64],
                )
                .map_err(sql_error)?;
            if selected > 0 {
                tx.execute(
                    "DELETE FROM job_attempts WHERE job_id IN (SELECT id FROM tmp_prune_jobs)",
                    [],
                )
                .map_err(sql_error)?;
                tx.execute(
                    "DELETE FROM jobs WHERE id IN (SELECT id FROM tmp_prune_jobs)",
                    [],
                )
                .map_err(sql_error)?;
            }
            tx.execute_batch("DROP TABLE IF EXISTS tmp_prune_jobs;")
                .map_err(sql_error)?;
            tx.commit().map_err(sql_error)?;
            deleted_jobs = u64::try_from(selected).unwrap_or(0);
        }

        if matches!(target, "all" | "paper_stopped") {
            let ids: Vec<String> = {
                let mut stmt = self
                    .connection
                    .prepare("SELECT session_id FROM paper_sessions WHERE state = 'STOPPED' ORDER BY rowid ASC")
                    .map_err(sql_error)?;
                stmt.query_map([], |row| row.get(0))
                    .map_err(sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql_error)?
            };
            let skip = usize::try_from(keep_recent).unwrap_or(0);
            let limit_to = ids.len().saturating_sub(skip);
            for raw_id in ids.into_iter().take(limit_to) {
                let res = DeleteResource::PaperSession {
                    session_id: backcraft_contracts::PaperSessionId::new(raw_id)?,
                };
                if let Ok(preview) = self.delete_preview(&res, now)
                    && preview.blockers.is_empty()
                {
                    let req = backcraft_contracts::HardDeleteRequest {
                        preview,
                        cascade: false,
                    };
                    if self.execute_hard_delete(&req, now).is_ok() {
                        deleted_paper_sessions = deleted_paper_sessions.saturating_add(1);
                    }
                }
            }
        }

        if matches!(target, "runs" | "strategies_and_runs") {
            let ids: Vec<String> = {
                let mut stmt = self
                    .connection
                    .prepare("SELECT id FROM runs ORDER BY rowid ASC")
                    .map_err(sql_error)?;
                stmt.query_map([], |row| row.get(0))
                    .map_err(sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql_error)?
            };
            let skip = usize::try_from(keep_recent).unwrap_or(0);
            let limit_to = ids.len().saturating_sub(skip);
            for raw_id in ids.into_iter().take(limit_to) {
                let res = DeleteResource::Run {
                    run_id: backcraft_contracts::RunId::new(raw_id)?,
                };
                if let Ok(preview) = self.delete_preview(&res, now)
                    && preview.blockers.iter().all(|b| {
                        b.class != backcraft_contracts::DeleteBlockerClass::ActiveJob
                            && b.class
                                != backcraft_contracts::DeleteBlockerClass::ProtectedReference
                    })
                {
                    let cascade = preview.cascade_required;
                    let req = backcraft_contracts::HardDeleteRequest { preview, cascade };
                    if self.execute_hard_delete(&req, now).is_ok() {
                        deleted_runs = deleted_runs.saturating_add(1);
                    }
                }
            }
            if target == "strategies_and_runs" {
                let tx = self.connection.transaction().map_err(sql_error)?;
                tx.execute_batch(
                    "CREATE TEMP TABLE IF NOT EXISTS tmp_prune_plans(id TEXT PRIMARY KEY); \
                     DELETE FROM tmp_prune_plans; \
                     INSERT INTO tmp_prune_plans(id) \
                     SELECT p.id FROM plans p \
                     WHERE NOT EXISTS (SELECT 1 FROM runs r WHERE r.plan_id = p.id) \
                       AND NOT EXISTS (SELECT 1 FROM portfolio_runs pr WHERE pr.plan_id = p.id) \
                       AND NOT EXISTS (SELECT 1 FROM research_suite_cases c WHERE c.plan_id = p.id) \
                       AND NOT EXISTS ( \
                           SELECT 1 FROM jobs j \
                           WHERE json_extract(j.payload_json, '$.request.plan_id') = p.id \
                       ); \
                     DELETE FROM plan_policy_revisions WHERE plan_id IN (SELECT id FROM tmp_prune_plans); \
                     DELETE FROM plan_datasets WHERE plan_id IN (SELECT id FROM tmp_prune_plans); \
                     DELETE FROM plans WHERE id IN (SELECT id FROM tmp_prune_plans); \
                     DROP TABLE IF EXISTS tmp_prune_plans;",
                )
                .map_err(sql_error)?;
                tx.commit().map_err(sql_error)?;
            }
        }

        if matches!(target, "policies" | "strategies_and_runs") {
            let ids: Vec<String> = {
                let mut stmt = self
                    .connection
                    .prepare(
                        "SELECT policy_id FROM policies WHERE origin = 'USER' ORDER BY rowid ASC",
                    )
                    .map_err(sql_error)?;
                stmt.query_map([], |row| row.get(0))
                    .map_err(sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql_error)?
            };
            for raw_id in ids {
                let res = DeleteResource::Policy {
                    policy_id: backcraft_contracts::PolicyId::new(raw_id)?,
                };
                if let Ok(preview) = self.delete_preview(&res, now)
                    && preview.blockers.is_empty()
                    && !preview.cascade_required
                {
                    let req = backcraft_contracts::HardDeleteRequest {
                        preview,
                        cascade: false,
                    };
                    if self.execute_hard_delete(&req, now).is_ok() {
                        deleted_policies = deleted_policies.saturating_add(1);
                    }
                }
            }
        }

        if target == "schedules_inactive" {
            let ids: Vec<String> = {
                let mut stmt = self
                    .connection
                    .prepare("SELECT id FROM collection_schedules WHERE status IN ('paused', 'blocked') ORDER BY created_at_ms ASC")
                    .map_err(sql_error)?;
                stmt.query_map([], |row| row.get(0))
                    .map_err(sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql_error)?
            };
            for raw_id in ids {
                let res = DeleteResource::Schedule {
                    schedule_id: backcraft_contracts::ScheduleId::new(raw_id)?,
                };
                if let Ok(preview) = self.delete_preview(&res, now)
                    && preview.blockers.iter().all(|b| {
                        b.class != backcraft_contracts::DeleteBlockerClass::ActiveJob
                            && b.class
                                != backcraft_contracts::DeleteBlockerClass::ProtectedReference
                    })
                {
                    let cascade = preview.cascade_required;
                    let req = backcraft_contracts::HardDeleteRequest { preview, cascade };
                    if self.execute_hard_delete(&req, now).is_ok() {
                        deleted_schedules = deleted_schedules.saturating_add(1);
                    }
                }
            }
        }

        if matches!(target, "all" | "datasets" | "jobs") {
            let tx = self.connection.transaction().map_err(sql_error)?;
            let _ = tx.execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS tmp_prune_cols(request_id TEXT PRIMARY KEY); \
                 DELETE FROM tmp_prune_cols; \
                 INSERT INTO tmp_prune_cols(request_id) \
                 SELECT c.request_id FROM collections c \
                 WHERE NOT EXISTS ( \
                     SELECT 1 FROM datasets d WHERE json_extract(d.manifest_json, '$.request.request_id') = c.request_id \
                 ) AND NOT EXISTS ( \
                     SELECT 1 FROM jobs j WHERE j.current_status IN ('QUEUED', 'RUNNING') \
                 ); \
                 DELETE FROM collection_page_members WHERE request_id IN (SELECT request_id FROM tmp_prune_cols); \
                 DELETE FROM collection_pages WHERE request_id IN (SELECT request_id FROM tmp_prune_cols); \
                 DELETE FROM collection_raw_objects WHERE request_id IN (SELECT request_id FROM tmp_prune_cols); \
                 DELETE FROM collections WHERE request_id IN (SELECT request_id FROM tmp_prune_cols); \
                 DELETE FROM observation_raw_objects WHERE observation_id NOT IN (SELECT DISTINCT observation_id FROM dataset_members) \
                   AND observation_id NOT IN (SELECT DISTINCT observation_id FROM realtime_candle_observations WHERE observation_id IS NOT NULL); \
                 DELETE FROM observation_constituents WHERE observation_id NOT IN (SELECT DISTINCT observation_id FROM dataset_members); \
                 DELETE FROM candle_observations WHERE id NOT IN (SELECT DISTINCT observation_id FROM dataset_members) \
                   AND id NOT IN (SELECT DISTINCT observation_id FROM observation_constituents) \
                   AND id NOT IN (SELECT DISTINCT constituent_id FROM observation_constituents) \
                   AND id NOT IN (SELECT DISTINCT observation_id FROM realtime_candle_observations WHERE observation_id IS NOT NULL); \
                 DROP TABLE IF EXISTS tmp_prune_cols;",
            );
            tx.commit().map_err(sql_error)?;
        }

        let after = if compact {
            self.compact_database()?.after
        } else {
            self.checkpoint_wal(backcraft_contracts::CheckpointMode::Truncate)?
                .after
        };

        Ok(StoragePruneOutcome {
            target: target.to_owned(),
            compacted: compact,
            pruned_schedule_fires,
            deleted_datasets,
            deleted_jobs,
            deleted_runs,
            deleted_policies,
            deleted_paper_sessions,
            deleted_schedules,
            reclaimed_bytes: before
                .effective_db_bytes
                .saturating_sub(after.effective_db_bytes),
            before,
            after,
        })
    }

    fn prune_unreferenced_raw_objects(&mut self) -> Result<u64, LabError> {
        const ORPHAN_RAW_GRACE_MS: i64 = 15 * 60 * 1000;
        let orphan_rows: Vec<(String, String)> = {
            let mut stmt = self
                .connection
                .prepare(
                    "SELECT r.id, r.relative_path \
                     FROM raw_objects r \
                     WHERE r.persisted_at_ms + ?1 < (SELECT COALESCE(MAX(persisted_at_ms), 0) FROM raw_objects) \
                       AND NOT EXISTS (SELECT 1 FROM observation_raw_objects o WHERE o.raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM dataset_raw_objects d WHERE d.raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM dataset_observation_raw_objects do WHERE do.raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM quality_issue_raw_objects q WHERE q.raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM collection_raw_objects c WHERE c.raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM collection_pages cp WHERE cp.raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM provider_absence_pending_reads pap WHERE pap.first_raw_object_id = r.id OR pap.conflict_raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM provider_absence_spans pas WHERE pas.first_raw_object_id = r.id OR pas.second_raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM provider_absence_conflicts pac WHERE pac.raw_object_id = r.id) \
                       AND NOT EXISTS (SELECT 1 FROM provider_feed_recovery_pages pfr WHERE pfr.raw_object_id = r.id) \
                     ORDER BY r.id",
                )
                .map_err(sql_error)?;
            stmt.query_map([ORPHAN_RAW_GRACE_MS], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
        };
        if orphan_rows.is_empty() {
            return Ok(0);
        }
        for (_, relative_path) in &orphan_rows {
            validate_relative_path(relative_path)?;
            if !relative_path.starts_with("raw/") {
                return Err(LabError::DataCorrupt(format!(
                    "unreferenced raw object path outside raw/: {relative_path}"
                )));
            }
            let full_path = self.raw.root.join(relative_path);
            reject_symlink_chain(&self.raw.root, &full_path)?;
        }
        let tx = self.connection.transaction().map_err(sql_error)?;
        {
            let mut del_stmt = tx
                .prepare("DELETE FROM raw_objects WHERE id = ?1")
                .map_err(sql_error)?;
            for (id, _) in &orphan_rows {
                del_stmt.execute([id.as_str()]).map_err(sql_error)?;
            }
        }
        tx.commit().map_err(sql_error)?;
        for (_, relative_path) in &orphan_rows {
            let full_path = self.raw.root.join(relative_path);
            if full_path.exists() {
                fs::remove_dir_all(&full_path).map_err(io_error("remove unreferenced raw dir"))?;
            }
        }
        self.raw.capacity.invalidate_raw_cache();
        Ok(u64::try_from(orphan_rows.len()).unwrap_or(u64::MAX))
    }

    fn compact_aged_idle_paper_event_traces(&mut self) -> Result<u64, LabError> {
        let updated = self
            .connection
            .execute(
                "WITH actionable AS MATERIALIZED ( \
                     SELECT session_id, sequence \
                     FROM paper_session_events \
                     WHERE kind = 'CANDLE_PROCESSED' \
                       AND ( \
                           json_extract(event_json, '$.signals[0].outcome') != 'NO_ACTION' \
                           OR json_array_length(event_json, '$.orders') > 0 \
                           OR json_array_length(event_json, '$.fills') > 0 \
                       ) \
                 ) \
                 UPDATE paper_session_events \
                 SET event_json = json_remove(event_json, '$.signals[0].policy_trace', '$.signals[0].decision_trace') \
                 WHERE kind = 'CANDLE_PROCESSED' \
                   AND sequence + 256 <= ( \
                       SELECT s.sequence FROM paper_sessions s \
                       WHERE s.session_id = paper_session_events.session_id \
                   ) \
                   AND json_array_length(event_json, '$.signals') = 1 \
                   AND json_extract(event_json, '$.signals[0].outcome') = 'NO_ACTION' \
                   AND ( \
                       json_extract(event_json, '$.signals[0].policy_trace') IS NOT NULL \
                       OR json_extract(event_json, '$.signals[0].decision_trace') IS NOT NULL \
                   ) \
                   AND json_array_length(event_json, '$.orders') = 0 \
                   AND json_array_length(event_json, '$.order_events') = 0 \
                   AND json_array_length(event_json, '$.fills') = 0 \
                   AND json_array_length(event_json, '$.episodes') = 0 \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM actionable a \
                       WHERE a.session_id = paper_session_events.session_id \
                         AND a.sequence > paper_session_events.sequence \
                         AND a.sequence <= paper_session_events.sequence + 64 \
                   )",
                [],
            )
            .map_err(sql_error)?;
        Ok(u64::try_from(updated).unwrap_or(u64::MAX))
    }

    /// Create or reconcile one verified managed backup using a deterministic opaque ID.
    ///
    /// # Errors
    /// Rejects capacity, identity or verification failures and propagates storage I/O errors.
    pub fn create_managed_backup(
        &mut self,
        request_id: &RequestId,
        now: UtcTimestamp,
    ) -> Result<ManagedBackupReceipt, LabError> {
        let input_digest = ContentHash::of_value(&serde_json::json!({
            "format_version": "managed-backup-v1",
            "max_source_bytes": MAX_MANAGED_BACKUP_SOURCE_BYTES,
            "max_backup_count": MAX_MANAGED_BACKUPS,
            "max_backup_bytes": MAX_MANAGED_BACKUP_BYTES,
        }))?;
        if let Some((stored_digest, receipt)) = self.managed_backup_by_request(request_id)? {
            if stored_digest != input_digest {
                return Err(LabError::Conflict(
                    "backup request ID already names a different input".into(),
                ));
            }
            self.verify_receipt_path(&receipt)?;
            return Ok(receipt);
        }

        let id = BackupId::from_seed(request_id.as_str());
        let root = managed_backup_root(&self.raw.root)?;
        let destination = root.join(id.as_str());
        if destination
            .try_exists()
            .map_err(io_error("inspect managed backup"))?
        {
            let verified = Self::verified_backup(&destination)?;
            enforce_published_namespace_caps(&root)?;
            return self.persist_backup_receipt(&id, request_id, &input_digest, now, &verified);
        }

        let usage = self.maintenance_usage()?;
        let source_bytes = usage
            .total_managed_bytes
            .saturating_sub(usage.managed_backup_bytes);
        if source_bytes > MAX_MANAGED_BACKUP_SOURCE_BYTES {
            return Err(LabError::ResourceLimit(format!(
                "managed backup source exceeds {MAX_MANAGED_BACKUP_SOURCE_BYTES} bytes"
            )));
        }
        let (directory_count, directory_bytes) = inspect_backup_namespace(&root, true)?;
        if directory_count >= MAX_MANAGED_BACKUPS {
            return Err(LabError::ResourceLimit(format!(
                "managed backup count limit is {MAX_MANAGED_BACKUPS}"
            )));
        }
        if directory_bytes.saturating_add(source_bytes) > MAX_MANAGED_BACKUP_BYTES {
            return Err(LabError::ResourceLimit(format!(
                "managed backup byte limit is {MAX_MANAGED_BACKUP_BYTES}"
            )));
        }
        self.backup(&destination)?;
        let verified = Self::verified_backup(&destination)?;
        enforce_published_namespace_caps(&root)?;
        self.persist_backup_receipt(&id, request_id, &input_digest, now, &verified)
    }

    /// List the complete bounded backup catalog in deterministic creation order.
    /// A record whose backup no longer verifies is returned with its reason.
    ///
    /// # Errors
    /// Rejects corrupt receipt rows and filesystem failures.
    pub fn list_managed_backups(&self) -> Result<ResearchPage<ManagedBackupReceipt>, LabError> {
        let mut statement = self
            .connection
            .prepare("SELECT receipt_json FROM managed_backups ORDER BY created_at_ms,id")
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        if rows.len() > usize::try_from(MAX_MANAGED_BACKUPS).unwrap_or(usize::MAX) {
            return Err(LabError::DataCorrupt(
                "managed backup catalog exceeds its fixed bound".into(),
            ));
        }
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let mut receipt: ManagedBackupReceipt =
                serde_json::from_str(&row).map_err(json_error)?;
            receipt.unverifiable_reason = self.unverifiable_reason(&receipt)?;
            records.push(receipt);
        }
        Ok(ResearchPage {
            total_count: u64::try_from(records.len())
                .map_err(|_| LabError::ResourceLimit("backup count overflow".into()))?,
            records,
            next_offset: None,
        })
    }

    /// Return paged advisory candidates. This method never deletes or mutates state.
    ///
    /// # Errors
    /// Rejects invalid paging, corrupt references, unsafe previews or SQLite failures.
    pub fn retention_candidates(
        &self,
        cutoff: UtcTimestamp,
        keep_recent: u32,
        offset: u64,
        limit: u32,
        now: UtcTimestamp,
    ) -> Result<ResearchPage<RetentionCandidate>, LabError> {
        if keep_recent == 0 {
            return Err(LabError::InvalidConfig(
                "retention keep_recent must be at least 1".into(),
            ));
        }
        if !(1..=MAX_RETENTION_PAGE).contains(&limit) {
            return Err(LabError::InvalidConfig(format!(
                "retention limit must be in 1..={MAX_RETENTION_PAGE}"
            )));
        }
        let (seeds, total_count) = self.retention_seeds(cutoff, keep_recent, offset, limit)?;
        let mut records = Vec::with_capacity(seeds.len());
        for seed in &seeds {
            records.push(RetentionCandidate {
                resource: seed.resource.clone(),
                created_at: seed.created_at,
                preview: self.delete_preview(&seed.resource, now)?,
            });
        }
        let next = offset
            .checked_add(u64::try_from(records.len()).unwrap_or(u64::MAX))
            .ok_or_else(|| LabError::ResourceLimit("retention next offset overflow".into()))?;
        Ok(ResearchPage {
            records,
            total_count,
            next_offset: (next < total_count).then_some(next),
        })
    }

    fn persist_backup_receipt(
        &mut self,
        id: &BackupId,
        request_id: &RequestId,
        input_digest: &ContentHash,
        now: UtcTimestamp,
        verified: &VerifiedBackup,
    ) -> Result<ManagedBackupReceipt, LabError> {
        let receipt = ManagedBackupReceipt {
            id: id.clone(),
            request_id: request_id.clone(),
            source_identity_digest: verified.source_identity_digest.clone(),
            created_at: now,
            bytes: verified.bytes,
            manifest_digest: verified.manifest_digest.clone(),
            unverifiable_reason: None,
        };
        let receipt_json = serde_json::to_string(&receipt).map_err(json_error)?;
        self.connection.execute(
            "INSERT INTO managed_backups(id,request_id,input_digest,source_identity_digest,created_at_ms,relative_path,bytes,manifest_digest,receipt_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                id.as_str(),
                request_id.as_str(),
                input_digest.as_str(),
                verified.source_identity_digest.as_str(),
                timestamp_ms(now),
                id.as_str(),
                u64_to_i64(verified.bytes)?,
                verified.manifest_digest.as_str(),
                receipt_json
            ],
        ).map_err(sql_error)?;
        Ok(receipt)
    }

    fn managed_backup_by_request(
        &self,
        request_id: &RequestId,
    ) -> Result<Option<(ContentHash, ManagedBackupReceipt)>, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT input_digest,receipt_json FROM managed_backups WHERE request_id=?1",
                [request_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        row.map(|(digest, receipt)| {
            Ok((
                ContentHash::try_from(digest)?,
                serde_json::from_str(&receipt).map_err(json_error)?,
            ))
        })
        .transpose()
    }

    fn verify_receipt_path(&self, receipt: &ManagedBackupReceipt) -> Result<(), LabError> {
        let root = managed_backup_root(&self.raw.root)?;
        let verified = Self::verified_backup(&root.join(receipt.id.as_str()))?;
        if verified.bytes != receipt.bytes
            || verified.manifest_digest != receipt.manifest_digest
            || verified.source_identity_digest != receipt.source_identity_digest
        {
            return Err(LabError::DataCorrupt(format!(
                "managed backup receipt no longer matches {}",
                receipt.id
            )));
        }
        Ok(())
    }

    /// A stale record stays listed but marked; only I/O failures fail the list.
    fn unverifiable_reason(
        &self,
        receipt: &ManagedBackupReceipt,
    ) -> Result<Option<ManagedBackupUnverifiableReason>, LabError> {
        let path = managed_backup_root(&self.raw.root)?.join(receipt.id.as_str());
        if !path
            .try_exists()
            .map_err(io_error("inspect managed backup"))?
        {
            return Ok(Some(ManagedBackupUnverifiableReason::DirectoryMissing));
        }
        match self.verify_receipt_path(receipt) {
            Ok(()) => Ok(None),
            Err(error @ LabError::Internal(_)) => Err(error),
            Err(_) => Ok(Some(ManagedBackupUnverifiableReason::ContentMismatch)),
        }
    }

    fn verified_backup(path: &Path) -> Result<VerifiedBackup, LabError> {
        let (manifest_digest, source_identity_digest, bytes) =
            Store::verify_backup_directory(path)?;
        Ok(VerifiedBackup {
            bytes,
            manifest_digest,
            source_identity_digest,
        })
    }

    fn retention_seeds(
        &self,
        cutoff: UtcTimestamp,
        keep_recent: u32,
        offset: u64,
        limit: u32,
    ) -> Result<(Vec<CandidateSeed>, u64), LabError> {
        let cutoff = timestamp_ms(cutoff);
        let keep_recent = i64::from(keep_recent);
        let total_sql = format!("{RETENTION_CTE} SELECT COUNT(*) FROM candidates");
        let total: i64 = self
            .connection
            .query_row(&total_sql, params![keep_recent, cutoff], |row| row.get(0))
            .map_err(sql_error)?;
        let total = u64::try_from(total)
            .map_err(|_| LabError::DataCorrupt("negative retention count".into()))?;
        let page_sql = format!(
            "{RETENTION_CTE} SELECT kind,id,created_at_ms FROM candidates ORDER BY created_at_ms,id,kind LIMIT ?3 OFFSET ?4"
        );
        let mut statement = self.connection.prepare(&page_sql).map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![keep_recent, cutoff, i64::from(limit), u64_to_i64(offset)?],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .map_err(sql_error)?;
        let mut seeds = Vec::with_capacity(usize::try_from(limit).unwrap_or(0));
        for row in rows {
            let (kind, id, created_at) = row.map_err(sql_error)?;
            let resource = match kind.as_str() {
                "job" => DeleteResource::Job {
                    job_id: backcraft_contracts::JobId::new(id)?,
                },
                "dataset" => DeleteResource::Dataset {
                    dataset_id: backcraft_contracts::DatasetId::new(id)?,
                },
                "suite" => DeleteResource::Suite {
                    suite_id: backcraft_contracts::SuiteId::new(id)?,
                },
                "schedule" => DeleteResource::Schedule {
                    schedule_id: backcraft_contracts::ScheduleId::new(id)?,
                },
                "backup" => DeleteResource::Backup {
                    backup_id: BackupId::new(id)?,
                },
                "paper_session" => DeleteResource::PaperSession {
                    session_id: backcraft_contracts::PaperSessionId::new(id)?,
                },
                _ => {
                    return Err(LabError::DataCorrupt(format!(
                        "unknown retention candidate kind: {kind}"
                    )));
                }
            };
            seeds.push(CandidateSeed {
                resource,
                created_at: timestamp_from_ms(created_at)?,
            });
        }
        Ok((seeds, total))
    }
}

const RETENTION_CTE: &str = "WITH
job_ranked AS (
    SELECT j.id,j.created_at_ms,
           ROW_NUMBER() OVER (ORDER BY j.created_at_ms DESC,j.id DESC) AS recent_rank
    FROM jobs j
    WHERE j.current_status NOT IN ('QUEUED','RUNNING')
      AND NOT EXISTS (SELECT 1 FROM research_suite_cases c WHERE c.job_id=j.id)
      AND NOT EXISTS (SELECT 1 FROM schedule_fires f WHERE f.job_id=j.id)
),
dataset_dated AS (
    SELECT d.id,MAX(r.persisted_at_ms) AS created_at_ms
    FROM datasets d
    JOIN dataset_raw_objects dr ON dr.dataset_id=d.id
    JOIN raw_objects r ON r.id=dr.raw_object_id
    WHERE NOT EXISTS (SELECT 1 FROM plan_datasets p WHERE p.dataset_id=d.id)
      AND NOT EXISTS (SELECT 1 FROM collection_schedules s WHERE s.last_success_dataset_id=d.id)
      AND NOT EXISTS (SELECT 1 FROM schedule_fires f WHERE f.dataset_id=d.id)
      AND NOT EXISTS (
        SELECT 1 FROM job_attempt_dataset_outputs o
        JOIN job_attempts a ON a.id=o.attempt_id
        WHERE o.dataset_id=d.id AND a.status IN ('QUEUED','RUNNING')
      )
    GROUP BY d.id
),
dataset_ranked AS (
    SELECT id,created_at_ms,
           ROW_NUMBER() OVER (ORDER BY created_at_ms DESC,id DESC) AS recent_rank
    FROM dataset_dated
),
suite_ranked AS (
    SELECT id,created_at_ms,
           ROW_NUMBER() OVER (ORDER BY created_at_ms DESC,id DESC) AS recent_rank
    FROM research_suites WHERE status IN ('completed','blocked')
),
schedule_ranked AS (
    SELECT id,created_at_ms,
           ROW_NUMBER() OVER (ORDER BY created_at_ms DESC,id DESC) AS recent_rank
    FROM collection_schedules WHERE status IN ('paused','blocked')
),
backup_ranked AS (
    SELECT id,created_at_ms,
           ROW_NUMBER() OVER (ORDER BY created_at_ms DESC,id DESC) AS recent_rank
    FROM managed_backups
),
paper_dated AS (
    SELECT session_id AS id,
           CAST(ROUND(unixepoch(COALESCE(stopped_at_utc,created_at_utc), 'subsec') * 1000.0) AS INTEGER) AS created_at_ms
    FROM paper_sessions
    WHERE state = 'STOPPED'
),
paper_ranked AS (
    SELECT id,created_at_ms,
           ROW_NUMBER() OVER (ORDER BY created_at_ms DESC,id DESC) AS recent_rank
    FROM paper_dated
    WHERE created_at_ms IS NOT NULL
),
candidates(kind,id,created_at_ms) AS (
    SELECT 'job',id,created_at_ms FROM job_ranked WHERE recent_rank>?1 AND created_at_ms<?2
    UNION ALL SELECT 'dataset',id,created_at_ms FROM dataset_ranked WHERE recent_rank>?1 AND created_at_ms<?2
    UNION ALL SELECT 'suite',id,created_at_ms FROM suite_ranked WHERE recent_rank>?1 AND created_at_ms<?2
    UNION ALL SELECT 'schedule',id,created_at_ms FROM schedule_ranked WHERE recent_rank>?1 AND created_at_ms<?2
    UNION ALL SELECT 'backup',id,created_at_ms FROM backup_ranked WHERE recent_rank>?1 AND created_at_ms<?2
    UNION ALL SELECT 'paper_session',id,created_at_ms FROM paper_ranked WHERE recent_rank>?1 AND created_at_ms<?2
)";

pub(super) fn managed_backup_root(data_root: &Path) -> Result<PathBuf, LabError> {
    let parent = data_root.parent().ok_or_else(|| {
        LabError::InvalidConfig("data root must have a parent for managed backups".into())
    })?;
    let namespace = ContentHash::of_bytes(data_root.to_string_lossy().as_bytes());
    Ok(parent.join(format!(
        ".sky-backcraft-managed-backups-{}",
        &namespace.as_str()[..16]
    )))
}

fn inspect_backup_namespace(root: &Path, create: bool) -> Result<(u64, u64), LabError> {
    if !root
        .try_exists()
        .map_err(io_error("inspect managed backup root"))?
    {
        if create {
            fs::create_dir(root).map_err(io_error("create managed backup root"))?;
        }
        return Ok((0, 0));
    }
    reject_symlink(root)?;
    let mut count = 0_u64;
    let mut bytes = 0_u64;
    for entry in fs::read_dir(root).map_err(io_error("read managed backup root"))? {
        let entry = entry.map_err(io_error("read managed backup entry"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        BackupId::new(name.clone()).map_err(|_| {
            LabError::DataCorrupt(format!("unexpected managed backup entry: {name}"))
        })?;
        let metadata = entry
            .file_type()
            .map_err(io_error("inspect managed backup entry"))?;
        if !metadata.is_dir() || metadata.is_symlink() {
            return Err(LabError::DataCorrupt(format!(
                "managed backup entry is not a regular directory: {name}"
            )));
        }
        count = count.saturating_add(1);
        bytes = bytes.saturating_add(directory_size(&entry.path())?);
    }
    Ok((count, bytes))
}

fn enforce_published_namespace_caps(root: &Path) -> Result<(), LabError> {
    let (count, bytes) = inspect_backup_namespace(root, false)?;
    if count > MAX_MANAGED_BACKUPS || bytes > MAX_MANAGED_BACKUP_BYTES {
        return Err(LabError::OutcomeUnknown(format!(
            "published managed backup namespace exceeds its receipt cap: count={count}/{MAX_MANAGED_BACKUPS}, bytes={bytes}/{MAX_MANAGED_BACKUP_BYTES}; no receipt was recorded"
        )));
    }
    Ok(())
}

fn json_u64(value: &serde_json::Value, key: &str) -> Result<u64, LabError> {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| LabError::DataCorrupt(format!("storage accounting field is invalid: {key}")))
}

fn storage_count(value: i64, field: &str) -> Result<u64, LabError> {
    u64::try_from(value)
        .map_err(|_| LabError::DataCorrupt(format!("storage diagnostic {field} is negative")))
}

fn storage_scope_digest(root: &Path) -> Result<ContentHash, LabError> {
    let canonical_root =
        fs::canonicalize(root).map_err(io_error("resolve storage growth scope"))?;
    let backup_root = managed_backup_root(root)?;
    let mut scope = format!("sky-backcraft-storage-growth-v1\0{DATABASE_FILE}\0").into_bytes();
    scope.extend_from_slice(canonical_root.as_os_str().as_encoded_bytes());
    scope.push(0);
    scope.extend_from_slice(backup_root.as_os_str().as_encoded_bytes());
    Ok(ContentHash::of_bytes(&scope))
}

fn storage_growth_comparison(
    earlier: &StorageGrowthSample,
    current: &StorageGrowthSample,
) -> Result<StorageGrowthComparison, LabError> {
    if earlier.database_scope_digest != current.database_scope_digest {
        return Err(LabError::Conflict(
            "storage growth samples belong to different database scopes".into(),
        ));
    }
    if current.observed_at_utc <= earlier.observed_at_utc {
        return Err(LabError::InvalidConfig(
            "earlier storage growth sample must precede the current sample".into(),
        ));
    }

    let duration = current.observed_at_utc.0 - earlier.observed_at_utc.0;
    let elapsed_seconds = u128::try_from(duration.num_seconds())
        .map_err(|_| LabError::InvalidConfig("storage growth interval is negative".into()))?;
    let elapsed_subsecond_nanoseconds = u128::try_from(duration.subsec_nanos())
        .map_err(|_| LabError::InvalidConfig("storage growth interval is negative".into()))?;
    let elapsed_nanoseconds = elapsed_seconds
        .checked_mul(1_000_000_000)
        .and_then(|whole| whole.checked_add(elapsed_subsecond_nanoseconds))
        .filter(|elapsed| *elapsed > 0)
        .ok_or_else(|| LabError::ResourceLimit("storage growth interval overflow".into()))?;

    let earlier_usage = &earlier.usage;
    let current_usage = &current.usage;
    Ok(StorageGrowthComparison {
        earlier_observed_at_utc: earlier.observed_at_utc,
        elapsed_nanoseconds,
        sqlite_allocated: storage_growth_metric(
            earlier_usage.sqlite_allocated_bytes,
            current_usage.sqlite_allocated_bytes,
            elapsed_nanoseconds,
        ),
        sqlite_live: storage_growth_metric(
            earlier_usage.sqlite_live_bytes,
            current_usage.sqlite_live_bytes,
            elapsed_nanoseconds,
        ),
        sqlite_reusable: storage_growth_metric(
            earlier_usage.sqlite_reusable_bytes,
            current_usage.sqlite_reusable_bytes,
            elapsed_nanoseconds,
        ),
        sqlite_wal: storage_growth_metric(
            earlier_usage.sqlite_wal_bytes,
            current_usage.sqlite_wal_bytes,
            elapsed_nanoseconds,
        ),
        sqlite_effective: storage_growth_metric(
            earlier_usage.sqlite_effective_bytes,
            current_usage.sqlite_effective_bytes,
            elapsed_nanoseconds,
        ),
        raw: storage_growth_metric(
            earlier_usage.raw_bytes,
            current_usage.raw_bytes,
            elapsed_nanoseconds,
        ),
        sealed_ledger: storage_growth_metric(
            earlier_usage.sealed_ledger_bytes,
            current_usage.sealed_ledger_bytes,
            elapsed_nanoseconds,
        ),
        exports: storage_growth_metric(
            earlier_usage.exports_bytes,
            current_usage.exports_bytes,
            elapsed_nanoseconds,
        ),
        managed_backups: storage_growth_metric(
            earlier_usage.managed_backup_bytes,
            current_usage.managed_backup_bytes,
            elapsed_nanoseconds,
        ),
        total_managed: storage_growth_metric(
            earlier_usage.total_managed_bytes,
            current_usage.total_managed_bytes,
            elapsed_nanoseconds,
        ),
    })
}

#[allow(
    clippy::cast_precision_loss,
    reason = "the exact signed byte delta is retained; the per-second rate is an approximate statistic"
)]
fn storage_growth_metric(
    earlier_bytes: u64,
    current_bytes: u64,
    elapsed_nanoseconds: u128,
) -> StorageGrowthMetric {
    let delta_bytes = i128::from(current_bytes) - i128::from(earlier_bytes);
    let bytes_per_second = delta_bytes as f64 / (elapsed_nanoseconds as f64 / 1_000_000_000.0);
    StorageGrowthMetric {
        delta_bytes,
        bytes_per_second,
    }
}

fn u64_to_i64(value: u64) -> Result<i64, LabError> {
    i64::try_from(value).map_err(|_| LabError::ResourceLimit("byte count overflow".into()))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "storage byte contracts are capped below 2^53, so these integer casts are exact"
)]
fn ratio(numerator: u64, denominator: u64) -> MetricValue {
    if denominator == 0 {
        return MetricValue::null(NullReason::ZeroDenominator);
    }
    MetricValue::value(numerator as f64 / denominator as f64)
}

#[cfg(test)]
mod tests;
