use std::net::TcpListener;
use std::path::{Path, PathBuf};

use crate::error::HostError;

const ENV_HELPER_BIN: &str = "SKY_BACKCRAFT_HELPER_BIN";

/// Resolves the `backcraft` helper binary:
/// 1. `SKY_BACKCRAFT_HELPER_BIN` environment variable (fail-closed if set to an invalid path).
/// 2. Sibling executable `<current_exe_dir>/backcraft` (`Contents/MacOS/backcraft`).
pub(super) fn resolve_backcraft_binary() -> Result<PathBuf, HostError> {
    if let Some(raw) = std::env::var_os(ENV_HELPER_BIN) {
        let path = PathBuf::from(raw);
        if !path.as_os_str().is_empty() {
            return verify_executable(&path).map_err(|err| {
                HostError::Runtime(format!(
                    "{ENV_HELPER_BIN} 경로에서 실행 가능한 backcraft를 찾을 수 없습니다 ({}): {err}",
                    path.display()
                ))
            });
        }
    }

    let current_exe = std::env::current_exe().map_err(|err| {
        HostError::Runtime(format!("현재 실행 파일 경로를 확인할 수 없습니다: {err}"))
    })?;
    let sibling = current_exe
        .parent()
        .ok_or_else(|| HostError::Runtime("실행 파일의 부모 디렉터리가 없습니다.".to_string()))?
        .join("backcraft");

    verify_executable(&sibling).map_err(|_| {
        HostError::Runtime(format!(
            "앱 번들에서 backcraft 실행 파일을 찾지 못했습니다 ({}). {ENV_HELPER_BIN} 또는 번들 구성을 확인하세요.",
            sibling.display()
        ))
    })
}

pub(super) fn verify_executable(path: &Path) -> Result<PathBuf, HostError> {
    let meta = std::fs::metadata(path).map_err(|err| {
        HostError::Runtime(format!(
            "파일에 접근할 수 없습니다 ({}): {err}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(HostError::Runtime(format!(
            "실행 파일이 아닙니다: {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(HostError::Runtime(format!(
                "실행 권한이 없습니다: {}",
                path.display()
            )));
        }
    }
    Ok(path.to_path_buf())
}

/// Allocates an ephemeral loopback port (`127.0.0.1:0`) and releases the listener
/// immediately so `backcraft` can bind it via `--desktop-port`.
pub fn allocate_loopback_port() -> Result<u16, HostError> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|err| {
        HostError::Runtime(format!("루프백 임시 포트를 할당하지 못했습니다: {err}"))
    })?;
    let port = listener.local_addr()?.port();
    drop(listener);
    if port == 0 {
        return Err(HostError::Runtime(
            "OS가 유효한 루프백 포트를 반환하지 않았습니다.".to_string(),
        ));
    }
    Ok(port)
}

pub(super) fn allocate_loopback_port_excluding(excluded: u16) -> Result<u16, HostError> {
    for _ in 0..8 {
        let port = allocate_loopback_port()?;
        if port != excluded {
            return Ok(port);
        }
    }
    Err(HostError::Runtime(
        "공개 포트와 겹치지 않는 전용 Desktop 루프백 포트를 할당하지 못했습니다.".to_string(),
    ))
}

pub fn ensure_port_available(port: u16) -> Result<(), HostError> {
    if port == 0 {
        return Err(HostError::Configuration(
            "포트는 1부터 65535 사이여야 합니다.".to_string(),
        ));
    }
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|_| {
        HostError::Runtime(format!("포트 {port}을 이미 다른 프로세스가 사용 중입니다."))
    })?;
    drop(listener);
    Ok(())
}
