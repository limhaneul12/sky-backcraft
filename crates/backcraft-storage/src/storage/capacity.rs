//! Data-root capacity admission and SQLite storage-pressure classification.

use super::codec::{io_error, sql_error};
use super::fs_guard::{directory_size, file_size, reject_symlink};
use super::{DATABASE_FILE, MAX_DATA_ROOT_BYTES, MAX_DATABASE_BYTES, RAW_DIR, Store};
use backcraft_contracts::LabError;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const DATABASE_WAL_HEADROOM_BYTES: u64 = 260 * 1024 * 1024;
/// Effective-utilization percent at which submissions log a pressure warning.
const DB_SOFT_PRESSURE_PERCENT: u64 = 95;
/// Effective-utilization percent at which mutating submissions are refused.
const DB_HARD_PRESSURE_PERCENT: u64 = 96;
/// WAL size at which submissions are refused until an explicit checkpoint.
const WAL_PRESSURE_BYTES: u64 = 256 * 1024 * 1024;
/// Conservative SQLite row growth budget per bar and eligible policy before sealing/compaction.
pub const BACKTEST_BYTES_PER_BAR_POLICY: u64 = 12 * 1024;

#[derive(Debug, Default)]
struct ReservationState {
    reserved_bytes: u64,
    cached_raw_bytes: Option<u64>,
}

#[derive(Debug, Clone)]
pub(super) struct RootCapacity {
    root: PathBuf,
    reservations: Arc<Mutex<ReservationState>>,
}

#[derive(Debug)]
#[must_use = "holding the guard keeps root capacity reserved"]
pub struct RootReservation {
    reservations: Arc<Mutex<ReservationState>>,
    bytes: u64,
}

impl Drop for RootReservation {
    fn drop(&mut self) {
        if let Ok(mut state) = self.reservations.lock() {
            state.reserved_bytes = state.reserved_bytes.saturating_sub(self.bytes);
        }
    }
}

