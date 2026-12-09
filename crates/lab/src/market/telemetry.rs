//! Bounded per-feed WebSocket health telemetry shared by public and private feeds.

use std::collections::VecDeque;

use crate::contracts::{
    MAX_RECENT_RECONNECT_SAMPLES, MAX_THROUGHPUT_HISTORY_SAMPLES, RealtimeFeedStatus,
    RealtimeReconnectSample, RealtimeThroughputSample, UtcTimestamp,
};

const ROLLING_WINDOW_SECONDS: usize = 60;
const ROLLING_WINDOW_SECONDS_I64: i64 = 60;
const THROUGHPUT_BUCKET_SECONDS: i64 = 10;
const THROUGHPUT_HISTORY_SLOTS_I64: i64 = 30;
const THROUGHPUT_EVENTS_PER_MIN_MULTIPLIER: u64 = 6;
const _: () = assert!(MAX_THROUGHPUT_HISTORY_SAMPLES == 30);

#[derive(Debug, Clone, Copy)]
struct ThroughputBucket {
    bucket_id: i64,
    count: u64,
    disconnected: bool,
}

impl ThroughputBucket {
    const EMPTY: Self = Self {
        bucket_id: i64::MIN,
        count: 0,
        disconnected: false,
    };
}

/// Fixed-memory event throughput, disconnect, downtime, and reconnect-sample tracker.
#[derive(Debug, Clone)]
pub(crate) struct FeedTelemetry {
    received_event_count: u64,
    /// Fixed 60-slot 1-second ring buffer: `(epoch_second, count)`.
    event_buckets: [(i64, u64); ROLLING_WINDOW_SECONDS],
    /// Fixed 30-slot 10-second ring buffer covering the latest 5 minutes.
    throughput_buckets: [ThroughputBucket; MAX_THROUGHPUT_HISTORY_SAMPLES],
    first_activity_bucket: Option<i64>,
    disconnect_count: u64,
    last_disconnected_at_utc: Option<UtcTimestamp>,
    active_disconnect: Option<(UtcTimestamp, String)>,
    last_reconnect_duration_ms: Option<u64>,
    total_downtime_ms: u64,
    recent_reconnects: VecDeque<RealtimeReconnectSample>,
}

/// Snapshot of telemetry fields evaluated at one instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FeedTelemetrySnapshot {
    pub(crate) received_event_count: u64,
    pub(crate) events_last_60s: u64,
    pub(crate) disconnect_count: u64,
    pub(crate) last_disconnected_at_utc: Option<UtcTimestamp>,
    pub(crate) last_reconnect_duration_ms: Option<u64>,
    pub(crate) total_downtime_ms: u64,
    pub(crate) recent_reconnects: Vec<RealtimeReconnectSample>,
    pub(crate) throughput_history: Vec<RealtimeThroughputSample>,
}

