use std::error::Error;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use chrono::Timelike;
use futures_util::{SinkExt, StreamExt};
use rust_decimal::Decimal;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

use crate::contracts::{
    AssetQuantity, ContentHash, MarketDataOrigin, MarketMicrostructureQuery,
    MicrostructureDataSource, MicrostructureSourcePreference, OrderbookSnapshot, OrderbookUnit,
    PriceKrw, ProviderAbsenceSnapshotRef, QuoteAmount, RawObjectId, RawWebSocketTransport,
    SignedAmount, TradeChange, TradeSide, TradeTick,
};

use super::parser::{
    CandleStreamKind, ValidatedCandleFrame, ValidatedPublicFrame, decode_candle_frame,
    decode_public_frame,
};
use super::state::{FeedCache, FrameDisposition};
use super::subscription::{
    PublicMarketSubscription, canonical_subscriptions, websocket_subscription_message,
};
use super::*;

type TestError = Box<dyn Error + Send + Sync>;

#[test]
fn websocket_decimal_frames_remain_exact_and_unfinalized() -> Result<(), LabError> {
    let received_at = UtcTimestamp::parse_rfc3339("2026-01-01T00:00:31Z")?;
    let wire = candle_frame(
        "candle.60m",
        "KRW-BTC",
        "2026-01-01T00:00:00",
        "123456789012345.12345678",
        "123456789012346.12345678",
        "123456789012344.12345678",
        "123456789012345.98765432",
        "0.0000000123456789",
        "1234.567890123456789",
        received_at.0.timestamp_millis(),
    );
    let decoded = decode_candle_frame(wire.as_bytes(), received_at, 4096)?;
    assert_eq!(decoded.candle.interval, CandleInterval::H1);
    assert!(!decoded.candle.completed);
    assert_eq!(decoded.stream_kind, CandleStreamKind::Realtime);
    assert_eq!(
        decoded.candle.open.get().to_string(),
        "123456789012345.12345678"
    );
    assert_eq!(
        decoded.candle.volume.get().to_string(),
        "0.0000000123456789"
    );
    assert_eq!(
        decoded.candle.quote_turnover.get().to_string(),
        "1234.567890123456789"
    );
    assert_eq!(
        decoded.candle.close_time_utc.to_rfc3339(),
        "2026-01-01T01:00:00Z"
    );
    Ok(())
}

#[test]
fn subscription_union_deduplicates_and_keeps_daily_rest_only() -> Result<(), LabError> {
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let eth = MarketId::parse_upbit("KRW-ETH")?;
    let union = canonical_subscriptions(
        [
            PublicMarketSubscription::new(btc.clone(), CandleInterval::M1),
            PublicMarketSubscription::new(btc.clone(), CandleInterval::M1),
            PublicMarketSubscription::new(btc.clone(), CandleInterval::H1),
            PublicMarketSubscription::new(eth, CandleInterval::D1),
        ],
        20,
    )?;
    assert_eq!(union.len(), 3);
    assert_eq!(
        union
            .iter()
            .filter(|subscription| subscription.interval == CandleInterval::D1)
            .count(),
        1
    );
    let message = websocket_subscription_message(&union, &[], "spot-lab-public-test")?;
    let payload: serde_json::Value = serde_json::from_str(&message)?;
    let objects = payload
        .as_array()
        .ok_or_else(|| LabError::ContractParse("subscription request must be an array".into()))?;
    let types = objects
        .iter()
        .filter_map(|object| object.get("type").and_then(serde_json::Value::as_str))
        .collect::<Vec<_>>();
    assert!(types.contains(&"candle.1m"));
    assert!(types.contains(&"candle.60m"));
    assert!(types.contains(&"orderbook"));
    assert!(types.contains(&"trade"));
    assert!(!types.iter().any(|stream_type| stream_type.contains("1d")));
    for stream_type in ["orderbook", "trade"] {
        let object = objects
            .iter()
            .find(|item| item.get("type").and_then(serde_json::Value::as_str) == Some(stream_type))
            .ok_or_else(|| {
                LabError::ContractParse(format!("missing {stream_type} subscription"))
            })?;
        assert_eq!(object["codes"], serde_json::json!(["KRW-BTC"]));
        assert_eq!(object["is_only_realtime"], serde_json::json!(false));
    }
    Ok(())
}

#[test]
fn bounded_state_handles_duplicate_reorder_and_gap_explicitly() -> Result<(), LabError> {
    let mut cache = FeedCache::new(4);
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let epoch = 1;
    assert_eq!(
        cache.apply_frame(
            state_frame("2026-01-01T00:00:00Z", "100", "1")?,
            b"frame-1".to_vec(),
            transport(epoch, 1, "2026-01-01T00:30:00Z")?,
        ),
        FrameDisposition::New
    );
    assert_eq!(
        cache.apply_frame(
            state_frame("2026-01-01T00:00:00Z", "100", "1")?,
            b"frame-2".to_vec(),
            transport(epoch, 2, "2026-01-01T00:31:00Z")?,
        ),
        FrameDisposition::Duplicate
    );
    assert_eq!(
        cache.apply_frame(
            state_frame("2026-01-01T01:00:00Z", "101", "2")?,
            b"frame-3".to_vec(),
            transport(epoch, 3, "2026-01-01T01:30:00Z")?,
        ),
        FrameDisposition::New
    );
    assert_eq!(
        cache.apply_frame(
            state_frame("2026-01-01T00:00:00Z", "100", "1")?,
            b"old-frame".to_vec(),
            transport(epoch, 4, "2026-01-01T00:32:00Z")?,
        ),
        FrameDisposition::OutOfOrder
    );
    assert_eq!(
        cache.apply_frame(
            state_frame("2026-01-01T03:00:00Z", "103", "3")?,
            b"gap-frame".to_vec(),
            transport(epoch, 5, "2026-01-01T03:30:00Z")?,
        ),
        FrameDisposition::Gap
    );
    assert_eq!(
        cache
            .due_candidates(&subscription, time("2026-01-01T04:00:00Z")?, 4)
            .len(),
        3
    );
    assert_eq!(
        cache
            .latest_price("KRW-BTC")
            .map(|row| row.price.get().to_string()),
        Some("103".into())
    );
    Ok(())
}

#[test]
fn stalled_confirmation_backlog_recovers_without_disconnect_or_epoch_poisoning()
-> Result<(), LabError> {
    let mut cache = FeedCache::new(4);
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    for (sequence, open_at) in [
        "2026-01-01T00:00:00Z",
        "2026-01-01T01:00:00Z",
        "2026-01-01T02:00:00Z",
        "2026-01-01T03:00:00Z",
    ]
    .into_iter()
    .enumerate()
    {
        let disposition = cache.apply_frame(
            state_frame(open_at, "100", "1")?,
            vec![],
            transport(
                1,
                u64::try_from(sequence)
                    .map_err(|_| LabError::Internal("fixture sequence".into()))?
                    + 1,
                open_at,
            )?,
        );
        if sequence == 3 {
            assert_eq!(disposition, FrameDisposition::Gap);
        }
    }
    assert!(
        cache
            .due_candidates(&subscription, time("2026-01-01T04:00:00Z")?, 10)
            .len()
            <= 3
    );
    cache.clear_reconciled_for(std::slice::from_ref(&subscription), &[]);
    assert!(
        cache
            .due_candidates(&subscription, time("2026-01-01T04:00:00Z")?, 10)
            .is_empty()
    );
    assert_eq!(
        cache.apply_frame(
            state_frame("2026-01-01T04:00:00Z", "100", "1")?,
            vec![],
            transport(2, 1, "2026-01-01T04:00:31Z")?
        ),
        FrameDisposition::New
    );
    Ok(())
}

#[test]
fn bounded_rest_gap_recovery_is_idempotent_and_rejects_history_rewrites() -> Result<(), LabError> {
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let mut cache = FeedCache::new(4);
    let first = rest_observation(&state_frame("2026-01-01T00:00:00Z", "100", "1")?, "http-0")?;
    cache.store_rest_snapshot(
        &subscription,
        rest_raw("initial", time("2026-01-01T01:00:01Z")?),
        std::slice::from_ref(&first),
        true,
    );
    let forward = rest_observation(&state_frame("2026-01-01T01:00:00Z", "101", "2")?, "http-1")?;
    let rows = vec![first.clone(), forward];
    assert!(cache.has_unobserved_forward_rows(&subscription, &rows, &[]));
    let raw = rest_raw("recovered", time("2026-01-01T02:00:01Z")?);
    cache.recover_rest_snapshot(&subscription, raw.clone(), &rows)?;
    cache.recover_rest_snapshot(&subscription, raw.clone(), &rows)?;
    assert_eq!(
        serde_json::to_value(cache.cached_prefix(&subscription, 4).1)?,
        serde_json::to_value(&rows)?
    );
    assert!(!cache.has_due_candidate(&subscription, raw.fetched_at));
    let mut revised = rows.clone();
    revised[0] = rest_observation(&state_frame("2026-01-01T00:00:00Z", "99", "1")?, "revised")?;
    assert!(matches!(
        cache.recover_rest_snapshot(&subscription, raw.clone(), &revised),
        Err(LabError::DataCorrupt(_))
    ));
    let uncovered = rest_observation(&state_frame("2026-01-01T03:00:00Z", "103", "3")?, "http-3")?;
    assert!(matches!(
        cache.recover_rest_snapshot(&subscription, raw, &[uncovered]),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(
        serde_json::to_value(cache.cached_prefix(&subscription, 4).1)?,
        serde_json::to_value(&rows)?
    );
    Ok(())
}

#[test]
fn new_rest_tip_waits_for_a_matching_independent_read_with_minimum_spacing() -> Result<(), LabError>
{
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let tip = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "100", "1")?,
        "same-raw",
    )?;
    let revised_tip = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "99", "1")?,
        "same-revised-raw",
    )?;
    let first_fetch = time("2026-01-01T01:00:00Z")?;
    let mut cache = FeedCache::new(4);

    assert!(!cache.confirm_rest_tip(&subscription, &tip, first_fetch));
    assert!(!cache.is_bootstrapped(&subscription));
    assert!(cache.cached_prefix(&subscription, 4).1.is_empty());
    assert!(cache.rest_tip_confirmation_waiting(
        &subscription,
        UtcTimestamp(first_fetch.0 + chrono::Duration::milliseconds(999))
    ));
    assert!(!cache.needs_rest_snapshot(
        &subscription,
        UtcTimestamp(first_fetch.0 + chrono::Duration::milliseconds(999))
    ));

    let revised_fetch = UtcTimestamp(first_fetch.0 + chrono::Duration::seconds(1));
    assert!(!cache.confirm_rest_tip(&subscription, &revised_tip, revised_fetch));
    assert!(cache.rest_tip_confirmation_waiting(
        &subscription,
        UtcTimestamp(revised_fetch.0 + chrono::Duration::milliseconds(999))
    ));
    let stable_fetch = UtcTimestamp(revised_fetch.0 + chrono::Duration::seconds(1));
    // This is the same observation identity/raw evidence as the preceding read;
    // only the independent fetch clock distinguishes the second REST request.
    assert!(cache.confirm_rest_tip(&subscription, &revised_tip, stable_fetch));
    assert!(!cache.rest_tip_confirmation_waiting(&subscription, stable_fetch));

    cache.store_rest_snapshot(
        &subscription,
        rest_raw("stable-tip", stable_fetch),
        std::slice::from_ref(&revised_tip),
        true,
    );
    cache.confirm_rest_snapshot(&subscription, std::slice::from_ref(&revised_tip))?;
    assert!(cache.is_bootstrapped(&subscription));
    assert_eq!(
        cache.cached_prefix(&subscription, 4).1[0].id,
        revised_tip.id
    );
    Ok(())
}

#[test]
fn rest_history_revision_is_pinned_and_repeated_snapshot_does_not_increment_diagnostic()
-> Result<(), LabError> {
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let first = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "100", "1")?,
        "accepted-0",
    )?;
    let second = rest_observation(
        &state_frame("2026-01-01T01:00:00Z", "101", "2")?,
        "accepted-1",
    )?;
    let accepted = [first.clone(), second.clone()];
    let accepted_at = time("2026-01-01T02:00:01Z")?;
    let mut cache = FeedCache::new(4);
    cache.store_rest_snapshot(
        &subscription,
        rest_raw("accepted", accepted_at),
        &accepted,
        true,
    );
    cache.confirm_rest_snapshot(&subscription, &accepted)?;

    let changed = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "99", "1")?,
        "provider-revision",
    )?;
    let mut revised_snapshot = [changed.clone(), second.clone()];
    let revision_at = time("2026-01-01T02:05:01Z")?;
    let revision = cache.pin_rest_snapshot(&subscription, revision_at, &mut revised_snapshot)?;
    assert_eq!(revision, Some((1, first.candle.open_time_utc)));
    assert_eq!(revised_snapshot[0].id, first.id);
    assert_eq!(revised_snapshot[0].raw_object_ids, first.raw_object_ids);
    assert_eq!(revised_snapshot[0].candle.close, first.candle.close);
    assert!(cache.snapshot_matches_confirmed(&subscription, &revised_snapshot));

    let mut repeated_snapshot = [changed, second.clone()];
    assert!(
        cache
            .pin_rest_snapshot(
                &subscription,
                time("2026-01-01T02:06:01Z")?,
                &mut repeated_snapshot
            )?
            .is_none()
    );
    assert_eq!(repeated_snapshot[0].id, first.id);
    let mut provenance_only = first.clone();
    provenance_only.raw_object_ids = vec![RawObjectId::from_seed("later-identical-economics")];
    let mut provenance_snapshot = [provenance_only, second.clone()];
    assert!(
        cache
            .pin_rest_snapshot(
                &subscription,
                time("2026-01-01T02:06:30Z")?,
                &mut provenance_snapshot,
            )?
            .is_none()
    );
    assert_eq!(provenance_snapshot[0].raw_object_ids, first.raw_object_ids);
    let diagnostics = cache.subscription_readiness(&subscription, revision_at);
    assert_eq!(diagnostics.revision_snapshot_count, 1);
    assert_eq!(
        diagnostics.last_revision_open_time_utc,
        Some(first.candle.open_time_utc)
    );

    let mut missing_boundary = [first.clone()];
    assert!(matches!(
        cache.pin_rest_snapshot(
            &subscription,
            time("2026-01-01T02:07:01Z")?,
            &mut missing_boundary,
        ),
        Err(LabError::DataGap(_))
    ));
    let shifted = rest_observation(
        &state_frame("2026-01-01T00:01:00Z", "100", "1")?,
        "shifted-slot",
    )?;
    let mut shifted_snapshot = [shifted, second];
    assert!(matches!(
        cache.pin_rest_snapshot(
            &subscription,
            time("2026-01-01T02:08:01Z")?,
            &mut shifted_snapshot,
        ),
        Err(LabError::DataCorrupt(_))
    ));
    Ok(())
}

#[test]
fn cold_restart_provider_gap_revision_pins_the_accepted_anchor_economics() -> Result<(), LabError> {
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let accepted = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "100", "1")?,
        "accepted-anchor",
    )?;
    let revised = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "99", "1")?,
        "provider-revision",
    )?;
    let post = rest_observation(
        &state_frame("2026-01-01T03:00:00Z", "103", "3")?,
        "post-gap-anchor",
    )?;
    let read_digest = ContentHash::of_bytes(b"same verified raw gap page");
    let span = ProviderAbsenceSpan {
        proof_id: ContentHash::of_bytes(b"two-read exact provider absence proof"),
        market: subscription.market.clone(),
        interval: subscription.interval,
        start_utc: time("2026-01-01T01:00:00Z")?,
        end_utc: time("2026-01-01T03:00:00Z")?,
        pre_anchor: ProviderAbsenceAnchor {
            observation_id: revised.id.clone(),
            open_time_utc: revised.candle.open_time_utc,
            content_digest: revised.content_digest.clone(),
        },
        post_anchor: ProviderAbsenceAnchor {
            observation_id: post.id.clone(),
            open_time_utc: post.candle.open_time_utc,
            content_digest: post.content_digest.clone(),
        },
        snapshots: [
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::from_seed("gap-read-1"),
                fetched_at_utc: time("2026-01-01T04:00:02Z")?,
                body_digest: read_digest.clone(),
            },
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::from_seed("gap-read-2"),
                fetched_at_utc: time("2026-01-01T04:00:03Z")?,
                body_digest: read_digest,
            },
        ],
    };

    // Simulate a cold feed cache while retaining the database-backed consumer
    // anchor loaded by provider_recovery_context.
    let mut cache = FeedCache::new(4);
    cache.seed_accepted_observation(&subscription, accepted.clone())?;
    let mut rows = merge_recovery_observations(
        vec![accepted.clone(), post.clone()],
        &[revised.clone(), post.clone()],
    )?;
    let revision = cache.pin_rest_snapshot_with_provider_absence(
        &subscription,
        time("2026-01-01T04:00:04Z")?,
        &mut rows,
        std::slice::from_ref(&span),
        &[],
    )?;

    assert_eq!(revision, Some((1, accepted.candle.open_time_utc)));
    assert_eq!(rows[0].id, accepted.id);
    assert_eq!(rows[0].content_digest, accepted.content_digest);
    assert_eq!(rows[0].candle.close, accepted.candle.close);
    assert!(cache.snapshot_matches_confirmed(&subscription, &rows));

    // Once both endpoints are accepted, a revision to the other endpoint must
    // traverse staged merge and coverage validation before pinning both originals.
    cache.store_rest_snapshot(
        &subscription,
        rest_raw("accepted-gap", time("2026-01-01T04:00:04Z")?),
        &rows,
        true,
    );
    cache.confirm_rest_snapshot(&subscription, &rows)?;
    let revised_post = rest_observation(
        &state_frame("2026-01-01T03:00:00Z", "102", "3")?,
        "post-gap-revision",
    )?;
    let mut merged = merge_recovery_observations(rows, &[revised, revised_post])?;
    let revision = cache.pin_rest_snapshot_with_provider_absence(
        &subscription,
        time("2026-01-01T04:00:05Z")?,
        &mut merged,
        &[span],
        &[],
    )?;
    assert_eq!(revision, Some((2, post.candle.open_time_utc)));
    assert_eq!(merged[0].id, accepted.id);
    assert_eq!(merged[1].id, post.id);
    assert_eq!(merged[1].content_digest, post.content_digest);
    assert_eq!(merged[1].candle, post.candle);
    Ok(())
}

