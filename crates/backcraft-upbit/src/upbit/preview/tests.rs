use super::*;

fn base_request(market: &str, side: &str, ord_type: &str) -> OrderPreviewRequest {
    OrderPreviewRequest {
        market: market.into(),
        side: side.into(),
        ord_type: ord_type.into(),
        price: None,
        volume: None,
        current_krw_balance: None,
        current_coin_balance: None,
        stop_price: None,
        max_loss_krw: None,
    }
}

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
type EvalTimestamps = (DateTime<Utc>, DateTime<Utc>, DateTime<Utc>);

fn eval_timestamps() -> TestResult<EvalTimestamps> {
    Ok((
        DateTime::parse_from_rfc3339("2026-12-15T09:00:00Z")?.with_timezone(&Utc),
        DateTime::parse_from_rfc3339("2026-12-15T09:00:01Z")?.with_timezone(&Utc),
        DateTime::parse_from_rfc3339("2026-12-15T09:00:05Z")?.with_timezone(&Utc),
    ))
}

#[test]
fn revised_krw_ticks_use_exact_decimal_boundaries() {
    for (price, expected) in [
        ("1000000", "1000"),
        ("999999.9", "500"),
        ("500000", "500"),
        ("499999.9", "100"),
        ("50000", "50"),
        ("5000", "5"),
        ("100", "1"),
        ("10", "0.1"),
        ("1", "0.01"),
        ("0.1", "0.001"),
        ("0.00001", "0.0000001"),
        ("0.00000999", "0.00000001"),
    ] {
        assert_eq!(
            get_upbit_krw_tick_size(Decimal::from_str_exact(price).unwrap()),
            Decimal::from_str_exact(expected).unwrap()
        );
    }
}

#[test]
fn test_preview_valid_limit_bid() {
    let req = OrderPreviewRequest {
        price: Some(Decimal::new(95_000_000, 0)),
        volume: Some(Decimal::new(1, 2)), // 0.01 BTC
        current_krw_balance: Some(Decimal::new(2_000_000, 0)),
        ..base_request("KRW-BTC", "bid", "limit")
    };
    let preview = OrderPreview::build(req, Utc::now()).unwrap();
    assert_eq!(preview.status, "PREVIEW_VALIDATED");
    assert_eq!(preview.calculated_notional_krw, Decimal::new(950_000, 0));
    assert!(preview.balance_verified);
    assert!(preview.verify_digest().is_ok());
}

#[test]
fn test_preview_reject_under_min_notional() {
    let req = OrderPreviewRequest {
        price: Some(Decimal::new(95_000_000, 0)),
        volume: Some(Decimal::new(1, 5)), // 0.00001 BTC = 950 KRW < 5,000 KRW
        ..base_request("KRW-BTC", "bid", "limit")
    };
    assert!(OrderPreview::build(req, Utc::now()).is_err());
}

#[test]
fn test_preview_reject_disallowed_market() {
    let disallowed = OrderPreviewRequest {
        price: Some(Decimal::new(150, 0)),
        volume: Some(Decimal::new(100, 0)),
        ..base_request("USDT-BTC", "bid", "limit")
    };
    assert!(matches!(
        OrderPreview::build(disallowed, Utc::now()),
        Err(PreviewError::DisallowedMarket(_))
    ));

    let valid_altcoin = OrderPreviewRequest {
        price: Some(Decimal::new(150, 0)),
        volume: Some(Decimal::new(100, 0)),
        ..base_request("KRW-DOGE", "bid", "limit")
    };
    assert!(OrderPreview::build(valid_altcoin, Utc::now()).is_ok());
}

#[test]
fn test_preview_insufficient_krw() {
    let req = OrderPreviewRequest {
        price: Some(Decimal::new(3_500_000, 0)),
        volume: Some(Decimal::new(1, 0)), // 1 ETH = 3,500,000 KRW
        current_krw_balance: Some(Decimal::new(100_000, 0)), // only 100k
        ..base_request("KRW-ETH", "bid", "limit")
    };
    assert!(matches!(
        OrderPreview::build(req, Utc::now()),
        Err(PreviewError::InsufficientKrw { .. })
    ));
}

