//! Backup, restore and immutable backup verification of the whole data root:
//! SQLite online backup, raw objects, run artifacts and sealed ledgers.

use super::super::capacity::RootCapacity;
use super::super::codec::{io_error, json_error, sql_error};
use super::super::fs_guard::{
    copy_file_synced, copy_tree, create_directory, directory_size, ensure_root, file_size,
    reject_symlink, reject_symlink_chain, sync_directory, validate_relative_path, write_synced,
};
use super::super::market::raw_object::RawObjectStore;
use super::super::{
    DATABASE_FILE, MAX_DATA_ROOT_BYTES, MAX_DATABASE_BYTES, OWNER_LOCK_FILE, RAW_DIR, Store,
    TEMP_SEQUENCE,
};
use backcraft_contracts::{
    ContentHash, DatasetId, LabError, RawObjectId, RawObjectRef, dataset_digests, dataset_id,
};
use rusqlite::{Connection, MAIN_DB, OptionalExtension, backup::NO_PROGRESS};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy)]
enum RestoreRootPolicy {
    #[cfg(test)]
    StrictEmpty,
    HeldOwnerLock,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupManifest {
    schema_version: i64,
    raw_objects: Vec<BackupRaw>,
    artifacts: Vec<BackupArtifact>,
    datasets: Vec<BackupDataset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupRaw {
    id: String,
    relative_path: String,
    raw_sha256: String,
    compressed_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupDataset {
    id: String,
    semantic_digest: String,
    provenance_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupArtifact {
    id: String,
    relative_path: String,
    bytes: u64,
    sha256: String,
}

impl Store {
    /// Write one verifiable online backup of this store into a new directory.
    ///
    /// # Errors
    /// Reports filesystem, SQLite, or verification failures.
    pub fn backup(&self, destination: impl AsRef<Path>) -> Result<(), LabError> {
        let destination = destination.as_ref();
        if destination.exists() {
            return Err(LabError::Conflict(
                "backup destination already exists".into(),
            ));
        }
        let parent = destination
            .parent()
            .ok_or_else(|| LabError::InvalidConfig("backup destination needs a parent".into()))?;
        create_directory(parent)?;
        reject_symlink(parent)?;
        let temporary = parent.join(format!(
            ".backup-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&temporary).map_err(io_error("create backup temporary directory"))?;
        let result = (|| {
            self.connection
                .backup(MAIN_DB, temporary.join(DATABASE_FILE), NO_PROGRESS)
                .map_err(sql_error)?;
            let manifest = self.backup_manifest()?;
            if !manifest.raw_objects.is_empty() {
                let mut select_raw = self
                    .connection
                    .prepare("SELECT object_json FROM raw_objects WHERE id=?1")
                    .map_err(sql_error)?;
                for raw in &manifest.raw_objects {
                    let object: RawObjectRef = select_raw
                        .query_row([&raw.id], |row| row.get::<_, String>(0))
                        .map_err(sql_error)
                        .and_then(|json| serde_json::from_str(&json).map_err(json_error))?;
                    self.raw.verify(&object)?;
                    copy_tree(
                        &self.raw.root.join(&object.relative_path),
                        &temporary.join(&object.relative_path),
                    )?;
                }
            }
            for artifact in &manifest.artifacts {
                validate_relative_path(&artifact.relative_path)?;
                let source = self.raw.root.join(&artifact.relative_path);
                reject_symlink_chain(&self.raw.root, &source)?;
                copy_file_synced(&source, &temporary.join(&artifact.relative_path))?;
            }
            // Sealed ledger chunks are part of the durable run payload.
            let ledgers_dir = self.raw.root.join("ledgers");
            if ledgers_dir.exists() {
                copy_tree(&ledgers_dir, &temporary.join("ledgers"))?;
            }
            write_synced(
                &temporary.join("backup-manifest.json"),
                &serde_json::to_vec_pretty(&manifest).map_err(json_error)?,
            )?;
            sync_directory(&temporary)?;
            fs::rename(&temporary, destination).map_err(io_error("publish backup"))?;
            sync_directory(parent)
        })();
        if result.is_err() && temporary.exists() {
            let _ignored = fs::remove_dir_all(&temporary);
        }
        result
    }

    /// Restore a verified backup into a new, empty data root.
    ///
    /// # Errors
    /// Rejects nonempty/unsafe roots, corrupt manifests or hashes, and failed copy/SQLite work.
    #[cfg(test)]
    pub fn restore(backup: impl AsRef<Path>, new_root: impl AsRef<Path>) -> Result<Self, LabError> {
        Self::restore_impl(
            backup.as_ref(),
            new_root.as_ref(),
            RestoreRootPolicy::StrictEmpty,
        )
    }

    /// Restore while the caller holds the root's exclusive `.lab-owner.lock`.
    ///
    /// The root must contain exactly that regular lock file and nothing else.
    /// The caller retains lock ownership across this call and the returned Store.
    ///
    /// # Errors
    /// Rejects missing/unsafe lock ownership, other root entries, corrupt backup data,
    /// failed independent run verification, or filesystem/SQLite failure.
    pub(crate) fn restore_locked(
        backup: impl AsRef<Path>,
        new_root: impl AsRef<Path>,
    ) -> Result<Self, LabError> {
        Self::restore_impl(
            backup.as_ref(),
            new_root.as_ref(),
            RestoreRootPolicy::HeldOwnerLock,
        )
    }

    fn restore_impl(
        backup: &Path,
        new_root: &Path,
        root_policy: RestoreRootPolicy,
    ) -> Result<Self, LabError> {
        reject_backup_symlink(backup)?;
        validate_restore_root(new_root, root_policy)?;
        ensure_root(new_root)?;
        reject_backup_symlink(&backup.join("backup-manifest.json"))?;
        reject_backup_symlink(&backup.join(DATABASE_FILE))?;
        let manifest: BackupManifest = serde_json::from_slice(
            &fs::read(backup.join("backup-manifest.json"))
                .map_err(io_error("read backup manifest"))?,
        )
        .map_err(json_error)?;
        copy_file_synced(&backup.join(DATABASE_FILE), &new_root.join(DATABASE_FILE))?;
        for raw in &manifest.raw_objects {
            validate_backup_raw(raw)?;
            reject_symlink_chain(backup, &backup.join(&raw.relative_path))?;
            copy_tree(
                &backup.join(&raw.relative_path),
                &new_root.join(&raw.relative_path),
            )?;
        }
        for artifact in &manifest.artifacts {
            validate_relative_path(&artifact.relative_path)?;
            let source = backup.join(&artifact.relative_path);
            reject_symlink_chain(backup, &source)?;
            copy_file_synced(&source, &new_root.join(&artifact.relative_path))?;
        }
        // Sealed ledger chunks ride along with the backup when present.
        let backup_ledgers = backup.join("ledgers");
        if backup_ledgers.exists() {
            copy_tree(&backup_ledgers, &new_root.join("ledgers"))?;
        }
        sync_directory(new_root)?;
        let store = Self::open(new_root)?;
        store.verify_backup_contents(&manifest)?;
        Ok(store)
    }

    fn verify_backup_contents(&self, manifest: &BackupManifest) -> Result<(), LabError> {
        self.verify_database_integrity()?;
        let restored = self.backup_manifest()?;
        if serde_json::to_vec(manifest).map_err(json_error)?
            != serde_json::to_vec(&restored).map_err(json_error)?
        {
            return Err(LabError::DataCorrupt(
                "restored backup manifest does not match".into(),
            ));
        }
        if !manifest.raw_objects.is_empty() {
            let mut select_raw = self
                .connection
                .prepare("SELECT object_json FROM raw_objects WHERE id=?1")
                .map_err(sql_error)?;
            for raw in &manifest.raw_objects {
                validate_backup_raw(raw)?;
                let object_json: String = select_raw
                    .query_row([&raw.id], |row| row.get(0))
                    .map_err(sql_error)?;
                self.raw
                    .verify(&serde_json::from_str(&object_json).map_err(json_error)?)?;
            }
        }
        for artifact in &manifest.artifacts {
            validate_relative_path(&artifact.relative_path)?;
            reject_symlink_chain(&self.raw.root, &self.raw.root.join(&artifact.relative_path))?;
            let bytes = fs::read(self.raw.root.join(&artifact.relative_path))
                .map_err(io_error("read restored artifact"))?;
            if bytes.len() as u64 != artifact.bytes
                || ContentHash::of_bytes(&bytes).as_str() != artifact.sha256
            {
                return Err(LabError::DataCorrupt(format!(
                    "restored artifact hash mismatch: {}",
                    artifact.id
                )));
            }
        }
        for dataset in &manifest.datasets {
            let id = DatasetId::new(dataset.id.clone())?;
            let snapshot = self.load_dataset(&id)?.ok_or_else(|| {
                LabError::DataCorrupt(format!("restored dataset is missing: {id}"))
            })?;
            let digests = dataset_digests(&snapshot)?;
            if digests.semantic.as_str() != dataset.semantic_digest
                || digests.provenance.as_str() != dataset.provenance_digest
                || snapshot.manifest.id != dataset_id(&digests)
            {
                return Err(LabError::DataCorrupt(format!(
                    "restored dataset digest mismatch: {id}"
                )));
            }
        }
        self.verify_restored_runs()?;
        Ok(())
    }

    /// Verify an immutable backup without opening a writable Store or changing it.
    /// # Errors
    /// Rejects unsafe paths, oversized/incomplete snapshots and integrity failures.
    pub(super) fn verify_backup_directory(
        backup: &Path,
    ) -> Result<(ContentHash, ContentHash, u64), LabError> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        const HEX: &[u8; 16] = b"0123456789ABCDEF";

        reject_backup_symlink(backup)?;
        let manifest_path = backup.join("backup-manifest.json");
        let database_path = backup.join(DATABASE_FILE);
        reject_backup_symlink(&manifest_path)?;
        reject_backup_symlink(&database_path)?;
        if file_size(&manifest_path)? > 16 * 1024 * 1024
            || file_size(&database_path)? > MAX_DATABASE_BYTES
        {
            return Err(LabError::ResourceLimit(
                "backup verification input exceeds bounds".into(),
            ));
        }
        let bytes = directory_size(backup)?;
        if bytes > MAX_DATA_ROOT_BYTES {
            return Err(LabError::ResourceLimit(
                "backup exceeds the source root bound".into(),
            ));
        }
        let encoded = fs::read(&manifest_path).map_err(io_error("read backup manifest"))?;
        let manifest: BackupManifest = serde_json::from_slice(&encoded).map_err(json_error)?;
        // Online Backup API publishes a self-contained immutable snapshot. The URI
        // mode prevents even read-only WAL connections from creating -shm files.
        let mut uri = String::from("file:");
        for byte in database_path.as_os_str().as_encoded_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-._~".contains(byte) {
                uri.push(char::from(*byte));
            } else {
                uri.push('%');
                uri.push(char::from(HEX[usize::from(*byte >> 4)]));
                uri.push(char::from(HEX[usize::from(*byte & 15)]));
            }
        }
        uri.push_str("?immutable=1");
        let connection = Connection::open_with_flags(
            &uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(sql_error)?;
        let verified = Self {
            connection,
            raw: RawObjectStore {
                root: backup.to_path_buf(),
                capacity: RootCapacity::new(backup.to_path_buf()),
            },
            active_job_input_holds: std::collections::HashMap::new(),
            cached_plan_batch_bounds: None,
        };
        verified.verify_backup_contents(&manifest)?;
        let mut file =
            fs::File::open(&database_path).map_err(io_error("read verified backup database"))?;
        let mut digest = Sha256::new();
        let mut buffer = [0_u8; 8_192];
        loop {
            let count = file
                .read(&mut buffer)
                .map_err(io_error("hash verified backup database"))?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        let database_digest = ContentHash::try_from(format!("{:x}", digest.finalize()))?;
        let manifest_digest = ContentHash::of_value(&manifest)?;
        let source_identity = ContentHash::of_value(&(&manifest_digest, &database_digest))?;
        Ok((manifest_digest, source_identity, bytes))
    }

    fn verify_restored_runs(&self) -> Result<(), LabError> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM runs WHERE semantic_digest IS NOT NULL ORDER BY id")
            .map_err(sql_error)?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        drop(statement);
        for id in ids {
            let run_id = backcraft_contracts::RunId::new(id)?;
            let bundle = self.load_run_bundle(&run_id)?.ok_or_else(|| {
                LabError::DataCorrupt(format!("restored finalized run is missing: {run_id}"))
            })?;
            if backcraft_reporting::reporting::semantic_digest(&bundle)? != bundle.semantic_digest {
                return Err(LabError::DataCorrupt(format!(
                    "restored run semantic digest mismatch: {run_id}"
                )));
            }
            let report = backcraft_reporting::reporting::verify_run(&bundle);
            if report.status != backcraft_contracts::ValidationStatus::Pass {
                return Err(LabError::DataCorrupt(format!(
                    "restored run independent verification failed: {run_id}: {}",
                    report.findings.join("; ")
                )));
            }
        }
        Ok(())
    }

    fn backup_manifest(&self) -> Result<BackupManifest, LabError> {
        let schema_version = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(version),0) FROM schema_migrations",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let raw_objects = query_backup_raw(&self.connection)?;
        let artifacts = query_backup_artifacts(&self.connection)?;
        let datasets = query_backup_datasets(&self.connection)?;
        Ok(BackupManifest {
            schema_version,
            raw_objects,
            artifacts,
            datasets,
        })
    }

    fn verify_database_integrity(&self) -> Result<(), LabError> {
        let integrity: String = self
            .connection
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .map_err(sql_error)?;
        if integrity != "ok" {
            return Err(LabError::DataCorrupt(format!(
                "sqlite integrity check failed: {integrity}"
            )));
        }
        let foreign_key_failure = self
            .connection
            .query_row("PRAGMA foreign_key_check", [], |_| Ok(()))
            .optional()
            .map_err(sql_error)?;
        if foreign_key_failure.is_some() {
            return Err(LabError::DataCorrupt(
                "sqlite foreign key check failed".into(),
            ));
        }
        Ok(())
    }
}
fn query_backup_raw(connection: &Connection) -> Result<Vec<BackupRaw>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT id,relative_path,raw_sha256,compressed_sha256 FROM raw_objects ORDER BY id",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok(BackupRaw {
                id: row.get(0)?,
                relative_path: row.get(1)?,
                raw_sha256: row.get(2)?,
                compressed_sha256: row.get(3)?,
            })
        })
        .map_err(sql_error)?;
    rows.map(|row| row.map_err(sql_error)).collect()
}