#[test]
fn accepted_anchor_pin_advances_to_a_new_recovery_epoch() -> Result<(), LabError> {
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let previous = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "100", "1")?,
        "previous-epoch-anchor",
    )?;
    let accepted = rest_observation(
        &state_frame("2026-01-01T02:00:00Z", "102", "2")?,
        "new-epoch-anchor",
    )?;
    let revised = rest_observation(
        &state_frame("2026-01-01T02:00:00Z", "101", "2")?,
        "new-epoch-provider-revision",
    )?;
    let post = rest_observation(
        &state_frame("2026-01-01T03:00:00Z", "103", "3")?,
        "new-epoch-post-anchor",
    )?;
    let mut cache = FeedCache::new(4);
    cache.seed_accepted_observation(&subscription, previous)?;
    cache.seed_accepted_observation(&subscription, accepted.clone())?;

    let mut rows = [revised, post];
    let revision =
        cache.pin_rest_snapshot(&subscription, time("2026-01-01T04:00:01Z")?, &mut rows)?;
    assert_eq!(revision, Some((1, accepted.candle.open_time_utc)));
    assert_eq!(rows[0].id, accepted.id);
    assert_eq!(rows[0].content_digest, accepted.content_digest);
    assert_eq!(rows[0].candle.close, accepted.candle.close);
    Ok(())
}

#[test]
fn confirmation_from_a_closed_epoch_cannot_resurrect_dropped_candidates() -> Result<(), LabError> {
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let mut cache = FeedCache::new(4);
    let frame = state_frame("2026-01-01T00:00:00Z", "100", "1")?;
    let observation = rest_observation(&frame, "old-http")?;
    cache.apply_frame(frame, vec![], transport(1, 1, "2026-01-01T00:30:00Z")?);
    let candidate = cache
        .due_candidates(&subscription, time("2026-01-01T01:00:00Z")?, 4)
        .pop()
        .ok_or_else(|| LabError::Internal("missing fixture candidate".into()))?;
    cache.clear_reconciled_for(std::slice::from_ref(&subscription), &[]);
    cache.apply_frame(
        state_frame("2026-01-01T01:00:00Z", "101", "2")?,
        vec![],
        transport(2, 1, "2026-01-01T01:30:00Z")?,
    );
    assert!(!cache.mark_confirmed(&subscription, &candidate, observation));
    Ok(())
}

#[test]
fn silent_interval_requires_periodic_rest_probe_and_preserves_cached_prefix() -> Result<(), LabError>
{
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let mut cache = FeedCache::new(4);
    let first_frame = state_frame("2026-01-01T00:00:00Z", "100", "1")?;
    let first_observation = rest_observation(&first_frame, "rest-bar-0")?;
    let initial_raw = rest_raw("rest-snapshot-0", time("2026-01-01T01:00:00Z")?);
    cache.store_rest_snapshot(
        &subscription,
        initial_raw,
        std::slice::from_ref(&first_observation),
        true,
    );
    cache.apply_frame(
        first_frame,
        b"ws-bar-0".to_vec(),
        transport(1, 1, "2026-01-01T00:30:00Z")?,
    );
    let candidate = cache
        .due_candidates(&subscription, time("2026-01-01T01:00:00Z")?, 2)
        .pop()
        .ok_or_else(|| LabError::DataGap("expected first WebSocket close candidate".into()))?;
    assert!(cache.mark_confirmed(&subscription, &candidate, first_observation.clone()));
    assert!(
        cache.snapshot_matches_confirmed(&subscription, std::slice::from_ref(&first_observation))
    );

    assert!(!cache.needs_rest_snapshot(&subscription, time("2026-01-01T01:59:59Z")?));
    assert!(cache.silent_rest_probe_due(&subscription, time("2026-01-01T02:00:00Z")?));

    let refreshed_raw = rest_raw("rest-snapshot-1", time("2026-01-01T02:00:01Z")?);
    cache.store_rest_snapshot(
        &subscription,
        refreshed_raw.clone(),
        std::slice::from_ref(&first_observation),
        false,
    );
    assert!(!cache.needs_rest_snapshot(&subscription, time("2026-01-01T02:00:02Z")?));
    assert!(cache.subscription_ready(&subscription, time("2026-01-01T02:00:02Z")?));
    let (cached_raw, cached_rows) = cache.cached_prefix(&subscription, 4);
    assert_eq!(cached_raw.map(|raw| raw.id), Some(refreshed_raw.id.clone()));
    assert_eq!(cached_rows.len(), 1);
    assert_eq!(cached_rows[0].id, first_observation.id);

    assert!(cache.silent_rest_probe_due(&subscription, time("2026-01-01T03:00:00Z")?));
    let forward_frame = state_frame("2026-01-01T01:00:00Z", "101", "2")?;
    let forward_observation = rest_observation(&forward_frame, "rest-bar-1")?;
    assert!(cache.has_unobserved_forward_rows(
        &subscription,
        &[first_observation.clone(), forward_observation],
        &[],
    ));
    let (still_cached_raw, still_cached_rows) = cache.cached_prefix(&subscription, 4);
    assert_eq!(
        still_cached_raw.map(|raw| raw.id),
        Some(refreshed_raw.id.clone())
    );
    assert_eq!(still_cached_rows.len(), 1);
    assert_eq!(still_cached_rows[0].id, first_observation.id);
    Ok(())
}

#[test]
fn cold_subscription_diagnostics_explain_blockers_and_probe_selection_is_fair()
-> Result<(), LabError> {
    let now = time("2026-01-01T00:00:00Z")?;
    let first =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::M5);
    let second =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-ETH")?, CandleInterval::M5);
    let subscriptions = [first.clone(), second.clone()];
    let mut cache = FeedCache::new(4);
    let retry_now = Instant::now();

    let diagnostics = cache.subscription_readiness_for_union(&subscriptions, now);
    assert_eq!(diagnostics.len(), subscriptions.len());
    assert!(!diagnostics[0].ready);
    assert!(
        diagnostics[0]
            .blockers
            .contains(&crate::contracts::RealtimeReadinessBlocker::RestBootstrapRequired)
    );
    assert!(
        diagnostics[0]
            .blockers
            .contains(&crate::contracts::RealtimeReadinessBlocker::WebsocketCandleMissing)
    );

    assert_eq!(
        cache.next_rest_probe_subscription(&subscriptions, now, retry_now),
        Some(first.clone())
    );
    assert_eq!(
        cache.next_rest_probe_subscription(&subscriptions, now, retry_now),
        Some(second.clone())
    );
    assert_eq!(
        cache.next_rest_probe_subscription(&subscriptions, now, retry_now),
        Some(first)
    );
    Ok(())
}

#[test]
fn rest_retry_backoff_is_per_key_fair_resettable_and_capped() -> Result<(), LabError> {
    let btc = PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let eth = PublicMarketSubscription::new(MarketId::parse_upbit("KRW-ETH")?, CandleInterval::H1);
    let subscriptions = [btc.clone(), eth.clone()];
    let wall_now = time("2026-01-01T00:00:00Z")?;
    let start = Instant::now();
    let mut cache = FeedCache::new(4);

    cache.record_rest_failure(&btc, start);
    assert!(cache.rest_retry_waiting(&btc, start + Duration::from_millis(999)));
    assert_eq!(
        cache.next_rest_probe_subscription(
            &subscriptions,
            wall_now,
            start + Duration::from_millis(999),
        ),
        Some(eth.clone())
    );
    cache.record_rest_failure(&eth, start + Duration::from_millis(999));
    let btc_retry_at = start + Duration::from_secs(1);
    assert_eq!(
        cache.next_rest_probe_subscription(&subscriptions, wall_now, btc_retry_at),
        Some(btc.clone())
    );

    cache.record_rest_failure(&btc, btc_retry_at);
    assert!(cache.rest_retry_waiting(&btc, btc_retry_at + Duration::from_secs(1)));
    let accepted = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "100", "1")?,
        "accepted-after-retry",
    )?;
    cache.store_rest_snapshot(
        &btc,
        rest_raw("accepted-after-retry", time("2026-01-01T01:00:01Z")?),
        std::slice::from_ref(&accepted),
        true,
    );
    cache.confirm_rest_snapshot(&btc, std::slice::from_ref(&accepted))?;
    assert!(!cache.rest_retry_waiting(&btc, btc_retry_at + Duration::from_secs(1)));

    let mut capped = FeedCache::new(4);
    let mut failure_at = start;
    for delay_secs in [1_u64, 2, 4, 8, 16, 30, 30] {
        capped.record_rest_failure(&btc, failure_at);
        let deadline = failure_at + Duration::from_secs(delay_secs);
        let just_before_deadline = deadline
            .checked_sub(Duration::from_nanos(1))
            .ok_or_else(|| LabError::Internal("retry deadline underflow".into()))?;
        assert!(capped.rest_retry_waiting(&btc, just_before_deadline));
        assert!(!capped.rest_retry_waiting(&btc, deadline));
        failure_at = deadline;
    }
    Ok(())
}

#[test]
fn confirmed_current_frames_do_not_accumulate_as_zombies_across_rollovers() -> Result<(), LabError>
{
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let mut cache = FeedCache::new(4);

    let first_frame = state_frame("2026-01-01T00:00:00Z", "100", "1")?;
    let first_transport = RawWebSocketTransport {
        connection_epoch: 1,
        message_sequence: 1,
        provider_at: Some(first_frame.provider_at),
        received_at: first_frame.received_at,
    };
    assert_eq!(
        cache.apply_frame(first_frame, b"ws-frame-0".to_vec(), first_transport),
        FrameDisposition::New
    );
    let first_candidate = cache
        .due_candidates(&subscription, time("2026-01-01T01:00:00Z")?, 2)
        .pop()
        .ok_or_else(|| LabError::DataGap("expected first finalized candle".into()))?;
    let first_observation = rest_observation(&first_candidate.frame, "rollover-rest-0")?;
    assert!(cache.mark_confirmed(&subscription, &first_candidate, first_observation));

    let unconfirmed_rollovers = [
        "2026-01-01T01:00:00Z",
        "2026-01-01T02:00:00Z",
        "2026-01-01T03:00:00Z",
    ];
    for (index, open) in unconfirmed_rollovers.into_iter().enumerate() {
        let frame = state_frame(open, "100", "1")?;
        let transport = RawWebSocketTransport {
            connection_epoch: 1,
            message_sequence: u64::try_from(index + 2).expect("fixture sequence fits u64"),
            provider_at: Some(frame.provider_at),
            received_at: frame.received_at,
        };
        assert_eq!(
            cache.apply_frame(frame, format!("ws-frame-{index}").into_bytes(), transport),
            FrameDisposition::New
        );
    }
    let due = cache.due_candidates(&subscription, time("2026-01-01T04:00:00Z")?, 4);
    assert_eq!(due.len(), 3);
    assert!(due.iter().all(|candidate| {
        candidate.frame.candle.open_time_utc != time("2026-01-01T00:00:00Z").expect("fixture time")
    }));

    Ok(())
}

