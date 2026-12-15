//! Typed F09 MCP adapter over shared process-owned services.
//!
//! The adapter accepts only domain DTOs and opaque IDs. Long work is submitted to
//! the durable job runner; handlers never accept arbitrary SQL, URLs, paths, or code.

#![allow(clippy::unused_async_trait_impl)]

pub mod desktop_api;
mod ledger_page_budget;
mod operator_approval;

pub use operator_approval::DesktopGateAttestation;

use crate::contracts::{
    AlexandriaDebriefReceipt, ArtifactId, AttemptState, AutomationAdoptionEnforcementMode,
    AutomationAdoptionWrite, AutomationCapitalWrite, AutomationSessionMode, AutomationSessionQuery,
    AutomationSessionWrite, CandleInterval, CandleObservation, CollectRequest, ContentHash,
    DEFAULT_ORDERBOOK_MAX_AGE_SECONDS, DatasetId, DatasetManifest, DatasetStatus,
    DecisionAnalysisQuery, DeleteResource, HardDeleteRequest, HistoryQuery, JobAttempt, JobControl,
    JobId, JobPayload, JobRecord, JobSubmission, LabError, MAX_EXPERIMENT_MARKETS,
    MarketCatalogQuery, MarketDataOrigin, MarketId, MarketMicrostructureQuery, McpDiagnosticError,
    McpDiagnosticErrorCode, MicrostructureSourcePreference, OrderbookLiquidityGuard,
    PaperReviewQuery, PaperSessionQuery, PaperSessionWrite, PlanRequest, PolicyDeleteQueryRequest,
    PolicyDeleteWriteRequest, PolicyQuery, PolicyWrite, ProbeCount, RequestId, ResultQuery, RunId,
    RunRequest, UtcRange, alexandria_daily_debrief_logical_key,
    validate_automation_account_identity,
};
use crate::oauth::OAuthPermissions;
use backcraft_market::market_data::UpbitClient;
use backcraft_runtime::control_services::TradingControlService;
use backcraft_runtime::control_services::{ExchangeControlServices, LiveOrderControlService};
use backcraft_runtime::jobs::JobService;
use backcraft_storage::storage::ResultPage;
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_upbit::upbit::UpbitExchangeService;
use backcraft_upbit::upbit::client::{UpbitOrderDetail, UpbitTestOrderRequest};
use backcraft_upbit::upbit::control::TradingControlRequest;
use backcraft_upbit::upbit::live_order_control::LiveOrderControlRequest;
use backcraft_upbit::upbit::preview::{
    OrderPreview, OrderPreviewLiquidityContext, OrderPreviewRequest,
};
use backcraft_upbit::upbit::reconciliation::reconcile_order_detail;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    handler::server::router::tool::ToolRouter,
    model::{
        CallToolResult, ContentBlock, Implementation, JsonObject, MetaObject, ProtocolVersion,
        ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const MAX_DATASET_PAGE_RECORDS: u32 = 100;
const MAX_CLOSED_ORDER_SNAPSHOT_RECORDS: u32 = 1_000;
const MAX_PUBLIC_JOB_ATTEMPTS: usize = 32;
// Reserve framing space after measuring the real JSON-RPC id and encoded result.
const MAX_DECISION_ANALYSIS_ENCODED_BYTES: usize = crate::transport::MAX_RESPONSE_BYTES - 1_024;
const TRADING_READ_TOOL_NAMES: &[&str] = &[
    "upbit_account_balances",
    "upbit_order_chance",
    "upbit_order_get",
    "upbit_orders_open",
    "upbit_orders_closed",
    "automation_session_query",
];
const TRADING_CONTROL_TOOL_NAMES: &[&str] = &[
    "automation_adoption_write",
    "automation_capital_write",
    "automation_session_write",
    "live_order_control",
    "trading_control",
];
/// Explicit allow-list for the loopback CLI endpoint. It never names a private
/// Upbit account, order or control tool; adding a tool here is a deliberate edit.
const CLI_TOOL_NAMES: &[&str] = &[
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
/// Authoring and maintenance tools served only to the native desktop and the
/// loopback CLI endpoint (`backcraft call`); every other exposure removes them
/// from the router, so they are neither listed nor callable there.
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
const TRADING_ACCESS_DENIED_MESSAGE: &str = "private Upbit account, order and control tools require the native desktop capability or an explicitly scoped OAuth trading grant";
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

fn default_market() -> String {
    "KRW-BTC".to_owned()
}

fn default_interval() -> String {
    "h1".to_owned()
}

fn default_true() -> bool {
    true
}

/// Bounded tool input for `probe_upbit`; defaults keep one call small.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProbeParams {
    #[serde(default = "default_market")]
    pub market: String,
    #[serde(default = "default_interval")]
    pub interval: String,
    #[serde(default)]
    pub count: ProbeCount,
    #[serde(default = "default_true")]
    pub save_raw: bool,
}

/// Dataset catalog or bounded observation-page query.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DatasetQueryAction {
    List,
    Get,
}

/// Explicit dataset action with a bounded page and no path input.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DatasetQueryParams {
    pub action: DatasetQueryAction,
    pub dataset_id: Option<DatasetId>,
    pub offset: Option<u64>,
    pub limit: u32,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobControlAction {
    Get,
    Cancel,
    Retry,
}

/// Explicit job action by opaque ID.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobControlParams {
    pub action: JobControlAction,
    pub job_id: JobId,
}

/// Bounded result projection selected without optional-field ambiguity.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResultQueryParams {
    Ledger {
        query: ResultQuery,
    },
    Summary {
        run_id: RunId,
    },
    Costs {
        run_id: RunId,
        model_id: crate::contracts::ModelId,
    },
    EquityChart {
        run_id: RunId,
        model_id: crate::contracts::ModelId,
        /// Upper bound on returned marks, 4..=4096; first and last are always
        /// kept. A smaller count is returned with `byte_budget_limited` when
        /// the marks would exceed the response byte budget.
        max_points: u32,
    },
    DiagnosticDigest {
        run_id: RunId,
        #[serde(default)]
        model_id: Option<crate::contracts::ModelId>,
        #[serde(default)]
        trial_count: Option<u32>,
    },
    PortfolioSummary {
        run_id: RunId,
    },
    PortfolioEquity {
        run_id: RunId,
        offset: u64,
        limit: u32,
    },
    PortfolioAllocations {
        run_id: RunId,
        offset: u64,
        limit: u32,
    },
    PortfolioRebalances {
        run_id: RunId,
        offset: u64,
        limit: u32,
    },
    PortfolioContributions {
        run_id: RunId,
    },
    RegimeTimeline {
        run_id: RunId,
        offset: u64,
        limit: u32,
    },
    RegimeSummary {
        run_id: RunId,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum DatasetQueryResult {
    List {
        dataset_ids: Vec<DatasetId>,
        returned_count: u64,
    },
    Snapshot {
        manifest: Box<DatasetSummary>,
        observations: Vec<CandleObservation>,
        returned_count: u64,
        total_count: u64,
        next_offset: Option<u64>,
        truncated_reason: Option<String>,
    },
}

#[derive(Debug, Serialize)]
struct DatasetSummary {
    schema_version: String,
    id: DatasetId,
    request: CollectRequest,
    coverage: UtcRange,
    status: DatasetStatus,
    row_count: u64,
    normalizer_version: String,
    gap_policy: String,
    semantic_digest: ContentHash,
    provenance_digest: ContentHash,
    origin: MarketDataOrigin,
    raw_object_count: u64,
    /// Present when part of this snapshot reused previously stored observations.
    reuse: Option<crate::contracts::CollectionReuse>,
    quality_issues: Vec<backcraft_engine::quality::QualityIssueView>,
    total_quality_issues: u64,
    quality_truncated_reason: Option<String>,
}

/// Submit creation of a full or one-market report package by opaque run ID.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportReportParams {
    pub request_id: RequestId,
    pub run_id: RunId,
    pub market: Option<MarketId>,
}

/// Submit independent verification, optionally including deterministic replay.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifyRunParams {
    pub request_id: RequestId,
    pub artifact_id: ArtifactId,
    pub replay: bool,
}

#[derive(Debug, Serialize)]
struct PublicJobRecord {
    job: JobRecord,
    total_attempts: u64,
    truncated_reason: Option<String>,
    artifacts: Vec<crate::contracts::ArtifactDescriptor>,
    artifact_catalog_query: Option<crate::contracts::ArtifactQuery>,
}

/// Tool input for `upbit_order_chance`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitOrderChanceParams {
    pub market: String,
}

/// Tool input for `upbit_order_get`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitOrderGetParams {
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
}

/// Tool input for `upbit_orders_open`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitOpenOrdersParams {
    #[serde(default)]
    pub market: Option<String>,
    #[serde(default)]
    pub page: Option<u32>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Tool input for `upbit_orders_closed`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitClosedOrdersParams {
    #[serde(default)]
    pub market: Option<String>,
    #[serde(default)]
    pub start_time: Option<String>,
    #[serde(default)]
    pub end_time: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub page: Option<u32>,
    /// Fixed creation-time upper bound to reuse while reading later pages.
    #[serde(default)]
    pub snapshot_end_time_utc: Option<String>,
    /// Digest returned by the previous page; required when `page` is greater than one.
    #[serde(default)]
    pub expected_snapshot_digest: Option<crate::contracts::ContentHash>,
    /// Legacy alias for the provider end-time bound. Prefer `snapshot_end_time_utc`.
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Debug, Serialize)]
struct UpbitOrdersPage {
    venue: &'static str,
    exchange_read_mode: &'static str,
    order_scope: &'static str,
    observed_at_utc: String,
    page: Option<u32>,
    limit: u32,
    returned_count: u64,
    records: Vec<UpbitOrderDetail>,
    next_page: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<String>,
    truncated_reason: Option<&'static str>,
    start_time: Option<String>,
    end_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_end_time_utc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_fence: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    snapshot_digest: Option<String>,
}

/// Tool input for `upbit_order_preview`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitOrderPreviewParams {
    pub market: String,
    pub side: String,
    pub ord_type: String,
    #[serde(default)]
    pub price: Option<String>,
    #[serde(default)]
    pub volume: Option<String>,
    #[serde(default)]
    pub current_krw_balance: Option<String>,
    #[serde(default)]
    pub current_coin_balance: Option<String>,
    #[serde(default)]
    pub stop_price: Option<String>,
    #[serde(default)]
    pub max_loss_krw: Option<String>,
    /// When `true` (or when any liquidity guard cap below is set), resolve a live/REST
    /// orderbook snapshot and evaluate VWAP, slippage, depth, and freshness before approving.
    #[serde(default)]
    pub check_orderbook: bool,
    /// Optional maximum allowed top-of-book spread in basis points (`1..=10_000`).
    #[serde(default)]
    pub max_spread_bps: Option<u32>,
    /// Optional maximum allowed estimated VWAP slippage vs top-of-book in basis points (`1..=10_000`).
    #[serde(default)]
    pub max_estimated_slippage_bps: Option<u32>,
    /// Optional maximum allowed orderbook snapshot age in seconds (`1..=300`; defaults to `15` when spread/slippage is active).
    #[serde(default)]
    pub max_orderbook_age_seconds: Option<u32>,
    /// When `true`, resolve authoritative Upbit orderbook `tick_size_krw` and
    /// investment-warning status before validating the order preview.
    #[serde(default)]
    pub check_instrument_rules: bool,
    /// Explicitly allow previewing a `bid` order on a market flagged with an
    /// active Upbit investment warning when `check_instrument_rules` is `true`.
    #[serde(default)]
    pub allow_investment_warning: bool,
}

/// Tool input for `upbit_order_test`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitOrderTestParams {
    pub market: String,
    pub side: String,
    pub ord_type: String,
    #[serde(default)]
    pub volume: Option<String>,
    #[serde(default)]
    pub price: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
}

/// Tool input for `upbit_order_reconcile`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpbitOrderReconcileParams {
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
    pub expected_volume: String,
}

fn parse_arguments<T: DeserializeOwned>(arguments: JsonObject) -> Result<T, McpError> {
    serde_json::from_value(serde_json::Value::Object(arguments))
        .map_err(|error| McpError::invalid_params(error.to_string(), None))
}

/// Protocol `invalid_params` error. Its data is the actionable hint; a request
/// limit keeps its report fields at the top level and adds the same hint as
/// `hint`, as the tool-error path does.
fn invalid_params(error: &LabError) -> McpError {
    let details = match error {
        LabError::RequestLimit(report) => serde_json::to_value(report).ok().map(|mut value| {
            if let (Some(object), Ok(hint)) = (
                value.as_object_mut(),
                serde_json::to_value(error.actionable_hint()),
            ) {
                object.insert("hint".to_owned(), hint);
            }
            value
        }),
        _ => serde_json::to_value(error.actionable_hint()).ok(),
    };
    McpError::invalid_params(error.to_string(), details)
}

fn public_error_text(error: &LabError) -> String {
    match error {
        LabError::Internal(_) => "INTERNAL: operation failed".to_owned(),
        LabError::DataCorrupt(_) => "DATA_CORRUPT: stored data failed integrity checks".to_owned(),
        LabError::NetworkUnavailable(_) => {
            "NETWORK_UNAVAILABLE: Upbit public data request failed".to_owned()
        }
        LabError::OutcomeUnknown(_) => {
            "OUTCOME_UNKNOWN: admitted storage outcome requires durable ID read-back".to_owned()
        }
        _ => error.to_string().chars().take(1_024).collect(),
    }
}

fn tool_error(error: &LabError) -> Result<CallToolResult, McpError> {
    if let LabError::RequestLimit(report) = error {
        let text = serde_json::to_string(&serde_json::json!({
            "code": "RESOURCE_LIMIT",
            "details": report,
            "hint": error.actionable_hint(),
        }))
        .map_err(|_| McpError::internal_error("serialize limit report", None))?;
        return Ok(CallToolResult::error(vec![ContentBlock::text(text)]));
    }
    if matches!(error, LabError::Internal(_)) {
        tracing::warn!(
            target: "backcraft::mcp",
            internal_error = %error,
            "redacting internal error at MCP boundary"
        );
        Err(McpError::internal_error(public_error_text(error), None))
    } else {
        let mut res = CallToolResult::error(vec![ContentBlock::text(public_error_text(error))]);
        res.structured_content = serde_json::to_value(error.actionable_hint()).ok();
        Ok(res)
    }
}

#[derive(Clone, Copy)]
enum TradingScope {
    Read,
    Control,
}

impl TradingScope {
    const fn required(self) -> &'static str {
        match self {
            Self::Read => "mcp trading:read",
            Self::Control => "mcp trading:read trading:control",
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::Read => "This operation requires trading:read.",
            Self::Control => "This operation requires trading:control.",
        }
    }
}

#[derive(Clone, Copy)]
enum TradingPermissionError {
    Unavailable,
    InsufficientScope(TradingScope),
}

fn declare_oauth_tool_scopes<S>(
    route: &mut rmcp::handler::server::router::tool::ToolRoute<S>,
    scopes: &[&str],
) {
    let meta = route.attr.meta.get_or_insert_with(MetaObject::new);
    meta.0.insert(
        "securitySchemes".to_owned(),
        serde_json::json!([{ "type": "oauth2", "scopes": scopes }]),
    );
}

fn insufficient_scope_tool_error(
    resource_metadata_url: &str,
    scope: TradingScope,
) -> CallToolResult {
    let diagnostic = McpDiagnosticError {
        error_code: McpDiagnosticErrorCode::InsufficientPermissions,
        rfc_error: "insufficient_scope".into(),
        error_description: format!("INSUFFICIENT_SCOPE: {}", scope.description()),
        remediation: format!("Re-authorize with scope '{}' via OAuth.", scope.required()),
        retry_after_secs: None,
        required_scope: Some(scope.required().into()),
    };
    let challenge = format!(
        "Bearer resource_metadata=\"{resource_metadata_url}\", error=\"insufficient_scope\", error_description=\"{}\", scope=\"{}\"",
        scope.description(),
        scope.required(),
    );
    let json_text = serde_json::to_string_pretty(&diagnostic)
        .unwrap_or_else(|_| format!("INSUFFICIENT_SCOPE: {TRADING_ACCESS_DENIED_MESSAGE}"));
    let mut meta = MetaObject::new();
    meta.0.insert(
        "mcp/www_authenticate".to_owned(),
        serde_json::json!([challenge]),
    );
    meta.0.insert(
        "diagnostic".to_owned(),
        serde_json::to_value(&diagnostic).unwrap_or_default(),
    );
    CallToolResult::error(vec![ContentBlock::text(json_text)]).with_meta(Some(meta))
}

fn typed_tool_error(value: &impl Serialize) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|_| McpError::internal_error("serialize typed tool error", None))?;
    Ok(CallToolResult::error(vec![ContentBlock::text(text)]))
}