#[test]
fn test_preview_stop_distance_risk_sizing_derives_fee_inclusive_volume() {
    // Entry = 100,000,000 KRW, Stop = 99,000,000 KRW (1% = 100 bps stop distance).
    // Unit loss = (100M - 99M) + (100M + 99M) * 0.0005 = 1,099,500 KRW / BTC.
    // Max loss = 50,000 KRW -> 50,000 / 1,099,500 = 0.04547521 BTC (rounded down to 8 dp).
    let req = OrderPreviewRequest {
        price: Some(Decimal::new(100_000_000, 0)),
        current_krw_balance: Some(Decimal::new(10_000_000, 0)),
        stop_price: Some(Decimal::new(99_000_000, 0)),
        max_loss_krw: Some(Decimal::new(50_000, 0)),
        ..base_request("KRW-BTC", "bid", "limit")
    };
    let preview = OrderPreview::build(req, Utc::now()).unwrap();
    let expected_volume = Decimal::from_str_exact("0.04547521").unwrap();
    assert_eq!(preview.volume, Some(expected_volume));
    assert_eq!(
        preview.calculated_notional_krw,
        Decimal::from_str_exact("4547521.00000000").unwrap()
    );
    let realized_loss_if_stopped = expected_volume * Decimal::new(1_099_500, 0);
    assert!(realized_loss_if_stopped <= Decimal::new(50_000, 0));
    assert!(preview.verify_digest().is_ok());
}

#[test]
fn test_preview_stop_distance_rejects_tight_stop_and_excess_explicit_volume() {
    // 10 bps stop (< 15 bps minimum) must be rejected.
    let tight_stop = OrderPreviewRequest {
        price: Some(Decimal::new(100_000_000, 0)),
        stop_price: Some(Decimal::new(99_900_000, 0)),
        max_loss_krw: Some(Decimal::new(50_000, 0)),
        ..base_request("KRW-BTC", "bid", "limit")
    };
    assert!(matches!(
        OrderPreview::build(tight_stop, Utc::now()),
        Err(PreviewError::InvalidStopSizing(_))
    ));

    // Explicit volume exceeding risk-sized cap must be rejected.
    let excess_volume = OrderPreviewRequest {
        price: Some(Decimal::new(100_000_000, 0)),
        volume: Some(Decimal::new(1, 1)), // 0.1 BTC > 0.04547521 BTC cap
        stop_price: Some(Decimal::new(99_000_000, 0)),
        max_loss_krw: Some(Decimal::new(50_000, 0)),
        ..base_request("KRW-BTC", "bid", "limit")
    };
    assert!(matches!(
        OrderPreview::build(excess_volume, Utc::now()),
        Err(PreviewError::InvalidStopSizing(_))
    ));
}

#[test]
fn test_daytrader_rules_example_validates_against_policy_contract() {
    const FIXTURE_RAW: &str =
        include_str!("../../../tests/fixtures/policy-create-daytrader-rules.json");
    let docs_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/operator/examples/policy-create-daytrader-rules.json");
    if docs_path.exists() {
        let docs_raw = std::fs::read_to_string(&docs_path).unwrap();
        assert_eq!(
            docs_raw.trim(),
            FIXTURE_RAW.trim(),
            "docs/operator/examples/policy-create-daytrader-rules.json drifted from committed CI fixture"
        );
    }
    let write: backcraft_contracts::PolicyWrite = serde_json::from_str(FIXTURE_RAW).unwrap();
    match write {
        backcraft_contracts::PolicyWrite::Create { definition, .. } => {
            definition.validate().unwrap();
        }
        backcraft_contracts::PolicyWrite::Revise { .. }
        | backcraft_contracts::PolicyWrite::Sweep { .. }
        | backcraft_contracts::PolicyWrite::Preflight { .. }
        | backcraft_contracts::PolicyWrite::CompilePreview { .. } => {
            panic!("expected PolicyWrite::Create in policy-create-daytrader-rules.json");
        }
    }
}

