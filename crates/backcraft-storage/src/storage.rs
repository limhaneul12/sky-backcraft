//! Synchronous SQLite and raw-object persistence core.
//!
//! The application owns this value from one dedicated storage thread. This
//! module deliberately contains no async runtime bridge or hidden worker pool.

mod capacity;
mod codec;
mod fs_guard;
mod lifecycle;
pub(crate) mod live;
mod maintenance;
mod market;
mod migrations;
pub mod owner;
mod paper_store;
mod research;
pub use backcraft_contracts::{
    DatasetDigests, dataset_digests, dataset_id, normalized_request_digest, observation_digest,
};
pub use capacity::{
    BACKTEST_BYTES_PER_BAR_POLICY, RootReservation, classify_backtest_storage_budget,
    classify_storage_pressure,
};
pub use lifecycle::Store;
pub use live::automation_review::AutomationSessionChart;
pub use live::automation_store::{
    ACCOUNT_ORDER_UNRESOLVED_REASON, ACCOUNT_SNAPSHOT_PREDATES_FEE_REASON,
    ACCOUNT_SNAPSHOT_PREDATES_FILL_REASON, AccountReadOutcome, AccountReadRequest,
    AutomationProtectiveExitFacts, ClaimedOrderRejection, INTRABAR_PROTECTION_MARKER,
    PROTECTIVE_EXIT_MARKER, TACTICAL_ORDER_MARKER, is_intrabar_or_tactical_evaluation,
};
pub use live::portfolio_overview_store::{
    PAPER_CLOSED_EPISODES_OVER_BOUND, PAPER_DUPLICATE_CLOSED_EPISODE, PAPER_EVENT_LOG_OVER_BOUND,
    PaperOverviewRoster, SessionStateCounts,
};
pub use maintenance::delete_store::DirectResourceDeleteOutcome;
pub use maintenance::delete_store::PolicyDeleteAdmission;
pub use maintenance::maintenance_store::{
    DatasetCatalogEntry, DatasetCatalogPage, StoragePruneOutcome,
};
pub use market::public_feed_recovery::{
    MAX_PROVIDER_RECOVERY_ROWS, PersistedProviderRecoveryPage, ProviderFeedRecoveryCursor,
};
pub use market::raw_object::{PublishedRaw, RawObjectInput, RawObjectStore};
pub use market::realtime_store::ActiveFeedConsumerBoundary;
pub use paper_store::{
    LivePnlWaveformSource, PaperChartWindow, PaperPnlWaveformSource, PaperPollRequirement,
    PaperSessionChartSource, keep_newest_live_fills, live_pnl_waveform,
};
pub use research::artifact_read::ArtifactChunkRead;
pub use research::chart_bundle::RunChartBundleInputs;
pub use research::equity_chart::EquityChartProjection;
pub use research::job_store::AttemptPublication;
pub use research::ledger_seal::RunLedgerSealStats;
pub use research::ledger_seal::{LedgerResealer, seal_and_compact_run_ledger_off_owner};
pub use research::plan_store::StoredPlan;
pub use research::policy_store::{PolicyOverviewEntry, PolicyOverviewPage};
pub use research::query_read::{
    JobQueueStatus, ModelCostSummary, ModelResultSummary, RunResultSummary, ValidationResultSummary,
};
pub use research::run_store::{ModelFactBatch, ModelFactSlices, ResultPage};
pub use research::section_records::ModelSectionRecords;

// Shared helpers the child stores reach through `super::`.
use codec::{
    canonical_decimal, enum_from_text, enum_text, io_error, json_error, nonnegative_u64,
    serialized_json_len, sql_error, timestamp_from_ms, timestamp_ms, u64_to_i64, usize_to_i64,
};
use fs_guard::{
    directory_size, file_size, reject_symlink, reject_symlink_chain, sync_directory,
    validate_relative_path,
};
#[cfg(any(test, feature = "test-support"))]
use market::dataset::PreparedDatasetPublication;
use market::dataset::insert_dataset_rows;
use market::observation::{insert_observation, validate_observation_identity};
use market::raw_object::{insert_raw, validate_object_path};
use std::sync::atomic::AtomicU64;

/// Log targets of storage events: `backcraft::` and the module path. They are
/// named here so the `target` field of storage's JSON log lines does not
/// change when the code moves to another crate.
pub(crate) mod log_target {
    pub(crate) const STORAGE: &str = "backcraft::storage";
    pub(crate) const OWNER: &str = "backcraft::storage::owner";
    pub(crate) const LEDGER_SEAL: &str = "backcraft::storage::ledger_seal";
    pub(crate) const LEDGER_SEAL_PHASED: &str = "backcraft::storage::ledger_seal::phased";
    pub(crate) const PAPER_STORE: &str = "backcraft::storage::paper_store";
}

const DATABASE_FILE: &str = "lab.sqlite";
const RAW_DIR: &str = "raw";
const BODY_FILE: &str = "body.json.gz";
const META_FILE: &str = "metadata.json";
const OWNER_LOCK_FILE: &str = ".lab-owner.lock";
pub const MAX_RAW_OBJECT_BYTES: usize = 1024 * 1024;
pub const MAX_COLLECTION_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_DATA_ROOT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub const MAX_EXPORT_RESERVATION_BYTES: u64 = 193 * 1024 * 1024;
const MAX_DATABASE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_PAGE_OBSERVATIONS: usize = 200;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod hardening_tests;
