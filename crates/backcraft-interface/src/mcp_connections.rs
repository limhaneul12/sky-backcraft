//! In-memory bounded registry of connected local MCP agent sessions and CLI lane activity.
//!
//! Exposed exclusively through `/desktop/ui/mcp-connections` behind the desktop loopback
//! boundary. Never stores or exposes bearer tokens, tool arguments, or raw `Mcp-Session-Id`
//! headers (only an 8-hex SHA-256 display tag is returned).

use crate::local_auth::LocalTradingRole;
use crate::transport::MAX_REQUEST_BODY_BYTES;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Request,
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse as _, Response},
};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Upper bound on concurrently tracked active MCP sessions.
pub const MAX_TRACKED_MCP_SESSIONS: usize = 64;
const MAX_LABEL_CHARS: usize = 64;
const MCP_SESSION_HEADER: &str = "mcp-session-id";
const STDIO_SCAN_CACHE_TTL: Duration = Duration::from_secs(3);
const MAX_PS_ROWS: usize = 4_096;

/// Authenticated loopback lane on which an MCP client connected.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum McpLaneKind {
    TradingControl,
    TradingRead,
    LocalPublic,
    Cli,
}

/// Snapshot of one active Streamable HTTP MCP client session.
#[derive(Clone, Debug, Serialize)]
pub struct McpConnectedSessionDto {
    pub session_tag: String,
    pub client_name: String,
    pub client_version: Option<String>,
    pub lane: McpLaneKind,
    pub connected_at_utc: String,
    pub last_seen_at_utc: String,
    pub last_method: String,
    pub last_tool: Option<String>,
    pub tool_call_count: u64,
}

/// Aggregate activity summary for ephemeral `backcraft call` / `tools` invocations on the CLI lane.
#[derive(Clone, Debug, Default, Serialize)]
pub struct McpCliActivityDto {
    pub total_tool_calls: u64,
    pub last_seen_at_utc: Option<String>,
    pub last_tool: Option<String>,
    pub last_client_name: Option<String>,
}

/// Read-only projection returned by `GET /desktop/ui/mcp-connections`.
#[derive(Clone, Debug, Serialize)]
pub struct McpConnectionsSnapshotDto {
    pub as_of_utc: String,
    pub sessions: Vec<McpConnectedSessionDto>,
    pub cli_activity: McpCliActivityDto,
}

#[derive(Clone, Debug)]
struct TrackedSession {
    session_tag: String,
    client_name: String,
    client_version: Option<String>,
    lane: McpLaneKind,
    connected_at: DateTime<Utc>,
    last_seen_at: DateTime<Utc>,
    last_method: String,
    last_tool: Option<String>,
    tool_call_count: u64,
}

#[derive(Default)]
struct RegistryInner {
    sessions: BTreeMap<String, TrackedSession>,
    cli_total_tool_calls: u64,
    cli_last_seen_at: Option<DateTime<Utc>>,
    cli_last_tool: Option<String>,
    cli_last_client_name: Option<String>,
    cached_stdio_scan: Option<(Instant, Vec<McpConnectedSessionDto>)>,
}

#[derive(Deserialize)]
struct RpcEnvelopeProbe {
    method: Option<String>,
    params: Option<RpcParamsProbe>,
}

#[derive(Deserialize)]
struct RpcParamsProbe {
    name: Option<String>,
    #[serde(rename = "clientInfo")]
    client_info: Option<RpcClientInfoProbe>,
}

#[derive(Deserialize)]
struct RpcClientInfoProbe {
    name: Option<String>,
    version: Option<String>,
}

struct ParsedRpcMeta {
    method: Option<String>,
    tool_name: Option<String>,
    client_name: Option<String>,
    client_version: Option<String>,
}

/// Thread-safe, bounded registry of connected MCP agent sessions and CLI lane activity.
#[derive(Clone, Default)]
pub struct McpConnectionRegistry {
    inner: Arc<Mutex<RegistryInner>>,
}

