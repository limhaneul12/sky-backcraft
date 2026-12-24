//! Reconnect jitter shared by the public market feed and the private account stream.

use backcraft_contracts::{RealtimeRetryView, UtcTimestamp};
use std::time::Duration;

/// Deterministic bounded additive jitter (`0..=25%`) derived from `seed`
/// so reconnect storms spread out without violating the configured maximum backoff.
#[must_use]
pub fn jittered_reconnect_delay(base: Duration, maximum: Duration, seed: u64) -> Duration {
    let base_ms = base.as_millis();
    if base_ms / 4 == 0 {
        return base.min(maximum);
    }
    let mixed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(27);
    let pct = u128::from(mixed % 26);
    let jitter_ms = base_ms.saturating_mul(pct) / 100;
    let total_ms = base_ms.saturating_add(jitter_ms);
    Duration::from_millis(u64::try_from(total_ms).unwrap_or(u64::MAX)).min(maximum)
}

/// Status projection of one scheduled automatic attempt.
#[must_use]
pub fn retry_view(attempt: u32, delay: Duration, now: UtcTimestamp) -> RealtimeRetryView {
    let next_retry_at_utc = chrono::Duration::from_std(delay)
        .ok()
        .and_then(|delay| now.0.checked_add_signed(delay))
        .map_or(now, UtcTimestamp);
    RealtimeRetryView {
        attempt,
        backoff_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
        next_retry_at_utc,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
