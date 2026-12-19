//! Local-only Desktop UI helper routes mounted under `/desktop/ui/*`.
//!
//! These routes live exclusively behind the desktop loopback access boundary
//! (`SERVICE_DESKTOP_ACCESS_TOKEN` + loopback Host + desktop Origin allowlist)
//! to provide single-round-trip read bundles and immediate OAuth grant controls
//! without MCP session handshake overhead.

#[path = "desktop_charts_paper.rs"]
pub(super) mod desktop_charts_paper;
#[path = "desktop_liveops.rs"]
pub(super) mod desktop_liveops;
#[path = "desktop_operator.rs"]
mod desktop_operator;

pub use desktop_charts_paper::{
    ChartMarkerDto, ChartOverlayPointDto, PaperMarketOverviewDto, PaperOverviewResponse,
    PaperReconnectItemDto, PaperSessionOverviewDto, PaperStopAllResponse, PaperWsBannerDto,
    PolicyDetailRequest, RunChartBundleRequest, RunChartBundleResponse, RunLedgerCsvRequest,
    RunLedgerCsvResponse,
};

use crate::contracts::LabError;
use crate::oauth::{OAuthGrantsSnapshot, OAuthState};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use backcraft_storage::storage::owner::DatabaseHandle;
use serde::{Deserialize, Serialize};

#[derive(Clone)]
pub(super) struct DesktopApiState {
    pub(super) database: DatabaseHandle,
    pub(super) oauth: Option<OAuthState>,
    pub(super) jobs: Option<backcraft_runtime::jobs::JobService>,
    pub(super) trading_control: Option<backcraft_runtime::control_services::TradingControlService>,
    pub(super) live_order_control:
        Option<backcraft_runtime::control_services::LiveOrderControlService>,
    #[expect(
        dead_code,
        reason = "retained in DesktopApiState for desktop runtime handlers"
    )]
    pub(super) exchange: Option<backcraft_upbit::upbit::UpbitExchangeService>,
    /// Issues operator approvals for gate-attested desktop operator commands.
    pub(super) approval:
        Option<std::sync::Arc<backcraft_runtime::control_services::OperatorApprovalIssuer>>,
}

/// Request payload for `POST /desktop/ui/oauth-revoke`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthRevokeRequest {
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub purge_clients: bool,
}

/// Request payload for `POST /desktop/ui/storage-prune`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoragePruneRequest {
    #[serde(default = "default_prune_target")]
    pub target: String,
    #[serde(default = "default_prune_keep_recent")]
    pub keep_recent: u32,
    #[serde(default = "default_prune_compact")]
    pub compact: bool,
}

fn default_prune_target() -> String {
    "all".to_owned()
}

const fn default_prune_keep_recent() -> u32 {
    5
}

const fn default_prune_compact() -> bool {
    true
}

impl Default for StoragePruneRequest {
    fn default() -> Self {
        Self {
            target: default_prune_target(),
            keep_recent: default_prune_keep_recent(),
            compact: default_prune_compact(),
        }
    }
}

fn parse_optional_json_body<T: Default + serde::de::DeserializeOwned>(
    body: &Bytes,
    label: &str,
) -> Result<T, Box<Response>> {
    if body.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(body).map_err(|error| {
        Box::new(error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            &format!("invalid {label} payload: {error}"),
        ))
    })
}

/// Request payload for `POST /desktop/ui/resource-delete`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectResourceDeleteRequest {
    pub kind: String,
    pub id: String,
}

/// Construct the Desktop UI helper router (`/desktop/ui/*`) without live runtime handles
/// (used by lightweight database-only unit tests).
pub fn router(database: DatabaseHandle, oauth: Option<OAuthState>) -> Router {
    let state = DesktopApiState {
        database,
        oauth,
        jobs: None,
        trading_control: None,
        live_order_control: None,
        exchange: None,
        approval: None,
    };
    build_router(state)
}

/// Construct the Desktop UI helper router (`/desktop/ui/*`) with full runtime handles
/// for realtime telemetry, paper/live sessions, and trading/order control readback.
pub fn router_with_runtime(
    database: DatabaseHandle,
    oauth: Option<OAuthState>,
    jobs: backcraft_runtime::jobs::JobService,
    exchange: backcraft_upbit::upbit::UpbitExchangeService,
    controls: backcraft_runtime::control_services::ExchangeControlServices,
    approval: std::sync::Arc<backcraft_runtime::control_services::OperatorApprovalIssuer>,
) -> Router {
    let (trading_control, live_order_control) = controls.into_parts();
    let state = DesktopApiState {
        database,
        oauth,
        jobs: Some(jobs),
        trading_control: Some(trading_control),
        live_order_control: Some(live_order_control),
        exchange: Some(exchange),
        approval: Some(approval),
    };
    build_router(state)
}

