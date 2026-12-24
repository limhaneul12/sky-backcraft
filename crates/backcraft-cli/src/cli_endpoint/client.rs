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
                "error": error.message,
                "hint": error.data,
            }))),
            Err(error) => Err(transport_failure(
                &format!("tools/call {name}"),
                &error.to_string(),
                &endpoint,
            )),
        });
    finish(client, called).await
}

const DEFS_REF_PREFIX: &str = "#/$defs/";

/// `tool-schema <tool> --action <name>`: the tool's input schema with its
/// `oneOf` (or `anyOf`) narrowed to the one variant whose discriminator is
/// `name`, only the `$defs` that variant can reach, and only the examples for
/// that value. The discriminator is the tool's single tag property, whatever its
/// name (`action`, `kind`, ...): a `const` or one-value `enum` string present in
/// every variant with a distinct value. The root closure (`properties`,
/// `additionalProperties`) is kept unchanged.
///
/// # Errors
/// `INVALID_CONFIG` when the tool has no tagged variants or no such value;
/// `INTERNAL` when the schema references a `$defs` entry it does not define.
pub fn action_schema(
    tool: &str,
    schema: &JsonObject,
    action: &str,
) -> Result<serde_json::Value, LabError> {
    let (union, variants) = ["oneOf", "anyOf"]
        .into_iter()
        .find_map(|union| {
            let variants = schema.get(union)?.as_array()?;
            Some((union, variants.as_slice()))
        })
        .unwrap_or(("oneOf", &[][..]));
    let Some(discriminator) = discriminator(variants) else {
        return Err(LabError::InvalidConfig(format!(
            "tool {tool} has no action variants (no oneOf/anyOf variants share one tag property); run `backcraft tool-schema {tool}` without --action"
        )));
    };
    let variants = variants
        .iter()
        .filter_map(|variant| variant_tag(variant, discriminator).map(|name| (name, variant)))
        .collect::<Vec<_>>();
    let Some((_, selected)) = variants.iter().find(|(name, _)| *name == action) else {
        let known = variants
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(LabError::InvalidConfig(format!(
            "tool {tool} has no {discriminator} {action}; its {discriminator}s are: {known}"
        )));
    };
    let mut narrowed = schema.clone();
    let definitions = narrowed.remove("$defs");
    narrowed.insert(union.to_owned(), serde_json::json!([selected]));
    if let Some(serde_json::Value::Array(examples)) = narrowed.remove("examples") {
        let kept = examples
            .into_iter()
            .filter(|example| {
                example
                    .get(discriminator)
                    .and_then(serde_json::Value::as_str)
                    == Some(action)
            })
            .collect::<Vec<_>>();
        if !kept.is_empty() {
            narrowed.insert("examples".to_owned(), serde_json::Value::Array(kept));
        }
    }
    let mut pending = Vec::new();
    collect_definition_refs(&serde_json::Value::Object(narrowed.clone()), &mut pending);
    let mut reachable = serde_json::Map::new();
    while let Some(name) = pending.pop() {
        if reachable.contains_key(&name) {
            continue;
        }
        let definition = definitions
            .as_ref()
            .and_then(|definitions| definitions.get(&name))
            .ok_or_else(|| {
                LabError::Internal(format!(
                    "tool {tool} schema references undefined $defs/{name}"
                ))
            })?;
        collect_definition_refs(definition, &mut pending);
        reachable.insert(name, definition.clone());
    }
    if !reachable.is_empty() {
        narrowed.insert("$defs".to_owned(), serde_json::Value::Object(reachable));
    }
    Ok(serde_json::Value::Object(narrowed))
}

