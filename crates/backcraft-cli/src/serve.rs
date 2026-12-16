//! `mcp-serve`: owned composition of listeners, MCP services, the job runtime and
//! realtime tasks, with stop-admission, cancellation and joined shutdown.

mod access;
mod config;
mod routers;

use crate::args::validate_args;
use crate::{finish_database, runtime};
use access::{
    apply_cli_access_layer, apply_desktop_access_layer, apply_public_host_origin_and_desktop_gate,
};
use backcraft_cli::contracts::LabError;
use backcraft_interface::mcp;
use backcraft_interface::observability::{LifecyclePhase, record_lifecycle_phase};
use backcraft_interface::realtime_events::RealtimeEventTasks;
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::{DatabaseHandle, DatabaseOwner};
use backcraft_upbit::upbit::{ExchangeControllers, UpbitExchangeService};
use config::{McpServeConfig, ServerAuth, prepare_server_root};
use routers::{
    build_cli_router, build_desktop_router, build_public_mcp_and_oauth_routers,
    build_public_realtime_router,
};
use std::future::IntoFuture;

/// `mcp-serve`: resolve configuration and credentials synchronously, open the
/// storage owner, then run the owned server runtime and join it before closing storage.
pub(super) fn run(args: &[String]) -> Result<(), LabError> {
    validate_args(
        args,
        &[
            "--bind",
            "--port",
            "--desktop-port",
            "--data-root",
            "--auth-token",
            "--public-url",
        ],
        &[
            "--public-no-auth",
            "--allow-network-bind",
            "--oauth",
            "--trading-mcp",
            "--live-order-control",
        ],
        &["--allow-host"],
    )?;
    let mut config = McpServeConfig::parse(args)?;
    let private_exchange = config.private_exchange()?;
    prepare_server_root(&config)?;
    let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
    let git_revision = backcraft_cli::identity::build_git_revision();
    let owner = DatabaseOwner::open_with_live_order_control(
        config.data_root.clone(),
        config.live_order_control,
    )?;
    let result = runtime()?.block_on(run_mcp_serve(
        config,
        upbit,
        git_revision,
        owner.handle(),
        private_exchange,
    ));
    finish_database(result, Some(owner))
}

