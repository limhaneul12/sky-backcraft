use super::*;
use crate::mcp::{McpExposure, result_text};
use backcraft_market::market_data::UpbitClient;
use backcraft_runtime::control_services::ExchangeControlServices;
use backcraft_upbit::upbit::UpbitExchangeService;
use rmcp::model::{ErrorCode, object};

async fn start_mock_microstructure_server() -> Result<
    (
        std::net::SocketAddr,
        tokio_util::sync::CancellationToken,
        tokio::task::JoinHandle<Result<(), std::io::Error>>,
    ),
    Box<dyn std::error::Error>,
> {
    use axum::routing::get;
    use std::future::IntoFuture as _;

    let now_ms = chrono::Utc::now().timestamp_millis();
    let orderbook_body = serde_json::json!([{
        "market": "KRW-BTC",
        "timestamp": now_ms,
        "total_ask_size": 3.0,
        "total_bid_size": 4.0,
        "orderbook_units": [
            {"ask_price": 100_000_000, "bid_price": 99_990_000, "ask_size": 1.0, "bid_size": 2.0},
            {"ask_price": 100_050_000, "bid_price": 99_940_000, "ask_size": 2.0, "bid_size": 2.0}
        ]
    }])
    .to_string();
    let trades_body = serde_json::json!([
        {
            "market": "KRW-BTC",
            "timestamp": now_ms,
            "trade_price": 100_000_000,
            "trade_volume": 0.5,
            "prev_closing_price": 99_500_000,
            "change_price": 500_000,
            "ask_bid": "BID",
            "sequential_id": 2002
        },
        {
            "market": "KRW-BTC",
            "timestamp": now_ms - 1_000,
            "trade_price": 99_990_000,
            "trade_volume": 0.25,
            "prev_closing_price": 99_500_000,
            "change_price": 490_000,
            "ask_bid": "ASK",
            "sequential_id": 2001
        }
    ])
    .to_string();

    let json_handler = |body: String| {
        move || {
            let body = body.clone();
            async move {
                (
                    axum::http::StatusCode::OK,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    body,
                )
            }
        }
    };
    let router = axum::Router::new()
        .route("/v1/orderbook", get(json_handler(orderbook_body)))
        .route("/v1/trades/ticks", get(json_handler(trades_body)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let stop = tokio_util::sync::CancellationToken::new();
    let server = tokio::spawn(
        axum::serve(listener, router)
            .with_graceful_shutdown(stop.clone().cancelled_owned())
            .into_future(),
    );
    Ok((addr, stop, server))
}

async fn assert_desktop_microstructure_routes(
    database: backcraft_storage::storage::owner::DatabaseHandle,
    jobs: backcraft_runtime::jobs::JobService,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::future::IntoFuture as _;

    let (exchange, controllers) = UpbitExchangeService::new_mock();
    let controls =
        ExchangeControlServices::new(database.with_priority_default(), &exchange, &controllers);
    let approval =
        std::sync::Arc::new(backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?);
    let client = reqwest::Client::builder().no_proxy().build()?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let stop = tokio_util::sync::CancellationToken::new();
    let server = tokio::spawn(
        axum::serve(
            listener,
            crate::mcp::desktop_api::router_with_runtime(
                database.clone(),
                jobs,
                exchange,
                controls,
                approval,
            ),
        )
        .with_graceful_shutdown(stop.clone().cancelled_owned())
        .into_future(),
    );
    let url = format!("http://{addr}/desktop/ui/market-microstructure");

    let ok_resp = client
        .post(&url)
        .json(&serde_json::json!({
            "market": "KRW-BTC",
            "source": "rest_only",
            "orderbook_levels": 2,
            "trade_limit": 2
        }))
        .send()
        .await?;
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);
    let ok_json: serde_json::Value = ok_resp.json().await?;
    assert_eq!(ok_json["market"], "KRW-BTC");
    assert_eq!(
        ok_json["orderbook"]["units"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        client.post(&url).body("not json").send().await?.status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .post(&url)
            .json(&serde_json::json!({ "orderbook_levels": 99 }))
            .send()
            .await?
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    stop.cancel();
    server.await??;

    // Lightweight DB-only router validates query first (400) and fails closed (422) without runtime.
    let db_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let db_addr = db_listener.local_addr()?;
    let db_stop = tokio_util::sync::CancellationToken::new();
    let db_server = tokio::spawn(
        axum::serve(db_listener, crate::mcp::desktop_api::router(database))
            .with_graceful_shutdown(db_stop.clone().cancelled_owned())
            .into_future(),
    );
    let db_url = format!("http://{db_addr}/desktop/ui/market-microstructure");
    assert_eq!(
        client
            .post(&db_url)
            .json(&serde_json::json!({ "trade_limit": 0 }))
            .send()
            .await?
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    let unavail = client.post(&db_url).body("").send().await?;
    assert_eq!(unavail.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    let unavail_body: serde_json::Value = unavail.json().await?;
    assert_eq!(unavail_body["error"]["category"], "BLOCKED_EVIDENCE");
    db_stop.cancel();
    db_server.await??;
    Ok(())
}

#[tokio::test]
async fn market_microstructure_query_and_desktop_route_return_snapshot_and_estimate()
-> Result<(), Box<dyn std::error::Error>> {
    let (mock_addr, mock_stop, mock_server) = start_mock_microstructure_server().await?;
    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-microstructure-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::synthetic_local(&format!("http://{mock_addr}"))?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.clone(),
        None,
    )
    .await?;

    let outcome = async {
        let service = LabMcpService::new(
            owner.handle(),
            upbit.clone(),
            jobs.service(),
            McpExposure::Cli,
        );
        let result = service
            .market_microstructure_query(object(serde_json::json!({
                "market": "KRW-BTC",
                "source": "rest_only",
                "orderbook_levels": 1,
                "trade_limit": 2,
                "estimate_side": "BID",
                "estimate_notional_krw": "150000000"
            })))
            .await?;
        assert_ne!(result.is_error, Some(true));
        let snapshot: serde_json::Value = serde_json::from_str(&result_text(result))?;
        assert_eq!(snapshot["market"], "KRW-BTC");
        assert_eq!(snapshot["orderbook_source"], "REST_SNAPSHOT");
        assert_eq!(snapshot["trades_source"], "REST_SNAPSHOT");
        assert_eq!(
            snapshot["orderbook"]["units"].as_array().map(Vec::len),
            Some(1),
            "returned units are truncated to requested orderbook_levels"
        );
        assert_eq!(snapshot["liquidity_estimate"]["fully_fillable"], true);
        assert_eq!(
            snapshot["liquidity_estimate"]["levels_consumed"], 2,
            "VWAP estimate walks full depth before truncation"
        );
        assert_eq!(snapshot["trade_summary"]["tick_count"], 2);
        assert_eq!(snapshot["trade_summary"]["trade_intensity_pct"], "200");

        let invalid = service
            .market_microstructure_query(object(serde_json::json!({
                "market": "KRW-BTC",
                "orderbook_levels": 0
            })))
            .await;
        assert!(matches!(
            invalid,
            Err(ref error) if error.code == ErrorCode::INVALID_PARAMS
        ));

        assert_desktop_microstructure_routes(owner.handle(), jobs.service()).await
    }
    .await;

    mock_stop.cancel();
    let _ = mock_server.await;
    let jobs_closed = jobs.shutdown().await;
    let owner_closed = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    outcome?;
    jobs_closed?;
    owner_closed?;
    Ok(())
}

fn build_seeded_preview_orderbook() -> Result<crate::contracts::OrderbookSnapshot, LabError> {
    use crate::contracts::{
        AssetQuantity, MarketDataOrigin, MarketId, OrderbookSnapshot, OrderbookUnit, PriceKrw,
        UtcTimestamp,
    };
    use rust_decimal::Decimal;

    let now = UtcTimestamp::now();
    // Spread = 200_000 / 100_100_000 * 10_000 = 19.9800 bps.
    OrderbookSnapshot::build_validated(
        MarketId::krw_btc(),
        now,
        now,
        AssetQuantity::new(Decimal::from(2))?,
        AssetQuantity::new(Decimal::from(2))?,
        vec![OrderbookUnit {
            ask_price: PriceKrw::new(Decimal::from(100_200_000))?,
            bid_price: PriceKrw::new(Decimal::from(100_000_000))?,
            ask_size: AssetQuantity::new(Decimal::from(2))?,
            bid_size: AssetQuantity::new(Decimal::from(2))?,
        }],
        MarketDataOrigin::SyntheticTestOnly,
    )
}

#[tokio::test]
async fn upbit_order_preview_enforces_optional_live_orderbook_liquidity_guard()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-preview-guard-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.clone(),
        None,
    )
    .await?;
    jobs.service()
        .seed_orderbook_for_test(build_seeded_preview_orderbook()?);

    let outcome = async {
        let service = LabMcpService::new(
            owner.handle(),
            upbit.clone(),
            jobs.service(),
            McpExposure::Desktop,
        );

        let offline = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-BTC",
                "side": "bid",
                "ord_type": "price",
                "price": "100000"
            })))
            .await?;
        assert_ne!(offline.is_error, Some(true));
        let offline_json: serde_json::Value = serde_json::from_str(&result_text(offline))?;
        assert!(offline_json.get("orderbook_source").is_none());
        assert!(offline_json.get("liquidity_estimate").is_none());

        let passed = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-BTC",
                "side": "bid",
                "ord_type": "price",
                "price": "100000",
                "check_orderbook": true,
                "max_spread_bps": 25
            })))
            .await?;
        assert_ne!(passed.is_error, Some(true));
        let passed_json: serde_json::Value = serde_json::from_str(&result_text(passed))?;
        assert_eq!(passed_json["orderbook_source"], "REALTIME_WEBSOCKET");
        assert_eq!(passed_json["observed_spread_bps"], "19.9800");
        assert_eq!(passed_json["liquidity_estimate"]["fully_fillable"], true);

        let rejected = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-BTC",
                "side": "bid",
                "ord_type": "price",
                "price": "100000",
                "max_spread_bps": 10
            })))
            .await?;
        assert_eq!(rejected.is_error, Some(true));
        assert!(result_text(rejected).contains("OrderbookSpreadExceeded"));

        let bad_guard = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-BTC",
                "side": "bid",
                "ord_type": "price",
                "price": "100000",
                "max_spread_bps": 0
            })))
            .await;
        assert!(matches!(
            bad_guard,
            Err(ref error) if error.code == ErrorCode::INVALID_PARAMS
        ));
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let jobs_closed = jobs.shutdown().await;
    let owner_closed = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    outcome?;
    jobs_closed?;
    owner_closed?;
    Ok(())
}

