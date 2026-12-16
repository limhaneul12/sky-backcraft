//! Axum/RMCP route composition per listener and authentication mode.

use super::ControlledExchange;
use super::access::{desktop_allowed_hosts, desktop_allowed_origins};
use super::config::ServerAuth;
use backcraft_cli::contracts::LabError;
use backcraft_interface::mcp::{self, LabMcpService};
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
    let cli_db = database.clone();
    let cli_upbit = upbit.clone();
    let cli_jobs = job_service.clone();
    let cli_exchange = public_upbit_exchange.clone();
    let service = StreamableHttpService::new(
        move || {
            Ok(LabMcpService::new_with_exchange(
                cli_db.clone(),
                cli_upbit.clone(),
                cli_jobs.clone(),
                mcp::McpExposure::Cli,
                cli_exchange.exchange.clone(),
                cli_exchange.controls.clone(),
            ))
        },
        LocalSessionManager::default().into(),
        config,
    );
    axum::Router::new().nest_service("/mcp", service)
}

pub(super) fn build_public_realtime_router(
    server_auth: &ServerAuth,
    job_service: &backcraft_runtime::jobs::JobService,
    cancellation: &tokio_util::sync::CancellationToken,
    realtime_tasks: &RealtimeEventTasks,
) -> axum::Router {
    let realtime_clients =
        std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_REALTIME_EVENT_CLIENTS));
    let realtime_authorization = match server_auth {
        ServerAuth::OAuth(oauth) => RealtimeEventAuthorization::OAuth(oauth.clone()),
        ServerAuth::Bearer(secret) => RealtimeEventAuthorization::Bearer {
            expected: std::sync::Arc::new(secret.clone()),
            visibility: RealtimeVisibility::MarketOnly,
        },
        ServerAuth::None | ServerAuth::PublicNoAuth => RealtimeEventAuthorization::PublicMarket,
    };
    let primary = RealtimeEvents::new(
        job_service.subscribe_realtime_status(),
        realtime_authorization,
        cancellation.child_token(),
        realtime_clients,
        realtime_tasks.clone(),
    )
    .router("/realtime/events");
    if matches!(server_auth, ServerAuth::None | ServerAuth::PublicNoAuth) {
        let public_realtime_clients = std::sync::Arc::new(tokio::sync::Semaphore::new(2));
        let public = RealtimeEvents::new(
            job_service.subscribe_realtime_status(),
            RealtimeEventAuthorization::PublicMarket,
            cancellation.child_token(),
            public_realtime_clients,
            realtime_tasks.clone(),
        )
        .router("/public/realtime/events");
        primary.merge(public)
    } else {
        primary
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "router composition binds explicit process-owned auth, storage, exchange and transport handles across auth modes"
)]
pub(super) fn build_public_mcp_and_oauth_routers(
    server_auth: &ServerAuth,
    trading_mcp: bool,
    database: &DatabaseHandle,
    upbit: &UpbitClient,
    job_service: &backcraft_runtime::jobs::JobService,
    public_upbit_exchange: &ControlledExchange,
    desktop_upbit_exchange: Option<&ControlledExchange>,
    config: rmcp::transport::streamable_http_server::StreamableHttpServerConfig,
) -> Result<(axum::Router, axum::Router), LabError> {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpService, session::local::LocalSessionManager,
    };

    let exposure = server_auth.exposure();
    match server_auth {
        ServerAuth::OAuth(oauth) => {
            let oauth_resource_metadata_url = trading_mcp.then(|| oauth.resource_metadata_url());
            let oauth_db = database.clone();
            let oauth_upbit = upbit.clone();
            let oauth_jobs = job_service.clone();
            let oauth_exchange = if trading_mcp {
                desktop_upbit_exchange
                    .ok_or_else(|| {
                        LabError::InvalidConfig(
                            "trading MCP requires the credential-backed exchange service".into(),
                        )
                    })?
                    .clone()
            } else {
                public_upbit_exchange.clone()
            };
            let oauth_service = StreamableHttpService::new(
                move || {
                    let service = LabMcpService::new_with_exchange(
                        oauth_db.clone(),
                        oauth_upbit.clone(),
                        oauth_jobs.clone(),
                        mcp::McpExposure::OAuth,
                        oauth_exchange.exchange.clone(),
                        oauth_exchange.controls.clone(),
                    )
                    .with_operator_approval(oauth_exchange.approval.clone());
                    Ok(match &oauth_resource_metadata_url {
                        Some(url) => service.with_remote_trading_oauth(url.clone()),
                        None => service,
                    })
                },
                LocalSessionManager::default().into(),
                config,
            );
            let oauth_state = oauth.clone();
            let protected_oauth = axum::Router::new()
                .nest_service("/mcp", oauth_service)
                .route_layer(axum::middleware::from_fn(
                    move |mut request: axum::http::Request<axum::body::Body>,
                          next: axum::middleware::Next| {
                        let state = oauth_state.clone();
                        async move {
                            match state.authenticate_request_headers(request.headers()) {
                                Ok(permissions) => {
                                    request.extensions_mut().insert(permissions);
                                    next.run(request).await
                                }
                                Err(diagnostic) => {
                                    backcraft_interface::oauth::diagnostic_to_http_response(
                                        &diagnostic,
                                        &state.resource_metadata_url(),
                                    )
                                }
                            }
                        }
                    },
                ));
            Ok((protected_oauth, oauth.router()))
        }
        ServerAuth::Bearer(expected) => {
            let bearer_secret = expected.clone();
            let bearer_db = database.clone();
            let bearer_upbit = upbit.clone();
            let bearer_jobs = job_service.clone();
            let bearer_exchange = public_upbit_exchange.clone();
            let service = StreamableHttpService::new(
                move || {
                    Ok(LabMcpService::new_with_exchange(
                        bearer_db.clone(),
                        bearer_upbit.clone(),
                        bearer_jobs.clone(),
                        exposure,
                        bearer_exchange.exchange.clone(),
                        bearer_exchange.controls.clone(),
                    ))
                },
                LocalSessionManager::default().into(),
                config,
            );
            let protected = axum::Router::new()
                .nest_service("/mcp", service)
                .route_layer(axum::middleware::from_fn(
                    move |request: axum::http::Request<axum::body::Body>,
                          next: axum::middleware::Next| {
                        let secret = bearer_secret.clone();
                        async move {
                            if backcraft_interface::oauth::accepts_legacy_bearer(request.headers(), &secret) {
                                next.run(request).await
                            } else {
                                let diagnostic = backcraft_cli::contracts::McpDiagnosticError {
                                    error_code: backcraft_cli::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
                                    rfc_error: "invalid_token".into(),
                                    error_description: "Bearer token does not match server secret".into(),
                                    remediation: "Verify MCP bearer token secret configured in client environment.".into(),
                                    retry_after_secs: None,
                                    required_scope: None,
                                };
                                let body = serde_json::to_string_pretty(&diagnostic).unwrap_or_default();
                                axum::http::Response::builder()
                                    .status(axum::http::StatusCode::UNAUTHORIZED)
                                    .header(axum::http::header::CONTENT_TYPE, "application/json; charset=utf-8")
                                    .header(
                                        axum::http::header::WWW_AUTHENTICATE,
                                        "Bearer error=\"invalid_token\", error_description=\"Invalid bearer token\"",
                                    )
                                    .body(axum::body::Body::from(body))
                                    .unwrap_or_else(|_| axum::response::Response::default())
                            }
                        }
                    },
                ));
            Ok((protected, axum::Router::new()))
        }
        ServerAuth::None | ServerAuth::PublicNoAuth => {
            let mcp_db = database.clone();
            let mcp_upbit = upbit.clone();
            let mcp_jobs = job_service.clone();
            let mcp_exchange = public_upbit_exchange.clone();
            let service = StreamableHttpService::new(
                move || {
                    Ok(LabMcpService::new_with_exchange(
                        mcp_db.clone(),
                        mcp_upbit.clone(),
                        mcp_jobs.clone(),
                        exposure,
                        mcp_exchange.exchange.clone(),
                        mcp_exchange.controls.clone(),
                    ))
                },
                LocalSessionManager::default().into(),
                config.clone(),
            );
            let public_db = database.clone();
            let public_upbit = upbit.clone();
            let public_jobs = job_service.clone();
            let public_exchange = public_upbit_exchange.clone();
            let public_service = StreamableHttpService::new(
                move || {
                    Ok(LabMcpService::new_with_exchange(
                        public_db.clone(),
                        public_upbit.clone(),
                        public_jobs.clone(),
                        mcp::McpExposure::PublicNoAuth,
                        public_exchange.exchange.clone(),
                        public_exchange.controls.clone(),
                    ))
                },
                LocalSessionManager::default().into(),
                config,
            );
            let router = axum::Router::new()
                .nest_service("/mcp", service)
                .nest_service("/public/mcp", public_service);
            Ok((router, axum::Router::new()))
        }
    }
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
    oauth_state: Option<backcraft_interface::oauth::OAuthState>,
    cancellation: &tokio_util::sync::CancellationToken,
    realtime_tasks: &RealtimeEventTasks,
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

    let desktop_db = database.clone();
    let desktop_upbit = upbit.clone();
    let desktop_jobs = job_service.clone();
    let desktop_exchange_clone = desktop_exchange.clone();
    let desktop_service = StreamableHttpService::new(
        move || {
            Ok(LabMcpService::new_with_exchange(
                desktop_db.clone(),
                desktop_upbit.clone(),
                desktop_jobs.clone(),
                mcp::McpExposure::Desktop,
                desktop_exchange_clone.exchange.clone(),
                desktop_exchange_clone.controls.clone(),
            )
            .with_operator_approval(desktop_exchange_clone.approval.clone()))
        },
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
    let desktop_ui = mcp::desktop_api::router_with_runtime(
        database.clone(),
        oauth_state,
        job_service.clone(),
        desktop_exchange.exchange.clone(),
        desktop_exchange.controls.clone(),
        desktop_exchange.approval.clone(),
    );
    axum::Router::new()
        .nest_service("/desktop/mcp", desktop_service)
        .merge(desktop_events)
        .merge(desktop_ui)
}
