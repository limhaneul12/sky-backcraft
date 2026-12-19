//! Private Upbit account and order tools behind the trading-read grant, the
//! official non-executing test order, and their provider error diagnostics.

use super::LabMcpService;
use super::tool_result::{
    diagnostic_tool_error, invalid_params, parse_arguments, text_result, tool_error,
    upbit_invalid_params,
};
use crate::contracts::{LabError, McpDiagnosticError, McpDiagnosticErrorCode};
use backcraft_upbit::upbit::client::{UpbitOrderDetail, UpbitTestOrderRequest};
use backcraft_upbit::upbit::reconciliation::reconcile_order_detail;
use rmcp::{
    ErrorData as McpError, RoleServer,
    model::{CallToolResult, JsonObject},
    service::RequestContext,
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const MAX_CLOSED_ORDER_SNAPSHOT_RECORDS: u32 = 1_000;

/// Tool input for `upbit_order_chance`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpbitOrderChanceParams {
    pub market: String,
}

/// Tool input for `upbit_order_get`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpbitOrderGetParams {
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
}

/// Tool input for `upbit_orders_open`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpbitOpenOrdersParams {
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
struct UpbitClosedOrdersParams {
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

/// Tool input for `upbit_order_test`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpbitOrderTestParams {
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
struct UpbitOrderReconcileParams {
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
    pub expected_volume: String,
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
    diagnostic_tool_error(&client_error_to_diagnostic(err), || err.to_string())
}

#[tool_router(router = exchange_tool_router, vis = "pub(super)")]
impl LabMcpService {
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
    pub(super) async fn upbit_account_balances(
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
        let params: UpbitOrderChanceParams = parse_arguments("upbit_order_chance", arguments)?;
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
        let params: UpbitOrderGetParams = parse_arguments("upbit_order_get", arguments)?;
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
        let params: UpbitOpenOrdersParams = parse_arguments("upbit_orders_open", arguments)?;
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
    pub(super) async fn upbit_orders_closed(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return self.trading_permission_error(error);
        }
        let params: UpbitClosedOrdersParams = parse_arguments("upbit_orders_closed", arguments)?;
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
        let params: UpbitOrderTestParams = parse_arguments("upbit_order_test", arguments)?;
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
        let params: UpbitOrderReconcileParams =
            parse_arguments("upbit_order_reconcile", arguments)?;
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

#[cfg(test)]
mod tests;