impl RootCapacity {
    /// Track admissions for one data root with no reservations held.
    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            reservations: Arc::new(Mutex::new(ReservationState::default())),
        }
    }

    fn reserve(&self, bytes: u64) -> Result<RootReservation, LabError> {
        if bytes == 0 || bytes > MAX_DATA_ROOT_BYTES {
            return Err(LabError::InvalidConfig(
                "root reservation must be within 1..=root limit".into(),
            ));
        }
        let mut state = self
            .reservations
            .lock()
            .map_err(|_| LabError::Internal("root reservation state is poisoned".into()))?;
        let reserved = state.reserved_bytes;
        self.ensure_capacity(&mut state, reserved, bytes)?;
        state.reserved_bytes = state
            .reserved_bytes
            .checked_add(bytes)
            .ok_or_else(|| LabError::ResourceLimit("root reservation overflow".into()))?;
        Ok(RootReservation {
            reservations: Arc::clone(&self.reservations),
            bytes,
        })
    }

    pub(super) fn admit(&self, bytes: u64) -> Result<(), LabError> {
        let mut state = self
            .reservations
            .lock()
            .map_err(|_| LabError::Internal("root reservation state is poisoned".into()))?;
        let reserved = state.reserved_bytes;
        self.ensure_capacity(&mut state, reserved, bytes)
    }

    pub(super) fn record_raw_publication(&self, additional: u64) {
        if let Ok(mut state) = self.reservations.lock()
            && let Some(cached) = &mut state.cached_raw_bytes
        {
            *cached = cached.saturating_add(additional);
        }
    }

    pub(super) fn invalidate_raw_cache(&self) {
        if let Ok(mut state) = self.reservations.lock() {
            state.cached_raw_bytes = None;
        }
    }

    pub(super) fn raw_directory_size(&self) -> Result<u64, LabError> {
        let mut state = self
            .reservations
            .lock()
            .map_err(|_| LabError::Internal("root reservation state is poisoned".into()))?;
        self.raw_directory_size_locked(&mut state)
    }

    fn raw_directory_size_locked(&self, state: &mut ReservationState) -> Result<u64, LabError> {
        let raw_path = self.root.join(RAW_DIR);
        if !raw_path
            .try_exists()
            .map_err(io_error("inspect raw storage directory"))?
        {
            state.cached_raw_bytes = Some(0);
            return Ok(0);
        }
        reject_symlink(&raw_path)?;
        if let Some(bytes) = state.cached_raw_bytes {
            return Ok(bytes);
        }
        let bytes = directory_size(&raw_path)?;
        state.cached_raw_bytes = Some(bytes);
        Ok(bytes)
    }

    fn root_directory_size_locked(&self, state: &mut ReservationState) -> Result<u64, LabError> {
        let mut total = 0_u64;
        for entry in fs::read_dir(&self.root).map_err(io_error("scan data root"))? {
            let entry = entry.map_err(io_error("scan data root entry"))?;
            let file_type = entry
                .file_type()
                .map_err(io_error("inspect data root type"))?;
            if file_type.is_symlink() {
                return Err(LabError::InvalidConfig(
                    "symlink inside data root is not allowed".into(),
                ));
            }
            if file_type.is_dir() {
                let bytes = if entry.file_name() == std::ffi::OsStr::new(RAW_DIR) {
                    self.raw_directory_size_locked(state)?
                } else {
                    directory_size(&entry.path())?
                };
                total = total.saturating_add(bytes);
            } else {
                let metadata = entry
                    .metadata()
                    .map_err(io_error("inspect data root entry"))?;
                total = total.saturating_add(metadata.len());
            }
        }
        Ok(total)
    }

    fn ensure_capacity(
        &self,
        state: &mut ReservationState,
        reserved: u64,
        requested: u64,
    ) -> Result<(), LabError> {
        let actual = self.root_directory_size_locked(state)?;
        let database_bytes = file_size(&self.root.join(DATABASE_FILE))?;
        let wal_bytes = file_size(&self.root.join(format!("{DATABASE_FILE}-wal")))?;
        let database_headroom = MAX_DATABASE_BYTES.saturating_sub(database_bytes);
        let wal_headroom = DATABASE_WAL_HEADROOM_BYTES.saturating_sub(wal_bytes);
        let admitted = actual
            .checked_add(database_headroom)
            .and_then(|value| value.checked_add(wal_headroom))
            .and_then(|value| value.checked_add(reserved))
            .and_then(|value| value.checked_add(requested))
            .ok_or_else(|| {
                LabError::ResourceLimit("data root capacity arithmetic overflow".into())
            })?;
        if admitted > MAX_DATA_ROOT_BYTES {
            return Err(LabError::ResourceLimit(format!(
                "data root admission would exceed {MAX_DATA_ROOT_BYTES} bytes"
            )));
        }
        Ok(())
    }
}

impl Store {
    /// Reserve worst-case bytes for an out-of-owner export until its files are catalogued.
    ///
    /// The returned guard is `Send`; dropping it releases the in-process reservation.
    ///
    /// # Errors
    /// Rejects zero/oversized reservations, poisoned state, or root-capacity excess.
    pub fn reserve_root_bytes(&self, bytes: u64) -> Result<RootReservation, LabError> {
        self.raw.capacity.reserve(bytes)
    }

    /// Categorized storage accounting for status surfaces.
    ///
    /// SQLite numbers come from the live connection pragmas (allocated =
    /// `page_count * page_size`, reusable = `freelist * page_size`); WAL, raw,
    /// sealed ledgers and exports are separate on-disk observations.
    ///
    /// # Errors
    /// Reports SQLite or filesystem read failures.
    pub fn storage_accounting(&self) -> Result<serde_json::Value, LabError> {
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
        let allocated = page_count.saturating_mul(page_size);
        let reusable = freelist.saturating_mul(page_size);
        let directory = |relative: &str| -> Result<u64, LabError> {
            let path = self.raw.root.join(relative);
            if path
                .try_exists()
                .map_err(io_error("inspect storage directory"))?
            {
                directory_size(&path)
            } else {
                Ok(0)
            }
        };
        let to_i64 = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
        let wal_bytes = to_i64(self.wal_file_bytes()?);
        let raw_bytes = to_i64(self.raw.capacity.raw_directory_size()?);
        let sealed_bytes = to_i64(directory("ledgers")?);
        let exports_bytes = to_i64(directory("exports")?);
        Ok(serde_json::json!({
            "sqlite": {
                "allocated_bytes": allocated,
                "live_bytes": allocated.saturating_sub(reusable),
                "reusable_bytes": reusable,
                "wal_bytes": wal_bytes,
                "limit_bytes": MAX_DATABASE_BYTES,
            },
            "raw_bytes": raw_bytes,
            "sealed_ledger_bytes": sealed_bytes,
            "exports_bytes": exports_bytes,
            "total_managed_bytes": allocated
                .saturating_add(wal_bytes)
                .saturating_add(raw_bytes)
                .saturating_add(sealed_bytes)
                .saturating_add(exports_bytes),
        }))
    }