impl McpConnectionRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Capture a point-in-time snapshot of connected sessions (most recently active first)
    /// and CLI lane call statistics.
    #[must_use]
    pub fn snapshot(&self) -> McpConnectionsSnapshotDto {
        let now = Utc::now();
        let (mut sessions, cli_activity, needs_scan, cli_last_seen, cli_last_tool, cli_calls) = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let mut ordered: Vec<&TrackedSession> = guard.sessions.values().collect();
            ordered.sort_by(|left, right| {
                right
                    .last_seen_at
                    .cmp(&left.last_seen_at)
                    .then_with(|| left.session_tag.cmp(&right.session_tag))
            });
            let http_sessions: Vec<McpConnectedSessionDto> = ordered
                .into_iter()
                .map(|entry| McpConnectedSessionDto {
                    session_tag: entry.session_tag.clone(),
                    client_name: entry.client_name.clone(),
                    client_version: entry.client_version.clone(),
                    lane: entry.lane,
                    connected_at_utc: format_utc(entry.connected_at),
                    last_seen_at_utc: format_utc(entry.last_seen_at),
                    last_method: entry.last_method.clone(),
                    last_tool: entry.last_tool.clone(),
                    tool_call_count: entry.tool_call_count,
                })
                .collect();
            let cli_activity = McpCliActivityDto {
                total_tool_calls: guard.cli_total_tool_calls,
                last_seen_at_utc: guard.cli_last_seen_at.map(format_utc),
                last_tool: guard.cli_last_tool.clone(),
                last_client_name: guard.cli_last_client_name.clone(),
            };
            let cached = guard
                .cached_stdio_scan
                .as_ref()
                .filter(|(scanned_at, _)| scanned_at.elapsed() < STDIO_SCAN_CACHE_TTL)
                .map(|(_, entries)| entries.clone());
            let cli_last_seen = guard.cli_last_seen_at;
            let cli_last_tool = guard.cli_last_tool.clone();
            let cli_calls = guard.cli_total_tool_calls;
            drop(guard);
            (
                http_sessions,
                cli_activity,
                cached,
                cli_last_seen,
                cli_last_tool,
                cli_calls,
            )
        };

        let stdio_bridges = if let Some(cached) = needs_scan {
            cached
        } else {
            let scanned = discover_attached_stdio_bridges(
                now,
                cli_last_seen,
                cli_last_tool.as_deref(),
                cli_calls,
            );
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.cached_stdio_scan = Some((Instant::now(), scanned.clone()));
            drop(guard);
            scanned
        };

        for bridge in stdio_bridges {
            if sessions.len() >= MAX_TRACKED_MCP_SESSIONS {
                break;
            }
            let covered_by_http = bridge.lane != McpLaneKind::Cli
                && sessions.iter().any(|active| {
                    active.lane == bridge.lane
                        && agent_family(&active.client_name) == agent_family(&bridge.client_name)
                });
            if !covered_by_http {
                sessions.push(bridge);
            }
        }

        McpConnectionsSnapshotDto {
            as_of_utc: format_utc(now),
            sessions,
            cli_activity,
        }
    }

    /// Wrap an authenticated Trading or Local `/mcp` router with session tracking.
    pub fn apply_mcp_layer(&self, router: Router) -> Router {
        let registry = self.clone();
        router.route_layer(middleware::from_fn(move |request: Request, next: Next| {
            let registry = registry.clone();
            async move { registry.track_http_exchange(request, next, false).await }
        }))
    }

    /// Wrap the authenticated loopback CLI `/mcp` router with CLI activity tracking.
    pub fn apply_cli_layer(&self, router: Router) -> Router {
        let registry = self.clone();
        router.route_layer(middleware::from_fn(move |request: Request, next: Next| {
            let registry = registry.clone();
            async move { registry.track_http_exchange(request, next, true).await }
        }))
    }

    async fn track_http_exchange(
        &self,
        request: Request,
        next: Next,
        is_cli_lane: bool,
    ) -> Response {
        let method = request.method().clone();
        let req_session = header_text(request.headers(), MCP_SESSION_HEADER);
        if method == Method::DELETE {
            if !is_cli_lane && let Some(sid) = req_session.as_deref() {
                self.remove_session(sid);
            }
            return next.run(request).await;
        }
        if method != Method::POST {
            return next.run(request).await;
        }

        let lane = if is_cli_lane {
            McpLaneKind::Cli
        } else {
            match request.extensions().get::<LocalTradingRole>().copied() {
                Some(LocalTradingRole::Control) => McpLaneKind::TradingControl,
                Some(LocalTradingRole::Read) => McpLaneKind::TradingRead,
                None => McpLaneKind::LocalPublic,
            }
        };

        let (parts, body) = request.into_parts();
        let Ok(bytes) = to_bytes(body, MAX_REQUEST_BODY_BYTES).await else {
            return StatusCode::PAYLOAD_TOO_LARGE.into_response();
        };
        let meta = parse_rpc_meta(&bytes);
        let response = next
            .run(Request::from_parts(parts, Body::from(bytes)))
            .await;
        let status = response.status();
        let resp_session = header_text(response.headers(), MCP_SESSION_HEADER);

        if is_cli_lane {
            if status.is_success() || status == StatusCode::ACCEPTED {
                self.record_cli_activity(&meta);
            }
            return response;
        }

        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::NOT_FOUND) {
            if let Some(sid) = req_session.as_deref() {
                self.remove_session(sid);
            }
            return response;
        }

        if (status.is_success() || status == StatusCode::ACCEPTED)
            && let Some(sid) = resp_session.or(req_session)
        {
            self.upsert_session(&sid, lane, &meta);
        }
        response
    }

    fn remove_session(&self, session_id: &str) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.sessions.remove(session_id);
    }

    fn record_cli_activity(&self, meta: &ParsedRpcMeta) {
        let now = Utc::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match meta.method.as_deref() {
            Some("initialize") => {
                if let Some(name) = meta.client_name.as_deref() {
                    let display = if name == "rmcp" {
                        "backcraft-cli"
                    } else {
                        name
                    };
                    guard.cli_last_client_name = Some(display.to_owned());
                }
            }
            Some("tools/call") => {
                guard.cli_total_tool_calls = guard.cli_total_tool_calls.saturating_add(1);
                guard.cli_last_seen_at = Some(now);
                if let Some(tool) = meta.tool_name.as_ref() {
                    guard.cli_last_tool = Some(tool.clone());
                }
            }
            _ => {}
        }
    }

    fn upsert_session(&self, session_id: &str, lane: McpLaneKind, meta: &ParsedRpcMeta) {
        let now = Utc::now();
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.sessions.contains_key(session_id)
            && guard.sessions.len() >= MAX_TRACKED_MCP_SESSIONS
            && let Some(oldest_key) = guard
                .sessions
                .iter()
                .min_by_key(|(_, entry)| entry.last_seen_at)
                .map(|(key, _)| key.clone())
        {
            guard.sessions.remove(&oldest_key);
        }
        let is_tool_call = meta.method.as_deref() == Some("tools/call");
        if let Some(existing) = guard.sessions.get_mut(session_id) {
            existing.lane = lane;
            existing.last_seen_at = now;
            if let Some(name) = meta.client_name.as_ref() {
                existing.client_name.clone_from(name);
            }
            if let Some(version) = meta.client_version.as_ref() {
                existing.client_version = Some(version.clone());
            }
            if let Some(method) = meta.method.as_ref() {
                existing.last_method.clone_from(method);
            }
            if is_tool_call {
                existing.tool_call_count = existing.tool_call_count.saturating_add(1);
                if let Some(tool) = meta.tool_name.as_ref() {
                    existing.last_tool = Some(tool.clone());
                }
            }
        } else {
            let entry = TrackedSession {
                session_tag: session_display_tag(session_id),
                client_name: meta
                    .client_name
                    .clone()
                    .unwrap_or_else(|| "unknown-mcp-client".to_owned()),
                client_version: meta.client_version.clone(),
                lane,
                connected_at: now,
                last_seen_at: now,
                last_method: meta
                    .method
                    .clone()
                    .unwrap_or_else(|| "initialize".to_owned()),
                last_tool: if is_tool_call {
                    meta.tool_name.clone()
                } else {
                    None
                },
                tool_call_count: u64::from(is_tool_call),
            };
            guard.sessions.insert(session_id.to_owned(), entry);
        }
    }
}

