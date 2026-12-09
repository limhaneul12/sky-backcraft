//! Benchmark drawdown is the largest peak-to-later-trough loss of the held
//! position's close path inside the plan window, never a peak taken from
//! bars outside it or a peak-to-terminal ratio.

use super::{FLAT_PRICES, dataset, decimal, plan, portfolio_spec};
use crate::contracts::{ArbitrationPolicy, BenchmarkKind, MarketId, StrategySpec};
use rust_decimal::Decimal;

#[test]
fn benchmark_drawdown_follows_the_window_close_path() {
    // Window 02:00..10:00 holds bars 2..=9. Bar 0 is a warm-up bar outside
    // it. Inside, the close path 100 120 60 90 80 100 110 100 has its largest
    // fall from 120 to 60 (0.5) and then recovers to the start price.
    let btc = dataset(
        "KRW-BTC",
        &[
            "500", "100", "100", "120", "60", "90", "80", "100", "110", "100",
        ],
    );
    let xrp = dataset("KRW-XRP", &FLAT_PRICES);
    let plan = plan(&["KRW-BTC", "KRW-XRP"], StrategySpec::BuyAndHold);
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "0.5"), ("KRW-XRP", "0.5")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let benchmarks = super::portfolio_benchmarks(&plan, &[btc, xrp], &spec).expect("benchmarks");
    let drawdown = |kind: BenchmarkKind, code: Option<&str>| {
        benchmarks
            .iter()
            .find(|benchmark| {
                benchmark.kind == kind
                    && benchmark.market.as_ref().map(MarketId::code).as_deref() == code
            })
            .expect("benchmark present")
            .max_drawdown
            .get()
    };
    assert_eq!(
        drawdown(BenchmarkKind::BuyAndHold, Some("KRW-BTC")),
        decimal("0.5")
    );
    assert_eq!(
        drawdown(BenchmarkKind::BuyAndHold, Some("KRW-XRP")),
        Decimal::ZERO
    );
    // Half in each: 150000 + 1500 * close falls from 330000 to 240000.
    assert_eq!(
        drawdown(BenchmarkKind::StaticAllocation, None),
        decimal("90000") / decimal("330000")
    );
}
