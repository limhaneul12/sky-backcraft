//! Typed F09 MCP adapter over shared process-owned services.
//!
//! The adapter accepts only domain DTOs and opaque IDs. Long work is submitted to
//! the durable job runner; handlers never accept arbitrary SQL, URLs, paths, or code.

#![allow(clippy::unused_async_trait_impl)]

mod access;
mod automation_tools;
pub mod desktop_api;
mod exchange_tools;
mod market_tools;
mod operator_approval;
mod paper_tools;
mod public_job;
mod research_tools;
mod result_tools;
mod schema;
mod status_tools;
mod storage_tools;
mod tool_profile;
mod tool_result;

pub use access::McpExposure;
pub use operator_approval::DesktopGateAttestation;
pub use research_tools::{DatasetQueryAction, DatasetQueryParams, ProbeParams};
pub use result_tools::{ExportReportParams, ResultQueryParams, VerifyRunParams};
pub use tool_profile::{
    McpToolSideEffectProfile, tool_minimal_invocation_example, tool_side_effect_profile,
};
pub use tool_result::result_text;

use access::{apply_tool_exposure_policy, declare_oauth_tool_scopes, server_instructions};
use backcraft_market::market_data::UpbitClient;
use backcraft_runtime::control_services::{
    ExchangeControlServices, LiveOrderControlService, TradingControlService,
};
use backcraft_runtime::jobs::JobService;
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_upbit::upbit::UpbitExchangeService;
use rmcp::{
    ServerHandler,
    handler::server::router::tool::ToolRouter,
    model::{Implementation, ProtocolVersion, ServerCapabilities, ServerConfig},
    tool_handler,
};