fn sample_book_snapshot(
    provider_at: DateTime<Utc>,
    observed_at: DateTime<Utc>,
) -> Result<OrderbookSnapshot, Box<dyn std::error::Error>> {
    use backcraft_contracts::{MarketDataOrigin, OrderbookUnit, PriceKrw};

    let price = |raw: &str| -> Result<PriceKrw, backcraft_contracts::LabError> {
        PriceKrw::new(Decimal::from_str_exact(raw)?)
    };
    let qty = |raw: &str| -> Result<AssetQuantity, backcraft_contracts::LabError> {
        AssetQuantity::new(Decimal::from_str_exact(raw)?)
    };
    // Level 0: ask 100_050 (2), bid 99_950 (3) -> mid 100_000, spread 100 -> 10 bps.
    // Level 1: ask 100_150 (4), bid 99_850 (5)
    // Level 2: ask 100_300 (4), bid 99_700 (7)
    Ok(OrderbookSnapshot::build_validated(
        MarketId::krw_btc(),
        UtcTimestamp(provider_at),
        UtcTimestamp(observed_at),
        qty("10")?,
        qty("15")?,
        vec![
            OrderbookUnit {
                ask_price: price("100050")?,
                bid_price: price("99950")?,
                ask_size: qty("2")?,
                bid_size: qty("3")?,
            },
            OrderbookUnit {
                ask_price: price("100150")?,
                bid_price: price("99850")?,
                ask_size: qty("4")?,
                bid_size: qty("5")?,
            },
            OrderbookUnit {
                ask_price: price("100300")?,
                bid_price: price("99700")?,
                ask_size: qty("4")?,
                bid_size: qty("7")?,
            },
        ],
        MarketDataOrigin::SyntheticTestOnly,
    )?)
}

#[test]
fn test_preview_build_with_liquidity_computes_exact_vwap_and_tamper_checked_digest()
-> Result<(), Box<dyn std::error::Error>> {
    let (provider_at, observed_at, eval_at) = eval_timestamps()?;
    let book = sample_book_snapshot(provider_at, observed_at)?;

    // 1. Market buy ("bid", "price") of 400,400 KRW:
    //    2 @ 100,050 + 2 @ 100,150 -> VWAP = 100,100 KRW, slippage = 4.9975 bps, spread = 10 bps.
    let req_buy = OrderPreviewRequest {
        price: Some(Decimal::new(400_400, 0)),
        current_krw_balance: Some(Decimal::new(500_000, 0)),
        ..base_request("KRW-BTC", "bid", "price")
    };
    let ctx = OrderPreviewLiquidityContext {
        orderbook: Some(book.clone()),
        orderbook_source: Some(MicrostructureDataSource::RestSnapshot),
        guard: OrderbookLiquidityGuard {
            max_spread_bps: Some(15),
            max_estimated_slippage_bps: Some(10),
            max_orderbook_age_seconds: Some(10),
        },
        ..Default::default()
    };
    let buy_preview = OrderPreview::build_with_liquidity(req_buy, Some(ctx), eval_at)?;
    assert_eq!(
        buy_preview.orderbook_source,
        Some(MicrostructureDataSource::RestSnapshot)
    );
    assert_eq!(
        buy_preview.observed_spread_bps.map(QuoteAmount::get),
        Some(Decimal::new(10, 0))
    );
    let Some(est) = buy_preview.liquidity_estimate.as_ref() else {
        return Err("expected liquidity_estimate on buy preview".into());
    };
    assert_eq!(est.levels_consumed, 2);
    assert_eq!(
        est.estimated_vwap_krw
            .map(backcraft_contracts::PriceKrw::get),
        Some(Decimal::new(100_100, 0))
    );
    assert_eq!(
        est.estimated_slippage_vs_top_bps.map(QuoteAmount::get),
        Some(Decimal::from_str_exact("4.9975")?)
    );
    buy_preview.verify_digest()?;

    // JSON round-trip preserves verify_digest(), and tampering invalidates it.
    let roundtrip: OrderPreview = serde_json::from_str(&serde_json::to_string(&buy_preview)?)?;
    roundtrip.verify_digest()?;
    let mut tampered = roundtrip;
    tampered.observed_spread_bps = Some(QuoteAmount::new(Decimal::new(99, 0))?);
    assert!(matches!(
        tampered.verify_digest(),
        Err(PreviewError::DigestMismatch { .. })
    ));

    // 2. Limit buy ("bid", "limit") preserves limit notional (400,800) while recording VWAP.
    //    Prices >= 100,000 KRW require 100 KRW tick alignment.
    let limit_req = OrderPreviewRequest {
        price: Some(Decimal::new(100_200, 0)),
        volume: Some(Decimal::new(4, 0)),
        ..base_request("KRW-BTC", "bid", "limit")
    };
    let limit_preview = OrderPreview::build_with_liquidity(
        limit_req.clone(),
        Some(OrderPreviewLiquidityContext {
            orderbook: Some(book),
            orderbook_source: Some(MicrostructureDataSource::RealtimeWebsocket),
            guard: OrderbookLiquidityGuard::default(),
            ..Default::default()
        }),
        eval_at,
    )?;
    assert_eq!(
        limit_preview.calculated_notional_krw,
        Decimal::new(400_800, 0)
    );
    assert_eq!(
        limit_preview
            .liquidity_estimate
            .as_ref()
            .and_then(|e| e.estimated_vwap_krw)
            .map(backcraft_contracts::PriceKrw::get),
        Some(Decimal::new(100_100, 0))
    );
    limit_preview.verify_digest()?;

    // Inactive context with no orderbook yields identical digest to build().
    let plain = OrderPreview::build(limit_req.clone(), eval_at)?;
    let inactive_ctx = OrderPreview::build_with_liquidity(
        limit_req,
        Some(OrderPreviewLiquidityContext::default()),
        eval_at,
    )?;
    assert_eq!(plain.preview_digest, inactive_ctx.preview_digest);
    assert!(plain.liquidity_estimate.is_none());
    Ok(())
}

