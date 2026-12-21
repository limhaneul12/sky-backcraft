//! Bounded storage accounting, managed backups and advisory retention.

use super::{
    BackupId, ContentHash, DeleteOutcome, DeletePreview, DeleteResource, MetricValue, RequestId,
    ResearchPage, UtcTimestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MAX_MANAGED_BACKUPS: u64 = 8;
pub const MAX_MANAGED_BACKUP_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub const MAX_MANAGED_BACKUP_SOURCE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const MAX_RETENTION_PAGE: u32 = 100;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum StorageMaintenanceAction {
    Usage,
    /// Read a fresh exact-byte sample and optionally compare it with a prior
    /// sample from the same database scope. No sample is persisted.
    Growth {
        earlier: Option<Box<StorageGrowthSample>>,
    },
    /// Non-destructive read-only database health diagnostics covering table/index page allocations,
    /// WAL uncheckpointed frame lag, and sealed ledger compaction headroom.
    HealthDiagnostics,
    CreateBackup {
        request_id: RequestId,
    },
    ListBackups,
    RetentionCandidates {
        cutoff: UtcTimestamp,
        keep_recent: u32,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
        /// Deprecated name of `cursor`; send one of them, not both.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    /// Fold the write-ahead log back into the main database. Never deletes
    /// rows and never rewrites the database file.
    Checkpoint {
        mode: CheckpointMode,
    },
    /// Explicit physical compaction: checkpoint, `VACUUM`, final checkpoint
    /// and an integrity check. Separated from deletion so batch cleanups do
    /// not amplify WAL and I/O per deleted resource.
    Compact,
    /// Execute a bounded batch of previously previewed hard deletions in one
    /// call. Every request echoes its own preview, bound exactly as in
    /// `resource_hard_delete`; nothing is deleted without it, and the batch
    /// aborts before the first failure.
    HardDeleteBatch {
        requests: Vec<super::HardDeleteRequest>,
    },
}

/// Hard-deletion batches are bounded so one operator call can never run away.
pub const MAX_HARD_DELETE_BATCH: usize = 8;

/// SQLite WAL checkpoint aggressiveness, mirroring `PRAGMA wal_checkpoint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CheckpointMode {
    Passive,
    Restart,
    Truncate,
}

impl CheckpointMode {
    /// `PRAGMA wal_checkpoint` argument spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passive => "PASSIVE",
            Self::Restart => "RESTART",
            Self::Truncate => "TRUNCATE",
        }
    }
}

/// SQLite reports that the requested checkpoint could not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CheckpointBusyReason {
    SqliteBusy,
}

/// Result of one explicit WAL checkpoint with usage on both sides.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WalCheckpointOutcome {
    pub mode: CheckpointMode,
    /// True when some frames could not be checkpointed (busy readers/writers).
    pub busy: bool,
    /// SQLite could not finish the requested checkpoint because the database
    /// was busy. No reader or writer is forcibly interrupted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub busy_reason: Option<CheckpointBusyReason>,
    /// Frames in the WAL after the checkpoint, as `PRAGMA wal_checkpoint`
    /// reports them. A `TRUNCATE` that empties the WAL reports 0; compare the
    /// WAL bytes in `before` and `after` for how much was folded.
    pub log_frames: u64,
    /// Frames of that remaining WAL already copied into the database, as
    /// `PRAGMA wal_checkpoint` reports them; 0 after an emptying `TRUNCATE`.
    pub checkpointed_frames: u64,
    pub before: SqliteStorageUsage,
    pub after: SqliteStorageUsage,
}

/// Result of one explicit physical compaction (`VACUUM` + checkpoints).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactOutcome {
    pub before: SqliteStorageUsage,
    pub after: SqliteStorageUsage,
    /// `before.effective_db_bytes - after.effective_db_bytes`.
    pub reclaimed_bytes: u64,
    /// `PRAGMA integrity_check` verdict; anything but `ok` fails the call.
    pub integrity: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SqliteStorageUsage {
    pub allocated_bytes: u64,
    pub live_bytes: u64,
    pub reusable_bytes: u64,
    pub wal_bytes: u64,
    pub limit_bytes: u64,
    /// `(allocated + wal) / limit`; kept for backward compatibility and
    /// identical to [`Self::effective_utilization`].
    pub utilization: MetricValue,
    /// `allocated / limit` — the main database file alone against its cap.
    pub main_db_utilization: MetricValue,
    /// `allocated + wal` — the total SQLite footprint.
    pub effective_db_bytes: u64,
    /// `effective_db_bytes / limit` — the enforced admission metric.
    pub effective_utilization: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageUsage {
    pub sqlite: SqliteStorageUsage,
    pub raw_bytes: u64,
    pub sealed_ledger_bytes: u64,
    pub exports_bytes: u64,
    pub managed_backup_bytes: u64,
    pub managed_backup_count: u64,
    pub managed_backup_limit_bytes: u64,
    pub managed_backup_limit_count: u64,
    pub total_managed_bytes: u64,
    pub data_root_utilization: MetricValue,
    pub managed_backup_utilization: MetricValue,
}

/// Exact integer byte counters captured for growth comparisons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageGrowthUsage {
    pub sqlite_allocated_bytes: u64,
    pub sqlite_live_bytes: u64,
    pub sqlite_reusable_bytes: u64,
    pub sqlite_wal_bytes: u64,
    pub sqlite_effective_bytes: u64,
    pub raw_bytes: u64,
    pub sealed_ledger_bytes: u64,
    pub exports_bytes: u64,
    pub managed_backup_bytes: u64,
    pub total_managed_bytes: u64,
}