fn seed_catalog_and_rules(jobs: &backcraft_runtime::jobs::JobService) -> Result<(), LabError> {
    use crate::contracts::{
        MarketCautionFlags, MarketId, PriceKrw, UpbitInstrumentRule, UpbitKrwMarketEntry,
    };
    use rust_decimal::Decimal;
    use std::str::FromStr;

    jobs.seed_market_catalog_for_test(vec![
        UpbitKrwMarketEntry {
            market: MarketId::parse_upbit("KRW-SOL")?,
            korean_name: "솔라나".to_owned(),
            english_name: "Solana".to_owned(),
            investment_warning: false,
            caution: MarketCautionFlags::default(),
            tick_size_krw: None,
            supported_levels: Vec::new(),
        },
        UpbitKrwMarketEntry {
            market: MarketId::parse_upbit("KRW-PEPE")?,
            korean_name: "페페".to_owned(),
            english_name: "Pepe".to_owned(),
            investment_warning: true,
            caution: MarketCautionFlags {
                price_fluctuations: true,
                ..MarketCautionFlags::default()
            },
            tick_size_krw: None,
            supported_levels: Vec::new(),
        },
    ]);
    jobs.seed_instrument_rule_for_test(UpbitInstrumentRule {
        market: MarketId::parse_upbit("KRW-SOL")?,
        quote_currency: "KRW".to_owned(),
        tick_size_krw: PriceKrw::new(Decimal::from_str("50")?)?,
        supported_levels: vec!["0".to_owned(), "500".to_owned()],
    });
    jobs.seed_instrument_rule_for_test(UpbitInstrumentRule {
        market: MarketId::parse_upbit("KRW-PEPE")?,
        quote_currency: "KRW".to_owned(),
        tick_size_krw: PriceKrw::new(Decimal::from_str("0.001")?)?,
        supported_levels: vec!["0".to_owned()],
    });
    Ok(())
}