/// `tool-schema <tool> --actions`: one `name<TAB>first sentence` line per tagged
/// variant, in schema order; a variant without a description prints an empty one.
///
/// # Errors
/// `INVALID_CONFIG` when the tool has no tagged variants.
pub fn action_listing(tool: &str, schema: &JsonObject) -> Result<String, LabError> {
    let variants = ["oneOf", "anyOf"]
        .into_iter()
        .find_map(|union| schema.get(union)?.as_array())
        .map_or(&[][..], Vec::as_slice);
    let Some(discriminator) = discriminator(variants) else {
        return Err(LabError::InvalidConfig(format!(
            "tool {tool} has no action variants (no oneOf/anyOf variants share one tag property); run `backcraft tool-schema {tool}` without --actions"
        )));
    };
    Ok(variants
        .iter()
        .filter_map(|variant| {
            let name = variant_tag(variant, discriminator)?;
            let description = variant
                .get("description")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            Some(format!("{name}\t{}\n", first_sentence(description)))
        })
        .collect())
}

/// The single property that tags every variant with a distinct string value.
/// When several properties qualify, `action` is preferred; otherwise none is.
fn discriminator(variants: &[serde_json::Value]) -> Option<&str> {
    let first = variants.first()?.get("properties")?.as_object()?;
    let candidates = first
        .keys()
        .map(String::as_str)
        .filter(|property| {
            let mut seen = std::collections::BTreeSet::new();
            variants.iter().all(|variant| {
                variant_tag(variant, property).is_some_and(|value| seen.insert(value))
            })
        })
        .collect::<Vec<_>>();
    match candidates.as_slice() {
        [only] => Some(*only),
        several => several
            .iter()
            .copied()
            .find(|property| *property == "action"),
    }
}

/// The `property` tag of one tagged-union variant (`const`, or a one-value `enum`).
fn variant_tag<'a>(variant: &'a serde_json::Value, property: &str) -> Option<&'a str> {
    let tag = variant.get("properties")?.get(property)?;
    tag.get("const")
        .and_then(serde_json::Value::as_str)
        .or_else(|| match tag.get("enum")?.as_array()?.as_slice() {
            [only] => only.as_str(),
            _ => None,
        })
}

