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
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{Arc, Mutex, PoisonError},
};

/// Upper bound on concurrently tracked active MCP sessions.
pub const MAX_TRACKED_MCP_SESSIONS: usize = 64;
const MAX_LABEL_CHARS: usize = 64;
const MCP_SESSION_HEADER: &str = "mcp-session-id";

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
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ordered: Vec<&TrackedSession> = guard.sessions.values().collect();
        ordered.sort_by(|left, right| {
            right
                .last_seen_at
                .cmp(&left.last_seen_at)
                .then_with(|| left.session_tag.cmp(&right.session_tag))
        });
        let sessions = ordered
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
        drop(guard);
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