#[test]
fn test_preview_build_with_liquidity_market_sell_uses_depth_derived_notional()
-> Result<(), Box<dyn std::error::Error>> {
    let (provider_at, observed_at, eval_at) = eval_timestamps()?;
    let book = sample_book_snapshot(provider_at, observed_at)?;

    // Market sell ("ask", "market") uses exact orderbook notional (998,500 KRW) for fee & notional.
    let sell_req = OrderPreviewRequest {
        volume: Some(Decimal::new(10, 0)),
        current_coin_balance: Some(Decimal::new(10, 0)),
        ..base_request("KRW-BTC", "ask", "market")
    };
    let sell_preview = OrderPreview::build_with_liquidity(
        sell_req,
        Some(OrderPreviewLiquidityContext {
            orderbook: Some(book),
            orderbook_source: Some(MicrostructureDataSource::RestSnapshot),
            guard: OrderbookLiquidityGuard {
                max_spread_bps: Some(20),
                max_estimated_slippage_bps: Some(15),
                max_orderbook_age_seconds: Some(10),
            },
            ..Default::default()
        }),
        eval_at,
    )?;
    assert_eq!(
        sell_preview.calculated_notional_krw,
        Decimal::new(998_500, 0)
    );
    assert_eq!(
        sell_preview.estimated_fee_krw,
        Decimal::from_str_exact("499.25")?
    );
    assert!(sell_preview.balance_verified);
    sell_preview.verify_digest()?;
    Ok(())
}

#[test]
fn test_preview_build_with_liquidity_fails_closed_for_guard_bounds()
-> Result<(), Box<dyn std::error::Error>> {
    let (provider_at, observed_at, eval_at) = eval_timestamps()?;
    let book = sample_book_snapshot(provider_at, observed_at)?;

    let buy_req = OrderPreviewRequest {
        price: Some(Decimal::new(400_400, 0)),
        ..base_request("KRW-BTC", "bid", "price")
    };

    // 1. OrderbookUnavailable when guard is active but book is None.
    let unavailable = OrderPreview::build_with_liquidity(
        buy_req.clone(),
        Some(OrderPreviewLiquidityContext {
            orderbook: None,
            orderbook_source: None,
            guard: OrderbookLiquidityGuard {
                max_spread_bps: Some(15),
                ..Default::default()
            },
            ..Default::default()
        }),
        eval_at,
    );
    assert!(matches!(
        unavailable,
        Err(PreviewError::OrderbookLiquidityRejected {
            code: OrderbookGuardViolationCode::OrderbookUnavailable,
            ..
        })
    ));

    // 2. OrderbookSpreadExceeded (10 bps > 5 bps).
    let spread_err = OrderPreview::build_with_liquidity(
        buy_req.clone(),
        Some(OrderPreviewLiquidityContext {
            orderbook: Some(book.clone()),
            orderbook_source: Some(MicrostructureDataSource::RestSnapshot),
            guard: OrderbookLiquidityGuard {
                max_spread_bps: Some(5),
                ..Default::default()
            },
            ..Default::default()
        }),
        eval_at,
    );
    assert!(matches!(
        spread_err,
        Err(PreviewError::OrderbookLiquidityRejected {
            code: OrderbookGuardViolationCode::OrderbookSpreadExceeded,
            ..
        })
    ));

    // 3. OrderbookSlippageExceeded (4.9975 bps > 4 bps).
    let slippage_err = OrderPreview::build_with_liquidity(
        buy_req.clone(),
        Some(OrderPreviewLiquidityContext {
            orderbook: Some(book.clone()),
            orderbook_source: Some(MicrostructureDataSource::RestSnapshot),
            guard: OrderbookLiquidityGuard {
                max_estimated_slippage_bps: Some(4),
                ..Default::default()
            },
            ..Default::default()
        }),
        eval_at,
    );
    assert!(matches!(
        slippage_err,
        Err(PreviewError::OrderbookLiquidityRejected {
            code: OrderbookGuardViolationCode::OrderbookSlippageExceeded,
            ..
        })
    ));

    // 4. OrderbookStale (20s > 15s effective default age cap).
    let stale_eval = DateTime::parse_from_rfc3339("2026-12-15T09:00:20Z")?.with_timezone(&Utc);
    let stale_err = OrderPreview::build_with_liquidity(
        buy_req,
        Some(OrderPreviewLiquidityContext {
            orderbook: Some(book),
            orderbook_source: Some(MicrostructureDataSource::RealtimeWebsocket),
            guard: OrderbookLiquidityGuard {
                max_spread_bps: Some(25),
                ..Default::default()
            },
            ..Default::default()
        }),
        stale_eval,
    );
    assert!(matches!(
        stale_err,
        Err(PreviewError::OrderbookLiquidityRejected {
            code: OrderbookGuardViolationCode::OrderbookStale,
            ..
        })
    ));
    Ok(())
}