fn query_backup_datasets(connection: &Connection) -> Result<Vec<BackupDataset>, LabError> {
    let mut statement = connection
        .prepare("SELECT id,semantic_digest,provenance_digest FROM datasets ORDER BY id")
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok(BackupDataset {
                id: row.get(0)?,
                semantic_digest: row.get(1)?,
                provenance_digest: row.get(2)?,
            })
        })
        .map_err(sql_error)?;
    rows.map(|row| row.map_err(sql_error)).collect()
}

fn query_backup_artifacts(connection: &Connection) -> Result<Vec<BackupArtifact>, LabError> {
    let mut statement = connection
        .prepare("SELECT id,relative_path,bytes,sha256 FROM run_artifacts ORDER BY id")
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(sql_error)?;
    rows.map(|row| {
        let (id, relative_path, bytes, sha256) = row.map_err(sql_error)?;
        Ok(BackupArtifact {
            id,
            relative_path,
            bytes: u64::try_from(bytes)
                .map_err(|_| LabError::DataCorrupt("negative artifact byte count".into()))?,
            sha256,
        })
    })
    .collect()
}

fn validate_backup_raw(raw: &BackupRaw) -> Result<(), LabError> {
    validate_relative_path(&raw.relative_path)?;
    let id = RawObjectId::new(raw.id.clone())?;
    let raw_hash = ContentHash::try_from(raw.raw_sha256.clone())?;
    let _compressed_hash = ContentHash::try_from(raw.compressed_sha256.clone())?;
    let expected = format!("{RAW_DIR}/{}/{}", &raw_hash.as_str()[..2], id);
    if raw.relative_path != expected {
        return Err(LabError::DataCorrupt(
            "backup raw path does not match its identity".into(),
        ));
    }
    Ok(())
}

