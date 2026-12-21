//! Synchronous SQLite and raw-object persistence core.
//!
//! The application owns this value from one dedicated storage thread. This
//! module deliberately contains no async runtime bridge or hidden worker pool.

mod artifact_read;
mod automation_review;
mod automation_store;
mod backup;
mod capacity;
mod chart_bundle;
mod codec;
mod collection;
mod control_store;
mod dataset;
pub(crate) mod decision_analysis;
mod delete_store;
mod equity_chart;
mod evidence_store;
mod fs_guard;
mod history_store;
mod job_inputs;
mod job_store;
mod ledger_seal;
mod lifecycle;
mod maintenance_store;
mod migrations;
mod oauth_client_store;
mod observation;
pub mod owner;
mod paper_store;
mod plan_store;
mod policy_store;
mod portfolio_overview_store;
mod portfolio_store;
mod public_feed_recovery;
mod query_read;
mod raw_object;
mod realtime_store;
mod research_store;
mod run_store;
mod schedule_store;
mod section_records;
pub use artifact_read::ArtifactChunkRead;
pub use automation_review::AutomationSessionChart;
pub use automation_store::{
    AccountReadOutcome, AccountReadRequest, AutomationProtectiveExitFacts, PROTECTIVE_EXIT_MARKER,
};
pub use backcraft_contracts::{
    DatasetDigests, dataset_digests, dataset_id, normalized_request_digest, observation_digest,
};
pub use capacity::{RootReservation, classify_storage_pressure};
pub use chart_bundle::RunChartBundleInputs;
pub use delete_store::DirectResourceDeleteOutcome;
pub use delete_store::PolicyDeleteAdmission;
pub use equity_chart::EquityChartProjection;
pub use job_store::AttemptPublication;
pub use ledger_seal::RunLedgerSealStats;
pub use ledger_seal::{LedgerResealer, seal_and_compact_run_ledger_off_owner};
pub use lifecycle::Store;
pub use maintenance_store::{DatasetCatalogEntry, DatasetCatalogPage, StoragePruneOutcome};
pub use oauth_client_store::{
    NewOAuthClientRecord, NewOAuthRefreshGrantRecord, StoredOAuthClientRecord,
    StoredOAuthRefreshGrantRecord, StoredOAuthRefreshGrantSummary,
};
pub use paper_store::{
    LivePnlWaveformSource, PaperChartWindow, PaperPnlWaveformSource, PaperPollRequirement,
    PaperSessionChartSource, keep_newest_live_fills, live_pnl_waveform,
};
pub use plan_store::StoredPlan;
pub use policy_store::{PolicyOverviewEntry, PolicyOverviewPage};
pub use portfolio_overview_store::{
    PAPER_CLOSED_EPISODES_OVER_BOUND, PAPER_DUPLICATE_CLOSED_EPISODE, PAPER_EVENT_LOG_OVER_BOUND,
    PaperOverviewRoster, SessionStateCounts,
};
pub use public_feed_recovery::{
    MAX_PROVIDER_RECOVERY_ROWS, PersistedProviderRecoveryPage, ProviderFeedRecoveryCursor,
};
pub use query_read::{
    JobQueueStatus, ModelCostSummary, ModelResultSummary, RunResultSummary, ValidationResultSummary,
};
pub use raw_object::{PublishedRaw, RawObjectInput, RawObjectStore};
pub use realtime_store::ActiveFeedConsumerBoundary;
pub use run_store::{ModelFactBatch, ResultPage};
pub use section_records::ModelSectionRecords;

// Shared helpers the child stores reach through `super::`.
use codec::{
    canonical_decimal, enum_text, io_error, json_error, serialized_json_len, sql_error,
    timestamp_from_ms, timestamp_ms, u64_to_i64, usize_to_i64,
};
#[cfg(any(test, feature = "test-support"))]
use dataset::PreparedDatasetPublication;
use dataset::insert_dataset_rows;
use fs_guard::{
    directory_size, file_size, reject_symlink, reject_symlink_chain, sync_directory,
    validate_relative_path,
};
use observation::{insert_observation, validate_observation_identity};
use raw_object::{insert_raw, validate_object_path};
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
#[path = "storage/self_naming_tests.rs"]
mod self_naming_tests;

#[cfg(test)]
mod hardening_tests;