/// Map Upbit exchange `ClientError` to a structured `McpDiagnosticError`.
#[allow(clippy::too_many_lines)]
fn client_error_to_diagnostic(
    err: &backcraft_upbit::upbit::client::ClientError,
) -> McpDiagnosticError {
    match err {
        backcraft_upbit::upbit::client::ClientError::RateLimited { retry_after_seconds } => {
            McpDiagnosticError {
                error_code: McpDiagnosticErrorCode::RateLimitExceeded {
                    retry_after_secs: *retry_after_seconds,
                },
                rfc_error: "slow_down".into(),
                error_description: format!(
                    "Upbit request quota exhausted: next request allowed after {retry_after_seconds}s"
                ),
                remediation: format!(
                    "Suspend Upbit requests for {retry_after_seconds} seconds before retrying."
                ),
                retry_after_secs: Some(*retry_after_seconds),
                required_scope: None,
            }
        }
        backcraft_upbit::upbit::client::ClientError::ProviderBlocked => McpDiagnosticError {
            error_code: McpDiagnosticErrorCode::RateLimitExceeded { retry_after_secs: 60 },
            rfc_error: "slow_down".into(),
            error_description: "Upbit provider blocked requests without a retry header".into(),
            remediation: "Automatic requests suspended for 60 seconds; check Upbit API status.".into(),
            retry_after_secs: Some(60),
            required_scope: None,
        },
        backcraft_upbit::upbit::client::ClientError::Auth(auth_err) => McpDiagnosticError {
            error_code: McpDiagnosticErrorCode::AuthenticationFailed,
            rfc_error: "invalid_token".into(),
            error_description: format!("Upbit authentication error: {auth_err}"),
            remediation: "Verify Upbit API access key, secret key, and IP whitelist in your environment.".into(),
            retry_after_secs: None,
            required_scope: None,
        },
        backcraft_upbit::upbit::client::ClientError::Api { status, body } => match *status {
            401 => McpDiagnosticError {
                error_code: McpDiagnosticErrorCode::AuthenticationFailed,
                rfc_error: "invalid_token".into(),
                error_description: format!("Upbit API 401 Unauthorized: {body}"),
                remediation: "Upbit rejected credentials; check API keys, token generation, or nonce.".into(),
                retry_after_secs: None,
                required_scope: None,
            },
            403 => McpDiagnosticError {
                error_code: McpDiagnosticErrorCode::InsufficientPermissions,
                rfc_error: "insufficient_scope".into(),
                error_description: format!("Upbit API 403 Forbidden: {body}"),
                remediation: "Upbit API key lacks required permissions (e.g. order permission or withdrawal permission).".into(),
                retry_after_secs: None,
                required_scope: Some("trading:control".into()),
            },
            429 => McpDiagnosticError {
                error_code: McpDiagnosticErrorCode::RateLimitExceeded { retry_after_secs: 1 },
                rfc_error: "slow_down".into(),
                error_description: format!("Upbit API 429 Too Many Requests: {body}"),
                remediation: "Upbit rate limit exceeded; wait before re-querying.".into(),
                retry_after_secs: Some(1),
                required_scope: None,
            },
            500..=599 => McpDiagnosticError {
                error_code: McpDiagnosticErrorCode::ServerOutage,
                rfc_error: "temporarily_unavailable".into(),
                error_description: format!("Upbit API {status} Server Outage: {body}"),
                remediation: "Upbit exchange server error or maintenance. Retry with exponential backoff.".into(),
                retry_after_secs: Some(15),
                required_scope: None,
            },
            _ => McpDiagnosticError {
                error_code: McpDiagnosticErrorCode::ServerOutage,
                rfc_error: "exchange_api_error".into(),
                error_description: format!("Upbit API HTTP {status}: {body}"),
                remediation: "Verify request payload and parameters against Upbit API specification.".into(),
                retry_after_secs: None,
                required_scope: None,
            },
        },
        backcraft_upbit::upbit::client::ClientError::Network(msg) => McpDiagnosticError {
            error_code: McpDiagnosticErrorCode::ServerOutage,
            rfc_error: "network_unavailable".into(),
            error_description: format!("Upbit network failure: {msg}"),
            remediation: "Upbit API endpoint unreachable. Check DNS, internet connectivity, and network firewall.".into(),
            retry_after_secs: Some(10),
            required_scope: None,
        },
        backcraft_upbit::upbit::client::ClientError::PrivateAccountNotReady => McpDiagnosticError {
            error_code: McpDiagnosticErrorCode::ReconnectNeeded,
            rfc_error: "session_sync_incomplete".into(),
            error_description: "Upbit private account baseline is incomplete or synchronization in progress".into(),
            remediation: "Wait for initial account baseline sync to complete or reconnect to the private exchange session.".into(),
            retry_after_secs: Some(2),
            required_scope: None,
        },
        backcraft_upbit::upbit::client::ClientError::LiveTradingDisabled => McpDiagnosticError {
            error_code: McpDiagnosticErrorCode::InsufficientPermissions,
            rfc_error: "access_denied".into(),
            error_description: "Production exchange trading effects are not authorized on this instance".into(),
            remediation: "Live trading is disabled. Use paper trading or mock execution mode.".into(),
            retry_after_secs: None,
            required_scope: Some("trading:control".into()),
        },
        backcraft_upbit::upbit::client::ClientError::LiveOrderControlDenied => McpDiagnosticError {
            error_code: McpDiagnosticErrorCode::InsufficientPermissions,
            rfc_error: "access_denied".into(),
            error_description: "Runtime order sending gate denied order before provider POST".into(),
            remediation: "Check live order send gate authorization or session state.".into(),
            retry_after_secs: None,
            required_scope: Some("trading:control".into()),
        },
        backcraft_upbit::upbit::client::ClientError::InvalidParams(msg) => McpDiagnosticError {
            error_code: McpDiagnosticErrorCode::ToolMismatch,
            rfc_error: "invalid_params".into(),
            error_description: format!("Invalid tool parameters: {msg}"),
            remediation: "Check market symbol format, price decimal precision, and order volume constraints.".into(),
            retry_after_secs: None,
            required_scope: None,
        },
        backcraft_upbit::upbit::client::ClientError::ResponseTooLarge { observed, limit } => {
            McpDiagnosticError {
                error_code: McpDiagnosticErrorCode::ToolMismatch,
                rfc_error: "response_too_large".into(),
                error_description: format!("Upbit response size {observed} exceeded limit {limit}"),
                remediation: "Use pagination or narrower query date/market ranges.".into(),
                retry_after_secs: None,
                required_scope: None,
            }
        }
        _ => McpDiagnosticError {
            error_code: McpDiagnosticErrorCode::ServerOutage,
            rfc_error: "internal_error".into(),
            error_description: err.to_string(),
            remediation: "Internal Upbit client error occurred. Check server logs.".into(),
            retry_after_secs: None,
            required_scope: None,
        },
    }
}

fn upbit_tool_error(err: &backcraft_upbit::upbit::client::ClientError) -> CallToolResult {
    let diagnostic = client_error_to_diagnostic(err);
    let json_text = serde_json::to_string_pretty(&diagnostic).unwrap_or_else(|_| err.to_string());
    let mut meta = MetaObject::new();
    meta.0.insert(
        "diagnostic".to_owned(),
        serde_json::to_value(&diagnostic).unwrap_or_default(),
    );
    CallToolResult::error(vec![ContentBlock::text(json_text)]).with_meta(Some(meta))
}

fn preview_tool_error(err: &backcraft_upbit::upbit::preview::PreviewError) -> CallToolResult {
    let diagnostic = McpDiagnosticError {
        error_code: McpDiagnosticErrorCode::ToolMismatch,
        rfc_error: "invalid_preview".into(),
        error_description: format!("Preview validation failed: {err}"),
        remediation:
            "Verify order parameters against Upbit market rules and minimum order amounts.".into(),
        retry_after_secs: None,
        required_scope: None,
    };
    let json_text = serde_json::to_string_pretty(&diagnostic).unwrap_or_else(|_| err.to_string());
    let mut meta = MetaObject::new();
    meta.0.insert(
        "diagnostic".to_owned(),
        serde_json::to_value(&diagnostic).unwrap_or_default(),
    );
    CallToolResult::error(vec![ContentBlock::text(json_text)]).with_meta(Some(meta))
}

fn upbit_invalid_params(msg: impl std::fmt::Display) -> McpError {
    McpError::invalid_params(msg.to_string(), None)
}

fn text_result(value: &impl Serialize) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|_| McpError::internal_error("serialize tool result", None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn result_or_error<T: Serialize>(result: Result<T, LabError>) -> Result<CallToolResult, McpError> {
    match result {
        Ok(value) => text_result(&value),
        Err(error) => tool_error(&error),
    }
}

fn decision_analysis_result(
    result: Result<serde_json::Value, LabError>,
    request_id: &rmcp::model::RequestId,
) -> Result<CallToolResult, McpError> {
    let result = result_or_error(result)?;
    let envelope = rmcp::model::JsonRpcResponse {
        jsonrpc: rmcp::model::JsonRpcVersion2_0,
        id: request_id.clone(),
        result: &result,
    };
    let encoded = serde_json::to_vec(&envelope)
        .map_err(|_| McpError::internal_error("serialize analysis response envelope", None))?;
    if encoded.len() > MAX_DECISION_ANALYSIS_ENCODED_BYTES {
        return tool_error(&LabError::ResourceLimit(
            "decision analysis encoded response exceeds wire byte budget; request a smaller list page or source population; no partial totals were returned".into(),
        ));
    }
    Ok(result)
}

/// Compact JSON, the encoding storage budgets the chart by; pretty printing a
/// chart at that budget exceeds the transport cap.
fn equity_chart_result(
    result: Result<backcraft_storage::storage::EquityChartProjection, LabError>,
) -> Result<CallToolResult, McpError> {
    let chart = match result {
        Ok(chart) => chart,
        Err(error) => return tool_error(&error),
    };
    let text = serde_json::to_string(&chart)
        .map_err(|_| McpError::internal_error("serialize equity chart", None))?;
    let result = CallToolResult::success(vec![ContentBlock::text(text)]);
    let encoded = serde_json::to_vec(&result)
        .map_err(|_| McpError::internal_error("serialize equity chart result", None))?;
    if encoded.len()
        > crate::transport::MAX_RESPONSE_BYTES - ledger_page_budget::ENVELOPE_RESERVE_BYTES
    {
        return tool_error(&LabError::ResourceLimit(
            "equity chart encoded response exceeds the wire byte budget; request fewer max_points"
                .into(),
        ));
    }
    Ok(result)
}

fn decision_analysis_summary_result(
    result: Result<serde_json::Value, LabError>,
    request_id: &rmcp::model::RequestId,
) -> Result<CallToolResult, McpError> {
    let result = result.and_then(|mut value| {
        let detail_value = value.get_mut("decision").ok_or_else(|| {
            LabError::Internal("decision summary response omitted the decision detail".into())
        })?;
        let detail: crate::contracts::DecisionAnalysisDecisionDetail =
            serde_json::from_value(detail_value.clone()).map_err(|_| {
                LabError::Internal("decision summary response detail had an invalid shape".into())
            })?;
        *detail_value = serde_json::to_value(detail.summary_only())?;
        update_decision_analysis_response_bytes(&mut value)?;
        Ok(value)
    });
    decision_analysis_result(result, request_id)
}

fn update_decision_analysis_response_bytes(value: &mut serde_json::Value) -> Result<(), LabError> {
    for _ in 0..6 {
        let size = u64::try_from(serde_json::to_vec(value)?.len())
            .map_err(|_| LabError::ResourceLimit("decision response byte count overflow".into()))?;
        let measurement = value
            .pointer_mut("/measurement")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(|| {
                LabError::Internal("decision response measurement was missing".into())
            })?;
        if measurement
            .get("response_bytes")
            .and_then(serde_json::Value::as_u64)
            == Some(size)
        {
            return Ok(());
        }
        measurement.insert("response_bytes".into(), serde_json::json!(size));
    }
    let size = u64::try_from(serde_json::to_vec(value)?.len())
        .map_err(|_| LabError::ResourceLimit("decision response byte count overflow".into()))?;
    let response_bytes = value
        .pointer("/measurement/response_bytes")
        .and_then(serde_json::Value::as_u64);
    if response_bytes == Some(size) {
        Ok(())
    } else {
        Err(LabError::Internal(
            "decision response byte measurement did not converge".into(),
        ))
    }
}

fn sanitize_attempt(attempt: &mut JobAttempt) {
    match &mut attempt.state {
        AttemptState::Failed { error, .. } => {
            // RESOURCE_LIMIT records carry the server-generated structured limit
            // report (limit name, unit, allowed bytes, stage, remedy) and
            // INVALID_CONFIG records echo only the caller's own rejected input
            // with fixed guidance text; masking either would hide exactly the
            // diagnosis a caller needs, so both pass through bounded.
            // ACCOUNTING_INVARIANT_FAILURE carries invariant name, event seq,
            // and diagnostic findings required for auditing.
            error.message = if matches!(
                error.code.as_str(),
                "RESOURCE_LIMIT" | "INVALID_CONFIG" | "ACCOUNTING_INVARIANT_FAILURE"
            ) {
                error.message.chars().take(512).collect()
            } else {
                public_failure_message(&error.code)
            };
        }
        AttemptState::Blocked { reason, .. } => {
            // BLOCKED_INPUT is written only at the sites listed in
            // `mcp::tests::blocked_reason::BLOCKED_INPUT_SITES`: the job
            // runner's fixed text and, for a collection, the caller's request
            // and its dataset's public quality issues. That test fails when a
            // new writer appears, so none is published unreviewed.
            reason.message = if matches!(
                reason.code.as_str(),
                "RESOURCE_LIMIT"
                    | "INVALID_CONFIG"
                    | "ACCOUNTING_INVARIANT_FAILURE"
                    | "BLOCKED_INPUT"
            ) {
                reason.message.chars().take(512).collect()
            } else {
                public_failure_message(&reason.code)
            };
        }
        AttemptState::Cancelled { reason, .. } => *reason = "job cancelled".into(),
        AttemptState::Interrupted { reason, .. } => *reason = "job interrupted".into(),
        AttemptState::Queued { .. }
        | AttemptState::Running { .. }
        | AttemptState::Completed { .. }
        | AttemptState::Partial { .. } => {}
    }
}

fn public_failure_message(code: &str) -> String {
    match code {
        "INVALID_CONFIG" => "job input was invalid",
        "INSUFFICIENT_WARMUP" => "job input has insufficient warmup",
        "DATA_GAP" => "required market data is incomplete",
        "INPUT_HASH_MISMATCH" => "frozen input identity changed",
        "BLOCKED_EVIDENCE" | "BLOCKED_INPUT" => "required input is unavailable",
        "NETWORK_UNAVAILABLE" => "Upbit public data request failed",
        "RATE_LIMITED" => "Upbit public rate limit was reached",
        "TEMPORARILY_BLOCKED" => "Upbit temporarily blocked public requests",
        "CAPACITY_EXCEEDED" | "RESOURCE_LIMIT" => "configured resource limit was reached",
        "CONFLICT" => "durable state conflicts with this request",
        "DATA_CORRUPT" => "stored data failed integrity checks",
        "CANCELLED" => "job was cancelled",
        "UNVERIFIED_MARKET_RULES" => "market rule coverage is unverified",
        "ACCOUNTING_INVARIANT_FAILURE" => "independent accounting verification failed",
        "OUTCOME_UNKNOWN" => "durable outcome requires ID read-back",
        "CONTRACT_PARSE" => "upstream response violated the data contract",
        _ => "internal job failure",
    }
    .to_owned()
}

fn public_job(mut job: JobRecord) -> Result<PublicJobRecord, LabError> {
    let total_attempts = u64::try_from(job.attempts.len()).map_err(|_| {
        LabError::ResourceLimit("job attempt count exceeds platform capacity".into())
    })?;
    for attempt in &mut job.attempts {
        sanitize_attempt(attempt);
    }
    let truncated_reason = if job.attempts.len() > MAX_PUBLIC_JOB_ATTEMPTS {
        let remove = job.attempts.len() - MAX_PUBLIC_JOB_ATTEMPTS;
        job.attempts.drain(..remove);
        Some(format!(
            "older attempts omitted; latest {MAX_PUBLIC_JOB_ATTEMPTS} returned"
        ))
    } else {
        None
    };
    let artifact_catalog_query = match &job.payload {
        JobPayload::Export { run_id, .. } => Some(crate::contracts::ArtifactQuery::List {
            run_id: run_id.clone(),
        }),
        _ => None,
    };
    Ok(PublicJobRecord {
        job,
        total_attempts,
        truncated_reason,
        artifacts: Vec::new(),
        artifact_catalog_query,
    })
}

async fn public_job_result(
    result: Result<JobRecord, LabError>,
    database: &DatabaseHandle,
) -> Result<CallToolResult, McpError> {
    let mut public = match result.and_then(public_job) {
        Ok(job) => job,
        Err(error) => return tool_error(&error),
    };
    if let Some(crate::contracts::ArtifactQuery::List { run_id }) = &public.artifact_catalog_query {
        let ids = public
            .job
            .attempts
            .last()
            .and_then(|attempt| match &attempt.state {
                AttemptState::Completed {
                    output: crate::contracts::JobOutput::Artifacts { artifact_ids },
                    ..
                }
                | AttemptState::Partial {
                    output: crate::contracts::JobOutput::Artifacts { artifact_ids },
                    ..
                } => Some(artifact_ids.clone()),
                _ => None,
            });
        if let Some(ids) = ids {
            let run = run_id.clone();
            let result = database
                .call("export_artifact_metadata", move |store| {
                    let mut artifacts = store.artifact_catalog(&run)?;
                    artifacts.retain(|artifact| ids.contains(&artifact.artifact_id));
                    if artifacts.len() != ids.len() {
                        return Err(LabError::DataCorrupt(
                            "completed export artifact catalog differs from output".into(),
                        ));
                    }
                    Ok(artifacts)
                })
                .await;
            public.artifacts = match result {
                Ok(value) => value,
                Err(error) => return tool_error(&error),
            };
        }
    }
    text_result(&public)
}

fn result_page_value(
    store: &backcraft_storage::storage::Store,
    page: ResultPage,
) -> Result<serde_json::Value, LabError> {
    let (section, value) = match page {
        ResultPage::Signals(page) => ("signals", serde_json::to_value(page)?),
        ResultPage::Orders(page) => ("orders", serde_json::to_value(page)?),
        ResultPage::OrderEvents(page) => ("order_events", serde_json::to_value(page)?),
        ResultPage::Fills(page) => {
            let mut value = serde_json::to_value(&page)?;
            let records = value["records"].as_array_mut().ok_or_else(|| {
                LabError::Internal("serialized fill page has no record array".into())
            })?;
            if records.len() != page.records.len() {
                return Err(LabError::Internal(
                    "serialized fill page count changed".into(),
                ));
            }
            for (value, fill) in records.iter_mut().zip(&page.records) {
                value["price_cost_attribution_unit"] = serde_json::json!("KRW_PER_BASE_UNIT");
                value["price_difference_per_unit"] =
                    serde_json::to_value(fill.price_cost_attribution)?;
                value["embedded_price_cost_quote"] = serde_json::to_value(
                    backcraft_reporting::reporting::fill_price_cost_quote(fill)?,
                )?;
                value["embedded_price_cost_quote_unit"] = serde_json::json!("KRW");
            }
            ("fills", value)
        }
        ResultPage::Episodes(page) => {
            let mut value = serde_json::to_value(&page)?;
            let records = value["records"].as_array_mut().ok_or_else(|| {
                LabError::Internal("serialized episode page has no record array".into())
            })?;
            if records.len() != page.records.len() {
                return Err(LabError::Internal(
                    "serialized episode page count changed".into(),
                ));
            }
            for (value, episode) in records.iter_mut().zip(&page.records) {
                value["exit_reason_meaning"] = serde_json::json!("EXECUTION_RESULT_LEGACY_NAME");
                value["exit_details"] = serde_json::to_value(store.episode_exit_details(episode)?)?;
            }
            ("episodes", value)
        }
        ResultPage::Equity(page) => ("equity", serde_json::to_value(page)?),
    };
    let mut result = serde_json::Map::new();
    result.insert("section".into(), serde_json::Value::String(section.into()));
    result.insert("page".into(), value);
    Ok(serde_json::Value::Object(result))
}

fn portfolio_result_value(
    store: &backcraft_storage::storage::Store,
    query: ResultQueryParams,
) -> Result<serde_json::Value, LabError> {
    let value = match query {
        ResultQueryParams::PortfolioSummary { run_id } => store
            .portfolio_summary_projection(&run_id)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::PortfolioEquity {
            run_id,
            offset,
            limit,
        } => store
            .portfolio_equity(&run_id, offset, limit)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::PortfolioAllocations {
            run_id,
            offset,
            limit,
        } => store
            .portfolio_allocations(&run_id, offset, limit)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::PortfolioRebalances {
            run_id,
            offset,
            limit,
        } => store
            .portfolio_rebalances(&run_id, offset, limit)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::PortfolioContributions { run_id } => store
            .portfolio_contributions(&run_id)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::RegimeTimeline {
            run_id,
            offset,
            limit,
        } => store
            .portfolio_regime_timeline(&run_id, offset, limit)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::RegimeSummary { run_id } => store
            .portfolio_regime_summary(&run_id)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::Ledger { .. }
        | ResultQueryParams::Summary { .. }
        | ResultQueryParams::Costs { .. }
        | ResultQueryParams::EquityChart { .. }
        | ResultQueryParams::DiagnosticDigest { .. } => {
            return Err(LabError::Internal(
                "ordinary results cannot enter the portfolio projection adapter".into(),
            ));
        }
    }?;
    value.ok_or_else(|| LabError::InvalidConfig("unknown portfolio run ID".into()))
}

fn tagged_schema<T: JsonSchema + 'static>() -> std::sync::Arc<JsonObject> {
    let mut schema = rmcp::handler::server::common::schema_for_type::<T>()
        .as_ref()
        .clone();
    let root_keys_supported = schema.keys().all(|key| {
        matches!(
            key.as_str(),
            "$defs" | "definitions" | "title" | "description" | "type" | "oneOf" | "$schema"
        )
    });
    let root_type_supported = schema
        .get("type")
        .is_none_or(|value| value.as_str() == Some("object"));
    let host_extensible_union = if !root_keys_supported || !root_type_supported {
        None
    } else {
        schema
            .get("oneOf")
            .and_then(serde_json::Value::as_array)
            .and_then(|branches| {
                if branches.is_empty() {
                    return None;
                }
                let mut union_fields = std::collections::BTreeSet::new();
                let mut branch_fields = Vec::with_capacity(branches.len());
                for branch in branches {
                    let branch_object = branch.as_object()?;
                    if branch_object.keys().any(|key| {
                        !matches!(
                            key.as_str(),
                            "type"
                                | "properties"
                                | "required"
                                | "additionalProperties"
                                | "title"
                                | "description"
                                | "$schema"
                        )
                    }) {
                        return None;
                    }
                    if !matches!(
                        branch_object.get("type"),
                        Some(serde_json::Value::String(kind)) if kind == "object"
                    ) || !matches!(
                        branch_object.get("additionalProperties"),
                        Some(serde_json::Value::Bool(false))
                    ) {
                        return None;
                    }
                    let properties = branch_object.get("properties")?.as_object()?;
                    let names = properties
                        .keys()
                        .cloned()
                        .collect::<std::collections::BTreeSet<_>>();
                    union_fields.extend(names.iter().cloned());
                    branch_fields.push(names);
                }
                let transformed_branches = branches
                    .iter()
                    .cloned()
                    .zip(branch_fields)
                    .map(|(mut branch, fields)| {
                        let branch_object = branch.as_object_mut()?;
                        branch_object.remove("additionalProperties");
                        let absent_fields = union_fields
                            .difference(&fields)
                            .map(|name| serde_json::json!({"required": [name]}))
                            .collect::<Vec<_>>();
                        if !absent_fields.is_empty() {
                            branch_object.insert(
                                "not".to_owned(),
                                serde_json::json!({"anyOf": absent_fields}),
                            );
                        }
                        Some(branch)
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((union_fields, transformed_branches))
            })
    };
    // Internally tagged enums are object-shaped at the wire even though Schemars
    // expresses their alternatives with oneOf and omits the common root type.
    schema.insert("type".into(), serde_json::Value::String("object".into()));
    if let Some((union_fields, branches)) = host_extensible_union {
        // Root closure allows host-added properties; absent-field guards keep
        // fields exclusive to another action invalid within each oneOf branch.
        let properties = union_fields
            .into_iter()
            .map(|name| (name, serde_json::Value::Object(JsonObject::new())))
            .collect();
        schema.insert("properties".into(), serde_json::Value::Object(properties));
        schema.insert(
            "additionalProperties".into(),
            serde_json::Value::Bool(false),
        );
        schema.insert("oneOf".into(), serde_json::Value::Array(branches));
    }
    std::sync::Arc::new(schema)
}

#[expect(
    dead_code,
    reason = "schema-only MCP input projection; runtime validation stays on PaperReviewQuery"
)]
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum PaperReviewToolInput {
    Decision {
        selection: crate::contracts::PaperReviewSelection,
    },
    AuditRules {
        selection: crate::contracts::PaperReviewSelection,
    },
    AuditIndicators {
        selection: crate::contracts::PaperReviewSelection,
        max_source_bars: u32,
    },
    CompareContract {
        selection: crate::contracts::PaperReviewSelection,
        contract: crate::contracts::MachineContractComparisonInput,
    },
    Counterfactual {
        request: PaperReviewCounterfactualInput,
    },
    Shadow {
        request: crate::contracts::PaperShadowRequest,
    },
}

