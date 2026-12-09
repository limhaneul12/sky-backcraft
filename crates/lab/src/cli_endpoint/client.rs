//! Thin rmcp streamable-HTTP client shared by `mcp-selfcheck` and the CLI
//! commands. Tool logic runs only in the server's MCP handlers.

use super::{CliEndpoint, no_server};
use crate::contracts::LabError;
use rmcp::ServiceExt as _;
use rmcp::model::{CallToolRequestParams, CallToolResult, JsonObject, Tool};
use rmcp::service::{ClientInitializeError, RoleClient, RunningService, ServiceError};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use std::time::Duration;

/// Initialized MCP client session.
pub type McpClient = RunningService<RoleClient, ()>;

const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const PROXY_VARIABLES: [&str; 4] = ["ALL_PROXY", "all_proxy", "HTTP_PROXY", "http_proxy"];
const NO_PROXY_VARIABLES: [&str; 2] = ["NO_PROXY", "no_proxy"];

/// Initialize an MCP client over streamable HTTP, optionally sending a bearer token.
///
/// # Errors
/// Returns the SDK initialize error when the transport or MCP handshake fails.
pub async fn connect(
    url: &str,
    bearer: Option<&str>,
) -> Result<McpClient, Box<ClientInitializeError>> {
    let mut config = StreamableHttpClientTransportConfig::with_uri(url.to_owned());
    if let Some(token) = bearer {
        config = config.auth_header(token.to_owned());
    }
    ().serve(StreamableHttpClientTransport::from_config(config))
        .await
        .map_err(Box::new)
}

/// Outcome of one `tools/call` through the CLI endpoint.
#[derive(Debug)]
pub enum CallOutcome {
    /// Structured (or JSON text) result of a successful call.
    Success(serde_json::Value),
    /// Tool-level or protocol error payload, including any actionable hint.
    ToolError(serde_json::Value),
}

/// List every tool reachable through the data root's CLI endpoint, sorted by name.
///
/// # Errors
/// Returns `NETWORK_UNAVAILABLE` naming the data root when no server answers,
/// `RATE_LIMITED` when the CLI listener's request limit refused the request, and
/// `INVALID_CONFIG` when the endpoint descriptor is unsafe.
pub async fn list_tools(data_root: &std::path::Path) -> Result<Vec<Tool>, LabError> {
    let endpoint = CliEndpoint::load(data_root)?;
    let client = connect_endpoint(&endpoint).await?;
    let listed = tokio::time::timeout(REQUEST_TIMEOUT, client.list_all_tools())
        .await
        .map_err(|_| request_timeout("tools/list"))
        .and_then(|result| {
            result.map_err(|error| transport_failure("tools/list", &error.to_string(), &endpoint))
        });
    let mut tools = finish(client, listed).await?;
    tools.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(tools)
}

/// Call one tool through the data root's CLI endpoint.
///
/// # Errors
/// Returns `NETWORK_UNAVAILABLE` when no server answers or the transport fails and
/// `RATE_LIMITED` when the CLI listener's request limit refused the request; tool
/// and protocol errors are returned as [`CallOutcome::ToolError`].
pub async fn call_tool(
    data_root: &std::path::Path,
    name: &str,
    arguments: JsonObject,
) -> Result<CallOutcome, LabError> {
    let endpoint = CliEndpoint::load(data_root)?;
    let client = connect_endpoint(&endpoint).await?;
    let mut params = CallToolRequestParams::default();
    params.name = name.to_owned().into();
    params.arguments = Some(arguments);
    let called = tokio::time::timeout(REQUEST_TIMEOUT, client.call_tool(params))
        .await
        .map_err(|_| request_timeout("tools/call"))
        .and_then(|result| match result {
            Ok(result) => Ok(call_outcome(name, result)),
            Err(ServiceError::McpError(error)) => Ok(CallOutcome::ToolError(serde_json::json!({
                "tool": name,
                "code": error.code.0,
                "message": error.message,
                "data": error.data,
            }))),
            Err(error) => Err(transport_failure(
                &format!("tools/call {name}"),
                &error.to_string(),
                &endpoint,
            )),
        });
    finish(client, called).await
}