#[test]
fn test_preview_build_with_liquidity_fails_closed_for_depth_min_notional_and_market_mismatch()
-> Result<(), Box<dyn std::error::Error>> {
    let (provider_at, observed_at, eval_at) = eval_timestamps()?;
    let book = sample_book_snapshot(provider_at, observed_at)?;

    // 1. InsufficientOrderbookDepth (5,000,000 KRW exceeds total ask depth).
    let deep_req = OrderPreviewRequest {
        price: Some(Decimal::new(5_000_000, 0)),
        ..base_request("KRW-BTC", "bid", "price")
    };
    let depth_err = OrderPreview::build_with_liquidity(
        deep_req,
        Some(OrderPreviewLiquidityContext {
            orderbook: Some(book.clone()),
            orderbook_source: Some(MicrostructureDataSource::RestSnapshot),
            guard: OrderbookLiquidityGuard::default(),
            ..Default::default()
        }),
        eval_at,
    );
    assert!(matches!(
        depth_err,
        Err(PreviewError::OrderbookLiquidityRejected {
            code: OrderbookGuardViolationCode::InsufficientOrderbookDepth,
            ..
        })
    ));

    // 2. Market sell below 5,000 KRW detected via live orderbook bid depth:
    //    0.04 base * 99,950 best bid = 3,998 KRW < 5,000 KRW minimum notional.
    let tiny_sell = OrderPreviewRequest {
        volume: Some(Decimal::from_str_exact("0.04")?),
        ..base_request("KRW-BTC", "ask", "market")
    };
    let min_notional_err = OrderPreview::build_with_liquidity(
        tiny_sell,
        Some(OrderPreviewLiquidityContext {
            orderbook: Some(book.clone()),
            orderbook_source: Some(MicrostructureDataSource::RestSnapshot),
            guard: OrderbookLiquidityGuard::default(),
            ..Default::default()
        }),
        eval_at,
    );
    assert!(matches!(
        min_notional_err,
        Err(PreviewError::UnderMinimumNotional { notional_krw, .. })
            if notional_krw == Decimal::new(3_998, 0)
    ));

    // 3. Mismatched orderbook market rejected fail-closed.
    let eth_req = OrderPreviewRequest {
        price: Some(Decimal::new(10_000, 0)),
        ..base_request("KRW-ETH", "bid", "price")
    };
    let market_mismatch = OrderPreview::build_with_liquidity(
        eth_req,
        Some(OrderPreviewLiquidityContext {
            orderbook: Some(book),
            orderbook_source: Some(MicrostructureDataSource::RestSnapshot),
            guard: OrderbookLiquidityGuard::default(),
            ..Default::default()
        }),
        eval_at,
    );
    assert!(matches!(
        market_mismatch,
        Err(PreviewError::OrderbookLiquidityRejected {
            code: OrderbookGuardViolationCode::OrderbookInvalidOrCrossed,
            ..
        })
    ));
    Ok(())
}