    /// Refuse mutating submissions under hard SQLite storage pressure.
    ///
    /// Cheap by design: two PRAGMAs and one WAL file stat — never a
    /// directory scan. Soft pressure passes and is only logged.
    /// # Errors
    /// Returns [`LabError::StoragePressure`] with a stable sub-reason.
    pub fn enforce_storage_pressure(&self) -> Result<(), LabError> {
        let page_size: i64 = self
            .connection
            .pragma_query_value(None, "page_size", |row| row.get(0))
            .map_err(sql_error)?;
        let page_count: i64 = self
            .connection
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .map_err(sql_error)?;
        let allocated = u64::try_from(page_count.saturating_mul(page_size)).unwrap_or(u64::MAX);
        classify_storage_pressure(allocated, self.wal_file_bytes()?, MAX_DATABASE_BYTES)
    }

    /// Refuse backtest submissions whose estimated SQLite row footprint exceeds
    /// the remaining live-page headroom (`limit - live_pages - headroom`).
    ///
    /// # Errors
    /// Returns [`LabError::StoragePressure`] when the estimated run footprint
    /// cannot fit within remaining database capacity.
    pub fn enforce_backtest_storage_headroom(&self, estimated_bytes: u64) -> Result<(), LabError> {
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
        let max_page_count: i64 = self
            .connection
            .pragma_query_value(None, "max_page_count", |row| row.get(0))
            .map_err(sql_error)?;
        let used_pages = page_count.saturating_sub(freelist).max(0);
        let live_page_bytes =
            u64::try_from(used_pages.saturating_mul(page_size)).unwrap_or(u64::MAX);
        let limit_bytes = u64::try_from(max_page_count.max(0).saturating_mul(page_size))
            .unwrap_or(MAX_DATABASE_BYTES)
            .min(MAX_DATABASE_BYTES);
        classify_backtest_storage_budget(live_page_bytes, limit_bytes, estimated_bytes)
    }

    /// Current size of the SQLite WAL file; an absent WAL is zero bytes.
    fn wal_file_bytes(&self) -> Result<u64, LabError> {
        let wal_path = self.raw.root.join(format!("{DATABASE_FILE}-wal"));
        if wal_path
            .try_exists()
            .map_err(io_error("inspect SQLite WAL"))?
        {
            file_size(&wal_path)
        } else {
            Ok(0)
        }
    }

    /// Return current SQLite `(page_count, live_pages)` for capacity tests.
    /// # Errors
    /// Reports SQLite PRAGMA failure.
    #[cfg(any(test, feature = "test-support"))]
    pub fn page_counts_for_test(&self) -> Result<(u64, u64), LabError> {
        let page_count: i64 = self
            .connection
            .pragma_query_value(None, "page_count", |row| row.get(0))
            .map_err(sql_error)?;
        let freelist: i64 = self
            .connection
            .pragma_query_value(None, "freelist_count", |row| row.get(0))
            .map_err(sql_error)?;
        let total = u64::try_from(page_count.max(0)).unwrap_or(0);
        let live = u64::try_from(page_count.saturating_sub(freelist).max(0)).unwrap_or(0);
        Ok((total, live))
    }

    /// Configure `PRAGMA max_page_count` on this connection for capacity tests.
    /// # Errors
    /// Reports SQLite PRAGMA failure.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_max_page_count_for_test(&self, max_pages: u64) -> Result<u64, LabError> {
        let applied: i64 = self
            .connection
            .query_row(&format!("PRAGMA max_page_count={max_pages}"), [], |row| {
                row.get(0)
            })
            .map_err(sql_error)?;
        Ok(u64::try_from(applied.max(0)).unwrap_or(0))
    }

    /// Count rows in `jobs` and `runs` to verify refused submissions leave no rows.
    /// # Errors
    /// Reports SQLite query failure.
    #[cfg(any(test, feature = "test-support"))]
    pub fn count_jobs_and_runs_for_test(&self) -> Result<(u64, u64), LabError> {
        let jobs: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))
            .map_err(sql_error)?;
        let runs: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM runs", [], |row| row.get(0))
            .map_err(sql_error)?;
        Ok((
            u64::try_from(jobs.max(0)).unwrap_or(0),
            u64::try_from(runs.max(0)).unwrap_or(0),
        ))
    }
}