/// One `tools` listing line: name, read/write/destructive marker, first sentence.
#[must_use]
pub fn tool_line(tool: &Tool) -> String {
    let annotations = tool.annotations.as_ref();
    let marker = if annotations.and_then(|hints| hints.read_only_hint) == Some(true) {
        "read"
    } else if annotations.and_then(|hints| hints.destructive_hint) == Some(true) {
        "destructive"
    } else {
        "write"
    };
    let description = tool.description.as_deref().unwrap_or_default();
    format!("{}\t{marker}\t{}", tool.name, first_sentence(description))
}

fn first_sentence(description: &str) -> String {
    let flattened = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let sentence = flattened
        .find(". ")
        .map_or(flattened.as_str(), |end| &flattened[..end]);
    sentence.trim_end_matches('.').to_owned()
}

fn call_outcome(name: &str, result: CallToolResult) -> CallOutcome {
    let is_error = result.is_error == Some(true);
    let structured = result.structured_content.clone();
    let text = crate::mcp::result_text(result);
    let text_value = serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text));
    if is_error {
        CallOutcome::ToolError(serde_json::json!({
            "tool": name,
            "error": text_value,
            "hint": structured,
        }))
    } else {
        CallOutcome::Success(structured.unwrap_or(text_value))
    }
}

async fn connect_endpoint(endpoint: &CliEndpoint) -> Result<McpClient, LabError> {
    if proxy_intercepts_loopback(|name| std::env::var(name).ok()) {
        return Err(LabError::InvalidConfig(
            "an HTTP proxy is configured (ALL_PROXY/HTTP_PROXY); add 127.0.0.1 to NO_PROXY so the CLI endpoint token is never sent to a proxy".into(),
        ));
    }
    // Only a listener that refuses connections means no server owns the root; a
    // server that answers but rejects initialize (for example HTTP 429 from the
    // shared transport limits) is reported as such, not as a stale descriptor.
    let stale = |detail: String| {
        no_server(
            endpoint.data_root(),
            &format!(
                "nothing is listening at the port recorded in {} ({}), so the file is stale",
                super::ENDPOINT_FILE_NAME,
                redact(&detail, endpoint)
            ),
        )
    };
    match tokio::time::timeout(
        INITIALIZE_TIMEOUT,
        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, endpoint.port())),
    )
    .await
    {
        Ok(Ok(probe)) => drop(probe),
        Ok(Err(error)) => return Err(stale(error.to_string())),
        Err(_) => return Err(stale("connection attempt timed out".into())),
    }
    match tokio::time::timeout(
        INITIALIZE_TIMEOUT,
        connect(endpoint.url(), Some(endpoint.token())),
    )
    .await
    {
        Ok(Ok(client)) => Ok(client),
        Ok(Err(error)) => Err(transport_failure(
            "initialize",
            &error.to_string(),
            endpoint,
        )),
        Err(_) => Err(transport_failure(
            "initialize",
            "MCP initialize timed out",
            endpoint,
        )),
    }
}

/// A server that answered but refused a request. HTTP 429 is the CLI listener's
/// transport admission limit; rmcp reports non-JSON-RPC rejections as
/// `HTTP <status>: <body>`, which is the only shape available without naming
/// rmcp's private reqwest version.
fn transport_failure(operation: &str, detail: &str, endpoint: &CliEndpoint) -> LabError {
    let root = endpoint.data_root().display();
    if detail.contains("HTTP 429") {
        let limits = crate::transport::TransportLimits::cli_loopback();
        return LabError::RateLimited(format!(
            "the spot-lab server owning data root {root} refused {operation}: the CLI endpoint request limit ({} requests/second, {} in flight) was reached; retry shortly",
            limits.max_requests_per_second, limits.max_inflight_requests
        ));
    }
    LabError::NetworkUnavailable(format!(
        "the spot-lab server owning data root {root} did not complete {operation}: {}",
        redact(detail, endpoint)
    ))
}

async fn finish<T>(client: McpClient, outcome: Result<T, LabError>) -> Result<T, LabError> {
    let cancelled = client
        .cancel()
        .await
        .map_err(|error| LabError::Internal(format!("cancel MCP client: {error}")));
    match (outcome, cancelled) {
        (Ok(value), Ok(_)) => Ok(value),
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
    }
}

fn request_timeout(operation: &str) -> LabError {
    LabError::NetworkUnavailable(format!(
        "mcp {operation} did not complete within {} seconds",
        REQUEST_TIMEOUT.as_secs()
    ))
}