#[expect(
    dead_code,
    reason = "opaque counterfactual request objects exist here only to generate the MCP schema"
)]
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PaperReviewCounterfactualInput {
    #[schemars(length(
        min = 1,
        max = crate::contracts::MAX_COUNTERFACTUAL_CANDIDATES
    ))]
    candidates: Vec<std::collections::BTreeMap<String, serde_json::Value>>,
    #[schemars(length(
        min = 1,
        max = crate::contracts::MAX_COUNTERFACTUAL_VARIANTS
    ))]
    variants: Vec<std::collections::BTreeMap<String, serde_json::Value>>,
}

/// MCP-only schema projection. Runtime validation continues to use `PaperReviewQuery`.
#[must_use]
pub fn paper_review_tool_input_schema() -> std::sync::Arc<JsonObject> {
    tagged_schema::<PaperReviewToolInput>()
}

/// Host-extensible schema over the same typed contract used by saved-fact analysis.
#[must_use]
pub fn decision_analysis_tool_input_schema() -> std::sync::Arc<JsonObject> {
    tagged_schema::<DecisionAnalysisToolInput>()
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum DecisionAnalysisToolInput {
    Overview {
        population: crate::contracts::DecisionAnalysisPopulation,
    },
    Decisions {
        selection: crate::contracts::DecisionAnalysisSelection,
        page: crate::contracts::DecisionAnalysisPageRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<crate::contracts::DecisionAnalysisDecisionFilter>,
    },
    Decision {
        selection: crate::contracts::DecisionAnalysisSelection,
        decision_id: crate::contracts::DecisionAnalysisDecisionId,
        #[serde(default)]
        detail: DecisionAnalysisDetailFormat,
    },
    Compare {
        selection: crate::contracts::DecisionAnalysisSelection,
        decision_id: crate::contracts::DecisionAnalysisDecisionId,
        against: crate::contracts::DecisionAnalysisComparisonTarget,
    },
}

#[derive(Debug, Default, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum DecisionAnalysisDetailFormat {
    Summary,
    #[default]
    Trace,
}

impl DecisionAnalysisToolInput {
    fn into_query(self) -> (DecisionAnalysisQuery, DecisionAnalysisDetailFormat) {
        match self {
            Self::Overview { population } => (
                DecisionAnalysisQuery::Overview { population },
                DecisionAnalysisDetailFormat::Trace,
            ),
            Self::Decisions {
                selection,
                page,
                filter,
            } => (
                DecisionAnalysisQuery::Decisions {
                    selection,
                    page,
                    filter,
                },
                DecisionAnalysisDetailFormat::Trace,
            ),
            Self::Decision {
                selection,
                decision_id,
                detail,
            } => (
                DecisionAnalysisQuery::Decision {
                    selection,
                    decision_id,
                },
                detail,
            ),
            Self::Compare {
                selection,
                decision_id,
                against,
            } => (
                DecisionAnalysisQuery::Compare {
                    selection,
                    decision_id,
                    against,
                },
                DecisionAnalysisDetailFormat::Trace,
            ),
        }
    }
}

#[derive(Clone, Copy)]
enum PaperQueryDiagnosticTool {
    Session,
    Review,
}

impl PaperQueryDiagnosticTool {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "paper_session_query",
            Self::Review => "paper_review_query",
        }
    }
}

#[derive(Clone, Copy)]
enum PaperQueryDiagnosticAction {
    StartOptions,
    List,
    Get,
    Events,
    ReviewEvents,
    Request,
    Decision,
    AuditRules,
    AuditIndicators,
    CompareContract,
    Counterfactual,
    Shadow,
    Other,
    Missing,
}

impl PaperQueryDiagnosticAction {
    fn from_arguments(tool: PaperQueryDiagnosticTool, arguments: &JsonObject) -> Self {
        let Some(action) = arguments.get("action") else {
            return Self::Missing;
        };
        let Some(action) = action.as_str() else {
            return Self::Other;
        };
        match (tool, action) {
            (PaperQueryDiagnosticTool::Session, "start_options") => Self::StartOptions,
            (PaperQueryDiagnosticTool::Session, "list") => Self::List,
            (PaperQueryDiagnosticTool::Session, "get") => Self::Get,
            (PaperQueryDiagnosticTool::Session, "events") => Self::Events,
            (PaperQueryDiagnosticTool::Session, "review_events") => Self::ReviewEvents,
            (PaperQueryDiagnosticTool::Session, "request") => Self::Request,
            (PaperQueryDiagnosticTool::Review, "decision") => Self::Decision,
            (PaperQueryDiagnosticTool::Review, "audit_rules") => Self::AuditRules,
            (PaperQueryDiagnosticTool::Review, "audit_indicators") => Self::AuditIndicators,
            (PaperQueryDiagnosticTool::Review, "compare_contract") => Self::CompareContract,
            (PaperQueryDiagnosticTool::Review, "counterfactual") => Self::Counterfactual,
            (PaperQueryDiagnosticTool::Review, "shadow") => Self::Shadow,
            _ => Self::Other,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::StartOptions => "start_options",
            Self::List => "list",
            Self::Get => "get",
            Self::Events => "events",
            Self::ReviewEvents => "review_events",
            Self::Request => "request",
            Self::Decision => "decision",
            Self::AuditRules => "audit_rules",
            Self::AuditIndicators => "audit_indicators",
            Self::CompareContract => "compare_contract",
            Self::Counterfactual => "counterfactual",
            Self::Shadow => "shadow",
            Self::Other => "other",
            Self::Missing => "missing",
        }
    }
}

fn paper_query_selection_shape(value: Option<&serde_json::Value>) -> &'static str {
    match value {
        Some(serde_json::Value::Object(_)) => "object",
        Some(serde_json::Value::Null) => "null",
        Some(_) => "other",
        None => "missing",
    }
}

fn paper_query_number_repr(value: Option<&serde_json::Value>) -> &'static str {
    match value {
        Some(serde_json::Value::Number(number)) if number.is_u64() => "unsigned_integer",
        Some(serde_json::Value::Number(number)) if number.is_i64() => "signed_integer",
        Some(serde_json::Value::Number(number)) if number.is_f64() => "floating_point",
        Some(serde_json::Value::String(_)) => "string",
        Some(serde_json::Value::Null) => "null",
        Some(_) => "other",
        None => "missing",
    }
}

struct PaperQueryTraceContext<'a> {
    request_id: &'a str,
    origin: &'static str,
    protocol_header: &'static str,
}

impl<'a> PaperQueryTraceContext<'a> {
    fn from_request_context(context: &'a RequestContext<RoleServer>) -> Self {
        let Some(parts) = context.extensions.get::<axum::http::request::Parts>() else {
            return Self {
                request_id: "unavailable",
                origin: "local",
                protocol_header: "unavailable",
            };
        };
        let request_id = parts
            .extensions
            .get::<crate::transport::RequestCorrelationId>()
            .map_or("unavailable", |correlation| correlation.0.as_ref());
        let protocol_header = match parts.headers.get("mcp-protocol-version") {
            None => "missing",
            Some(value) => match value.to_str() {
                Ok("2025-03-26") => "known_2025_03_26",
                Ok(_) => "other",
                Err(_) => "invalid",
            },
        };
        Self {
            request_id,
            origin: "http",
            protocol_header,
        }
    }
}

#[derive(Clone, Copy)]
struct PaperQueryDiagnosticShape {
    tool: PaperQueryDiagnosticTool,
    action: PaperQueryDiagnosticAction,
    selection: &'static str,
    event_sequence: &'static str,
    as_of_sequence: &'static str,
    after_sequence: &'static str,
    limit: &'static str,
}