/// Exact storage usage captured for one scoped database at one UTC instant.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageGrowthSample {
    pub observed_at_utc: UtcTimestamp,
    /// Opaque digest of the canonical data root, database filename, and exact
    /// managed-backup namespace used by this store.
    pub database_scope_digest: ContentHash,
    pub usage: StorageGrowthUsage,
}

/// One exact signed storage delta and its signed approximate decimal byte rate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageGrowthMetric {
    /// Exact difference in bytes; negative values indicate shrinkage.
    pub delta_bytes: i128,
    /// Approximate signed decimal bytes per second; `delta_bytes` remains exact.
    pub bytes_per_second: f64,
}

/// Same-scope comparison between an earlier sample and the current observation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageGrowthComparison {
    pub earlier_observed_at_utc: UtcTimestamp,
    /// Exact positive interval used for all `bytes_per_second` values.
    pub elapsed_nanoseconds: u128,
    pub sqlite_allocated: StorageGrowthMetric,
    pub sqlite_live: StorageGrowthMetric,
    pub sqlite_reusable: StorageGrowthMetric,
    pub sqlite_wal: StorageGrowthMetric,
    pub sqlite_effective: StorageGrowthMetric,
    pub raw: StorageGrowthMetric,
    pub sealed_ledger: StorageGrowthMetric,
    pub exports: StorageGrowthMetric,
    pub managed_backups: StorageGrowthMetric,
    pub total_managed: StorageGrowthMetric,
}

/// Current sample and an optional comparison. A missing comparison means this
/// is a first observation; it is distinct from a measured zero-byte delta.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StorageGrowthObservation {
    pub sample: StorageGrowthSample,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<StorageGrowthComparison>,
}

/// Durable proof that a backup under the server-owned namespace was verified.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManagedBackupReceipt {
    pub id: BackupId,
    pub request_id: RequestId,
    pub source_identity_digest: ContentHash,
    pub created_at: UtcTimestamp,
    pub bytes: u64,
    pub manifest_digest: ContentHash,
    /// Set only by the backup list when the recorded backup no longer verifies;
    /// such a backup must not be offered for restore. Never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverifiable_reason: Option<ManagedBackupUnverifiableReason>,
}

/// Why a recorded managed backup no longer verifies against its receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ManagedBackupUnverifiableReason {
    /// The backup directory (or the whole managed backup namespace) is gone.
    DirectoryMissing,
    /// The directory exists but its content no longer matches the receipt.
    ContentMismatch,
}

/// Advisory candidate. The embedded preview remains the only deletion authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetentionCandidate {
    pub resource: DeleteResource,
    pub created_at: UtcTimestamp,
    pub preview: DeletePreview,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum StorageMaintenanceResult {
    Usage {
        usage: StorageUsage,
    },
    Growth {
        observation: Box<StorageGrowthObservation>,
    },
    HealthDiagnostics {
        diagnostics: DatabaseHealthDiagnostics,
    },
    Checkpoint {
        outcome: WalCheckpointOutcome,
    },
    Compact {
        outcome: CompactOutcome,
    },
    HardDeleteBatch {
        outcomes: Vec<DeleteOutcome>,
    },
    Backup {
        receipt: ManagedBackupReceipt,
    },
    Backups {
        page: ResearchPage<ManagedBackupReceipt>,
    },
    RetentionCandidates {
        page: ResearchPage<RetentionCandidate>,
    },
}

/// Storage allocation stats for a single database table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TableStorageStats {
    pub name: String,
    pub row_count: u64,
    pub page_count: u64,
    pub estimated_bytes: u64,
    pub indexes: Vec<IndexStorageStats>,
}

/// Storage allocation stats for a single secondary index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IndexStorageStats {
    pub name: String,
    pub page_count: u64,
    pub estimated_bytes: u64,
}

/// WAL physical health and checkpoint lag metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WalHealthStats {
    pub wal_bytes: u64,
    pub page_size: u64,
    pub total_frames: u64,
    pub checkpointed_frames: u64,
    pub uncheckpointed_frame_lag: u64,
    pub busy: bool,
}

/// Run ledger sealing and compaction reclamation headroom metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SealedLedgerHealthStats {
    pub runs_detail_count: u64,
    pub runs_sealed_count: u64,
    pub runs_compacted_count: u64,
    pub sealed_chunk_files_count: u64,
    pub sealed_chunk_total_bytes: u64,
    pub sealed_chunk_uncompressed_bytes: u64,
    /// Number of runs that are sealed but retain uncompacted detail rows in SQLite.
    pub uncompacted_sealed_runs: u64,
    /// Number of detail rows across SQLite tables reclaimable upon compaction.
    pub reclaimable_detail_rows: u64,
    /// Estimated SQLite bytes reclaimable upon compaction of sealed runs.
    pub reclaimable_estimated_bytes: u64,
    /// Published runs whose ledger still awaits sealing or compaction (DETAIL,
    /// or SEALED with chunks). Unlike `runs_detail_count` it excludes runs of
    /// failed or cancelled attempts, which are never sealed.
    #[serde(default)]
    pub runs_awaiting_seal_count: u64,
}

/// Complete read-only physical health diagnostic snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DatabaseHealthDiagnostics {
    pub page_size: u64,
    pub total_pages: u64,
    pub freelist_pages: u64,
    pub tables: Vec<TableStorageStats>,
    pub wal_health: WalHealthStats,
    pub ledger_health: SealedLedgerHealthStats,
    pub observed_at_utc: UtcTimestamp,
}
