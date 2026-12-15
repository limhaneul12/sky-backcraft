use super::*;
use std::str::FromStr;

fn dec(text: &str) -> Result<Decimal, LabError> {
    Ok(Decimal::from_str(text)?)
}

fn price(text: &str) -> Result<PriceKrw, LabError> {
    PriceKrw::new(dec(text)?)
}

fn qty(text: &str) -> Result<AssetQuantity, LabError> {
    AssetQuantity::new(dec(text)?)
}

fn quote(text: &str) -> Result<QuoteAmount, LabError> {
    QuoteAmount::new(dec(text)?)
}

fn signed(text: &str) -> Result<SignedAmount, LabError> {
    SignedAmount::new(dec(text)?)
}

fn ts(rfc3339: &str) -> Result<UtcTimestamp, LabError> {
    UtcTimestamp::parse_rfc3339(rfc3339)
}

fn sample_orderbook() -> Result<OrderbookSnapshot, LabError> {
    // Level 0: ask 100_050 (size 2), bid 99_950 (size 3)
    //   mid = (100_050 + 99_950) / 2 = 100_000
    //   spread = 100 KRW -> spread_bps = (100 * 10_000 / 100_000) = 10.0000 bps
    // Level 1: ask 100_150 (size 4), bid 99_850 (size 5)
    // Level 2: ask 100_300 (size 4), bid 99_700 (size 7)
    // total_ask_size = 10, total_bid_size = 15
    // imbalance_ratio = (15 - 10) / (15 + 10) = 5 / 25 = 0.2
    OrderbookSnapshot::build_validated(
        MarketId::krw_btc(),
        ts("2026-12-15T09:00:00Z")?,
        ts("2026-12-15T09:00:01Z")?,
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
    )
}

#[test]
fn orderbook_derived_metrics_truncation_and_json_roundtrip() -> Result<(), LabError> {
    let book = sample_orderbook()?;
    assert_eq!(book.best_ask_price.get(), dec("100050")?);
    assert_eq!(book.best_bid_price.get(), dec("99950")?);
    assert_eq!(book.mid_price_krw.get(), dec("100000")?);
    assert_eq!(book.spread_krw.get(), dec("100")?);
    // 100 bps = 1% = 0.01; 10 bps = 0.1% = 0.001 = 100 / 100_000.
    assert_eq!(book.spread_bps.get(), dec("10")?);
    assert_eq!(book.imbalance_ratio, Some(signed("0.2")?));

    // Truncated book keeps top-of-book metrics and original totals.
    let truncated = book.truncated(1);
    assert_eq!(truncated.units.len(), 1);
    assert_eq!(truncated.total_ask_size, book.total_ask_size);
    assert_eq!(truncated.total_bid_size, book.total_bid_size);
    assert_eq!(truncated.spread_bps, book.spread_bps);
    truncated.validate()?;

    // JSON round-trip preserves exact decimal strings and validates on decode.
    let encoded = serde_json::to_string(&book)?;
    let decoded: OrderbookSnapshot = serde_json::from_str(&encoded)?;
    assert_eq!(decoded, book);

    // Zero total_ask + total_bid yields imbalance_ratio: None (never 0 or NaN).
    let zero_totals = OrderbookSnapshot::build_validated(
        MarketId::krw_btc(),
        ts("2026-12-15T09:00:00Z")?,
        ts("2026-12-15T09:00:01Z")?,
        qty("0")?,
        qty("0")?,
        vec![OrderbookUnit {
            ask_price: price("100050")?,
            bid_price: price("99950")?,
            ask_size: qty("0")?,
            bid_size: qty("0")?,
        }],
        MarketDataOrigin::SyntheticTestOnly,
    )?;
    assert_eq!(zero_totals.imbalance_ratio, None);
    Ok(())
}

fn unit(ask: &str, bid: &str) -> Result<OrderbookUnit, LabError> {
    Ok(OrderbookUnit {
        ask_price: price(ask)?,
        bid_price: price(bid)?,
        ask_size: qty("1")?,
        bid_size: qty("1")?,
    })
}

fn build_units_only(units: Vec<OrderbookUnit>) -> Result<OrderbookSnapshot, LabError> {
    let now = ts("2026-12-15T09:00:00Z")?;
    OrderbookSnapshot::build_validated(
        MarketId::krw_btc(),
        now,
        now,
        qty("1")?,
        qty("1")?,
        units,
        MarketDataOrigin::SyntheticTestOnly,
    )
}