fn build_router(state: DesktopApiState) -> Router {
    Router::new()
        .route("/desktop/ui/oauth-grants", get(oauth_grants))
        .route("/desktop/ui/oauth-revoke", post(oauth_revoke))
        .route(
            "/desktop/ui/run-chart-bundle",
            post(desktop_charts_paper::run_chart_bundle),
        )
        .route(
            "/desktop/ui/run-ledger-csv",
            post(desktop_charts_paper::run_ledger_csv),
        )
        .route(
            "/desktop/ui/policy-detail",
            post(desktop_charts_paper::policy_detail),
        )
        .route(
            "/desktop/ui/paper-overview",
            get(desktop_charts_paper::paper_overview),
        )
        .route(
            "/desktop/ui/paper-stop-all",
            post(desktop_charts_paper::paper_stop_all),
        )
        .route(
            "/desktop/ui/live-ops-bundle",
            post(desktop_liveops::live_ops_bundle),
        )
        .route(
            "/desktop/ui/market-microstructure",
            post(market_microstructure),
        )
        .route("/desktop/ui/market-catalog", post(market_catalog))
        .route("/desktop/ui/portfolio-overview", get(portfolio_overview))
        .route("/desktop/ui/session-chart", post(session_chart))
        .route("/desktop/ui/pnl-waveform", post(pnl_waveform))
        .route("/desktop/ui/datasets-catalog", get(datasets_catalog))
        .route("/desktop/ui/storage-prune", post(storage_prune))
        .route("/desktop/ui/resource-delete", post(resource_delete))
        .route("/desktop/ui/policies-overview", get(policies_overview))
        .route(
            "/desktop/ui/emergency-stop-clear",
            post(desktop_operator::emergency_stop_clear),
        )
        .route(
            "/desktop/ui/position-release",
            post(desktop_operator::position_release),
        )
        .route(
            "/desktop/ui/account-read-refresh",
            post(desktop_operator::account_read_refresh),
        )
        .with_state(state)
}

async fn oauth_grants(State(state): State<DesktopApiState>) -> Response {
    let Some(oauth) = &state.oauth else {
        return json_response(
            StatusCode::OK,
            &OAuthGrantsSnapshot {
                oauth_enabled: false,
                issuer: None,
                clients: Vec::new(),
                total_active_access_tokens: 0,
                total_active_refresh_tokens: 0,
                total_persisted_refresh_grants: 0,
            },
        );
    };
    match oauth.list_oauth_client_grants().await {
        Ok(snapshot) => json_response(StatusCode::OK, &snapshot),
        Err(error) => lab_error_response(&error),
    }
}

async fn oauth_revoke(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let request: OAuthRevokeRequest = match parse_optional_json_body(&body, "oauth-revoke") {
        Ok(parsed) => parsed,
        Err(response) => return *response,
    };
    if let Some(client_id) = &request.client_id
        && client_id.trim().is_empty()
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "client_id must be non-empty when specified",
        );
    }
    let Some(oauth) = &state.oauth else {
        return error_response(
            StatusCode::CONFLICT,
            "CONFLICT",
            "OAuth is not enabled on this server",
        );
    };
    match oauth
        .revoke_oauth_grants_with_options(request.client_id.as_deref(), request.purge_clients)
        .await
    {
        Ok(outcome) => json_response(StatusCode::OK, &outcome),
        Err(error) => lab_error_response(&error),
    }
}

async fn datasets_catalog(State(state): State<DesktopApiState>) -> Response {
    let result = state
        .database
        .call("desktop_ui_datasets_catalog", move |store| {
            store.list_datasets_catalog(200)
        })
        .await;
    match result {
        Ok(page) => json_response(StatusCode::OK, &page),
        Err(error) => lab_error_response(&error),
    }
}

async fn storage_prune(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let request: StoragePruneRequest = match parse_optional_json_body(&body, "storage-prune") {
        Ok(parsed) => parsed,
        Err(response) => return *response,
    };
    let result = state
        .database
        .call("desktop_ui_storage_prune", move |store| {
            store.prune_unreferenced_storage(
                request.target.trim(),
                request.keep_recent,
                request.compact,
            )
        })
        .await;
    match result {
        Ok(outcome) => json_response(StatusCode::OK, &outcome),
        Err(error) => lab_error_response(&error),
    }
}

async fn resource_delete(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let request: DirectResourceDeleteRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                &format!("invalid resource-delete payload: {error}"),
            );
        }
    };
    let kind = request.kind;
    let id = request.id;
    let result = backcraft_runtime::control_services::DeletionService::new(state.database.clone())
        .delete_resource_directly(kind, id)
        .await;
    match result {
        Ok(outcome) => json_response(StatusCode::OK, &outcome),
        Err(error) => lab_error_response(&error),
    }
}

async fn policies_overview(State(state): State<DesktopApiState>) -> Response {
    let result = state
        .database
        .call("desktop_ui_policies_overview", |store| {
            store.list_policies_overview()
        })
        .await;
    match result {
        Ok(page) => json_response(StatusCode::OK, &page),
        Err(error) => lab_error_response(&error),
    }
}