fn collect_definition_refs(value: &serde_json::Value, names: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(object) => {
            for (key, nested) in object {
                if key == "$ref"
                    && let Some(name) = nested
                        .as_str()
                        .and_then(|reference| reference.strip_prefix(DEFS_REF_PREFIX))
                {
                    names.push(name.split('/').next().unwrap_or(name).to_owned());
                } else {
                    collect_definition_refs(nested, names);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_definition_refs(item, names);
            }
        }
        _ => {}
    }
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

/// A tool refusal is `{"tool","code","error","hint"}`: `code` is the JSON-RPC code of a
/// protocol error and null for a tool-result error; `error` is always a string; `hint`
/// is the structured body (the hint object, or the error text when it is JSON).
fn call_outcome(name: &str, result: CallToolResult) -> CallOutcome {
    let is_error = result.is_error == Some(true);
    let structured = result.structured_content.clone();
    let text = backcraft_interface::mcp::result_text(result);
    if is_error {
        let hint = structured.or_else(|| serde_json::from_str(&text).ok());
        CallOutcome::ToolError(serde_json::json!({
            "tool": name,
            "code": null,
            "error": text,
            "hint": hint,
        }))
    } else {
        CallOutcome::Success(structured.unwrap_or_else(|| {
            serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
        }))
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

/// rmcp displays a failed send as `Transport [<name>] error: <cause>`. From 3.8 the
/// cause of a 429 is `HttpStatusError` (`HTTP 429`, no body); other rejections are
/// `unexpected server response: HTTP <status>: <body>`.
const RMCP_TRANSPORT_ERROR_MARKER: &str = "] error: ";
const RMCP_UNEXPECTED_RESPONSE_PREFIX: &str = "unexpected server response: ";

/// Whether rmcp's first transport error carries status 429; text inside the
/// response body that follows it is never inspected.
fn rejected_as_too_many_requests(detail: &str) -> bool {
    detail
        .split_once(RMCP_TRANSPORT_ERROR_MARKER)
        .is_some_and(|(_, cause)| {
            cause
                .strip_prefix(RMCP_UNEXPECTED_RESPONSE_PREFIX)
                .unwrap_or(cause)
                .starts_with("HTTP 429")
        })
}

/// A server that answered but refused a request. HTTP 429 is the CLI listener's
/// transport admission limit; the rmcp rejection text is the only shape
/// available without naming rmcp's private reqwest version.
fn transport_failure(operation: &str, detail: &str, endpoint: &CliEndpoint) -> LabError {
    let root = endpoint.data_root().display();
    if rejected_as_too_many_requests(detail) {
        let limits = backcraft_interface::transport::TransportLimits::cli_loopback();
        return LabError::RateLimited(format!(
            "the backcraft server owning data root {root} refused {operation}: the CLI endpoint request limit ({} requests/second, {} in flight) was reached; retry shortly",
            limits.max_requests_per_second, limits.max_inflight_requests
        ));
    }
    LabError::NetworkUnavailable(format!(
        "the backcraft server owning data root {root} did not complete {operation}: {}",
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
///
/// rmcp builds its own reqwest 0.13 client and that type cannot be named here
/// without a second reqwest dependency, so a proxy-free client cannot be
/// injected; this guard mirrors the matcher in `Cargo.lock` instead (reqwest
/// 0.13.5 without `system-proxy`, hyper-util 0.1.21 `NoProxy`). That matcher
/// checks an IP host only against IP and CIDR entries: `*` and host names are
/// domain entries and never exempt `127.0.0.1`, so only exact loopback entries
/// count here.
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
        .any(|entry| matches!(entry, "127.0.0.1" | "127.0.0.1/32" | "127.0.0.0/8"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rate_limited_endpoint_reports_the_cli_request_limit_plainly()
    -> Result<(), Box<dyn std::error::Error>> {
        use backcraft_interface::transport::{BoundedListener, TransportLimits, apply_limits};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("backcraft-cli-rate-{}-{nonce}", std::process::id()));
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
                MAX = backcraft_interface::transport::MAX_CLI_REQUESTS_PER_SECOND
            )),
            "{message}"
        );
        assert!(
            !message.contains("no running backcraft server"),
            "{message}"
        );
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
        // hyper-util files `*` under domains, which never match an IP host.
        assert!(proxy_intercepts_loopback(env(&[
            ("HTTP_PROXY", "http://proxy:3128"),
            ("NO_PROXY", "*"),
        ])));
        assert!(!proxy_intercepts_loopback(env(&[
            ("ALL_PROXY", "http://proxy:3128"),
            ("NO_PROXY", "127.0.0.0/8"),
        ])));
    }

    #[test]
    fn action_schema_keeps_one_variant_its_reachable_defs_and_its_examples() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"action": {}, "id": {}, "spec": {}},
            "additionalProperties": false,
            "oneOf": [
                {"properties": {"action": {"const": "get"}, "id": {"$ref": "#/$defs/Id"}},
                 "required": ["action", "id"], "not": {"anyOf": [{"required": ["spec"]}]}},
                {"properties": {"action": {"type": "string", "enum": ["create"]}, "spec": {"$ref": "#/$defs/Spec"}},
                 "required": ["action", "spec"]}
            ],
            "$defs": {
                "Id": {"type": "string"},
                "Spec": {"type": "object", "properties": {"leg": {"$ref": "#/$defs/Leg"}}},
                "Leg": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Spec"}}},
                "Unused": {"type": "null"}
            },
            "examples": [{"action": "get", "id": "x"}, {"action": "create", "spec": {}}]
        });
        let serde_json::Value::Object(schema) = schema else {
            panic!("fixture is an object");
        };
        let get = action_schema("fixture", &schema, "get").expect("get variant");
        assert_eq!(get["oneOf"].as_array().map(Vec::len), Some(1));
        assert_eq!(get["oneOf"][0]["properties"]["action"]["const"], "get");
        assert_eq!(get["$defs"], serde_json::json!({"Id": {"type": "string"}}));
        assert_eq!(
            get["examples"],
            serde_json::json!([{"action": "get", "id": "x"}])
        );
        assert_eq!(get["additionalProperties"], false);
        assert_eq!(get["properties"], schema["properties"]);

        let create = action_schema("fixture", &schema, "create").expect("create variant");
        let defs = create["$defs"].as_object().expect("defs");
        assert_eq!(
            defs.keys()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>(),
            ["Leg", "Spec"].into_iter().collect()
        );

        let unknown =
            action_schema("fixture", &schema, "delete").expect_err("unknown action must fail");
        assert!(matches!(unknown, LabError::InvalidConfig(_)));
        assert!(
            unknown.to_string().contains("its actions are: get, create"),
            "{unknown}"
        );

        let plain = serde_json::Map::from_iter([("type".to_owned(), serde_json::json!("object"))]);
        let untagged = action_schema("plain", &plain, "get").expect_err("no variants");
        assert!(
            untagged.to_string().contains("has no action variants"),
            "{untagged}"
        );

        let mut dangling = schema.clone();
        dangling.remove("$defs");
        assert!(matches!(
            action_schema("fixture", &dangling, "get"),
            Err(LabError::Internal(_))
        ));
    }

    #[test]
    fn action_listing_prints_name_tab_first_sentence_and_tolerates_missing_docs() {
        let schema = serde_json::json!({
            "oneOf": [
                {"description": "Read one thing.\nSecond sentence. Third.",
                 "properties": {"action": {"const": "get"}}},
                {"properties": {"action": {"type": "string", "enum": ["create"]}}}
            ]
        });
        let serde_json::Value::Object(schema) = schema else {
            panic!("fixture is an object");
        };
        assert_eq!(
            action_listing("fixture", &schema).expect("listing"),
            "get\tRead one thing\ncreate\t\n"
        );
        let plain = serde_json::Map::from_iter([("type".to_owned(), serde_json::json!("object"))]);
        assert!(action_listing("plain", &plain).is_err());
    }

    #[test]
    fn action_schema_selects_by_the_single_discriminator_whatever_its_name() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"kind": {}, "run_id": {}, "policy_id": {}},
            "anyOf": [
                {"properties": {"kind": {"const": "run"}, "run_id": {"$ref": "#/$defs/RunId"},
                                "note": {"const": "same"}},
                 "required": ["kind", "run_id"]},
                {"properties": {"kind": {"enum": ["policy"]}, "policy_id": {"type": "string"},
                                "note": {"const": "same"}},
                 "required": ["kind", "policy_id"]}
            ],
            "$defs": {"RunId": {"type": "string"}},
            "examples": [{"kind": "run", "run_id": "r"}, {"kind": "policy", "policy_id": "p"}]
        });
        let serde_json::Value::Object(schema) = schema else {
            panic!("fixture is an object");
        };
        // `note` is constant in every variant but not distinct, so `kind` is the tag.
        let run = action_schema("delete", &schema, "run").expect("run variant");
        assert_eq!(run["anyOf"].as_array().map(Vec::len), Some(1));
        assert_eq!(run["anyOf"][0]["properties"]["kind"]["const"], "run");
        assert_eq!(
            run["$defs"],
            serde_json::json!({"RunId": {"type": "string"}})
        );
        assert_eq!(
            run["examples"],
            serde_json::json!([{"kind": "run", "run_id": "r"}])
        );
        let policy = action_schema("delete", &schema, "policy").expect("policy variant");
        assert!(policy.get("$defs").is_none());

        let unknown = action_schema("delete", &schema, "dataset").expect_err("unknown kind");
        assert!(matches!(unknown, LabError::InvalidConfig(_)));
        assert!(
            unknown
                .to_string()
                .contains("has no kind dataset; its kinds are: run, policy"),
            "{unknown}"
        );
    }

    #[test]
    fn only_the_rmcp_status_marker_identifies_a_rate_limit() {
        assert!(rejected_as_too_many_requests(
            "Send message error Transport [rmcp::transport::worker::WorkerTransport] error: unexpected server response: HTTP 429 Too Many Requests: {\"error\":\"rate\"}, when send initialize request"
        ));
        assert!(!rejected_as_too_many_requests(
            "unexpected server response: HTTP 500 Internal Server Error: upstream said HTTP 429 Too Many Requests"
        ));
        assert!(!rejected_as_too_many_requests(
            "unexpected server response: HTTP 500 Internal Server Error: unexpected server response: HTTP 429 x"
        ));
        assert!(!rejected_as_too_many_requests(
            "tool said HTTP 429 Too Many Requests"
        ));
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
