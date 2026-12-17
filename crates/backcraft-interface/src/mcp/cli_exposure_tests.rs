use super::{
    CLI_ONLY_TOOL_NAMES, LabMcpService, McpExposure, apply_tool_exposure_policy, result_text,
    tool_minimal_invocation_example,
};
use crate::contracts::LabError;
use backcraft_market::market_data::UpbitClient;
use backcraft_runtime::jobs::JobRuntime;
use backcraft_storage::storage::owner::DatabaseOwner;
use backcraft_upbit::upbit::UpbitExchangeService;
use rmcp::model::{CallToolRequestParams, ErrorCode, object};
use rmcp::{ServiceError, ServiceExt};
use std::collections::BTreeSet;

/// Private Upbit account, order and control tools, named literally so a change to
/// the shared constants cannot silently widen the CLI surface.
const PRIVATE_TOOLS: &[&str] = &[
    "automation_adoption_write",
    "automation_capital_write",
    "automation_session_query",
    "automation_session_write",
    "live_order_control",
    "realtime_private_restart",
    "trading_control",
    "upbit_account_balances",
    "upbit_order_chance",
    "upbit_order_get",
    "upbit_order_preview",
    "upbit_order_reconcile",
    "upbit_order_test",
    "upbit_orders_closed",
    "upbit_orders_open",
];

/// The complete CLI lane, named literally: adding a tool to it must edit this list.
const CLI_TOOLS: &[&str] = &[
    "artifact_query",
    "collect_data",
    "collection_schedule",
    "daily_debrief_receipt",
    "dataset_query",
    "decision_analysis_query",
    "export_report",
    "history_query",
    "job_control",
    "lab_status",
    "live_status",
    "market_catalog_query",
    "market_microstructure_query",
    "paper_review_query",
    "paper_session_query",
    "paper_session_write",
    "plan_backtest",
    "policy_delete_query",
    "policy_delete_write",
    "policy_query",
    "policy_write",
    "portfolio_backtest",
    "portfolio_overview",
    "preflight_backtest",
    "probe_upbit",
    "realtime_status",
    "research_suite",
    "resource_delete_preview",
    "resource_hard_delete",
    "result_query",
    "run_backtests",
    "storage_maintenance",
    "verify_run",
];

/// Authoring/maintenance tools removed from every public exposure, named literally.
const AUTHORING_TOOLS: &[&str] = &[
    "collection_schedule",
    "daily_debrief_receipt",
    "paper_review_query",
    "paper_session_write",
    "plan_backtest",
    "policy_write",
    "portfolio_backtest",
    "preflight_backtest",
    "research_suite",
    "resource_delete_preview",
    "resource_hard_delete",
    "storage_maintenance",
];

const PUBLIC_EXPOSURES: [McpExposure; 4] = [
    McpExposure::Local,
    McpExposure::PublicNoAuth,
    McpExposure::Bearer,
    McpExposure::OAuth,
];

fn exposed_names(exposure: McpExposure) -> BTreeSet<String> {
    let mut router = LabMcpService::tool_router();
    apply_tool_exposure_policy(exposure, &mut router);
    router.map.keys().map(ToString::to_string).collect()
}

#[test]
fn cli_exposure_omits_every_private_trading_tool_and_keeps_the_rest() {
    let cli = exposed_names(McpExposure::Cli);
    for private in PRIVATE_TOOLS
        .iter()
        .chain(super::TRADING_READ_TOOL_NAMES)
        .chain(super::TRADING_CONTROL_TOOL_NAMES)
    {
        assert!(!cli.contains(*private), "CLI exposure lists {private}");
    }
    assert!(cli.iter().all(|name| !name.starts_with("upbit_")));

    let expected = CLI_TOOLS
        .iter()
        .map(ToString::to_string)
        .collect::<BTreeSet<_>>();
    assert_eq!(cli, expected);
    let mut catalog = super::CLI_TOOL_NAMES.to_vec();
    catalog.sort_unstable();
    assert_eq!(
        catalog, CLI_TOOLS,
        "the CLI allow-list constant is pinned literally"
    );
    for kept in [
        "decision_analysis_query",
        "lab_status",
        "paper_session_write",
        "policy_write",
        "research_suite",
        "resource_hard_delete",
    ] {
        assert!(cli.contains(kept), "CLI exposure omitted {kept}");
    }
    assert_eq!(McpExposure::Cli.auth_name(), "cli_bearer");
    assert!(!McpExposure::Cli.public_no_auth());
}