impl PaperQueryDiagnosticShape {
    fn from_arguments(tool: PaperQueryDiagnosticTool, arguments: &JsonObject) -> Self {
        let action = PaperQueryDiagnosticAction::from_arguments(tool, arguments);
        match tool {
            PaperQueryDiagnosticTool::Review => {
                let selection = arguments.get("selection");
                let selection_object = selection.and_then(serde_json::Value::as_object);
                Self {
                    tool,
                    action,
                    selection: paper_query_selection_shape(selection),
                    event_sequence: paper_query_number_repr(
                        selection_object.and_then(|selection| selection.get("event_sequence")),
                    ),
                    as_of_sequence: paper_query_number_repr(
                        selection_object.and_then(|selection| selection.get("as_of_sequence")),
                    ),
                    after_sequence: "not_applicable",
                    limit: "not_applicable",
                }
            }
            PaperQueryDiagnosticTool::Session => Self {
                tool,
                action,
                selection: "not_applicable",
                event_sequence: "not_applicable",
                as_of_sequence: paper_query_number_repr(arguments.get("as_of_sequence")),
                after_sequence: paper_query_number_repr(arguments.get("after_sequence")),
                limit: paper_query_number_repr(arguments.get("limit")),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum PaperQueryDiagnosticStage {
    ParseError,
    ValidationError,
    Dispatch,
}

impl PaperQueryDiagnosticStage {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ParseError => "parse_error",
            Self::ValidationError => "validation_error",
            Self::Dispatch => "dispatch",
        }
    }
}

#[derive(Clone, Copy)]
enum PaperQueryDiagnosticOutcome {
    InvalidParams,
    Success,
    ToolError,
    RpcError,
}

impl PaperQueryDiagnosticOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidParams => "invalid_params",
            Self::Success => "success",
            Self::ToolError => "tool_error",
            Self::RpcError => "rpc_error",
        }
    }
}

fn record_paper_query_entry(
    context: &RequestContext<RoleServer>,
    shape: PaperQueryDiagnosticShape,
) {
    let trace_context = PaperQueryTraceContext::from_request_context(context);
    tracing::info!(
        target: "backcraft::mcp::paper_query_diagnostics",
        event = "paper_query_entry",
        request_id = trace_context.request_id,
        context_origin = trace_context.origin,
        protocol_version_header = trace_context.protocol_header,
        tool = shape.tool.as_str(),
        action = shape.action.as_str(),
        selection_shape = shape.selection,
        event_sequence_repr = shape.event_sequence,
        as_of_sequence_repr = shape.as_of_sequence,
        after_sequence_repr = shape.after_sequence,
        limit_repr = shape.limit,
        elapsed_ms = 0_u64,
    );
}

fn record_paper_query_completion(
    context: &RequestContext<RoleServer>,
    shape: PaperQueryDiagnosticShape,
    stage: PaperQueryDiagnosticStage,
    outcome: PaperQueryDiagnosticOutcome,
    started_at: std::time::Instant,
) {
    let trace_context = PaperQueryTraceContext::from_request_context(context);
    let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::info!(
        target: "backcraft::mcp::paper_query_diagnostics",
        event = "paper_query_completion",
        request_id = trace_context.request_id,
        context_origin = trace_context.origin,
        protocol_version_header = trace_context.protocol_header,
        tool = shape.tool.as_str(),
        action = shape.action.as_str(),
        stage = stage.as_str(),
        outcome = outcome.as_str(),
        elapsed_ms,
    );
}

/// Credential-free projection of the transport owner's authentication decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpExposure {
    Local,
    Desktop,
    PublicNoAuth,
    Bearer,
    OAuth,
    /// Loopback-only listener for the local `backcraft call` thin client.
    Cli,
}

impl McpExposure {
    /// Stable wire name used by `lab_status.transport.auth`.
    #[must_use]
    pub const fn auth_name(self) -> &'static str {
        match self {
            Self::Local | Self::PublicNoAuth => "none",
            Self::Desktop => "desktop_bearer",
            Self::Bearer => "bearer",
            Self::OAuth => "oauth",
            Self::Cli => "cli_bearer",
        }
    }

    /// Whether the server owns an explicitly isolated public research root.
    #[must_use]
    pub const fn public_no_auth(self) -> bool {
        matches!(self, Self::PublicNoAuth)
    }
}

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

/// Local, public no-auth, Bearer and OAuth exposures do not serve
/// [`CLI_ONLY_TOOL_NAMES`]; the desktop and the CLI endpoint do.
const fn removes_cli_only_tools(exposure: McpExposure) -> bool {
    !matches!(exposure, McpExposure::Desktop | McpExposure::Cli)
}

fn apply_tool_exposure_policy(exposure: McpExposure, tool_router: &mut ToolRouter<LabMcpService>) {
    if matches!(exposure, McpExposure::Desktop) {
        tool_router
            .map
            .retain(|name, _route| DESKTOP_TOOL_NAMES.contains(&name.as_ref()));
    } else {
        tool_router.map.remove("realtime_private_restart");
    }
    if removes_cli_only_tools(exposure) {
        tool_router
            .map
            .retain(|name, _route| !CLI_ONLY_TOOL_NAMES.contains(&name.as_ref()));
    }
    if matches!(exposure, McpExposure::Cli) {
        tool_router
            .map
            .retain(|name, _route| CLI_TOOL_NAMES.contains(&name.as_ref()));
    }
    if matches!(exposure, McpExposure::OAuth) {
        for route in tool_router.map.values_mut() {
            declare_oauth_tool_scopes(route, &["mcp"]);
        }
    }
}

