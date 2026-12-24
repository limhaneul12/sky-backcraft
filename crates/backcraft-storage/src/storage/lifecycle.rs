//! The `Store` value: opening the data root, SQLite connection invariants and
//! pragmas, migrations and recovery on open, and the explicit close.

use super::codec::sql_error;
use super::fs_guard::{ensure_root, reject_symlink};
use super::market::raw_object::RawObjectStore;
use super::{
    DATABASE_FILE, MAX_DATABASE_BYTES, maintenance::delete_store, migrations, research::job_inputs,
};
use backcraft_contracts::LabError;
use rusqlite::Connection;
use std::path::Path;
use std::time::Duration;

const DATABASE_PAGE_BYTES: i64 = 4_096;
const WAL_AUTOCHECKPOINT_PAGES: i64 = 1_000;
const WAL_JOURNAL_LIMIT_BYTES: i64 = 64 * 1024 * 1024;
/// Bounded 16 MiB SQLite page cache (negative value specifies KiB).
const SQLITE_PAGE_CACHE_KIB: i64 = -16_384;

pub struct Store {
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) connection: Connection,
    /// Test fixtures above storage seed and inspect rows directly, so the
    /// connection is public under `test-support`; production builds keep it
    /// crate-private and every write goes through a store operation.
    #[cfg(any(test, feature = "test-support"))]
    pub connection: Connection,
    pub(super) raw: RawObjectStore,
    pub(super) active_job_input_holds:
        std::collections::HashMap<backcraft_contracts::AttemptId, job_inputs::ActiveJobInputHold>,
    pub(super) cached_plan_batch_bounds: Option<super::research::run_store::CachedPlanBatchBounds>,
}

impl Store {
    /// Open the database, configure connection invariants, and apply migrations.
    ///
    /// # Errors
    /// Returns a typed storage error for unsafe paths, SQLite failures, or invalid migrations.
    pub fn open(data_root: impl AsRef<Path>) -> Result<Self, LabError> {
        let root = data_root.as_ref().to_path_buf();
        ensure_root(&root)?;
        let raw = RawObjectStore::open(&root)?;
        let database_path = root.join(DATABASE_FILE);
        if database_path.exists() {
            reject_symlink(&database_path)?;
        }
        let mut connection = Connection::open(database_path).map_err(sql_error)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(sql_error)?;
        configure_database_capacity(&connection)?;
        migrations::apply(&mut connection)?;
        delete_store::recover_pending_file_removals(&mut connection, &root)?;
        delete_store::recover_interrupted_policy_deletes(&mut connection)?;
        Ok(Self {
            connection,
            raw,
            active_job_input_holds: std::collections::HashMap::new(),
            cached_plan_batch_bounds: None,
        })
    }

    /// Checkpoint WAL state and explicitly close the owned SQLite connection.
    ///
    /// # Errors
    /// Returns the SQLite checkpoint or close error.
    pub fn close(self) -> Result<(), LabError> {
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(sql_error)?;
        self.connection
            .close()
            .map_err(|(_connection, error)| sql_error(error))
    }
}
fn configure_database_capacity(connection: &Connection) -> Result<(), LabError> {
    connection
        .pragma_update(None, "page_size", DATABASE_PAGE_BYTES)
        .map_err(sql_error)?;
    let page_size: i64 = connection
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .map_err(sql_error)?;
    if page_size != DATABASE_PAGE_BYTES {
        return Err(LabError::DataCorrupt(format!(
            "sqlite page_size must be {DATABASE_PAGE_BYTES}, found {page_size}"
        )));
    }
    let journal_mode: String = connection
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .map_err(sql_error)?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(LabError::Internal(format!(
            "sqlite refused WAL mode: {journal_mode}"
        )));
    }
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(sql_error)?;
    connection
        .pragma_update(None, "foreign_keys", true)
        .map_err(sql_error)?;
    connection
        .pragma_update(None, "wal_autocheckpoint", WAL_AUTOCHECKPOINT_PAGES)
        .map_err(sql_error)?;
    connection
        .pragma_update(None, "journal_size_limit", WAL_JOURNAL_LIMIT_BYTES)
        .map_err(sql_error)?;
    connection
        .pragma_update(None, "cache_size", SQLITE_PAGE_CACHE_KIB)
        .map_err(sql_error)?;
    connection
        .pragma_update(None, "temp_store", "MEMORY")
        .map_err(sql_error)?;
    let page_count: i64 = connection
        .pragma_query_value(None, "page_count", |row| row.get(0))
        .map_err(sql_error)?;
    let database_max_pages =
        i64::try_from(MAX_DATABASE_BYTES / u64::try_from(DATABASE_PAGE_BYTES).unwrap_or(1))
            .map_err(|_| LabError::Internal("database page budget overflow".into()))?;
    if page_count > database_max_pages {
        return Err(LabError::ResourceLimit(format!(
            "sqlite database already exceeds {MAX_DATABASE_BYTES} byte cap"
        )));
    }
    let max_page_count: i64 = connection
        .query_row(
            &format!("PRAGMA max_page_count={database_max_pages}"),
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if max_page_count != database_max_pages {
        return Err(LabError::Internal(format!(
            "sqlite max_page_count mismatch: {max_page_count}"
        )));
    }
    Ok(())
}