#[test]
fn orderbook_rejects_empty_oversized_crossed_and_non_monotonic_books() -> Result<(), LabError> {
    // Empty, locked (ask == bid), crossed (ask < bid), non-increasing ask, non-decreasing bid.
    assert!(build_units_only(vec![]).is_err());
    assert!(build_units_only(vec![unit("100000", "100000")?]).is_err());
    assert!(build_units_only(vec![unit("99900", "100000")?]).is_err());
    assert!(build_units_only(vec![unit("100100", "99900")?, unit("100100", "99800")?]).is_err());
    assert!(build_units_only(vec![unit("100100", "99900")?, unit("100200", "99950")?]).is_err());

    // > 30 units rejected.
    let mut oversized = Vec::with_capacity(31);
    for level in 0_i64..31 {
        oversized.push(OrderbookUnit {
            ask_price: PriceKrw::new(Decimal::from(100_100 + level * 100))?,
            bid_price: PriceKrw::new(Decimal::from(99_900 - level * 100))?,
            ask_size: qty("1")?,
            bid_size: qty("1")?,
        });
    }
    assert!(build_units_only(oversized).is_err());

    // Corrupt deserialization payload with crossed book is rejected fail-closed.
    let mut crossed_json = serde_json::to_value(sample_orderbook()?)?;
    crossed_json["units"][0]["ask_price"] = serde_json::json!("99900");
    assert!(serde_json::from_value::<OrderbookSnapshot>(crossed_json).is_err());
    Ok(())
}

#[test]
fn vwap_buy_quote_budget_and_sell_base_volume_match_hand_computation() -> Result<(), LabError> {
    let book = sample_orderbook()?;

    // Multi-level BuyQuoteBudget:
    //   Level 0 ask: 100_050 * 2 = 200_100 KRW (2.0 base)
    //   Level 1 ask: 100_150 * 2 = 200_300 KRW (2.0 base out of 4.0 available)
    //   Total budget = 400_400 KRW -> filled_base = 4.0
    //   VWAP = 400_400 / 4 = 100_100 KRW
    //   slippage_vs_top_bps = (100_100 - 100_050) * 10_000 / 100_050
    //                       = 500_000 / 100_050 = 4.9975012... -> 4.9975 bps
    //   effective_cost_vs_mid_bps = (100_100 - 100_000) * 10_000 / 100_000
    //                             = 1_000_000 / 100_000 = 10.0000 bps
    let buy_est = estimate_orderbook_execution(
        &book,
        OrderbookExecutionTarget::BuyQuoteBudget {
            budget_krw: quote("400400")?,
        },
    )?;
    assert_eq!(buy_est.side, TradeSide::Bid);
    assert!(buy_est.fully_fillable);
    assert_eq!(buy_est.levels_consumed, 2);
    assert_eq!(buy_est.filled_quote_krw.get(), dec("400400")?);
    assert_eq!(buy_est.filled_base_volume.get(), dec("4")?);
    assert_eq!(buy_est.unfilled_quote_krw.get(), Decimal::ZERO);
    assert_eq!(buy_est.unfilled_base_volume.get(), Decimal::ZERO);
    assert_eq!(buy_est.reference_top_price_krw.get(), dec("100050")?);
    assert_eq!(buy_est.estimated_vwap_krw, Some(price("100100")?));
    assert_eq!(buy_est.worst_price_krw, Some(price("100150")?));
    assert_eq!(
        buy_est.estimated_slippage_vs_top_bps,
        Some(quote("4.9975")?)
    );
    assert_eq!(
        buy_est.estimated_effective_cost_vs_mid_bps,
        Some(quote("10")?)
    );

    // Multi-level SellBaseVolume:
    //   Request 10 base:
    //   Level 0 bid: 3 @ 99_950 = 299_850
    //   Level 1 bid: 5 @ 99_850 = 499_250
    //   Level 2 bid: 2 @ 99_700 = 199_400
    //   Total quote = 998_500 KRW -> VWAP = 99_850 KRW
    //   slippage_vs_top_bps = |99_850 - 99_950| * 10_000 / 99_950
    //                       = 1_000_000 / 99_950 = 10.0050025... -> 10.0050 bps
    //   effective_cost_vs_mid_bps = |99_850 - 100_000| * 10_000 / 100_000
    //                             = 1_500_000 / 100_000 = 15.0000 bps
    let sell_est = estimate_orderbook_execution(
        &book,
        OrderbookExecutionTarget::SellBaseVolume { volume: qty("10")? },
    )?;
    assert_eq!(sell_est.side, TradeSide::Ask);
    assert!(sell_est.fully_fillable);
    assert_eq!(sell_est.levels_consumed, 3);
    assert_eq!(sell_est.filled_quote_krw.get(), dec("998500")?);
    assert_eq!(sell_est.filled_base_volume.get(), dec("10")?);
    assert_eq!(sell_est.unfilled_base_volume.get(), Decimal::ZERO);
    assert_eq!(sell_est.reference_top_price_krw.get(), dec("99950")?);
    assert_eq!(sell_est.estimated_vwap_krw, Some(price("99850")?));
    assert_eq!(sell_est.worst_price_krw, Some(price("99700")?));
    assert_eq!(
        sell_est.estimated_slippage_vs_top_bps,
        Some(quote("10.005")?)
    );
    assert_eq!(
        sell_est.estimated_effective_cost_vs_mid_bps,
        Some(quote("15")?)
    );

    // Partial fill when depth is insufficient:
    // Total bid depth is 3 + 5 + 7 = 15; requesting 20 leaves 5 unfilled.
    let partial = estimate_orderbook_execution(
        &book,
        OrderbookExecutionTarget::SellBaseVolume { volume: qty("20")? },
    )?;
    assert!(!partial.fully_fillable);
    assert_eq!(partial.filled_base_volume.get(), dec("15")?);
    assert_eq!(partial.unfilled_base_volume.get(), dec("5")?);
    Ok(())
}