#[tool_router]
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
        let mut tool_router = Self::tool_router();
        for (name, route) in &mut tool_router.map {
            if let Some(example) = tool_minimal_invocation_example(name.as_ref()) {
                let schema = std::sync::Arc::make_mut(&mut route.attr.input_schema);
                schema.insert("examples".to_owned(), serde_json::json!([example]));
            }
        }
        apply_tool_exposure_policy(exposure, &mut tool_router);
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

    fn require_trading_read(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), TradingPermissionError> {
        self.require_trading_permission(context, false)
    }

    fn require_trading_permission(
        &self,
        context: &RequestContext<RoleServer>,
        control: bool,
    ) -> Result<(), TradingPermissionError> {
        if matches!(self.exposure, McpExposure::Desktop) {
            return Ok(());
        }
        let permissions = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<OAuthPermissions>())
            .copied();
        if self.remote_trading_enabled && matches!(self.exposure, McpExposure::OAuth) {
            if permissions.is_some_and(|grant| {
                if control {
                    grant.can_control_trading()
                } else {
                    grant.can_read_trading()
                }
            }) {
                return Ok(());
            }
            return Err(TradingPermissionError::InsufficientScope(if control {
                TradingScope::Control
            } else {
                TradingScope::Read
            }));
        }
        Err(TradingPermissionError::Unavailable)
    }

    fn trading_permission_error(
        &self,
        error: TradingPermissionError,
    ) -> Result<CallToolResult, McpError> {
        match error {
            TradingPermissionError::Unavailable => {
                tool_error(&LabError::Conflict(TRADING_ACCESS_DENIED_MESSAGE.into()))
            }
            TradingPermissionError::InsufficientScope(scope) => {
                let Some(resource_metadata_url) = self.oauth_resource_metadata_url.as_deref()
                else {
                    return tool_error(&LabError::Conflict(TRADING_ACCESS_DENIED_MESSAGE.into()));
                };
                Ok(insufficient_scope_tool_error(resource_metadata_url, scope))
            }
        }
    }

    fn require_private_exchange_access(&self) -> Result<(), LabError> {
        if matches!(self.exposure, McpExposure::Desktop) {
            Ok(())
        } else {
            Err(LabError::Conflict(
                "private Upbit account, order and control tools require the native desktop capability".into(),
            ))
        }
    }

    #[tool(
        description = "Current market connection health and authorized private feed health; no account facts or credentials",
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
        description = "Restart the native private account WebSocket and its order and asset subscriptions",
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
    async fn lab_status(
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

    #[tool(
        description = "Query the full Upbit KRW spot market catalog with Korean/English search, investment-warning/caution flags, and optional authoritative orderbook tick rules",
        input_schema = rmcp::handler::server::common::schema_for_type::<MarketCatalogQuery>(),
        annotations(
            title = "Market Catalog Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn market_catalog_query(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let query: MarketCatalogQuery = parse_arguments(arguments)?;
        query.validate().map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.query_market_catalog(&query).await)
    }

    #[tool(
        description = "Query Upbit public orderbook depth, recent trade ticks, trade-tape summary, and optional exact-Decimal VWAP/slippage liquidity estimate",
        input_schema = rmcp::handler::server::common::schema_for_type::<MarketMicrostructureQuery>(),
        annotations(
            title = "Market Microstructure Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn market_microstructure_query(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let query: MarketMicrostructureQuery = parse_arguments(arguments)?;
        query.validate().map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.query_market_microstructure(&query).await)
    }

    #[tool(
        description = "Fetch completed candles from the fixed Upbit public quotation endpoint",
        input_schema = rmcp::handler::server::common::schema_for_type::<ProbeParams>(),
        annotations(
            title = "Probe Upbit",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn probe_upbit(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: ProbeParams = parse_arguments(arguments)?;
        let market =
            MarketId::parse_upbit(&params.market).map_err(|error| invalid_params(&error))?;
        let interval =
            CandleInterval::parse_code(&params.interval).map_err(|error| invalid_params(&error))?;
        let database =
            (params.save_raw && !self.exposure.public_no_auth()).then_some(&self.database);
        match backcraft_runtime::ingest::fetch_completed_candles(
            &self.upbit,
            &market,
            interval,
            params.count,
            database,
        )
        .await
        {
            Ok(report) => text_result(&report),
            Err(error) => tool_error(&error),
        }
    }

    #[tool(
        description = "Submit a bounded durable Upbit public-data collection job",
        input_schema = rmcp::handler::server::common::schema_for_type::<CollectRequest>(),
        annotations(
            title = "Collect Data",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn collect_data(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let request: CollectRequest = parse_arguments(arguments)?;
        if self.exposure.public_no_auth() {
            return result_or_error::<()>(Err(LabError::Conflict(
                "data collection submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        request
            .validate(crate::contracts::UtcTimestamp::now())
            .map_err(|error| invalid_params(&error))?;
        let submission = JobSubmission {
            request_id: request.request_id.clone(),
            payload: JobPayload::Collect { request },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }

    #[tool(
        description = "List dataset IDs or read one bounded immutable snapshot page",
        input_schema = rmcp::handler::server::common::schema_for_type::<DatasetQueryParams>(),
        annotations(
            title = "Dataset Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn dataset_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: DatasetQueryParams = parse_arguments(arguments)?;
        validate_page_limit(params.limit).map_err(|error| invalid_params(&error))?;
        let result = match params.action {
            DatasetQueryAction::List => {
                if params.dataset_id.is_some() || params.offset.is_some() {
                    return Err(invalid_params(&LabError::InvalidConfig(
                        "dataset list does not accept dataset_id or offset".into(),
                    )));
                }
                let limit = params.limit;
                self.database
                    .call("mcp_list_datasets", move |store| {
                        let ids = store.list_datasets(usize::try_from(limit).map_err(|_| {
                            LabError::ResourceLimit(
                                "dataset limit exceeds platform capacity".into(),
                            )
                        })?)?;
                        Ok(DatasetQueryResult::List {
                            returned_count: u64::try_from(ids.len()).map_err(|_| {
                                LabError::ResourceLimit(
                                    "dataset result count exceeds platform capacity".into(),
                                )
                            })?,
                            dataset_ids: ids,
                        })
                    })
                    .await
            }
            DatasetQueryAction::Get => {
                let dataset_id = params.dataset_id.ok_or_else(|| {
                    invalid_params(&LabError::InvalidConfig(
                        "dataset get requires dataset_id".into(),
                    ))
                })?;
                let offset = params.offset.unwrap_or(0);
                let limit = params.limit;
                self.database
                    .call("mcp_get_dataset", move |store| {
                        let snapshot = store
                            .load_dataset(&dataset_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown dataset ID".into()))?;
                        dataset_page(snapshot, offset, limit)
                    })
                    .await
            }
        };
        result_or_error(result)
    }

    #[tool(
        description = "Run and query shared-capital portfolio backtests over frozen plans. Optional request.split_at_utc is an interior shared decision-grid close. Cash, pending intents, policy and regime state continue into the second segment of the same run.",
        input_schema = tagged_schema::<crate::contracts::PortfolioAction>(),
        annotations(
            title = "Portfolio Backtest",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn portfolio_backtest(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let action: crate::contracts::PortfolioAction = parse_arguments(arguments)?;
        match action {
            crate::contracts::PortfolioAction::Create { request } => {
                if self.exposure.public_no_auth() {
                    return result_or_error::<()>(Err(LabError::Conflict(
                        "portfolio backtest submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
                    )));
                }
                let submission = JobSubmission {
                    request_id: request.request_id.clone(),
                    payload: JobPayload::PortfolioBacktest { request },
                };
                result_or_error(
                    self.jobs
                        .submit(submission)
                        .await
                        .and_then(|job| Ok(public_job(job)?.job)),
                )
            }
            crate::contracts::PortfolioAction::Get { run_id } => result_or_error(
                self.database
                    .call("portfolio_summary", move |store| {
                        store.portfolio_run_summary(&run_id)
                    })
                    .await,
            ),
            crate::contracts::PortfolioAction::Facts {
                run_id,
                kind,
                offset,
                limit,
            } => result_or_error(
                self.database
                    .call("portfolio_facts", move |store| {
                        store.portfolio_facts(&run_id, kind, offset, limit)
                    })
                    .await,
            ),
            crate::contracts::PortfolioAction::List { offset, limit } => result_or_error(
                self.database
                    .call("portfolio_list", move |store| {
                        store.list_portfolio_runs(offset, limit)
                    })
                    .await,
            ),
        }
    }

    #[tool(
        description = "Create or revise one validated immutable quant policy revision",
        input_schema = tagged_schema::<PolicyWrite>(),
        annotations(
            title = "Policy Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn policy_write(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let write: PolicyWrite = parse_arguments(arguments)?;
        if self.exposure.public_no_auth()
            && !matches!(
                &write,
                PolicyWrite::Preflight { .. } | PolicyWrite::CompilePreview { .. }
            )
        {
            return result_or_error::<()>(Err(LabError::Conflict(
                "policy mutation is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        match &write {
            PolicyWrite::Create { definition, .. } | PolicyWrite::Revise { definition, .. } => {
                definition
                    .validate()
                    .map_err(|error| invalid_params(&error))?;
            }
            // Sweep and compile-preview inputs are validated during expansion/compilation.
            PolicyWrite::Sweep { .. }
            | PolicyWrite::Preflight { .. }
            | PolicyWrite::CompilePreview { .. } => {}
        }
        let now = crate::contracts::UtcTimestamp::now();
        let result = match write {
            PolicyWrite::Sweep {
                request_id,
                family,
                template,
                mode,
                research,
            } => {
                self.database
                    .call("mcp_policy_sweep", move |store| {
                        Ok(serde_json::to_value(store.sweep_policy(
                            &request_id,
                            family,
                            &template,
                            &mode,
                            research.as_ref(),
                            now,
                        )?)?)
                    })
                    .await
            }
            PolicyWrite::Preflight {
                family,
                template,
                mode,
                research,
                ..
            } => crate::contracts::preflight_parameter_sweep(
                family,
                &template,
                &mode,
                research.as_ref(),
            )
            .and_then(|report| serde_json::to_value(report).map_err(LabError::from)),
            PolicyWrite::CompilePreview {
                spec,
                decision_interval,
            } => {
                backcraft_engine::policy_compiler::compile_compact_policy(&spec, decision_interval)
                    .and_then(|report| serde_json::to_value(report).map_err(LabError::from))
            }
            write => {
                self.database
                    .call("mcp_policy_write", move |store| {
                        Ok(serde_json::to_value(store.write_policy(&write, now)?)?)
                    })
                    .await
            }
        };
        result_or_error(result)
    }

    #[tool(
        description = "List policies, read an exact revision, inspect revision history, or list runs using it",
        input_schema = tagged_schema::<PolicyQuery>(),
        annotations(
            title = "Policy Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn policy_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let query: PolicyQuery = parse_arguments(arguments)?;
        validate_policy_query(&query).map_err(|error| invalid_params(&error))?;
        let result = self
            .database
            .call("mcp_policy_query", move |store| match query {
                PolicyQuery::List {
                    after_policy_id,
                    limit,
                } => serde_json::to_value(store.list_policies(after_policy_id.as_ref(), limit)?)
                    .map_err(Into::into),
                PolicyQuery::Get { reference } => store
                    .load_policy_revision(&reference)?
                    .ok_or_else(|| LabError::InvalidConfig("unknown policy revision".into()))
                    .and_then(|revision| serde_json::to_value(revision).map_err(Into::into)),
                PolicyQuery::History {
                    policy_id,
                    before_revision_number,
                    limit,
                } => serde_json::to_value(store.policy_history(
                    &policy_id,
                    before_revision_number,
                    limit,
                )?)
                .map_err(Into::into),
                PolicyQuery::Runs {
                    reference,
                    cursor,
                    limit,
                } => serde_json::to_value(store.policy_runs(&reference, cursor.as_ref(), limit)?)
                    .map_err(Into::into),
            })
            .await;
        result_or_error(result)
    }

    #[tool(
        description = "Delete only explicitly confirmed USER policies whose current policy and owned-revision scope is unreferenced; every submitted item is revalidated and durably read back. Each item echoes a resource_delete_preview taken on the desktop or via `backcraft call`",
        input_schema = tagged_schema::<PolicyDeleteWriteRequest>(),
        annotations(
            title = "Policy Delete Write",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn policy_delete_write(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        if self.exposure.public_no_auth() {
            return result_or_error::<()>(Err(LabError::Conflict(
                "destructive operations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        let request: PolicyDeleteWriteRequest = parse_arguments(arguments)?;
        match backcraft_runtime::control_services::DeletionService::new(self.database.clone())
            .write_policy_delete(request)
            .await
        {
            Ok(backcraft_runtime::control_services::PolicyDeleteWriteOutcome::Rejected(error)) => {
                typed_tool_error(&error)
            }
            Ok(backcraft_runtime::control_services::PolicyDeleteWriteOutcome::Readback(
                readback,
            )) => text_result(&readback),
            Err(error) => tool_error(&error),
        }
    }

    #[tool(
        description = "Read one policy-deletion request by its durable request ID without resuming work",
        input_schema = tagged_schema::<PolicyDeleteQueryRequest>(),
        annotations(
            title = "Policy Delete Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn policy_delete_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let request: PolicyDeleteQueryRequest = parse_arguments(arguments)?;
        let readback = self
            .database
            .call("policy_delete_readback", move |store| {
                store.policy_delete_readback(&request.request_id)
            })
            .await;
        result_or_error(readback)
    }

    #[tool(
        description = "List bounded durable run or job history using stable opaque cursors",
        input_schema = tagged_schema::<HistoryQuery>(),
        annotations(
            title = "History Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn history_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let query: HistoryQuery = parse_arguments(arguments)?;
        validate_history_query(&query).map_err(|error| invalid_params(&error))?;
        let result = self
            .database
            .call("mcp_history_query", move |store| match query {
                HistoryQuery::Runs { cursor, limit } => {
                    serde_json::to_value(store.run_history(cursor.as_ref(), limit)?)
                        .map_err(Into::into)
                }
                HistoryQuery::Jobs { cursor, limit } => {
                    serde_json::to_value(store.job_history(cursor.as_ref(), limit)?)
                        .map_err(Into::into)
                }
            })
            .await;
        result_or_error(result)
    }

    #[tool(
        description = "Resolve and freeze an explicit backtest plan with immutable input digests",
        input_schema = rmcp::handler::server::common::schema_for_type::<PlanRequest>(),
        annotations(
            title = "Plan Backtest",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn plan_backtest(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let request: PlanRequest = parse_arguments(arguments)?;
        if self.exposure.public_no_auth() {
            return result_or_error::<()>(Err(LabError::Conflict(
                "backtest planning is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        request
            .spec
            .validate()
            .map_err(|error| invalid_params(&error))?;
        let result = backcraft_runtime::plan_preparation::prepare(&self.database, request)
            .await
            .and_then(|plan| {
                let size = crate::contracts::plan_size(&plan)?;
                let mut value = serde_json::to_value(plan)?;
                value["active_limits"] = serde_json::to_value(crate::contracts::active_limits())?;
                value["request_size"] = serde_json::to_value(size)?;
                Ok(value)
            });
        result_or_error(result)
    }

    #[tool(
        description = "Estimate bounded backtest event counts and active limits from a top-level ExperimentSpec. Pure computation only; does not read or write datasets, policies, plans, or jobs. Use the returned segment guidance before planning a run.",
        input_schema = rmcp::handler::server::common::schema_for_type::<crate::contracts::ExperimentSpec>(),
        annotations(
            title = "Backtest Preflight",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn preflight_backtest(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let spec: crate::contracts::ExperimentSpec = parse_arguments(arguments)?;
        result_or_error(backcraft_research::planning::preflight_experiment_spec(
            &spec,
        ))
    }

    #[tool(
        description = "Submit a durable backtest job for a frozen plan and exact input digest; plans come from plan_backtest on the desktop or via `backcraft call`",
        input_schema = rmcp::handler::server::common::schema_for_type::<RunRequest>(),
        annotations(
            title = "Run Backtests",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn run_backtests(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let request: RunRequest = parse_arguments(arguments)?;
        if self.exposure.public_no_auth() {
            return result_or_error::<()>(Err(LabError::Conflict(
                "backtest job submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        let submission = JobSubmission {
            request_id: request.request_id.clone(),
            payload: JobPayload::Backtest { request },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }

    #[tool(
        description = "Get, request cancellation of, or retry one durable job by opaque ID",
        input_schema = rmcp::handler::server::common::schema_for_type::<JobControlParams>(),
        annotations(
            title = "Job Control",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn job_control(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: JobControlParams = parse_arguments(arguments)?;
        if self.exposure.public_no_auth()
            && matches!(
                params.action,
                JobControlAction::Cancel | JobControlAction::Retry
            )
        {
            return result_or_error::<()>(Err(LabError::Conflict(
                "job mutations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        let control = match params.action {
            JobControlAction::Get => JobControl::Get {
                job_id: params.job_id,
            },
            JobControlAction::Cancel => JobControl::Cancel {
                job_id: params.job_id,
            },
            JobControlAction::Retry => JobControl::Retry {
                job_id: params.job_id,
            },
        };
        public_job_result(self.jobs.control(control).await, &self.database).await
    }

    #[tool(
        description = "Read bounded model-ledger or shared-portfolio equity, allocation, attribution and regime results",
        input_schema = tagged_schema::<ResultQueryParams>(),
        annotations(
            title = "Result Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn result_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: ResultQueryParams = parse_arguments(arguments)?;
        match params {
            ResultQueryParams::Ledger { query } => {
                if query.limit == 0 || query.limit > 100 {
                    return Err(invalid_params(&LabError::InvalidConfig(
                        "result limit must be in 1..=100".into(),
                    )));
                }
                let start_offset = query.cursor.as_ref().map_or(0, |cursor| cursor.offset);
                let result = self
                    .database
                    .call("mcp_result_query", move |store| {
                        let value = result_page_value(store, store.query_result(&query)?)?;
                        Ok((value, store.result_query_model(&query)?))
                    })
                    .await;
                match result {
                    Ok((value, model_id)) => ledger_page_budget::ledger_page_result(
                        &value,
                        start_offset,
                        &model_id,
                        crate::transport::MAX_RESPONSE_BYTES
                            - ledger_page_budget::ENVELOPE_RESERVE_BYTES,
                    ),
                    Err(error) => tool_error(&error),
                }
            }
            ResultQueryParams::Summary { run_id } => {
                let result = self
                    .database
                    .call("mcp_run_summary", move |store| {
                        store
                            .load_run_summary(&run_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown run ID".into()))
                    })
                    .await;
                result_or_error(result)
            }
            ResultQueryParams::Costs { run_id, model_id } => {
                let result = self
                    .database
                    .call("mcp_model_costs", move |store| {
                        store
                            .load_model_cost_summary(&run_id, &model_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown run/model ID".into()))
                    })
                    .await;
                result_or_error(result)
            }
            ResultQueryParams::EquityChart {
                run_id,
                model_id,
                max_points,
            } => {
                let result = self
                    .database
                    .call("mcp_equity_chart", move |store| {
                        store.equity_chart_projection(&run_id, &model_id, max_points)
                    })
                    .await;
                equity_chart_result(result)
            }
            ResultQueryParams::DiagnosticDigest {
                run_id,
                model_id,
                trial_count,
            } => {
                let result = self
                    .database
                    .call("mcp_diagnostic_digest", move |store| {
                        let bundle = store
                            .load_run_bundle(&run_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown run ID".into()))?;
                        backcraft_reporting::reporting::diagnostic_digest::build_run_diagnostic_digest(
                            &bundle,
                            model_id.as_ref(),
                            trial_count,
                        )
                    })
                    .await;
                result_or_error(result)
            }
            query @ (ResultQueryParams::PortfolioSummary { .. }
            | ResultQueryParams::PortfolioEquity { .. }
            | ResultQueryParams::PortfolioAllocations { .. }
            | ResultQueryParams::PortfolioRebalances { .. }
            | ResultQueryParams::PortfolioContributions { .. }
            | ResultQueryParams::RegimeTimeline { .. }
            | ResultQueryParams::RegimeSummary { .. }) => {
                let result = self
                    .database
                    .call("mcp_portfolio_result", move |store| {
                        portfolio_result_value(store, query)
                    })
                    .await;
                result_or_error(result)
            }
        }
    }

    #[tool(
        description = "Submit creation of a complete or one-market immutable report package",
        input_schema = rmcp::handler::server::common::schema_for_type::<ExportReportParams>(),
        annotations(
            title = "Export Report",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn export_report(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: ExportReportParams = parse_arguments(arguments)?;
        if self.exposure.public_no_auth() {
            return result_or_error::<()>(Err(LabError::Conflict(
                "export job submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        let submission = JobSubmission {
            request_id: params.request_id,
            payload: JobPayload::Export {
                run_id: params.run_id,
                market: params.market,
            },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }

    #[tool(
        description = "Receive full exported files: list metadata by run_id, then read pinned-hash HEX chunks using each retrieval.read_arguments and next_offset; concatenate bytes and verify the full SHA-256",
        input_schema = tagged_schema::<crate::contracts::ArtifactQuery>(),
        annotations(title = "Receive Exported Files", read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn artifact_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        use crate::contracts::{
            ArtifactChunk, ArtifactEncoding, ArtifactQuery, ArtifactQueryResult,
            MAX_ARTIFACT_CHUNK_BYTES,
        };
        let query: ArtifactQuery = parse_arguments(arguments)?;
        match query {
            ArtifactQuery::List { run_id } => {
                let result = self
                    .database
                    .call("artifact_catalog", move |store| {
                        let artifacts = store.artifact_catalog(&run_id)?;
                        Ok(ArtifactQueryResult::Catalog {
                            run_id,
                            returned_count: u64::try_from(artifacts.len()).map_err(|_| {
                                LabError::ResourceLimit("artifact count overflow".into())
                            })?,
                            artifacts,
                        })
                    })
                    .await;
                result_or_error(result)
            }
            ArtifactQuery::Read {
                artifact_id,
                expected_sha256,
                offset,
                limit,
            } => {
                if !(1..=MAX_ARTIFACT_CHUNK_BYTES).contains(&limit) {
                    return Err(invalid_params(&LabError::InvalidConfig(
                        "artifact limit must be in 1..=131072 bytes".into(),
                    )));
                }
                let result = self
                    .database
                    .call("artifact_chunk", move |store| {
                        store.read_artifact_chunk(&artifact_id, &expected_sha256, offset, limit)
                    })
                    .await
                    .and_then(|read| {
                        let raw_bytes = u32::try_from(read.data.len())
                            .map_err(|_| LabError::ResourceLimit("chunk size overflow".into()))?;
                        let data_hex = encode_hex(&read.data);
                        Ok(ArtifactQueryResult::Chunk {
                            chunk: Box::new(ArtifactChunk {
                                artifact: read.artifact,
                                offset: read.offset,
                                raw_bytes,
                                encoding: ArtifactEncoding::Hex,
                                data_hex,
                                chunk_sha256: read.chunk_sha256,
                                next_offset: read.next_offset,
                            }),
                        })
                    });
                result_or_error(result)
            }
        }
    }

    #[tool(
        description = "Submit independent verification or replay for a catalogued export artifact",
        input_schema = rmcp::handler::server::common::schema_for_type::<VerifyRunParams>(),
        annotations(
            title = "Verify Run",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn verify_run(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: VerifyRunParams = parse_arguments(arguments)?;
        if self.exposure.public_no_auth() {
            return result_or_error::<()>(Err(LabError::Conflict(
                "verification job submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        let submission = JobSubmission {
            request_id: params.request_id,
            payload: JobPayload::Verify {
                artifact_id: params.artifact_id,
                replay: params.replay,
            },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }

    #[tool(
        description = "Preview the exact irreversible hard-delete scope of one registered resource (policy, dataset, job, run, evidence snapshot, artifact, suite, schedule, backup, paper_session): blockers, cascade dependents, retained shared rows, reclaimable files, expiring confirmation token",
        input_schema = tagged_schema::<DeleteResource>(),
        annotations(
            title = "Delete Preview",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn resource_delete_preview(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let resource: DeleteResource = parse_arguments(arguments)?;
        let result = self
            .database
            .call("resource_delete_preview", move |store| {
                store.delete_preview(&resource, crate::contracts::UtcTimestamp::now())
            })
            .await;
        result_or_error(result)
    }

    #[tool(
        description = "Execute the previewed hard delete before its token expires: business rows and exclusive files are really removed, live references refuse without cascade, queued/running jobs always refuse, and every caller of this instance shares the same contract",
        input_schema = tagged_schema::<HardDeleteRequest>(),
        annotations(
            title = "Hard Delete",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn resource_hard_delete(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let request: HardDeleteRequest = parse_arguments(arguments)?;
        if self.exposure.public_no_auth() {
            return result_or_error::<()>(Err(LabError::Conflict(
                "destructive operations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        let result =
            backcraft_runtime::control_services::DeletionService::new(self.database.clone())
                .hard_delete(request)
                .await;
        result_or_error(result)
    }

    #[tool(
        description = "Create, pause, resume or page durable batch/walk-forward suites. Candidates are exact policy revisions; selection uses past data, evaluation uses the committed winner, and results retain scenario/fold context.",
        input_schema = tagged_schema::<crate::contracts::ResearchSuiteAction>(),
        annotations(title = "Research Suite", read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn research_suite(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let action: crate::contracts::ResearchSuiteAction = parse_arguments(arguments)?;
        if self.exposure.public_no_auth()
            && matches!(
                &action,
                crate::contracts::ResearchSuiteAction::Create { .. }
                    | crate::contracts::ResearchSuiteAction::Pause { .. }
                    | crate::contracts::ResearchSuiteAction::Resume { .. }
            )
        {
            return result_or_error::<()>(Err(LabError::Conflict(
                "research suite mutations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        match &action {
            crate::contracts::ResearchSuiteAction::Create { request } => {
                backcraft_research::research::expand_geometry(request)
                    .map_err(|e| invalid_params(&e))?;
            }
            crate::contracts::ResearchSuiteAction::List { limit, .. }
            | crate::contracts::ResearchSuiteAction::Cases { limit, .. }
            | crate::contracts::ResearchSuiteAction::Comparisons { limit, .. } => {
                crate::contracts::validate_research_page(*limit).map_err(|e| invalid_params(&e))?;
            }
            _ => {}
        }
        result_or_error(self.jobs.research_suite(action).await)
    }

    #[tool(
        description = "Manage persistent completed-candle collection schedules and per-market freshness. Cadence coalesces missed ticks; collection and bounded retries use the owned durable runner.",
        input_schema = tagged_schema::<crate::contracts::CollectionScheduleAction>(),
        annotations(title = "Collection Schedule", read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = true)
    )]
    async fn collection_schedule(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let action: crate::contracts::CollectionScheduleAction = parse_arguments(arguments)?;
        if self.exposure.public_no_auth()
            && matches!(
                &action,
                crate::contracts::CollectionScheduleAction::Create { .. }
                    | crate::contracts::CollectionScheduleAction::Pause { .. }
                    | crate::contracts::CollectionScheduleAction::Resume { .. }
            )
        {
            return result_or_error::<()>(Err(LabError::Conflict(
                "schedule mutations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        match &action {
            crate::contracts::CollectionScheduleAction::Create { request } => {
                request.validate().map_err(|e| invalid_params(&e))?;
            }
            crate::contracts::CollectionScheduleAction::List { limit, .. } => {
                crate::contracts::validate_research_page(*limit).map_err(|e| invalid_params(&e))?;
            }
            _ => {}
        }
        result_or_error(self.jobs.collection_schedule(action).await)
    }

    #[tool(
        description = "Inspect storage capacity, health and growth, list backup receipts, or preview retention candidates. For growth, supply a previous sample from the same storage root to compare observations. Create backup, checkpoint, compact and hard_delete_batch change local storage. Hard deletion requires exact prior previews. Filesystem paths are not accepted.",
        input_schema = tagged_schema::<crate::contracts::StorageMaintenanceAction>(),
        annotations(title = "Storage Maintenance", read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn storage_maintenance(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let action: crate::contracts::StorageMaintenanceAction = parse_arguments(arguments)?;
        if self.exposure.public_no_auth()
            && !matches!(
                &action,
                crate::contracts::StorageMaintenanceAction::Usage
                    | crate::contracts::StorageMaintenanceAction::HealthDiagnostics
                    | crate::contracts::StorageMaintenanceAction::Growth { .. }
                    | crate::contracts::StorageMaintenanceAction::ListBackups
                    | crate::contracts::StorageMaintenanceAction::RetentionCandidates { .. }
            )
        {
            return result_or_error::<()>(Err(LabError::Conflict(
                "destructive or physical maintenance operations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            )));
        }
        if let crate::contracts::StorageMaintenanceAction::RetentionCandidates { limit, .. } =
            &action
        {
            crate::contracts::validate_research_page(*limit).map_err(|e| invalid_params(&e))?;
        }
        result_or_error(self.jobs.storage_maintenance(action).await)
    }

    #[tool(
        description = "Query Upbit account balances and currency holdings",
        annotations(
            title = "Upbit Account Balances",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn upbit_account_balances(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        match self.upbit_exchange.client().get_accounts().await {
            Ok(balances) => {
                let out = serde_json::json!({
                    "venue": "upbit",
                    "mode": if self.upbit_exchange.client().is_live() { "LIVE_HTTP_READ" } else { "HERMETIC_MOCK" },
                    "observed_at_utc": chrono::Utc::now().to_rfc3339(),
                    "accounts_count": balances.len(),
                    "balances": balances,
                });
                text_result(&out)
            }
            Err(error) => Ok(upbit_tool_error(&error)),
        }
    }

    #[tool(
        description = "Query Upbit market order chance, fee structure, and limits",
        input_schema = rmcp::handler::server::common::schema_for_type::<UpbitOrderChanceParams>(),
        annotations(
            title = "Upbit Order Chance",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn upbit_order_chance(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        let params: UpbitOrderChanceParams = parse_arguments(arguments)?;
        match self
            .upbit_exchange
            .client()
            .get_order_chance(&params.market)
            .await
        {
            Ok(chance) => text_result(&chance),
            Err(error) => Ok(upbit_tool_error(&error)),
        }
    }

    #[tool(
        description = "Query detailed information for an Upbit order by uuid or identifier",
        input_schema = rmcp::handler::server::common::schema_for_type::<UpbitOrderGetParams>(),
        annotations(
            title = "Upbit Order Get",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn upbit_order_get(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        let params: UpbitOrderGetParams = parse_arguments(arguments)?;
        match self
            .upbit_exchange
            .client()
            .get_order(params.uuid.as_deref(), params.identifier.as_deref())
            .await
        {
            Ok(order) => text_result(&order),
            Err(error) => Ok(upbit_tool_error(&error)),
        }
    }

    #[tool(
        description = "Query currently open orders on Upbit",
        input_schema = rmcp::handler::server::common::schema_for_type::<UpbitOpenOrdersParams>(),
        annotations(
            title = "Upbit Orders Open",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn upbit_orders_open(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        let params: UpbitOpenOrdersParams = parse_arguments(arguments)?;
        let page = params.page.unwrap_or(1);
        let limit = params.limit.unwrap_or(100);
        match self
            .upbit_exchange
            .client()
            .get_open_orders(params.market.as_deref(), params.page, params.limit)
            .await
        {
            Ok(records) => {
                let returned_count = u64::try_from(records.len())
                    .map_err(|_| McpError::internal_error("open order count exceeds u64", None))?;
                let full = returned_count == u64::from(limit);
                text_result(&UpbitOrdersPage {
                    venue: "upbit",
                    exchange_read_mode: if self.upbit_exchange.client().is_live() {
                        "LIVE_READ"
                    } else {
                        "MOCK"
                    },
                    order_scope: "OPEN",
                    observed_at_utc: chrono::Utc::now().to_rfc3339(),
                    page: Some(page),
                    limit,
                    returned_count,
                    records,
                    next_page: (full && page < 10_000).then_some(page + 1),
                    next_cursor: None,
                    truncated_reason: full.then_some("PAGE_LIMIT_REACHED"),
                    start_time: None,
                    end_time: None,
                    snapshot_end_time_utc: None,
                    snapshot_fence: None,
                    snapshot_digest: None,
                })
            }
            Err(error) => Ok(upbit_tool_error(&error)),
        }
    }

    #[tool(
        description = "Query closed/completed Upbit orders in bounded pages. Upbit supports a maximum 7-day time window and 1,000 records per request, but no provider page parameter. Legacy calls without page/snapshot fields preserve provider order; explicit snapshot paging uses deterministic created_at/UUID order. Reuse snapshot_end_time_utc, next_page, and snapshot_digest as expected_snapshot_digest for continuation; page > 1 without the digest is rejected and membership drift fails closed. The creation-time fence alone cannot freeze an earlier order's state. Narrow the time range when truncated_reason reports the provider cap.",
        input_schema = rmcp::handler::server::common::schema_for_type::<UpbitClosedOrdersParams>(),
        annotations(
            title = "Upbit Orders Closed",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn upbit_orders_closed(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        let params: UpbitClosedOrdersParams = parse_arguments(arguments)?;
        let page = params.page.unwrap_or(1);
        let explicit_snapshot_paging = params.page.is_some()
            || params.snapshot_end_time_utc.is_some()
            || params.expected_snapshot_digest.is_some();
        let limit = params.limit.unwrap_or(100);
        if !(1..=10_000).contains(&page)
            || !(1..=MAX_CLOSED_ORDER_SNAPSHOT_RECORDS).contains(&limit)
        {
            return Err(McpError::invalid_params(
                format!(
                    "closed order page must be in 1..=10000 and limit in 1..={MAX_CLOSED_ORDER_SNAPSHOT_RECORDS}"
                ),
                None,
            ));
        }
        if page > 1 && params.expected_snapshot_digest.is_none() {
            return Err(McpError::invalid_params(
                String::from("page > 1 requires expected_snapshot_digest from the prior page"),
                None,
            ));
        }
        let start_time = params.start_time.clone();
        let legacy_end_time = params.end_time.clone().or_else(|| params.cursor.clone());
        if let (Some(snapshot_end_time), Some(end_time)) =
            (&params.snapshot_end_time_utc, &legacy_end_time)
            && snapshot_end_time != end_time
        {
            return Err(McpError::invalid_params(
                String::from(
                    "snapshot_end_time_utc must match end_time/cursor when both are supplied",
                ),
                None,
            ));
        }
        let observed_at_utc = chrono::Utc::now().to_rfc3339();
        let snapshot_end_time_utc = params
            .snapshot_end_time_utc
            .clone()
            .or(legacy_end_time)
            .unwrap_or_else(|| observed_at_utc.clone());
        match self
            .upbit_exchange
            .client()
            .get_closed_orders(
                params.market.as_deref(),
                params.start_time.as_deref(),
                Some(&snapshot_end_time_utc),
                Some(MAX_CLOSED_ORDER_SNAPSHOT_RECORDS),
            )
            .await
        {
            Ok(records) => {
                let provider_limit_reached = u64::try_from(records.len()).ok()
                    == Some(u64::from(MAX_CLOSED_ORDER_SNAPSHOT_RECORDS));
                let page_result = closed_orders_page(
                    records,
                    page,
                    limit,
                    provider_limit_reached,
                    explicit_snapshot_paging,
                )
                .map_err(|error| invalid_params(&error))?;
                if params
                    .expected_snapshot_digest
                    .as_ref()
                    .is_some_and(|expected| expected != &page_result.snapshot_digest)
                {
                    return tool_error(&LabError::Conflict(
                        "closed-order snapshot changed between pages; restart from page 1".into(),
                    ));
                }
                let returned_count = u64::try_from(page_result.records.len()).map_err(|_| {
                    McpError::internal_error("closed order count exceeds u64", None)
                })?;
                let snapshot_digest = page_result.snapshot_digest.as_str().to_owned();
                let next_cursor = if returned_count == u64::from(limit) {
                    page_result.records.last().map(|r| r.created_at.clone())
                } else {
                    None
                };
                text_result(&UpbitOrdersPage {
                    venue: "upbit",
                    exchange_read_mode: if self.upbit_exchange.client().is_live() {
                        "LIVE_READ"
                    } else {
                        "MOCK"
                    },
                    order_scope: "CLOSED",
                    observed_at_utc,
                    page: explicit_snapshot_paging.then_some(page),
                    limit,
                    returned_count,
                    records: page_result.records,
                    next_page: page_result.next_page,
                    next_cursor,
                    truncated_reason: page_result.truncated_reason,
                    start_time,
                    end_time: params.end_time.or(params.cursor),
                    snapshot_end_time_utc: Some(snapshot_end_time_utc),
                    snapshot_fence: Some("CREATED_AT_UPPER_BOUND_ONLY"),
                    snapshot_digest: Some(snapshot_digest),
                })
            }
            Err(error) => Ok(upbit_tool_error(&error)),
        }
    }

    async fn resolve_order_preview_liquidity(
        &self,
        params: &UpbitOrderPreviewParams,
        guard: OrderbookLiquidityGuard,
    ) -> Result<Option<OrderPreviewLiquidityContext>, LabError> {
        let check_book = params.check_orderbook || guard.is_active();
        if !check_book && !params.check_instrument_rules {
            return Ok(None);
        }
        let Ok(market_id) = MarketId::parse_upbit(&params.market.to_uppercase()) else {
            return Ok(None);
        };

        let (orderbook, orderbook_source, effective_guard) = if check_book {
            let resolved = self
                .jobs
                .resolve_orderbook_snapshot(
                    &market_id,
                    MicrostructureSourcePreference::RealtimeOrRest,
                    guard.effective_max_orderbook_age_seconds(),
                )
                .await?;
            let (orderbook, orderbook_source) = match resolved {
                Some((book, source)) => (Some(book), Some(source)),
                None => (None, None),
            };
            // Fail closed with OrderbookUnavailable when check_orderbook was explicitly
            // requested even if no spread/slippage/age bound was provided.
            let effective_guard = if orderbook.is_none() && !guard.is_active() {
                OrderbookLiquidityGuard {
                    max_orderbook_age_seconds: Some(DEFAULT_ORDERBOOK_MAX_AGE_SECONDS),
                    ..guard
                }
            } else {
                guard
            };
            (orderbook, orderbook_source, effective_guard)
        } else {
            (None, None, guard)
        };

        let (instrument_tick_size, investment_warning) = if params.check_instrument_rules {
            let ord_type_lower = params.ord_type.to_lowercase();
            let side_lower = params.side.to_lowercase();

            let instrument_tick_size = match self.jobs.resolve_instrument_rule(&market_id).await? {
                Some(rule) => Some(rule.tick_size_krw),
                None if ord_type_lower == "limit" => {
                    return Err(LabError::BlockedEvidence(format!(
                        "INSTRUMENT_TICK_RULE_UNAVAILABLE: no Upbit orderbook instrument rule found for {market_id}"
                    )));
                }
                None => None,
            };

            let investment_warning = match self
                .jobs
                .resolve_market_catalog_entry(&market_id)
                .await?
            {
                Some(entry) => Some(entry.investment_warning),
                None if side_lower == "bid" => {
                    return Err(LabError::BlockedEvidence(format!(
                        "MARKET_NOT_LISTED_IN_KRW_CATALOG: {market_id} is not listed in the Upbit KRW market catalog"
                    )));
                }
                None => None,
            };
            (instrument_tick_size, investment_warning)
        } else {
            (None, None)
        };

        Ok(Some(OrderPreviewLiquidityContext {
            orderbook,
            orderbook_source,
            guard: effective_guard,
            instrument_tick_size,
            investment_warning,
            allow_investment_warning: params.allow_investment_warning,
        }))
    }

    #[tool(
        description = "Deterministically preview and validate an order with tick rules, minimum notional (5,000 KRW), fees, optional live orderbook liquidity guard and authoritative instrument/warning rules, and cryptographic intent digest",
        input_schema = rmcp::handler::server::common::schema_for_type::<UpbitOrderPreviewParams>(),
        annotations(
            title = "Upbit Order Preview",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn upbit_order_preview(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: UpbitOrderPreviewParams = parse_arguments(arguments)?;
        let guard = OrderbookLiquidityGuard {
            max_spread_bps: params.max_spread_bps,
            max_estimated_slippage_bps: params.max_estimated_slippage_bps,
            max_orderbook_age_seconds: params.max_orderbook_age_seconds,
        };
        guard.validate().map_err(|error| invalid_params(&error))?;

        let price = params
            .price
            .as_deref()
            .map(std::str::FromStr::from_str)
            .transpose()
            .map_err(|e| upbit_invalid_params(format!("invalid price: {e}")))?;
        let volume = params
            .volume
            .as_deref()
            .map(std::str::FromStr::from_str)
            .transpose()
            .map_err(|e| upbit_invalid_params(format!("invalid volume: {e}")))?;
        let current_krw_balance = params
            .current_krw_balance
            .as_deref()
            .map(std::str::FromStr::from_str)
            .transpose()
            .map_err(|e| upbit_invalid_params(format!("invalid current_krw_balance: {e}")))?;
        let current_coin_balance = params
            .current_coin_balance
            .as_deref()
            .map(std::str::FromStr::from_str)
            .transpose()
            .map_err(|e| upbit_invalid_params(format!("invalid current_coin_balance: {e}")))?;
        let stop_price = params
            .stop_price
            .as_deref()
            .map(std::str::FromStr::from_str)
            .transpose()
            .map_err(|e| upbit_invalid_params(format!("invalid stop_price: {e}")))?;
        let max_loss_krw = params
            .max_loss_krw
            .as_deref()
            .map(std::str::FromStr::from_str)
            .transpose()
            .map_err(|e| upbit_invalid_params(format!("invalid max_loss_krw: {e}")))?;

        let liquidity_ctx = match self.resolve_order_preview_liquidity(&params, guard).await {
            Ok(ctx) => ctx,
            Err(error) => return tool_error(&error),
        };

        let req = OrderPreviewRequest {
            market: params.market,
            side: params.side,
            ord_type: params.ord_type,
            price,
            volume,
            current_krw_balance,
            current_coin_balance,
            stop_price,
            max_loss_krw,
        };

        match OrderPreview::build_with_liquidity(req, liquidity_ctx, chrono::Utc::now()) {
            Ok(preview) => text_result(&preview),
            Err(error) => Ok(preview_tool_error(&error)),
        }
    }

    #[tool(
        description = "Send official non-executing test order to POST /v1/orders/test (zero execution, zero balance change)",
        input_schema = rmcp::handler::server::common::schema_for_type::<UpbitOrderTestParams>(),
        annotations(
            title = "Upbit Order Test",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn upbit_order_test(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_private_exchange_access() {
            return tool_error(&error);
        }
        let params: UpbitOrderTestParams = parse_arguments(arguments)?;
        let req = UpbitTestOrderRequest {
            market: params.market,
            side: params.side,
            ord_type: params.ord_type,
            volume: params.volume,
            price: params.price,
            identifier: params.identifier,
        };
        match self.upbit_exchange.client().post_order_test(&req).await {
            Ok(response) => text_result(&response),
            Err(error) => Ok(upbit_tool_error(&error)),
        }
    }

    #[tool(
        description = "Reconcile order state, fills, partials, and residuals against exchange order details",
        input_schema = rmcp::handler::server::common::schema_for_type::<UpbitOrderReconcileParams>(),
        annotations(
            title = "Upbit Order Reconcile",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn upbit_order_reconcile(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_private_exchange_access() {
            return tool_error(&error);
        }
        let params: UpbitOrderReconcileParams = parse_arguments(arguments)?;
        let expected_volume = params
            .expected_volume
            .parse::<rust_decimal::Decimal>()
            .map_err(|e| upbit_invalid_params(format!("invalid expected_volume: {e}")))?;
        match self
            .upbit_exchange
            .client()
            .get_order(params.uuid.as_deref(), params.identifier.as_deref())
            .await
        {
            Ok(detail) => {
                let report = reconcile_order_detail(expected_volume, &detail);
                text_result(&report)
            }
            Err(error) => Ok(upbit_tool_error(&error)),
        }
    }

    #[tool(
        description = "Read paper start options, sessions, receipts or events. For query-only saved facts use review_events: pins as_of_sequence, returns original configuration and bounded events without polling/reconciliation. Echo as_of_sequence with after_sequence on continuation. Legacy list/get/events may advance paper processing. Policy AST is resolved by exact configuration.policy_ref; condition evaluation and independent strategy/indicator audits are not provided by review_events.",
        input_schema = tagged_schema::<PaperSessionQuery>(),
        annotations(
            title = "Paper Session Query",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn paper_session_query(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let (query, shape, started_at) = parse_and_validate_paper_query::<PaperSessionQuery>(
            PaperQueryDiagnosticTool::Session,
            arguments,
            &context,
            validate_paper_session_query,
        )?;
        let response = result_or_error(self.jobs.paper_session_query(query).await);
        complete_paper_query_dispatch(&context, shape, started_at, &response);
        response
    }

    #[tool(
        description = "Read-only saved paper decisions, audits, virtual counterfactuals and policy shadow comparison. Shadow pins a paper session sequence, baseline revision and latest finalized market cutoff, then replays a candidate in a separate virtual account. Decision review pins event_sequence/as_of_sequence; missing trace remains unknown. compare_contract takes caller expectations and resolves observed facts from storage. No polling, reconciliation, policy writes or order admission.",
        input_schema = paper_review_tool_input_schema(),
        annotations(
            title = "Paper Saved Evidence Review",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn paper_review_query(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let (query, shape, started_at) = parse_and_validate_paper_query::<PaperReviewQuery>(
            PaperQueryDiagnosticTool::Review,
            arguments,
            &context,
            PaperReviewQuery::validate,
        )?;
        let response = result_or_error(self.jobs.paper_review_query(query).await);
        complete_paper_query_dispatch(&context, shape, started_at, &response);
        response
    }

    #[tool(
        description = "Read complete bounded period decision counts, exact matching saved decisions, original explanation, or previous/selected recorded-decision comparisons. Uses one explicit PAPER or AUTOMATION session and immutable policy identity. Follow-ups require the overview selection fence: paper event prefix or unchanged saved automation snapshot digest. Changed automation evidence requires explicit refresh. On the decision action, detail=trace (default) returns full condition rows; detail=summary keeps the unified rationale and capture status while omitting raw condition rows. No AI, replay, polling, reconciliation or order effects. AUTOMATION requires the existing private trading-read permission.",
        input_schema = decision_analysis_tool_input_schema(),
        annotations(
            title = "Saved Decision Analysis",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn decision_analysis_query(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let input: DecisionAnalysisToolInput = parse_arguments(arguments)?;
        let (query, detail) = input.into_query();
        query.validate().map_err(|error| invalid_params(&error))?;
        if query.requires_trading_read()
            && let Err(error) = self.require_trading_read(&context)
        {
            return self.trading_permission_error(error);
        }
        let result = self.jobs.decision_analysis_query(query).await;
        match detail {
            DecisionAnalysisDetailFormat::Summary => {
                decision_analysis_summary_result(result, &context.id)
            }
            DecisionAnalysisDetailFormat::Trace => decision_analysis_result(result, &context.id),
        }
    }

    #[tool(
        description = "Create-and-start, pause, resume, or stop a persistent virtual paper investment session with request_id idempotency and expected_sequence CAS",
        input_schema = tagged_schema::<PaperSessionWrite>(),
        annotations(
            title = "Paper Session Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn paper_session_write(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let write: PaperSessionWrite = parse_arguments(arguments)?;
        if self.exposure.public_no_auth() {
            return result_or_error::<()>(Err(LabError::Conflict(
                "paper session mutation is disabled when public_no_auth is enabled; authenticated local, desktop, or bearer access required".into(),
            )));
        }
        result_or_error(self.jobs.paper_session_write(write).await)
    }

    #[tool(
        description = "Read private strategy automation sessions, the bounded dashboard summary, account-level composite KST daily settlements (daily_settlement), daily starting baseline, exact decision candles and saved evaluations, linked order/fill events, deterministic performance reports, individual trade episodes (trade_episodes), version-pinned bounded period reviews, strategy adoption approval checks/records/policy/audit (approval_check, approval_get, approvals, adoption_policy, adoption_audit), and hash-pinned CSV/JSON export chunks",
        input_schema = tagged_schema::<AutomationSessionQuery>(),
        annotations(
            title = "Strategy Automation Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn automation_session_query(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        let query: AutomationSessionQuery = parse_arguments(arguments)?;
        validate_automation_query(&query).map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.automation_session_query(query).await)
    }

    #[tool(
        description = "Verify an Alexandria daily debrief receipt against the server's persisted KST daily settlement digest and session_digests coverage, then import it idempotently through the sole database owner (CLI loopback and Desktop only; never exposed on remote OAuth or public exposures)",
        input_schema = tagged_schema::<AlexandriaDebriefReceipt>(),
        annotations(
            title = "Import Alexandria Daily Debrief Receipt",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn daily_debrief_receipt(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "daily debrief receipt import is disabled when public_no_auth is enabled; authenticated local, desktop, or CLI owner access required".into(),
            ));
        }
        let receipt: AlexandriaDebriefReceipt = parse_arguments(arguments)?;
        receipt.validate().map_err(|error| invalid_params(&error))?;
        validate_automation_account_identity(receipt.mode, &receipt.account_identity)
            .map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.import_daily_debrief_receipt(receipt).await)
    }

    #[tool(
        description = "Register an immutable strategy adoption approval (register_approval: freezes policy revision, dataset digest, market, interval, cost assumptions, capital, warmup, window, stop-loss/cooldown, risk ceilings, pre-result criteria timestamp <= evaluation timestamp, and validity range), update per-account adoption enforcement policy (set_adoption_policy: OBSERVE_LEGACY vs ENFORCE_LIVE_APPROVAL; relaxing back to OBSERVE_LEGACY requires Desktop authority), or explicitly bind an existing non-stopped session to a matching valid approval under expected_sequence CAS (bind_approval after observe-first approval_check). Independent of live_order_control send permission.",
        input_schema = tagged_schema::<AutomationAdoptionWrite>(),
        annotations(
            title = "Strategy Adoption Approval Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn automation_adoption_write(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_permission(&context, true) {
            return self.trading_permission_error(error);
        }
        let write: AutomationAdoptionWrite = parse_arguments(arguments)?;
        if !matches!(self.exposure, McpExposure::Desktop)
            && matches!(
                &write,
                AutomationAdoptionWrite::SetAdoptionPolicy {
                    enforcement: AutomationAdoptionEnforcementMode::ObserveLegacy,
                    ..
                }
            )
        {
            return tool_error(&LabError::Conflict(
                "relaxing adoption enforcement policy to OBSERVE_LEGACY requires Desktop authority"
                    .into(),
            ));
        }
        result_or_error(self.jobs.automation_adoption_write(write).await)
    }

    #[tool(
        description = "Configure account-wide shared capital caps and held funds (set_account_cap: hard upper bound over active strategy allocations + account_held_funds_krw, monotonic version CAS), allocate approval-backed per-strategy capital and risk limits (allocate_capital: verified against Stage D Item 08 approval_id and account cap), update an active allocation (update_allocation), recall unreserved strategy capital (recall_capital: refused atomically if exceeding unreserved cash or while unresolved orders exist), or bind an unassigned allocation to a fresh matching session (bind_allocation_session).",
        input_schema = tagged_schema::<AutomationCapitalWrite>(),
        annotations(
            title = "Strategy Capital Allocation Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn automation_capital_write(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_permission(&context, true) {
            return self.trading_permission_error(error);
        }
        let write: AutomationCapitalWrite = parse_arguments(arguments)?;
        write.validate().map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.automation_capital_write(write).await)
    }

    #[tool(
        description = "Start a frozen-policy LIVE strategy automation session (MOCK mode is retired; real-time paper trading uses paper_session_write on the desktop or via `backcraft call`; optional approval_id is verified field-by-field before session creation and required when ENFORCE_LIVE_APPROVAL policy is active), record/verify an account daily starting baseline, acknowledge an exact external KRW or coin flow on a LIVE account (acknowledge_account_flow: fresh account read, confirmation ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW, coins named in expected_asset_deltas; outflows such as a withdrawal or a coin sold outside the app only from the desktop app; every running or flow-fenced LIVE session on the account becomes PAUSED and needs an explicit resume, listed in account_flow_acknowledgement.affected_sessions; sessions holding a position are unprotected while paused, so resume them (or close the position) right after acknowledging), or pause, resume, stop, or cancel an owned automation order. Optional active_from/active_until (UTC) on start, or set_window on any non-stopped session (replaces both; omitted = unbounded; starts or resumes nothing), bound when the strategy acts (setting either bound requires risk hard_stop_loss_bps; clearing both does not): a decision candle closing outside [active_from, active_until) holds with reason OUTSIDE_ACTIVE_WINDOW (no entry, no strategy exit) while the hard stop-loss is still judged, and a buy is sent only while now is inside the window; once past active_until a session with no position and no open order is stopped, one holding a position keeps running and is never force-sold",
        input_schema = tagged_schema::<AutomationSessionWrite>(),
        annotations(
            title = "Strategy Automation Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn automation_session_write(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_permission(&context, true) {
            return self.trading_permission_error(error);
        }
        let write: AutomationSessionWrite = parse_arguments(arguments)?;
        if !matches!(self.exposure, McpExposure::Desktop)
            && !matches!(
                &write,
                AutomationSessionWrite::Start { .. }
                    | AutomationSessionWrite::Pause { .. }
                    | AutomationSessionWrite::Resume { .. }
                    | AutomationSessionWrite::Stop { .. }
                    | AutomationSessionWrite::AcknowledgeAccountFlow { .. }
                    | AutomationSessionWrite::SetWindow { .. }
            )
        {
            return tool_error(&LabError::Conflict("OAuth trading control permits only start, pause, resume, stop, set_window and acknowledge_account_flow; order cancellation and baseline changes require Desktop authority".into()));
        }
        // An outflow (KRW or coin) lowers the activation loss reference, so
        // only the desktop app may acknowledge one; an inflow can only tighten it.
        if !matches!(self.exposure, McpExposure::Desktop) && write.acknowledges_an_outflow() {
            return tool_error(&LabError::Conflict("OAuth trading control may acknowledge only inflows (no negative expected_delta_krw or expected_asset_deltas); an outflow, including a coin sold or withdrawn outside the app, must be acknowledged from the desktop app because it lowers the activation loss reference".into()));
        }
        if matches!(
            &write,
            AutomationSessionWrite::Start {
                mode: AutomationSessionMode::Mock,
                ..
            }
        ) {
            return tool_error(&LabError::InvalidConfig(
                "MOCK automation mode is retired; use paper_session_write (desktop or `backcraft call`) for real-time WebSocket + REST-backfill paper trading, and automation_session_write(mode=LIVE) for live Upbit execution".into(),
            ));
        }
        if let AutomationSessionWrite::Resume { session_id, .. } = &write {
            let session_id = session_id.clone();
            match self
                .database
                .call("automation_session_mode", move |store| {
                    store.automation_session_mode(&session_id)
                })
                .await
            {
                Ok(Some(AutomationSessionMode::Mock)) => {
                    return tool_error(&LabError::InvalidConfig(
                        "MOCK automation mode is retired; historical MOCK sessions may only be inspected, stopped, or deleted".into(),
                    ));
                }
                Ok(Some(AutomationSessionMode::Live) | None) => {}
                Err(error) => return tool_error(&error),
            }
        }
        result_or_error(self.jobs.automation_session_write(write).await)
    }

    #[tool(
        description = "Read or explicitly enable/disable the shared live order-sending gate. Starts and restarts OFF in managed mode. Enable requires confirmation ENABLE_LIVE_ORDER_SENDING, request_id, expected_sequence and expected_epoch; disable blocks new sends and never cancels exchange orders. This does not start/resume strategies or clear emergency admission. Read a request receipt after uncertain replies.",
        input_schema = rmcp::handler::server::common::schema_for_type::<LiveOrderControlRequest>(),
        annotations(title = "Live Order Sending", read_only_hint = false, destructive_hint = true,
            idempotent_hint = true, open_world_hint = false)
    )]
    async fn live_order_control(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        let request: LiveOrderControlRequest = parse_arguments(arguments)?;
        if request.action.is_mutation()
            && let Err(error) = self.require_trading_permission(&context, true)
        {
            return self.trading_permission_error(error);
        }
        result_or_error(self.live_order_control.execute(request).await)
    }

    #[tool(
        description = "Read or mutate the durable server-side trading admission control. Mutations require request_id and expected_sequence; Start/Resume require the independent operator effect gate and an explicitly authorized trading-control capability. Emergency stop only latches new-order admission and never submits or cancels exchange orders. Clearing it is a desktop-only operator act, as is releasing a stopped LIVE session's position claim; neither is served here.",
        input_schema = rmcp::handler::server::common::schema_for_type::<TradingControlRequest>(),
        annotations(
            title = "Trading Control",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn trading_control(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        let request: TradingControlRequest = parse_arguments(arguments)?;
        if request.action.is_mutation() {
            if let Err(error) = self.require_trading_permission(&context, true) {
                return self.trading_permission_error(error);
            }
            if let Some(approval) =
                self.operator_approver
                    .approve(self.exposure, self.remote_trading_enabled, &context)
            {
                return result_or_error(
                    self.trading_control
                        .execute_with_operator_approval(request, approval)
                        .await,
                );
            }
        }
        result_or_error(self.trading_control.execute(request).await)
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        result.push(char::from(DIGITS[usize::from(byte >> 4)]));
        result.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    result
}

fn validate_page_limit(limit: u32) -> Result<(), LabError> {
    if limit == 0 || limit > MAX_DATASET_PAGE_RECORDS {
        Err(LabError::InvalidConfig(format!(
            "dataset limit must be in 1..={MAX_DATASET_PAGE_RECORDS}"
        )))
    } else {
        Ok(())
    }
}

struct ClosedOrdersPageSlice {
    records: Vec<UpbitOrderDetail>,
    next_page: Option<u32>,
    truncated_reason: Option<&'static str>,
    snapshot_digest: crate::contracts::ContentHash,
}

fn closed_orders_page(
    mut records: Vec<UpbitOrderDetail>,
    page: u32,
    limit: u32,
    provider_limit_reached: bool,
    canonical_paging: bool,
) -> Result<ClosedOrdersPageSlice, LabError> {
    if !(1..=10_000).contains(&page) || !(1..=MAX_CLOSED_ORDER_SNAPSHOT_RECORDS).contains(&limit) {
        return Err(LabError::InvalidConfig(
            "closed order page must be in 1..=10000 and limit must be in 1..=1000".into(),
        ));
    }

    // Continuation digests stay canonical even when a legacy page keeps provider order.
    let mut canonical_records = records.clone();
    canonical_records.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| left.uuid.cmp(&right.uuid))
    });
    let snapshot_digest = crate::contracts::ContentHash::of_value(&canonical_records)?;
    if canonical_paging {
        records = canonical_records;
    }
    let offset = u64::from(page - 1)
        .checked_mul(u64::from(limit))
        .ok_or_else(|| LabError::ResourceLimit("closed order page offset overflow".into()))?;
    let start = usize::try_from(offset)
        .map_err(|_| LabError::ResourceLimit("closed order page offset exceeds capacity".into()))?;
    let page_limit = usize::try_from(limit)
        .map_err(|_| LabError::ResourceLimit("closed order page limit exceeds capacity".into()))?;
    let end = start.saturating_add(page_limit).min(records.len());
    let page_records = if start < records.len() {
        records[start..end].to_vec()
    } else {
        Vec::new()
    };
    let next_page = if canonical_paging && end < records.len() {
        page.checked_add(1)
    } else {
        None
    };
    let truncated_reason = if canonical_paging && provider_limit_reached {
        Some("POSSIBLY_TRUNCATED_AT_UPBIT_LIMIT_NARROW_TIME_RANGE")
    } else if canonical_paging && next_page.is_some() {
        Some("PAGE_LIMIT_REACHED")
    } else if !canonical_paging && page_records.len() == page_limit {
        Some("TIME_RANGE_OR_LIMIT_REACHED")
    } else {
        None
    };
    Ok(ClosedOrdersPageSlice {
        records: page_records,
        next_page,
        truncated_reason,
        snapshot_digest,
    })
}

fn validate_history_limit(limit: u32) -> Result<(), LabError> {
    if (1..=100).contains(&limit) {
        Ok(())
    } else {
        Err(LabError::InvalidConfig(
            "history limit must be in 1..=100".into(),
        ))
    }
}

fn validate_policy_query(query: &PolicyQuery) -> Result<(), LabError> {
    match query {
        PolicyQuery::List { limit, .. }
        | PolicyQuery::History { limit, .. }
        | PolicyQuery::Runs { limit, .. } => validate_history_limit(*limit),
        PolicyQuery::Get { .. } => Ok(()),
    }
}

fn validate_paper_session_query(query: &PaperSessionQuery) -> Result<(), LabError> {
    match query {
        PaperSessionQuery::List { limit, .. }
        | PaperSessionQuery::Events { limit, .. }
        | PaperSessionQuery::ReviewEvents { limit, .. } => validate_history_limit(*limit),
        PaperSessionQuery::StartOptions
        | PaperSessionQuery::Get { .. }
        | PaperSessionQuery::Request { .. } => Ok(()),
    }
}

fn parse_and_validate_paper_query<T>(
    tool: PaperQueryDiagnosticTool,
    arguments: JsonObject,
    context: &RequestContext<RoleServer>,
    validate: fn(&T) -> Result<(), LabError>,
) -> Result<(T, PaperQueryDiagnosticShape, std::time::Instant), McpError>
where
    T: serde::de::DeserializeOwned,
{
    let started_at = std::time::Instant::now();
    let shape = PaperQueryDiagnosticShape::from_arguments(tool, &arguments);
    record_paper_query_entry(context, shape);
    let query: T = match parse_arguments(arguments) {
        Ok(query) => query,
        Err(error) => {
            record_paper_query_completion(
                context,
                shape,
                PaperQueryDiagnosticStage::ParseError,
                PaperQueryDiagnosticOutcome::InvalidParams,
                started_at,
            );
            return Err(error);
        }
    };
    if let Err(error) = validate(&query) {
        record_paper_query_completion(
            context,
            shape,
            PaperQueryDiagnosticStage::ValidationError,
            PaperQueryDiagnosticOutcome::InvalidParams,
            started_at,
        );
        return Err(invalid_params(&error));
    }
    Ok((query, shape, started_at))
}

fn complete_paper_query_dispatch(
    context: &RequestContext<RoleServer>,
    shape: PaperQueryDiagnosticShape,
    started_at: std::time::Instant,
    response: &Result<CallToolResult, McpError>,
) {
    let outcome = match response {
        Ok(result) if result.is_error == Some(true) => PaperQueryDiagnosticOutcome::ToolError,
        Ok(_) => PaperQueryDiagnosticOutcome::Success,
        Err(_) => PaperQueryDiagnosticOutcome::RpcError,
    };
    record_paper_query_completion(
        context,
        shape,
        PaperQueryDiagnosticStage::Dispatch,
        outcome,
        started_at,
    );
}

fn validate_automation_query(query: &AutomationSessionQuery) -> Result<(), LabError> {
    match query {
        AutomationSessionQuery::Dashboard {
            kst_date: Some(date),
            ..
        } => backcraft_reporting::reporting::metrics::kst_day_utc_bounds(date).map(|_| ()),
        AutomationSessionQuery::DailySettlement {
            account_identity,
            mode,
            kst_date,
        } => {
            validate_automation_account_identity(*mode, account_identity)?;
            if let Some(date) = kst_date.as_deref() {
                backcraft_reporting::reporting::metrics::kst_day_utc_bounds(date)?;
                alexandria_daily_debrief_logical_key(account_identity, date)?;
            } else {
                alexandria_daily_debrief_logical_key(account_identity, "2026-01-01")?;
            }
            Ok(())
        }
        AutomationSessionQuery::List { limit, .. }
        | AutomationSessionQuery::Events { limit, .. }
        | AutomationSessionQuery::Ledger { limit, .. }
        | AutomationSessionQuery::Approvals { limit, .. }
        | AutomationSessionQuery::AdoptionAudit { limit, .. }
        | AutomationSessionQuery::CapitalAllocations { limit, .. }
        | AutomationSessionQuery::CapitalEvents { limit, .. } => validate_history_limit(*limit),
        AutomationSessionQuery::AdoptionPolicy {
            account_identity,
            mode,
        }
        | AutomationSessionQuery::AccountCapitalCap {
            account_identity,
            mode,
        } => validate_automation_account_identity(*mode, account_identity),
        AutomationSessionQuery::Decisions { limit, .. } => {
            if (1..=100).contains(limit) {
                Ok(())
            } else {
                Err(LabError::InvalidConfig(
                    "automation decision page limit must be in 1..=100".into(),
                ))
            }
        }
        AutomationSessionQuery::PeriodReview {
            kst_date,
            period_start_utc,
            period_end_utc,
            offset,
            limit,
            ..
        } => backcraft_contracts::validate_period_review_window(
            kst_date.as_deref(),
            *period_start_utc,
            *period_end_utc,
            *offset,
            *limit,
        )
        .map(|_| ()),
        AutomationSessionQuery::Get { .. }
        | AutomationSessionQuery::Request { .. }
        | AutomationSessionQuery::Baseline { .. }
        | AutomationSessionQuery::Decision { .. }
        | AutomationSessionQuery::Performance { .. }
        | AutomationSessionQuery::TradeEpisodes { .. }
        | AutomationSessionQuery::Dashboard { .. }
        | AutomationSessionQuery::ExportManifest { .. }
        | AutomationSessionQuery::ExportRead { .. }
        | AutomationSessionQuery::ApprovalCheck { .. }
        | AutomationSessionQuery::ApprovalGet { .. }
        | AutomationSessionQuery::SessionCapital { .. } => Ok(()),
    }
}

fn validate_history_query(query: &HistoryQuery) -> Result<(), LabError> {
    match query {
        HistoryQuery::Runs { limit, .. } | HistoryQuery::Jobs { limit, .. } => {
            validate_history_limit(*limit)
        }
    }
}

fn dataset_page(
    snapshot: crate::contracts::DatasetSnapshot,
    offset: u64,
    limit: u32,
) -> Result<DatasetQueryResult, LabError> {
    let offset = usize::try_from(offset)
        .map_err(|_| LabError::ResourceLimit("dataset offset exceeds platform capacity".into()))?;
    let limit = usize::try_from(limit)
        .map_err(|_| LabError::ResourceLimit("dataset limit exceeds platform capacity".into()))?;
    let total = snapshot.observations.len();
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let observations = snapshot.observations[start..end].to_vec();
    let next_offset = if end < total {
        Some(u64::try_from(end).map_err(|_| {
            LabError::ResourceLimit("dataset cursor exceeds platform capacity".into())
        })?)
    } else {
        None
    };
    Ok(DatasetQueryResult::Snapshot {
        manifest: Box::new(dataset_summary(snapshot.manifest)?),
        returned_count: u64::try_from(observations.len()).map_err(|_| {
            LabError::ResourceLimit("dataset page count exceeds platform capacity".into())
        })?,
        total_count: u64::try_from(total).map_err(|_| {
            LabError::ResourceLimit("dataset row count exceeds platform capacity".into())
        })?,
        truncated_reason: next_offset
            .is_some()
            .then(|| "page limit reached; continue with next_offset".into()),
        observations,
        next_offset,
    })
}

fn dataset_summary(manifest: DatasetManifest) -> Result<DatasetSummary, LabError> {
    let total_quality_issues = u64::try_from(manifest.quality_issues.len()).map_err(|_| {
        LabError::ResourceLimit("quality issue count exceeds platform capacity".into())
    })?;
    let raw_object_count = u64::try_from(manifest.raw_objects.len()).map_err(|_| {
        LabError::ResourceLimit("raw object count exceeds platform capacity".into())
    })?;
    let mut quality_issues = manifest.quality_issues;
    let quality_limit = usize::try_from(MAX_DATASET_PAGE_RECORDS)
        .map_err(|_| LabError::ResourceLimit("quality issue limit is unsupported".into()))?;
    let quality_truncated_reason = if quality_issues.len() > quality_limit {
        quality_issues.truncate(quality_limit);
        Some(format!(
            "quality issue limit reached; first {MAX_DATASET_PAGE_RECORDS} returned"
        ))
    } else {
        None
    };
    Ok(DatasetSummary {
        schema_version: manifest.schema_version,
        id: manifest.id,
        request: manifest.request,
        coverage: manifest.coverage,
        status: manifest.status,
        row_count: manifest.row_count,
        normalizer_version: manifest.normalizer_version,
        gap_policy: manifest.gap_policy,
        semantic_digest: manifest.semantic_digest,
        provenance_digest: manifest.provenance_digest,
        origin: manifest.origin,
        raw_object_count,
        reuse: manifest.reuse,
        quality_issues: quality_issues
            .iter()
            .map(backcraft_engine::quality::classify_issue)
            .collect::<Result<_, _>>()?,
        total_quality_issues,
        quality_truncated_reason,
    })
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
            "Upbit research with owner-consented private account/order reads, supported strategy lifecycle, trading admission, and shared live_order_control. Managed full-trading OAuth consent turns the shared live-order send gate ON after owner-code approval and PKCE; this does not start or resume a strategy, and an already-running strategy may submit real orders. Every tool call still checks the verified grant, and risk and emergency controls remain separate. Raw live execute/test/cancel, withdrawals, arbitrary SQL, caller URLs, paths, and code execution are unavailable."
        } else if matches!(self.exposure, McpExposure::OAuth) && self.remote_trading_enabled {
            "Upbit research with owner-consented private account/order reads, supported strategy lifecycle and trading admission. The managed OAuth live-order send gate is not configured on this server, so OAuth consent does not turn it ON. Every tool call still checks the verified grant, and risk and emergency controls remain separate. Raw live execute/test/cancel, withdrawals, arbitrary SQL, caller URLs, paths, and code execution are unavailable."
        } else {
            "Upbit public-data research lab. Private account/order/control tools and live order execution are unavailable on this exposure. Quant policies use immutable revisions; durable jobs are polled by ID. Arbitrary SQL, caller URLs, paths, and code execution are disabled."
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::from_build_env())
            .with_protocol_version(ProtocolVersion::V_2025_06_18)
            .with_instructions(server_instructions(self.exposure, instructions))
    }
}

/// Append the CLI pointer for the authoring/maintenance tools this exposure removed.
fn server_instructions(exposure: McpExposure, base: &str) -> String {
    if !removes_cli_only_tools(exposure) {
        return base.to_owned();
    }
    let tools = CLI_ONLY_TOOL_NAMES.join(", ");
    if exposure.public_no_auth() {
        format!(
            "{base} Authoring and maintenance tools ({tools}) are not served on this public no-auth exposure; a server started without --public-no-auth runs them with `backcraft call <tool> --request <file>` on its own machine, listed by `backcraft tools` and described by `backcraft tool-schema <tool>`."
        )
    } else {
        format!(
            "{base} Authoring and maintenance tools ({tools}) are not served over this MCP endpoint: run them with `backcraft call <tool> --request <file>` on the machine that runs this server, list them with `backcraft tools` and show a schema with `backcraft tool-schema <tool>`."
        )
    }
}

/// Flatten a tool result into its text content blocks.
#[must_use]
pub fn result_text(result: CallToolResult) -> String {
    let mut text = String::new();
    for block in result.content {
        if let ContentBlock::Text(content) = block {
            text.push_str(&content.text);
        }
    }
    text
}

/// Explicit side-effect and safety annotation profile for an MCP tool (Requirement 3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors the 4 MCP tool annotation booleans plus side-effect classification"
)]
pub struct McpToolSideEffectProfile {
    pub tool_name: String,
    pub read_only_hint: bool,
    pub destructive_hint: bool,
    pub idempotent_hint: bool,
    pub open_world_hint: bool,
    pub mutates_state: bool,
    pub side_effect_summary: String,
}

/// Return the canonical side-effect profile for a registered MCP tool.
#[must_use]
pub fn tool_side_effect_profile(tool_name: &str) -> Option<McpToolSideEffectProfile> {
    let read_only = mcp_tool_is_read_only(tool_name);
    let destructive = mcp_tool_is_destructive(tool_name);
    let open_world = mcp_tool_is_open_world(tool_name);
    let known = read_only || destructive || open_world || mcp_tool_is_state_write(tool_name);
    if !known {
        return None;
    }
    let idempotent = read_only || mcp_tool_state_write_is_idempotent(tool_name);
    let mutates_state = !read_only;
    let side_effect_summary = if read_only {
        "Pure read-only query; never mutates policies, sessions, ledgers, or trading control."
            .to_owned()
    } else if tool_name == "realtime_private_restart" {
        "Restarts the native private account WebSocket and refreshes its REST baseline without changing order or trading controls."
            .to_owned()
    } else if destructive {
        "Non-additive state change or deletion; tool-specific authorization and safety gates apply."
            .to_owned()
    } else {
        "Bounded lab state write or background job submission.".to_owned()
    };
    Some(McpToolSideEffectProfile {
        tool_name: tool_name.to_owned(),
        read_only_hint: read_only,
        destructive_hint: destructive,
        idempotent_hint: idempotent,
        open_world_hint: open_world,
        mutates_state,
        side_effect_summary,
    })
}

fn mcp_tool_is_read_only(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "lab_status"
            | "market_catalog_query"
            | "market_microstructure_query"
            | "realtime_status"
            | "preflight_backtest"
            | "automation_session_query"
            | "dataset_query"
            | "decision_analysis_query"
            | "history_query"
            | "policy_query"
            | "policy_delete_query"
            | "paper_review_query"
            | "result_query"
            | "artifact_query"
            | "resource_delete_preview"
            | "upbit_account_balances"
            | "upbit_order_chance"
            | "upbit_order_get"
            | "upbit_orders_open"
            | "upbit_orders_closed"
            | "upbit_order_preview"
            | "upbit_order_reconcile"
    )
}

fn mcp_tool_is_destructive(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "resource_hard_delete"
            | "storage_maintenance"
            | "policy_delete_write"
            | "live_order_control"
            | "trading_control"
    )
}

fn mcp_tool_is_open_world(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "realtime_private_restart"
            | "market_catalog_query"
            | "market_microstructure_query"
            | "probe_upbit"
            | "collect_data"
            | "collection_schedule"
            | "upbit_account_balances"
            | "upbit_order_chance"
            | "upbit_order_get"
            | "upbit_orders_open"
            | "upbit_orders_closed"
            | "upbit_order_test"
            | "upbit_order_reconcile"
            | "automation_session_write"
    )
}

fn mcp_tool_is_state_write(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "automation_adoption_write"
            | "automation_capital_write"
            | "daily_debrief_receipt"
            | "policy_write"
            | "plan_backtest"
            | "run_backtests"
            | "portfolio_backtest"
            | "verify_run"
            | "export_report"
            | "job_control"
            | "research_suite"
            | "paper_session_query"
            | "paper_session_write"
    )
}

fn mcp_tool_state_write_is_idempotent(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "collect_data"
            | "daily_debrief_receipt"
            | "portfolio_backtest"
            | "policy_write"
            | "policy_delete_write"
            | "plan_backtest"
            | "run_backtests"
            | "verify_run"
            | "export_report"
            | "paper_session_write"
            | "automation_adoption_write"
            | "automation_capital_write"
            | "automation_session_write"
            | "live_order_control"
            | "trading_control"
    )
}

/// Return a minimal, schema-valid invocation example for an MCP tool (Requirement 3.2).
#[must_use]
pub fn tool_minimal_invocation_example(tool_name: &str) -> Option<serde_json::Value> {
    match tool_name {
        "market_catalog_query" => Some(serde_json::json!({
            "limit": 50
        })),
        "market_microstructure_query" => Some(serde_json::json!({
            "market": "KRW-BTC",
            "orderbook_levels": 15,
            "trade_limit": 20
        })),
        "probe_upbit" => Some(serde_json::json!({
            "market": "KRW-BTC",
            "interval": "m1",
            "count": 2
        })),
        "lab_status"
        | "realtime_status"
        | "realtime_private_restart"
        | "upbit_account_balances" => Some(serde_json::json!({})),
        "dataset_query" | "policy_query" => Some(serde_json::json!({
            "action": "list",
            "offset": 0,
            "limit": 20
        })),
        "decision_analysis_query" => Some(serde_json::json!({
            "action": "overview",
            "population": {
                "source": { "family": "paper", "session_id": "paper-session-example" },
                "period": { "start": "2026-11-01T00:00:00Z", "end": "2026-11-02T00:00:00Z" }
            }
        })),
        "automation_session_query" => Some(serde_json::json!({
            "action": "dashboard",
            "session_id": "automation-session-example"
        })),
        "preflight_backtest" => Some(serde_json::json!({
            "schema_version": "1.0",
            "dataset_ids": ["dataset-example"],
            "markets": ["KRW-BTC"],
            "range": { "start": "2026-11-10T00:00:00Z", "end": "2026-11-10T04:00:00Z" },
            "strategies": [{ "kind": "BUY_AND_HOLD" }],
            "decision_interval": "h1",
            "execution_resolution": "h1",
            "latency_ms": 0,
            "initial_cash": "300000",
            "costs": {
                "buy_fee_bps": "0",
                "sell_fee_bps": "0",
                "maker_fee_bps": "0",
                "half_spread_bps": "0",
                "slippage_bps": "0",
                "impact_bps": "0",
                "assumption_label": "Synthetic schema example",
                "dynamic": null
            },
            "execution": { "kind": "NEXT_BAR_OPEN", "participation_cap": "1" },
            "market_rules": {
                "id": "example-rules",
                "provenance": "EXPLICIT_SCENARIO",
                "valid_range": { "start": "2026-11-10T00:00:00Z", "end": "2026-11-10T04:00:00Z" },
                "observed_at": "2026-11-10T00:00:00Z",
                "source_refs": ["schema-example"],
                "assumption_label": "Synthetic schema example",
                "min_notional": "1",
                "quantity_step": "0.0001",
                "ticks": [{ "lower_bound": "0", "tick": "1" }],
                "fee_schedule": null,
                "trading_state": null,
                "maintenance_windows": []
            },
            "terminal_policy": "LIQUIDATE_SCENARIO",
            "evidence_snapshot_id": null,
            "pit_policy": "STRICT_PIT",
            "evidence_unavailable": "CASH_WITH_MATCHED_CONTROL",
            "report_clock": { "timezone": "UTC", "min_annualization_days": 1, "risk_free_annual": 0.0 },
            "seed": 42
        })),
        "upbit_orders_closed" => Some(serde_json::json!({
            "market": "KRW-BTC",
            "limit": 25,
            "page": 1,
            "snapshot_end_time_utc": "2026-11-10T00:00:00Z"
        })),
        "trading_control" | "live_order_control" => Some(serde_json::json!({
            "action": "status"
        })),
        _ => None,
    }
}

/// Build a focused parameter validation diagnostic distinguishing caller input errors from server faults.
#[must_use]
pub fn format_parameter_diagnostic(
    parameter: &str,
    message: &str,
    example: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "error": "invalid_parameter",
        "category": "CLIENT_INPUT_ERROR",
        "server_fault": false,
        "parameter": parameter,
        "message": message,
        "required_input_example": example,
    })
}

#[cfg(test)]
mod cli_exposure_tests;
#[cfg(test)]
mod closure_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod trading_tests;
#[cfg(test)]
mod wire_pins_tests;