impl Default for FeedTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl FeedTelemetry {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            received_event_count: 0,
            event_buckets: [(i64::MIN, 0); ROLLING_WINDOW_SECONDS],
            throughput_buckets: [ThroughputBucket::EMPTY; MAX_THROUGHPUT_HISTORY_SAMPLES],
            first_activity_bucket: None,
            disconnect_count: 0,
            last_disconnected_at_utc: None,
            active_disconnect: None,
            last_reconnect_duration_ms: None,
            total_downtime_ms: 0,
            recent_reconnects: VecDeque::with_capacity(MAX_RECENT_RECONNECT_SAMPLES),
        }
    }

    fn touch_activity_bucket(&mut self, bucket_id: i64) {
        self.first_activity_bucket = Some(
            self.first_activity_bucket
                .map_or(bucket_id, |first| first.min(bucket_id)),
        );
    }

    fn bucket_slot_index(bucket_id: i64) -> usize {
        usize::try_from(bucket_id.rem_euclid(THROUGHPUT_HISTORY_SLOTS_I64)).unwrap_or(0)
    }

    fn mark_bucket_disconnected(&mut self, bucket_id: i64) {
        self.touch_activity_bucket(bucket_id);
        let index = Self::bucket_slot_index(bucket_id);
        let slot = &mut self.throughput_buckets[index];
        if slot.bucket_id == bucket_id {
            slot.disconnected = true;
        } else if bucket_id > slot.bucket_id {
            *slot = ThroughputBucket {
                bucket_id,
                count: 0,
                disconnected: true,
            };
        }
    }

    pub(crate) fn record_event(&mut self, at: UtcTimestamp) {
        self.received_event_count = self.received_event_count.saturating_add(1);
        let second = at.0.timestamp();
        let index = usize::try_from(second.rem_euclid(ROLLING_WINDOW_SECONDS_I64)).unwrap_or(0);
        let bucket = &mut self.event_buckets[index];
        if bucket.0 == second {
            bucket.1 = bucket.1.saturating_add(1);
        } else if second > bucket.0 {
            *bucket = (second, 1);
        }

        let bucket_id = second.div_euclid(THROUGHPUT_BUCKET_SECONDS);
        self.touch_activity_bucket(bucket_id);
        let slot_idx = Self::bucket_slot_index(bucket_id);
        let slot = &mut self.throughput_buckets[slot_idx];
        let outage_active = self.active_disconnect.is_some();
        if slot.bucket_id == bucket_id {
            slot.count = slot.count.saturating_add(1);
            if outage_active {
                slot.disconnected = true;
            }
        } else if bucket_id > slot.bucket_id {
            *slot = ThroughputBucket {
                bucket_id,
                count: 1,
                disconnected: outage_active,
            };
        }
    }

    /// Record a connection failure/disconnect. If an outage is already active
    /// (for example while retry handshakes fail), preserve the original outage
    /// start time so reconnect duration reflects the full outage.
    pub(crate) fn record_disconnect(&mut self, at: UtcTimestamp, reason: impl Into<String>) {
        let bucket_id = at.0.timestamp().div_euclid(THROUGHPUT_BUCKET_SECONDS);
        self.mark_bucket_disconnected(bucket_id);
        if self.active_disconnect.is_none() {
            self.disconnect_count = self.disconnect_count.saturating_add(1);
            self.last_disconnected_at_utc = Some(at);
            self.active_disconnect = Some((at, reason.into()));
        }
    }

    /// Close an active outage when the feed reconnects, updating last/total
    /// downtime and appending to the bounded 8-entry reconnect log.
    pub(crate) fn record_reconnected(&mut self, at: UtcTimestamp) {
        let Some((disconnected_at_utc, reason)) = self.active_disconnect.take() else {
            return;
        };
        let start_bucket = disconnected_at_utc
            .0
            .timestamp()
            .div_euclid(THROUGHPUT_BUCKET_SECONDS);
        let end_bucket = at.0.timestamp().div_euclid(THROUGHPUT_BUCKET_SECONDS);
        if end_bucket >= start_bucket {
            let clamped_start =
                start_bucket.max(end_bucket.saturating_sub(THROUGHPUT_HISTORY_SLOTS_I64 - 1));
            for bucket_id in clamped_start..=end_bucket {
                self.mark_bucket_disconnected(bucket_id);
            }
        }
        let elapsed_ms =
            at.0.signed_duration_since(disconnected_at_utc.0)
                .num_milliseconds()
                .max(0);
        let duration_ms = u64::try_from(elapsed_ms).unwrap_or(u64::MAX);
        self.last_reconnect_duration_ms = Some(duration_ms);
        self.total_downtime_ms = self.total_downtime_ms.saturating_add(duration_ms);
        if self.recent_reconnects.len() >= MAX_RECENT_RECONNECT_SAMPLES {
            self.recent_reconnects.pop_front();
        }
        self.recent_reconnects.push_back(RealtimeReconnectSample {
            disconnected_at_utc,
            reconnected_at_utc: at,
            duration_ms,
            reason,
        });
    }

    #[must_use]
    pub(crate) fn events_last_60s(&self, now: UtcTimestamp) -> u64 {
        let now_second = now.0.timestamp();
        let mut total = 0_u64;
        for &(bucket_second, count) in &self.event_buckets {
            if count > 0
                && bucket_second <= now_second
                && now_second.saturating_sub(bucket_second) < ROLLING_WINDOW_SECONDS_I64
            {
                total = total.saturating_add(count);
            }
        }
        total
    }

    #[must_use]
    pub(crate) fn throughput_history(&self, now: UtcTimestamp) -> Vec<RealtimeThroughputSample> {
        let Some(first_bucket) = self.first_activity_bucket else {
            return Vec::new();
        };
        let now_bucket = now.0.timestamp().div_euclid(THROUGHPUT_BUCKET_SECONDS);
        if now_bucket < first_bucket {
            return Vec::new();
        }
        let start_bucket = now_bucket
            .saturating_sub(THROUGHPUT_HISTORY_SLOTS_I64 - 1)
            .max(first_bucket);
        let active_disconnect_bucket = self
            .active_disconnect
            .as_ref()
            .map(|(at, _)| at.0.timestamp().div_euclid(THROUGHPUT_BUCKET_SECONDS));

        let mut samples = Vec::with_capacity(MAX_THROUGHPUT_HISTORY_SAMPLES);
        for bucket_id in start_bucket..=now_bucket {
            let slot_idx = Self::bucket_slot_index(bucket_id);
            let slot = self.throughput_buckets[slot_idx];
            let (count, slot_disconnected) = if slot.bucket_id == bucket_id {
                (slot.count, slot.disconnected)
            } else {
                (0, false)
            };
            let disconnected = slot_disconnected
                || active_disconnect_bucket
                    .is_some_and(|disc_bucket| bucket_id >= disc_bucket && bucket_id <= now_bucket);
            let epoch_sec = bucket_id.saturating_mul(THROUGHPUT_BUCKET_SECONDS);
            let Some(timestamp) = chrono::DateTime::<chrono::Utc>::from_timestamp(epoch_sec, 0)
            else {
                continue;
            };
            samples.push(RealtimeThroughputSample {
                at_utc: UtcTimestamp(timestamp),
                events_per_min: count.saturating_mul(THROUGHPUT_EVENTS_PER_MIN_MULTIPLIER),
                disconnected,
            });
        }
        samples
    }

    #[must_use]
    pub(crate) fn snapshot(&self, now: UtcTimestamp) -> FeedTelemetrySnapshot {
        FeedTelemetrySnapshot {
            received_event_count: self.received_event_count,
            events_last_60s: self.events_last_60s(now),
            disconnect_count: self.disconnect_count,
            last_disconnected_at_utc: self.last_disconnected_at_utc,
            last_reconnect_duration_ms: self.last_reconnect_duration_ms,
            total_downtime_ms: self.total_downtime_ms,
            recent_reconnects: self.recent_reconnects.iter().cloned().collect(),
            throughput_history: self.throughput_history(now),
        }
    }

    pub(crate) fn apply_to_status(&self, status: &mut RealtimeFeedStatus, now: UtcTimestamp) {
        let snapshot = self.snapshot(now);
        status.received_event_count = snapshot.received_event_count;
        status.events_last_60s = snapshot.events_last_60s;
        status.disconnect_count = snapshot.disconnect_count;
        status.last_disconnected_at_utc = snapshot.last_disconnected_at_utc;
        status.last_reconnect_duration_ms = snapshot.last_reconnect_duration_ms;
        status.total_downtime_ms = snapshot.total_downtime_ms;
        status.recent_reconnects = snapshot.recent_reconnects;
        status.throughput_history = snapshot.throughput_history;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn ts(rfc3339: &str) -> UtcTimestamp {
        UtcTimestamp::parse_rfc3339(rfc3339).expect("valid test timestamp")
    }

    #[test]
    fn event_counts_and_60s_rolling_window_decay_cleanly() {
        let mut telemetry = FeedTelemetry::new();
        let t0 = ts("2026-10-15T00:00:00Z");
        telemetry.record_event(t0);
        telemetry.record_event(t0);
        telemetry.record_event(UtcTimestamp(t0.0 + Duration::seconds(30)));
        telemetry.record_event(UtcTimestamp(t0.0 + Duration::seconds(59)));

        let snap_59 = telemetry.snapshot(UtcTimestamp(t0.0 + Duration::seconds(59)));
        assert_eq!(snap_59.received_event_count, 4);
        assert_eq!(snap_59.events_last_60s, 4);

        // At t0 + 60s, the two events at t0 age out of the 60-second window.
        let snap_60 = telemetry.snapshot(UtcTimestamp(t0.0 + Duration::seconds(60)));
        assert_eq!(snap_60.received_event_count, 4);
        assert_eq!(snap_60.events_last_60s, 2);

        // At t0 + 120s, all earlier events have aged out.
        let snap_120 = telemetry.snapshot(UtcTimestamp(t0.0 + Duration::seconds(120)));
        assert_eq!(snap_120.received_event_count, 4);
        assert_eq!(snap_120.events_last_60s, 0);
    }

    #[test]
    fn disconnect_reconnect_durations_total_downtime_and_8_entry_ring_buffer() {
        let mut telemetry = FeedTelemetry::new();
        let base = ts("2026-10-15T01:00:00Z");

        // Record 10 full disconnect -> reconnect cycles to verify the 8-entry cap.
        let mut expected_total_ms = 0_u64;
        for index in 0_u64..10 {
            let offset_secs = i64::try_from(index * 10).expect("small offset");
            let disconnected_at = UtcTimestamp(base.0 + Duration::seconds(offset_secs));
            let duration_ms = (index + 1) * 250;
            let reconnected_at = UtcTimestamp(
                disconnected_at.0
                    + Duration::milliseconds(i64::try_from(duration_ms).expect("small ms")),
            );
            telemetry.record_disconnect(disconnected_at, format!("reason-{index}"));
            // A retry failure during the same outage must not double-count or shift start time.
            telemetry.record_disconnect(
                UtcTimestamp(disconnected_at.0 + Duration::milliseconds(100)),
                "retry-handshake-failed",
            );
            telemetry.record_reconnected(reconnected_at);
            expected_total_ms += duration_ms;
        }

        let snap = telemetry.snapshot(UtcTimestamp(base.0 + Duration::seconds(200)));
        assert_eq!(snap.disconnect_count, 10);
        assert_eq!(snap.last_reconnect_duration_ms, Some(2_500));
        assert_eq!(snap.total_downtime_ms, expected_total_ms);
        assert_eq!(snap.recent_reconnects.len(), MAX_RECENT_RECONNECT_SAMPLES);
        assert_eq!(snap.recent_reconnects[0].reason, "reason-2");
        assert_eq!(snap.recent_reconnects[0].duration_ms, 750);
        assert_eq!(snap.recent_reconnects[7].reason, "reason-9");
        assert_eq!(snap.recent_reconnects[7].duration_ms, 2_500);
        assert_eq!(
            snap.last_disconnected_at_utc,
            Some(UtcTimestamp(base.0 + Duration::seconds(90)))
        );
    }

    #[test]
    fn status_serialization_omits_default_zero_telemetry_and_deserializes_legacy_payloads() {
        let status = RealtimeFeedStatus::unavailable();
        let serialized = serde_json::to_value(&status).expect("serialize status");
        assert!(serialized.get("received_event_count").is_none());
        assert!(serialized.get("events_last_60s").is_none());
        assert!(serialized.get("disconnect_count").is_none());
        assert!(serialized.get("last_disconnected_at_utc").is_none());
        assert!(serialized.get("last_reconnect_duration_ms").is_none());
        assert!(serialized.get("total_downtime_ms").is_none());
        assert!(serialized.get("recent_reconnects").is_none());
        assert!(serialized.get("throughput_history").is_none());

        let roundtrip: RealtimeFeedStatus =
            serde_json::from_value(serialized).expect("deserialize legacy shape");
        assert_eq!(roundtrip.received_event_count, 0);
        assert_eq!(roundtrip.events_last_60s, 0);
        assert_eq!(roundtrip.disconnect_count, 0);
        assert_eq!(roundtrip.total_downtime_ms, 0);
        assert!(roundtrip.recent_reconnects.is_empty());
        assert!(roundtrip.throughput_history.is_empty());
    }

    #[test]
    fn throughput_history_tracks_30_10s_buckets_rates_and_outage_overlap() {
        let mut telemetry = FeedTelemetry::new();
        let t0 = ts("2026-10-15T02:00:00Z");
        assert!(telemetry.snapshot(t0).throughput_history.is_empty());

        // Bucket 0 (00:00..00:10): 3 events => 18 events/min
        telemetry.record_event(t0);
        telemetry.record_event(UtcTimestamp(t0.0 + Duration::seconds(2)));
        telemetry.record_event(UtcTimestamp(t0.0 + Duration::seconds(9)));
        // Bucket 1 (00:10..00:20): 5 events => 30 events/min
        for offset in 10..15 {
            telemetry.record_event(UtcTimestamp(t0.0 + Duration::seconds(offset)));
        }
        // Outage spanning buckets 2, 3, and 4 (00:22..00:45)
        telemetry.record_disconnect(UtcTimestamp(t0.0 + Duration::seconds(22)), "Remote EOF");
        telemetry.record_reconnected(UtcTimestamp(t0.0 + Duration::seconds(45)));
        // Bucket 5 (00:50..01:00): 1 event => 6 events/min
        telemetry.record_event(UtcTimestamp(t0.0 + Duration::seconds(55)));

        let snap = telemetry.snapshot(UtcTimestamp(t0.0 + Duration::seconds(55)));
        assert_eq!(snap.throughput_history.len(), 6);
        let rates: Vec<u64> = snap
            .throughput_history
            .iter()
            .map(|sample| sample.events_per_min)
            .collect();
        let flags: Vec<bool> = snap
            .throughput_history
            .iter()
            .map(|sample| sample.disconnected)
            .collect();
        assert_eq!(rates, vec![18, 30, 0, 0, 0, 6]);
        assert_eq!(flags, vec![false, false, true, true, true, false]);
        assert_eq!(snap.throughput_history[0].at_utc, t0);
        assert_eq!(
            snap.throughput_history[5].at_utc,
            UtcTimestamp(t0.0 + Duration::seconds(50))
        );

        // Active ongoing disconnect from 01:05 through snapshot at 01:25 marks buckets 6..=8.
        telemetry.record_disconnect(UtcTimestamp(t0.0 + Duration::seconds(65)), "Ping timeout");
        let active_snap = telemetry.snapshot(UtcTimestamp(t0.0 + Duration::seconds(85)));
        assert_eq!(active_snap.throughput_history.len(), 9);
        assert!(active_snap.throughput_history[6].disconnected);
        assert!(active_snap.throughput_history[7].disconnected);
        assert!(active_snap.throughput_history[8].disconnected);

        // Advance past 30 buckets (400s) and verify the ring buffer caps at 30 ordered samples.
        telemetry.record_reconnected(UtcTimestamp(t0.0 + Duration::seconds(90)));
        telemetry.record_event(UtcTimestamp(t0.0 + Duration::seconds(400)));
        let capped_snap = telemetry.snapshot(UtcTimestamp(t0.0 + Duration::seconds(405)));
        assert_eq!(
            capped_snap.throughput_history.len(),
            MAX_THROUGHPUT_HISTORY_SAMPLES
        );
        assert_eq!(
            capped_snap.throughput_history[0].at_utc,
            UtcTimestamp(t0.0 + Duration::seconds(110))
        );
        assert_eq!(
            capped_snap.throughput_history[MAX_THROUGHPUT_HISTORY_SAMPLES - 1].at_utc,
            UtcTimestamp(t0.0 + Duration::seconds(400))
        );
        assert_eq!(
            capped_snap.throughput_history[MAX_THROUGHPUT_HISTORY_SAMPLES - 1].events_per_min,
            6
        );
        assert!(!capped_snap.throughput_history[MAX_THROUGHPUT_HISTORY_SAMPLES - 1].disconnected);
    }
}
