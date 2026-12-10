//! Through the real HTTP transport and its production response cap, a
//! signals page whose records together exceed the cap is cut at a record
//! boundary instead of failing with HTTP 500, and its cursor reads the rest.

use crate::contracts::{PolicyConditionOutcome, PolicyConditionRole, PolicyConditionScope};
use crate::contracts::{PolicyConditionTrace, RunBundle};
use crate::mcp::desktop_api::desktop_charts_paper::tests::seed_completed_run_bundle_with;
use crate::mcp::{LabMcpService, McpExposure, result_text};
use crate::transport::{BoundedListener, MAX_RESPONSE_BYTES, TransportLimits, apply_limits};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::DatabaseOwner;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, object};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio_util::sync::CancellationToken;

/// Give every signal of the first model a decision trace of more than half
/// the cap, so any two of them overflow one response.
fn inflate_first_model_signals(bundle: &mut RunBundle) {
    for signal in &mut bundle.models[0].signals {
        signal.decision_trace = Some(vec![PolicyConditionTrace {
            scope: PolicyConditionScope::BuiltinStrategy {
                strategy: signal.strategy,
            },
            ast_path: "x".repeat(MAX_RESPONSE_BYTES / 2 + 1_024),
            role: PolicyConditionRole::Unspecified,
            outcome: PolicyConditionOutcome::True,
            engine_result: None,
            evidence: None,
        }]);
    }
}

fn install_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // A concurrent test may install it first; either way one is set.
        let _ignored = rustls::crypto::ring::default_provider().install_default();
    }
}

struct TempRoot(std::path::PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end journey: seed a run, serve it over the bounded transport, page it"
)]
async fn an_oversized_signals_page_is_cut_through_the_transport_and_resumes() {
    let root = TempRoot(std::env::temp_dir().join(format!(
        "sky-backcraft-ledger-transport-{}",
        std::process::id()
    )));
    std::fs::create_dir(&root.0).expect("create root");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
    let bundle = owner
        .handle()
        .call("seed_oversized_signals_run", |store| {
            Ok(seed_completed_run_bundle_with(
                store,
                inflate_first_model_signals,
            ))
        })
        .await
        .expect("seed run");
    let signals = &bundle.models[0].signals;
    assert!(signals.len() >= 2, "fixture needs two signals");
    let run_id = bundle.manifest.run_id.as_str().to_owned();
    let model_id = bundle.models[0].model_id.as_str().to_owned();

    install_crypto_provider();
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:1").expect("upbit");
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.0.clone(),
        None,
    )
    .await
    .expect("jobs");
    let database = owner.handle();
    let jobs_service = jobs.service();
    let stop = CancellationToken::new();
    let service = StreamableHttpService::new(
        move || {
            Ok(LabMcpService::new(
                database.clone(),
                upbit.clone(),
                jobs_service.clone(),
                McpExposure::Local,
            ))
        },
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_cancellation_token(stop.child_token()),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    // The production public limits, response cap included.
    let limits = TransportLimits::default();
    assert_eq!(limits.max_response_bytes, MAX_RESPONSE_BYTES);
    let listener = BoundedListener::new(listener, limits);
    let transport = listener.state();
    let app = apply_limits(
        axum::Router::new().nest_service("/mcp", service),
        transport.clone(),
    );
    let graceful = stop.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(graceful.cancelled_owned())
            .await
    });
    let client = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "http://{address}/mcp"
        )))
        .await
        .expect("client");

    let mut cursor = serde_json::Value::Null;
    let mut seen = Vec::new();
    let mut pages = 0_usize;
    loop {
        let mut request = CallToolRequestParams::default();
        request.name = "result_query".into();
        request.arguments = Some(object(serde_json::json!({
            "action": "ledger",
            "query": {
                "run_id": run_id,
                "model_id": model_id,
                "section": "signals",
                "cursor": cursor,
                "limit": 100,
            }
        })));
        let result = client.call_tool(request).await.expect("result_query");
        let is_error = result.is_error;
        let text = result_text(result);
        assert_ne!(is_error, Some(true), "{text}");
        let value: serde_json::Value = serde_json::from_str(&text).expect("page json");
        let page = &value["page"];
        let records = page["records"].as_array().expect("records");
        assert!(!records.is_empty());
        seen.extend(
            records
                .iter()
                .map(|record| record["context"]["event_seq"].clone()),
        );
        pages += 1;
        if page["next_cursor"].is_null() {
            break;
        }
        assert_eq!(page["truncated_reason"], "BYTE_BUDGET");
        cursor = page["next_cursor"].clone();
    }

    // Every signal arrives once, in order, over more than one page.
    let expected = signals
        .iter()
        .map(|signal| serde_json::json!(signal.context.event_seq))
        .collect::<Vec<_>>();
    assert_eq!(seen, expected);
    assert!(pages >= 2, "{pages}");
    assert_eq!(transport.snapshot().response_limit_rejections, 0);

    client.cancel().await.expect("close client");
    stop.cancel();
    server.await.expect("server task").expect("server");
    jobs.shutdown().await.expect("jobs shutdown");
    owner.shutdown().expect("shutdown owner");
}
