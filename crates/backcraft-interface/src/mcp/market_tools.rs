//! Public market-data tools: the KRW market catalog, orderbook and trade
//! microstructure, and the deterministic order preview checked against them.

use super::LabMcpService;
use super::tool_result::{
    diagnostic_tool_error, invalid_params, parse_arguments, result_or_error, text_result,
    tool_error, upbit_invalid_params,
};
use crate::contracts::{
    DEFAULT_ORDERBOOK_MAX_AGE_SECONDS, LabError, MarketCatalogQuery, MarketId,
    MarketMicrostructureQuery, MarketScreenerQuery, McpDiagnosticError, McpDiagnosticErrorCode,
    MicrostructureSourcePreference, OrderbookLiquidityGuard,
};
use backcraft_upbit::upbit::preview::{
    OrderPreview, OrderPreviewLiquidityContext, OrderPreviewRequest,
};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, JsonObject},
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

/// Tool input for `upbit_order_preview`.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpbitOrderPreviewParams {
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
    diagnostic_tool_error(&diagnostic, || err.to_string())
}

/// Parse an optional decimal input; a malformed value is a protocol error naming its field.
fn parse_optional_decimal(
    value: Option<&str>,
    field: &str,
) -> Result<Option<rust_decimal::Decimal>, McpError> {
    value
        .map(str::parse)
        .transpose()
        .map_err(|e| upbit_invalid_params(format!("invalid {field}: {e}")))
}

#[tool_router(router = market_tool_router, vis = "pub(super)")]
impl LabMcpService {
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
        let query: MarketCatalogQuery = parse_arguments("market_catalog_query", arguments)?;
        query.validate().map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.query_market_catalog(&query).await)
    }

    #[tool(
        description = "Screen all listed Upbit KRW spot markets by 24h quote turnover, change rate, intraday volatility range, and optional top-of-book orderbook spread",
        input_schema = rmcp::handler::server::common::schema_for_type::<MarketScreenerQuery>(),
        annotations(
            title = "Market Screener Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn market_screener_query(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let query: MarketScreenerQuery = parse_arguments("market_screener_query", arguments)?;
        query.validate().map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.query_market_screener(&query).await)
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
        let query: MarketMicrostructureQuery =
            parse_arguments("market_microstructure_query", arguments)?;
        query.validate().map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.query_market_microstructure(&query).await)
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
        let params: UpbitOrderPreviewParams = parse_arguments("upbit_order_preview", arguments)?;
        let guard = OrderbookLiquidityGuard {
            max_spread_bps: params.max_spread_bps,
            max_estimated_slippage_bps: params.max_estimated_slippage_bps,
            max_orderbook_age_seconds: params.max_orderbook_age_seconds,
        };
        guard.validate().map_err(|error| invalid_params(&error))?;

        let price = parse_optional_decimal(params.price.as_deref(), "price")?;
        let volume = parse_optional_decimal(params.volume.as_deref(), "volume")?;
        let current_krw_balance =
            parse_optional_decimal(params.current_krw_balance.as_deref(), "current_krw_balance")?;
        let current_coin_balance = parse_optional_decimal(
            params.current_coin_balance.as_deref(),
            "current_coin_balance",
        )?;
        let stop_price = parse_optional_decimal(params.stop_price.as_deref(), "stop_price")?;
        let max_loss_krw = parse_optional_decimal(params.max_loss_krw.as_deref(), "max_loss_krw")?;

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
}

#[cfg(test)]
mod tests;
