//! Tool envelope 1.0 at the MCP boundary: `next_cursor` fed back as `cursor`
//! walks a list without gaps or overlap, a parse failure names its field, and
//! `cursor` with its legacy input is refused.

use super::{LabMcpService, McpExposure, result_text};
use crate::contracts::{DecisionAnalysisSource, LabError};
use backcraft_market::market_data::UpbitClient;
use rmcp::model::{CallToolRequestParams, CallToolResult, object};
use rmcp::service::{Peer, RoleClient, ServiceError};
use rmcp::{ErrorData as McpError, ServiceExt};
use serde_json::{Value, json};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// The seeded paper and MOCK automation session of the decision-analysis fixture.
struct Sessions {
    paper: String,
    automation: String,
}

fn session_id(source: &DecisionAnalysisSource) -> String {
    match source {
        DecisionAnalysisSource::Paper { session_id } => session_id.as_str().to_owned(),
        DecisionAnalysisSource::Automation { session_id } => session_id.as_str().to_owned(),
    }
}

/// Run `body` against a desktop-exposure server over a seeded temporary database.
fn with_fixture<F, Fut>(body: F) -> TestResult
where
    F: FnOnce(Peer<RoleClient>, Sessions) -> Fut,
    Fut: std::future::Future<Output = Result<(), LabError>>,
{
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("backcraft-envelope-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let fixture = owner
            .handle()
            .call("seed_envelope_fixture", |store| {
                store.seed_decision_analysis_fixture()
            })
            .await?;
        let sessions = Sessions {
            paper: session_id(&fixture.paper_population.source),
            automation: session_id(&fixture.automation_population.source),
        };
        let upbit = UpbitClient::synthetic_local("http://127.0.0.1:1")?;
        let jobs = backcraft_runtime::jobs::JobRuntime::start(
            owner.handle(),
            upbit.clone(),
            root.clone(),
            None,
        )
        .await?;
        let service =
            LabMcpService::new(owner.handle(), upbit, jobs.service(), McpExposure::Desktop);
        let (server_transport, client_transport) = tokio::io::duplex(65_536);
        let server = tokio::spawn(async move {
            service
                .serve(server_transport)
                .await
                .map_err(|error| error.to_string())?
                .waiting()
                .await
                .map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        });
        let client = ().serve(client_transport).await?;
        let outcome = body(client.peer().clone(), sessions).await;
        let client_closed = client.cancel().await;
        let server_closed = server.await;
        let jobs_closed = jobs.shutdown().await;
        outcome?;
        client_closed?;
        server_closed?.map_err(std::io::Error::other)?;
        jobs_closed?;
        Ok::<(), Box<dyn std::error::Error>>(())
    });
    drop(runtime);
    let closed = owner.shutdown();
    let removed = std::fs::remove_dir_all(root);
    result?;
    closed?;
    removed?;
    Ok(())
}

async fn call(
    peer: &Peer<RoleClient>,
    tool: &str,
    arguments: Value,
) -> Result<CallToolResult, ServiceError> {
    let mut request = CallToolRequestParams::default();
    request.name = tool.to_owned().into();
    request.arguments = Some(object(arguments));
    peer.call_tool(request).await
}

async fn call_ok(peer: &Peer<RoleClient>, tool: &str, arguments: Value) -> Result<Value, LabError> {
    let result = call(peer, tool, arguments)
        .await
        .map_err(|error| LabError::Internal(format!("{tool}: {error}")))?;
    if result.is_error == Some(true) {
        return Err(LabError::Internal(format!(
            "{tool} refused: {}",
            result_text(result)
        )));
    }
    Ok(serde_json::from_str(&result_text(result))?)
}

/// Each kind of continuation: an offset, a cursor object and an event sequence.
#[test]
fn next_cursor_fed_back_as_cursor_walks_every_page_once() -> TestResult {
    with_fixture(|peer, sessions| async move {
        let walks = [
            (
                "automation_session_query",
                json!({"action": "decisions", "session_id": sessions.automation}),
                "intent_id",
            ),
            (
                "paper_session_query",
                json!({"action": "events", "session_id": sessions.paper}),
                "sequence",
            ),
            (
                "automation_session_query",
                json!({"action": "events", "session_id": sessions.automation}),
                "sequence",
            ),
        ];
        for (tool, request, key) in walks {
            let whole = call_ok(&peer, tool, request.clone()).await?;
            let expected: Vec<Value> = whole["items"]
                .as_array()
                .ok_or_else(|| LabError::Internal(format!("{tool} answered no items")))?
                .iter()
                .map(|item| item[key].clone())
                .collect();
            assert!(
                expected.len() >= 2,
                "{tool} {request}: fixture needs two records to page"
            );
            assert!(whole["next_cursor"].is_null(), "{tool}: one page holds all");

            let mut walked = Vec::new();
            let mut cursor = Value::Null;
            loop {
                let mut paged = request.clone();
                paged["limit"] = json!(1);
                if !cursor.is_null() {
                    paged["cursor"] = cursor;
                }
                let page = call_ok(&peer, tool, paged).await?;
                let items = page["items"].as_array().cloned().unwrap_or_default();
                assert_eq!(page["returned_count"], json!(items.len()), "{tool}");
                walked.extend(items.iter().map(|item| item[key].clone()));
                cursor = page["next_cursor"].clone();
                if cursor.is_null() {
                    break;
                }
                assert!(walked.len() <= expected.len(), "{tool} walks past its end");
            }
            assert_eq!(walked, expected, "{tool} {request}: pages skip or repeat");
        }
        Ok(())
    })
}

