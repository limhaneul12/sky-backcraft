use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;

use crate::config::set_file_mode_0600;
use crate::error::HostError;

pub const DEFAULT_MAX_LOG_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB
pub const DEFAULT_READ_TAIL_BYTES: usize = 64 * 1024; // 64 KiB

/// Size-bounded rotating log file writer (`backend.log` -> `backend.log.previous`).
pub struct BoundedLogWriter {
    path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    current_size: u64,
}

impl BoundedLogWriter {
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self {
            path,
            max_bytes: max_bytes.max(1),
            file: None,
            current_size: 0,
        }
    }

    pub fn previous_path(&self) -> PathBuf {
        previous_log_path(&self.path)
    }

    pub fn open(&mut self) -> Result<(), HostError> {
        self.close()?;
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        if let Ok(meta) = fs::metadata(&self.path)
            && meta.len() > self.max_bytes
        {
            self.rotate()?;
            return Ok(());
        }
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&self.path)?;
        let size = file.metadata()?.len();
        self.file = Some(file);
        self.current_size = size;
        Ok(())
    }

    pub fn write(&mut self, data: &[u8]) -> Result<(), HostError> {
        if data.is_empty() {
            return Ok(());
        }
        if self.file.is_none() {
            self.open()?;
        }
        let max_usize = usize::try_from(self.max_bytes).unwrap_or(usize::MAX);
        let bounded = if data.len() > max_usize {
            &data[data.len() - max_usize..]
        } else {
            data
        };
        if self.current_size.saturating_add(bounded.len() as u64) > self.max_bytes {
            self.rotate()?;
        }
        if let Some(file) = self.file.as_mut() {
            file.write_all(bounded)?;
            file.flush()?;
            self.current_size = self.current_size.saturating_add(bounded.len() as u64);
        }
        Ok(())
    }

    pub fn write_line(&mut self, message: &str) -> Result<(), HostError> {
        let timestamp = Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let formatted = format!("[{timestamp}] {message}\n");
        self.write(formatted.as_bytes())
    }

    pub fn close(&mut self) -> Result<(), HostError> {
        if let Some(mut file) = self.file.take() {
            file.flush()?;
        }
        self.current_size = 0;
        Ok(())
    }

    fn rotate(&mut self) -> Result<(), HostError> {
        self.close()?;
        let previous = self.previous_path();
        if previous.exists() {
            let _ = fs::remove_file(&previous);
        }
        if self.path.exists() {
            fs::rename(&self.path, &previous)?;
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&self.path)?;
        set_file_mode_0600(&self.path)?;
        self.file = Some(file);
        self.current_size = 0;
        Ok(())
    }
}

pub fn previous_log_path(path: &Path) -> PathBuf {
    let mut os = OsString::from(path.as_os_str());
    os.push(".previous");
    PathBuf::from(os)
}

/// Reads at most `max_bytes` from the end of `path`, skipping any partial
/// leading UTF-8 continuation bytes if seeking landed mid-character.
pub fn read_log_tail(path: &Path, max_bytes: Option<usize>) -> Result<String, HostError> {
    if !path.exists() {
        return Ok(String::new());
    }
    let limit = max_bytes
        .unwrap_or(DEFAULT_READ_TAIL_BYTES)
        .clamp(1, DEFAULT_MAX_LOG_BYTES as usize);
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(limit as u64);
    file.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf)?;

    let mut slice = buf.as_slice();
    if start > 0 {
        while let Some(&first) = slice.first() {
            if (first & 0b1100_0000) == 0b1000_0000 {
                slice = &slice[1..];
            } else {
                break;
            }
        }
    }
    Ok(String::from_utf8_lossy(slice).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn rotates_when_exceeding_max_bytes_and_reads_tail() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("logs").join("backend.log");
        let mut writer = BoundedLogWriter::new(log_path.clone(), 64);

        writer.open().expect("open");
        writer.write(&[b'A'; 48]).expect("write 1");
        writer
            .write(&[b'B'; 48])
            .expect("write 2 triggers rotation");
        writer.close().expect("close");

        let current_len = fs::metadata(&log_path).expect("current meta").len();
        let prev_path = writer.previous_path();
        assert!(current_len <= 64);
        assert_eq!(current_len, 48);
        assert!(prev_path.exists());
        assert_eq!(fs::metadata(&prev_path).expect("prev meta").len(), 48);

        let tail = read_log_tail(&log_path, Some(16)).expect("tail");
        assert_eq!(tail, "B".repeat(16));
    }

    #[test]
    fn handles_utf8_boundary_cleanly_in_tail() {
        let dir = tempdir().expect("tempdir");
        let log_path = dir.path().join("utf8.log");
        fs::write(&log_path, "한글로그테스트").expect("write");
        // Each Korean character is 3 UTF-8 bytes; reading 5 bytes lands mid-character.
        let tail = read_log_tail(&log_path, Some(5)).expect("tail");
        assert!(!tail.contains('\u{FFFD}'));
        assert!(tail.ends_with("트"));
    }
}
