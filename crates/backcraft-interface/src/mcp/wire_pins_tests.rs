//! Digest pins of what MCP and desktop clients see; they name no crate path,
//! so they hold across a crate move. A change here is a client-visible change.

use super::{LabMcpService, McpExposure};
use backcraft_market::market_data::UpbitClient;
use backcraft_runtime::jobs::JobRuntime;
use backcraft_storage::storage::owner::DatabaseOwner;
use backcraft_upbit::upbit::UpbitExchangeService;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rmcp::ServerHandler as _;
use sha2::{Digest as _, Sha256};
use std::fmt::Write as _;
use std::future::IntoFuture as _;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const METADATA_URL: &str = "https://skybackcraft.store/.well-known/oauth-protected-resource";

/// The `initialize` result (server info, protocol version, capabilities,
/// instructions) and the tool list with schemas of every exposure.
/// Re-pinned for the binary rename: the only change was 35 mentions of
/// `spot-lab call|tools|tool-schema` becoming `backcraft …`. Re-pinned for the
/// optional `reentry_cooldown_bars` protection and risk settings and the
/// `REENTRY_COOLDOWN` reason code. Re-pinned for coin-flow acknowledgement:
/// `automation_session_write` gained the optional `expected_asset_deltas` and
/// its descriptions name coin flows. Re-pinned for the `trading_control`
/// description naming emergency clear and position release desktop-only.
/// Re-pinned for the session active window: `automation_session_write` gained
/// optional `active_from`/`active_until` on start, the `set_window` action and
/// a description of both (a window requires `hard_stop_loss_bps`; a buy is
/// sent only inside it); the `OUTSIDE_ACTIVE_WINDOW` reason code is new.
/// Re-pinned for Stage B Item 04: `automation_session_query` gained the
/// additive `period_review` action (bounded KST-day or UTC-range review pinned
/// to `AutomationReviewLedgerVersion`) and a concise description mention.
/// Re-pinned for Stage C Items 06 & 07: `automation_session_query` gained the
/// additive `trade_episodes` and `daily_settlement` actions with description
/// mentions, and CLI loopback/Desktop exposures gained the additive
/// `daily_debrief_receipt` tool (`AlexandriaDebriefReceipt` schema with
/// optional `source_digest_version`, `session_digests`, and
/// `supersedes_source_digest`).
/// Re-pinned for Stage D Items 08 & 05: `automation_session_write` gained
/// optional `approval_id` on `start`, `automation_session_query` gained
/// additive governance/capital actions (`approval_check`, `approval_get`,
/// `approvals`, `adoption_policy`, `adoption_audit`, `account_capital_cap`,
/// `session_capital`, `capital_allocations`, `capital_events`), and Desktop/
/// trading-control OAuth exposures gained additive `automation_adoption_write`
/// and `automation_capital_write` tools.
const MCP_SURFACE_DIGEST: &str = "9385f14bd8238c1b13ba8ef9969bed21e175647d43346534cc364a99a80564f3";

/// Method and path of every desktop API route, with the status the route and
/// the other method answer to a request without a valid body.
const DESKTOP_ROUTES_DIGEST: &str =
    "cbafd0502d490448cfa34f0e580f0f08250697997b03ec38908f0d554f64a6e6";

struct Root(std::path::PathBuf);

impl Root {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "backcraft-wire-pins-{label}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn mcp_initialize_and_tool_lists_are_pinned() -> TestResult {
    let root = Root::new("mcp")?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let jobs = JobRuntime::start(owner.handle(), upbit.clone(), root.0.clone(), None).await?;
    let build = |exposure, policy| {
        let (exchange, controllers) =
            UpbitExchangeService::new_mock_with_policy_and_send_gate(policy);
        LabMcpService::new_with_exchange_controllers(
            owner.handle(),
            upbit.clone(),
            jobs.service(),
            exposure,
            exchange,
            &controllers,
        )
    };
    let disabled = LiveExecutionPolicy::Disabled;
    let services = [
        ("local", build(McpExposure::Local, disabled)),
        ("public_no_auth", build(McpExposure::PublicNoAuth, disabled)),
        ("bearer", build(McpExposure::Bearer, disabled)),
        ("cli", build(McpExposure::Cli, disabled)),
        ("desktop", build(McpExposure::Desktop, disabled)),
        ("oauth", build(McpExposure::OAuth, disabled)),
        (
            "oauth_trading",
            build(McpExposure::OAuth, disabled).with_remote_trading_oauth(METADATA_URL.to_owned()),
        ),
    ];
    let mut surface = Vec::new();
    for (name, service) in &services {
        let mut tools = service.tool_router.list_all();
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        surface.push(serde_json::json!({
            "exposure": name,
            "initialize": serde_json::to_value(service.get_info())?,
            "tools": serde_json::to_value(&tools)?,
        }));
    }
    drop(services);
    jobs.shutdown().await?;
    owner.shutdown()?;
    let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&surface)?));
    assert_eq!(digest, MCP_SURFACE_DIGEST);
    Ok(())
}

#[tokio::test]
async fn desktop_api_route_table_is_pinned() -> TestResult {
    const ROUTES: &[(&str, &str)] = &[
        ("GET", "/desktop/ui/oauth-grants"),
        ("POST", "/desktop/ui/oauth-revoke"),
        ("POST", "/desktop/ui/run-chart-bundle"),
        ("POST", "/desktop/ui/run-ledger-csv"),
        ("POST", "/desktop/ui/policy-detail"),
        ("GET", "/desktop/ui/paper-overview"),
        ("POST", "/desktop/ui/paper-stop-all"),
        ("POST", "/desktop/ui/live-ops-bundle"),
        ("GET", "/desktop/ui/datasets-catalog"),
        ("POST", "/desktop/ui/storage-prune"),
        ("POST", "/desktop/ui/resource-delete"),
        ("GET", "/desktop/ui/policies-overview"),
        ("POST", "/desktop/ui/emergency-stop-clear"),
        ("POST", "/desktop/ui/position-release"),
    ];
    let root = Root::new("desktop")?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stop = tokio_util::sync::CancellationToken::new();
    let server = tokio::spawn(
        axum::serve(listener, super::desktop_api::router(owner.handle(), None))
            .with_graceful_shutdown(stop.clone().cancelled_owned())
            .into_future(),
    );
    let client = reqwest::Client::builder().no_proxy().build()?;
    let mut table = String::new();
    for (method, path) in ROUTES {
        let url = format!("http://{address}{path}");
        let (request, other) = if *method == "GET" {
            (client.get(&url), client.post(&url))
        } else {
            (client.post(&url).body("not json"), client.get(&url))
        };
        let status = request.send().await?.status().as_u16();
        let other_status = other.send().await?.status().as_u16();
        writeln!(table, "{method} {path} {status} {other_status}")?;
    }
    stop.cancel();
    server.await??;
    owner.shutdown()?;
    assert_eq!(
        format!("{:x}", Sha256::digest(table.as_bytes())),
        DESKTOP_ROUTES_DIGEST,
        "{table}"
    );
    Ok(())
}
