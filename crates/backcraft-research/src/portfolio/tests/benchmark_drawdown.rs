//! Benchmark drawdown is the largest peak-to-later-trough loss of the held
//! value at the run's own mark times inside the plan window, never a peak
//! taken from bars outside it, a peak-to-terminal ratio, or an instant the
//! run's own drawdown never samples.

use super::{FLAT_PRICES, dataset, decimal, plan, portfolio_spec, run, time};
use backcraft_contracts::{
    ArbitrationPolicy, BenchmarkDrawdownMethod, BenchmarkKind, BenchmarkResult, CandleInterval,
    MarketId, UtcRange,
};
use backcraft_engine::engine::test_support::always_long_policy;
use rust_decimal::Decimal;

fn drawdown(benchmarks: &[BenchmarkResult], kind: BenchmarkKind, code: Option<&str>) -> Decimal {
    let benchmark = benchmarks
        .iter()
        .find(|benchmark| {
            benchmark.kind == kind
                && benchmark.market.as_ref().map(MarketId::code).as_deref() == code
        })
        .expect("benchmark present");
    assert_eq!(
        benchmark.drawdown_method,
        Some(BenchmarkDrawdownMethod::HeldValueAtStrategyMarks)
    );
    benchmark.max_drawdown.get()
}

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
    let plan = plan(&["KRW-BTC", "KRW-XRP"], always_long_policy("bench-bh"));
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "0.5"), ("KRW-XRP", "0.5")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let datasets = [btc, xrp];
    let ledger = run(&plan, &datasets, &spec);
    let benchmarks =
        super::portfolio_benchmarks(&plan, &datasets, &spec, &ledger).expect("benchmarks");
    assert_eq!(
        drawdown(&benchmarks, BenchmarkKind::BuyAndHold, Some("KRW-BTC")),
        decimal("0.5")
    );
    assert_eq!(
        drawdown(&benchmarks, BenchmarkKind::BuyAndHold, Some("KRW-XRP")),
        Decimal::ZERO
    );
    // Half in each: 150000 + 1500 * close falls from 330000 to 240000.
    assert_eq!(
        drawdown(&benchmarks, BenchmarkKind::StaticAllocation, None),
        decimal("90000") / decimal("330000")
    );
}

#[test]
fn benchmark_and_run_drawdowns_sample_the_same_decision_instants() {
    // h4 decisions over h1 execution, window 04:00..12:00. The run marks at
    // the h4 decision closes 04:00 and 08:00 and at the 12:00 terminal. BTC
    // dips to 50 at the 06:00 h1 close, an instant the run never marks, and
    // closes 100 at 08:00 and 90 at 12:00.
    let btc = dataset(
        "KRW-BTC",
        &[
            "100", "100", "100", "100", "100", "50", "100", "100", "100", "100", "100", "90",
        ],
    );
    let mut plan = plan(&["KRW-BTC"], always_long_policy("bench-bh"));
    plan.spec.range =
        UtcRange::new(time("2025-01-01T04:00:00Z"), time("2025-01-01T12:00:00Z")).expect("range");
    plan.spec.decision_interval = CandleInterval::H4;
    let spec = portfolio_spec(
        "300000",
        &[("KRW-BTC", "1")],
        "1",
        "0",
        "0",
        ArbitrationPolicy::Priority,
    );
    let datasets = [btc];
    let ledger = run(&plan, &datasets, &spec);
    let mark_times: Vec<_> = ledger.marks.iter().map(|mark| mark.time).collect();
    assert_eq!(
        mark_times,
        vec![
            time("2025-01-01T04:00:00Z"),
            time("2025-01-01T08:00:00Z"),
            time("2025-01-01T12:00:00Z"),
        ]
    );
    let benchmarks =
        super::portfolio_benchmarks(&plan, &datasets, &spec, &ledger).expect("benchmarks");
    // Held value at those instants: 300000, 300000, 270000 -> 0.1, not the
    // 0.5 an h1 path through the 06:00 dip would report.
    assert_eq!(
        drawdown(&benchmarks, BenchmarkKind::BuyAndHold, Some("KRW-BTC")),
        decimal("0.1")
    );
    // The run's own drawdown is the deepest drawdown among those same marks.
    let deepest_mark = ledger
        .marks
        .iter()
        .map(|mark| mark.drawdown.get())
        .max()
        .expect("marks");
    assert_eq!(ledger.totals.max_drawdown.get(), deepest_mark);
}