async fn assert_desktop_market_catalog_routes(
    database: backcraft_storage::storage::owner::DatabaseHandle,
    jobs: backcraft_runtime::jobs::JobService,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::future::IntoFuture as _;

    let (exchange, controllers) = UpbitExchangeService::new_mock();
    let controls =
        ExchangeControlServices::new(database.with_priority_default(), &exchange, &controllers);
    let approval =
        std::sync::Arc::new(backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?);
    let client = reqwest::Client::builder().no_proxy().build()?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let stop = tokio_util::sync::CancellationToken::new();
    let server = tokio::spawn(
        axum::serve(
            listener,
            crate::mcp::desktop_api::router_with_runtime(
                database.clone(),
                jobs,
                exchange,
                controls,
                approval,
            ),
        )
        .with_graceful_shutdown(stop.clone().cancelled_owned())
        .into_future(),
    );
    let url = format!("http://{addr}/desktop/ui/market-catalog");

    let ok_resp = client
        .post(&url)
        .json(&serde_json::json!({
            "search": "솔라나",
            "include_instruments": true,
            "limit": 10
        }))
        .send()
        .await?;
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);
    let ok_json: serde_json::Value = ok_resp.json().await?;
    assert_eq!(ok_json["total_krw_markets"], 2);
    assert_eq!(ok_json["warning_market_count"], 1);
    assert_eq!(ok_json["items"][0]["market"], "KRW-SOL");
    assert_eq!(ok_json["items"][0]["tick_size_krw"], "50");
    assert_eq!(
        client.post(&url).body("not json").send().await?.status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .post(&url)
            .json(&serde_json::json!({ "limit": 0 }))
            .send()
            .await?
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    stop.cancel();
    server.await??;

    let db_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let db_addr = db_listener.local_addr()?;
    let db_stop = tokio_util::sync::CancellationToken::new();
    let db_server = tokio::spawn(
        axum::serve(db_listener, crate::mcp::desktop_api::router(database))
            .with_graceful_shutdown(db_stop.clone().cancelled_owned())
            .into_future(),
    );
    let db_url = format!("http://{db_addr}/desktop/ui/market-catalog");
    assert_eq!(
        client
            .post(&db_url)
            .json(&serde_json::json!({ "limit": 999 }))
            .send()
            .await?
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    let unavail = client.post(&db_url).body("").send().await?;
    assert_eq!(unavail.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    let unavail_body: serde_json::Value = unavail.json().await?;
    assert_eq!(unavail_body["error"]["category"], "BLOCKED_EVIDENCE");
    db_stop.cancel();
    db_server.await??;
    Ok(())
}

#[tokio::test]
async fn market_catalog_query_desktop_route_and_expanded_limits_work()
-> Result<(), Box<dyn std::error::Error>> {
    use rmcp::ServiceExt;

    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-catalog-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.clone(),
        None,
    )
    .await?;
    seed_catalog_and_rules(&jobs.service())?;

    let outcome = async {
        let service = LabMcpService::new(
            owner.handle(),
            upbit.clone(),
            jobs.service(),
            McpExposure::Cli,
        );
        let filtered = service
            .market_catalog_query(object(serde_json::json!({
                "exclude_investment_warnings": true,
                "include_instruments": true,
                "limit": 10
            })))
            .await?;
        assert_ne!(filtered.is_error, Some(true));
        let catalog: serde_json::Value = serde_json::from_str(&result_text(filtered))?;
        assert_eq!(catalog["total_krw_markets"], 2);
        assert_eq!(catalog["warning_market_count"], 1);
        assert_eq!(catalog["items"].as_array().map(Vec::len), Some(1));
        assert_eq!(catalog["items"][0]["market"], "KRW-SOL");
        assert_eq!(catalog["items"][0]["tick_size_krw"], "50");

        let invalid = service
            .market_catalog_query(object(serde_json::json!({ "limit": 0 })))
            .await;
        assert!(matches!(
            invalid,
            Err(ref error) if error.code == ErrorCode::INVALID_PARAMS
        ));

        let (server_transport, client_transport) = tokio::io::duplex(65_536);
        let server_service = service.clone();
        let server = tokio::spawn(async move {
            let running = server_service.serve(server_transport).await?;
            running.waiting().await?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        });
        let client = ().serve(client_transport).await?;
        let mut req = rmcp::model::CallToolRequestParams::default();
        req.name = "lab_status".into();
        let status: serde_json::Value =
            serde_json::from_str(&result_text(client.call_tool(req).await?))?;
        assert_eq!(status["limits"]["markets"], 20);
        assert_eq!(status["limits"]["models"], 84);
        client.cancel().await?;
        server.await?.map_err(|err| err.to_string())?;

        assert_desktop_market_catalog_routes(owner.handle(), jobs.service()).await
    }
    .await;

    let jobs_closed = jobs.shutdown().await;
    let owner_closed = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    outcome?;
    jobs_closed?;
    owner_closed?;
    Ok(())
}

fn seed_screener_orderbooks(
    jobs: &backcraft_runtime::jobs::JobService,
    now: crate::contracts::UtcTimestamp,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{
        AssetQuantity, MarketDataOrigin, OrderbookSnapshot, OrderbookUnit, PriceKrw,
    };
    use rust_decimal::Decimal;
    for (code, ask, bid, sz) in [
        ("KRW-BTC", 100_010_000_i64, 100_000_000_i64, 10_i64),
        ("KRW-SOL", 150_500, 150_000, 100),
        ("KRW-PEPE", 11, 10, 1000),
    ] {
        let qty = AssetQuantity::new(Decimal::from(sz))?;
        let book = OrderbookSnapshot::build_validated(
            MarketId::parse_upbit(code)?,
            now,
            now,
            qty,
            qty,
            vec![OrderbookUnit {
                ask_price: PriceKrw::new(Decimal::from(ask))?,
                bid_price: PriceKrw::new(Decimal::from(bid))?,
                ask_size: qty,
                bid_size: qty,
            }],
            MarketDataOrigin::SyntheticTestOnly,
        )?;
        jobs.seed_orderbook_for_test(book);
    }
    Ok(())
}

fn seed_screener_test_fixtures(
    jobs: &backcraft_runtime::jobs::JobService,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{
        AssetQuantity, MarketCautionFlags, PriceKrw, QuoteAmount, SignedAmount,
        UpbitKrwMarketEntry, UpbitTickerSnapshot, UtcTimestamp,
    };
    use rust_decimal::Decimal;

    let entry =
        |code, ko: &str, en: &str, warning, caution| -> Result<_, Box<dyn std::error::Error>> {
            Ok(UpbitKrwMarketEntry {
                market: MarketId::parse_upbit(code)?,
                korean_name: ko.into(),
                english_name: en.into(),
                investment_warning: warning,
                caution,
                tick_size_krw: None,
                supported_levels: Vec::new(),
            })
        };
    jobs.seed_market_catalog_for_test(vec![
        entry(
            "KRW-BTC",
            "비트코인",
            "Bitcoin",
            false,
            MarketCautionFlags::default(),
        )?,
        entry(
            "KRW-SOL",
            "솔라나",
            "Solana",
            false,
            MarketCautionFlags {
                price_fluctuations: true,
                ..MarketCautionFlags::default()
            },
        )?,
        entry(
            "KRW-PEPE",
            "페페",
            "Pepe",
            true,
            MarketCautionFlags::default(),
        )?,
    ]);
    let now = UtcTimestamp::now();
    let rows = [
        (
            "KRW-BTC",
            100_000_000,
            102_000_000,
            100_000_000,
            15,
            3,
            500_000_000_000_i64,
            5_000,
        ),
        (
            "KRW-SOL",
            150_000,
            165_000,
            150_000,
            85,
            3,
            200_000_000_000_i64,
            1_300_000,
        ),
        (
            "KRW-PEPE",
            10,
            15,
            10,
            25,
            2,
            900_000_000_000_i64,
            90_000_000,
        ),
    ];
    let tickers = rows
        .into_iter()
        .map(|(code, px, hi, lo, chg_num, chg_scale, turnover, vol)| {
            Ok(UpbitTickerSnapshot {
                market: MarketId::parse_upbit(code)?,
                trade_price_krw: PriceKrw::new(Decimal::from(px))?,
                high_price_krw: PriceKrw::new(Decimal::from(hi))?,
                low_price_krw: PriceKrw::new(Decimal::from(lo))?,
                signed_change_rate: SignedAmount::new(Decimal::new(chg_num, chg_scale))?,
                acc_trade_price_24h_krw: QuoteAmount::new(Decimal::from(turnover))?,
                acc_trade_volume_24h: AssetQuantity::new(Decimal::from(vol))?,
                observed_at_utc: now,
            })
        })
        .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
    jobs.seed_market_tickers_for_test(tickers);
    seed_screener_orderbooks(jobs, now)
}

#[tokio::test]
async fn market_screener_query_ranks_filters_caution_and_enriches_spreads()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-screener-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.clone(),
        None,
    )
    .await?;
    seed_screener_test_fixtures(&jobs.service())?;

    let outcome = async {
        let service = LabMcpService::new(
            owner.handle(),
            upbit.clone(),
            jobs.service(),
            McpExposure::Cli,
        );

        // Default excludes both investment_warning (KRW-PEPE) and active caution (KRW-SOL), keeping only KRW-BTC.
        let top = service
            .market_screener_query(object(serde_json::json!({
                "limit": 10,
                "include_orderbook_spread": true
            })))
            .await?;
        assert_ne!(top.is_error, Some(true));
        let top_json: serde_json::Value = serde_json::from_str(&result_text(top))?;
        let items = top_json["items"].as_array().ok_or("items array")?;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["market"], "KRW-BTC");
        assert!(items[0]["spread_bps"].is_string());

        // Including caution and sorting by intraday_range_bps_desc orders KRW-PEPE > KRW-SOL > KRW-BTC.
        let all_volatile = service
            .market_screener_query(object(serde_json::json!({
                "sort_by": "intraday_range_bps_desc",
                "include_caution": true
            })))
            .await?;
        let all_json: serde_json::Value = serde_json::from_str(&result_text(all_volatile))?;
        let all_items = all_json["items"].as_array().ok_or("all items")?;
        assert_eq!(all_items.len(), 3);
        assert_eq!(all_items[0]["market"], "KRW-PEPE");
        assert_eq!(all_items[1]["market"], "KRW-SOL");
        assert_eq!(all_items[2]["market"], "KRW-BTC");

        // Adding max_spread_bps=5 drops KRW-PEPE (~952 bps) and KRW-SOL (~33.2 bps), keeping KRW-BTC (~1 bps).
        let tight = service
            .market_screener_query(object(serde_json::json!({
                "sort_by": "intraday_range_bps_desc",
                "include_caution": true,
                "max_spread_bps": "5"
            })))
            .await?;
        let tight_json: serde_json::Value = serde_json::from_str(&result_text(tight))?;
        let tight_items = tight_json["items"].as_array().ok_or("tight items")?;
        assert_eq!(tight_items.len(), 1);
        assert_eq!(tight_items[0]["market"], "KRW-BTC");

        // Orderbook spread enrichment with limit > 30 fails closed.
        let invalid = service
            .market_screener_query(object(serde_json::json!({
                "limit": 31,
                "include_orderbook_spread": true
            })))
            .await;
        assert!(invalid.is_err());
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let jobs_closed = jobs.shutdown().await;
    let owner_closed = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    outcome?;
    jobs_closed?;
    owner_closed?;
    Ok(())
}