/// Classify SQLite storage pressure from measured byte counts.
///
/// Refusals carry stable sub-reasons (`DB_STORAGE_PRESSURE` /
/// `WAL_STORAGE_PRESSURE`); the soft band is allowed and only reported.
///
/// # Errors
/// Returns [`LabError::StoragePressure`] in the hard and WAL bands and
/// [`LabError::DataCorrupt`] for a zero limit.
pub fn classify_storage_pressure(
    allocated_bytes: u64,
    wal_bytes: u64,
    limit_bytes: u64,
) -> Result<(), LabError> {
    if limit_bytes == 0 {
        return Err(LabError::DataCorrupt(
            "sqlite byte limit must be positive".into(),
        ));
    }
    if wal_bytes > WAL_PRESSURE_BYTES {
        return Err(LabError::StoragePressure(format!(
            "WAL_STORAGE_PRESSURE: wal_bytes={wal_bytes} limit={WAL_PRESSURE_BYTES} remedy=run storage_maintenance action=checkpoint mode=TRUNCATE (backcraft call storage_maintenance on the server's machine or from the desktop app)"
        )));
    }
    let effective = allocated_bytes.saturating_add(wal_bytes);
    let percent = effective.saturating_mul(100) / limit_bytes;
    if percent >= DB_HARD_PRESSURE_PERCENT {
        return Err(LabError::StoragePressure(format!(
            "DB_STORAGE_PRESSURE: effective_bytes={effective} (main={allocated_bytes} wal={wal_bytes}) limit={limit_bytes} utilization={percent}% remedy=storage_maintenance action=compact or explicit hard-delete of finished resources (backcraft call storage_maintenance / resource_delete_preview on the server's machine or from the desktop app)"
        )));
    }
    if percent >= DB_SOFT_PRESSURE_PERCENT {
        tracing::warn!(
            target: crate::storage::log_target::STORAGE,
            event = "db_storage_pressure_soft",
            effective_bytes = effective,
            limit_bytes = limit_bytes,
            utilization_percent = percent,
            remedy = "plan storage_maintenance action=compact (backcraft call storage_maintenance)"
        );
    }
    Ok(())
}

/// Refuse a backtest whose estimated SQLite write budget (`bars * policies * 12 KiB`)
/// exceeds remaining headroom (`limit_bytes - live_page_bytes - reserve_bytes`).
///
/// # Errors
/// Returns [`LabError::StoragePressure`] when `estimated_bytes` exceeds remaining headroom,
/// or [`LabError::DataCorrupt`] for a zero limit.
pub fn classify_backtest_storage_budget(
    live_page_bytes: u64,
    limit_bytes: u64,
    estimated_bytes: u64,
) -> Result<(), LabError> {
    if limit_bytes == 0 {
        return Err(LabError::DataCorrupt(
            "sqlite byte limit must be positive".into(),
        ));
    }
    let hard_ceiling = limit_bytes.saturating_mul(DB_HARD_PRESSURE_PERCENT) / 100;
    let headroom_bytes = limit_bytes.saturating_sub(hard_ceiling);
    let remaining_bytes = limit_bytes
        .saturating_sub(live_page_bytes)
        .saturating_sub(headroom_bytes);
    if estimated_bytes > remaining_bytes {
        return Err(LabError::StoragePressure(format!(
            "DB_STORAGE_PRESSURE: estimated_backtest_bytes={estimated_bytes} exceeds remaining_bytes={remaining_bytes} (limit={limit_bytes} live_page_bytes={live_page_bytes} headroom_bytes={headroom_bytes}) remedy=storage_maintenance action=compact or explicit hard-delete of finished resources (backcraft call storage_maintenance / resource_delete_preview on the server's machine or from the desktop app)"
        )));
    }
    Ok(())
}
