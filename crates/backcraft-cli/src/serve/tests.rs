use super::*;
use crate::dispatch;
use crate::test_support::TempRoot;
use crate::thin_client::execute_daily_debrief_receipt;
use backcraft_cli::contracts::UtcTimestamp;

#[test]
fn invalid_listener_configuration_does_not_create_research_storage()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-invalid-listener-{}-{nonce}",
        std::process::id()
    ));
    let args = vec![
        "mcp-serve".into(),
        "--port".into(),
        "not-a-port".into(),
        "--data-root".into(),
        root.to_string_lossy().into_owned(),
    ];
    let result = dispatch(&args);
    let storage_created = root.exists();
    if storage_created {
        std::fs::remove_dir_all(&root)?;
    }
    assert!(result.is_err());
    assert!(!storage_created, "invalid listener settings opened storage");
    Ok(())
}

#[tokio::test]
async fn cli_listener_binds_loopback_ephemeral_port_and_publishes_its_endpoint()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempRoot::new("cli-bind")?;
    // `bind_cli_endpoint` takes only the data root, so no `--bind`/`--port` can move it.
    let (listener, port, published) = bind_cli_endpoint(&root.0).await?;
    let address = listener.local_addr()?;
    assert_eq!(
        address.ip(),
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    );
    assert_eq!(address.port(), port);
    assert_ne!(port, 0);
    let endpoint = backcraft_cli::cli_endpoint::CliEndpoint::load(&root.0)?;
    assert_eq!(endpoint.url(), format!("http://127.0.0.1:{port}/mcp"));
    published.remove()?;
    assert!(
        !root
            .0
            .join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME)
            .exists()
    );
    Ok(())
}