/// Tools whose every call checks the verified `trading:read` grant.
const TRADING_READ_TOOL_NAMES: &[&str] = &[
    "upbit_account_balances",
    "upbit_order_chance",
    "upbit_order_get",
    "upbit_orders_open",
    "upbit_orders_closed",
    "automation_session_query",
    "live_status",
    "portfolio_overview",
];
const TRADING_CONTROL_TOOL_NAMES: &[&str] = &[
    "automation_adoption_write",
    "automation_capital_write",
    "automation_session_write",
    "live_order_control",
    "trading_control",
];
/// Shows the private feed only to a caller that holds `trading:read`.
const PRIVATE_FEED_TOOL_NAME: &str = "realtime_status";
/// Every exposure but the native desktop always refuses these, so no other lane
/// lists them.
const DESKTOP_ONLY_TOOL_NAMES: &[&str] = &["realtime_private_restart", "upbit_order_reconcile"];
/// Authoring and maintenance tools the Local and OAuth lanes do not serve; the
/// desktop and the CLI endpoint (`backcraft call`) do. The lanes derive from
/// `access::serves`; tests pin this list against them.
#[cfg(test)]
const CLI_ONLY_TOOL_NAMES: &[&str] = &[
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
use crate::contracts::TRADING_ACCESS_DENIED_MESSAGE;
const DESKTOP_TOOL_NAMES: &[&str] = &[
    "artifact_query",
    "automation_adoption_write",
    "automation_capital_write",
    "automation_session_query",
    "automation_session_write",
    "collect_data",
    "collection_schedule",
    "daily_debrief_receipt",
    "dataset_query",
    "decision_analysis_query",
    "export_report",
    "history_query",
    "job_control",
    "lab_status",
    "live_order_control",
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
    "realtime_private_restart",
    "realtime_status",
    "research_suite",
    "resource_delete_preview",
    "resource_hard_delete",
    "result_query",
    "run_backtests",
    "storage_maintenance",
    "trading_control",
    "upbit_account_balances",
    "upbit_order_chance",
    "upbit_order_get",
    "upbit_order_preview",
    "upbit_order_reconcile",
    "upbit_orders_closed",
    "upbit_orders_open",
    "verify_run",
];

#[derive(Clone)]
pub struct LabMcpService {
    tool_router: ToolRouter<Self>,
    upbit: UpbitClient,
    upbit_exchange: UpbitExchangeService,
    trading_control: TradingControlService,
    live_order_control: LiveOrderControlService,
    database: DatabaseHandle,
    jobs: JobService,
    exposure: McpExposure,
    remote_trading_enabled: bool,
    managed_send_gate_bound: bool,
    oauth_resource_metadata_url: Option<String>,
    operator_approver: operator_approval::OperatorApprover,
}

impl LabMcpService {
    /// Build the stateless adapter from process-wide storage, HTTP and job owners.
    #[cfg(test)]
    #[must_use]
    pub fn new(
        database: DatabaseHandle,
        upbit: UpbitClient,
        jobs: JobService,
        exposure: McpExposure,
    ) -> Self {
        let (upbit_exchange, controllers) = UpbitExchangeService::new_mock();
        Self::new_with_exchange_controllers(
            database,
            upbit,
            jobs,
            exposure,
            upbit_exchange,
            &controllers,
        )
    }

    /// Build the control services of a test exchange service from the
    /// controllers its constructor returned, then the adapter around them.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn new_with_exchange_controllers(
        database: DatabaseHandle,
        upbit: UpbitClient,
        jobs: JobService,
        exposure: McpExposure,
        upbit_exchange: UpbitExchangeService,
        controllers: &backcraft_upbit::upbit::ExchangeControllers,
    ) -> Self {
        let controls = ExchangeControlServices::new(
            database.with_priority_default(),
            &upbit_exchange,
            controllers,
        );
        Self::new_with_exchange(database, upbit, jobs, exposure, upbit_exchange, controls)
    }

    /// Build an adapter around the process-owned exchange service and the
    /// control services start-up built for it once.
    #[must_use]
    pub fn new_with_exchange(
        database: DatabaseHandle,
        upbit: UpbitClient,
        jobs: JobService,
        exposure: McpExposure,
        upbit_exchange: UpbitExchangeService,
        controls: ExchangeControlServices,
    ) -> Self {
        let managed_send_gate_bound = upbit_exchange.live_order_send_gate().is_some();
        let tool_router = Self::exposed_tool_router(exposure, false);
        let (trading_control, live_order_control) = controls.into_parts();
        Self {
            tool_router,
            upbit,
            upbit_exchange,
            trading_control,
            live_order_control,
            database,
            jobs,
            exposure,
            remote_trading_enabled: false,
            managed_send_gate_bound,
            oauth_resource_metadata_url: None,
            operator_approver: operator_approval::OperatorApprover::default(),
        }
    }

    /// Let this adapter issue operator approvals for trading-control commands
    /// through the process's issuer, each after checking the request's desktop
    /// gate attestation or OAuth `trading:control` grant. Without it, a start
    /// or resume carries no operator approval.
    #[must_use]
    pub fn with_operator_approval(
        mut self,
        issuer: std::sync::Arc<backcraft_runtime::control_services::OperatorApprovalIssuer>,
    ) -> Self {
        self.operator_approver = operator_approval::OperatorApprover::new(issuer);
        self
    }

    /// Enable remote trading scopes using the OAuth owner's validated metadata URL.
    #[must_use]
    pub fn with_remote_trading_oauth(mut self, resource_metadata_url: String) -> Self {
        self.remote_trading_enabled = true;
        self.oauth_resource_metadata_url = Some(resource_metadata_url);
        self.tool_router = Self::exposed_tool_router(self.exposure, true);
        for name in TRADING_READ_TOOL_NAMES {
            if let Some(route) = self.tool_router.map.get_mut(*name) {
                declare_oauth_tool_scopes(route, &["mcp", "trading:read"]);
            }
        }
        for name in TRADING_CONTROL_TOOL_NAMES {
            if let Some(route) = self.tool_router.map.get_mut(*name) {
                declare_oauth_tool_scopes(route, &["mcp", "trading:read", "trading:control"]);
            }
        }
        self
    }

    /// The tools `exposure` serves, with their invocation examples; the OAuth lane
    /// lists the trading-grant tools only when `remote_trading` is enabled.
    fn exposed_tool_router(exposure: McpExposure, remote_trading: bool) -> ToolRouter<Self> {
        let mut tool_router = Self::tool_router_with_examples();
        apply_tool_exposure_policy(exposure, remote_trading, &mut tool_router);
        tool_router
    }

    /// Every tool in the registry exactly as `tools/list` serves it, examples
    /// included. Each lane lists a subset of these, with the same input schemas.
    #[must_use]
    pub fn tool_catalog() -> Vec<rmcp::model::Tool> {
        Self::tool_router_with_examples().list_all()
    }

    fn tool_router_with_examples() -> ToolRouter<Self> {
        let mut tool_router = Self::tool_router();
        for (name, route) in &mut tool_router.map {
            if let Some(example) = tool_minimal_invocation_example(name.as_ref()) {
                let schema = std::sync::Arc::make_mut(&mut route.attr.input_schema);
                schema.insert("examples".to_owned(), serde_json::json!([example]));
            }
        }
        tool_router
    }

    /// Every tool this adapter implements, before an exposure policy removes any.
    fn tool_router() -> ToolRouter<Self> {
        Self::status_tool_router()
            + Self::market_tool_router()
            + Self::research_tool_router()
            + Self::result_tool_router()
            + Self::storage_tool_router()
            + Self::exchange_tool_router()
            + Self::paper_tool_router()
            + Self::automation_tool_router()
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for LabMcpService {
    fn get_info(&self) -> ServerConfig {
        let instructions = if matches!(self.exposure, McpExposure::Desktop) {
            "Native desktop account/order history, frozen MOCK/LIVE strategy sessions, durable trading admission, and shared live_order_control. Managed order sending starts OFF on every restart; enabling requires explicit confirmation and never starts or resumes a strategy. Raw live execute/test/cancel, withdrawals, arbitrary SQL, caller URLs, paths, and code execution are unavailable."
        } else if matches!(self.exposure, McpExposure::OAuth)
            && self.remote_trading_enabled
            && self.managed_send_gate_bound
        {
            "Owner-consented private account/order reads, supported strategy lifecycle, trading admission, and shared live_order_control. Managed full-trading OAuth consent turns the shared live-order send gate ON after owner-code approval and PKCE; this does not start or resume a strategy, and an already-running strategy may submit real orders. Every tool call still checks the verified grant, and risk and emergency controls remain separate. Raw live execute/test/cancel, withdrawals, arbitrary SQL, caller URLs, paths, and code execution are unavailable."
        } else if matches!(self.exposure, McpExposure::OAuth) && self.remote_trading_enabled {
            "Owner-consented private account/order reads, supported strategy lifecycle and trading admission. The managed OAuth live-order send gate is not configured on this server, so OAuth consent does not turn it ON. Every tool call still checks the verified grant, and risk and emergency controls remain separate. Raw live execute/test/cancel, withdrawals, arbitrary SQL, caller URLs, paths, and code execution are unavailable."
        } else if matches!(self.exposure, McpExposure::OAuth) {
            "Private trading lane without remote trading on this server: only realtime_status is listed, and it shows the private feed UNAVAILABLE. Raw live execute/test/cancel, withdrawals, arbitrary SQL, caller URLs, paths, and code execution are unavailable."
        } else if matches!(self.exposure, McpExposure::Local) {
            "Local MCP lane: only realtime_status is listed, and it shows the private feed UNAVAILABLE. Research runs through the local CLI lane. Private account/order/control tools, live order execution, arbitrary SQL, caller URLs, paths, and code execution are unavailable."
        } else {
            "Upbit public-data research lab. Private account/order/control tools and live order execution are unavailable on this exposure. Quant policies use immutable revisions; durable jobs are polled by ID. Arbitrary SQL, caller URLs, paths, and code execution are disabled."
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::from_build_env())
            .with_protocol_version(ProtocolVersion::V_2025_06_18)
            .with_instructions(server_instructions(self.exposure, instructions))
    }
}

#[cfg(test)]
mod cli_exposure_tests;
#[cfg(test)]
mod closure_tests;
#[cfg(test)]
mod envelope_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod trading_tests;
#[cfg(test)]
mod wire_pins_tests;