fn parse_rpc_meta(bytes: &[u8]) -> ParsedRpcMeta {
    let Ok(probe) = serde_json::from_slice::<RpcEnvelopeProbe>(bytes) else {
        return ParsedRpcMeta {
            method: None,
            tool_name: None,
            client_name: None,
            client_version: None,
        };
    };
    let method = probe.method.and_then(|s| bounded_non_empty(&s));
    let (tool_name, client_name, client_version) = match probe.params {
        Some(params) => {
            let tool = params.name.and_then(|s| bounded_non_empty(&s));
            let (cname, cver) = match params.client_info {
                Some(info) => (
                    info.name.and_then(|s| bounded_non_empty(&s)),
                    info.version.and_then(|s| bounded_non_empty(&s)),
                ),
                None => (None, None),
            };
            (tool, cname, cver)
        }
        None => (None, None, None),
    };
    ParsedRpcMeta {
        method,
        tool_name,
        client_name,
        client_version,
    }
}

fn bounded_non_empty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_LABEL_CHARS).collect())
}

fn header_text(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn session_display_tag(session_id: &str) -> String {
    let digest = Sha256::digest(session_id.as_bytes());
    let mut tag = String::with_capacity(8);
    for byte in &digest[..4] {
        let _ = write!(tag, "{byte:02x}");
    }
    tag
}

fn format_utc(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn agent_family(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("antigravity") || lower.contains("gemini") {
        "gemini"
    } else if lower.contains("claude") {
        "claude"
    } else if lower.contains("codex") {
        "codex"
    } else if lower.contains("heterarchy") {
        "heterarchy"
    } else {
        "other"
    }
}

#[cfg(unix)]
fn discover_attached_stdio_bridges(
    now: DateTime<Utc>,
    cli_last_seen: Option<DateTime<Utc>>,
    cli_last_tool: Option<&str>,
    cli_calls: u64,
) -> Vec<McpConnectedSessionDto> {
    let Ok(output) = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,etime=,command="])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut table: BTreeMap<u32, (u32, String, String)> = BTreeMap::new();
    for line in text.lines().take(MAX_PS_ROWS) {
        let mut parts = line.split_whitespace();
        let (Some(proc_raw), Some(parent_raw), Some(etime_raw)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(proc_id), Ok(parent_id)) = (proc_raw.parse::<u32>(), parent_raw.parse::<u32>())
        else {
            continue;
        };
        let cmd = parts.collect::<Vec<_>>().join(" ");
        if cmd.is_empty() {
            continue;
        }
        table.insert(proc_id, (parent_id, etime_raw.to_owned(), cmd));
    }

    let self_pid = std::process::id();
    let mut bridges = Vec::new();
    for (&proc_id, (parent_id, etime, cmd)) in &table {
        if proc_id == self_pid {
            continue;
        }
        let Some(lane) = classify_bridge_command(cmd) else {
            continue;
        };
        let host_name = resolve_host_agent_name(*parent_id, &table);
        let elapsed_secs = parse_ps_etime(etime).unwrap_or(0);
        let connected_at = now - ChronoDuration::seconds(elapsed_secs);
        let last_seen = if lane == McpLaneKind::Cli {
            cli_last_seen.map_or(connected_at, |ts| ts.max(connected_at))
        } else {
            connected_at
        };
        bridges.push(McpConnectedSessionDto {
            session_tag: format!("pid-{proc_id}"),
            client_name: host_name,
            client_version: None,
            lane,
            connected_at_utc: format_utc(connected_at),
            last_seen_at_utc: format_utc(last_seen),
            last_method: "stdio 브리지 연결됨".to_owned(),
            last_tool: if lane == McpLaneKind::Cli {
                cli_last_tool.map(ToOwned::to_owned)
            } else {
                None
            },
            tool_call_count: if lane == McpLaneKind::Cli {
                cli_calls
            } else {
                0
            },
        });
    }
    bridges
}

#[cfg(not(unix))]
fn discover_attached_stdio_bridges(
    _now: DateTime<Utc>,
    _cli_last_seen: Option<DateTime<Utc>>,
    _cli_last_tool: Option<&str>,
    _cli_calls: u64,
) -> Vec<McpConnectedSessionDto> {
    Vec::new()
}

fn classify_bridge_command(cmd: &str) -> Option<McpLaneKind> {
    let lower = cmd.to_ascii_lowercase();
    if lower.starts_with("grep ") || lower.starts_with("/bin/ps") || lower.starts_with("ps ") {
        return None;
    }
    if lower.contains("backcraft") && lower.contains("mcp-stdio") {
        if lower.contains("--role control") || lower.contains("--role=control") {
            return Some(McpLaneKind::TradingControl);
        }
        if lower.contains("--role read") || lower.contains("--role=read") {
            return Some(McpLaneKind::TradingRead);
        }
        return Some(McpLaneKind::LocalPublic);
    }
    if lower.contains("sky-backcraft-mcp") {
        return Some(McpLaneKind::Cli);
    }
    None
}

fn resolve_host_agent_name(
    start_ppid: u32,
    table: &BTreeMap<u32, (u32, String, String)>,
) -> String {
    let mut current = start_ppid;
    let mut fallback: Option<String> = None;
    for _ in 0..6 {
        let Some((next_ppid, _, cmd)) = table.get(&current) else {
            break;
        };
        let lower = cmd.to_ascii_lowercase();
        if lower.contains("antigravity") {
            return "antigravity".to_owned();
        }
        if lower.contains("heterarchy") {
            return "heterarchy".to_owned();
        }
        if lower.contains("codex") {
            return "codex".to_owned();
        }
        if lower.contains("claude") {
            return "claude-code".to_owned();
        }
        if lower.contains("gemini") {
            return "gemini-cli".to_owned();
        }
        if fallback.is_none()
            && let Some(first_token) = cmd.split_whitespace().next()
            && let Some(base) = std::path::Path::new(first_token)
                .file_name()
                .and_then(|name| name.to_str())
            && !matches!(base, "sh" | "zsh" | "bash" | "node" | "Python" | "python3")
        {
            fallback = bounded_non_empty(base);
        }
        if *next_ppid == 0 || *next_ppid == current {
            break;
        }
        current = *next_ppid;
    }
    fallback.unwrap_or_else(|| "mcp-stdio".to_owned())
}

fn parse_ps_etime(raw: &str) -> Option<i64> {
    let (days, rest) = match raw.trim().split_once('-') {
        Some((d, r)) => (d.parse::<i64>().ok()?, r),
        None => (0, raw.trim()),
    };
    let mut segs = rest.split(':');
    let first = segs.next()?.parse::<i64>().ok()?;
    let second = segs.next()?.parse::<i64>().ok()?;
    let (hours, minutes, seconds) = match segs.next() {
        Some(third) => (first, second, third.parse::<i64>().ok()?),
        None => (0, first, second),
    };
    days.checked_mul(86_400)?
        .checked_add(hours.checked_mul(3_600)?)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(seconds)
}
