//! Axum/RMCP route composition per loopback listener and local authentication mode.

use super::ControlledExchange;
use super::access::{desktop_allowed_hosts, desktop_allowed_origins};
use backcraft_cli::contracts::{LabError, McpDiagnosticError, McpDiagnosticErrorCode};
use backcraft_interface::local_auth::LocalTradingTokens;
use backcraft_interface::mcp::{self, LabMcpService};
use backcraft_interface::mcp_connections::McpConnectionRegistry;
use backcraft_interface::realtime_events::{
    MAX_REALTIME_EVENT_CLIENTS, RealtimeEventAuthorization, RealtimeEventTasks, RealtimeEvents,
    RealtimeVisibility,
};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::DatabaseHandle;

/// `/mcp` on the CLI listener: the existing handlers under `McpExposure::Cli`
/// with the credential-free exchange service.
pub(super) fn build_cli_router(
    cli_port: u16,
    database: &DatabaseHandle,
    upbit: &UpbitClient,
    job_service: &backcraft_runtime::jobs::JobService,
    public_upbit_exchange: &ControlledExchange,
    cancellation: &tokio_util::sync::CancellationToken,
    mcp_connections: &McpConnectionRegistry,
) -> axum::Router {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    };

    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(backcraft_interface::transport::MAX_REQUEST_BODY_BYTES)
        .with_cancellation_token(cancellation.child_token())
        .with_allowed_hosts(desktop_allowed_hosts(cli_port));
    let cli_mcp = LabMcpService::new_with_exchange(
        database.clone(),
        upbit.clone(),
        job_service.clone(),
        mcp::McpExposure::Cli,
        public_upbit_exchange.exchange.clone(),
        public_upbit_exchange.controls.clone(),
    );
    let service = StreamableHttpService::new(
        move || Ok(cli_mcp.clone()),
        LocalSessionManager::default().into(),
        config,
    );
    mcp_connections.apply_cli_layer(axum::Router::new().nest_service("/mcp", service))
}

pub(super) fn build_public_realtime_router(
    trading_tokens: Option<&LocalTradingTokens>,
    job_service: &backcraft_runtime::jobs::JobService,
    cancellation: &tokio_util::sync::CancellationToken,
    realtime_tasks: &RealtimeEventTasks,
) -> axum::Router {
    let realtime_clients =
        std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_REALTIME_EVENT_CLIENTS));
    let realtime_authorization = match trading_tokens {
        Some(tokens) => RealtimeEventAuthorization::TradingTokens(tokens.clone()),
        None => RealtimeEventAuthorization::PublicMarket,
    };
    RealtimeEvents::new(
        job_service.subscribe_realtime_status(),
        realtime_authorization,
        cancellation.child_token(),
        realtime_clients,
        realtime_tasks.clone(),
    )
    .router("/realtime/events")
}

#[expect(
    clippy::too_many_arguments,
    reason = "MCP router binds auth, shared services, transport config, and connection registry"
)]
pub(super) fn build_mcp_router(
    trading_tokens: Option<&LocalTradingTokens>,
    database: &DatabaseHandle,
    upbit: &UpbitClient,
    job_service: &backcraft_runtime::jobs::JobService,
    public_upbit_exchange: &ControlledExchange,
    desktop_upbit_exchange: Option<&ControlledExchange>,
    config: rmcp::transport::streamable_http_server::StreamableHttpServerConfig,
    mcp_connections: &McpConnectionRegistry,
) -> Result<axum::Router, LabError> {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpService, session::local::LocalSessionManager,
    };

    if let Some(tokens) = trading_tokens {
        let trading_exchange = desktop_upbit_exchange.ok_or_else(|| {
            LabError::InvalidConfig(
                "trading MCP requires the credential-backed exchange service".into(),
            )
        })?;
        let trading_mcp = LabMcpService::new_with_exchange(
            database.clone(),
            upbit.clone(),
            job_service.clone(),
            mcp::McpExposure::Trading,
            trading_exchange.exchange.clone(),
            trading_exchange.controls.clone(),
        )
        .with_operator_approval(trading_exchange.approval.clone())
        .with_local_trading();
        let trading_service = StreamableHttpService::new(
            move || Ok(trading_mcp.clone()),
            LocalSessionManager::default().into(),
            config,
        );
        let auth_tokens = tokens.clone();
        Ok(mcp_connections
            .apply_mcp_layer(axum::Router::new().nest_service("/mcp", trading_service))
            .route_layer(axum::middleware::from_fn(
                move |mut request: axum::http::Request<axum::body::Body>,
                      next: axum::middleware::Next| {
                    let auth_tokens = auth_tokens.clone();
                    async move {
                        if let Some(role) = auth_tokens.authenticate_headers(request.headers()) {
                            request.extensions_mut().insert(role);
                            next.run(request).await
                        } else {
                            unauthorized_local_trading_response()
                        }
                    }
                },
            )))
    } else {
        let local_mcp = LabMcpService::new_with_exchange(
            database.clone(),
            upbit.clone(),
            job_service.clone(),
            mcp::McpExposure::Local,
            public_upbit_exchange.exchange.clone(),
            public_upbit_exchange.controls.clone(),
        );
        let service = StreamableHttpService::new(
            move || Ok(local_mcp.clone()),
            LocalSessionManager::default().into(),
            config,
        );
        Ok(mcp_connections.apply_mcp_layer(axum::Router::new().nest_service("/mcp", service)))
    }
}