#[test]
fn liquidity_guard_fails_closed_for_every_violation_code() -> Result<(), LabError> {
    let book = sample_orderbook()?;
    let fresh_eval = ts("2026-12-15T09:00:10Z")?; // 10s after provider_at (<= 15s default)
    let target = OrderbookExecutionTarget::BuyQuoteBudget {
        budget_krw: quote("400400")?,
    };
    let passing_guard = OrderbookLiquidityGuard {
        max_spread_bps: Some(15),
        max_estimated_slippage_bps: Some(10),
        max_orderbook_age_seconds: None, // defaults to 15s
    };
    assert_eq!(
        passing_guard.effective_max_orderbook_age_seconds(),
        Some(15)
    );
    assert!(
        evaluate_orderbook_liquidity_guard(Some(&book), target, &passing_guard, fresh_eval).is_ok()
    );

    // 1. OrderbookUnavailable
    assert_eq!(
        evaluate_orderbook_liquidity_guard(None, target, &passing_guard, fresh_eval)
            .err()
            .map(|failure| failure.code),
        Some(OrderbookGuardViolationCode::OrderbookUnavailable)
    );

    // 2. OrderbookStale (16s > 15s default max age)
    let stale_eval = ts("2026-12-15T09:00:16Z")?;
    let Some(stale_failure) =
        evaluate_orderbook_liquidity_guard(Some(&book), target, &passing_guard, stale_eval).err()
    else {
        return Err(LabError::Internal("expected stale failure".into()));
    };
    assert_eq!(
        stale_failure.code,
        OrderbookGuardViolationCode::OrderbookStale
    );
    assert_eq!(stale_failure.orderbook_age_seconds, Some(16));

    // 3. OrderbookInvalidOrCrossed (mutated crossed book)
    let mut crossed = book.clone();
    crossed.units[0].ask_price = price("99900")?;
    assert_eq!(
        evaluate_orderbook_liquidity_guard(Some(&crossed), target, &passing_guard, fresh_eval)
            .err()
            .map(|failure| failure.code),
        Some(OrderbookGuardViolationCode::OrderbookInvalidOrCrossed)
    );

    // 4. OrderbookSpreadExceeded (spread 10 bps > cap 5 bps)
    let tight_spread = OrderbookLiquidityGuard {
        max_spread_bps: Some(5),
        max_estimated_slippage_bps: None,
        max_orderbook_age_seconds: Some(30),
    };
    assert_eq!(
        evaluate_orderbook_liquidity_guard(Some(&book), target, &tight_spread, fresh_eval)
            .err()
            .map(|failure| failure.code),
        Some(OrderbookGuardViolationCode::OrderbookSpreadExceeded)
    );

    // 5. InsufficientOrderbookDepth
    let huge_target = OrderbookExecutionTarget::BuyQuoteBudget {
        budget_krw: quote("5000000")?,
    };
    assert_eq!(
        evaluate_orderbook_liquidity_guard(Some(&book), huge_target, &passing_guard, fresh_eval)
            .err()
            .map(|failure| failure.code),
        Some(OrderbookGuardViolationCode::InsufficientOrderbookDepth)
    );

    // 6. OrderbookSlippageExceeded (slippage 4.9975 bps > cap 4 bps)
    let tight_slip = OrderbookLiquidityGuard {
        max_spread_bps: Some(20),
        max_estimated_slippage_bps: Some(4),
        max_orderbook_age_seconds: Some(30),
    };
    assert_eq!(
        evaluate_orderbook_liquidity_guard(Some(&book), target, &tight_slip, fresh_eval)
            .err()
            .map(|failure| failure.code),
        Some(OrderbookGuardViolationCode::OrderbookSlippageExceeded)
    );
    Ok(())
}

