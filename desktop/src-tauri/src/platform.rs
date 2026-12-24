use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

use crate::error::HostError;

/// Opens a directory in macOS Finder via `/usr/bin/open`.
pub fn open_directory_in_finder(dir: &Path) -> Result<(), HostError> {
    std::fs::create_dir_all(dir)?;
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| HostError::Runtime(format!("로그 폴더 열기 실패: {err}")))?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        Ok(())
    }
}
