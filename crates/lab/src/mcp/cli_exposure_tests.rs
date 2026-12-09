use super::{LabMcpService, McpExposure, apply_tool_exposure_policy, result_text};
use crate::contracts::LabError;
use crate::database::DatabaseOwner;
use crate::jobs::JobRuntime;
use crate::market_data::UpbitClient;
use crate::upbit::UpbitExchangeService;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, object};
use std::collections::BTreeSet;

/// Private Upbit account, order and control tools, named literally so a change to
/// the shared constants cannot silently widen the CLI surface.
const PRIVATE_TOOLS: &[&str] = &[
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

    let desktop = exposed_names(McpExposure::Desktop);
    let expected = exposed_names(McpExposure::Local)
        .union(&desktop)
        .filter(|name| !PRIVATE_TOOLS.contains(&name.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>();
    assert_eq!(cli, expected);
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
        std::env::temp_dir().join(format!("spot-lab-mcp-cli-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::new()?;
    let jobs = JobRuntime::start(owner.handle(), upbit.clone(), root.clone(), None).await?;
    let service = LabMcpService::new_with_exchange(
        owner.handle(),
        upbit,
        jobs.service(),
        McpExposure::Cli,
        UpbitExchangeService::credential_free_mock(),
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
