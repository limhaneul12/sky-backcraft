//! Value and error mapping shared by every store: SQL integer, timestamp and
//! decimal encodings, enum text, and the typed `LabError` mappings for SQLite,
//! JSON and filesystem failures.

use super::MAX_DATABASE_BYTES;
use backcraft_contracts::{LabError, UtcTimestamp};
use serde::Serialize;
use std::io::Write;

pub(super) fn timestamp_ms(value: UtcTimestamp) -> i64 {
    value.0.timestamp_millis()
}

pub(super) fn timestamp_from_ms(value: i64) -> Result<UtcTimestamp, LabError> {
    chrono::DateTime::from_timestamp_millis(value)
        .map(UtcTimestamp)
        .ok_or_else(|| {
            LabError::DataCorrupt(format!("invalid stored UTC millisecond timestamp: {value}"))
        })
}

pub(super) fn canonical_decimal(value: rust_decimal::Decimal) -> String {
    value.normalize().to_string()
}

pub(super) fn enum_text(value: &impl Serialize) -> Result<String, LabError> {
    match serde_json::to_value(value).map_err(json_error)? {
        serde_json::Value::String(text) => Ok(text),
        _ => Err(LabError::Internal(
            "enum did not serialize as string".into(),
        )),
    }
}

pub(super) fn enum_from_text<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, LabError> {
    serde_json::from_value(serde_json::Value::String(text.into())).map_err(json_error)
}

pub(super) fn nonnegative_u64(value: i64, label: &str) -> Result<u64, LabError> {
    u64::try_from(value).map_err(|_| LabError::DataCorrupt(format!("negative stored {label}")))
}

pub(super) fn usize_to_i64(value: usize) -> Result<i64, LabError> {
    i64::try_from(value).map_err(|_| LabError::ResourceLimit("index exceeds sqlite integer".into()))
}

pub(super) fn u64_to_i64(value: u64) -> Result<i64, LabError> {
    i64::try_from(value).map_err(|_| LabError::ResourceLimit("value exceeds sqlite integer".into()))
}
#[allow(clippy::needless_pass_by_value)]
pub(super) fn sql_error(error: rusqlite::Error) -> LabError {
    if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull) {
        LabError::StoragePressure(format!(
            "sqlite_max_database_bytes reached at stage=write: allowed={MAX_DATABASE_BYTES} \
             unit=bytes remedy=hard-delete finished runs, datasets, jobs or exports; freed pages \
             restore write capacity immediately and the post-delete VACUUM shrinks the file"
        ))
    } else {
        LabError::Internal(format!("sqlite storage: {error}"))
    }
}
#[allow(clippy::needless_pass_by_value)]
pub(super) fn json_error(error: serde_json::Error) -> LabError {
    LabError::Internal(format!("storage json: {error}"))
}
pub(super) fn serialized_json_len(value: &impl Serialize) -> Result<usize, serde_json::Error> {
    struct ByteCountWriter(usize);
    impl Write for ByteCountWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = ByteCountWriter(0);
    serde_json::to_writer(&mut writer, value)?;
    Ok(writer.0)
}
pub(super) fn io_error(context: &'static str) -> impl FnOnce(std::io::Error) -> LabError {
    move |error| LabError::Internal(format!("{context}: {error}"))
}
