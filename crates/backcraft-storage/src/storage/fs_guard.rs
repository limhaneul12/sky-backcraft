//! Filesystem guards and durable-write primitives for the data root: symlink
//! refusal, relative-path validation, size accounting, synced copies and writes.

use super::codec::io_error;
use backcraft_contracts::LabError;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path};

pub(super) fn ensure_root(root: &Path) -> Result<(), LabError> {
    if root.as_os_str().is_empty() {
        return Err(LabError::InvalidConfig(
            "data root must not be empty".into(),
        ));
    }
    create_directory(root)?;
    reject_symlink(root)
}

pub(super) fn create_directory(path: &Path) -> Result<(), LabError> {
    fs::create_dir_all(path).map_err(io_error("create directory"))
}

pub(super) fn reject_symlink(path: &Path) -> Result<(), LabError> {
    let metadata = fs::symlink_metadata(path).map_err(io_error("inspect path"))?;
    if metadata.file_type().is_symlink() {
        Err(LabError::InvalidConfig(format!(
            "symlink path is not allowed: {}",
            path.display()
        )))
    } else {
        Ok(())
    }
}

pub(super) fn reject_symlink_chain(root: &Path, path: &Path) -> Result<(), LabError> {
    reject_symlink_chain_with(root, path, |error| io_error("inspect path")(error))
}

pub(super) fn reject_symlink_chain_with(
    root: &Path,
    path: &Path,
    mut map_error: impl FnMut(std::io::Error) -> LabError,
) -> Result<(), LabError> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| LabError::InvalidConfig("path escapes data root".into()))?;
    reject_symlink(root)?;
    let mut cursor = root.to_path_buf();
    for component in relative.components() {
        cursor.push(component);
        if cursor.exists() {
            let metadata = fs::symlink_metadata(&cursor).map_err(&mut map_error)?;
            if metadata.file_type().is_symlink() {
                return Err(LabError::InvalidConfig(format!(
                    "symlink path is not allowed: {}",
                    cursor.display()
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_relative_path(path: &str) -> Result<(), LabError> {
    let path = Path::new(path);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(LabError::InvalidConfig(
            "relative object path contains traversal".into(),
        ));
    }
    Ok(())
}

/// Byte size of a directory tree at the moment each entry is read.
///
/// Off-owner writers (ledger seal workers, exports) rename temp files and
/// directories while this walks, so an entry that vanished after being
/// listed counts as zero bytes instead of failing the walk: the result is a
/// point-in-time estimate for statistics and capacity checks. Temp entries
/// are still counted, because their bytes occupy the disk. Any error other
/// than `NotFound` below `root` still fails.
pub(super) fn directory_size(root: &Path) -> Result<u64, LabError> {
    let mut total = 0_u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let entries = match fs::read_dir(&path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && path != root => continue,
            Err(error) => return Err(io_error("scan data root")(error)),
        };
        for entry in entries {
            let entry = entry.map_err(io_error("scan data root entry"))?;
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(io_error("inspect data root type")(error)),
            };
            if file_type.is_symlink() {
                return Err(LabError::InvalidConfig(
                    "symlink inside data root is not allowed".into(),
                ));
            }
            if file_type.is_dir() {
                pending.push(entry.path());
            } else {
                match entry.metadata() {
                    Ok(metadata) => total = total.saturating_add(metadata.len()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(io_error("inspect data root entry")(error)),
                }
            }
        }
    }
    Ok(total)
}

pub(super) fn file_size(path: &Path) -> Result<u64, LabError> {
    if !path.exists() {
        return Ok(0);
    }
    reject_symlink(path)?;
    let metadata = fs::metadata(path).map_err(io_error("inspect capacity file"))?;
    if metadata.is_file() {
        Ok(metadata.len())
    } else {
        Err(LabError::DataCorrupt(format!(
            "capacity path is not a regular file: {}",
            path.display()
        )))
    }
}

/// Copy a durable tree for a backup.
///
/// Entries named `.tmp-*` are in-flight writes (an off-owner ledger seal can
/// be publishing a chunk while the owner takes a backup); they are skipped,
/// because they are never referenced and may be renamed away mid-copy. Every
/// other entry is copied and any error, including a non-temp file vanishing,
/// fails the backup: durable files are only removed by hard delete, which
/// runs on the owner and so cannot overlap a backup.
pub(super) fn copy_tree(source: &Path, destination: &Path) -> Result<(), LabError> {
    reject_symlink(source)?;
    fs::create_dir_all(destination).map_err(io_error("create copied directory"))?;
    for entry in fs::read_dir(source).map_err(io_error("read copied directory"))? {
        let entry = entry.map_err(io_error("read copied entry"))?;
        if entry.file_name().to_string_lossy().starts_with(".tmp-") {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(io_error("inspect copied entry"))?;
        if kind.is_symlink() {
            return Err(LabError::DataCorrupt("symlink in copied tree".into()));
        }
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target).map_err(io_error("copy file"))?;
            File::open(&target)
                .and_then(|file| file.sync_all())
                .map_err(io_error("sync copied file"))?;
        }
    }
    sync_directory(destination)
}

pub(super) fn copy_file_synced(source: &Path, destination: &Path) -> Result<(), LabError> {
    if let Some(parent) = destination.parent() {
        create_directory(parent)?;
    }
    fs::copy(source, destination).map_err(io_error("copy file"))?;
    File::open(destination)
        .and_then(|file| file.sync_all())
        .map_err(io_error("sync copied file"))?;
    if let Some(parent) = destination.parent() {
        sync_directory(parent)?;
    }
    Ok(())
}

pub(super) fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), LabError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io_error("create file"))?;
    file.write_all(bytes).map_err(io_error("write file"))?;
    file.sync_all().map_err(io_error("sync file"))
}

pub(super) fn sync_directory(path: &Path) -> Result<(), LabError> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(io_error("sync directory"))
}