#[test]
fn trade_tape_summary_handles_zero_sell_volume_without_coercion() -> Result<(), LabError> {
    let make_tick =
        |seq: u64, at: &str, px: &str, vol: &str, side: TradeSide| -> Result<TradeTick, LabError> {
            let trade_price = price(px)?;
            let trade_volume = qty(vol)?;
            let prev = price("100000")?;
            Ok(TradeTick {
                market: MarketId::krw_btc(),
                sequential_id: seq,
                trade_at_utc: ts(at)?,
                observed_at_utc: ts(at)?,
                trade_price,
                trade_volume,
                notional_krw: compute_trade_notional_krw(trade_price, trade_volume)?,
                ask_bid: side,
                change: TradeChange::from_prices(trade_price, prev),
                change_price: signed("0")?,
                prev_closing_price: prev,
                best_ask_price: None,
                best_bid_price: None,
                origin: MarketDataOrigin::SyntheticTestOnly,
            })
        };

    // Buy-only tape: sell_volume == 0 -> trade_intensity_pct MUST be None (not 0 / Infinity).
    let buy_only = vec![
        make_tick(2, "2026-12-15T09:00:05Z", "100100", "1.5", TradeSide::Bid)?,
        make_tick(1, "2026-12-15T09:00:01Z", "100000", "0.5", TradeSide::Bid)?,
    ];
    let summary_buy_only = TradeTapeSummary::from_ticks(&buy_only)?;
    assert_eq!(summary_buy_only.tick_count, 2);
    assert_eq!(summary_buy_only.buy_tick_count, 2);
    assert_eq!(summary_buy_only.sell_tick_count, 0);
    assert_eq!(summary_buy_only.buy_volume.get(), dec("2.0")?);
    assert_eq!(summary_buy_only.sell_volume.get(), Decimal::ZERO);
    assert_eq!(summary_buy_only.net_buy_volume.get(), dec("2.0")?);
    assert_eq!(summary_buy_only.trade_intensity_pct, None);
    assert_eq!(summary_buy_only.buy_volume_ratio, Some(quote("1")?));
    assert_eq!(
        summary_buy_only.window_start_utc,
        Some(ts("2026-12-15T09:00:01Z")?)
    );
    assert_eq!(
        summary_buy_only.window_end_utc,
        Some(ts("2026-12-15T09:00:05Z")?)
    );

    // Balanced/mixed tape: buy_volume = 3, sell_volume = 2 -> intensity = 150.00%, buy_ratio = 0.6.
    let mixed = vec![
        make_tick(3, "2026-12-15T09:00:10Z", "100200", "3", TradeSide::Bid)?,
        make_tick(2, "2026-12-15T09:00:08Z", "100000", "2", TradeSide::Ask)?,
    ];
    let summary_mixed = TradeTapeSummary::from_ticks(&mixed)?;
    assert_eq!(summary_mixed.buy_notional_krw.get(), dec("300600")?);
    assert_eq!(summary_mixed.sell_notional_krw.get(), dec("200000")?);
    assert_eq!(summary_mixed.net_buy_volume.get(), dec("1")?);
    assert_eq!(summary_mixed.trade_intensity_pct, Some(quote("150")?));
    assert_eq!(summary_mixed.buy_volume_ratio, Some(quote("0.6")?));

    // Empty tape yields None ratios and None timestamps.
    let empty = TradeTapeSummary::from_ticks(&[])?;
    assert_eq!(empty.tick_count, 0);
    assert_eq!(empty.trade_intensity_pct, None);
    assert_eq!(empty.buy_volume_ratio, None);
    assert_eq!(empty.window_start_utc, None);
    assert_eq!(empty.window_end_utc, None);
    Ok(())
}

#[test]
fn query_defaults_validation_and_schema_generation() -> Result<(), LabError> {
    let query: MarketMicrostructureQuery = serde_json::from_str("{}")?;
    assert_eq!(query.market.code(), "KRW-BTC");
    assert_eq!(query.source, MicrostructureSourcePreference::RealtimeOrRest);
    assert_eq!(query.orderbook_levels, 15);
    assert_eq!(query.trade_limit, 50);
    query.validate()?;
    assert_eq!(query.execution_target()?, None);

    // Reject ASK with KRW notional and mutually exclusive quote+volume.
    let invalid_ask_notional = MarketMicrostructureQuery {
        estimate_side: Some(TradeSide::Ask),
        estimate_notional_krw: Some(quote("100000")?),
        ..MarketMicrostructureQuery::default()
    };
    assert!(invalid_ask_notional.validate().is_err());

    let invalid_both = MarketMicrostructureQuery {
        estimate_side: Some(TradeSide::Bid),
        estimate_notional_krw: Some(quote("100000")?),
        estimate_volume: Some(qty("1")?),
        ..MarketMicrostructureQuery::default()
    };
    assert!(invalid_both.validate().is_err());

    // Verify JSON schemas generate cleanly without panics.
    let _query_schema = schemars::schema_for!(MarketMicrostructureQuery);
    let _snapshot_schema = schemars::schema_for!(MarketMicrostructureSnapshot);
    Ok(())
}
