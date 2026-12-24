//! `mcp-stdio`: stdio-to-loopback-HTTP JSON-RPC bridge for local AI agents
//! (Codex, Gemini, Claude, and other local MCP clients) connecting to a running `mcp-serve --trading-mcp`.
//!
//! Discovers `<data-root>/.mcp-endpoint.json`, authenticates with either the `read`
//! or `control` loopback bearer token, forwards line-delimited JSON-RPC frames over
//! direct loopback HTTP (no proxy), tracks `Mcp-Session-Id`, and sends a best-effort
//! session `DELETE` on EOF.

use crate::args::{flag_value, validate_args};
use crate::thin_client::{CLI_DATA_ROOT_ENV, desktop_data_root};
use backcraft_cli::contracts::LabError;
use backcraft_cli::mcp_endpoint::{MCP_ENDPOINT_FILE_NAME, McpEndpoint};
use backcraft_interface::local_auth::LocalTradingRole;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader};

const MAX_STDIO_FRAME_BYTES: usize = 256 * 1024;
const SESSION_DELETE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Entrypoint for `backcraft mcp-stdio --role <read|control> [--data-root <dir>]`.
pub(super) async fn run_mcp_stdio(args: &[String]) -> Result<(), LabError> {
    validate_args(args, &["--role", "--data-root"], &[], &[])?;
    let role = parse_role(flag_value(args, "--role").as_deref())?;
    let flag = flag_value(args, "--data-root");
    let environment = std::env::var_os(CLI_DATA_ROOT_ENV).filter(|value| !value.is_empty());
    let local = Path::new("data");
    let desktop = desktop_data_root(std::env::var_os("HOME"));
    let root = mcp_data_root(flag, environment, local, desktop)?;
    let endpoint = McpEndpoint::load(&root)?;
    let token = endpoint.token_for_role(role).to_owned();
    let url = endpoint.url().to_owned();
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|error| LabError::Internal(format!("build loopback HTTP client: {error}")))?;

    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    bridge_streams(&client, &url, &token, stdin, stdout).await
}

fn parse_role(raw: Option<&str>) -> Result<LocalTradingRole, LabError> {
    match raw.map(str::trim) {
        Some("read") => Ok(LocalTradingRole::Read),
        Some("control") => Ok(LocalTradingRole::Control),
        _ => Err(LabError::InvalidConfig(
            "mcp-stdio requires --role read or --role control".into(),
        )),
    }
}

fn has_mcp_endpoint(root: &Path) -> bool {
    std::fs::symlink_metadata(root.join(MCP_ENDPOINT_FILE_NAME)).is_ok()
}

fn mcp_data_root(
    flag: Option<String>,
    environment: Option<std::ffi::OsString>,
    local: &Path,
    desktop: Option<PathBuf>,
) -> Result<PathBuf, LabError> {
    if let Some(flag) = flag {
        return Ok(PathBuf::from(flag));
    }
    if let Some(environment) = environment.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(environment));
    }
    if has_mcp_endpoint(local) {
        return Ok(local.to_path_buf());
    }
    match desktop {
        Some(desktop) if has_mcp_endpoint(&desktop) => Ok(desktop),
        Some(desktop) => Err(LabError::NetworkUnavailable(format!(
            "no running backcraft trading MCP server owns data root {} or the desktop app's data root {} (neither has {MCP_ENDPOINT_FILE_NAME}); enable local trading MCP in Sky Backcraft or run `backcraft mcp-serve --trading-mcp --data-root {}`, or pass --data-root / {CLI_DATA_ROOT_ENV}",
            local.display(),
            desktop.display(),
            local.display(),
        ))),
        None => Ok(local.to_path_buf()),
    }
}

