//! A latency that is not a whole number of execution bars is rounded up; the
//! plan response says so, and the stored plan warnings never change.

use super::{base_plan_warnings, latency_rounding_warning, sample_spec};
use backcraft_contracts::CandleInterval;

fn rounding(execution_resolution: CandleInterval, latency_ms: u64) -> Option<String> {
    let mut spec = sample_spec(None);
    spec.execution_resolution = execution_resolution;
    spec.latency_ms = latency_ms;
    latency_rounding_warning(&spec)
}

#[test]
fn sub_bar_latency_is_reported_as_a_lower_bound_in_whole_bars() {
    assert_eq!(
        rounding(CandleInterval::D1, 60_000).as_deref(),
        Some(
            "LATENCY_ROUNDED_UP: requested latency_ms 60000 is not a whole number of \
             execution bars (86400000 ms each); strategy orders are delayed at least 86400000 ms: \
             no strategy order can fill before the execution bar that opens 1 bar(s) after its \
             decision; protective exits fill at their trigger and are not delayed"
        )
    );
    assert_eq!(
        rounding(CandleInterval::H1, 5_400_000).as_deref(),
        Some(
            "LATENCY_ROUNDED_UP: requested latency_ms 5400000 is not a whole number of \
             execution bars (3600000 ms each); strategy orders are delayed at least 7200000 ms: \
             no strategy order can fill before the execution bar that opens 2 bar(s) after its \
             decision; protective exits fill at their trigger and are not delayed"
        )
    );
}

#[test]
fn whole_bar_or_zero_latency_is_not_rounded_and_stored_warnings_never_mention_latency() {
    assert_eq!(rounding(CandleInterval::H1, 3_600_000), None);
    assert_eq!(rounding(CandleInterval::D1, 0), None);
    let mut spec = sample_spec(None);
    spec.execution_resolution = CandleInterval::D1;
    spec.latency_ms = 60_000;
    assert!(
        base_plan_warnings(&spec)
            .iter()
            .all(|warning| !warning.contains("latency_ms"))
    );
}