#[test]
fn production_endpoint_uses_only_allowlisted_tls_hosts() -> Result<(), LabError> {
    let config = PublicMarketFeedConfig::upbit_production()?;
    let allowed = vec!["api.upbit.com".to_owned()];
    assert!(
        config
            .clone()
            .with_production_endpoint("wss://api.upbit.com/websocket/v1", &allowed)
            .is_ok()
    );
    assert!(
        config
            .clone()
            .with_production_endpoint(
                "wss://sg-api.upbit.com/websocket/v1",
                &["sg-api.upbit.com".to_owned()]
            )
            .is_err()
    );
    assert!(
        config
            .with_production_endpoint(
                "wss://example.invalid/websocket/v1",
                &["example.invalid".to_owned()]
            )
            .is_err()
    );
    assert!(
        PublicMarketFeedConfig::upbit_production()?
            .with_production_endpoint(
                "ws://api.upbit.com/websocket/v1",
                &["api.upbit.com".to_owned()]
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn heartbeat_bounds_validate_timeout_after_ping_for_production_and_fixture() -> Result<(), LabError>
{
    let production = PublicMarketFeedConfig::upbit_production()?;
    assert_eq!(production.heartbeat_interval, Duration::from_secs(20));
    assert_eq!(production.heartbeat_timeout, Duration::from_secs(10));
    assert_eq!(production.handshake_min_spacing, Duration::from_millis(500));
    production.validate()?;

    let fixture = PublicMarketFeedConfig::loopback_fixture("ws://127.0.0.1:12345/websocket/v1")?;
    assert_eq!(fixture.heartbeat_interval, Duration::from_millis(80));
    assert_eq!(fixture.heartbeat_timeout, Duration::from_millis(160));
    assert_eq!(fixture.handshake_min_spacing, Duration::from_millis(20));
    fixture.validate()?;

    let mut zero_timeout = fixture.clone();
    zero_timeout.heartbeat_timeout = Duration::ZERO;
    assert!(zero_timeout.validate().is_err());
    let mut excessive_timeout = production.clone();
    excessive_timeout.heartbeat_timeout = Duration::from_secs(121);
    assert!(excessive_timeout.validate().is_err());
    let mut too_fast_handshake = fixture.clone();
    too_fast_handshake.handshake_min_spacing = Duration::from_millis(9);
    assert!(too_fast_handshake.validate().is_err());
    let mut excessive_handshake_spacing = fixture.clone();
    excessive_handshake_spacing.handshake_min_spacing = Duration::from_secs(6);
    assert!(excessive_handshake_spacing.validate().is_err());
    let mut invalid_fixture_resources = fixture;
    invalid_fixture_resources.max_subscriptions = 0;
    assert!(invalid_fixture_resources.validate().is_err());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn handshake_spacing_keeps_one_deadline_while_subscription_union_changes()
-> Result<(), TestError> {
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let updates = [
        vec![PublicMarketSubscription::new(
            market.clone(),
            CandleInterval::M5,
        )],
        vec![PublicMarketSubscription::new(
            market.clone(),
            CandleInterval::M15,
        )],
        vec![PublicMarketSubscription::new(
            market.clone(),
            CandleInterval::H1,
        )],
        vec![PublicMarketSubscription::new(market, CandleInterval::H4)],
    ];
    let initial = vec![PublicMarketSubscription::new(
        MarketId::parse_upbit("KRW-BTC")?,
        CandleInterval::M1,
    )];
    let (updates_tx, mut updates_rx) = watch::channel(initial.clone());
    let cancellation = tokio_util::sync::CancellationToken::new();
    let minimum_spacing = Duration::from_millis(300);
    let last_attempt = tokio::time::Instant::now();
    let waiter = tokio::spawn(async move {
        let mut subscriptions = initial;
        let stopped = super::runtime::wait_for_handshake_spacing(
            Some(last_attempt),
            minimum_spacing,
            &mut updates_rx,
            &mut subscriptions,
            &cancellation,
        )
        .await?;
        Ok::<_, LabError>((last_attempt.elapsed(), subscriptions, stopped))
    });
    tokio::task::yield_now().await;

    for next in &updates {
        tokio::time::advance(Duration::from_millis(40)).await;
        updates_tx.send(next.clone())?;
        tokio::task::yield_now().await;
    }
    let before_deadline = minimum_spacing
        .checked_sub(Duration::from_millis(161))
        .ok_or_else(|| io::Error::other("fixture spacing must exceed the pre-deadline offset"))?;
    tokio::time::advance(before_deadline).await;
    assert!(!waiter.is_finished());
    tokio::time::advance(Duration::from_millis(1)).await;
    let (elapsed, subscriptions, stopped) =
        tokio::time::timeout(Duration::from_secs(1), waiter).await???;
    assert!(!stopped);
    assert!(elapsed >= minimum_spacing);
    assert_eq!(elapsed, minimum_spacing);
    assert_eq!(subscriptions, updates[3]);
    Ok(())
}

#[tokio::test]
async fn local_subscription_churn_spaces_actual_websocket_handshakes() -> Result<(), TestError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let endpoint = local_endpoint(address);
    let (attempts_tx, mut attempts_rx) = mpsc::channel(2);
    let server = tokio::spawn(async move {
        let mut accepted_count = 0_usize;
        for _ in 0..2 {
            let (stream, _) =
                tokio::time::timeout(Duration::from_secs(3), listener.accept()).await??;
            let accepted_at = tokio::time::Instant::now();
            let mut socket = accept_async(stream).await?;
            let request = next_text(&mut socket).await?;
            accepted_count += 1;
            attempts_tx
                .send((accepted_at, request))
                .await
                .map_err(|_| io::Error::other("handshake receiver closed"))?;
            loop {
                match socket.next().await {
                    Some(Ok(Message::Ping(payload))) => {
                        socket.send(Message::Pong(payload)).await?;
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
        Ok::<usize, TestError>(accepted_count)
    });

    let root = TestRoot::new("subscription-handshake-spacing")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let mut config = PublicMarketFeedConfig::loopback_fixture(&endpoint)?;
    config.handshake_min_spacing = Duration::from_millis(120);
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        config,
    )?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    feed.replace_subscriptions([PublicMarketSubscription::new(
        market.clone(),
        CandleInterval::M1,
    )])?;
    let (first_at, first_request) =
        tokio::time::timeout(Duration::from_secs(2), attempts_rx.recv())
            .await?
            .ok_or_else(|| io::Error::other("first handshake missing"))?;
    assert!(first_request.contains("candle.1m"));

    for interval in [
        CandleInterval::M5,
        CandleInterval::M15,
        CandleInterval::H1,
        CandleInterval::H4,
    ] {
        feed.replace_subscriptions([PublicMarketSubscription::new(market.clone(), interval)])?;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let (second_at, second_request) =
        tokio::time::timeout(Duration::from_secs(2), attempts_rx.recv())
            .await?
            .ok_or_else(|| io::Error::other("second handshake missing"))?;
    assert!(
        second_at.duration_since(first_at) >= Duration::from_millis(90),
        "subscription change bypassed the minimum handshake spacing"
    );
    assert!(second_request.contains("candle.240m"));
    assert!(!second_request.contains("candle.5m"));
    runtime.shutdown().await?;
    assert_eq!(server.await??, 2);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn local_websocket_reconnects_pongs_and_joins_on_shutdown() -> Result<(), TestError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let endpoint = local_endpoint(address);
    let (subscriptions_tx, mut subscriptions_rx) = mpsc::channel(4);
    let (closed_tx, closed_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut closed_tx = Some(closed_tx);
        for connection_index in 0..2 {
            let (stream, _) =
                tokio::time::timeout(Duration::from_secs(3), listener.accept()).await??;
            let mut socket = accept_async(stream).await?;
            let request = next_text(&mut socket).await?;
            subscriptions_tx
                .send(request)
                .await
                .map_err(|_| io::Error::other("subscription receiver closed"))?;
            if connection_index == 0 {
                let ping = next_ping(&mut socket).await?;
                socket.send(Message::Pong(ping.into())).await?;
                socket.send(Message::Text(test_candle()?.into())).await?;
                // Drop the first connection abruptly to exercise reconnect.
                drop(socket);
            } else {
                loop {
                    match socket.next().await {
                        Some(Ok(Message::Close(_))) => {
                            if let Some(sender) = closed_tx.take() {
                                let _sent = sender.send(());
                            }
                            break;
                        }
                        Some(Err(_)) | None => break,
                        Some(Ok(_)) => {}
                    }
                }
            }
        }
        Ok::<(), TestError>(())
    });

    let root = TestRoot::new("reconnect-heartbeat")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture(&endpoint)?,
    )?;
    feed.replace_subscriptions([PublicMarketSubscription::new(
        MarketId::parse_upbit("KRW-BTC")?,
        CandleInterval::H1,
    )])?;
    let first: serde_json::Value = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(3), subscriptions_rx.recv())
            .await?
            .ok_or_else(|| io::Error::other("first subscription missing"))?,
    )?;
    assert_eq!(first[0]["ticket"], "spot-lab-public-1");
    wait_for(|| feed.health().last_pong_at_utc.is_some()).await?;
    wait_for(|| feed.health().status.reconnect_count > 0).await?;
    let second: serde_json::Value = serde_json::from_str(
        &tokio::time::timeout(Duration::from_secs(3), subscriptions_rx.recv())
            .await?
            .ok_or_else(|| io::Error::other("reconnect subscription missing"))?,
    )?;
    assert_eq!(second[0]["ticket"], "spot-lab-public-2");
    wait_for(|| !feed.health().status.recent_reconnects.is_empty()).await?;
    let health = feed.health();
    assert!(health.last_provider_at_utc.is_some());
    assert!(health.last_data_lag_millis.is_some());
    assert_eq!(health.status.received_event_count, 1);
    assert_eq!(health.status.events_last_60s, 1);
    assert_eq!(health.status.disconnect_count, 1);
    assert!(health.status.last_disconnected_at_utc.is_some());
    assert_eq!(health.status.recent_reconnects.len(), 1);
    assert_eq!(
        health.status.last_reconnect_duration_ms,
        Some(health.status.recent_reconnects[0].duration_ms)
    );
    assert_eq!(
        health.status.total_downtime_ms,
        health.status.recent_reconnects[0].duration_ms
    );
    runtime.shutdown().await?;
    tokio::time::timeout(Duration::from_secs(2), closed_rx).await??;
    server.await??;
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn local_oversized_frame_invalidates_readiness_and_owned_task_stops() -> Result<(), TestError>
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let endpoint = local_endpoint(address);
    let (oversized_tx, oversized_rx) = oneshot::channel();
    let (closed_tx, closed_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (first, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await??;
        let mut first = accept_async(first).await?;
        let _request = next_text(&mut first).await?;
        first.send(Message::Binary(vec![b'x'; 129].into())).await?;
        let _sent = oversized_tx.send(());
        // The client must reconnect after rejecting the bounded frame.
        let (second, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await??;
        let mut second = accept_async(second).await?;
        let _request = next_text(&mut second).await?;
        loop {
            match second.next().await {
                Some(Ok(Message::Close(_))) => {
                    let _sent = closed_tx.send(());
                    break;
                }
                Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            }
        }
        Ok::<(), TestError>(())
    });

    let root = TestRoot::new("oversized-frame")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let config =
        PublicMarketFeedConfig::loopback_fixture(&endpoint)?.with_max_message_bytes(128)?;
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        config,
    )?;
    feed.replace_subscriptions([PublicMarketSubscription::new(
        MarketId::parse_upbit("KRW-BTC")?,
        CandleInterval::M1,
    )])?;
    tokio::time::timeout(Duration::from_secs(3), oversized_rx).await??;
    wait_for(|| {
        feed.health().last_error_category == Some(PublicFeedErrorCategory::OversizedMessage)
    })
    .await?;
    assert!(!feed.health().status.ready_for_decisions);
    wait_for(|| feed.health().status.reconnect_count > 0).await?;
    runtime.shutdown().await?;
    tokio::time::timeout(Duration::from_secs(2), closed_rx).await??;
    server.await??;
    owner.shutdown()?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "one isolated REST and WebSocket fixture proves persisted exchange observation provenance"
)]
async fn check_rest_confirmation(last_update_matches: bool) -> Result<(), TestError> {
    let open_time = chrono::Utc::now()
        .with_second(0)
        .and_then(|value| value.with_nanosecond(0))
        .and_then(|value| value.checked_sub_signed(chrono::Duration::minutes(1)))
        .ok_or_else(|| io::Error::other("test candle time is out of range"))?;
    let open_wire = open_time.format("%Y-%m-%dT%H:%M:%S").to_string();
    let provider_at = UtcTimestamp(
        chrono::Utc::now()
            .with_nanosecond(0)
            .ok_or_else(|| io::Error::other("test provider time is out of range"))?,
    );
    let rest_listener = TcpListener::bind("127.0.0.1:0").await?;
    let rest_address = rest_listener.local_addr()?;
    let body = serde_json::json!([{
        "market": "KRW-BTC",
        "candle_date_time_utc": open_wire.clone(),
        "opening_price": 100,
        "high_price": 110,
        "low_price": 90,
        "trade_price": 105,
        "candle_acc_trade_volume": 2.5,
        "candle_acc_trade_price": 250
    }])
    .to_string();
    let app = axum::Router::new().fallback(move || {
        let body = body.clone();
        async move { body }
    });
    let (rest_stop, rest_stopped) = oneshot::channel();
    let rest_server = tokio::spawn(async move {
        axum::serve(rest_listener, app)
            .with_graceful_shutdown(async {
                let _ignored = rest_stopped.await;
            })
            .await
    });

    let ws_listener = TcpListener::bind("127.0.0.1:0").await?;
    let ws_address = ws_listener.local_addr()?;
    let ws_endpoint = local_endpoint(ws_address);
    let (closed_tx, closed_rx) = oneshot::channel();
    let ws_frame = candle_frame(
        "candle.1m",
        "KRW-BTC",
        &open_wire,
        "100",
        "110",
        "90",
        if last_update_matches { "105" } else { "104" },
        "2.5",
        "250",
        provider_at.0.timestamp_millis(),
    );
    // This target candle is already closed; its provider clock stays fresh for readiness.
    let server_frame = ws_frame.clone();
    let ws_server = tokio::spawn(async move {
        let (stream, _) =
            tokio::time::timeout(Duration::from_secs(3), ws_listener.accept()).await??;
        let mut socket = accept_async(stream).await?;
        let _request = next_text(&mut socket).await?;
        socket.send(Message::Text(server_frame.into())).await?;
        loop {
            match socket.next().await {
                Some(Ok(Message::Ping(payload))) => {
                    socket.send(Message::Pong(payload)).await?;
                }
                Some(Ok(Message::Close(_))) => {
                    let _sent = closed_tx.send(());
                    break;
                }
                Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            }
        }
        Ok::<(), TestError>(())
    });

    let root = TestRoot::new("ws-observation-parity")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let rest_client = UpbitClient::synthetic_local(&format!("http://{rest_address}"))?;
    let (feed, runtime) = PublicMarketFeed::start(
        rest_client,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture(&ws_endpoint)?,
    )?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    feed.replace_subscriptions([PublicMarketSubscription::new(
        market.clone(),
        CandleInterval::M1,
    )])?;
    let expected_websocket_price = Decimal::from(if last_update_matches { 105 } else { 104 });
    wait_for(|| {
        feed.latest_price(&market).is_ok_and(|price| {
            price.is_some_and(|value| value.price.get() == expected_websocket_price)
        })
    })
    .await?;
    let count = ProbeCount::try_from(1_u32)?;
    assert!(matches!(
        feed.read_or_bootstrap_observations(&market, CandleInterval::M1, count)
            .await,
        Err(LabError::BlockedEvidence(reason)) if reason.contains("AWAITING_REST_CONFIRMATION")
    ));
    assert!(
        feed.health()
            .status
            .subscription_readiness
            .iter()
            .any(|readiness| readiness.pending_rest_confirmation)
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (rest_raw, observations) = feed
        .read_or_bootstrap_observations(&market, CandleInterval::M1, count)
        .await?;
    assert_eq!(observations.len(), 1);
    assert!(observations[0].candle.completed);
    assert_eq!(observations[0].candle.close.get().to_string(), "105");
    assert!(observations[0].raw_object_ids.contains(&rest_raw.id));
    let provenance = observations[0]
        .raw_object_ids
        .iter()
        .map(|id| read_raw_metadata(&root.0, id))
        .collect::<Result<Vec<_>, _>>()?;
    let mut rest_reads = provenance
        .iter()
        .filter(|raw| raw.http_status == 200)
        .collect::<Vec<_>>();
    rest_reads.sort_by_key(|raw| raw.fetched_at);
    assert_eq!(
        rest_reads.len(),
        2,
        "both independent REST witnesses are retained"
    );
    assert_ne!(rest_reads[0].id, rest_reads[1].id);
    assert!(
        rest_reads[1].fetched_at.0 - rest_reads[0].fetched_at.0 >= chrono::Duration::seconds(1)
    );
    assert_eq!(
        provenance
            .iter()
            .filter(|raw| raw.http_status == 101)
            .count(),
        usize::from(last_update_matches)
    );
    assert_eq!(provenance.len(), if last_update_matches { 3 } else { 2 });
    wait_for(|| feed.health().last_pong_at_utc.is_some()).await?;
    feed.ensure_ready(&market, CandleInterval::M1)?;

    if last_update_matches {
        let websocket_raw = provenance
            .iter()
            .find(|raw| raw.http_status == 101)
            .ok_or_else(|| io::Error::other("WebSocket raw provenance missing"))?;
        assert_eq!(websocket_raw.http_status, 101);
        let transport = websocket_raw
            .transport
            .as_ref()
            .ok_or_else(|| io::Error::other("WebSocket transport metadata missing"))?;
        assert_eq!(transport.connection_epoch, 1);
        assert_eq!(transport.message_sequence, 1);
        assert_eq!(transport.provider_at, Some(provider_at));
        assert_eq!(transport.received_at, websocket_raw.fetched_at);
        assert_eq!(
            owner
                .handle()
                .call("websocket_raw_body", {
                    let websocket_raw = websocket_raw.clone();
                    move |store| store.raw_objects().read_verified(&websocket_raw)
                })
                .await?,
            ws_frame.as_bytes()
        );
    }

    runtime.shutdown().await?;
    tokio::time::timeout(Duration::from_secs(2), closed_rx).await??;
    ws_server.await??;
    let _sent = rest_stop.send(());
    rest_server.await??;
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn exact_rest_parity_publishes_the_actual_websocket_observation() -> Result<(), TestError> {
    check_rest_confirmation(true).await
}

#[tokio::test]
async fn rest_final_recovers_a_last_forming_update_without_fabricated_ws_provenance()
-> Result<(), TestError> {
    check_rest_confirmation(false).await
}

fn rest_observation(
    frame: &ValidatedCandleFrame,
    raw_id_seed: &str,
) -> Result<CandleObservation, LabError> {
    let mut candle = frame.candle.clone();
    candle.completed = true;
    let digest = observation_digest(&candle)?;
    Ok(CandleObservation {
        id: crate::contracts::ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: vec![RawObjectId::from_seed(raw_id_seed)],
        constituent_ids: Vec::new(),
    })
}

fn rest_raw(label: &str, fetched_at: UtcTimestamp) -> RawObjectRef {
    let digest = ContentHash::of_bytes(label.as_bytes());
    RawObjectRef {
        id: RawObjectId::from_seed(label),
        relative_path: format!("raw/{}", digest.as_str()),
        source_url: "https://api.upbit.com/v1/candles/minutes/60".into(),
        fetched_at,
        persisted_at: fetched_at,
        http_status: 200,
        remaining_req: None,
        raw_sha256: digest.clone(),
        compressed_sha256: digest,
        raw_bytes: u64::try_from(label.len()).expect("fixture label length fits u64"),
        compressed_bytes: u64::try_from(label.len()).expect("fixture label length fits u64"),
        origin: MarketDataOrigin::ExchangeObserved,
        transport: None,
    }
}

#[test]
fn cold_sql_pins_keep_warm_cache_bounds_and_report_raw_revisions() -> Result<(), LabError> {
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let mut canonical_rows = (0..=20)
        .map(|hour| {
            let open = format!("2026-01-01T{hour:02}:00:00Z");
            rest_observation(
                &state_frame(&open, "100", "1")?,
                &format!("canonical-row-{hour}"),
            )
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    let canonical_one = canonical_rows[1].clone();
    let canonical_nine = canonical_rows[9].clone();
    let revision_one = rest_observation(
        &state_frame("2026-01-01T01:00:00Z", "101", "1")?,
        "raw-revision-one",
    )?;
    let revision_nine = rest_observation(
        &state_frame("2026-01-01T09:00:00Z", "102", "1")?,
        "raw-revision-nine",
    )?;
    canonical_rows[1] = revision_one;
    canonical_rows[9] = revision_nine;

    let fetched_at = time("2026-01-01T22:00:01Z")?;
    let mut cache = FeedCache::new(32);
    cache.store_rest_snapshot(
        &subscription,
        rest_raw("warm-window", fetched_at),
        &canonical_rows[10..],
        true,
    );
    cache.confirm_rest_snapshot(&subscription, &canonical_rows[10..])?;

    let sql_pins = vec![canonical_one.clone(), canonical_nine.clone()];
    let revision = cache.pin_rest_snapshot_with_provider_absence(
        &subscription,
        fetched_at,
        &mut canonical_rows,
        &[],
        &sql_pins,
    )?;
    assert_eq!(revision, Some((2, canonical_nine.candle.open_time_utc)));
    assert_eq!(canonical_rows[1].id, canonical_one.id);
    assert_eq!(canonical_rows[9].id, canonical_nine.id);
    assert!(cache.is_bootstrapped(&subscription));
    assert_eq!(cache.cached_prefix(&subscription, 32).1.len(), 11);

    // The pre-existing complete REST range still rejects an omitted slot even
    // when an absence witness covers the incoming structural gap.
    let span = crate::contracts::ProviderAbsenceSpan {
        proof_id: ContentHash::of_bytes(b"cache-gap-fixture"),
        market: subscription.market.clone(),
        interval: subscription.interval,
        start_utc: time("2026-01-01T10:00:00Z")?,
        end_utc: time("2026-01-01T11:00:00Z")?,
        pre_anchor: crate::contracts::ProviderAbsenceAnchor {
            observation_id: canonical_rows[9].id.clone(),
            open_time_utc: canonical_rows[9].candle.open_time_utc,
            content_digest: canonical_rows[9].content_digest.clone(),
        },
        post_anchor: crate::contracts::ProviderAbsenceAnchor {
            observation_id: canonical_rows[11].id.clone(),
            open_time_utc: canonical_rows[11].candle.open_time_utc,
            content_digest: canonical_rows[11].content_digest.clone(),
        },
        snapshots: [
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::from_seed("cache-gap-read-one"),
                fetched_at_utc: time("2026-01-01T22:00:01Z")?,
                body_digest: ContentHash::of_bytes(b"same fixture response"),
            },
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::from_seed("cache-gap-read-two"),
                fetched_at_utc: time("2026-01-01T22:00:02Z")?,
                body_digest: ContentHash::of_bytes(b"same fixture response"),
            },
        ],
    };
    let mut missing_warm_slot = canonical_rows
        .into_iter()
        .enumerate()
        .filter_map(|(index, row)| (index != 10).then_some(row))
        .collect::<Vec<_>>();
    assert!(matches!(
        cache.pin_rest_snapshot_with_provider_absence(
            &subscription,
            time("2026-01-01T22:00:02Z")?,
            &mut missing_warm_slot,
            &[span],
            &sql_pins,
        ),
        Err(LabError::DataCorrupt(_))
    ));
    Ok(())
}

#[test]
fn provider_clock_skew_tolerates_bounded_forward_drift_and_rejects_excessive_future_timestamps()
-> Result<(), LabError> {
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let rest_row = rest_observation(
        &state_frame("2026-01-01T00:00:00Z", "100", "1")?,
        "rest-bootstrap-row",
    )?;
    let fetched_at = time("2026-01-01T01:00:01Z")?;
    let mut cache = FeedCache::new(8);
    cache.store_rest_snapshot(
        &subscription,
        rest_raw("rest-bootstrap", fetched_at),
        std::slice::from_ref(&rest_row),
        true,
    );
    cache.confirm_rest_snapshot(&subscription, std::slice::from_ref(&rest_row))?;

    let mut minor_forward_skew = state_frame("2026-01-01T01:00:00Z", "101", "1")?;
    minor_forward_skew.received_at = time("2026-01-01T01:00:02Z")?;
    minor_forward_skew.provider_at = time("2026-01-01T01:00:05Z")?;
    cache.apply_frame(
        minor_forward_skew,
        b"{}".to_vec(),
        transport(1, 1, "2026-01-01T01:00:02Z")?,
    );
    let readiness = cache.subscription_readiness(&subscription, time("2026-01-01T01:00:03Z")?);
    assert!(readiness.ready);
    assert!(readiness.blockers.is_empty());

    let mut excessive_forward_skew = state_frame("2026-01-01T01:00:00Z", "102", "2")?;
    excessive_forward_skew.received_at = time("2026-01-01T01:00:02Z")?;
    excessive_forward_skew.provider_at = time("2026-01-01T01:00:35Z")?;
    cache.apply_frame(
        excessive_forward_skew,
        b"{}".to_vec(),
        transport(1, 2, "2026-01-01T01:00:02Z")?,
    );
    let blocked = cache.subscription_readiness(&subscription, time("2026-01-01T01:00:03Z")?);
    assert!(!blocked.ready);
    assert!(
        blocked
            .blockers
            .contains(&crate::contracts::RealtimeReadinessBlocker::ProviderClockInvalid)
    );
    Ok(())
}

fn state_frame(open_at: &str, close: &str, volume: &str) -> Result<ValidatedCandleFrame, LabError> {
    let open_time = time(open_at)?;
    let interval = CandleInterval::H1;
    let open = PriceKrw::new(Decimal::from_str_exact("100")?)?;
    let high = PriceKrw::new(Decimal::from_str_exact("110")?)?;
    let low = PriceKrw::new(Decimal::from_str_exact("90")?)?;
    let close = PriceKrw::new(Decimal::from_str_exact(close)?)?;
    let open_timestamp = open_time.0.timestamp();
    let provider_at = UtcTimestamp(
        chrono::DateTime::<chrono::Utc>::from_timestamp(open_timestamp + 30, 0)
            .ok_or_else(|| LabError::InvalidConfig("state fixture timestamp is invalid".into()))?,
    );
    Ok(ValidatedCandleFrame {
        subscription: PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, interval),
        candle: crate::contracts::CandleRecord {
            market: "KRW-BTC".into(),
            interval,
            open_time_utc: open_time,
            close_time_utc: UtcTimestamp(open_time.0 + interval.duration()),
            open,
            high,
            low,
            close,
            volume: AssetQuantity::new(Decimal::from_str_exact(volume)?)?,
            quote_turnover: QuoteAmount::new(Decimal::from_str_exact("100")?)?,
            completed: false,
        },
        provider_at,
        received_at: UtcTimestamp(
            chrono::DateTime::<chrono::Utc>::from_timestamp(open_timestamp + 31, 0).ok_or_else(
                || LabError::InvalidConfig("state receipt timestamp is invalid".into()),
            )?,
        ),
        stream_kind: CandleStreamKind::Realtime,
    })
}

fn transport(
    epoch: u64,
    sequence: u64,
    received_at: &str,
) -> Result<RawWebSocketTransport, LabError> {
    Ok(RawWebSocketTransport {
        connection_epoch: epoch,
        message_sequence: sequence,
        provider_at: Some(time(received_at)?),
        received_at: time(received_at)?,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "the helper mirrors distinct typed fields in the Upbit candle wire fixture"
)]
fn candle_frame(
    stream_type: &str,
    code: &str,
    open_at: &str,
    opening_price: &str,
    high_price: &str,
    low_price: &str,
    trade_price: &str,
    volume: &str,
    quote_turnover: &str,
    provider_timestamp_ms: i64,
) -> String {
    format!(
        r#"{{"type":"{stream_type}","code":"{code}","candle_date_time_utc":"{open_at}","opening_price":{opening_price},"high_price":{high_price},"low_price":{low_price},"trade_price":{trade_price},"candle_acc_trade_volume":{volume},"candle_acc_trade_price":{quote_turnover},"timestamp":{provider_timestamp_ms},"stream_type":"REALTIME"}}"#
    )
}

fn test_candle() -> Result<String, LabError> {
    let at = UtcTimestamp::parse_rfc3339("2026-01-01T00:30:00Z")?
        .0
        .timestamp_millis();
    Ok(candle_frame(
        "candle.60m",
        "KRW-BTC",
        "2026-01-01T00:00:00",
        "100",
        "110",
        "90",
        "105",
        "2.5",
        "250",
        at,
    ))
}

fn local_endpoint(address: SocketAddr) -> String {
    format!("ws://{address}/websocket/v1")
}

async fn next_text<S>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
) -> Result<String, TestError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        match tokio::time::timeout(Duration::from_secs(2), socket.next()).await? {
            Some(Ok(Message::Text(text))) => return Ok(text.to_string()),
            Some(Ok(_)) => {}
            Some(Err(error)) => return Err(Box::new(error)),
            None => return Err(io::Error::other("WebSocket closed before subscription").into()),
        }
    }
}

async fn next_ping<S>(
    socket: &mut tokio_tungstenite::WebSocketStream<S>,
) -> Result<Vec<u8>, TestError>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        match tokio::time::timeout(Duration::from_secs(2), socket.next()).await? {
            Some(Ok(Message::Ping(payload))) => return Ok(payload.to_vec()),
            Some(Ok(_)) => {}
            Some(Err(error)) => return Err(Box::new(error)),
            None => return Err(io::Error::other("WebSocket closed before heartbeat").into()),
        }
    }
}

