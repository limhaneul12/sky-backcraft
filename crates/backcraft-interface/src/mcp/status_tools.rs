//! Server and feed status tools: lab identity and limits, realtime health and
//! the desktop-only private feed restart.

use super::CLI_ONLY_TOOL_NAMES;
use super::LabMcpService;
use super::access::{McpExposure, removes_cli_only_tools};
use super::public_job::MAX_PUBLIC_JOB_ATTEMPTS;
use super::research_tools::MAX_DATASET_PAGE_RECORDS;
use super::tool_result::{result_or_error, text_result, tool_error};
use crate::contracts::MAX_EXPERIMENT_MARKETS;
use rmcp::{
    ErrorData as McpError, RoleServer, model::CallToolResult, service::RequestContext, tool,
    tool_router,
};

#[tool_router(router = status_tool_router, vis = "pub(super)")]
impl LabMcpService {
    #[tool(
        description = "Current market connection health and authorized private feed health; no account facts or credentials. The private feed is shown only to a caller that may read private trading data (the desktop, or OAuth with trading:read); every other caller, the CLI lane (`backcraft call`) included, always gets private state UNAVAILABLE with zero counters. That UNAVAILABLE says nothing about the real connection and does not mean disconnected: read the real state from the desktop or an OAuth trading:read session.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn realtime_status(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let mut status = self.jobs.realtime_status();
        if self.require_trading_read(&context).is_err() {
            status.private = crate::contracts::RealtimeFeedStatus::unavailable();
        }
        text_result(&status)
    }
    #[tool(
        description = "Restart the native private account WebSocket and its order and asset subscriptions. Transient disconnects already reconnect automatically with jittered backoff (see realtime_status private.retry); use this after an authentication failure has been fixed, or when the lane is stopped. Restarts are limited to one per 15 seconds; an earlier call returns RATE_LIMITED with retry_after_ms and starts nothing. Desktop only: any other exposure gets an error and restarts nothing.",
        annotations(
            title = "Restart Private Account WebSocket",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn realtime_private_restart(&self) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_private_exchange_access() {
            return tool_error(&error);
        }
        result_or_error(
            self.jobs
                .restart_private_realtime()
                .await
                .map(|()| serde_json::json!({ "accepted": true })),
        )
    }

    #[tool(
        description = "Lab version, implemented capabilities, exposure mode and fixed resource limits",
        annotations(
            title = "Lab Status",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn lab_status(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let jobs = match self.jobs.status().await {
            Ok(status) => status,
            Err(error) => return tool_error(&error),
        };
        let storage = match self
            .database
            .call("storage_accounting", move |store| {
                store.storage_accounting()
            })
            .await
        {
            Ok(value) => value,
            Err(error) => return tool_error(&error),
        };
        let build = match crate::server_build::server_build() {
            Ok(build) => build,
            Err(error) => return tool_error(&error),
        };
        let verification_receipt = build.verification_receipt;
        let implementation_status = if verification_receipt.is_some() {
            "VERIFIED"
        } else {
            "IMPLEMENTED_UNVERIFIED"
        };
        let cli_only_tools: &[&str] = if removes_cli_only_tools(self.exposure) {
            CLI_ONLY_TOOL_NAMES
        } else {
            &[]
        };
        let status = serde_json::json!({
            "lab": "sky-backcraft",
            "package": build.package,
            "version": build.version,
            "code_revision": (build.identity.git_revision != "unknown")
                .then_some(build.identity.git_revision),
            "source_digest": build.identity.source_sha256,
            "lockfile_digest": build.identity.lockfile_sha256,
            "toolchain": build.identity.toolchain,
            "schema_version": crate::contracts::SCHEMA_VERSION,
            "tool_envelope_version": crate::contracts::TOOL_ENVELOPE_VERSION,
            "engine_version": crate::contracts::ENGINE_VERSION,
            "rounding_version": crate::contracts::ROUNDING_VERSION,
            "normalizer_version": crate::contracts::NORMALIZER_VERSION,
            "sqlite_version": rusqlite::version(),
            "implementation_status": implementation_status,
            "verification_receipt": verification_receipt,
            "implemented": {
                "contracts": true,
                "market_data_upbit": true,
                "storage_sqlite": true,
                "strategies_engine": true,
                "reporting_export_verify": true,
                "durable_jobs": true,
                "policy_authoring": true,
                "execution_history": true,
                "typed_mcp": true,
                "upbit_private_read_mcp": true,
                "private_realtime_restart": true,
                "upbit_order_preview": true,
                "upbit_order_test": true,
                "upbit_risk_guard": true,
                "upbit_order_reconcile": true,
            },
            "scope": {
                "venue": "upbit",
                "markets": "any listed Upbit KRW-<SYMBOL> market (validated against the live market catalog at collection admission)",
                "quote": "KRW",
                "position_types": "long/cash only",
                "private_api": if matches!(self.exposure, McpExposure::Desktop) {
                    "DESKTOP_READ_ONLY_AND_CONTROL"
                } else if self.require_trading_permission(&context, true).is_ok() {
                    "SCOPED_OAUTH_TRADING_READ_AND_CONTROL"
                } else if self.require_trading_read(&context).is_ok() {
                    "SCOPED_OAUTH_TRADING_READ"
                } else {
                    "UNAVAILABLE_ON_THIS_EXPOSURE"
                },
                "execution_origin": if self.upbit_exchange.live_trading_enabled() { "MOCK_AND_GATED_LIVE_AUTOMATION" } else { "SIMULATED_ONLY" },
                "fill_observed": false,
                "upbit_private_mode": if self.upbit_exchange.client().is_live() { "LIVE_READ" } else { "MOCK" },
                "live_trading_enabled": self.upbit_exchange.live_trading_enabled(),
            },
            "transport": {
                "auth": self.exposure.auth_name(),
                "public_no_auth": self.exposure.public_no_auth(),
                "progress_stream": false,
                "realtime_status_stream": "/realtime/events",
                "realtime_stream_semantics": "latest health snapshots; durable results remain queryable",
                "job_results": "poll job_control by opaque job_id",
            },
            "deletion": {
                "contract": "two_step_resource_delete_preview_then_resource_hard_delete",
                "reachable_via": if self.exposure.public_no_auth() {
                    "none"
                } else if removes_cli_only_tools(self.exposure) {
                    "backcraft call"
                } else {
                    "mcp"
                },
                "preview_ttl_seconds": crate::contracts::DELETE_PREVIEW_TTL_SECONDS,
                "shared_by_all_callers": false,
                "mode": if self.exposure.public_no_auth() {
                    "DISABLED_IN_PUBLIC_NO_AUTH"
                } else {
                    "HARD_DELETE_ROWS_AND_EXCLUSIVE_FILES"
                },
                "public_no_auth_warning": if self.exposure.public_no_auth() {
                    "destructive operations are disabled in public unauthenticated mode"
                } else {
                    ""
                },
            },
            "policy_deletion": {
                "mode": if self.exposure.public_no_auth() {
                    "DISABLED_IN_PUBLIC_NO_AUTH"
                } else {
                    "POLICY_ONLY_CONFIRMED"
                },
                "max_items": crate::contracts::MAX_POLICY_DELETE_ITEMS,
                "archive_available": false,
                "request_readback": true,
                "confirmation_required": true,
            },
            "cli_only_tools": cli_only_tools,
            "jobs": jobs,
            "storage": storage,
            "limits": {
                "database_command_capacity": 32,
                "database_priority_capacity": backcraft_storage::storage::owner::PRIORITY_CAPACITY,
                "dataset_page_records": MAX_DATASET_PAGE_RECORDS,
                "result_page_records": 100,
                "history_page_records": 100,
                "public_job_attempts": MAX_PUBLIC_JOB_ATTEMPTS,
                "request_limits": crate::contracts::active_limits(),
                "artifact_chunk_bytes": crate::contracts::MAX_ARTIFACT_CHUNK_BYTES,
                "markets": MAX_EXPERIMENT_MARKETS,
                "models": crate::contracts::MAX_MODELS,
                "policy_selections": 7,
            }
        });
        text_result(&status)
    }
}