#[tokio::test]
async fn cli_exposure_cannot_call_private_tools_or_read_automation_analysis()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("backcraft-mcp-cli-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?;
    let jobs = JobRuntime::start(owner.handle(), upbit.clone(), root.clone(), None).await?;
    let (service_exchange, service_controllers) = UpbitExchangeService::credential_free_mock();
    let service = LabMcpService::new_with_exchange_controllers(
        owner.handle(),
        upbit,
        jobs.service(),
        McpExposure::Cli,
        service_exchange,
        &service_controllers,
    );
    let (server_transport, client_transport) = tokio::io::duplex(65_536);
    let server = tokio::spawn(async move {
        let running = service
            .serve(server_transport)
            .await
            .map_err(|error| error.to_string())?;
        running.waiting().await.map_err(|error| error.to_string())?;
        Ok::<(), String>(())
    });
    let client = ().serve(client_transport).await?;

    let outcome = async {
        let listed = client
            .list_all_tools()
            .await?
            .into_iter()
            .map(|tool| tool.name.to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(listed, exposed_names(McpExposure::Cli));

        for private in PRIVATE_TOOLS {
            let mut request = CallToolRequestParams::default();
            request.name = (*private).into();
            request.arguments = Some(object(serde_json::json!({})));
            assert!(
                client.call_tool(request).await.is_err(),
                "{private} must not be routable on the CLI exposure"
            );
        }

        let mut analysis = CallToolRequestParams::default();
        analysis.name = "decision_analysis_query".into();
        analysis.arguments = Some(object(serde_json::json!({
            "action": "overview",
            "population": {
                "source": {"family": "automation", "session_id": "analysis-private-fixture"},
                "period": {"start": "2026-10-01T00:00:00Z", "end": "2026-11-01T00:00:00Z"}
            }
        })));
        let denied = client.call_tool(analysis).await?;
        assert_eq!(denied.is_error, Some(true));
        assert!(result_text(denied).contains(super::TRADING_ACCESS_DENIED_MESSAGE));

        // Listed for discovery, but the LIVE projections refuse the CLI exposure.
        for projection in super::CLI_LISTED_TRADING_READ_TOOL_NAMES {
            let mut request = CallToolRequestParams::default();
            request.name = (*projection).into();
            request.arguments = Some(object(serde_json::json!({})));
            let denied = client.call_tool(request).await?;
            assert_eq!(denied.is_error, Some(true), "{projection}");
            assert!(result_text(denied).contains(super::TRADING_ACCESS_DENIED_MESSAGE));
        }

        let mut status = CallToolRequestParams::default();
        status.name = "lab_status".into();
        let status: serde_json::Value =
            serde_json::from_str(&result_text(client.call_tool(status).await?))?;
        assert_eq!(status["transport"]["auth"], "cli_bearer");
        assert_eq!(status["transport"]["public_no_auth"], false);
        assert_eq!(
            status["scope"]["private_api"],
            "UNAVAILABLE_ON_THIS_EXPOSURE"
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let cancelled = client.cancel().await;
    let transport_result = server.await?;
    let jobs_closed = jobs.shutdown().await;
    let owner_closed = owner.shutdown();
    let _ignored = std::fs::remove_dir_all(&root);
    outcome?;
    cancelled?;
    transport_result.map_err(LabError::Internal)?;
    jobs_closed?;
    owner_closed?;
    Ok(())
}

#[test]
fn authoring_tools_are_removed_from_public_exposures_only() {
    let mut constant = CLI_ONLY_TOOL_NAMES.to_vec();
    constant.sort_unstable();
    assert_eq!(constant, AUTHORING_TOOLS);
    for exposure in PUBLIC_EXPOSURES {
        let names = exposed_names(exposure);
        for tool in AUTHORING_TOOLS {
            assert!(!names.contains(*tool), "{exposure:?} still routes {tool}");
        }
        assert!(names.contains("lab_status"), "{exposure:?} lost lab_status");
        assert!(
            names.contains("decision_analysis_query"),
            "{exposure:?} lost decision analysis"
        );
    }
    for exposure in [McpExposure::Desktop, McpExposure::Cli] {
        let names = exposed_names(exposure);
        for tool in AUTHORING_TOOLS {
            assert!(names.contains(*tool), "{exposure:?} must keep {tool}");
        }
        assert!(names.contains("decision_analysis_query"));
    }
}

/// Over the MCP protocol: each public exposure neither lists nor routes the
/// authoring tools (rmcp's `tool not found`) and its instructions point at
/// `backcraft call`; Desktop and Cli list them and dispatch to their handlers.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one protocol matrix covers all six exposures against the same eleven tools"
)]
async fn authoring_tools_are_unlisted_and_unroutable_on_public_exposures()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-authoring-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?;
    let jobs = JobRuntime::start(owner.handle(), upbit.clone(), root.clone(), None).await?;

    let outcome = async {
        for exposure in PUBLIC_EXPOSURES
            .into_iter()
            .chain([McpExposure::Desktop, McpExposure::Cli])
        {
            let public = PUBLIC_EXPOSURES.contains(&exposure);
            let (service_exchange, service_controllers) =
                UpbitExchangeService::credential_free_mock();
            let service = LabMcpService::new_with_exchange_controllers(
                owner.handle(),
                upbit.clone(),
                jobs.service(),
                exposure,
                service_exchange,
                &service_controllers,
            );
            let (server_transport, client_transport) = tokio::io::duplex(65_536);
            let server = tokio::spawn(async move {
                let running = service
                    .serve(server_transport)
                    .await
                    .map_err(|error| error.to_string())?;
                running.waiting().await.map_err(|error| error.to_string())?;
                Ok::<(), String>(())
            });
            let client = ().serve(client_transport).await?;
            let checked = async {
                let instructions = client
                    .peer_info()
                    .and_then(|info| info.instructions.clone())
                    .unwrap_or_default();
                assert_eq!(
                    instructions.contains("backcraft call <tool> --request <file>"),
                    public,
                    "{exposure:?} instructions: {instructions}"
                );
                if public {
                    for tool in AUTHORING_TOOLS {
                        assert!(
                            instructions.contains(tool),
                            "{exposure:?} instructions omit {tool}"
                        );
                    }
                }
                let listed = client
                    .list_all_tools()
                    .await?
                    .into_iter()
                    .map(|tool| tool.name.to_string())
                    .collect::<BTreeSet<_>>();
                for tool in AUTHORING_TOOLS {
                    assert_eq!(
                        listed.contains(*tool),
                        !public,
                        "{exposure:?} listing of {tool}"
                    );
                    let mut request = CallToolRequestParams::default();
                    request.name = (*tool).into();
                    request.arguments = Some(object(serde_json::json!({})));
                    let not_found = matches!(
                        client.call_tool(request).await,
                        Err(ServiceError::McpError(ref error))
                            if error.code == ErrorCode::INVALID_PARAMS
                                && error.message == "tool not found"
                    );
                    assert_eq!(not_found, public, "{exposure:?} routing of {tool}");
                }
                if !public {
                    let mut preflight = CallToolRequestParams::default();
                    preflight.name = "preflight_backtest".into();
                    preflight.arguments = Some(object(
                        tool_minimal_invocation_example("preflight_backtest")
                            .ok_or("preflight example is missing")?,
                    ));
                    let result = client.call_tool(preflight).await?;
                    let failed = result.is_error == Some(true);
                    assert!(!failed, "{exposure:?}: {}", result_text(result));
                }
                let mut status = CallToolRequestParams::default();
                status.name = "lab_status".into();
                let status: serde_json::Value =
                    serde_json::from_str(&result_text(client.call_tool(status).await?))?;
                let expected: &[&str] = if public { AUTHORING_TOOLS } else { &[] };
                assert_eq!(status["cli_only_tools"], serde_json::json!(expected));
                Ok::<(), Box<dyn std::error::Error>>(())
            }
            .await;
            let cancelled = client.cancel().await;
            let transport_result = server.await?;
            checked?;
            cancelled?;
            transport_result.map_err(LabError::Internal)?;
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let jobs_closed = jobs.shutdown().await;
    let owner_closed = owner.shutdown();
    let _ignored = std::fs::remove_dir_all(&root);
    outcome?;
    jobs_closed?;
    owner_closed?;
    Ok(())
}