#[tokio::test]
async fn upbit_order_preview_enforces_instrument_tick_and_investment_warning_rules()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-preview-rules-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.clone(),
        None,
    )
    .await?;
    seed_catalog_and_rules(&jobs.service())?;

    let outcome = async {
        let service = LabMcpService::new(
            owner.handle(),
            upbit.clone(),
            jobs.service(),
            McpExposure::Desktop,
        );

        // Special altcoin tick size (50 KRW on KRW-SOL at 150,050): aligned succeeds, misaligned fails.
        let sol_ok = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-SOL",
                "side": "bid",
                "ord_type": "limit",
                "price": "150050",
                "volume": "0.1",
                "check_instrument_rules": true
            })))
            .await?;
        assert_ne!(sol_ok.is_error, Some(true));
        let sol_json: serde_json::Value = serde_json::from_str(&result_text(sol_ok))?;
        assert_eq!(sol_json["effective_tick_size_krw"], "50");
        assert_eq!(sol_json["investment_warning"], false);

        let sol_bad_tick = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-SOL",
                "side": "bid",
                "ord_type": "limit",
                "price": "150025",
                "volume": "0.1",
                "check_instrument_rules": true
            })))
            .await?;
        assert_eq!(sol_bad_tick.is_error, Some(true));
        assert!(result_text(sol_bad_tick).contains("tick size 50"));

        // Investment warning blocks bid by default, permits bid with explicit override, and never blocks ask.
        let pepe_bid_blocked = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-PEPE",
                "side": "bid",
                "ord_type": "price",
                "price": "10000",
                "check_instrument_rules": true
            })))
            .await?;
        assert_eq!(pepe_bid_blocked.is_error, Some(true));
        assert!(result_text(pepe_bid_blocked).contains("investment warning"));

        let pepe_bid_allowed = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-PEPE",
                "side": "bid",
                "ord_type": "price",
                "price": "10000",
                "check_instrument_rules": true,
                "allow_investment_warning": true
            })))
            .await?;
        assert_ne!(pepe_bid_allowed.is_error, Some(true));
        let allowed_json: serde_json::Value = serde_json::from_str(&result_text(pepe_bid_allowed))?;
        assert_eq!(allowed_json["investment_warning"], true);

        let pepe_ask_allowed = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-PEPE",
                "side": "ask",
                "ord_type": "market",
                "volume": "1000000",
                "check_instrument_rules": true
            })))
            .await?;
        assert_ne!(pepe_ask_allowed.is_error, Some(true));
        let ask_json: serde_json::Value = serde_json::from_str(&result_text(pepe_ask_allowed))?;
        assert_eq!(ask_json["investment_warning"], true);
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let jobs_closed = jobs.shutdown().await;
    let owner_closed = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    outcome?;
    jobs_closed?;
    owner_closed?;
    Ok(())
}

