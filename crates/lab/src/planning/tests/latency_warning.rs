//! Requested latency executes on whole execution bars; the plan says so.

use super::{base_plan_warnings, sample_spec};
use crate::contracts::CandleInterval;

fn latency_notes(execution_resolution: CandleInterval, latency_ms: u64) -> Vec<String> {
    let mut spec = sample_spec(None);
    spec.execution_resolution = execution_resolution;
    spec.latency_ms = latency_ms;
    base_plan_warnings(&spec)
        .into_iter()
        .filter(|warning| warning.contains("latency_ms"))
        .collect()
}

#[test]
fn sub_bar_latency_on_daily_bars_warns_that_it_waits_one_whole_bar() {
    assert_eq!(
        latency_notes(CandleInterval::D1, 60_000),
        vec![
            "LATENCY_ROUNDED_UP: latency_ms 60000 is not a whole number of execution bars \
             (86400000 ms each); every order fills at the execution open 1 bar(s) \
             (86400000 ms) after its decision, never inside a bar"
                .to_owned()
        ]
    );
    assert_eq!(
        latency_notes(CandleInterval::H1, 5_400_000),
        vec![
            "LATENCY_ROUNDED_UP: latency_ms 5400000 is not a whole number of execution bars \
             (3600000 ms each); every order fills at the execution open 2 bar(s) \
             (7200000 ms) after its decision, never inside a bar"
                .to_owned()
        ]
    );
}

#[test]
fn whole_bar_latency_states_its_delay_and_zero_latency_adds_nothing() {
    assert_eq!(
        latency_notes(CandleInterval::H1, 3_600_000),
        vec![
            "EXECUTION_DELAY: latency_ms 3600000 is 1 execution bar(s) (3600000 ms each); \
             every order fills at the execution open 1 bar(s) after its decision"
                .to_owned()
        ]
    );
    assert!(latency_notes(CandleInterval::D1, 0).is_empty());
}