#[tokio::test]
async fn no_mode_mounts_public_mcp_or_public_realtime_events()
-> Result<(), Box<dyn std::error::Error>> {
    use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;

    let root = TempRoot::new("auth-no-public-routes")?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
    // As `main` does before any runtime starts.
    backcraft_runtime::jobs::install_build_identity(&backcraft_cli::identity::BUILD_IDENTITY)?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.0.clone(),
        None,
    )
    .await?;
    let (mock_exchange, mock_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::credential_free_mock();
    let public_exchange = ControlledExchange::new(
        &owner.handle(),
        (mock_exchange, &mock_controllers),
        &std::sync::Arc::new(backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?),
    );
    let trading_tokens =
        backcraft_interface::local_auth::LocalTradingTokens::new("a".repeat(64), "b".repeat(64))
            .map_err(LabError::InvalidConfig)?;

    for tokens in [None, Some(trading_tokens)] {
        let trading_mode = tokens.is_some();
        let cancellation = tokio_util::sync::CancellationToken::new();
        let realtime_tasks = RealtimeEventTasks::default();
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_cancellation_token(cancellation.child_token());
        let mcp_connections = backcraft_interface::mcp_connections::McpConnectionRegistry::new();
        let mcp_router = build_mcp_router(
            tokens.as_ref(),
            &owner.handle(),
            &upbit,
            &jobs.service(),
            &public_exchange,
            trading_mode.then_some(&public_exchange),
            config,
            &mcp_connections,
        )?;
        let realtime_router = build_public_realtime_router(
            tokens.as_ref(),
            &jobs.service(),
            &cancellation,
            &realtime_tasks,
        );
        let app = mcp_router.merge(realtime_router);
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = tcp.local_addr()?;
        let stop = cancellation.clone();
        let server = tokio::spawn(async move {
            axum::serve(tcp, app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
        });

        let client = reqwest::Client::new();
        let public_mcp_resp = client
            .post(format!("http://{addr}/public/mcp"))
            .send()
            .await?;
        assert_eq!(public_mcp_resp.status(), axum::http::StatusCode::NOT_FOUND);

        let public_sse_resp = client
            .get(format!("http://{addr}/public/realtime/events"))
            .send()
            .await?;
        assert_eq!(public_sse_resp.status(), axum::http::StatusCode::NOT_FOUND);

        // With LocalTrading /mcp demands credentials (401, not 404); Local lists only realtime_status.
        let mcp_resp = client
            .post(format!("http://{addr}/mcp"))
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .send()
            .await?;
        if trading_mode {
            assert_eq!(mcp_resp.status(), axum::http::StatusCode::UNAUTHORIZED);
        } else {
            assert_eq!(mcp_resp.status(), axum::http::StatusCode::OK);
            let listed: serde_json::Value = serde_json::from_str(&mcp_resp.text().await?)?;
            assert_eq!(
                listed["result"]["tools"]
                    .as_array()
                    .ok_or("tools/list result")?
                    .iter()
                    .map(|tool| tool["name"].as_str())
                    .collect::<Vec<_>>(),
                [Some("realtime_status")],
                "{listed}"
            );
        }

        cancellation.cancel();
        server.await??;
        realtime_tasks.shutdown().await?;
    }

    jobs.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one integration test saturates public TCP slots and proves isolated desktop CORS and batch APIs remain responsive"
)]
async fn dedicated_desktop_listener_serves_cors_and_batch_routes_under_public_saturation()
-> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::AsyncWriteExt as _;

    let root = TempRoot::new("dedicated-desktop")?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
    // As `main` does before any runtime starts.
    backcraft_runtime::jobs::install_build_identity(&backcraft_cli::identity::BUILD_IDENTITY)?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.0.clone(),
        None,
    )
    .await?;
    let (mock_exchange, mock_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::credential_free_mock();
    let exchange = ControlledExchange::new(
        &owner.handle(),
        (mock_exchange, &mock_controllers),
        &std::sync::Arc::new(backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?),
    );
    let token = "b".repeat(64);
    let cancellation = tokio_util::sync::CancellationToken::new();
    let realtime_tasks = RealtimeEventTasks::default();

    // Public listener with 16 connection slots.
    let public_tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let public_listener = backcraft_interface::transport::BoundedListener::new(
        public_tcp,
        backcraft_interface::transport::TransportLimits::default(),
    );
    let public_state = public_listener.state();
    let public_addr = axum::serve::Listener::local_addr(&public_listener)?;
    let public_app = backcraft_interface::transport::apply_limits(
        axum::Router::new().route("/mcp", axum::routing::post(|| async { "ok" })),
        public_state.clone(),
    );

    // Dedicated desktop listener bound to ephemeral 127.0.0.1:0.
    let desktop_tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let desktop_port = desktop_tcp.local_addr()?.port();
    let desktop_listener = backcraft_interface::transport::BoundedListener::new(
        desktop_tcp,
        backcraft_interface::transport::TransportLimits::default(),
    );
    let desktop_state = desktop_listener.state();
    let mcp_connections = backcraft_interface::mcp_connections::McpConnectionRegistry::new();
    let desktop_router = build_desktop_router(
        desktop_port,
        &token,
        &owner.handle(),
        &upbit,
        &jobs.service(),
        &exchange,
        &cancellation,
        &realtime_tasks,
        &mcp_connections,
    );
    let desktop_app = apply_desktop_access_layer(
        backcraft_interface::transport::apply_limits(desktop_router, desktop_state.clone()),
        desktop_port,
        token.clone(),
    );

    let public_stop = cancellation.clone();
    let desktop_stop = cancellation.clone();
    let public_server = tokio::spawn(async move {
        axum::serve(public_listener, public_app)
            .with_graceful_shutdown(public_stop.cancelled_owned())
            .await
    });
    let desktop_server = tokio::spawn(async move {
        axum::serve(desktop_listener, desktop_app)
            .with_graceful_shutdown(desktop_stop.cancelled_owned())
            .await
    });

    // Saturate all 16 public connection slots.
    let mut saturated = Vec::with_capacity(backcraft_interface::transport::MAX_OPEN_CONNECTIONS);
    for _ in 0..backcraft_interface::transport::MAX_OPEN_CONNECTIONS {
        let mut stream = tokio::net::TcpStream::connect(public_addr).await?;
        stream.write_all(b"POST /mcp HTTP/1.1\r\n").await?;
        saturated.push(stream);
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while public_state.snapshot().active_connections
        < backcraft_interface::transport::MAX_OPEN_CONNECTIONS as u64
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()?;
    let base = format!("http://127.0.0.1:{desktop_port}");

    // 1. CORS preflight from tauri://localhost succeeds without Authorization header.
    let preflight = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{base}/desktop/ui/datasets-catalog"),
        )
        .header(reqwest::header::ORIGIN, "tauri://localhost")
        .send()
        .await?;
    assert_eq!(preflight.status(), axum::http::StatusCode::NO_CONTENT);
    assert_eq!(
        preflight
            .headers()
            .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("tauri://localhost")
    );

    // 2. Foreign Origin is rejected BEFORE touching transport request permits.
    let before_accepted = desktop_state.snapshot().accepted_requests;
    let denied = client
        .get(format!("{base}/desktop/ui/datasets-catalog"))
        .header(reqwest::header::ORIGIN, "https://evil.example")
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .send()
        .await?;
    assert_eq!(denied.status(), axum::http::StatusCode::UNAUTHORIZED);
    assert_eq!(desktop_state.snapshot().accepted_requests, before_accepted);

    // 3. Authenticated Tauri GET /desktop/ui/datasets-catalog succeeds immediately despite public saturation.
    let catalog_resp = client
        .get(format!("{base}/desktop/ui/datasets-catalog"))
        .header(reqwest::header::ORIGIN, "tauri://localhost")
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
        .send()
        .await?;
    assert_eq!(catalog_resp.status(), axum::http::StatusCode::OK);
    assert_eq!(
        catalog_resp
            .headers()
            .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("tauri://localhost")
    );
    let catalog_json: serde_json::Value = catalog_resp.json().await?;
    assert!(catalog_json["items"].is_array());

    drop(saturated);
    drop(client);
    public_state.stop_admission();
    desktop_state.stop_admission();
    cancellation.cancel();
    public_server.await??;
    desktop_server.await??;
    realtime_tasks.shutdown().await?;
    jobs.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

/// The desktop gate is the evidence the desktop exposure's operator
/// approval requires: a trading start that passed the real gate with the
/// real token is acknowledged.
#[tokio::test]
async fn desktop_gate_attests_a_trading_start() -> Result<(), Box<dyn std::error::Error>> {
    let root = TempRoot::new("desktop-gate-start")?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
    backcraft_runtime::jobs::install_build_identity(&backcraft_cli::identity::BUILD_IDENTITY)?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.0.clone(),
        None,
    )
    .await?;
    let (mock_exchange, mock_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::OperatorEnabled,
        );
    let exchange = ControlledExchange::new(
        &owner.handle(),
        (mock_exchange, &mock_controllers),
        &std::sync::Arc::new(backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?),
    );
    let token = "c".repeat(64);
    let cancellation = tokio_util::sync::CancellationToken::new();
    let realtime_tasks = RealtimeEventTasks::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let mcp_connections = backcraft_interface::mcp_connections::McpConnectionRegistry::new();
    let app = apply_desktop_access_layer(
        build_desktop_router(
            port,
            &token,
            &owner.handle(),
            &upbit,
            &jobs.service(),
            &exchange,
            &cancellation,
            &realtime_tasks,
            &mcp_connections,
        ),
        port,
        token.clone(),
    );
    let stop = cancellation.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
    });
    let client = reqwest::Client::builder().no_proxy().build()?;
    let start = client
        .post(format!("http://127.0.0.1:{port}/desktop/mcp"))
        .bearer_auth(&token)
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "trading_control",
                "arguments": {
                    "action": "start",
                    "request_id": "desktop-gate-start",
                    "expected_sequence": 0
                }
            }
        }))
        .send()
        .await?;
    assert_eq!(start.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = start.json().await?;
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .ok_or("trading_control returned no text")?;
    let control: serde_json::Value = serde_json::from_str(text)?;
    assert_eq!(control["receipt"]["outcome"], "ACKNOWLEDGED", "{control}");
    assert_eq!(control["state"], "RUNNING");

    cancellation.cancel();
    server.await??;
    realtime_tasks.shutdown().await?;
    jobs.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "proves backcraft daily-debrief-receipt routes through a live CLI endpoint server holding the exclusive DB lock and fails closed on forged or partial receipts"
)]
fn daily_debrief_receipt_routes_through_running_cli_endpoint_owner_while_db_locked()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_cli::contracts::{
        AlexandriaDebriefReceipt, AlexandriaSessionDigest, AutomationAccountDailySettlement,
        AutomationRiskPolicy, AutomationSessionId, AutomationSessionMode, AutomationSessionQuery,
        ContentHash, DebriefSourceDigestVersion, FrozenPolicyRevision, PolicyId, PolicyOrigin,
        PolicyRevisionId, PolicyRevisionRef, QuoteAmount, alexandria_daily_debrief_logical_key,
    };
    use rust_decimal::Decimal;
    use std::str::FromStr as _;

    let _ = rustls::crypto::ring::default_provider().install_default();
    let root = TempRoot::new("daily-debrief-cli-owner")?;
    let data_dir = root.0.clone();

    // Seed 2 MOCK sessions before starting the server owner.
    {
        let store = backcraft_storage::storage::Store::open(&data_dir)?;
        let definition =
            backcraft_engine::engine::test_support::always_long_policy("cli-owner-policy")
                .definition;
        let policy = FrozenPolicyRevision {
            reference: PolicyRevisionRef {
                policy_id: PolicyId::new("cli-owner-policy")?,
                revision_id: PolicyRevisionId::new("cli-owner-rev")?,
                definition_digest: ContentHash::of_value(&definition)?,
            },
            revision_number: 1,
            parent_revision_id: None,
            family: backcraft_cli::contracts::StrategyKind::Other,
            origin: PolicyOrigin::User,
            definition,
        };
        let risk = AutomationRiskPolicy {
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_order_notional_krw: QuoteAmount::new(Decimal::from_str("50000")?)?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from_str("500000")?)?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from_str("100000")?)?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from_str("10000")?)?,
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 3_600,
            max_feed_age_seconds: 3_600,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
            trailing_stop_bps: None,
            breakeven_trigger_bps: None,
            breakeven_offset_bps: None,
        };
        let conn = rusqlite::Connection::open(data_dir.join("lab.sqlite"))?;
        for (sid, market) in [("cli-sess-btc", "KRW-BTC"), ("cli-sess-eth", "KRW-ETH")] {
            conn.execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                 ) VALUES (?1,?2,'mock:upbit-default','MOCK','RUNNING',1,?3,?4,?5,'h1',?6,'{}',\
                           '2026-10-14T00:00:00Z','2026-10-14T16:00:00Z')",
                rusqlite::params![
                    sid,
                    format!("start-{sid}"),
                    serde_json::to_string(&policy.reference)?,
                    serde_json::to_string(&policy)?,
                    market,
                    serde_json::to_string(&risk)?,
                ],
            )?;
        }
        drop(conn);
        store.close()?;
    }

    // Start a real server owner holding the exclusive DatabaseOwner lock and publishing `.cli-endpoint.json`.
    let (ready_tx, ready_rx) =
        std::sync::mpsc::channel::<Result<AutomationAccountDailySettlement, String>>();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server_root = data_dir.clone();
    let server_thread = std::thread::spawn(move || -> Result<(), String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        rt.block_on(async move {
            let owner = DatabaseOwner::open(server_root.clone()).map_err(|e| e.to_string())?;
            let upbit =
                UpbitClient::synthetic_local("http://127.0.0.1:9").map_err(|e| e.to_string())?;
            let jobs = backcraft_runtime::jobs::JobRuntime::start(
                owner.handle(),
                upbit.clone(),
                server_root.clone(),
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
            let issuer = std::sync::Arc::new(
                backcraft_runtime::control_services::OperatorApprovalIssuer::claim()
                    .map_err(|e| e.to_string())?,
            );
            let (exchange, controllers) = UpbitExchangeService::credential_free_mock();
            let controlled =
                ControlledExchange::new(&owner.handle(), (exchange, &controllers), &issuer);
            let (listener, port, published) = bind_cli_endpoint(&server_root)
                .await
                .map_err(|e| e.to_string())?;
            let token: std::sync::Arc<str> = std::sync::Arc::from(published.token());
            let cancellation = tokio_util::sync::CancellationToken::new();
            let mcp_connections =
                backcraft_interface::mcp_connections::McpConnectionRegistry::new();
            let app = apply_cli_access_layer(
                build_cli_router(
                    port,
                    &owner.handle(),
                    &upbit,
                    &jobs.service(),
                    &controlled,
                    &cancellation,
                    &mcp_connections,
                ),
                port,
                token,
            );
            let cancel_serve = cancellation.clone();
            let server = tokio::spawn(async move {
                axum::serve(listener, app)
                    .with_graceful_shutdown(cancel_serve.cancelled_owned())
                    .await
            });
            let settlement_raw = jobs
                .service()
                .automation_session_query(AutomationSessionQuery::DailySettlement {
                    account_identity: "mock:upbit-default".into(),
                    mode: AutomationSessionMode::Mock,
                    kst_date: Some("2026-10-14".into()),
                })
                .await
                .map_err(|e| e.to_string())?;
            let settlement: AutomationAccountDailySettlement =
                serde_json::from_value(settlement_raw).map_err(|e| e.to_string())?;
            let _ = ready_tx.send(Ok(settlement));
            let _ = stop_rx.await;
            cancellation.cancel();
            let _ = server.await;
            published.remove().map_err(|e| e.to_string())?;
            jobs.shutdown().await.map_err(|e| e.to_string())?;
            owner.shutdown().map_err(|e| e.to_string())?;
            Ok(())
        })
    });

    let settlement = ready_rx.recv()?.map_err(LabError::Internal)?;
    assert!(
        data_dir
            .join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME)
            .exists()
    );
    // Confirm direct DB open fails while the server holds the exclusive owner lock!
    assert!(DatabaseOwner::open(data_dir.clone()).is_err());

    let options = vec!["--data-root".to_owned(), data_dir.display().to_string()];
    let logical_key = alexandria_daily_debrief_logical_key("mock:upbit-default", "2026-10-14")?;
    let now = UtcTimestamp::now();

    // 1. Forged digest is rejected fail-closed through the running CLI endpoint server.
    let forged = AlexandriaDebriefReceipt {
        mode: AutomationSessionMode::Mock,
        account_identity: "mock:upbit-default".into(),
        kst_date: "2026-10-14".into(),
        logical_key: logical_key.clone(),
        source_digest: ContentHash::of_bytes(b"forged digest"),
        source_digest_version: Some(DebriefSourceDigestVersion::AccountCompositeV1),
        session_digests: Vec::new(),
        supersedes_source_digest: None,
        note_id: "alex-cli-owner-note".into(),
        note_content_hash: ContentHash::of_bytes(b"forged note"),
        canonical_identity_resolved: Some(true),
        source_readable: Some(true),
        indexed: Some(true),
        duplicate_safe: Some(true),
        vector_indexed: None,
        graph_linked: None,
        temporal_linked: None,
        provider_verified_at_utc: Some(now),
        observed_at_utc: now,
    };
    assert!(execute_daily_debrief_receipt(&options, forged.clone()).is_err());

    // 2. Partial session coverage (1 of 2 sessions) is rejected fail-closed through the server.
    let partial = AlexandriaDebriefReceipt {
        source_digest: settlement.sessions[0].source_digest.clone(),
        source_digest_version: Some(settlement.sessions[0].source_digest_version),
        session_digests: vec![AlexandriaSessionDigest {
            session_id: AutomationSessionId::new("cli-sess-btc")?,
            source_digest: settlement.sessions[0].source_digest.clone(),
            source_digest_version: Some(settlement.sessions[0].source_digest_version),
        }],
        ..forged.clone()
    };
    assert!(execute_daily_debrief_receipt(&options, partial).is_err());

    // 3. Valid composite receipt succeeds while the server owns the SQLite DB lock!
    let valid = AlexandriaDebriefReceipt {
        source_digest: settlement.source_digest.clone(),
        source_digest_version: Some(DebriefSourceDigestVersion::AccountCompositeV1),
        session_digests: settlement
            .sessions
            .iter()
            .map(|item| AlexandriaSessionDigest {
                session_id: item.session_id.clone(),
                source_digest: item.source_digest.clone(),
                source_digest_version: Some(item.source_digest_version),
            })
            .collect(),
        note_content_hash: ContentHash::of_bytes(b"valid composite note"),
        ..forged.clone()
    };
    let first = execute_daily_debrief_receipt(&options, valid.clone())?;
    assert_eq!(first["stored"], true);
    assert_eq!(first["session_count"], 2);
    assert_eq!(first["logical_key"], logical_key);

    // 4. Re-importing the exact same receipt through the server is idempotent (`stored: false`).
    let second = execute_daily_debrief_receipt(&options, valid)?;
    assert_eq!(second["stored"], false);

    // Shut down the server (removing `.cli-endpoint.json`) and verify offline fallback also rejects forged digests.
    let _ = stop_tx.send(());
    server_thread
        .join()
        .map_err(|_| "server thread panicked")?
        .map_err(LabError::Internal)?;
    assert!(
        !data_dir
            .join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME)
            .exists()
    );
    assert!(execute_daily_debrief_receipt(&options, forged).is_err());

    Ok(())
}