struct MockPreviewFailureModes {
    orderbook: std::sync::Arc<std::sync::atomic::AtomicU8>,
    instruments: std::sync::Arc<std::sync::atomic::AtomicU8>,
    catalog: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

async fn start_mock_preview_failure_server() -> Result<
    (
        std::net::SocketAddr,
        MockPreviewFailureModes,
        tokio_util::sync::CancellationToken,
        tokio::task::JoinHandle<Result<(), std::io::Error>>,
    ),
    Box<dyn std::error::Error>,
> {
    use axum::routing::get;
    use std::future::IntoFuture as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering};

    let orderbook_mode = Arc::new(AtomicU8::new(0));
    let instruments_mode = Arc::new(AtomicU8::new(0));
    let catalog_mode = Arc::new(AtomicU8::new(0));

    let ob_srv = Arc::clone(&orderbook_mode);
    let inst_srv = Arc::clone(&instruments_mode);
    let cat_srv = Arc::clone(&catalog_mode);

    let router = axum::Router::new()
        .route(
            "/v1/orderbook",
            get(move || {
                let mode = ob_srv.load(Ordering::SeqCst);
                async move {
                    let now_ms = chrono::Utc::now().timestamp_millis();
                    match mode {
                        0 => (
                            axum::http::StatusCode::OK,
                            serde_json::json!([{
                                "market": "KRW-BTC",
                                "timestamp": now_ms,
                                "total_ask_size": 1.0,
                                "total_bid_size": 1.0,
                                "orderbook_units": [
                                    {"ask_price": 99_000_000, "bid_price": 100_000_000, "ask_size": 1.0, "bid_size": 1.0}
                                ]
                            }])
                            .to_string(),
                        ),
                        1 => (axum::http::StatusCode::IM_A_TEAPOT, "banned".to_owned()),
                        _ => (
                            axum::http::StatusCode::TOO_MANY_REQUESTS,
                            "rate limited".to_owned(),
                        ),
                    }
                }
            }),
        )
        .route(
            "/v1/orderbook/instruments",
            get(move || {
                let mode = inst_srv.load(Ordering::SeqCst);
                async move {
                    match mode {
                        0 => (axum::http::StatusCode::BAD_GATEWAY, "bad gateway".to_owned()),
                        _ => (
                            axum::http::StatusCode::OK,
                            serde_json::json!([{
                                "market": "KRW-DELIST",
                                "quote_currency": "KRW",
                                "tick_size": "1",
                                "supported_levels": ["0"]
                            }])
                            .to_string(),
                        ),
                    }
                }
            }),
        )
        .route(
            "/v1/market/all",
            get(move || {
                let mode = cat_srv.load(Ordering::SeqCst);
                async move {
                    match mode {
                        0 => (axum::http::StatusCode::BAD_GATEWAY, "bad gateway".to_owned()),
                        _ => (axum::http::StatusCode::OK, "[]".to_owned()),
                    }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let stop = tokio_util::sync::CancellationToken::new();
    let server = tokio::spawn(
        axum::serve(listener, router)
            .with_graceful_shutdown(stop.clone().cancelled_owned())
            .into_future(),
    );
    Ok((
        addr,
        MockPreviewFailureModes {
            orderbook: orderbook_mode,
            instruments: instruments_mode,
            catalog: catalog_mode,
        },
        stop,
        server,
    ))
}

fn assert_structured_tool_error(result: &CallToolResult, expected_code: &str) {
    assert_eq!(result.is_error, Some(true));
    let actual_code = result
        .structured_content
        .as_ref()
        .and_then(|val| val.get("error_code"))
        .and_then(serde_json::Value::as_str);
    assert_eq!(actual_code, Some(expected_code));
}

async fn assert_preview_rate_limited_429(
    owner: &backcraft_storage::storage::owner::DatabaseOwner,
    root: &std::path::Path,
    mock_addr: std::net::SocketAddr,
    modes: &MockPreviewFailureModes,
) -> Result<(), Box<dyn std::error::Error>> {
    modes
        .orderbook
        .store(2, std::sync::atomic::Ordering::SeqCst);
    let rate_upbit = UpbitClient::synthetic_local(&format!("http://{mock_addr}"))?;
    let rate_jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        rate_upbit.clone(),
        root.to_path_buf(),
        None,
    )
    .await?;
    let rate_service = LabMcpService::new(
        owner.handle(),
        rate_upbit,
        rate_jobs.service(),
        McpExposure::Desktop,
    );
    let rate_limited = rate_service
        .upbit_order_preview(object(serde_json::json!({
            "market": "KRW-BTC",
            "side": "bid",
            "ord_type": "price",
            "price": "10000",
            "check_orderbook": true
        })))
        .await?;
    rate_jobs.shutdown().await?;
    assert_structured_tool_error(&rate_limited, "RATE_LIMITED");
    Ok(())
}

async fn assert_preview_instrument_and_catalog_errors(
    service: &LabMcpService,
    modes: &MockPreviewFailureModes,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::atomic::Ordering;

    // HTTP 502 from /v1/orderbook/instruments propagates even for ask/market.
    let inst_err = service
        .upbit_order_preview(object(serde_json::json!({
            "market": "KRW-DELIST",
            "side": "ask",
            "ord_type": "market",
            "volume": "1",
            "check_instrument_rules": true
        })))
        .await?;
    assert_structured_tool_error(&inst_err, "NETWORK_UNAVAILABLE");

    // HTTP 502 from /v1/market/all propagates even for ask/market.
    modes.instruments.store(1, Ordering::SeqCst);
    let cat_err = service
        .upbit_order_preview(object(serde_json::json!({
            "market": "KRW-DELIST",
            "side": "ask",
            "ord_type": "market",
            "volume": "1",
            "check_instrument_rules": true
        })))
        .await?;
    assert_structured_tool_error(&cat_err, "NETWORK_UNAVAILABLE");

    // Ok(None) from /v1/market/all allows ask sells on delisted pairs while blocking bid entries.
    modes.catalog.store(1, Ordering::SeqCst);
    let delisted_ask = service
        .upbit_order_preview(object(serde_json::json!({
            "market": "KRW-DELIST",
            "side": "ask",
            "ord_type": "market",
            "volume": "1",
            "check_instrument_rules": true
        })))
        .await?;
    assert_ne!(delisted_ask.is_error, Some(true));

    let delisted_bid = service
        .upbit_order_preview(object(serde_json::json!({
            "market": "KRW-DELIST",
            "side": "bid",
            "ord_type": "price",
            "price": "10000",
            "check_instrument_rules": true
        })))
        .await?;
    assert_structured_tool_error(&delisted_bid, "BLOCKED_EVIDENCE");
    assert!(result_text(delisted_bid).contains("MARKET_NOT_LISTED_IN_KRW_CATALOG"));
    Ok(())
}

#[tokio::test]
async fn upbit_order_preview_preserves_orderbook_and_instrument_errors_instead_of_swallowing()
-> Result<(), Box<dyn std::error::Error>> {
    use std::sync::atomic::Ordering;

    let (mock_addr, modes, mock_stop, mock_server) = start_mock_preview_failure_server().await?;
    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-preview-errors-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let upbit = UpbitClient::synthetic_local(&format!("http://{mock_addr}"))?;
    let jobs = backcraft_runtime::jobs::JobRuntime::start(
        owner.handle(),
        upbit.clone(),
        root.clone(),
        None,
    )
    .await?;

    let outcome = async {
        let service = LabMcpService::new(
            owner.handle(),
            upbit.clone(),
            jobs.service(),
            McpExposure::Desktop,
        );

        // 1. Crossed exchange orderbook preserves ContractParse instead of masking as OrderbookUnavailable.
        let crossed = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-BTC",
                "side": "bid",
                "ord_type": "price",
                "price": "10000",
                "check_orderbook": true
            })))
            .await?;
        assert_structured_tool_error(&crossed, "CONTRACT_PARSE");
        assert!(!result_text(crossed).contains("OrderbookUnavailable"));

        assert_preview_instrument_and_catalog_errors(&service, &modes).await?;

        // 5. HTTP 418 on /v1/orderbook preserves TemporarilyBlocked instead of OrderbookUnavailable.
        modes.orderbook.store(1, Ordering::SeqCst);
        let blocked = service
            .upbit_order_preview(object(serde_json::json!({
                "market": "KRW-BTC",
                "side": "bid",
                "ord_type": "price",
                "price": "10000",
                "check_orderbook": true
            })))
            .await?;
        assert_structured_tool_error(&blocked, "TEMPORARILY_BLOCKED");
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let jobs_closed = jobs.shutdown().await;
    let rate_outcome = if outcome.is_ok() && jobs_closed.is_ok() {
        assert_preview_rate_limited_429(&owner, &root, mock_addr, &modes).await
    } else {
        Ok(())
    };
    mock_stop.cancel();
    let _ = mock_server.await;
    let owner_closed = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    outcome?;
    jobs_closed?;
    rate_outcome?;
    owner_closed?;
    Ok(())
}