#[expect(
    clippy::too_many_lines,
    reason = "single owner visibly composes startup, dedicated desktop listener, stop admission, cancel and joined shutdown"
)]
async fn run_mcp_serve(
    server: McpServeConfig,
    upbit: UpbitClient,
    git_revision: Option<String>,
    database: DatabaseHandle,
    private_exchange: Option<(UpbitExchangeService, ExchangeControllers)>,
) -> Result<(), LabError> {
    use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;

    let McpServeConfig {
        bind_address,
        port,
        desktop_port,
        data_root,
        allow_hosts,
        auth: server_auth,
        desktop_access_token,
        trading_mcp,
        live_order_control,
        live_policy: _,
    } = server;
    let server_auth = match server_auth {
        ServerAuth::OAuth(oauth) => {
            ServerAuth::OAuth(oauth.with_persistent_clients(database.clone()).await?)
        }
        other => other,
    };
    let oauth_state_for_desktop = match &server_auth {
        ServerAuth::OAuth(oauth) => Some(oauth.clone()),
        _ => None,
    };
    let exposure = server_auth.exposure();
    let public_no_auth = exposure.public_no_auth();
    let cancellation = tokio_util::sync::CancellationToken::new();
    // `--port 0` takes a port the system assigns; every origin, host and log
    // line below uses the bound port.
    let listener = tokio::net::TcpListener::bind((bind_address, port))
        .await
        .map_err(|error| LabError::InvalidConfig(format!("bind {bind_address}:{port}: {error}")))?;
    let port = listener
        .local_addr()
        .map_err(|error| LabError::Internal(format!("read bound address: {error}")))?
        .port();
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(backcraft_interface::transport::MAX_REQUEST_BODY_BYTES)
        .with_cancellation_token(cancellation.child_token());
    // RMCP treats an empty Origin allowlist as disabled validation.
    // Requests without Origin remain valid; present Origins must match exactly.
    config.allowed_origins = vec![
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ];
    config
        .allowed_origins
        .extend(allow_hosts.iter().map(|host| format!("https://{host}")));
    config.allowed_hosts.extend(allow_hosts.iter().cloned());
    let allowed_origins: std::sync::Arc<[String]> = config.allowed_origins.clone().into();
    let listener = backcraft_interface::transport::BoundedListener::new(
        listener,
        backcraft_interface::transport::TransportLimits::default(),
    );
    let state = listener.state();
    // Published before the job runtime starts so no concurrent storage scan can
    // observe the descriptor's temporary file; removed after every lane joins.
    let cli_endpoint = if cli_endpoint_enabled(exposure) {
        Some(bind_cli_endpoint(&data_root).await?)
    } else {
        None
    };
    // Claimed before any listener serves a request; only the MCP services'
    // verifier issues approvals with it.
    let approval_issuer =
        std::sync::Arc::new(backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?);
    let (public_exchange, public_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::credential_free_mock();
    let public_upbit_exchange = ControlledExchange::new(
        &database,
        (public_exchange, &public_controllers),
        &approval_issuer,
    );
    let desktop_upbit_exchange = if let Some((exchange, controllers)) = private_exchange {
        let controlled =
            ControlledExchange::new(&database, (exchange, &controllers), &approval_issuer);
        controlled
            .controls
            .trading()
            .synchronize_from_storage()
            .await?;
        Some((controlled, controllers))
    } else {
        None
    };
    if trading_mcp && live_order_control {
        let ServerAuth::OAuth(oauth) = &server_auth else {
            return Err(LabError::InvalidConfig(
                "managed trading consent requires OAuth authentication".into(),
            ));
        };
        let (controlled, controllers) = desktop_upbit_exchange.as_ref().ok_or_else(|| {
            LabError::InvalidConfig(
                "managed OAuth trading requires the credential-backed exchange service".into(),
            )
        })?;
        if controllers.send().is_none() {
            return Err(LabError::InvalidConfig(
                "managed OAuth trading requires the shared live-order send gate".into(),
            ));
        }
        oauth
            .bind_managed_live_order_control(controlled.controls.live_order().clone())
            .map_err(LabError::InvalidConfig)?;
    }
    let automation_private_venue = desktop_upbit_exchange.as_ref().map_or_else(
        backcraft_upbit::upbit::client::UpbitPrivateClient::new_mock,
        |(controlled, _)| controlled.exchange.client().clone(),
    );
    let automation_risk_control = desktop_upbit_exchange.as_ref().map_or_else(
        || public_controllers.risk(),
        |(_, controllers)| controllers.risk(),
    );
    let desktop_upbit_exchange = desktop_upbit_exchange.map(|(controlled, _)| controlled);
    let jobs = backcraft_runtime::jobs::JobRuntime::start_with_venue_and_risk_control(
        database.clone(),
        upbit.clone(),
        automation_private_venue,
        automation_risk_control,
        data_root.clone(),
        git_revision.clone(),
    )
    .await?;
    let job_service = jobs.service();
    let realtime_tasks = RealtimeEventTasks::default();
    let realtime_router =
        build_public_realtime_router(&server_auth, &job_service, &cancellation, &realtime_tasks);
    let (mcp_router, oauth_routes) = build_public_mcp_and_oauth_routers(
        &server_auth,
        trading_mcp,
        &database,
        &upbit,
        &job_service,
        &public_upbit_exchange,
        desktop_upbit_exchange.as_ref(),
        config,
    )?;

    let (merged_desktop_router, merged_desktop_token, dedicated_desktop) =
        if let (Some(expected_token), Some(desktop_exchange)) =
            (desktop_access_token, desktop_upbit_exchange)
        {
            if let Some(requested_desktop_port) = desktop_port {
                let desktop_tcp = tokio::net::TcpListener::bind((
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    requested_desktop_port,
                ))
                .await
                .map_err(|error| {
                    LabError::InvalidConfig(format!(
                        "bind 127.0.0.1:{requested_desktop_port} for desktop listener: {error}"
                    ))
                })?;
                let actual_desktop_port = desktop_tcp
                    .local_addr()
                    .map_err(|error| {
                        LabError::Internal(format!("read desktop listener address: {error}"))
                    })?
                    .port();
                let desktop_listener = backcraft_interface::transport::BoundedListener::new(
                    desktop_tcp,
                    backcraft_interface::transport::TransportLimits::desktop_loopback(),
                );
                let desktop_state = desktop_listener.state();
                let desktop_router = build_desktop_router(
                    actual_desktop_port,
                    &expected_token,
                    &database,
                    &upbit,
                    &job_service,
                    &desktop_exchange,
                    oauth_state_for_desktop,
                    &cancellation,
                    &realtime_tasks,
                );
                let desktop_app = apply_desktop_access_layer(
                    backcraft_interface::transport::apply_limits(
                        desktop_router,
                        desktop_state.clone(),
                    ),
                    actual_desktop_port,
                    expected_token,
                );
                tracing::info!(
                    event = "desktop_mcp_listening",
                    bind = "127.0.0.1",
                    desktop_port = actual_desktop_port,
                );
                (
                    axum::Router::new(),
                    None,
                    Some((desktop_listener, desktop_app, desktop_state)),
                )
            } else {
                let desktop_router = build_desktop_router(
                    port,
                    &expected_token,
                    &database,
                    &upbit,
                    &job_service,
                    &desktop_exchange,
                    oauth_state_for_desktop,
                    &cancellation,
                    &realtime_tasks,
                );
                (desktop_router, Some(expected_token), None)
            }
        } else {
            (axum::Router::new(), None, None)
        };

    let allowed_hosts: std::sync::Arc<[String]> = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
    .into_iter()
    .chain(allow_hosts)
    .collect::<Vec<_>>()
    .into();
    let app = oauth_routes
        .merge(mcp_router)
        .merge(merged_desktop_router)
        .merge(realtime_router);
    let app = apply_public_host_origin_and_desktop_gate(
        backcraft_interface::transport::apply_limits(app, state.clone()),
        allowed_hosts,
        allowed_origins,
        port,
        merged_desktop_token,
    );
    record_lifecycle_phase(LifecyclePhase::Startup, &state);
    tracing::info!(event = "mcp_listening", bind = %bind_address, port, public_no_auth, auth = exposure.auth_name(), transport = "STATELESS_JSON");
    let graceful = cancellation.clone();
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(graceful.cancelled_owned())
        .into_future();
    tokio::pin!(server);
    let (mut desktop_handle, desktop_state) = match dedicated_desktop {
        Some((desktop_listener, desktop_app, desktop_state)) => {
            let desktop_graceful = cancellation.clone();
            let handle = tokio::spawn(async move {
                axum::serve(desktop_listener, desktop_app)
                    .with_graceful_shutdown(desktop_graceful.cancelled_owned())
                    .await
            });
            (Some(handle), Some(desktop_state))
        }
        None => (None, None),
    };
    let (mut cli_handle, cli_state, cli_endpoint_file) = match cli_endpoint {
        Some((cli_tcp, cli_port, published)) => {
            let cli_listener = backcraft_interface::transport::BoundedListener::new(
                cli_tcp,
                backcraft_interface::transport::TransportLimits::cli_loopback(),
            );
            let cli_state = cli_listener.state();
            let cli_router = build_cli_router(
                cli_port,
                &database,
                &upbit,
                &job_service,
                &public_upbit_exchange,
                &cancellation,
            );
            let cli_app = apply_cli_access_layer(
                backcraft_interface::transport::apply_limits(cli_router, cli_state.clone()),
                cli_port,
                published.token().into(),
            );
            tracing::info!(event = "cli_mcp_listening", bind = "127.0.0.1", cli_port);
            let cli_graceful = cancellation.clone();
            let handle = tokio::spawn(async move {
                axum::serve(cli_listener, cli_app)
                    .with_graceful_shutdown(cli_graceful.cancelled_owned())
                    .await
            });
            (Some(handle), Some(cli_state), Some(published))
        }
        None => (None, None, None),
    };
    let job_stopped = job_service.stopped();
    let mut job_runtime_stopped = false;
    let (server_outcome, desktop_outcome, cli_outcome) = tokio::select! {
        result = &mut server => (Some(result), None, None),
        result = dedicated_lane_finished(desktop_handle.as_mut()) => {
            desktop_handle = None;
            (None, Some(result), None)
        }
        result = dedicated_lane_finished(cli_handle.as_mut()) => {
            cli_handle = None;
            (None, None, Some(result))
        }
        () = wait_for_shutdown_signal() => (None, None, None),
        () = job_stopped.cancelled() => {
            tracing::error!(event = "job_runtime_stopped_unexpectedly");
            job_runtime_stopped = true;
            (None, None, None)
        }
    };
    state.stop_admission();
    for dedicated_state in [&desktop_state, &cli_state].into_iter().flatten() {
        dedicated_state.stop_admission();
    }
    record_lifecycle_phase(LifecyclePhase::StopAdmission, &state);
    cancellation.cancel();
    record_lifecycle_phase(LifecyclePhase::Cancel, &state);
    let joined_server = async {
        if let Some(outcome) = server_outcome {
            return outcome.map_err(|e| LabError::Internal(format!("MCP server: {e}")));
        }
        if let Ok(result) = tokio::time::timeout(
            backcraft_interface::transport::SHUTDOWN_DEADLINE,
            &mut server,
        )
        .await
        {
            result.map_err(|error| LabError::Internal(format!("MCP server: {error}")))
        } else {
            record_lifecycle_phase(LifecyclePhase::Timeout, &state);
            // Retain ownership; a late join is explicitly failed graceful shutdown.
            server
                .await
                .map_err(|error| LabError::Internal(format!("MCP late join: {error}")))?;
            Err(LabError::ResourceLimit(
                "MCP graceful shutdown exceeded 30 seconds".into(),
            ))
        }
    };
    let (server_result, desktop_result, cli_result, jobs_result, realtime_result) = tokio::join!(
        joined_server,
        join_dedicated_lane(desktop_outcome, desktop_handle, "desktop"),
        join_dedicated_lane(cli_outcome, cli_handle, "CLI"),
        jobs.shutdown(),
        realtime_tasks.shutdown()
    );
    record_lifecycle_phase(LifecyclePhase::Drain, &state);
    // Every lane and the job runtime have joined; nothing can still scan the root.
    let cli_endpoint_removed = cli_endpoint_file.map_or(
        Ok(()),
        backcraft_cli::cli_endpoint::PublishedEndpoint::remove,
    );
    server_result?;
    desktop_result?;
    cli_result?;
    jobs_result?;
    realtime_result?;
    cli_endpoint_removed?;
    if job_runtime_stopped {
        return Err(LabError::Internal(
            "job runtime stopped unexpectedly".into(),
        ));
    }
    if !matches!(
        state
            .wait_for_drain(std::time::Duration::from_secs(1))
            .await,
        backcraft_interface::transport::DrainOutcome::Drained
    ) {
        return Err(LabError::Internal(
            "transport resources remain after server join".into(),
        ));
    }
    if let Some(desktop_state) = desktop_state
        && !matches!(
            desktop_state
                .wait_for_drain(std::time::Duration::from_secs(1))
                .await,
            backcraft_interface::transport::DrainOutcome::Drained
        )
    {
        return Err(LabError::Internal(
            "desktop transport resources remain after server join".into(),
        ));
    }
    if let Some(cli_state) = cli_state
        && !matches!(
            cli_state
                .wait_for_drain(std::time::Duration::from_secs(1))
                .await,
            backcraft_interface::transport::DrainOutcome::Drained
        )
    {
        return Err(LabError::Internal(
            "CLI transport resources remain after server join".into(),
        ));
    }
    record_lifecycle_phase(LifecyclePhase::Join, &state);
    Ok(())
}

/// What start-up builds once for the MCP services of one exchange service:
/// the exchange service, its control services and the process's operator
/// approval issuer. The services built from it per MCP session share these;
/// none of them names a controller.
#[derive(Clone)]
struct ControlledExchange {
    exchange: backcraft_upbit::upbit::UpbitExchangeService,
    controls: backcraft_runtime::control_services::ExchangeControlServices,
    approval: std::sync::Arc<backcraft_runtime::control_services::OperatorApprovalIssuer>,
}

impl ControlledExchange {
    /// Build the control services of `exchange` from the controllers its
    /// constructor returned.
    fn new(
        database: &DatabaseHandle,
        (exchange, controllers): (
            backcraft_upbit::upbit::UpbitExchangeService,
            &backcraft_upbit::upbit::ExchangeControllers,
        ),
        approval: &std::sync::Arc<backcraft_runtime::control_services::OperatorApprovalIssuer>,
    ) -> Self {
        let controls = backcraft_runtime::control_services::ExchangeControlServices::new(
            database.with_priority_default(),
            &exchange,
            controllers,
        );
        Self {
            exchange,
            controls,
            approval: approval.clone(),
        }
    }
}
type DedicatedLaneHandle = tokio::task::JoinHandle<std::io::Result<()>>;
type DedicatedLaneOutcome = Result<std::io::Result<()>, tokio::task::JoinError>;

/// Resolve when a spawned dedicated listener ends; never resolves when absent.
async fn dedicated_lane_finished(handle: Option<&mut DedicatedLaneHandle>) -> DedicatedLaneOutcome {
    match handle {
        Some(handle) => handle.await,
        None => std::future::pending().await,
    }
}

/// Join one dedicated listener after cancellation within the shutdown deadline.
async fn join_dedicated_lane(
    outcome: Option<DedicatedLaneOutcome>,
    handle: Option<DedicatedLaneHandle>,
    label: &str,
) -> Result<(), LabError> {
    if let Some(outcome) = outcome {
        return outcome
            .map_err(|error| LabError::Internal(format!("{label} server join: {error}")))?
            .map_err(|error| LabError::Internal(format!("{label} MCP server: {error}")));
    }
    let Some(mut handle) = handle else {
        return Ok(());
    };
    if let Ok(result) = tokio::time::timeout(
        backcraft_interface::transport::SHUTDOWN_DEADLINE,
        &mut handle,
    )
    .await
    {
        result
            .map_err(|error| LabError::Internal(format!("{label} server join: {error}")))?
            .map_err(|error| LabError::Internal(format!("{label} MCP server: {error}")))
    } else {
        handle
            .await
            .map_err(|error| LabError::Internal(format!("{label} late join: {error}")))?
            .map_err(|error| LabError::Internal(format!("{label} MCP late join: {error}")))?;
        Err(LabError::ResourceLimit(format!(
            "{label} MCP graceful shutdown exceeded 30 seconds"
        )))
    }
}

/// The CLI endpoint exists on every exposure except the isolated public demo root.
const fn cli_endpoint_enabled(exposure: mcp::McpExposure) -> bool {
    !exposure.public_no_auth()
}

/// Bind the CLI listener to `127.0.0.1` on an OS-assigned port and publish its
/// descriptor. Independent of `--bind`, `--port` and `--allow-network-bind`.
async fn bind_cli_endpoint(
    data_root: &std::path::Path,
) -> Result<
    (
        tokio::net::TcpListener,
        u16,
        backcraft_cli::cli_endpoint::PublishedEndpoint,
    ),
    LabError,
> {
    let tcp = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| LabError::InvalidConfig(format!("bind 127.0.0.1:0 for CLI: {error}")))?;
    let port = tcp
        .local_addr()
        .map_err(|error| LabError::Internal(format!("read CLI listener address: {error}")))?
        .port();
    let published = backcraft_cli::cli_endpoint::PublishedEndpoint::publish(data_root, port)?;
    Ok((tcp, port, published))
}

#[cfg(unix)]
async fn wait_for_shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(stream) => Some(stream),
        Err(error) => {
            tracing::error!(event = "sigterm_register_failed", %error);
            None
        }
    };
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            if result.is_err() {
                tracing::error!(event = "shutdown_signal_failed");
            }
        }
        () = async {
            match terminate.as_mut() {
                Some(stream) => {
                    let _ = stream.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        } => {
            tracing::info!(event = "sigterm_received");
        }
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        tracing::error!(event = "shutdown_signal_failed");
    }
}

#[cfg(test)]
mod tests;