/// Single-line, token-free diagnostic text.
fn redact(message: &str, endpoint: &CliEndpoint) -> String {
    message
        .replace(endpoint.token(), "<redacted>")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Whether the HTTP client would route a `127.0.0.1` request through a proxy,
/// which would hand the bearer token to that proxy.
fn proxy_intercepts_loopback(lookup: impl Fn(&str) -> Option<String>) -> bool {
    let proxied = PROXY_VARIABLES
        .iter()
        .any(|name| lookup(name).is_some_and(|value| !value.trim().is_empty()));
    if !proxied {
        return false;
    }
    let exempt = NO_PROXY_VARIABLES
        .iter()
        .find_map(|name| lookup(name))
        .unwrap_or_default();
    !exempt
        .split(',')
        .map(str::trim)
        .any(|entry| matches!(entry, "*" | "127.0.0.1" | "127.0.0.1/32" | "127.0.0.0/8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rate_limited_endpoint_reports_the_cli_request_limit_plainly()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::transport::{BoundedListener, TransportLimits, apply_limits};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("spot-lab-cli-rate-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = tcp.local_addr()?.port();
        // The binary installs the Ring provider at startup; tests share one process.
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _raced_install = rustls::crypto::ring::default_provider().install_default();
        }
        // The real admission layer with an exhausted request budget.
        let listener = BoundedListener::new(
            tcp,
            TransportLimits {
                max_requests_per_second: 0,
                ..TransportLimits::cli_loopback()
            },
        );
        let state = listener.state();
        let app = apply_limits(
            axum::Router::new().route("/mcp", axum::routing::post(|| async { "unreachable" })),
            state.clone(),
        );
        let stop = tokio_util::sync::CancellationToken::new();
        let graceful = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(graceful.cancelled_owned())
                .await
        });
        let published = super::super::PublishedEndpoint::publish(&root, port)?;

        let outcome = list_tools(&root).await;
        stop.cancel();
        state.stop_admission();
        server.await??;
        let token = published.token().to_owned();
        published.remove()?;
        std::fs::remove_dir_all(&root)?;

        let error = outcome.err().ok_or("rate-limited listing must fail")?;
        let message = error.to_string();
        assert!(matches!(error, LabError::RateLimited(_)), "{message}");
        assert!(message.contains("CLI endpoint request limit"), "{message}");
        assert!(
            message.contains(&format!(
                "{MAX} requests/second",
                MAX = crate::transport::MAX_CLI_REQUESTS_PER_SECOND
            )),
            "{message}"
        );
        assert!(!message.contains("no running spot-lab server"), "{message}");
        assert!(!message.contains(&token));
        Ok(())
    }

    #[test]
    fn proxy_configuration_must_exempt_loopback_before_the_token_is_sent() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        assert!(!proxy_intercepts_loopback(env(&[])));
        assert!(!proxy_intercepts_loopback(env(&[(
            "HTTPS_PROXY",
            "http://proxy:3128"
        )])));
        assert!(proxy_intercepts_loopback(env(&[(
            "HTTP_PROXY",
            "http://proxy:3128"
        )])));
        assert!(proxy_intercepts_loopback(env(&[
            ("all_proxy", "socks5://proxy:1080"),
            ("NO_PROXY", "localhost,example.com"),
        ])));
        assert!(!proxy_intercepts_loopback(env(&[
            ("http_proxy", "http://proxy:3128"),
            ("no_proxy", "localhost, 127.0.0.1"),
        ])));
        assert!(!proxy_intercepts_loopback(env(&[
            ("HTTP_PROXY", "http://proxy:3128"),
            ("NO_PROXY", "*"),
        ])));
    }

    #[test]
    fn tool_lines_carry_marker_and_first_sentence_only() {
        let schema = std::sync::Arc::new(JsonObject::new());
        let mut tool = Tool::new(
            "policy_write",
            "Create a policy.  Then append\nrevisions. More text.",
            schema,
        );
        assert_eq!(tool_line(&tool), "policy_write\twrite\tCreate a policy");
        tool.annotations = Some(rmcp::model::ToolAnnotations::new().read_only(true));
        assert_eq!(tool_line(&tool), "policy_write\tread\tCreate a policy");
        tool.annotations = Some(
            rmcp::model::ToolAnnotations::new()
                .read_only(false)
                .destructive(true),
        );
        assert_eq!(
            tool_line(&tool),
            "policy_write\tdestructive\tCreate a policy"
        );
        assert_eq!(
            first_sentence("Single clause without stop"),
            "Single clause without stop"
        );
        assert_eq!(first_sentence("Ends here."), "Ends here");
    }
}