async fn market_microstructure(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let query: crate::contracts::MarketMicrostructureQuery =
        match parse_optional_json_body(&body, "market-microstructure") {
            Ok(parsed) => parsed,
            Err(response) => return *response,
        };
    if let Err(error) = query.validate() {
        return lab_error_response(&error);
    }
    let Some(jobs) = &state.jobs else {
        return lab_error_response(&LabError::BlockedEvidence(
            "REALTIME_MARKET_FEED_UNAVAILABLE: service has no active realtime runtime".into(),
        ));
    };
    match jobs.query_market_microstructure(&query).await {
        Ok(snapshot) => json_response(StatusCode::OK, &snapshot),
        Err(error) => lab_error_response(&error),
    }
}

async fn market_catalog(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let query: crate::contracts::MarketCatalogQuery =
        match parse_optional_json_body(&body, "market-catalog") {
            Ok(parsed) => parsed,
            Err(response) => return *response,
        };
    if let Err(error) = query.validate() {
        return lab_error_response(&error);
    }
    let Some(jobs) = &state.jobs else {
        return lab_error_response(&LabError::BlockedEvidence(
            "MARKET_CATALOG_UNAVAILABLE: service has no active realtime runtime".into(),
        ));
    };
    match jobs.query_market_catalog(&query).await {
        Ok(snapshot) => json_response(StatusCode::OK, &snapshot),
        Err(error) => lab_error_response(&error),
    }
}

/// `GET /desktop/ui/portfolio-overview`: the same builder as the `portfolio_overview` tool.
async fn portfolio_overview(State(state): State<DesktopApiState>) -> Response {
    let Some(jobs) = &state.jobs else {
        return lab_error_response(&LabError::BlockedEvidence(
            "PORTFOLIO_OVERVIEW_UNAVAILABLE: service has no active job runtime".into(),
        ));
    };
    match jobs.portfolio_overview().await {
        Ok(overview) => json_response(StatusCode::OK, &overview),
        Err(error) => lab_error_response(&error),
    }
}

/// `POST /desktop/ui/session-chart`: one session's stored candles plus every fill as a marker.
async fn session_chart(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let request: crate::contracts::SessionChartRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                &format!("invalid session-chart payload: {error}"),
            );
        }
    };
    let Some(jobs) = &state.jobs else {
        return lab_error_response(&LabError::BlockedEvidence(
            "SESSION_CHART_UNAVAILABLE: service has no active job runtime".into(),
        ));
    };
    match jobs.session_chart(request).await {
        Ok(chart) => json_response(StatusCode::OK, &chart),
        Err(error) => lab_error_response(&error),
    }
}

/// `POST /desktop/ui/pnl-waveform`: the paper book's intraday P&L per KST day.
async fn pnl_waveform(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let request: crate::contracts::PnlWaveformRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                &format!("invalid pnl-waveform payload: {error}"),
            );
        }
    };
    let Some(jobs) = &state.jobs else {
        return lab_error_response(&LabError::BlockedEvidence(
            "PNL_WAVEFORM_UNAVAILABLE: service has no active job runtime".into(),
        ));
    };
    match jobs.pnl_waveform(request).await {
        Ok(waveform) => json_response(StatusCode::OK, &waveform),
        Err(error) => lab_error_response(&error),
    }
}

pub(super) fn json_response(status: StatusCode, value: &impl Serialize) -> Response {
    let Ok(body) = serde_json::to_vec(value) else {
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            "response serialization failed",
        );
    };
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

