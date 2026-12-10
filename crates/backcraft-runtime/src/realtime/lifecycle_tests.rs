use std::time::Duration;

use crate::contracts::LabError;
use crate::realtime::PublicFeedErrorCategory;

use super::{
    WS_SEND_TIMEOUT, jittered_reconnect_delay, next_backoff, parser_failure,
    reconnect_delay_after_connection,
};

#[test]
fn short_successful_handshakes_preserve_exponential_reconnect_delay() {
    let minimum = Duration::from_millis(100);
    let maximum = Duration::from_millis(800);
    let stable_connection = Duration::from_secs(20);
    let mut delay = minimum;
    let mut attempts = Vec::new();

    for _ in 0..4 {
        attempts.push(delay);
        delay = reconnect_delay_after_connection(
            delay,
            Duration::from_millis(500),
            stable_connection,
            minimum,
        );
        delay = next_backoff(delay, maximum);
    }

    assert_eq!(
        attempts,
        [
            Duration::from_millis(100),
            Duration::from_millis(200),
            Duration::from_millis(400),
            Duration::from_millis(800),
        ]
    );
}

#[test]
fn stable_connection_resets_reconnect_delay_to_minimum() {
    assert_eq!(
        reconnect_delay_after_connection(
            Duration::from_secs(8),
            Duration::from_secs(20),
            Duration::from_secs(20),
            Duration::from_millis(250),
        ),
        Duration::from_millis(250)
    );
}

#[test]
fn parser_diagnostics_keep_error_text_out_of_connection_failure() {
    let parser = parser_failure(&LabError::ContractParse("sensitive provider input".into()));
    assert_eq!(parser.category, PublicFeedErrorCategory::Protocol);
    assert_eq!(parser.lab_error_category, Some("CONTRACT_PARSE"));
    assert_eq!(parser.detail, "invalid_candle_frame");
    assert!(!format!("{parser:?}").contains("sensitive provider input"));
}

#[test]
fn reconnect_jitter_is_deterministic_bounded_and_respects_maximum() {
    let base = Duration::from_millis(1_000);
    let maximum = Duration::from_millis(1_200);
    let mut distinct = std::collections::BTreeSet::new();

    for epoch in 0_u64..32 {
        let first = jittered_reconnect_delay(base, maximum, epoch);
        let second = jittered_reconnect_delay(base, maximum, epoch);
        assert_eq!(first, second, "jitter must be deterministic per epoch");
        assert!(first >= base, "jitter must never shrink below base backoff");
        assert!(
            first <= maximum,
            "jitter must respect configured maximum backoff"
        );
        assert!(
            first <= Duration::from_millis(1_250),
            "jitter must stay within 0..=25%"
        );
        distinct.insert(first);
    }
    assert!(
        distinct.len() > 4,
        "deterministic jitter should spread across multiple values across epochs"
    );
    assert_eq!(WS_SEND_TIMEOUT, Duration::from_secs(5));
}