fn unauthorized_local_trading_response() -> axum::response::Response {
    let diagnostic = McpDiagnosticError {
        error_code: McpDiagnosticErrorCode::AuthenticationFailed,
        rfc_error: "invalid_token".into(),
        error_description: "Missing or invalid local trading bearer token".into(),
        remediation: "Connect via `backcraft mcp-stdio --role read|control` or present a valid bearer token from <data-root>/.mcp-endpoint.json.".into(),
        retry_after_secs: None,
        required_scope: None,
    };
    let body = serde_json::to_string_pretty(&diagnostic).unwrap_or_else(|_| "{}".to_owned());
    axum::http::Response::builder()
        .status(axum::http::StatusCode::UNAUTHORIZED)
        .header(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )
        .header(
            axum::http::header::WWW_AUTHENTICATE,
            "Bearer realm=\"sky-backcraft-local\"",
        )
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| axum::response::Response::default())
}

#[expect(
    clippy::too_many_arguments,
    reason = "desktop router binds explicit local MCP, realtime SSE and batch UI routes"
)]
pub(super) fn build_desktop_router(
    desktop_listen_port: u16,
    expected_token: &str,
    database: &DatabaseHandle,
    upbit: &UpbitClient,
    job_service: &backcraft_runtime::jobs::JobService,
    desktop_exchange: &ControlledExchange,
    cancellation: &tokio_util::sync::CancellationToken,
    realtime_tasks: &RealtimeEventTasks,
    mcp_connections: &McpConnectionRegistry,
) -> axum::Router {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    };

    let mut desktop_config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(backcraft_interface::transport::MAX_REQUEST_BODY_BYTES)
        .with_cancellation_token(cancellation.child_token());
    desktop_config.allowed_origins = desktop_allowed_origins(desktop_listen_port);
    desktop_config
        .allowed_hosts
        .extend(desktop_allowed_hosts(desktop_listen_port));

    let desktop_mcp = LabMcpService::new_with_exchange(
        database.clone(),
        upbit.clone(),
        job_service.clone(),
        mcp::McpExposure::Desktop,
        desktop_exchange.exchange.clone(),
        desktop_exchange.controls.clone(),
    )
    .with_operator_approval(desktop_exchange.approval.clone());
    let desktop_service = StreamableHttpService::new(
        move || Ok(desktop_mcp.clone()),
        LocalSessionManager::default().into(),
        desktop_config,
    );
    let desktop_realtime_clients = std::sync::Arc::new(tokio::sync::Semaphore::new(
        backcraft_interface::transport::MAX_DESKTOP_INFLIGHT_REQUESTS.saturating_sub(1),
    ));
    let desktop_events = RealtimeEvents::new(
        job_service.subscribe_realtime_status(),
        RealtimeEventAuthorization::Bearer {
            expected: std::sync::Arc::new(expected_token.to_owned()),
            visibility: RealtimeVisibility::TradingObservations,
        },
        cancellation.child_token(),
        desktop_realtime_clients,
        realtime_tasks.clone(),
    )
    .router("/desktop/realtime/events");
    let desktop_ui = mcp::desktop_api::router_with_runtime_and_connections(
        database.clone(),
        job_service.clone(),
        desktop_exchange.exchange.clone(),
        desktop_exchange.controls.clone(),
        desktop_exchange.approval.clone(),
        mcp_connections.clone(),
    );
    axum::Router::new()
        .nest_service("/desktop/mcp", desktop_service)
        .merge(desktop_events)
        .merge(desktop_ui)
}