#[test]
fn test_preview_authoritative_instrument_tick_size_validation()
-> Result<(), Box<dyn std::error::Error>> {
    let (_, _, eval_at) = eval_timestamps()?;
    let special_tick = PriceKrw::new(Decimal::from_str_exact("0.5")?)?;

    // 100.5 is invalid under generic table (>=100 -> tick 1), but valid with instrument_tick_size=0.5.
    let limit_req = OrderPreviewRequest {
        price: Some(Decimal::from_str_exact("100.5")?),
        volume: Some(Decimal::new(100, 0)),
        stop_price: Some(Decimal::from_str_exact("95.5")?),
        max_loss_krw: Some(Decimal::new(1_000, 0)),
        ..base_request("KRW-SOL", "bid", "limit")
    };
    assert!(matches!(
        OrderPreview::build(limit_req.clone(), eval_at),
        Err(PreviewError::InvalidTickSize { .. })
    ));
    let ok_preview = OrderPreview::build_with_liquidity(
        limit_req,
        Some(OrderPreviewLiquidityContext {
            instrument_tick_size: Some(special_tick),
            investment_warning: Some(false),
            ..Default::default()
        }),
        eval_at,
    )?;
    assert_eq!(ok_preview.effective_tick_size_krw, Some(special_tick));
    assert_eq!(ok_preview.investment_warning, Some(false));
    ok_preview.verify_digest()?;

    // Tampering with effective_tick_size_krw or investment_warning invalidates digest.
    let mut tampered_tick = ok_preview;
    tampered_tick.effective_tick_size_krw = Some(PriceKrw::new(Decimal::ONE)?);
    assert!(matches!(
        tampered_tick.verify_digest(),
        Err(PreviewError::DigestMismatch { .. })
    ));

    // Coarser instrument_tick_size=10 rejects 105 even though generic table=1 would accept 105.
    let coarse_tick = PriceKrw::new(Decimal::new(10, 0))?;
    let coarse_req = OrderPreviewRequest {
        price: Some(Decimal::new(105, 0)),
        volume: Some(Decimal::new(100, 0)),
        ..base_request("KRW-DOGE", "bid", "limit")
    };
    assert!(matches!(
        OrderPreview::build_with_liquidity(
            coarse_req,
            Some(OrderPreviewLiquidityContext {
                instrument_tick_size: Some(coarse_tick),
                ..Default::default()
            }),
            eval_at
        ),
        Err(PreviewError::InvalidTickSize { price, tick_size })
            if price == Decimal::new(105, 0) && tick_size == Decimal::new(10, 0)
    ));
    Ok(())
}

#[test]
fn test_preview_investment_warning_blocks_bid_but_allows_ask()
-> Result<(), Box<dyn std::error::Error>> {
    let (_, _, eval_at) = eval_timestamps()?;
    let warning_bid = OrderPreviewRequest {
        price: Some(Decimal::new(10_000, 0)),
        ..base_request("KRW-PEPE", "bid", "price")
    };
    assert!(matches!(
        OrderPreview::build_with_liquidity(
            warning_bid.clone(),
            Some(OrderPreviewLiquidityContext {
                investment_warning: Some(true),
                allow_investment_warning: false,
                ..Default::default()
            }),
            eval_at,
        ),
        Err(PreviewError::InvestmentWarningMarketBlocked { ref market }) if market == "KRW-PEPE"
    ));
    let allowed_bid = OrderPreview::build_with_liquidity(
        warning_bid,
        Some(OrderPreviewLiquidityContext {
            investment_warning: Some(true),
            allow_investment_warning: true,
            ..Default::default()
        }),
        eval_at,
    )?;
    assert_eq!(allowed_bid.investment_warning, Some(true));
    allowed_bid.verify_digest()?;

    let warning_sell = OrderPreviewRequest {
        volume: Some(Decimal::new(100_000, 0)),
        ..base_request("KRW-PEPE", "ask", "market")
    };
    let sell_preview = OrderPreview::build_with_liquidity(
        warning_sell,
        Some(OrderPreviewLiquidityContext {
            investment_warning: Some(true),
            allow_investment_warning: false,
            ..Default::default()
        }),
        eval_at,
    )?;
    assert_eq!(sell_preview.investment_warning, Some(true));
    sell_preview.verify_digest()?;
    Ok(())
}