pub(super) fn error_response(
    status: StatusCode,
    category: &'static str,
    message: &str,
) -> Response {
    let payload = serde_json::json!({
        "error": {
            "category": category,
            "message": message,
        }
    });
    let body = serde_json::to_vec(&payload).unwrap_or_else(|_| {
        b"{\"error\":{\"category\":\"INTERNAL\",\"message\":\"error serialization failed\"}}"
            .to_vec()
    });
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

pub(super) fn lab_error_response(error: &LabError) -> Response {
    match error {
        LabError::Refused(refusal) => lab_error_response(&refusal.as_category_error()),
        LabError::InvalidConfig(message) => {
            error_response(StatusCode::BAD_REQUEST, "INVALID_CONFIG", message)
        }
        LabError::InsufficientWarmup(message) => error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "INSUFFICIENT_WARMUP",
            message,
        ),
        LabError::DataGap(message) => {
            error_response(StatusCode::UNPROCESSABLE_ENTITY, "DATA_GAP", message)
        }
        LabError::BlockedEvidence(message) => error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "BLOCKED_EVIDENCE",
            message,
        ),
        LabError::ContractParse(message) => {
            error_response(StatusCode::BAD_REQUEST, "CONTRACT_PARSE", message)
        }
        LabError::RequestLimit(report) => error_response(
            StatusCode::BAD_REQUEST,
            "REQUEST_LIMIT",
            &report.to_string(),
        ),
        LabError::Conflict(message) => error_response(StatusCode::CONFLICT, "CONFLICT", message),
        LabError::InputHashMismatch(message) => {
            error_response(StatusCode::CONFLICT, "INPUT_HASH_MISMATCH", message)
        }
        LabError::ResourceLimit(message)
        | LabError::StoragePressure(message)
        | LabError::CapacityExceeded(message) => {
            error_response(StatusCode::TOO_MANY_REQUESTS, "RESOURCE_LIMIT", message)
        }
        LabError::RateLimited(message) | LabError::TemporarilyBlocked(message) => {
            error_response(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED", message)
        }
        LabError::Cancelled(message) => error_response(StatusCode::CONFLICT, "CANCELLED", message),
        LabError::UnverifiedMarketRules(message) => error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "UNVERIFIED_MARKET_RULES",
            message,
        ),
        LabError::AccountingInvariant(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "ACCOUNTING_INVARIANT_FAILURE",
            "accounting invariant check failed",
        ),
        LabError::NetworkUnavailable(_) => error_response(
            StatusCode::BAD_GATEWAY,
            "NETWORK_UNAVAILABLE",
            "upstream network unavailable",
        ),
        LabError::OutcomeUnknown(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "OUTCOME_UNKNOWN",
            "admitted storage outcome requires durable readback",
        ),
        LabError::DataCorrupt(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DATA_CORRUPT",
            "stored data failed integrity checks",
        ),
        LabError::Internal(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "INTERNAL",
            "desktop API operation failed",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::UtcTimestamp;
    use axum::body::to_bytes;
    use backcraft_storage::storage::owner::DatabaseOwner;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct ApiTempRoot(PathBuf);

    impl ApiTempRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "sky-backcraft-desktop-api-{label}-{}-{}",
                std::process::id(),
                TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).expect("create desktop api test root");
            Self(path)
        }
    }

    impl Drop for ApiTempRoot {
        fn drop(&mut self) {
            let _ignored = std::fs::remove_dir_all(&self.0);
        }
    }

    enum TestMethod {
        Get,
        Post,
    }

    async fn call_route(
        app: Router,
        method: TestMethod,
        uri: &str,
        body: &[u8],
    ) -> (StatusCode, serde_json::Value) {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = tcp.local_addr().expect("local addr");
        let stop = tokio_util::sync::CancellationToken::new();
        let server_stop = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(tcp, app)
                .with_graceful_shutdown(server_stop.cancelled_owned())
                .await
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}{uri}");
        let req = match method {
            TestMethod::Get => client.get(url),
            TestMethod::Post => client
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_vec()),
        };
        let resp = req.send().await.expect("send request");
        let status = StatusCode::from_u16(resp.status().as_u16()).expect("valid status");
        let bytes = resp.bytes().await.expect("read body");
        let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid json body");

        stop.cancel();
        server.await.expect("join server").expect("server ok");
        (status, json)
    }

    #[tokio::test]
    async fn oauth_routes_report_disabled_and_revoke_when_enabled() {
        let root = ApiTempRoot::new("oauth");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");

        // Disabled OAuth reports oauth_enabled=false and rejects revoke with 409.
        let disabled_app = router(owner.handle(), None);
        let (status, body) = call_route(
            disabled_app.clone(),
            TestMethod::Get,
            "/desktop/ui/oauth-grants",
            b"",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["oauth_enabled"], false);
        assert_eq!(body["clients"], serde_json::json!([]));

        let (revoke_status, _) = call_route(
            disabled_app,
            TestMethod::Post,
            "/desktop/ui/oauth-revoke",
            b"{}",
        )
        .await;
        assert_eq!(revoke_status, StatusCode::CONFLICT);

        // Enabled OAuth lists registered clients and revokes cleanly.
        let oauth = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .expect("valid oauth")
            .with_persistent_clients(owner.handle())
            .await
            .expect("bind db");
        let enabled_app = router(owner.handle(), Some(oauth));

        let (list_status, list_body) = call_route(
            enabled_app.clone(),
            TestMethod::Get,
            "/desktop/ui/oauth-grants",
            b"",
        )
        .await;
        assert_eq!(list_status, StatusCode::OK);
        assert_eq!(list_body["oauth_enabled"], true);
        assert_eq!(list_body["issuer"], "https://skybackcraft.store");

        let (bad_revoke, _) = call_route(
            enabled_app.clone(),
            TestMethod::Post,
            "/desktop/ui/oauth-revoke",
            br#"{"client_id": "   "}"#,
        )
        .await;
        assert_eq!(bad_revoke, StatusCode::BAD_REQUEST);

        let (ok_revoke, revoke_body) = call_route(
            enabled_app,
            TestMethod::Post,
            "/desktop/ui/oauth-revoke",
            br#"{"client_id": null}"#,
        )
        .await;
        assert_eq!(ok_revoke, StatusCode::OK);
        assert_eq!(revoke_body["revoked_access_tokens"], 0);
        assert_eq!(revoke_body["revoked_persisted_refresh_grants"], 0);

        owner.shutdown().expect("shutdown owner");
    }

    #[tokio::test]
    async fn run_chart_bundle_rejects_unknown_run_and_malformed_payload() {
        let root = ApiTempRoot::new("bundle");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let app = router(owner.handle(), None);

        let (bad_json_status, _) = call_route(
            app.clone(),
            TestMethod::Post,
            "/desktop/ui/run-chart-bundle",
            br#"{"unknown_field": true}"#,
        )
        .await;
        assert_eq!(bad_json_status, StatusCode::BAD_REQUEST);

        let (missing_status, missing_body) = call_route(
            app,
            TestMethod::Post,
            "/desktop/ui/run-chart-bundle",
            br#"{"run_id":"run-missing","model_id":"model-missing","max_points":128}"#,
        )
        .await;
        assert_eq!(missing_status, StatusCode::BAD_REQUEST);
        assert_eq!(missing_body["error"]["category"], "INVALID_CONFIG");

        let response = json_response(StatusCode::OK, &serde_json::json!({"ok": true}));
        let raw = to_bytes(response.into_body(), 1024)
            .await
            .expect("read json response");
        assert_eq!(raw.as_ref(), br#"{"ok":true}"#);

        owner.shutdown().expect("shutdown owner");
    }

    async fn start_fixture_paper_session(
        database: &DatabaseHandle,
        request_id: &'static str,
        policy_ref: crate::contracts::PolicyRevisionRef,
        now: UtcTimestamp,
    ) -> String {
        use crate::contracts::{
            AssetQuantity, BasisPoints, CandleInterval, CostPolicy, ExecutionPolicy, MarketId,
            PaperMarketRuleScenario, PaperMarketStart, PaperSessionWrite, PriceKrw, QuoteAmount,
            RequestId, TickBand, Weight,
        };
        use rust_decimal::Decimal;

        let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps");
        database
            .call("desktop_api_test_paper_start", move |store| {
                store.paper_write(
                    &PaperSessionWrite::Start {
                        request_id: RequestId::new(request_id)?,
                        policy_ref,
                        decision_interval: CandleInterval::H1,
                        execution_resolution: CandleInterval::H1,
                        latency_ms: 0,
                        execution: ExecutionPolicy::NextBarOpen {
                            participation_cap: Weight::new(Decimal::ONE)?,
                        },
                        markets: vec![PaperMarketStart {
                            market: MarketId::parse_upbit("KRW-BTC")?,
                            initial_cash: QuoteAmount::new(Decimal::from(100_000))?,
                            costs: CostPolicy {
                                buy_fee_bps: zero,
                                sell_fee_bps: zero,
                                maker_fee_bps: zero,
                                half_spread_bps: zero,
                                slippage_bps: zero,
                                impact_bps: zero,
                                assumption_label: "desktop api test".into(),
                                dynamic: None,
                            },
                            market_rules: PaperMarketRuleScenario::SimulatedScenario {
                                min_notional: QuoteAmount::new(Decimal::from(10))?,
                                quantity_step: AssetQuantity::new(Decimal::new(1, 4))?,
                                ticks: vec![TickBand {
                                    lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                                    tick: PriceKrw::new(Decimal::ONE)?,
                                }],
                                assumption_label: "desktop api test".into(),
                            },
                        }],
                    },
                    now,
                )
            })
            .await
            .expect("start paper session")
            .session
            .session_id
            .as_str()
            .to_owned()
    }

    fn sample_rules_policy_definition() -> crate::contracts::PolicyDefinition {
        use crate::contracts::{
            BoolExpr, CandleInterval, CompareOp, NumericExpr, POLICY_SCHEMA_VERSION,
            PolicyConditionRole, PolicyConditionRoleDeclaration, PolicyDefinition, PolicyIndicator,
            PolicyIndicatorKind, PolicyProgram, PolicyRule, PolicySignalExpiry, PolicyState,
            PolicyStateScope, PolicyTarget, RulesProgram,
        };

        PolicyDefinition {
            schema_version: POLICY_SCHEMA_VERSION.to_owned(),
            name: "멀티타임프레임 EMA-RSI 테스트".to_owned(),
            description: "4시간 추세 필터 기반 진입".to_owned(),
            program: PolicyProgram::Rules {
                program: RulesProgram {
                    indicators: vec![
                        PolicyIndicator {
                            id: "ema_fast".to_owned(),
                            indicator: PolicyIndicatorKind::Ema { window: 20 },
                            source_interval: None,
                            source_market: None,
                        },
                        PolicyIndicator {
                            id: "ema_h4".to_owned(),
                            indicator: PolicyIndicatorKind::Ema { window: 60 },
                            source_interval: Some(CandleInterval::H4),
                            source_market: None,
                        },
                        PolicyIndicator {
                            id: "rsi14".to_owned(),
                            indicator: PolicyIndicatorKind::Rsi { window: 14 },
                            source_interval: None,
                            source_market: None,
                        },
                    ],
                    states: vec![PolicyState {
                        id: "entries_used".to_owned(),
                        initial: 0.0,
                        scope: PolicyStateScope::Global,
                        next: NumericExpr::State {
                            id: "entries_used".to_owned(),
                        },
                    }],
                    rules: vec![PolicyRule {
                        id: "entry_1".to_owned(),
                        condition: BoolExpr::And {
                            conditions: vec![
                                BoolExpr::Compare {
                                    comparison: CompareOp::Gt,
                                    left: NumericExpr::Indicator {
                                        id: "ema_fast".to_owned(),
                                    },
                                    right: NumericExpr::Indicator {
                                        id: "ema_h4".to_owned(),
                                    },
                                },
                                BoolExpr::Compare {
                                    comparison: CompareOp::Lt,
                                    left: NumericExpr::State {
                                        id: "entries_used".to_owned(),
                                    },
                                    right: NumericExpr::Constant { value: 3.0 },
                                },
                            ],
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 1.0 },
                        },
                    }],
                    fallback: PolicyTarget::Hold,
                    signal_expiry: PolicySignalExpiry::EndOfRange,
                    condition_roles: vec![PolicyConditionRoleDeclaration {
                        ast_path: "rule:entry_1:when:and:1".to_owned(),
                        role: PolicyConditionRole::EntryQuota,
                    }],
                },
            },
        }
    }

    async fn call_resource_delete(
        app: Router,
        kind: &str,
        id: &str,
    ) -> (StatusCode, serde_json::Value) {
        let payload = serde_json::to_vec(&serde_json::json!({ "kind": kind, "id": id }))
            .expect("serialize resource delete");
        call_route(
            app,
            TestMethod::Post,
            "/desktop/ui/resource-delete",
            &payload,
        )
        .await
    }

    #[tokio::test]
    async fn policies_overview_summarizes_rules_builtins_and_reference_counts() {
        use crate::contracts::{PolicyWrite, RequestId};

        let root = ApiTempRoot::new("policies-overview");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let now = UtcTimestamp::parse_rfc3339("2026-10-10T00:00:00Z").expect("valid time");

        let rules_def = sample_rules_policy_definition();
        let created = owner
            .handle()
            .call("seed_overview_policy", move |store| {
                store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("overview-policy-create")?,
                        definition: rules_def,
                    },
                    now,
                )
            })
            .await
            .expect("create rules policy");
        let user_policy_id = created.snapshot.reference.policy_id.as_str().to_owned();
        let user_policy_ref = created.snapshot.reference.clone();

        let app = router(owner.handle(), None);
        let (status, body) = call_route(
            app.clone(),
            TestMethod::Get,
            "/desktop/ui/policies-overview",
            b"",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().expect("items array");
        assert!(body["total_count"].as_u64().expect("total_count") >= 2);
        assert_eq!(body["unreferenced_user_count"], 1);

        let user_item = items
            .iter()
            .find(|item| item["policy_id"] == user_policy_id)
            .expect("user rules policy present");
        assert_eq!(user_item["origin"], "USER");
        assert_eq!(user_item["family"], "RULES");
        assert_eq!(user_item["description"], "4시간 추세 필터 기반 진입");
        assert_eq!(
            user_item["indicators_summary"],
            serde_json::json!(["EMA(20)", "EMA(60 · h4)", "RSI(14)"])
        );
        assert_eq!(
            user_item["rules_summary"],
            "규칙 1개 · 상태 1개 · 진입쿼터(ENTRY_QUOTA) 포함 · 기본 HOLD"
        );
        assert_eq!(user_item["run_count"], 0);
        assert_eq!(user_item["active_paper_count"], 0);
        assert_eq!(user_item["active_live_count"], 0);
        assert_eq!(user_item["referenced"], false);

        let builtin_item = items
            .iter()
            .find(|item| item["origin"] == "BUILTIN")
            .expect("builtin policy present");
        assert_eq!(builtin_item["referenced"], true);
        assert!(
            builtin_item["rules_summary"]
                .as_str()
                .expect("rules_summary")
                .starts_with("내장 전략 (")
        );

        let _paper_id = start_fixture_paper_session(
            &owner.handle(),
            "overview-paper-start",
            user_policy_ref,
            now,
        )
        .await;

        let (after_status, after_body) =
            call_route(app, TestMethod::Get, "/desktop/ui/policies-overview", b"").await;
        assert_eq!(after_status, StatusCode::OK);
        assert_eq!(after_body["unreferenced_user_count"], 0);
        let updated_user = after_body["items"]
            .as_array()
            .expect("items array")
            .iter()
            .find(|item| item["policy_id"] == user_policy_id)
            .expect("updated user policy");
        assert_eq!(updated_user["active_paper_count"], 1);
        assert_eq!(updated_user["referenced"], true);

        owner.shutdown().expect("shutdown owner");
    }

    #[tokio::test]
    async fn policy_detail_serves_a_named_revision_and_refuses_another_policys_revision() {
        use crate::contracts::{PolicyWrite, RequestId};

        let root = ApiTempRoot::new("policy-detail-revision");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let now = UtcTimestamp::parse_rfc3339("2026-10-10T00:00:00Z").expect("valid time");
        let (first, head, other) = owner
            .handle()
            .call("seed_policy_revisions", move |store| {
                let first = store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("detail-create")?,
                        definition: sample_rules_policy_definition(),
                    },
                    now,
                )?;
                let mut revised = sample_rules_policy_definition();
                revised.description = "개정본".to_owned();
                let head = store.write_policy(
                    &PolicyWrite::Revise {
                        request_id: RequestId::new("detail-revise")?,
                        policy_id: first.snapshot.reference.policy_id.clone(),
                        expected_parent_revision_id: first.snapshot.reference.revision_id.clone(),
                        definition: revised,
                    },
                    now,
                )?;
                let mut other_definition = sample_rules_policy_definition();
                other_definition.name = "다른 정책".to_owned();
                let other = store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("detail-other")?,
                        definition: other_definition,
                    },
                    now,
                )?;
                Ok((
                    first.snapshot.reference,
                    head.snapshot.reference,
                    other.snapshot.reference,
                ))
            })
            .await
            .expect("seed policy revisions");
        assert_ne!(first.revision_id, head.revision_id);
        let app = router(owner.handle(), None);
        let detail = |revision_id: Option<&str>| {
            serde_json::json!({
                "policy_id": first.policy_id.as_str(),
                "revision_id": revision_id,
            })
            .to_string()
        };

        let (status, body) = call_route(
            app.clone(),
            TestMethod::Post,
            "/desktop/ui/policy-detail",
            detail(Some(first.revision_id.as_str())).as_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["snapshot"]["reference"]["revision_id"],
            first.revision_id.as_str()
        );
        assert_eq!(
            body["snapshot"]["definition"]["description"],
            "4시간 추세 필터 기반 진입"
        );

        let (head_status, head_body) = call_route(
            app.clone(),
            TestMethod::Post,
            "/desktop/ui/policy-detail",
            detail(None).as_bytes(),
        )
        .await;
        assert_eq!(head_status, StatusCode::OK);
        assert_eq!(
            head_body["snapshot"]["reference"]["revision_id"],
            head.revision_id.as_str()
        );

        let (refused, refusal) = call_route(
            app,
            TestMethod::Post,
            "/desktop/ui/policy-detail",
            detail(Some(other.revision_id.as_str())).as_bytes(),
        )
        .await;
        assert_eq!(refused, StatusCode::BAD_REQUEST);
        assert_eq!(refusal["error"]["category"], "INVALID_CONFIG");
        assert!(
            refusal["error"]["message"]
                .as_str()
                .expect("message")
                .contains("unknown policy revision"),
            "{refusal}"
        );

        owner.shutdown().expect("shutdown owner");
    }

    #[tokio::test]
    async fn resource_delete_protects_builtins_and_refs_and_deletes_unreferenced_items() {
        use crate::contracts::{PolicyWrite, RequestId};

        let root = ApiTempRoot::new("resource-delete");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let now = UtcTimestamp::parse_rfc3339("2026-10-10T00:00:00Z").expect("valid time");
        let app = router(owner.handle(), None);

        let (bad_field_status, _) = call_route(
            app.clone(),
            TestMethod::Post,
            "/desktop/ui/resource-delete",
            br#"{"kind":"policy","id":"p1","extra":1}"#,
        )
        .await;
        assert_eq!(bad_field_status, StatusCode::BAD_REQUEST);

        let (bad_kind_status, bad_kind_body) =
            call_resource_delete(app.clone(), "unknown_kind", "abc").await;
        assert_eq!(bad_kind_status, StatusCode::BAD_REQUEST);
        assert_eq!(bad_kind_body["error"]["category"], "INVALID_CONFIG");

        let (overview_status, overview_body) = call_route(
            app.clone(),
            TestMethod::Get,
            "/desktop/ui/policies-overview",
            b"",
        )
        .await;
        assert_eq!(overview_status, StatusCode::OK);
        let builtin_id = overview_body["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["origin"] == "BUILTIN")
            .expect("builtin exists")["policy_id"]
            .as_str()
            .expect("builtin policy_id")
            .to_owned();
        let (builtin_del_status, builtin_del_body) =
            call_resource_delete(app.clone(), "policy", &builtin_id).await;
        assert_eq!(builtin_del_status, StatusCode::CONFLICT);
        assert_eq!(builtin_del_body["error"]["category"], "CONFLICT");

        let (_, _, mut definition) = crate::contracts::builtin_policy_definitions()
            .expect("builtin defs")
            .into_iter()
            .next()
            .expect("at least one builtin");
        definition.name = "Direct Delete Target Policy".into();
        let created_policy = owner
            .handle()
            .call("create_delete_policy", move |store| {
                store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("direct-del-policy-create")?,
                        definition,
                    },
                    now,
                )
            })
            .await
            .expect("create user policy");
        let user_policy_id = created_policy
            .snapshot
            .reference
            .policy_id
            .as_str()
            .to_owned();
        let paper_id = start_fixture_paper_session(
            &owner.handle(),
            "direct-del-paper-start",
            created_policy.snapshot.reference.clone(),
            now,
        )
        .await;

        let (ref_policy_status, ref_policy_body) =
            call_resource_delete(app.clone(), "policy", &user_policy_id).await;
        assert_eq!(ref_policy_status, StatusCode::CONFLICT);
        assert_eq!(ref_policy_body["error"]["category"], "CONFLICT");

        let (paper_del_status, paper_del_body) =
            call_resource_delete(app.clone(), "paper_session", &paper_id).await;
        assert_eq!(paper_del_status, StatusCode::OK);
        assert_eq!(paper_del_body["deleted"], true);
        assert_eq!(paper_del_body["kind"], "paper_session");
        assert_eq!(paper_del_body["id"], paper_id);

        let (policy_del_status, policy_del_body) =
            call_resource_delete(app, "policy", &user_policy_id).await;
        assert_eq!(policy_del_status, StatusCode::OK);
        assert_eq!(policy_del_body["deleted"], true);
        assert_eq!(policy_del_body["kind"], "policy");
        assert_eq!(policy_del_body["id"], user_policy_id);

        owner.shutdown().expect("shutdown owner");
    }

    #[tokio::test]
    async fn resource_delete_auto_pauses_and_deletes_active_schedule() {
        use crate::contracts::{
            CandleInterval, CollectionScheduleRequest, MarketId, RequestId, ScheduleRetryPolicy,
        };
        use backcraft_engine::scheduling::create_schedule;

        let root = ApiTempRoot::new("resource-delete-schedule");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let now = UtcTimestamp::parse_rfc3339("2026-10-10T00:00:00Z").expect("valid time");
        let app = router(owner.handle(), None);

        let schedule = create_schedule(
            CollectionScheduleRequest {
                request_id: RequestId::new("direct-del-schedule-create").expect("req id"),
                markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
                interval: CandleInterval::H1,
                lookback_bars: 24,
                cadence_seconds: 300,
                freshness_policy: None,
                retry: ScheduleRetryPolicy {
                    max_retries: 1,
                    backoff_seconds: 60,
                },
            },
            now,
        )
        .expect("freeze schedule");
        let schedule_id = schedule.id.as_str().to_owned();
        owner
            .handle()
            .call("create_delete_schedule", move |store| {
                store.create_collection_schedule(&schedule)
            })
            .await
            .expect("persist active schedule");

        let (sched_del_status, sched_del_body) =
            call_resource_delete(app, "schedule", &schedule_id).await;
        assert_eq!(sched_del_status, StatusCode::OK);
        assert_eq!(sched_del_body["deleted"], true);
        assert_eq!(sched_del_body["kind"], "schedule");
        assert_eq!(sched_del_body["id"], schedule_id);

        owner.shutdown().expect("shutdown owner");
    }

    #[tokio::test]
    async fn policies_overview_and_delete_preserve_legacy_mock_automation_rows() {
        use crate::contracts::{
            AutomationSessionMode, AutomationSessionWrite, CandleInterval, MarketId, PolicyWrite,
            RequestId,
        };

        let root = ApiTempRoot::new("legacy-mock-row");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z").expect("valid time");

        let (_, _, mut definition) = crate::contracts::builtin_policy_definitions()
            .expect("builtin defs")
            .into_iter()
            .next()
            .expect("at least one builtin");
        definition.name = "Legacy Mock Referenced Policy".into();
        let revision = owner
            .handle()
            .call("seed_legacy_mock_policy", move |store| {
                store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("legacy-mock-policy-create")?,
                        definition,
                    },
                    now,
                )
            })
            .await
            .expect("create policy");
        let policy_id = revision.snapshot.reference.policy_id.as_str().to_owned();
        let reference = revision.snapshot.reference.clone();
        let snapshot = revision.snapshot.clone();

        owner
            .handle()
            .call("seed_stopped_mock_automation_row", move |store| {
                let start = AutomationSessionWrite::Start {
                    request_id: RequestId::new("legacy-mock-row-start")?,
                    policy_ref: reference,
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    decision_interval: CandleInterval::M1,
                    mode: AutomationSessionMode::Mock,
                    risk: serde_json::from_value(serde_json::json!({
                        "max_order_notional_krw":"100000", "max_daily_notional_krw":"1000000",
                        "max_asset_exposure_krw":"500000", "max_daily_loss_krw":"50000",
                        "max_open_orders":2, "max_orders_per_interval":1,
                        "max_balance_age_seconds":30, "max_feed_age_seconds":90
                    }))?,
                    active_from: None,
                    active_until: None,
                    approval_id: None,
                };
                let started = store.automation_write(
                    &start,
                    Some(snapshot),
                    Some("mock:upbit-default".into()),
                    now,
                )?;
                store.automation_write(
                    &AutomationSessionWrite::Stop {
                        request_id: RequestId::new("legacy-mock-row-stop")?,
                        session_id: started.session.session_id,
                        expected_sequence: started.session.sequence,
                    },
                    None,
                    None,
                    now,
                )
            })
            .await
            .expect("seed stopped legacy MOCK automation row");

        let app = router(owner.handle(), None);
        let (status, body) = call_route(
            app.clone(),
            TestMethod::Get,
            "/desktop/ui/policies-overview",
            b"",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let entry = body["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["policy_id"] == policy_id)
            .expect("legacy mock policy present");
        assert_eq!(entry["active_live_count"], 0);
        assert_eq!(entry["referenced"], true);

        let (del_status, del_body) = call_resource_delete(app.clone(), "policy", &policy_id).await;
        assert_eq!(del_status, StatusCode::CONFLICT);
        assert_eq!(del_body["error"]["category"], "CONFLICT");

        let (missing_run_status, _) = call_resource_delete(app, "run", "run-missing").await;
        assert_eq!(missing_run_status, StatusCode::BAD_REQUEST);

        owner.shutdown().expect("shutdown owner");
    }
}
