//! Deletion-journal file removal: scope file removal after commit and recovery of
//! file removals a journal row still records after an interruption.

use super::{
    Connection, DeleteScope, JournalFile, JournalFileKind, LabError, OptionalExtension, Path,
    json_error, sql_error,
};
use crate::storage::validate_relative_path;

const RAW_PREFIX: &str = "raw/";
const EXPORT_PREFIX: &str = "exports/";
const LEDGER_PREFIX: &str = "ledgers/";

pub(super) fn remove_scope_files(
    root: &Path,
    scope: &DeleteScope,
) -> Result<(usize, u64), LabError> {
    let mut count = 0_usize;
    let mut bytes = 0_u64;
    for file in &scope.raw_files {
        remove_journal_file(
            root,
            &JournalFile {
                kind: JournalFileKind::RawDir,
                path: file.relative_path.clone(),
                bytes: file.bytes,
            },
        )?;
        count += 1;
        bytes += file.bytes;
    }
    for file in &scope.artifact_files {
        remove_journal_file(
            root,
            &JournalFile {
                kind: JournalFileKind::ExportFile,
                path: file.relative_path.clone(),
                bytes: file.bytes,
            },
        )?;
        count += 1;
        bytes += file.bytes;
    }
    for file in &scope.ledger_files {
        remove_journal_file(
            root,
            &JournalFile {
                kind: JournalFileKind::LedgerFile,
                path: file.relative_path.clone(),
                bytes: file.bytes,
            },
        )?;
        count += 1;
        bytes += file.bytes;
    }
    for file in &scope.backup_files {
        remove_journal_file(
            root,
            &JournalFile {
                kind: JournalFileKind::ManagedBackup,
                path: file.relative_path.clone(),
                bytes: file.bytes,
            },
        )?;
        count += 1;
        bytes += file.bytes;
    }
    Ok((count, bytes))
}

/// Free-function recovery used by `Store::open` before the owner is composed.
///
/// # Errors
/// Returns an error when journal rows cannot be read or recorded files cannot
/// be removed.
pub(in crate::storage) fn recover_pending_file_removals(
    connection: &mut Connection,
    root: &Path,
) -> Result<(), LabError> {
    let rows = pending_journal_rows(connection)?;
    if rows.is_empty() {
        return Ok(());
    }
    let transaction = connection.transaction().map_err(sql_error)?;
    for (id, files_json) in &rows {
        remove_journal_files(root, files_json)?;
        transaction
            .execute("DELETE FROM deletion_journal WHERE id=?1", [id])
            .map_err(sql_error)?;
    }
    transaction.commit().map_err(sql_error)
}

pub(super) fn pending_journal_rows(
    connection: &Connection,
) -> Result<Vec<(i64, String)>, LabError> {
    let exists = connection
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='deletion_journal'",
            [],
            |_| Ok(()),
        )
        .optional()
        .map_err(sql_error)?;
    if exists.is_none() {
        return Ok(Vec::new());
    }
    let mut statement = connection
        .prepare("SELECT id,pending_files_json FROM deletion_journal ORDER BY id")
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    Ok(rows)
}

pub(super) fn remove_journal_files(root: &Path, files_json: &str) -> Result<(), LabError> {
    let files: Vec<JournalFile> = serde_json::from_str(files_json).map_err(json_error)?;
    for file in &files {
        remove_journal_file(root, file)?;
    }
    Ok(())
}

fn remove_journal_file(root: &Path, file: &JournalFile) -> Result<(), LabError> {
    validate_relative_path(&file.path)?;
    let inside_root = match file.kind {
        JournalFileKind::RawDir => file.path.starts_with(RAW_PREFIX),
        JournalFileKind::ExportFile => file.path.starts_with(EXPORT_PREFIX),
        JournalFileKind::LedgerFile => file.path.starts_with(LEDGER_PREFIX),
        JournalFileKind::ManagedBackup => {
            backcraft_contracts::BackupId::new(file.path.clone()).is_ok()
        }
    };
    if !inside_root {
        return Err(LabError::DataCorrupt(
            "deletion journal names a file outside the server-owned store".into(),
        ));
    }
    let owner_root = if file.kind == JournalFileKind::ManagedBackup {
        crate::storage::maintenance::maintenance_store::managed_backup_root(root)?
    } else {
        root.to_path_buf()
    };
    let path = owner_root.join(&file.path);
    if file.kind == JournalFileKind::ManagedBackup
        && !owner_root
            .try_exists()
            .map_err(crate::storage::io_error("inspect managed backup root"))?
    {
        return Ok(());
    }
    crate::storage::reject_symlink_chain(&owner_root, &path)?;
    match file.kind {
        JournalFileKind::RawDir => {
            if path.exists() {
                std::fs::remove_dir_all(&path)
                    .map_err(crate::storage::io_error("remove raw object dir"))?;
            }
        }
        JournalFileKind::LedgerFile => {
            if path.is_file() {
                std::fs::remove_file(&path)
                    .map_err(crate::storage::io_error("remove ledger chunk"))?;
                let mut parent = path.parent();
                while let Some(directory) = parent {
                    if directory == root.join(LEDGER_PREFIX.trim_end_matches('/'))
                        || directory == root
                        || !directory.is_dir()
                    {
                        break;
                    }
                    if std::fs::remove_dir(directory).is_err() {
                        break;
                    }
                    parent = directory.parent();
                }
            }
        }
        JournalFileKind::ExportFile => {
            if path.is_file() {
                std::fs::remove_file(&path)
                    .map_err(crate::storage::io_error("remove export file"))?;
                // Remove emptied export directories up to the exports root.
                let mut parent = path.parent();
                while let Some(directory) = parent {
                    if directory == root.join(EXPORT_PREFIX.trim_end_matches('/'))
                        || directory == root
                        || !directory.is_dir()
                    {
                        break;
                    }
                    if std::fs::remove_dir(directory).is_err() {
                        break;
                    }
                    parent = directory.parent();
                }
            }
        }
        JournalFileKind::ManagedBackup => {
            if path.exists() {
                std::fs::remove_dir_all(&path)
                    .map_err(crate::storage::io_error("remove managed backup directory"))?;
            }
        }
    }
    Ok(())
}