fn protocol_hint(result: Result<CallToolResult, ServiceError>) -> Result<Value, LabError> {
    match result {
        Err(ServiceError::McpError(McpError { data, .. })) => Ok(data.unwrap_or(Value::Null)),
        other => Err(LabError::Internal(format!(
            "expected a protocol error, got {other:?}"
        ))),
    }
}

#[test]
fn unparsable_arguments_name_the_field_and_the_schema_command() -> TestResult {
    with_fixture(|peer, _sessions| async move {
        for (tool, arguments, field, schema) in [
            (
                "paper_session_query",
                json!({"action": "events"}),
                "session_id",
                "backcraft tool-schema paper_session_query --action events",
            ),
            (
                "automation_session_query",
                json!({"action": "list", "bogus": 1}),
                "bogus",
                "backcraft tool-schema automation_session_query --action list",
            ),
            (
                "paper_session_query",
                json!({"action": "evnets"}),
                "action",
                "backcraft tool-schema paper_session_query",
            ),
            (
                "probe_upbit",
                json!({"cout": 2}),
                "cout",
                "backcraft tool-schema probe_upbit",
            ),
        ] {
            let hint = protocol_hint(call(&peer, tool, arguments).await)?;
            assert_eq!(hint["error_code"], "CONTRACT_PARSE", "{tool}: {hint}");
            assert_eq!(hint["retryable"], false, "{tool}");
            assert_eq!(hint["offending_field"], field, "{tool}: {hint}");
            assert!(
                hint["minimal_fix_hint"]
                    .as_str()
                    .is_some_and(|text| text.contains(&format!("`{schema}`"))),
                "{tool}: {hint}"
            );
        }
        Ok(())
    })
}

#[test]
fn cursor_with_its_legacy_input_is_refused() -> TestResult {
    with_fixture(|peer, sessions| async move {
        let paper = json!({"family": "paper", "session_id": sessions.paper});
        let period = json!({"start": "2026-01-01T00:00:00Z", "end": "2026-02-01T00:00:00Z"});
        // One tool per family; every refusal is `invalid_params` with the standard
        // hint, raised at the boundary before any database call.
        for (tool, arguments, legacy) in [
            (
                "paper_session_query",
                json!({"action": "events", "session_id": sessions.paper,
                    "cursor": {"sequence": 1}, "after_sequence": 1}),
                "after_sequence",
            ),
            (
                "automation_session_query",
                json!({"action": "decisions", "session_id": sessions.automation,
                    "cursor": 1, "offset": 1}),
                "offset",
            ),
            (
                "decision_analysis_query",
                json!({"action": "decisions", "page": {"cursor": 1, "offset": 1},
                    "selection": {
                        "population": {"source": paper, "period": period},
                        "fence": {"family": "paper", "as_of_sequence": 1}}}),
                "offset",
            ),
            (
                "dataset_query",
                json!({"action": "list", "cursor": 1, "offset": 1}),
                "offset",
            ),
            (
                "portfolio_backtest",
                json!({"action": "list", "cursor": 1, "offset": 1}),
                "offset",
            ),
            (
                "policy_query",
                json!({"action": "list", "cursor": "policy-a", "after_policy_id": "policy-b"}),
                "after_policy_id",
            ),
            (
                "result_query",
                json!({"action": "portfolio_equity", "run_id": "run-a",
                    "cursor": 1, "offset": 1}),
                "offset",
            ),
            (
                "research_suite",
                json!({"action": "list", "cursor": 1, "offset": 1}),
                "offset",
            ),
            (
                "collection_schedule",
                json!({"action": "list", "cursor": 1, "offset": 1}),
                "offset",
            ),
            (
                "storage_maintenance",
                json!({"action": "retention_candidates", "cutoff": "2026-01-01T00:00:00Z",
                    "keep_recent": 1, "cursor": 1, "offset": 1}),
                "offset",
            ),
        ] {
            let hint = protocol_hint(call(&peer, tool, arguments).await)?;
            assert_eq!(hint["error_code"], "INVALID_CONFIG", "{tool}: {hint}");
            assert_eq!(hint["offending_field"], "cursor", "{tool}: {hint}");
            assert_eq!(
                hint["requested"],
                format!("cursor and {legacy}"),
                "{tool}: {hint}"
            );
        }
        Ok(())
    })
}