fn validate_restore_root(root: &Path, policy: RestoreRootPolicy) -> Result<(), LabError> {
    if !root.exists() {
        return match policy {
            #[cfg(test)]
            RestoreRootPolicy::StrictEmpty => Ok(()),
            RestoreRootPolicy::HeldOwnerLock => Err(LabError::Conflict(
                "locked restore root does not exist".into(),
            )),
        };
    }
    reject_symlink(root)?;
    let entries = fs::read_dir(root)
        .map_err(io_error("inspect restore root"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_error("inspect restore root entry"))?;
    match policy {
        #[cfg(test)]
        RestoreRootPolicy::StrictEmpty if entries.is_empty() => Ok(()),
        #[cfg(test)]
        RestoreRootPolicy::StrictEmpty => Err(LabError::Conflict(
            "restore root must be new or empty".into(),
        )),
        RestoreRootPolicy::HeldOwnerLock if entries.len() == 1 => {
            let entry = &entries[0];
            if entry.file_name() != std::ffi::OsStr::new(OWNER_LOCK_FILE) {
                return Err(LabError::Conflict(
                    "locked restore root contains an unexpected entry".into(),
                ));
            }
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(io_error("inspect restore owner lock"))?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(LabError::Conflict(
                    "restore owner lock must be a regular file".into(),
                ));
            }
            Ok(())
        }
        RestoreRootPolicy::HeldOwnerLock => Err(LabError::Conflict(
            "locked restore root must contain only .lab-owner.lock".into(),
        )),
    }
}

/// Like `reject_symlink`, but a missing backup entry is a typed refusal, not an I/O failure.
fn reject_backup_symlink(path: &Path) -> Result<(), LabError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(LabError::DataCorrupt(
            format!("backup entry is missing: {}", path.display()),
        )),
        _ => reject_symlink(path),
    }
}
