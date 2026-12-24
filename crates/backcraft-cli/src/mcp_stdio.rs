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

struct StdioEndpointSource {
    root: PathBuf,
    role: LocalTradingRole,
    url: String,
    token: String,
}

impl StdioEndpointSource {
    fn load(root: PathBuf, role: LocalTradingRole) -> Result<Self, LabError> {
        let endpoint = McpEndpoint::load(&root)?;
        Ok(Self {
            url: endpoint.url().to_owned(),
            token: endpoint.token_for_role(role).to_owned(),
            root,
            role,
        })
    }

    fn reload(&mut self) -> Result<(), LabError> {
        let endpoint = McpEndpoint::load(&self.root)?;
        endpoint.url().clone_into(&mut self.url);
        endpoint
            .token_for_role(self.role)
            .clone_into(&mut self.token);
        Ok(())
    }
}

/// Entrypoint for `backcraft mcp-stdio --role <read|control> [--data-root <dir>]`.
pub(super) async fn run_mcp_stdio(args: &[String]) -> Result<(), LabError> {
    validate_args(args, &["--role", "--data-root"], &[], &[])?;
    let role = parse_role(flag_value(args, "--role").as_deref())?;
    let flag = flag_value(args, "--data-root");
    let environment = std::env::var_os(CLI_DATA_ROOT_ENV).filter(|value| !value.is_empty());
    let local = Path::new("data");
    let desktop = desktop_data_root(std::env::var_os("HOME"));
    let root = mcp_data_root(flag, environment, local, desktop)?;
    let endpoint = StdioEndpointSource::load(root, role)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|error| LabError::Internal(format!("build loopback HTTP client: {error}")))?;

    let stdin = BufReader::new(tokio::io::stdin());
    let stdout = tokio::io::stdout();
    bridge_streams(&client, endpoint, stdin, stdout).await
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

async fn post_rpc_frame(
    client: &reqwest::Client,
    endpoint: &StdioEndpointSource,
    session_id: Option<&str>,
    body: String,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut request = client
        .post(&endpoint.url)
        .bearer_auth(&endpoint.token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .body(body);
    if let Some(id) = session_id {
        request = request.header("Mcp-Session-Id", id);
    }
    request.send().await
}

fn response_session_id(response: &reqwest::Response) -> Option<String> {
    response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

async fn reinitialize_after_restart(
    client: &reqwest::Client,
    endpoint: &StdioEndpointSource,
    init_params: &serde_json::Value,
) -> Option<String> {
    let init_frame = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "backcraft-stdio-reinit",
        "method": "initialize",
        "params": init_params,
    });
    let Ok(init_body) = serde_json::to_string(&init_frame) else {
        return None;
    };
    let Ok(resp) = post_rpc_frame(client, endpoint, None, init_body).await else {
        return None;
    };
    if !resp.status().is_success() {
        return None;
    }
    let next_session = response_session_id(&resp)?;
    let _ = resp.bytes().await;
    let notify = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_owned();
    let _ = post_rpc_frame(client, endpoint, Some(&next_session), notify).await;
    Some(next_session)
}

async fn send_with_restart_recovery(
    client: &reqwest::Client,
    endpoint: &mut StdioEndpointSource,
    session_id: &mut Option<String>,
    saved_init_params: Option<&serde_json::Value>,
    is_initialize: bool,
    line: &str,
) -> Result<reqwest::Response, LabError> {
    let first = post_rpc_frame(client, endpoint, session_id.as_deref(), line.to_owned()).await;
    let needs_reload = match &first {
        Err(_) => true,
        Ok(resp) => {
            let status = resp.status();
            status == reqwest::StatusCode::UNAUTHORIZED
                || (session_id.is_some()
                    && matches!(
                        status,
                        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::BAD_REQUEST
                    ))
        }
    };
    if !needs_reload || endpoint.reload().is_err() {
        return first.map_err(|error| {
            LabError::NetworkUnavailable(format!(
                "forward MCP request to {}: {error}",
                endpoint.url
            ))
        });
    }
    *session_id = None;
    if !is_initialize && let Some(params) = saved_init_params {
        *session_id = reinitialize_after_restart(client, endpoint, params).await;
    }
    post_rpc_frame(client, endpoint, session_id.as_deref(), line.to_owned())
        .await
        .map_err(|error| {
            LabError::NetworkUnavailable(format!(
                "forward MCP request to {}: {error}",
                endpoint.url
            ))
        })
}

async fn bridge_streams<R, W>(
    client: &reqwest::Client,
    mut endpoint: StdioEndpointSource,
    mut reader: R,
    mut writer: W,
) -> Result<(), LabError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut session_id: Option<String> = None;
    let mut saved_init_params: Option<serde_json::Value> = None;
    let outcome: Result<(), LabError> = async {
        while let Some(raw_line) = read_bounded_line(&mut reader, MAX_STDIO_FRAME_BYTES).await? {
            let line = std::str::from_utf8(&raw_line)
                .map_err(|_| LabError::InvalidConfig("stdin JSON-RPC frame must be UTF-8".into()))?
                .trim();
            if line.is_empty() {
                continue;
            }
            let parsed_req = serde_json::from_str::<serde_json::Value>(line).ok();
            let is_initialize = parsed_req
                .as_ref()
                .and_then(|value| value.get("method"))
                .and_then(serde_json::Value::as_str)
                == Some("initialize");
            if is_initialize {
                saved_init_params = parsed_req
                    .as_ref()
                    .and_then(|value| value.get("params"))
                    .cloned();
                session_id = None;
            }
            let response = send_with_restart_recovery(
                client,
                &mut endpoint,
                &mut session_id,
                saved_init_params.as_ref(),
                is_initialize,
                line,
            )
            .await?;
            if let Some(id) = response_session_id(&response) {
                session_id = Some(id);
            }
            let status = response.status();
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            let body = response.bytes().await.map_err(|error| {
                LabError::NetworkUnavailable(format!(
                    "read MCP response from {}: {error}",
                    endpoint.url
                ))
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
            .delete(&endpoint.url)
            .bearer_auth(&endpoint.token)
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