async fn bridge_streams<R, W>(
    client: &reqwest::Client,
    url: &str,
    token: &str,
    mut reader: R,
    mut writer: W,
) -> Result<(), LabError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut session_id: Option<String> = None;
    let outcome: Result<(), LabError> = async {
        while let Some(raw_line) = read_bounded_line(&mut reader, MAX_STDIO_FRAME_BYTES).await? {
            let line = std::str::from_utf8(&raw_line)
                .map_err(|_| LabError::InvalidConfig("stdin JSON-RPC frame must be UTF-8".into()))?
                .trim();
            if line.is_empty() {
                continue;
            }
            let mut request = client
                .post(url)
                .bearer_auth(token)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header(
                    reqwest::header::ACCEPT,
                    "application/json, text/event-stream",
                )
                .body(line.to_owned());
            if let Some(id) = session_id.as_deref() {
                request = request.header("Mcp-Session-Id", id);
            }
            let response = request.send().await.map_err(|error| {
                LabError::NetworkUnavailable(format!("forward MCP request to {url}: {error}"))
            })?;
            if let Some(id) = response
                .headers()
                .get("mcp-session-id")
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
            {
                session_id = Some(id.to_owned());
            }
            let status = response.status();
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let body = response.bytes().await.map_err(|error| {
                LabError::NetworkUnavailable(format!("read MCP response from {url}: {error}"))
            })?;

            if status == reqwest::StatusCode::ACCEPTED || body.trim_ascii().is_empty() {
                continue;
            }
            if !status.is_success() {
                if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body)
                    && value.get("jsonrpc").is_some()
                {
                    if !write_compact_json_line(&mut writer, &value).await? {
                        break;
                    }
                    continue;
                }
                let detail = String::from_utf8_lossy(&body);
                return Err(LabError::NetworkUnavailable(format!(
                    "loopback MCP HTTP {status}: {}",
                    detail.trim()
                )));
            }
            if content_type.contains("text/event-stream") {
                return Err(LabError::Internal(
                    "loopback MCP endpoint returned text/event-stream instead of JSON response"
                        .into(),
                ));
            }
            let value: serde_json::Value = serde_json::from_slice(&body).map_err(|error| {
                LabError::Internal(format!("decode loopback MCP JSON response: {error}"))
            })?;
            if !write_compact_json_line(&mut writer, &value).await? {
                break;
            }
        }
        Ok(())
    }
    .await;

    if let Some(id) = session_id.as_deref() {
        let _best_effort = client
            .delete(url)
            .bearer_auth(token)
            .header("Mcp-Session-Id", id)
            .timeout(SESSION_DELETE_TIMEOUT)
            .send()
            .await;
    }
    outcome
}

/// Write one compact JSON line + `\n` and flush. Returns `Ok(false)` on `BrokenPipe`.
async fn write_compact_json_line<W: AsyncWrite + Unpin>(
    writer: &mut W,
    value: &serde_json::Value,
) -> Result<bool, LabError> {
    let mut encoded = serde_json::to_string(value)?;
    encoded.push('\n');
    match writer.write_all(encoded.as_bytes()).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => return Ok(false),
        Err(error) => return Err(LabError::Internal(format!("write stdout: {error}"))),
    }
    match writer.flush().await {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(LabError::Internal(format!("flush stdout: {error}"))),
    }
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, LabError> {
    let mut out = Vec::new();
    loop {
        let chunk = reader
            .fill_buf()
            .await
            .map_err(|error| LabError::Internal(format!("read stdin: {error}")))?;
        if chunk.is_empty() {
            return if out.is_empty() {
                Ok(None)
            } else {
                Ok(Some(out))
            };
        }
        if let Some(newline) = chunk.iter().position(|&byte| byte == b'\n') {
            let take = newline + 1;
            if out.len() + take > max_bytes {
                return Err(LabError::InvalidConfig(format!(
                    "stdin JSON-RPC frame exceeds {max_bytes} bytes"
                )));
            }
            out.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            return Ok(Some(out));
        }
        if out.len() + chunk.len() > max_bytes {
            return Err(LabError::InvalidConfig(format!(
                "stdin JSON-RPC frame exceeds {max_bytes} bytes"
            )));
        }
        out.extend_from_slice(chunk);
        let len = chunk.len();
        reader.consume(len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempRoot;

    #[test]
    fn role_parsing_and_data_root_discovery_work() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse_role(Some("read"))?, LocalTradingRole::Read);
        assert_eq!(parse_role(Some("control"))?, LocalTradingRole::Control);
        assert!(parse_role(None).is_err());
        assert!(parse_role(Some("admin")).is_err());

        let temp = TempRoot::new("mcp-stdio-discovery")?;
        let local = temp.0.join("data");
        let desktop = temp.0.join("desktop-research");
        assert!(mcp_data_root(None, None, &local, Some(desktop.clone())).is_err());

        std::fs::create_dir_all(&desktop)?;
        std::fs::write(desktop.join(MCP_ENDPOINT_FILE_NAME), b"{}")?;
        assert_eq!(
            mcp_data_root(None, None, &local, Some(desktop.clone()))?,
            desktop
        );

        std::fs::create_dir_all(&local)?;
        std::fs::write(local.join(MCP_ENDPOINT_FILE_NAME), b"{}")?;
        assert_eq!(
            mcp_data_root(None, None, &local, Some(desktop.clone()))?,
            local
        );
        assert_eq!(
            mcp_data_root(
                None,
                Some(std::ffi::OsString::from("/env-root")),
                &local,
                Some(desktop.clone())
            )?,
            PathBuf::from("/env-root")
        );
        assert_eq!(
            mcp_data_root(
                Some("/flag-root".into()),
                Some(std::ffi::OsString::from("/env-root")),
                &local,
                Some(desktop)
            )?,
            PathBuf::from("/flag-root")
        );
        Ok(())
    }

    #[tokio::test]
    async fn bounded_line_reader_rejects_oversized_frames() {
        let oversized = vec![b'a'; 128];
        let mut cursor = BufReader::new(std::io::Cursor::new(oversized));
        assert!(read_bounded_line(&mut cursor, 64).await.is_err());
    }
}