async fn wait_for(condition: impl Fn() -> bool) -> Result<(), TestError> {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !condition() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    Ok(())
}

struct TestRoot(std::path::PathBuf);

impl TestRoot {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "backcraft-public-ws-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

fn time(value: &str) -> Result<UtcTimestamp, LabError> {
    UtcTimestamp::parse_rfc3339(value)
}

fn read_raw_metadata(
    root: &std::path::Path,
    id: &crate::contracts::RawObjectId,
) -> io::Result<RawObjectRef> {
    let raw_root = root.join("raw");
    for shard in std::fs::read_dir(raw_root)? {
        let shard = shard?;
        for object in std::fs::read_dir(shard.path())? {
            let object = object?;
            let metadata = std::fs::read(object.path().join("metadata.json"))?;
            let raw: RawObjectRef = serde_json::from_slice(&metadata).map_err(io::Error::other)?;
            if &raw.id == id {
                return Ok(raw);
            }
        }
    }
    Err(io::Error::other("raw metadata not found"))
}

#[tokio::test]
async fn cold_context_restores_consumer_and_source_watermark_without_marking_ready()
-> Result<(), TestError> {
    let root = TestRoot::new("cold-dual-watermark")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let (accepted, middle, watermark) = owner
        .handle()
        .call("seed_dual_watermark", |store| {
            let market = MarketId::parse_upbit("KRW-BTC")?;
            let interval = CandleInterval::H1;
            let at = time("2026-01-01T03:00:01Z")?;
            let (raw, rows) = recovery_fixture_page(
                store,
                &[
                    "2026-01-01T02:00:00",
                    "2026-01-01T01:00:00",
                    "2026-01-01T00:00:00",
                ],
                at,
            )?;
            store.record_provider_feed_recovery_page(
                backcraft_storage::storage::PersistedProviderRecoveryPage {
                    raw,
                    market: market.clone(),
                    interval,
                    requested_to: None,
                    seed_anchor: Some(ProviderAbsenceAnchor {
                        observation_id: rows[0].id.clone(),
                        open_time_utc: rows[0].candle.open_time_utc,
                        content_digest: rows[0].content_digest.clone(),
                    }),
                    target_count: 3,
                    observations: rows.clone(),
                    pending_absence_confirmation: false,
                    as_of_utc: at,
                },
            )?;
            store.confirm_provider_feed_recovery_window(&market, interval, &rows[..1], at)?;
            store.confirm_provider_feed_recovery_window(&market, interval, &rows[2..], at)?;
            Ok((rows[0].clone(), rows[1].clone(), rows[2].clone()))
        })
        .await?;
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture("ws://127.0.0.1:1/websocket/v1")?,
    )?;
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let (_, _, _, consumer) = feed.provider_recovery_context(&subscription).await?;
    let revised = rest_observation(
        &state_frame("2026-01-01T02:00:00Z", "99", "1")?,
        "revised-durable-source-tip",
    )?;
    let mut rows = vec![accepted.clone(), middle.clone(), revised];
    feed.with_cache(|cache| {
        cache.seed_accepted_observation(
            &subscription,
            consumer.ok_or_else(|| LabError::DataCorrupt("consumer anchor missing".into()))?,
        )?;
        cache.pin_rest_snapshot_with_provider_absence(
            &subscription,
            time("2026-01-01T03:00:03Z")?,
            &mut rows,
            &[],
            &[],
        )?;
        Ok(())
    })?;
    assert_eq!(rows[0].id, accepted.id);
    assert_eq!(rows[1].id, middle.id);
    assert_eq!(rows[2].id, watermark.id);
    assert_eq!(rows[2].content_digest, watermark.content_digest);
    assert!(!feed.with_cache(|cache| Ok(cache.is_bootstrapped(&subscription)))?);
    assert!(!feed.is_ready(&subscription.market, subscription.interval));
    feed.confirm_provider_recovery_window(&subscription, &rows[2..])
        .await?;
    runtime.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

fn recovery_fixture_page(
    store: &mut backcraft_storage::storage::Store,
    opens: &[&str],
    at: UtcTimestamp,
) -> Result<(RawObjectRef, Vec<CandleObservation>), LabError> {
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let body = serde_json::to_vec(
        &opens
            .iter()
            .map(|open| {
                serde_json::json!({
                    "market":"KRW-BTC","candle_date_time_utc":open,
                    "opening_price":100,"high_price":101,"low_price":99,"trade_price":100,
                    "candle_acc_trade_volume":1,"candle_acc_trade_price":100
                })
            })
            .collect::<Vec<_>>(),
    )?;
    let published = store.publish_raw(backcraft_storage::storage::RawObjectInput {
        source_url: "http://127.0.0.1:1/v1/candles/minutes/60?market=KRW-BTC&count=200".into(),
        fetched_at: at,
        persisted_at: at,
        http_status: 200,
        remaining_req: None,
        origin: crate::contracts::MarketDataOrigin::SyntheticTestOnly,
        body,
    })?;
    store.catalog_raw(&published.object)?;
    let rows = backcraft_market::upbit_candles::decode_candles(
        &published.body,
        &market,
        CandleInterval::H1,
        at,
    )?
    .into_iter()
    .rev()
    .map(|candle| {
        let digest = observation_digest(&candle)?;
        Ok(CandleObservation {
            id: crate::contracts::ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: vec![published.object.id.clone()],
            constituent_ids: vec![],
        })
    })
    .collect::<Result<Vec<_>, LabError>>()?;
    Ok((published.object, rows))
}

#[test]
fn completed_cold_seed_tracks_current_consumers_without_rescanning_old_bootstrap()
-> Result<(), TestError> {
    let anchor = |at: &str| -> Result<ProviderAbsenceAnchor, LabError> {
        Ok(ProviderAbsenceAnchor {
            observation_id: crate::contracts::ObservationId::from_seed(at),
            open_time_utc: time(at)?,
            content_digest: crate::contracts::ContentHash::of_bytes(at.as_bytes()),
        })
    };
    let historical = anchor("2025-01-01T00:00:00Z")?;
    let current = anchor("2025-04-01T00:00:00Z")?;
    let watermark = anchor("2025-04-01T00:05:00Z")?;
    let cursor = ProviderFeedRecoveryCursor {
        market: MarketId::parse_upbit("KRW-BTC")?,
        interval: CandleInterval::M5,
        progress: crate::contracts::ProviderFeedRecoveryProgress {
            accepted_anchor: Some(historical.clone()),
            next_page_to_utc: None,
            pages_scanned: 1,
            rows_scanned: 200,
            page_limit: 64,
            row_limit: 12_800,
            pending_absence_confirmation: false,
        },
        target_count: 199,
        started_at_utc: historical.open_time_utc,
        last_recovered_tip: Some(watermark.clone()),
    };
    let selected = completed_provider_backfill_anchor(&cursor, Some(current.clone()))?
        .ok_or("missing current consumer boundary")?;
    assert_eq!(selected, current);
    assert!((watermark.open_time_utc.0 - historical.open_time_utc.0).num_minutes() / 5 > 12_800);
    assert_eq!(
        (watermark.open_time_utc.0 - selected.open_time_utc.0).num_minutes() / 5,
        1
    );
    assert_eq!(
        completed_provider_backfill_anchor(&cursor, Some(historical.clone()))?,
        Some(historical.clone())
    );
    assert_eq!(
        completed_provider_backfill_anchor(&cursor, None)?,
        Some(historical.clone())
    );
    let mut incomplete = cursor.clone();
    incomplete.progress.next_page_to_utc = Some(current.open_time_utc);
    assert_eq!(
        cursor_backfill_anchor(&incomplete),
        Some(historical.clone())
    );
    assert!(matches!(
        completed_provider_backfill_anchor(&incomplete, Some(current)),
        Err(LabError::Conflict(_))
    ));
    assert_eq!(cursor.progress.accepted_anchor, Some(historical));
    assert_eq!(cursor.last_recovered_tip, Some(watermark));
    Ok(())
}

#[tokio::test]
async fn shared_consumers_keep_the_in_progress_recovery_target() -> Result<(), TestError> {
    let root = TestRoot::new("shared-recovery-target")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let (first, first_rows, second, second_rows) = owner
        .handle()
        .call("shared_recovery_pages", |store| {
            let opens = ["2026-01-01T03:00:00", "2026-01-01T00:00:00"];
            let (first, rows) =
                recovery_fixture_page(store, &opens, time("2026-01-01T04:00:01Z")?)?;
            let (second, second_rows) =
                recovery_fixture_page(store, &opens, time("2026-01-01T04:00:02Z")?)?;
            Ok((first, rows, second, second_rows))
        })
        .await?;
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture("ws://127.0.0.1:1/websocket/v1")?,
    )?;
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    assert!(matches!(
        feed.prepare_provider_observations(ProviderRecoveryPage {
            subscription: &subscription,
            raw: &first,
            observations: &first_rows,
            cursor_before: None,
            seed_anchor: None,
            requested_to: None,
            target_count: 199,
        })
        .await,
        Err(LabError::BlockedEvidence(_))
    ));
    let cursor = owner
        .handle()
        .call("read_shared_recovery_cursor", |store| {
            store.provider_feed_recovery_cursor(
                &MarketId::parse_upbit("KRW-BTC")?,
                CandleInterval::H1,
            )
        })
        .await?
        .ok_or("missing shared cursor")?;
    assert_eq!(cursor.target_count, 199);
    // The automation reader needs only two output bars while the coordinator's
    // already-admitted recovery is still filling its larger bootstrap target.
    assert!(
        matches!(feed.prepare_provider_observations(ProviderRecoveryPage {
        subscription:&subscription,raw:&second,observations:&second_rows,cursor_before:Some(cursor),
        seed_anchor:None,requested_to:None,target_count:2,
    }).await,Err(LabError::BlockedEvidence(reason)) if reason.contains("PUBLIC_FEED_BACKFILL_IN_PROGRESS"))
    );
    let cursor = owner
        .handle()
        .call("read_continued_shared_cursor", |store| {
            store.provider_feed_recovery_cursor(
                &MarketId::parse_upbit("KRW-BTC")?,
                CandleInterval::H1,
            )
        })
        .await?
        .ok_or("missing continued cursor")?;
    assert_eq!(cursor.target_count, 199);
    assert_eq!(cursor.progress.pages_scanned, 2);
    runtime.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

#[test]
fn accepted_singleton_pins_do_not_expand_the_complete_rest_window() -> Result<(), LabError> {
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let rows = (0..5)
        .map(|hour| {
            rest_observation(
                &state_frame(&format!("2026-01-01T0{hour}:00:00Z"), "100", "1")?,
                "window-fixture",
            )
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    let at = time("2026-01-01T05:00:01Z")?;
    let mut complete = FeedCache::new(4);
    complete.store_rest_snapshot(
        &subscription,
        rest_raw("complete-window", at),
        &rows[2..],
        true,
    );
    complete.seed_accepted_observation(&subscription, rows[0].clone())?;
    let mut older = rows[1..].to_vec();
    complete.pin_rest_snapshot(&subscription, at, &mut older)?;
    assert_eq!(older[0].id, rows[1].id);
    // An observed singleton outside the retained window does not assert that
    // every intermediate slot was retained. A hole inside a complete window
    // still requires fail-closed handling (provider-proof contradiction is upstream).
    let mut sparse = FeedCache::new(4);
    sparse.store_rest_snapshot(
        &subscription,
        rest_raw("known-sparse-window", at),
        &[rows[2].clone(), rows[4].clone()],
        true,
    );
    let mut unexplained = rows[2..].to_vec();
    assert!(
        matches!(sparse.pin_rest_snapshot(&subscription,at,&mut unexplained),Err(LabError::DataCorrupt(reason)) if reason.contains("unexplained accepted-history slot"))
    );
    Ok(())
}

#[test]
fn warm_rest_window_allows_a_contiguous_new_tail_but_rejects_future_holes() -> Result<(), LabError>
{
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let rows = (0..=4)
        .map(|hour| {
            rest_observation(
                &state_frame(&format!("2026-01-01T0{hour}:00:00Z"), "100", "1")?,
                "rollover-window",
            )
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    let fetched_at = time("2026-01-01T05:00:01Z")?;
    let mut cache = FeedCache::new(8);
    cache.store_rest_snapshot(
        &subscription,
        rest_raw("rollover-window", fetched_at),
        &rows[..=2],
        true,
    );
    cache.confirm_rest_snapshot(&subscription, &rows[..=2])?;

    let mut rolling = rows[1..=3].to_vec();
    cache.pin_rest_snapshot_with_provider_absence(
        &subscription,
        fetched_at,
        &mut rolling,
        &[],
        &[],
    )?;
    assert_eq!(
        rolling.last().map(|row| row.id.clone()),
        Some(rows[3].id.clone())
    );
    assert_eq!(cache.cached_prefix(&subscription, 8).1.len(), 3);

    let mut unexplained_future_hole = vec![rows[2].clone(), rows[4].clone()];
    assert!(matches!(
        cache.pin_rest_snapshot_with_provider_absence(
            &subscription,
            fetched_at,
            &mut unexplained_future_hole,
            &[],
            &[],
        ),
        Err(LabError::DataGap(_))
    ));
    Ok(())
}

#[tokio::test]
async fn confirmed_feed_refresh_uses_the_current_window_after_bootstrap_pages_age_out()
-> Result<(), TestError> {
    let root = TestRoot::new("completed-recovery-window")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let (latest, latest_rows) = owner
        .handle()
        .call("seed_aged_bootstrap_pages", |store| {
            let market = MarketId::parse_upbit("KRW-BTC")?;
            let interval = CandleInterval::H1;
            let at = time("2026-02-01T00:00:01Z")?;
            let base = time("2026-01-01T00:00:00Z")?;
            let page =
                |store: &mut backcraft_storage::storage::Store, start: i64, at: UtcTimestamp| {
                    let opens = (start..start + 200)
                        .rev()
                        .map(|hour| {
                            (base.0 + chrono::Duration::hours(hour))
                                .format("%Y-%m-%dT%H:%M:%S")
                                .to_string()
                        })
                        .collect::<Vec<_>>();
                    recovery_fixture_page(
                        store,
                        &opens.iter().map(String::as_str).collect::<Vec<_>>(),
                        at,
                    )
                };
            let (raw, initial) = page(store, 0, at)?;
            store.record_provider_feed_recovery_page(
                backcraft_storage::storage::PersistedProviderRecoveryPage {
                    raw,
                    market: market.clone(),
                    interval,
                    requested_to: None,
                    seed_anchor: None,
                    target_count: 199,
                    observations: initial.clone(),
                    pending_absence_confirmation: false,
                    as_of_utc: at,
                },
            )?;
            store.confirm_provider_feed_recovery_window(&market, interval, &initial, at)?;
            // Normal reads can advance the confirmed tip repeatedly while the
            // original bootstrap page remains archived as durable evidence.
            let (_, advanced) = page(
                store,
                200,
                UtcTimestamp(at.0 + chrono::Duration::seconds(1)),
            )?;
            store.confirm_provider_feed_recovery_window(
                &market,
                interval,
                &advanced,
                UtcTimestamp(at.0 + chrono::Duration::seconds(1)),
            )?;
            page(
                store,
                201,
                UtcTimestamp(at.0 + chrono::Duration::seconds(2)),
            )
        })
        .await?;
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture("ws://127.0.0.1:1/websocket/v1")?,
    )?;
    let subscription =
        PublicMarketSubscription::new(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1);
    let cursor = owner
        .handle()
        .call("read_aged_bootstrap_cursor", |store| {
            store.provider_feed_recovery_cursor(
                &MarketId::parse_upbit("KRW-BTC")?,
                CandleInterval::H1,
            )
        })
        .await?
        .ok_or("missing completed cursor")?;
    let (rows, spans, _) = feed
        .prepare_provider_observations(ProviderRecoveryPage {
            subscription: &subscription,
            raw: &latest,
            observations: &latest_rows,
            seed_anchor: cursor_backfill_anchor(&cursor),
            cursor_before: Some(cursor),
            requested_to: None,
            target_count: 199,
        })
        .await?;
    validate_rest_snapshot(&rows, ProbeCount::try_from(199_u32)?, &spans)?;
    assert_eq!(rows.len(), latest_rows.len());
    assert_eq!(rows[0].id, latest_rows[0].id);
    runtime.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn cold_query_two_reuses_the_full_admitted_recovery_window() -> Result<(), TestError> {
    let root = TestRoot::new("query-two-full-source-window")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let interval = CandleInterval::H1;
    let seed_market = market.clone();
    let (current_raw, current_rows) = owner
        .handle()
        .call("seed_legacy_tip_only_source_window", move |store| {
            let (full_raw, full_rows) = recovery_fixture_page(
                store,
                &[
                    "2026-01-01T03:00:00",
                    "2026-01-01T02:00:00",
                    "2026-01-01T01:00:00",
                    "2026-01-01T00:00:00",
                ],
                time("2026-01-01T04:00:01Z")?,
            )?;
            let accepted = crate::contracts::ProviderAbsenceAnchor {
                observation_id: full_rows[0].id.clone(),
                open_time_utc: full_rows[0].candle.open_time_utc,
                content_digest: full_rows[0].content_digest.clone(),
            };
            let cursor = store.record_provider_feed_recovery_page(
                backcraft_storage::storage::PersistedProviderRecoveryPage {
                    raw: full_raw,
                    market: seed_market.clone(),
                    interval,
                    requested_to: None,
                    seed_anchor: Some(accepted),
                    target_count: 4,
                    observations: full_rows.clone(),
                    pending_absence_confirmation: false,
                    as_of_utc: time("2026-01-01T04:00:02Z")?,
                },
            )?;
            assert!(cursor.is_complete());
            store.confirm_provider_feed_recovery_window(
                &seed_market,
                interval,
                &full_rows[3..],
                time("2026-01-01T04:00:02Z")?,
            )?;
            recovery_fixture_page(
                store,
                &["2026-01-01T03:00:00", "2026-01-01T02:00:00"],
                time("2026-01-01T04:00:03Z")?,
            )
        })
        .await?;
    let cursor_market = market.clone();
    let cursor = owner
        .handle()
        .call("read_query_two_complete_cursor", move |store| {
            store.provider_feed_recovery_cursor(&cursor_market, interval)
        })
        .await?
        .ok_or("missing complete legacy source cursor")?;
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture("ws://127.0.0.1:1/websocket/v1")?,
    )?;
    let subscription = PublicMarketSubscription::new(market.clone(), interval);
    let (recovered, spans, _) = feed
        .prepare_provider_observations(ProviderRecoveryPage {
            subscription: &subscription,
            raw: &current_raw,
            observations: &current_rows,
            cursor_before: Some(cursor.clone()),
            seed_anchor: cursor_backfill_anchor(&cursor),
            requested_to: None,
            target_count: 2,
        })
        .await?;
    validate_rest_snapshot(&recovered, ProbeCount::try_from(2_u32)?, &spans)?;
    assert_eq!(recovered.len(), 4);
    assert_eq!(
        recovered[0].candle.open_time_utc,
        time("2026-01-01T00:00:00Z")?
    );
    assert_eq!(
        recovered[3].candle.open_time_utc,
        time("2026-01-01T03:00:00Z")?
    );
    let stored = owner
        .handle()
        .call("read_repaired_query_two_source_rows", move |store| {
            store.provider_feed_recovery_observations(&market, interval, cursor.started_at_utc)
        })
        .await?;
    assert_eq!(stored.len(), 4);
    runtime.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn cold_advanced_watermark_backfills_from_the_original_consumer_not_the_newer_source_seed()
-> Result<(), TestError> {
    let root = TestRoot::new("advanced-source-missing-consumer-history")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let interval = CandleInterval::H1;
    let (raw, rows, accepted, old_epoch) = owner
        .handle()
        .call("seed_advanced_legacy_source", move |store| {
            let market = MarketId::parse_upbit("KRW-BTC")?;
            let at = time("2026-01-01T06:00:01Z")?;
            let (archived_raw, archived_rows) = recovery_fixture_page(
                store,
                &[
                    "2026-01-01T03:00:00",
                    "2026-01-01T02:00:00",
                    "2026-01-01T01:00:00",
                    "2026-01-01T00:00:00",
                ],
                at,
            )?;
            let (raw, rows) = recovery_fixture_page(
                store,
                &[
                    "2026-01-01T05:00:00",
                    "2026-01-01T04:00:00",
                    "2026-01-01T03:00:00",
                    "2026-01-01T02:00:00",
                    "2026-01-01T01:00:00",
                    "2026-01-01T00:00:00",
                ],
                time("2026-01-01T06:00:03Z")?,
            )?;
            let anchor = |row: &CandleObservation| crate::contracts::ProviderAbsenceAnchor {
                observation_id: row.id.clone(),
                open_time_utc: row.candle.open_time_utc,
                content_digest: row.content_digest.clone(),
            };
            store.record_provider_feed_recovery_page(
                backcraft_storage::storage::PersistedProviderRecoveryPage {
                    raw: archived_raw,
                    market: market.clone(),
                    interval,
                    requested_to: None,
                    seed_anchor: Some(anchor(&rows[0])),
                    target_count: 2,
                    observations: archived_rows.clone(),
                    pending_absence_confirmation: false,
                    as_of_utc: at,
                },
            )?;
            store.confirm_provider_feed_recovery_window(
                &market,
                interval,
                &archived_rows[..1],
                at,
            )?;
            store.confirm_provider_feed_recovery_window(
                &market,
                interval,
                &archived_rows[3..4],
                at,
            )?;
            // A later archived epoch starts from the advanced source boundary, while
            // the protected paper consumer still accepts the original 00:00 candle.
            let (newer_raw, newer_rows) = recovery_fixture_page(
                store,
                &["2026-01-01T03:00:00"],
                time("2026-01-01T06:00:02Z")?,
            )?;
            let cursor = store.record_provider_feed_recovery_page(
                backcraft_storage::storage::PersistedProviderRecoveryPage {
                    raw: newer_raw,
                    market: market.clone(),
                    interval,
                    requested_to: None,
                    seed_anchor: Some(anchor(&rows[3])),
                    target_count: 2,
                    observations: newer_rows,
                    pending_absence_confirmation: false,
                    as_of_utc: time("2026-01-01T06:00:02Z")?,
                },
            )?;
            store.confirm_provider_feed_recovery_window(
                &market,
                interval,
                &rows[5..],
                time("2026-01-01T06:00:03Z")?,
            )?;
            assert!(store.provider_feed_history_needs_backfill(
                &market,
                interval,
                &anchor(&rows[0]),
                &anchor(&rows[5]),
            )?);
            assert!(
                store
                    .repair_provider_feed_recovery_window(
                        &market,
                        interval,
                        cursor.started_at_utc,
                        UtcTimestamp::now(),
                    )?
                    .is_none(),
                "an old archive cannot falsely bridge the advanced watermark"
            );
            Ok((raw, rows.clone(), anchor(&rows[0]), cursor.started_at_utc))
        })
        .await?;
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture("ws://127.0.0.1:1/websocket/v1")?,
    )?;
    let subscription = PublicMarketSubscription::new(market.clone(), interval);
    let cursor_market = market.clone();
    let cursor = owner
        .handle()
        .call("read_advanced_source_cursor", move |store| {
            store.provider_feed_recovery_cursor(&cursor_market, interval)
        })
        .await?
        .ok_or("missing advanced source cursor")?;
    assert_ne!(cursor.progress.accepted_anchor, Some(accepted.clone()));
    let (recovered, spans, progress) = feed
        .prepare_provider_observations(ProviderRecoveryPage {
            subscription: &subscription,
            raw: &raw,
            observations: &rows,
            cursor_before: Some(cursor),
            seed_anchor: Some(accepted.clone()),
            requested_to: None,
            target_count: 2,
        })
        .await?;
    assert_eq!(progress.accepted_anchor, Some(accepted.clone()));
    assert_eq!(
        recovered.len(),
        6,
        "query-two cannot truncate actual recovery history"
    );
    assert!(spans.is_empty());
    let recovered_copy = recovered.clone();
    owner
        .handle()
        .call("publish_full_advanced_source_history", move |store| {
            let market = MarketId::parse_upbit("KRW-BTC")?;
            store.confirm_provider_feed_recovery_window(
                &market,
                interval,
                &recovered_copy,
                UtcTimestamp::now(),
            )?;
            let cursor = store
                .provider_feed_recovery_cursor(&market, interval)?
                .ok_or_else(|| LabError::DataCorrupt("missing recovered cursor".into()))?;
            assert_ne!(cursor.started_at_utc, old_epoch);
            let watermark = cursor
                .last_recovered_tip
                .as_ref()
                .ok_or_else(|| LabError::DataCorrupt("missing recovered watermark".into()))?;
            assert_eq!(watermark.observation_id, recovered_copy[5].id);
            assert!(
                !store.provider_feed_history_needs_backfill(
                    &market, interval, &accepted, watermark
                )?
            );
            assert_eq!(
                store
                    .canonical_provider_feed_observations(&market, interval, &recovered_copy)?
                    .len(),
                6
            );
            assert_eq!(
                store
                    .provider_feed_recovery_observations(&market, interval, old_epoch)?
                    .len(),
                1,
                "original archived epoch remains unchanged"
            );
            Ok(())
        })
        .await?;
    runtime.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

fn m1_recovery_fixture_page(
    store: &mut backcraft_storage::storage::Store,
    start_open: UtcTimestamp,
    count: i64,
    at: UtcTimestamp,
    requested_to: Option<UtcTimestamp>,
) -> Result<(RawObjectRef, Vec<CandleObservation>), LabError> {
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let body = serde_json::to_vec(
        &(0..count)
            .rev()
            .map(|offset| {
                let open = (start_open.0 + chrono::Duration::minutes(offset))
                    .format("%Y-%m-%dT%H:%M:%S")
                    .to_string();
                serde_json::json!({
                    "market":"KRW-BTC","candle_date_time_utc":open,
                    "opening_price":100,"high_price":101,"low_price":99,"trade_price":100,
                    "candle_acc_trade_volume":1,"candle_acc_trade_price":100
                })
            })
            .collect::<Vec<_>>(),
    )?;
    let cursor = requested_to.map_or_else(String::new, |to| format!("&to={}", to.to_rfc3339()));
    let published = store.publish_raw(backcraft_storage::storage::RawObjectInput {
        source_url: format!(
            "http://127.0.0.1:1/v1/candles/minutes/1?market=KRW-BTC&count=200{cursor}"
        ),
        fetched_at: at,
        persisted_at: at,
        http_status: 200,
        remaining_req: None,
        origin: crate::contracts::MarketDataOrigin::SyntheticTestOnly,
        body,
    })?;
    store.catalog_raw(&published.object)?;
    let rows = backcraft_market::upbit_candles::decode_candles(
        &published.body,
        &market,
        CandleInterval::M1,
        at,
    )?
    .into_iter()
    .rev()
    .map(|candle| {
        let digest = observation_digest(&candle)?;
        Ok(CandleObservation {
            id: crate::contracts::ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: vec![published.object.id.clone()],
            constituent_ids: vec![],
        })
    })
    .collect::<Result<Vec<_>, LabError>>()?;
    Ok((published.object, rows))
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn unbootstrapped_m1_paper_session_ignores_dormant_and_wedged_cursors_while_active_old_anchor_fails_closed()
-> Result<(), TestError> {
    use crate::contracts::{
        AssetQuantity, BasisPoints, CostPolicy, ExecutionPolicy, PaperMarketRuleScenario,
        PaperMarketStart, PaperSessionWrite, PolicyDefinition, PolicyProgram, PolicySignalExpiry,
        PolicyTarget, PolicyWrite, PriceKrw, QuoteAmount, RequestId, RulesProgram, TickBand,
        Weight,
    };
    use rust_decimal::Decimal;

    let root = TestRoot::new("unbootstrapped-m1-dormant-cursor")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let interval = CandleInterval::M1;
    let nov_open = time("2026-11-10T08:07:00Z")?;
    let nov_at = time("2026-11-10T11:27:05Z")?;
    let dec_open = time("2026-12-08T00:18:00Z")?;
    let dec_at = time("2026-12-08T03:38:05Z")?;

    let (nov_tip_anchor, nov_raw, nov_rows_saved, policy_ref, dec_raw, dec_rows) = owner
        .handle()
        .call(
            "seed_dormant_november_m1_cursor_and_new_december_session",
            move |store| {
                let market = MarketId::parse_upbit("KRW-BTC")?;
                let (nov_raw, nov_rows) =
                    m1_recovery_fixture_page(store, nov_open, 200, nov_at, None)?;
                let nov_first = &nov_rows[0];
                let nov_last = nov_rows
                    .last()
                    .ok_or_else(|| LabError::DataGap("empty fixture".into()))?;
                let first_anchor = ProviderAbsenceAnchor {
                    observation_id: nov_first.id.clone(),
                    open_time_utc: nov_first.candle.open_time_utc,
                    content_digest: nov_first.content_digest.clone(),
                };
                let tip_anchor = ProviderAbsenceAnchor {
                    observation_id: nov_last.id.clone(),
                    open_time_utc: nov_last.candle.open_time_utc,
                    content_digest: nov_last.content_digest.clone(),
                };
                store.record_provider_feed_recovery_page(
                    backcraft_storage::storage::PersistedProviderRecoveryPage {
                        raw: nov_raw.clone(),
                        market: market.clone(),
                        interval,
                        requested_to: None,
                        seed_anchor: Some(first_anchor),
                        target_count: 199,
                        observations: nov_rows.clone(),
                        pending_absence_confirmation: false,
                        as_of_utc: nov_at,
                    },
                )?;
                store
                    .confirm_provider_feed_recovery_window(&market, interval, &nov_rows, nov_at)?;

                let revision = store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("m1-dormant-cursor-policy")?,
                        definition: PolicyDefinition {
                            schema_version: "1.0".into(),
                            name: "m1_dormant_cursor_fixture".into(),
                            description: "verify fresh M1 session ignores dormant stopped cursor"
                                .into(),
                            program: PolicyProgram::Rules {
                                program: RulesProgram {
                                    condition_roles: Vec::new(),
                                    indicators: Vec::new(),
                                    states: Vec::new(),
                                    rules: Vec::new(),
                                    fallback: PolicyTarget::Hold,
                                    signal_expiry: PolicySignalExpiry::EndOfRange,
                                },
                            },
                        },
                    },
                    dec_at,
                )?;
                let policy_ref = revision.snapshot.reference;
                let zero = BasisPoints::new(Decimal::ZERO)?;
                let started = store.paper_write(
                    &PaperSessionWrite::Start {
                        request_id: RequestId::new("start-fresh-december-m1")?,
                        policy_ref: policy_ref.clone(),
                        decision_interval: interval,
                        execution_resolution: interval,
                        latency_ms: 0,
                        execution: ExecutionPolicy::NextBarOpen {
                            participation_cap: Weight::new(Decimal::ONE)?,
                        },
                        markets: vec![PaperMarketStart {
                            market: market.clone(),
                            initial_cash: QuoteAmount::new(Decimal::from(10_000_000))?,
                            costs: CostPolicy {
                                buy_fee_bps: zero,
                                sell_fee_bps: zero,
                                maker_fee_bps: zero,
                                half_spread_bps: zero,
                                slippage_bps: zero,
                                impact_bps: zero,
                                assumption_label: "zero cost fixture".into(),
                                dynamic: None,
                            },
                            market_rules: PaperMarketRuleScenario::SimulatedScenario {
                                min_notional: QuoteAmount::new(Decimal::from(5_000))?,
                                quantity_step: AssetQuantity::new(Decimal::new(1, 8))?,
                                ticks: vec![TickBand {
                                    lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                                    tick: PriceKrw::new(Decimal::ONE)?,
                                }],
                                assumption_label: "SIMULATED_SCENARIO fixture".into(),
                            },
                        }],
                    },
                    dec_at,
                )?;
                assert_eq!(started.session.sequence, 0);
                assert_eq!(
                    store.active_feed_consumer_boundary(&market, interval)?,
                    backcraft_storage::storage::ActiveFeedConsumerBoundary::UnbootstrappedConsumers
                );
                let (dec_raw, dec_rows) =
                    m1_recovery_fixture_page(store, dec_open, 200, dec_at, None)?;
                Ok((tip_anchor, nov_raw, nov_rows, policy_ref, dec_raw, dec_rows))
            },
        )
        .await?;

    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture("ws://127.0.0.1:1/websocket/v1")?,
    )?;
    let subscription = PublicMarketSubscription::new(market.clone(), interval);

    // 1) Dormant completed cursor from 28 days (> 39,000 M1 bars) ago does not
    // force a brand-new unbootstrapped M1 paper session to backfill November.
    let (ctx_cursor, ctx_seed, ctx_to, ctx_pin) =
        feed.provider_recovery_context(&subscription).await?;
    assert!(ctx_cursor.is_some());
    assert!(ctx_seed.is_none());
    assert!(ctx_to.is_none());
    assert!(ctx_pin.is_none());
    assert!(
        feed.with_cache(|cache| Ok(cache.accepted_anchor(&subscription)))?
            .is_none(),
        "dormant stopped watermark must not pollute cold FeedCache"
    );
    let (bootstrapped_rows, spans, progress) = feed
        .prepare_provider_observations(ProviderRecoveryPage {
            subscription: &subscription,
            raw: &dec_raw,
            observations: &dec_rows,
            cursor_before: ctx_cursor,
            seed_anchor: ctx_seed,
            requested_to: ctx_to,
            target_count: 199,
        })
        .await?;
    validate_rest_snapshot(&bootstrapped_rows, ProbeCount::try_from(199_u32)?, &spans)?;
    assert_eq!(bootstrapped_rows.len(), 200);
    assert_eq!(progress.pages_scanned, 1);
    assert!(progress.next_page_to_utc.is_none());

    // 2) Simulate an already-wedged 64-page incomplete cursor chasing November 10:
    // while the only active M1 session is still unbootstrapped, it self-heals in 1 page;
    // once an active session actually accepts November 10, page 65 fails closed with RESOURCE_LIMIT.
    let wedged_next_to = time("2026-11-29T13:58:00Z")?;
    let nov_tip_for_wedge = nov_tip_anchor.clone();
    let (dec_raw_2, dec_rows_2, page_65_raw, page_65_rows) = owner
        .handle()
        .call("simulate_wedged_64_page_cursor", move |store| {
            let market = MarketId::parse_upbit("KRW-BTC")?;
            store.test_force_wedged_recovery_cursor(
                &market,
                interval,
                &nov_tip_for_wedge,
                wedged_next_to,
                64,
                12_799,
            )?;
            let second_at = time("2026-12-08T03:38:07Z")?;
            let (dec_raw_2, dec_rows_2) =
                m1_recovery_fixture_page(store, dec_open, 200, second_at, None)?;
            let page_65_open = UtcTimestamp(wedged_next_to.0 - chrono::Duration::minutes(200));
            let (page_65_raw, page_65_rows) = m1_recovery_fixture_page(
                store,
                page_65_open,
                200,
                second_at,
                Some(wedged_next_to),
            )?;
            Ok((dec_raw_2, dec_rows_2, page_65_raw, page_65_rows))
        })
        .await?;

    let (wedged_ctx_cursor, wedged_seed, wedged_to, wedged_pin) =
        feed.provider_recovery_context(&subscription).await?;
    assert!(wedged_ctx_cursor.is_none());
    assert!(wedged_seed.is_none());
    assert!(wedged_to.is_none());
    assert!(wedged_pin.is_none());
    let (healed_rows, _, healed_progress) = feed
        .prepare_provider_observations(ProviderRecoveryPage {
            subscription: &subscription,
            raw: &dec_raw_2,
            observations: &dec_rows_2,
            cursor_before: wedged_ctx_cursor,
            seed_anchor: wedged_seed,
            requested_to: wedged_to,
            target_count: 199,
        })
        .await?;
    assert_eq!(healed_rows.len(), 200);
    assert_eq!(healed_progress.pages_scanned, 1);
    assert!(healed_progress.next_page_to_utc.is_none());
    feed.confirm_provider_recovery_window(&subscription, &healed_rows)
        .await?;

    // 3) Fail-closed proof: if an active session actually accepted a November 10 bar
    // and 64 pages have already been scanned, page 65 MUST fail closed with RESOURCE_LIMIT.
    owner
        .handle()
        .call("verify_active_old_anchor_still_fails_closed_at_page_65", move |store| {
            let market = MarketId::parse_upbit("KRW-BTC")?;
            let zero = BasisPoints::new(Decimal::ZERO)?;
            let _old_session = store.paper_write(
                &PaperSessionWrite::Start {
                    request_id: RequestId::new("start-old-november-m1")?,
                    policy_ref,
                    decision_interval: interval,
                    execution_resolution: interval,
                    latency_ms: 0,
                    execution: ExecutionPolicy::NextBarOpen {
                        participation_cap: Weight::new(Decimal::ONE)?,
                    },
                    markets: vec![PaperMarketStart {
                        market: market.clone(),
                        initial_cash: QuoteAmount::new(Decimal::from(10_000_000))?,
                        costs: CostPolicy {
                            buy_fee_bps: zero,
                            sell_fee_bps: zero,
                            maker_fee_bps: zero,
                            half_spread_bps: zero,
                            slippage_bps: zero,
                            impact_bps: zero,
                            assumption_label: "zero cost fixture".into(),
                            dynamic: None,
                        },
                        market_rules: PaperMarketRuleScenario::SimulatedScenario {
                            min_notional: QuoteAmount::new(Decimal::from(5_000))?,
                            quantity_step: AssetQuantity::new(Decimal::new(1, 8))?,
                            ticks: vec![TickBand {
                                lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                                tick: PriceKrw::new(Decimal::ONE)?,
                            }],
                            assumption_label: "SIMULATED_SCENARIO fixture".into(),
                        },
                    }],
                },
                nov_open,
            )?;
            let _ = store.reconcile_running_paper_sessions(&[(nov_raw, nov_rows_saved)], nov_at)?;
            let backcraft_storage::storage::ActiveFeedConsumerBoundary::Accepted(accepted_nov) =
                store.active_feed_consumer_boundary(&market, interval)?
            else {
                return Err(LabError::Internal("expected accepted November boundary".into()));
            };
            assert_eq!(accepted_nov.open_time_utc, time("2026-11-10T11:25:00Z")?);
            store.test_force_wedged_recovery_cursor(
                &market,
                interval,
                &accepted_nov,
                wedged_next_to,
                64,
                12_799,
            )?;
            let err = store
                .record_provider_feed_recovery_page(backcraft_storage::storage::PersistedProviderRecoveryPage {
                    raw: page_65_raw,
                    market,
                    interval,
                    requested_to: Some(wedged_next_to),
                    seed_anchor: Some(accepted_nov),
                    target_count: 199,
                    observations: page_65_rows,
                    pending_absence_confirmation: false,
                    as_of_utc: time("2026-12-08T03:38:08Z")?,
                })
                .expect_err("active old consumer must fail closed at 64-page budget");
            assert!(
                matches!(&err, LabError::ResourceLimit(msg) if msg.contains("bounded public-feed recovery page/row budget exhausted")),
                "unexpected error: {err:?}"
            );
            Ok(())
        })
        .await?;

    runtime.shutdown().await?;
    owner.shutdown()?;
    Ok(())
}

fn orderbook_frame_json(
    code: &str,
    timestamp_ms: i64,
    total_ask_size: &str,
    total_bid_size: &str,
    units: &[(&str, &str, &str, &str)],
    stream_type: &str,
) -> String {
    let unit_entries = units
        .iter()
        .map(|(ask_p, bid_p, ask_s, bid_s)| {
            format!(
                r#"{{"ask_price":{ask_p},"bid_price":{bid_p},"ask_size":{ask_s},"bid_size":{bid_s}}}"#
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"type":"orderbook","code":"{code}","timestamp":{timestamp_ms},"total_ask_size":{total_ask_size},"total_bid_size":{total_bid_size},"orderbook_units":[{unit_entries}],"stream_type":"{stream_type}"}}"#
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "helper mirrors distinct Upbit WebSocket trade wire fields"
)]
fn trade_frame_json(
    code: &str,
    timestamp_ms: i64,
    trade_timestamp_ms: Option<i64>,
    trade_price: &str,
    trade_volume: &str,
    ask_bid: &str,
    prev_closing_price: &str,
    change: Option<&str>,
    change_price: &str,
    sequential_id: u64,
    best_ask_price: Option<&str>,
    best_bid_price: Option<&str>,
    stream_type: &str,
) -> String {
    let trade_ts_field = trade_timestamp_ms
        .map(|ts| format!(r#","trade_timestamp":{ts}"#))
        .unwrap_or_default();
    let change_field = change
        .map(|c| format!(r#","change":"{c}""#))
        .unwrap_or_default();
    let best_ask_field = best_ask_price
        .map(|p| format!(r#","best_ask_price":{p}"#))
        .unwrap_or_default();
    let best_bid_field = best_bid_price
        .map(|p| format!(r#","best_bid_price":{p}"#))
        .unwrap_or_default();
    format!(
        r#"{{"type":"trade","code":"{code}","timestamp":{timestamp_ms}{trade_ts_field},"trade_price":{trade_price},"trade_volume":{trade_volume},"ask_bid":"{ask_bid}","prev_closing_price":{prev_closing_price}{change_field},"change_price":{change_price},"sequential_id":{sequential_id}{best_ask_field}{best_bid_field},"stream_type":"{stream_type}"}}"#
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "single unit test verifies valid and fail-closed orderbook and trade frame decoding"
)]
#[test]
fn public_frame_decoder_handles_orderbook_suffix_and_signed_trade_frames() -> Result<(), LabError> {
    let received_at = time("2026-12-15T09:00:05Z")?;
    let ob_ts = time("2026-12-15T09:00:04Z")?.0.timestamp_millis();
    let ob_raw = orderbook_frame_json(
        "KRW-BTC.15",
        ob_ts,
        "10.5",
        "15.5",
        &[
            ("100050000", "99950000", "1.25", "2.75"),
            ("100100000", "99900000", "3.5", "4.25"),
        ],
        "REALTIME",
    );
    let ValidatedPublicFrame::Orderbook(book) = decode_public_frame(
        ob_raw.as_bytes(),
        received_at,
        65_536,
        MarketDataOrigin::SyntheticTestOnly,
    )?
    else {
        return Err(LabError::Internal("expected orderbook frame".into()));
    };
    assert_eq!(book.market, MarketId::parse_upbit("KRW-BTC")?);
    assert_eq!(book.best_ask_price.get(), Decimal::from(100_050_000));
    assert_eq!(book.best_bid_price.get(), Decimal::from(99_950_000));
    assert_eq!(book.mid_price_krw.get(), Decimal::from(100_000_000));
    assert_eq!(book.spread_krw.get(), Decimal::from(100_000));
    assert_eq!(book.spread_bps.get(), Decimal::from(10));
    assert_eq!(book.units.len(), 2);

    // Invalid code suffix and crossed book fail closed.
    let bad_suffix = orderbook_frame_json(
        "KRW-BTC.abc",
        ob_ts,
        "1",
        "1",
        &[("100050000", "99950000", "1", "1")],
        "REALTIME",
    );
    assert!(
        decode_public_frame(
            bad_suffix.as_bytes(),
            received_at,
            65_536,
            MarketDataOrigin::SyntheticTestOnly
        )
        .is_err()
    );
    let crossed = orderbook_frame_json(
        "KRW-BTC",
        ob_ts,
        "1",
        "1",
        &[("99900000", "99950000", "1", "1")],
        "REALTIME",
    );
    assert!(
        decode_public_frame(
            crossed.as_bytes(),
            received_at,
            65_536,
            MarketDataOrigin::SyntheticTestOnly
        )
        .is_err()
    );

    // Trade frame with FALL and unsigned change_price normalizes sign and uses trade_timestamp.
    let msg_ts = time("2026-12-15T09:00:04Z")?.0.timestamp_millis();
    let trade_ts = time("2026-12-15T09:00:03Z")?.0.timestamp_millis();
    let trade_raw = trade_frame_json(
        "KRW-BTC",
        msg_ts,
        Some(trade_ts),
        "99500000",
        "0.25",
        "ASK",
        "100000000",
        Some("FALL"),
        "500000",
        9_001,
        Some("99550000"),
        Some("99500000"),
        "REALTIME",
    );
    let ValidatedPublicFrame::Trade(tick) = decode_public_frame(
        trade_raw.as_bytes(),
        received_at,
        65_536,
        MarketDataOrigin::SyntheticTestOnly,
    )?
    else {
        return Err(LabError::Internal("expected trade frame".into()));
    };
    assert_eq!(tick.market, MarketId::parse_upbit("KRW-BTC")?);
    assert_eq!(tick.sequential_id, 9_001);
    assert_eq!(tick.trade_at_utc.0.timestamp_millis(), trade_ts);
    assert_eq!(tick.change, TradeChange::Fall);
    assert_eq!(tick.change_price.get(), Decimal::from(-500_000));
    assert_eq!(tick.ask_bid, TradeSide::Ask);
    assert_eq!(tick.notional_krw.get(), Decimal::from(24_875_000));
    assert_eq!(
        tick.best_ask_price.map(PriceKrw::get),
        Some(Decimal::from(99_550_000))
    );
    assert_eq!(
        tick.best_bid_price.map(PriceKrw::get),
        Some(Decimal::from(99_500_000))
    );

    // Zero sequential_id fails closed.
    let zero_seq = trade_frame_json(
        "KRW-BTC",
        msg_ts,
        None,
        "100000000",
        "0.1",
        "BID",
        "100000000",
        Some("EVEN"),
        "0",
        0,
        None,
        None,
        "REALTIME",
    );
    assert!(
        decode_public_frame(
            zero_seq.as_bytes(),
            received_at,
            65_536,
            MarketDataOrigin::SyntheticTestOnly
        )
        .is_err()
    );
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "single unit test verifies bounded trade ring-buffer ordering, deduplication, and orderbook source separation"
)]
#[test]
fn feed_cache_microstructure_ring_buffer_deduplicates_orders_and_bounds() -> Result<(), LabError> {
    let mut cache = FeedCache::new(4);
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let base_ts = time("2026-12-15T09:00:00Z")?;

    let make_tick = |seq: u64, offset_secs: i64, price: i64| -> Result<TradeTick, LabError> {
        let trade_at = UtcTimestamp(base_ts.0 + chrono::Duration::seconds(offset_secs));
        let trade_price = PriceKrw::new(Decimal::from(price))?;
        let trade_volume = AssetQuantity::new(Decimal::new(1, 1))?;
        Ok(TradeTick {
            market: btc.clone(),
            sequential_id: seq,
            trade_at_utc: trade_at,
            observed_at_utc: trade_at,
            trade_price,
            trade_volume,
            notional_krw: QuoteAmount::new(Decimal::from(price) / Decimal::from(10))?,
            ask_bid: TradeSide::Bid,
            change: TradeChange::Even,
            change_price: SignedAmount::new(Decimal::ZERO)?,
            prev_closing_price: trade_price,
            best_ask_price: None,
            best_bid_price: None,
            origin: MarketDataOrigin::SyntheticTestOnly,
        })
    };

    // Out-of-order + duplicate sequential_id insertion.
    cache.apply_trade(
        make_tick(100, 1, 100_000_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    cache.apply_trade(
        make_tick(102, 3, 100_200_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    cache.apply_trade(
        make_tick(101, 2, 100_100_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    cache.apply_trade(
        make_tick(101, 2, 100_100_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    let ordered = cache.recent_ws_trades(&btc, 10);
    assert_eq!(
        ordered.iter().map(|t| t.sequential_id).collect::<Vec<_>>(),
        vec![102, 101, 100]
    );
    // Older trade (101 at t+2) must not overwrite newer latest_price (102 at t+3).
    assert_eq!(
        cache.latest_price("KRW-BTC").map(|p| p.price.get()),
        Some(Decimal::from(100_200_000))
    );

    // Bounded cap at MAX_TRADE_LIMIT (200) evicts oldest ticks.
    for seq in 1_000_u64..1_250_u64 {
        let offset =
            i64::try_from(seq).map_err(|_| LabError::Internal("seq offset overflow".into()))?;
        cache.apply_trade(
            make_tick(seq, offset, 101_000_000)?,
            MicrostructureDataSource::RealtimeWebsocket,
        );
    }
    let capped = cache.recent_ws_trades(&btc, 500);
    assert_eq!(capped.len(), 200);
    assert_eq!(capped.first().map(|t| t.sequential_id), Some(1_249));
    assert_eq!(capped.last().map(|t| t.sequential_id), Some(1_050));

    // Orderbook monotonic replacement and WS/REST separation.
    let make_book = |offset_secs: i64, ask: i64, bid: i64| -> Result<OrderbookSnapshot, LabError> {
        let at = UtcTimestamp(base_ts.0 + chrono::Duration::seconds(offset_secs));
        OrderbookSnapshot::build_validated(
            btc.clone(),
            at,
            at,
            AssetQuantity::new(Decimal::ONE)?,
            AssetQuantity::new(Decimal::ONE)?,
            vec![OrderbookUnit {
                ask_price: PriceKrw::new(Decimal::from(ask))?,
                bid_price: PriceKrw::new(Decimal::from(bid))?,
                ask_size: AssetQuantity::new(Decimal::ONE)?,
                bid_size: AssetQuantity::new(Decimal::ONE)?,
            }],
            MarketDataOrigin::SyntheticTestOnly,
        )
    };
    cache.apply_orderbook(
        make_book(10, 100_050_000, 99_950_000)?,
        MicrostructureDataSource::RestSnapshot,
    );
    assert!(
        cache.latest_ws_orderbook(&btc).is_none(),
        "REST orderbook must never masquerade as WS orderbook"
    );
    cache.apply_orderbook(
        make_book(12, 100_060_000, 99_960_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    assert_eq!(
        cache
            .latest_ws_orderbook(&btc)
            .map(|b| b.best_ask_price.get()),
        Some(Decimal::from(100_060_000))
    );
    // Older snapshot must not overwrite newer snapshot.
    cache.apply_orderbook(
        make_book(11, 100_040_000, 99_940_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    assert_eq!(
        cache
            .latest_ws_orderbook(&btc)
            .map(|b| b.best_ask_price.get()),
        Some(Decimal::from(100_060_000))
    );
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "single loopback WebSocket test verifies watched-market multiplexing, deduplication, readiness isolation, and TTL idle return"
)]
#[tokio::test]
async fn local_websocket_multiplexes_watched_market_orderbook_and_trade_without_corrupting_readiness()
-> Result<(), TestError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let endpoint = local_endpoint(address);
    let connection_count = Arc::new(AtomicU64::new(0));
    let server_connections = Arc::clone(&connection_count);
    let (sub_tx, mut sub_rx) = mpsc::channel(4);
    let (closed_tx, closed_rx) = oneshot::channel();
    let now_ms = UtcTimestamp::now().0.timestamp_millis();
    let ob_msg = orderbook_frame_json(
        "KRW-BTC.15",
        now_ms,
        "6.0",
        "9.0",
        &[
            ("100050000", "99950000", "1.0", "2.0"),
            ("100100000", "99900000", "2.0", "3.0"),
            ("100200000", "99800000", "3.0", "4.0"),
        ],
        "REALTIME",
    );
    let t1 = trade_frame_json(
        "KRW-BTC",
        now_ms - 2_000,
        Some(now_ms - 2_000),
        "99950000",
        "0.5",
        "ASK",
        "100000000",
        Some("FALL"),
        "50000",
        2001,
        None,
        None,
        "REALTIME",
    );
    let t3 = trade_frame_json(
        "KRW-BTC",
        now_ms,
        Some(now_ms),
        "100050000",
        "0.4",
        "BID",
        "100000000",
        Some("RISE"),
        "50000",
        2003,
        Some("100050000"),
        Some("99950000"),
        "REALTIME",
    );
    let t2 = trade_frame_json(
        "KRW-BTC",
        now_ms - 1_000,
        Some(now_ms - 1_000),
        "100000000",
        "0.2",
        "BID",
        "100000000",
        Some("EVEN"),
        "0",
        2002,
        None,
        None,
        "REALTIME",
    );

    let server = tokio::spawn(async move {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept()).await??;
        server_connections.fetch_add(1, Ordering::SeqCst);
        let mut socket = accept_async(stream).await?;
        let request = next_text(&mut socket).await?;
        sub_tx
            .send(request)
            .await
            .map_err(|_| io::Error::other("subscription receiver closed"))?;
        socket.send(Message::Text(ob_msg.into())).await?;
        socket.send(Message::Text(t1.into())).await?;
        socket.send(Message::Text(t3.clone().into())).await?;
        socket.send(Message::Text(t2.into())).await?;
        // Duplicate sequential_id=2003 must be deduplicated cleanly.
        socket.send(Message::Text(t3.into())).await?;
        loop {
            match socket.next().await {
                Some(Ok(Message::Ping(payload))) => {
                    socket.send(Message::Pong(payload)).await?;
                }
                Some(Ok(Message::Close(_))) => {
                    let _sent = closed_tx.send(());
                    break;
                }
                Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            }
        }
        Ok::<(), TestError>(())
    });

    let root = TestRoot::new("ws-watched-microstructure")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let (feed, runtime) = PublicMarketFeed::start(
        UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?,
        owner.handle(),
        PublicMarketFeedConfig::loopback_fixture(&endpoint)?,
    )?;
    assert_eq!(feed.health().status.state, RealtimeConnectionState::Idle);
    assert_eq!(feed.health().status.connection_count, 0);

    let btc = MarketId::parse_upbit("KRW-BTC")?;
    feed.watch_microstructure_market(btc.clone());
    let raw_sub = tokio::time::timeout(Duration::from_secs(3), sub_rx.recv())
        .await?
        .ok_or_else(|| io::Error::other("watched subscription missing"))?;
    let sub_json: serde_json::Value = serde_json::from_str(&raw_sub)?;
    assert_eq!(sub_json[0]["ticket"], "spot-lab-public-1");
    let types = sub_json
        .as_array()
        .ok_or_else(|| io::Error::other("subscription payload must be array"))?
        .iter()
        .filter_map(|item| item.get("type").and_then(serde_json::Value::as_str))
        .collect::<Vec<_>>();
    assert_eq!(types, vec!["orderbook", "trade"]);

    wait_for(|| {
        feed.latest_ws_orderbook(&btc).is_some() && feed.recent_ws_trades(&btc, 10).len() == 3
    })
    .await?;

    let book = feed
        .latest_ws_orderbook(&btc)
        .ok_or_else(|| io::Error::other("missing orderbook"))?;
    assert_eq!(book.best_ask_price.get(), Decimal::from(100_050_000));
    assert_eq!(book.best_bid_price.get(), Decimal::from(99_950_000));
    assert_eq!(book.units.len(), 3);

    let trades = feed.recent_ws_trades(&btc, 10);
    assert_eq!(
        trades.iter().map(|t| t.sequential_id).collect::<Vec<_>>(),
        vec![2003, 2002, 2001]
    );
    assert_eq!(trades[2].change, TradeChange::Fall);
    assert_eq!(trades[2].change_price.get(), Decimal::from(-50_000));
    assert_eq!(
        feed.latest_price(&btc)?.map(|p| p.price.get()),
        Some(Decimal::from(100_050_000))
    );

    // Watched-only market must not inject fake candle readiness entries.
    let health = feed.health();
    assert_eq!(health.status.connection_count, 1);
    assert_eq!(health.status.subscription_count, 0);
    assert!(health.status.subscription_readiness.is_empty());
    assert!(!health.status.ready_for_decisions);

    // Refreshing the same watched market must not trigger a reconnect.
    feed.watch_microstructure_market(btc.clone());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(connection_count.load(Ordering::SeqCst), 1);

    // Expiring the 90s watch TTL returns the feed cleanly to Idle and prunes cached state.
    feed.prune_watched_markets_at_for_test(tokio::time::Instant::now() + Duration::from_secs(91));
    tokio::time::timeout(Duration::from_secs(2), closed_rx).await??;
    wait_for(|| {
        let status = feed.health().status;
        status.state == RealtimeConnectionState::Idle && status.connection_count == 0
    })
    .await?;
    assert!(feed.latest_ws_orderbook(&btc).is_none());
    assert!(feed.recent_ws_trades(&btc, 10).is_empty());
    assert!(feed.latest_price(&btc)?.is_none());

    runtime.shutdown().await?;
    server.await??;
    owner.shutdown()?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end loopback WS + REST test verifies source routing, full-depth VWAP before truncation, staleness fallback, and test seeds"
)]
#[tokio::test]
async fn job_service_microstructure_resolves_ws_rest_fallback_truncation_and_seeds()
-> Result<(), TestError> {
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let eth = MarketId::parse_upbit("KRW-ETH")?;
    let rest_ob_calls = Arc::new(AtomicU64::new(0));
    let rest_trade_calls = Arc::new(AtomicU64::new(0));
    let rest_ob_calls_srv = Arc::clone(&rest_ob_calls);
    let rest_trade_calls_srv = Arc::clone(&rest_trade_calls);

    let rest_listener = TcpListener::bind("127.0.0.1:0").await?;
    let rest_address = rest_listener.local_addr()?;
    let app = axum::Router::new()
        .route(
            "/v1/orderbook",
            axum::routing::get(move |uri: axum::http::Uri| {
                let calls = Arc::clone(&rest_ob_calls_srv);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let query = uri.query().unwrap_or_default();
                    let now_ms = UtcTimestamp::now().0.timestamp_millis();
                    if query.contains("KRW-ETH") {
                        serde_json::json!([{
                            "market": "KRW-ETH",
                            "timestamp": now_ms,
                            "total_ask_size": 5.0,
                            "total_bid_size": 5.0,
                            "orderbook_units": [
                                {"ask_price": 4_005_000, "bid_price": 3_995_000, "ask_size": 2.0, "bid_size": 2.0},
                                {"ask_price": 4_010_000, "bid_price": 3_990_000, "ask_size": 3.0, "bid_size": 3.0}
                            ]
                        }])
                        .to_string()
                    } else {
                        serde_json::json!([{
                            "market": "KRW-BTC",
                            "timestamp": now_ms,
                            "total_ask_size": 5.0,
                            "total_bid_size": 5.0,
                            "orderbook_units": [
                                {"ask_price": 100_000_000, "bid_price": 99_900_000, "ask_size": 1.0, "bid_size": 1.0},
                                {"ask_price": 100_500_000, "bid_price": 99_500_000, "ask_size": 2.0, "bid_size": 2.0},
                                {"ask_price": 101_000_000, "bid_price": 99_000_000, "ask_size": 2.0, "bid_size": 2.0}
                            ]
                        }])
                        .to_string()
                    }
                }
            }),
        )
        .route(
            "/v1/trades/ticks",
            axum::routing::get(move |uri: axum::http::Uri| {
                let calls = Arc::clone(&rest_trade_calls_srv);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let query = uri.query().unwrap_or_default();
                    let market = if query.contains("KRW-ETH") {
                        "KRW-ETH"
                    } else {
                        "KRW-BTC"
                    };
                    let now_ms = UtcTimestamp::now().0.timestamp_millis();
                    serde_json::json!([
                        {
                            "market": market,
                            "timestamp": now_ms,
                            "trade_price": 100_000_000,
                            "trade_volume": 0.5,
                            "prev_closing_price": 99_500_000,
                            "change_price": 500_000,
                            "ask_bid": "BID",
                            "sequential_id": 5002
                        },
                        {
                            "market": market,
                            "timestamp": now_ms - 1_000,
                            "trade_price": 99_900_000,
                            "trade_volume": 0.25,
                            "prev_closing_price": 99_500_000,
                            "change_price": 400_000,
                            "ask_bid": "ASK",
                            "sequential_id": 5001
                        }
                    ])
                    .to_string()
                }
            }),
        );
    let (rest_stop, rest_stopped) = oneshot::channel();
    let rest_server = tokio::spawn(async move {
        axum::serve(rest_listener, app)
            .with_graceful_shutdown(async {
                let _ignored = rest_stopped.await;
            })
            .await
    });

    let ws_listener = TcpListener::bind("127.0.0.1:0").await?;
    let ws_address = ws_listener.local_addr()?;
    let ws_endpoint = local_endpoint(ws_address);
    let (ws_stop_tx, mut ws_stop_rx) = watch::channel(false);
    let ws_server = tokio::spawn(async move {
        'outer: loop {
            if *ws_stop_rx.borrow() {
                break 'outer;
            }
            let accept = tokio::select! {
                _ = ws_stop_rx.changed() => break 'outer,
                res = ws_listener.accept() => res,
            };
            let Ok((stream, _)) = accept else {
                break;
            };
            let Ok(mut socket) = accept_async(stream).await else {
                continue;
            };
            let Ok(request) = next_text(&mut socket).await else {
                continue;
            };
            let now_ms = UtcTimestamp::now().0.timestamp_millis();
            if request.contains("KRW-BTC") {
                let btc_ob = orderbook_frame_json(
                    "KRW-BTC",
                    now_ms,
                    "6.0",
                    "6.0",
                    &[
                        ("100000000", "99900000", "1.0", "1.0"),
                        ("101000000", "99000000", "2.0", "2.0"),
                        ("102000000", "98000000", "3.0", "3.0"),
                    ],
                    "REALTIME",
                );
                let btc_t1 = trade_frame_json(
                    "KRW-BTC",
                    now_ms,
                    Some(now_ms),
                    "100000000",
                    "1.0",
                    "BID",
                    "99900000",
                    Some("RISE"),
                    "100000",
                    7002,
                    None,
                    None,
                    "REALTIME",
                );
                let btc_t0 = trade_frame_json(
                    "KRW-BTC",
                    now_ms - 1_000,
                    Some(now_ms - 1_000),
                    "99900000",
                    "0.5",
                    "ASK",
                    "99900000",
                    Some("EVEN"),
                    "0",
                    7001,
                    None,
                    None,
                    "REALTIME",
                );
                let _ = socket.send(Message::Text(btc_ob.into())).await;
                let _ = socket.send(Message::Text(btc_t1.into())).await;
                let _ = socket.send(Message::Text(btc_t0.into())).await;
            }
            if request.contains("KRW-ETH") {
                // Intentionally stale orderbook (60s old) to force RealtimeOrRest -> REST fallback.
                let stale_eth_ob = orderbook_frame_json(
                    "KRW-ETH",
                    now_ms - 60_000,
                    "4.0",
                    "4.0",
                    &[("4005000", "3995000", "2.0", "2.0")],
                    "REALTIME",
                );
                let _ = socket.send(Message::Text(stale_eth_ob.into())).await;
            }
            loop {
                tokio::select! {
                    _ = ws_stop_rx.changed() => break,
                    msg = socket.next() => match msg {
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = socket.send(Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                        Some(Ok(_)) => {}
                    }
                }
            }
        }
        Ok::<(), TestError>(())
    });

    let root = TestRoot::new("job-service-microstructure")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let rest_client = UpbitClient::synthetic_local(&format!("http://{rest_address}"))?;
    let (_guard, risk_control) = backcraft_upbit::upbit::risk::RiskGuard::new(
        backcraft_upbit::upbit::risk::RiskConfig::default(),
    );
    let runtime = crate::jobs::JobRuntime::start_with_test_market_feed_config(
        owner.handle(),
        rest_client.clone(),
        backcraft_upbit::upbit::client::UpbitPrivateClient::new_mock(),
        Arc::new(risk_control),
        root.0.clone(),
        None,
        PublicMarketFeedConfig::loopback_fixture(&ws_endpoint)?,
    )
    .await?;
    let service = runtime.service();

    // 1) RealtimeOnly triggers watch without hitting REST; once WS delivers, RealtimeOnly returns WS data.
    let rt_only_query = MarketMicrostructureQuery {
        market: btc.clone(),
        source: MicrostructureSourcePreference::RealtimeOnly,
        orderbook_levels: 1,
        trade_limit: 10,
        estimate_side: Some(TradeSide::Bid),
        estimate_notional_krw: Some(QuoteAmount::new(Decimal::from(201_000_000))?),
        estimate_volume: None,
    };
    let _initial = service.query_market_microstructure(&rt_only_query).await?;
    assert_eq!(rest_ob_calls.load(Ordering::SeqCst), 0);
    assert_eq!(rest_trade_calls.load(Ordering::SeqCst), 0);

    // Wait for WS frames to populate cache.
    let mut snapshot = None;
    for _ in 0..60 {
        let candidate = service.query_market_microstructure(&rt_only_query).await?;
        if candidate.orderbook.is_some() && candidate.recent_trades.len() == 2 {
            snapshot = Some(candidate);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let snapshot = snapshot.ok_or_else(|| io::Error::other("WS microstructure did not arrive"))?;
    assert_eq!(
        snapshot.orderbook_source,
        Some(MicrostructureDataSource::RealtimeWebsocket)
    );
    assert_eq!(
        snapshot.trades_source,
        Some(MicrostructureDataSource::RealtimeWebsocket)
    );
    // Returned book is truncated to orderbook_levels=1, while liquidity_estimate walked 2 full levels!
    let ob = snapshot
        .orderbook
        .as_ref()
        .ok_or_else(|| io::Error::other("missing orderbook"))?;
    assert_eq!(ob.units.len(), 1);
    let est = snapshot
        .liquidity_estimate
        .as_ref()
        .ok_or_else(|| io::Error::other("missing liquidity estimate"))?;
    assert!(est.fully_fillable);
    assert_eq!(est.levels_consumed, 2);
    assert_eq!(est.filled_base_volume.get(), Decimal::from(2));
    assert_eq!(
        est.estimated_vwap_krw.map(PriceKrw::get),
        Some(Decimal::from(100_500_000))
    );
    assert_eq!(snapshot.trade_summary.tick_count, 2);
    assert_eq!(snapshot.trade_summary.buy_tick_count, 1);
    assert_eq!(snapshot.trade_summary.sell_tick_count, 1);

    // 2) RealtimeOrRest serves fresh WS data with zero REST requests.
    let rt_or_rest = MarketMicrostructureQuery {
        source: MicrostructureSourcePreference::RealtimeOrRest,
        ..rt_only_query.clone()
    };
    let live_snap = service.query_market_microstructure(&rt_or_rest).await?;
    assert_eq!(
        live_snap.orderbook_source,
        Some(MicrostructureDataSource::RealtimeWebsocket)
    );
    assert_eq!(
        live_snap.trades_source,
        Some(MicrostructureDataSource::RealtimeWebsocket)
    );
    assert_eq!(rest_ob_calls.load(Ordering::SeqCst), 0);
    assert_eq!(rest_trade_calls.load(Ordering::SeqCst), 0);

    // 3) RestOnly always queries REST, computes full-depth VWAP before truncation, and returns RestSnapshot.
    let rest_only = MarketMicrostructureQuery {
        source: MicrostructureSourcePreference::RestOnly,
        ..rt_only_query.clone()
    };
    let rest_snap = service.query_market_microstructure(&rest_only).await?;
    assert_eq!(
        rest_snap.orderbook_source,
        Some(MicrostructureDataSource::RestSnapshot)
    );
    assert_eq!(
        rest_snap.trades_source,
        Some(MicrostructureDataSource::RestSnapshot)
    );
    assert_eq!(rest_snap.orderbook.as_ref().map(|b| b.units.len()), Some(1));
    assert_eq!(
        rest_snap
            .liquidity_estimate
            .as_ref()
            .map(|e| e.levels_consumed),
        Some(2)
    );
    assert_eq!(rest_ob_calls.load(Ordering::SeqCst), 1);
    assert_eq!(rest_trade_calls.load(Ordering::SeqCst), 1);

    // 4) Stale WS orderbook on KRW-ETH falls back to REST under RealtimeOrRest.
    let _ = service
        .resolve_orderbook_snapshot(&eth, MicrostructureSourcePreference::RealtimeOnly, None)
        .await?;
    for _ in 0..60 {
        if service
            .resolve_orderbook_snapshot(&eth, MicrostructureSourcePreference::RealtimeOnly, None)
            .await?
            .is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (eth_book, eth_source) = service
        .resolve_orderbook_snapshot(
            &eth,
            MicrostructureSourcePreference::RealtimeOrRest,
            Some(15),
        )
        .await?
        .ok_or_else(|| io::Error::other("missing KRW-ETH fallback orderbook"))?;
    assert_eq!(eth_source, MicrostructureDataSource::RestSnapshot);
    assert_eq!(eth_book.units.len(), 2);

    // 5) Test seed override + clear.
    let seeded_at = UtcTimestamp::now();
    let seeded_book = OrderbookSnapshot::build_validated(
        btc.clone(),
        seeded_at,
        seeded_at,
        AssetQuantity::new(Decimal::from(10))?,
        AssetQuantity::new(Decimal::from(10))?,
        vec![OrderbookUnit {
            ask_price: PriceKrw::new(Decimal::from(123_456_000))?,
            bid_price: PriceKrw::new(Decimal::from(123_400_000))?,
            ask_size: AssetQuantity::new(Decimal::from(10))?,
            bid_size: AssetQuantity::new(Decimal::from(10))?,
        }],
        MarketDataOrigin::SyntheticTestOnly,
    )?;
    service.seed_orderbook_for_test(seeded_book);
    let (got_seeded, _) = service
        .resolve_orderbook_snapshot(&btc, MicrostructureSourcePreference::RealtimeOrRest, None)
        .await?
        .ok_or_else(|| io::Error::other("missing seeded orderbook"))?;
    assert_eq!(got_seeded.best_ask_price.get(), Decimal::from(123_456_000));
    service.clear_seeded_orderbooks_for_test();
    let (got_live_again, got_live_source) = service
        .resolve_orderbook_snapshot(&btc, MicrostructureSourcePreference::RealtimeOrRest, None)
        .await?
        .ok_or_else(|| io::Error::other("missing live orderbook after clear"))?;
    assert_eq!(got_live_source, MicrostructureDataSource::RealtimeWebsocket);
    assert_eq!(
        got_live_again.best_ask_price.get(),
        Decimal::from(100_000_000)
    );

    // 6) Side-effect-free peek reads cached WS/seeded orderbook without registering watches or hitting REST.
    let (peeked_live, peeked_source) = service
        .peek_realtime_orderbook(&btc)
        .ok_or_else(|| io::Error::other("missing peeked live orderbook"))?;
    assert_eq!(peeked_source, MicrostructureDataSource::RealtimeWebsocket);
    assert_eq!(peeked_live.best_ask_price.get(), Decimal::from(100_000_000));
    let unwatched = MarketId::parse_upbit("KRW-XRP")?;
    let rest_ob_before_peek = rest_ob_calls.load(Ordering::SeqCst);
    assert!(service.peek_realtime_orderbook(&unwatched).is_none());
    assert_eq!(rest_ob_calls.load(Ordering::SeqCst), rest_ob_before_peek);

    let _ = ws_stop_tx.send(true);
    runtime.shutdown().await?;
    let _ = rest_stop.send(());
    let _ = rest_server.await;
    let _ = ws_server.await;
    owner.shutdown()?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end loopback HTTP test verifies catalog filtering, batch instrument enrichment, 60s caching, test seeding, and REST-only helper"
)]
#[tokio::test]
async fn job_service_market_catalog_filters_enriches_caches_and_supports_seeds()
-> Result<(), TestError> {
    use crate::contracts::{
        MarketCatalogQuery, MarketCautionFlags, UpbitInstrumentRule, UpbitKrwMarketEntry,
    };

    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let sol = MarketId::parse_upbit("KRW-SOL")?;
    let pepe = MarketId::parse_upbit("KRW-PEPE")?;
    let unlisted = MarketId::parse_upbit("KRW-NOPE")?;

    let catalog_calls = Arc::new(AtomicU64::new(0));
    let instrument_calls = Arc::new(AtomicU64::new(0));
    let instrument_queries = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let catalog_calls_srv = Arc::clone(&catalog_calls);
    let instrument_calls_srv = Arc::clone(&instrument_calls);
    let instrument_queries_srv = Arc::clone(&instrument_queries);

    let rest_listener = TcpListener::bind("127.0.0.1:0").await?;
    let rest_address = rest_listener.local_addr()?;
    let app = axum::Router::new()
        .route(
            "/v1/market/all",
            axum::routing::get(move || {
                let calls = Arc::clone(&catalog_calls_srv);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    serde_json::json!([
                        {
                            "market": "KRW-BTC",
                            "korean_name": "비트코인",
                            "english_name": "Bitcoin",
                            "market_event": {
                                "warning": false,
                                "caution": {}
                            }
                        },
                        {
                            "market": "KRW-SOL",
                            "korean_name": "솔라나",
                            "english_name": "Solana",
                            "market_event": {
                                "warning": false,
                                "caution": {}
                            }
                        },
                        {
                            "market": "KRW-PEPE",
                            "korean_name": "페페",
                            "english_name": "Pepe",
                            "market_event": {
                                "warning": true,
                                "caution": {
                                    "PRICE_FLUCTUATIONS": true
                                }
                            }
                        },
                        {
                            "market": "BTC-ETH",
                            "korean_name": "이더리움",
                            "english_name": "Ethereum",
                            "market_event": {
                                "warning": false,
                                "caution": {}
                            }
                        }
                    ])
                    .to_string()
                }
            }),
        )
        .route(
            "/v1/orderbook/instruments",
            axum::routing::get(move |uri: axum::http::Uri| {
                let calls = Arc::clone(&instrument_calls_srv);
                let queries = Arc::clone(&instrument_queries_srv);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let query = uri.query().unwrap_or_default().to_owned();
                    if let Ok(mut guard) = queries.lock() {
                        guard.push(query.clone());
                    }
                    let mut rows = Vec::new();
                    if query.contains("KRW-BTC") {
                        rows.push(serde_json::json!({
                            "market": "KRW-BTC",
                            "quote_currency": "KRW",
                            "tick_size": "1000",
                            "supported_levels": ["0", "10000"]
                        }));
                    }
                    if query.contains("KRW-SOL") {
                        rows.push(serde_json::json!({
                            "market": "KRW-SOL",
                            "quote_currency": "KRW",
                            "tick_size": "100",
                            "supported_levels": ["0", "1000"]
                        }));
                    }
                    if query.contains("KRW-PEPE") {
                        rows.push(serde_json::json!({
                            "market": "KRW-PEPE",
                            "quote_currency": "KRW",
                            "tick_size": "0.0001",
                            "supported_levels": ["0"]
                        }));
                    }
                    serde_json::Value::Array(rows).to_string()
                }
            }),
        );
    let (rest_stop, rest_stopped) = oneshot::channel();
    let rest_server = tokio::spawn(async move {
        axum::serve(rest_listener, app)
            .with_graceful_shutdown(async {
                let _ignored = rest_stopped.await;
            })
            .await
    });

    let root = TestRoot::new("job-service-market-catalog")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let rest_client = UpbitClient::synthetic_local(&format!("http://{rest_address}"))?;
    let runtime =
        crate::jobs::JobRuntime::start(owner.handle(), rest_client.clone(), root.0.clone(), None)
            .await?;
    let service = runtime.service();

    // 1) Multilingual search + warning exclusion + instrument enrichment.
    let sol_query = MarketCatalogQuery {
        search: Some("솔라".into()),
        markets: Vec::new(),
        exclude_investment_warnings: true,
        include_instruments: true,
        limit: 10,
    };
    let snap1 = service.query_market_catalog(&sol_query).await?;
    assert_eq!(snap1.total_krw_markets, 3);
    assert_eq!(snap1.warning_market_count, 1);
    assert_eq!(snap1.items.len(), 1);
    assert_eq!(snap1.items[0].market, sol);
    assert_eq!(
        snap1.items[0].tick_size_krw.map(PriceKrw::get),
        Some(Decimal::from(100))
    );
    assert_eq!(snap1.items[0].supported_levels, vec!["0", "1000"]);
    assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
    assert_eq!(instrument_calls.load(Ordering::SeqCst), 1);

    // 2) Second query within 60s hits BOTH catalog & instrument caches (zero HTTP requests).
    let snap2 = service.query_market_catalog(&sol_query).await?;
    assert_eq!(snap2.items, snap1.items);
    assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
    assert_eq!(instrument_calls.load(Ordering::SeqCst), 1);

    // 3) Batch query for [KRW-BTC, KRW-SOL] hits catalog cache and fetches ONLY uncached KRW-BTC.
    let batch_query = MarketCatalogQuery {
        search: None,
        markets: vec![btc.clone(), sol.clone()],
        exclude_investment_warnings: false,
        include_instruments: true,
        limit: 10,
    };
    let snap3 = service.query_market_catalog(&batch_query).await?;
    assert_eq!(snap3.items.len(), 2);
    assert_eq!(snap3.items[0].market, btc);
    assert_eq!(
        snap3.items[0].tick_size_krw.map(PriceKrw::get),
        Some(Decimal::from(1_000))
    );
    assert_eq!(snap3.items[1].market, sol);
    assert_eq!(
        snap3.items[1].tick_size_krw.map(PriceKrw::get),
        Some(Decimal::from(100))
    );
    assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
    assert_eq!(instrument_calls.load(Ordering::SeqCst), 2);
    let recorded = instrument_queries
        .lock()
        .map_err(|_| io::Error::other("instrument_queries lock poisoned"))?
        .clone();
    assert_eq!(recorded.len(), 2);
    assert!(recorded[1].contains("KRW-BTC"));
    assert!(!recorded[1].contains("KRW-SOL"));

    // 4) Single-market resolvers reuse the 60s caches.
    let pepe_entry = service
        .resolve_market_catalog_entry(&pepe)
        .await?
        .ok_or_else(|| io::Error::other("missing KRW-PEPE catalog entry"))?;
    assert!(pepe_entry.investment_warning);
    assert!(pepe_entry.caution.price_fluctuations);
    assert!(
        service
            .resolve_market_catalog_entry(&unlisted)
            .await?
            .is_none()
    );
    assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);

    let btc_rule = service
        .resolve_instrument_rule(&btc)
        .await?
        .ok_or_else(|| io::Error::other("missing cached KRW-BTC instrument rule"))?;
    assert_eq!(btc_rule.tick_size_krw.get(), Decimal::from(1_000));
    assert_eq!(instrument_calls.load(Ordering::SeqCst), 2);

    let pepe_rule = service
        .resolve_instrument_rule(&pepe)
        .await?
        .ok_or_else(|| io::Error::other("missing fetched KRW-PEPE instrument rule"))?;
    assert_eq!(pepe_rule.tick_size_krw.get(), Decimal::new(1, 4));
    assert_eq!(instrument_calls.load(Ordering::SeqCst), 3);
    let _pepe_rule_cached = service.resolve_instrument_rule(&pepe).await?;
    assert_eq!(instrument_calls.load(Ordering::SeqCst), 3);

    // 5) Test seed overrides bypass HTTP completely and clear restores cached/live behavior.
    service.seed_market_catalog_for_test(vec![UpbitKrwMarketEntry {
        market: pepe.clone(),
        korean_name: "페페".into(),
        english_name: "Pepe".into(),
        investment_warning: true,
        caution: MarketCautionFlags {
            price_fluctuations: true,
            ..MarketCautionFlags::default()
        },
        tick_size_krw: None,
        supported_levels: Vec::new(),
    }]);
    service.seed_instrument_rule_for_test(UpbitInstrumentRule {
        market: pepe.clone(),
        quote_currency: "KRW".into(),
        tick_size_krw: PriceKrw::new(Decimal::new(5, 3))?,
        supported_levels: vec!["0".into(), "0.05".into()],
    });
    let seeded_snap = service
        .query_market_catalog(&MarketCatalogQuery {
            include_instruments: true,
            limit: 10,
            ..MarketCatalogQuery::default()
        })
        .await?;
    assert_eq!(seeded_snap.origin, MarketDataOrigin::SyntheticTestOnly);
    assert_eq!(seeded_snap.total_krw_markets, 1);
    assert_eq!(seeded_snap.warning_market_count, 1);
    assert_eq!(
        seeded_snap.items[0].tick_size_krw.map(PriceKrw::get),
        Some(Decimal::new(5, 3))
    );
    assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
    assert_eq!(instrument_calls.load(Ordering::SeqCst), 3);

    service.clear_seeded_market_catalog_for_test();
    service.clear_seeded_instrument_rules_for_test();
    let restored = service.resolve_instrument_rule(&pepe).await?;
    assert_eq!(
        restored.map(|r| r.tick_size_krw.get()),
        Some(Decimal::new(1, 4))
    );

    // 6) Invalid market catalog queries fail closed without issuing HTTP calls.
    assert!(
        service
            .query_market_catalog(&MarketCatalogQuery {
                include_instruments: true,
                limit: 31,
                ..MarketCatalogQuery::default()
            })
            .await
            .is_err()
    );
    assert_eq!(catalog_calls.load(Ordering::SeqCst), 1);
    assert_eq!(instrument_calls.load(Ordering::SeqCst), 3);

    runtime.shutdown().await?;
    let _ = rest_stop.send(());
    let _ = rest_server.await;
    owner.shutdown()?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "focused unit test verifies future-clock WS frame rejection, cache self-healing, disconnect clearing, and unsubscribed pruning"
)]
#[test]
fn future_clock_ws_frames_fail_closed_and_orderbook_cache_self_heals() -> Result<(), LabError> {
    let received_at = time("2026-12-15T09:00:00Z")?;
    let boundary_ms = (received_at.0 + chrono::Duration::seconds(30)).timestamp_millis();
    let skewed_ms = (received_at.0 + chrono::Duration::seconds(31)).timestamp_millis();
    let normal_ms = received_at.0.timestamp_millis();

    // Orderbook frame at exact 30s skew boundary succeeds; +31s fails closed.
    let ob_boundary = orderbook_frame_json(
        "KRW-BTC",
        boundary_ms,
        "1.0",
        "1.0",
        &[("100050000", "99950000", "1.0", "1.0")],
        "REALTIME",
    );
    assert!(matches!(
        decode_public_frame(
            ob_boundary.as_bytes(),
            received_at,
            65_536,
            MarketDataOrigin::SyntheticTestOnly
        )?,
        ValidatedPublicFrame::Orderbook(_)
    ));

    let ob_skewed = orderbook_frame_json(
        "KRW-BTC",
        skewed_ms,
        "1.0",
        "1.0",
        &[("100050000", "99950000", "1.0", "1.0")],
        "REALTIME",
    );
    assert!(matches!(
        decode_public_frame(
            ob_skewed.as_bytes(),
            received_at,
            65_536,
            MarketDataOrigin::SyntheticTestOnly,
        ),
        Err(LabError::ContractParse(ref msg)) if msg.contains("future clock skew")
    ));

    // Trade frame with future message timestamp or future trade_timestamp fails closed.
    let trade_msg_skewed = trade_frame_json(
        "KRW-BTC",
        skewed_ms,
        Some(normal_ms),
        "100000000",
        "0.1",
        "BID",
        "100000000",
        Some("EVEN"),
        "0",
        3001,
        None,
        None,
        "REALTIME",
    );
    assert!(matches!(
        decode_public_frame(
            trade_msg_skewed.as_bytes(),
            received_at,
            65_536,
            MarketDataOrigin::SyntheticTestOnly,
        ),
        Err(LabError::ContractParse(ref msg)) if msg.contains("future clock skew")
    ));

    let trade_exec_skewed = trade_frame_json(
        "KRW-BTC",
        normal_ms,
        Some(skewed_ms),
        "100000000",
        "0.1",
        "BID",
        "100000000",
        Some("EVEN"),
        "0",
        3002,
        None,
        None,
        "REALTIME",
    );
    assert!(matches!(
        decode_public_frame(
            trade_exec_skewed.as_bytes(),
            received_at,
            65_536,
            MarketDataOrigin::SyntheticTestOnly,
        ),
        Err(LabError::ContractParse(ref msg)) if msg.contains("future clock skew")
    ));

    // Self-healing cache replacement when existing snapshot is future-skewed beyond 5s.
    let mut cache = FeedCache::new(4);
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let eth = MarketId::parse_upbit("KRW-ETH")?;
    let make_book = |market: &MarketId,
                     provider_offset_secs: i64,
                     observed_offset_secs: i64,
                     ask: i64|
     -> Result<OrderbookSnapshot, LabError> {
        OrderbookSnapshot::build_validated(
            market.clone(),
            UtcTimestamp(received_at.0 + chrono::Duration::seconds(provider_offset_secs)),
            UtcTimestamp(received_at.0 + chrono::Duration::seconds(observed_offset_secs)),
            AssetQuantity::new(Decimal::ONE)?,
            AssetQuantity::new(Decimal::ONE)?,
            vec![OrderbookUnit {
                ask_price: PriceKrw::new(Decimal::from(ask))?,
                bid_price: PriceKrw::new(Decimal::from(ask - 100_000))?,
                ask_size: AssetQuantity::new(Decimal::ONE)?,
                bid_size: AssetQuantity::new(Decimal::ONE)?,
            }],
            MarketDataOrigin::SyntheticTestOnly,
        )
    };

    cache.apply_orderbook(
        make_book(&btc, 20, 0, 105_000_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    assert_eq!(
        cache
            .latest_ws_orderbook(&btc)
            .map(|book| book.best_ask_price.get()),
        Some(Decimal::from(105_000_000))
    );

    // Valid incoming frame at t+1s heals the +20s poisoned entry immediately.
    cache.apply_orderbook(
        make_book(&btc, 1, 1, 100_050_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    assert_eq!(
        cache
            .latest_ws_orderbook(&btc)
            .map(|book| book.best_ask_price.get()),
        Some(Decimal::from(100_050_000))
    );

    // Older valid frame at t+0s must still not regress the healthy t+1s entry.
    cache.apply_orderbook(
        make_book(&btc, 0, 2, 99_000_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    assert_eq!(
        cache
            .latest_ws_orderbook(&btc)
            .map(|book| book.best_ask_price.get()),
        Some(Decimal::from(100_050_000))
    );

    // Unsubscribed market pruning removes orderbooks, trades, and latest_prices.
    cache.apply_orderbook(
        make_book(&eth, 2, 2, 4_000_000)?,
        MicrostructureDataSource::RealtimeWebsocket,
    );
    cache.apply_trade(
        TradeTick {
            market: eth.clone(),
            sequential_id: 9001,
            trade_at_utc: received_at,
            observed_at_utc: received_at,
            trade_price: PriceKrw::new(Decimal::from(4_000_000))?,
            trade_volume: AssetQuantity::new(Decimal::ONE)?,
            notional_krw: QuoteAmount::new(Decimal::from(4_000_000))?,
            ask_bid: TradeSide::Bid,
            change: TradeChange::Even,
            change_price: SignedAmount::new(Decimal::ZERO)?,
            prev_closing_price: PriceKrw::new(Decimal::from(4_000_000))?,
            best_ask_price: None,
            best_bid_price: None,
            origin: MarketDataOrigin::SyntheticTestOnly,
        },
        MicrostructureDataSource::RealtimeWebsocket,
    );
    cache.retain_active_markets(std::slice::from_ref(&btc));
    assert!(cache.latest_ws_orderbook(&btc).is_some());
    assert!(cache.latest_ws_orderbook(&eth).is_none());
    assert!(cache.recent_ws_trades(&eth, 10).is_empty());
    assert!(cache.latest_price("KRW-ETH").is_none());

    // Disconnect clears live WS microstructure so disconnected state never appears live.
    cache.on_websocket_disconnect();
    assert!(cache.latest_ws_orderbook(&btc).is_none());
    assert!(cache.recent_ws_trades(&btc, 10).is_empty());
    assert!(
        cache
            .recent_merged_trades_if_ws_active(&btc, 10, false, received_at)
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_market_catalog_queries_single_flight_deduplicate_http_requests()
-> Result<(), TestError> {
    use crate::contracts::MarketCatalogQuery;

    let catalog_calls = Arc::new(AtomicU64::new(0));
    let catalog_calls_srv = Arc::clone(&catalog_calls);
    let rest_listener = TcpListener::bind("127.0.0.1:0").await?;
    let rest_address = rest_listener.local_addr()?;
    let app = axum::Router::new().route(
        "/v1/market/all",
        axum::routing::get(move || {
            let calls = Arc::clone(&catalog_calls_srv);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(60)).await;
                serde_json::json!([
                    {
                        "market": "KRW-BTC",
                        "korean_name": "비트코인",
                        "english_name": "Bitcoin",
                        "market_event": { "warning": false, "caution": {} }
                    },
                    {
                        "market": "KRW-ETH",
                        "korean_name": "이더리움",
                        "english_name": "Ethereum",
                        "market_event": { "warning": false, "caution": {} }
                    }
                ])
                .to_string()
            }
        }),
    );
    let (rest_stop, rest_stopped) = oneshot::channel();
    let rest_server = tokio::spawn(async move {
        axum::serve(rest_listener, app)
            .with_graceful_shutdown(async {
                let _ignored = rest_stopped.await;
            })
            .await
    });

    let root = TestRoot::new("job-service-catalog-single-flight")?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let rest_client = UpbitClient::synthetic_local(&format!("http://{rest_address}"))?;
    let runtime =
        crate::jobs::JobRuntime::start(owner.handle(), rest_client, root.0.clone(), None).await?;
    let service = runtime.service();
    let query = MarketCatalogQuery {
        include_instruments: false,
        limit: 10,
        ..MarketCatalogQuery::default()
    };

    let (r1, r2, r3, r4) = tokio::join!(
        service.query_market_catalog(&query),
        service.query_market_catalog(&query),
        service.query_market_catalog(&query),
        service.query_market_catalog(&query),
    );
    for result in [r1, r2, r3, r4] {
        let snapshot = result?;
        assert_eq!(snapshot.total_krw_markets, 2);
        assert_eq!(snapshot.items.len(), 2);
        assert_eq!(snapshot.origin, MarketDataOrigin::ExchangeObserved);
    }
    assert_eq!(
        catalog_calls.load(Ordering::SeqCst),
        1,
        "4 concurrent cold-cache catalog queries must coalesce into 1 upstream HTTP request"
    );

    runtime.shutdown().await?;
    let _ = rest_stop.send(());
    let _ = rest_server.await;
    owner.shutdown()?;
    Ok(())
}
