//! Finalized-candle cursor gaps against durable provider-absence evidence.

use super::tests::{
    baseline_test_risk_policy, completed_test_observation, seed_running_automation_session,
};
use super::*;
use crate::storage::RawObjectInput;
use backcraft_contracts::{CandleInterval, MarketDataOrigin, RawObjectRef};
use backcraft_engine::automation::AutomationProofRecheck;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_ROOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-automation-candle-gap-{label}-{}-{}",
            std::process::id(),
            TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&root).expect("create isolated automation candle-gap test root");
        Self(root)
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("fixture UTC instant")
}

/// One H1 public REST page (newest first, as Upbit returns it) for KRW-BTC.
fn publish_h1_page(
    store: &mut Store,
    opens: &[&str],
    fetched_at: &str,
) -> Result<(RawObjectRef, Vec<CandleObservation>), LabError> {
    let rows = opens
        .iter()
        .rev()
        .map(|open| {
            serde_json::json!({
                "market": "KRW-BTC",
                "candle_date_time_utc": open.trim_end_matches('Z'),
                "opening_price": 100,
                "high_price": 101,
                "low_price": 99,
                "trade_price": 100,
                "candle_acc_trade_volume": 1,
                "candle_acc_trade_price": 100,
            })
        })
        .collect::<Vec<_>>();
    let fetched_at = time(fetched_at);
    let published = store.publish_raw(RawObjectInput {
        source_url: "https://api.upbit.com/v1/candles/minutes/60?market=KRW-BTC&count=200".into(),
        fetched_at,
        persisted_at: fetched_at,
        http_status: 200,
        remaining_req: Some("group=candle; sec=9".into()),
        origin: MarketDataOrigin::ExchangeObserved,
        body: serde_json::to_vec(&rows).map_err(json_error)?,
    })?;
    store.catalog_raw(&published.object)?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let observations = backcraft_market::upbit_candles::decode_candles(
        &published.body,
        &market,
        CandleInterval::H1,
        fetched_at,
    )?
    .into_iter()
    .filter(|candle| candle.completed)
    .rev()
    .map(|candle| {
        let content_digest = observation_digest(&candle)?;
        Ok(CandleObservation {
            id: ObservationId::from_seed(content_digest.as_str()),
            candle,
            content_digest,
            raw_object_ids: vec![published.object.id.clone()],
            constituent_ids: Vec::new(),
        })
    })
    .collect::<Result<Vec<_>, LabError>>()?;
    Ok((published.object, observations))
}

/// Record one provider page through the public-feed evidence owner.
fn observe_h1_page(
    store: &mut Store,
    opens: &[&str],
    fetched_at: &str,
) -> Result<crate::storage::public_feed_recovery::ProviderAbsenceSnapshotOutcome, LabError> {
    let (raw, observations) = publish_h1_page(store, opens, fetched_at)?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    store.observe_provider_absence_snapshot(
        &raw,
        &market,
        CandleInterval::H1,
        &observations,
        time(fetched_at),
    )
}

/// Confirm that the 01:00 H1 slot is absent with two independent reads.
fn confirm_one_hour_absence(store: &mut Store) -> Result<(), LabError> {
    let opens = ["2026-10-14T00:00:00Z", "2026-10-14T02:00:00Z"];
    let first = observe_h1_page(store, &opens, "2026-10-14T03:00:01Z")?;
    assert!(first.pending_confirmation && first.confirmed_spans.is_empty());
    let second = observe_h1_page(store, &opens, "2026-10-14T03:00:02Z")?;
    assert_eq!(second.confirmed_spans.len(), 1);
    Ok(())
}

fn seed_session_with_first_candle(
    store: &mut Store,
    raw_session_id: &str,
) -> Result<backcraft_contracts::AutomationSessionId, LabError> {
    let session_id = seed_running_automation_session(
        store,
        raw_session_id,
        "KRW-BTC",
        "mock:upbit-default",
        &baseline_test_risk_policy()?,
        time("2026-10-14T00:30:00Z"),
    )?;
    let first = completed_test_observation("2026-10-14T00:00:00Z", "2026-10-14T01:00:00Z")?;
    assert!(store.automation_record_decision(
        &session_id,
        &first,
        r#"{"cursor":1}"#,
        &AutomationIntentId::from_seed(&format!("{raw_session_id}:first")),
        "HOLD",
        &serde_json::json!({"decision_time_utc":"2026-10-14T01:00:00Z"}),
        time("2026-10-14T01:00:01Z"),
    )?);
    Ok(session_id)
}

fn record_post_gap_decision(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    received_at: &str,
) -> Result<bool, LabError> {
    let post_gap = completed_test_observation("2026-10-14T02:00:00Z", "2026-10-14T03:00:00Z")?;
    store.automation_record_decision(
        session_id,
        &post_gap,
        r#"{"cursor":3}"#,
        &AutomationIntentId::from_seed(&format!("{}:post-gap", session_id.as_str())),
        "SELL",
        &serde_json::json!({
            "decision_time_utc":"2026-10-14T03:00:00Z",
            "constrained_target_weight":0.0,
            "reasons":["HARD_STOP_LOSS_BREACHED"],
        }),
        time(received_at),
    )
}

fn durable_counts(
    store: &Store,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<(i64, i64), LabError> {
    store
        .connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM automation_candles WHERE session_id=?1), \
                    (SELECT COUNT(*) FROM automation_intents WHERE session_id=?1)",
            [session_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sql_error)
}

#[test]
fn confirmed_provider_absence_steps_the_cursor_and_records_its_proof() -> Result<(), LabError> {
    let root = TestRoot::new("confirmed");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-confirmed")?;
    confirm_one_hour_absence(&mut store)?;

    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:03Z"
    )?);
    let view = store.automation_get_session(&session_id, time("2026-10-14T03:00:03Z"))?;
    assert_eq!(view.state, AutomationSessionState::Running);
    assert_eq!(view.recovery_reason, None);
    assert_eq!(
        view.last_finalized_candle_at,
        Some(time("2026-10-14T03:00:00Z"))
    );
    assert_eq!(durable_counts(&store, &session_id)?, (2, 2));
    let proof_ids: String = store
        .connection
        .query_row(
            "SELECT json_extract(detail_json,'$.provider_absence_proof_ids') \
             FROM automation_session_events WHERE session_id=?1 AND kind='CANDLE_OBSERVED' \
             ORDER BY sequence DESC LIMIT 1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let spans = store.load_provider_absence_spans(
        &MarketId::parse_upbit("KRW-BTC")?,
        CandleInterval::H1,
        time("2026-10-14T01:00:00Z"),
        time("2026-10-14T02:00:00Z"),
    )?;
    assert_eq!(
        serde_json::from_str::<Vec<ContentHash>>(&proof_ids).map_err(json_error)?,
        vec![spans[0].proof_id.clone()]
    );

    // An exact replay of the same step is a durable no-op; restart replay of
    // the same evidence reaches the same state.
    assert!(!record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:09Z"
    )?);
    drop(store);
    let mut reopened = Store::open(&root.0)?;
    assert!(!record_post_gap_decision(
        &mut reopened,
        &session_id,
        "2026-10-14T03:00:10Z"
    )?);
    assert_eq!(durable_counts(&reopened, &session_id)?, (2, 2));
    Ok(())
}

#[test]
fn warmup_candle_path_accepts_the_same_confirmed_absence() -> Result<(), LabError> {
    let root = TestRoot::new("warmup");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_running_automation_session(
        &mut store,
        "gap-warmup",
        "KRW-BTC",
        "mock:upbit-default",
        &baseline_test_risk_policy()?,
        time("2026-10-14T05:00:00Z"),
    )?;
    let first = completed_test_observation("2026-10-14T00:00:00Z", "2026-10-14T01:00:00Z")?;
    assert!(store.automation_record_candle(
        &session_id,
        &first,
        r#"{"cursor":1}"#,
        time("2026-10-14T01:00:01Z"),
    )?);
    let skipped = completed_test_observation("2026-10-14T02:00:00Z", "2026-10-14T03:00:00Z")?;
    confirm_one_hour_absence(&mut store)?;
    assert!(store.automation_record_candle(
        &session_id,
        &skipped,
        r#"{"cursor":3}"#,
        time("2026-10-14T03:00:03Z"),
    )?);
    let view = store.automation_get_session(&session_id, time("2026-10-14T03:00:03Z"))?;
    assert_eq!(view.state, AutomationSessionState::Running);
    assert_eq!(
        view.last_finalized_candle_at,
        Some(time("2026-10-14T03:00:00Z"))
    );
    Ok(())
}

#[test]
fn pending_provider_absence_waits_without_mutation_until_confirmed() -> Result<(), LabError> {
    let root = TestRoot::new("pending");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-pending")?;
    let opens = ["2026-10-14T00:00:00Z", "2026-10-14T02:00:00Z"];
    let first = observe_h1_page(&mut store, &opens, "2026-10-14T03:00:01Z")?;
    assert!(first.pending_confirmation);

    let before = store.automation_get_session(&session_id, time("2026-10-14T03:00:02Z"))?;
    let waited = record_post_gap_decision(&mut store, &session_id, "2026-10-14T03:00:02Z");
    assert!(
        matches!(&waited, Err(LabError::BlockedEvidence(reason)) if reason.contains("AWAITING_PROVIDER_ABSENCE_CONFIRMATION")),
        "{waited:?}"
    );
    let after = store.automation_get_session(&session_id, time("2026-10-14T03:00:02Z"))?;
    assert_eq!(after.state, AutomationSessionState::Running);
    assert_eq!(after.recovery_reason, None);
    assert_eq!(after.sequence, before.sequence);
    assert_eq!(
        after.last_finalized_candle_at,
        before.last_finalized_candle_at
    );
    assert_eq!(durable_counts(&store, &session_id)?, (1, 1));

    let second = observe_h1_page(&mut store, &opens, "2026-10-14T03:00:03Z")?;
    assert_eq!(second.confirmed_spans.len(), 1);
    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:04Z"
    )?);
    assert_eq!(
        store
            .automation_get_session(&session_id, time("2026-10-14T03:00:04Z"))?
            .last_finalized_candle_at,
        Some(time("2026-10-14T03:00:00Z"))
    );
    Ok(())
}

#[test]
fn contradicted_absence_keeps_fail_closed_gap_recovery() -> Result<(), LabError> {
    let root = TestRoot::new("contradicted");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-contradicted")?;
    confirm_one_hour_absence(&mut store)?;
    let late = observe_h1_page(
        &mut store,
        &[
            "2026-10-14T00:00:00Z",
            "2026-10-14T01:00:00Z",
            "2026-10-14T02:00:00Z",
        ],
        "2026-10-14T03:00:05Z",
    );
    assert!(matches!(late, Err(LabError::Conflict(_))));

    assert!(!record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:06Z"
    )?);
    let view = store.automation_get_session(&session_id, time("2026-10-14T03:00:06Z"))?;
    assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("MISSING_FINALIZED_CANDLE_GAP")
    );
    assert_eq!(
        view.last_finalized_candle_at,
        Some(time("2026-10-14T01:00:00Z"))
    );
    assert_eq!(durable_counts(&store, &session_id)?, (1, 1));
    Ok(())
}

#[test]
fn later_contradiction_of_a_consumed_absence_blocks_the_next_candle() -> Result<(), LabError> {
    let root = TestRoot::new("consumed-contradicted");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-consumed")?;
    confirm_one_hour_absence(&mut store)?;
    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:03Z"
    )?);
    let late = observe_h1_page(
        &mut store,
        &[
            "2026-10-14T00:00:00Z",
            "2026-10-14T01:00:00Z",
            "2026-10-14T02:00:00Z",
            "2026-10-14T03:00:00Z",
        ],
        "2026-10-14T04:00:05Z",
    );
    assert!(matches!(late, Err(LabError::Conflict(_))));

    let next = completed_test_observation("2026-10-14T03:00:00Z", "2026-10-14T04:00:00Z")?;
    assert!(!store.automation_record_decision(
        &session_id,
        &next,
        r#"{"cursor":4}"#,
        &AutomationIntentId::from_seed("gap-consumed:next"),
        "BUY",
        &serde_json::json!({"decision_time_utc":"2026-10-14T04:00:00Z"}),
        time("2026-10-14T04:00:06Z"),
    )?);
    let view = store.automation_get_session(&session_id, time("2026-10-14T04:00:06Z"))?;
    assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("PROVIDER_ABSENCE_PROOF_CONTRADICTED")
    );
    assert_eq!(
        view.last_finalized_candle_at,
        Some(time("2026-10-14T03:00:00Z"))
    );
    assert_eq!(durable_counts(&store, &session_id)?, (2, 2));
    Ok(())
}

#[test]
fn restart_replay_steps_across_the_same_confirmed_absence() -> Result<(), LabError> {
    let root = TestRoot::new("restart");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-restart")?;
    confirm_one_hour_absence(&mut store)?;
    drop(store);
    let mut store = Store::open(&root.0)?;
    assert_eq!(
        store.automation_require_restart_reconciliation(time("2026-10-14T03:00:02Z"))?,
        1
    );
    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:03Z"
    )?);
    let view = store.automation_get_session(&session_id, time("2026-10-14T03:00:03Z"))?;
    assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK")
    );
    assert_eq!(
        view.last_finalized_candle_at,
        Some(time("2026-10-14T03:00:00Z"))
    );
    assert_eq!(durable_counts(&store, &session_id)?, (2, 2));
    Ok(())
}

#[test]
fn runtime_recovery_mark_rejudges_evidence_in_its_own_transaction() -> Result<(), LabError> {
    let root = TestRoot::new("atomic-mark");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-atomic")?;
    let post_gap = completed_test_observation("2026-10-14T02:00:00Z", "2026-10-14T03:00:00Z")?;
    let now = time("2026-10-14T03:00:03Z");
    assert!(matches!(
        store.automation_cursor_gap(&session_id, &post_gap, now)?,
        backcraft_engine::automation::AutomationCursorGap::RecoveryRequired
    ));
    // Confirmation lands between the runtime's pre-check and its mark: the
    // mark reports the new evidence and writes nothing.
    confirm_one_hour_absence(&mut store)?;
    assert!(matches!(
        store.automation_fail_closed_candle_gap(&session_id, &post_gap, now)?,
        backcraft_engine::automation::AutomationCursorGap::ProviderConfirmedAbsent(_)
    ));
    let view = store.automation_get_session(&session_id, now)?;
    assert_eq!(view.state, AutomationSessionState::Running);
    assert_eq!(view.recovery_reason, None);

    let unexplained = completed_test_observation("2026-10-14T04:00:00Z", "2026-10-14T05:00:00Z")?;
    assert!(matches!(
        store.automation_fail_closed_candle_gap(&session_id, &unexplained, now)?,
        backcraft_engine::automation::AutomationCursorGap::RecoveryRequired
    ));
    let view = store.automation_get_session(&session_id, now)?;
    assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("MISSING_FINALIZED_CANDLE_GAP")
    );
    assert_eq!(durable_counts(&store, &session_id)?, (1, 1));
    Ok(())
}

/// A gap under an account-flow fence keeps the fence's reason and cursor; the
/// operator learns once, not once per bar, that the session can no longer
/// supply a fresh mark.
#[test]
fn a_gap_under_an_account_flow_fence_is_told_once() -> Result<(), LabError> {
    let root = TestRoot::new("flow-fence-gap");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-flow-fence")?;
    store
        .connection
        .execute(
            "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION',\
             recovery_reason='LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' WHERE session_id=?1",
            [session_id.as_str()],
        )
        .map_err(sql_error)?;
    let now = time("2026-10-14T05:00:03Z");
    let before = store.automation_get_session(&session_id, now)?;
    let unexplained = completed_test_observation("2026-10-14T04:00:00Z", "2026-10-14T05:00:00Z")?;
    for _ in 0..2 {
        store.automation_fail_closed_candle_gap(&session_id, &unexplained, now)?;
    }
    let view = store.automation_get_session(&session_id, now)?;
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION")
    );
    assert_eq!(
        view.last_finalized_candle_at,
        before.last_finalized_candle_at
    );
    let told: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM automation_session_events WHERE session_id=?1 \
             AND kind='RECOVERY_BLOCKED' \
             AND json_extract(detail_json,'$.stage')='FEED_GAP_DURING_ACCOUNT_FLOW_FENCE'",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    assert_eq!(told, 1);
    Ok(())
}

/// Change one byte of the stored proof so its recorded digest no longer holds.
fn corrupt_stored_proof(store: &Store) -> Result<(), LabError> {
    let changed = store
        .connection
        .execute(
            "UPDATE provider_absence_spans SET proof_json=proof_json||' '",
            [],
        )
        .map_err(sql_error)?;
    assert_eq!(changed, 1);
    Ok(())
}

fn recovery_reason(
    store: &Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    at: &str,
) -> Result<(AutomationSessionState, Option<String>), LabError> {
    let view = store.automation_get_session(session_id, time(at))?;
    Ok((view.state, view.recovery_reason))
}

#[test]
fn corrupt_absence_evidence_enters_recovery_naming_the_cause() -> Result<(), LabError> {
    let root = TestRoot::new("corrupt");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-corrupt")?;
    confirm_one_hour_absence(&mut store)?;
    corrupt_stored_proof(&store)?;
    assert!(!record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:03Z"
    )?);
    assert_eq!(
        recovery_reason(&store, &session_id, "2026-10-14T03:00:03Z")?,
        (
            AutomationSessionState::NeedsReconciliation,
            Some("PROVIDER_ABSENCE_EVIDENCE_CORRUPT".into())
        )
    );
    assert_eq!(durable_counts(&store, &session_id)?, (1, 1));
    Ok(())
}

#[test]
fn a_consumed_proof_record_changed_since_stops_the_next_candle() -> Result<(), LabError> {
    let root = TestRoot::new("consumed-corrupt");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-consumed-corrupt")?;
    confirm_one_hour_absence(&mut store)?;
    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:03Z"
    )?);
    corrupt_stored_proof(&store)?;
    // The next candle re-checks the consumed proof's record and fails closed.
    let next = completed_test_observation("2026-10-14T03:00:00Z", "2026-10-14T04:00:00Z")?;
    assert!(!store.automation_record_decision(
        &session_id,
        &next,
        r#"{"cursor":4}"#,
        &AutomationIntentId::from_seed("gap-consumed-corrupt:next"),
        "HOLD",
        &serde_json::json!({"decision_time_utc":"2026-10-14T04:00:00Z"}),
        time("2026-10-14T04:00:06Z"),
    )?);
    assert_eq!(
        recovery_reason(&store, &session_id, "2026-10-14T04:00:06Z")?
            .1
            .as_deref(),
        Some("PROVIDER_ABSENCE_EVIDENCE_CORRUPT")
    );
    Ok(())
}

#[test]
fn future_dated_absence_evidence_enters_recovery_naming_the_cause() -> Result<(), LabError> {
    let root = TestRoot::new("future");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-future")?;
    confirm_one_hour_absence(&mut store)?;
    // The confirming read is stamped 03:00:02; a decision at 03:00:01 predates it.
    assert!(!record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:01Z"
    )?);
    assert_eq!(
        recovery_reason(&store, &session_id, "2026-10-14T03:00:01Z")?
            .1
            .as_deref(),
        Some("PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED")
    );
    Ok(())
}

#[test]
fn consumed_proofs_over_the_session_bound_enter_recovery() -> Result<(), LabError> {
    let root = TestRoot::new("over-limit");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-over-limit")?;
    let next: i64 = store
        .connection
        .query_row(
            "SELECT MAX(sequence)+1 FROM automation_session_events WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let over = i64::try_from(super::candle_gap::MAX_SESSION_PROVIDER_PROOFS + 1)
        .map_err(|_| LabError::ResourceLimit("fixture bound".into()))?;
    for offset in 0..over {
        let proof = ContentHash::of_bytes(format!("consumed-{offset}").as_bytes());
        store
            .connection
            .execute(
                "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                 VALUES (?1,?2,'CANDLE_OBSERVED','2026-10-14T01:00:01Z',?3)",
                params![
                    session_id.as_str(),
                    next + offset,
                    serde_json::json!({"provider_absence_proof_ids":[proof]}).to_string(),
                ],
            )
            .map_err(sql_error)?;
    }
    assert_eq!(
        store.automation_fail_closed_withdrawn_absence_proofs(
            &session_id,
            time("2026-10-14T01:30:00Z")
        )?,
        AutomationProofRecheck::Recovered("PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT")
    );
    assert_eq!(
        recovery_reason(&store, &session_id, "2026-10-14T01:30:00Z")?,
        (
            AutomationSessionState::NeedsReconciliation,
            Some("PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT".into())
        )
    );
    Ok(())
}

#[test]
fn the_tick_check_fails_a_running_session_closed_on_a_late_contradiction() -> Result<(), LabError> {
    let root = TestRoot::new("tick-contradiction");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-tick")?;
    confirm_one_hour_absence(&mut store)?;
    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:03Z"
    )?);
    assert_eq!(
        store.automation_fail_closed_withdrawn_absence_proofs(
            &session_id,
            time("2026-10-14T03:10:00Z")
        )?,
        AutomationProofRecheck::Standing
    );
    let late = observe_h1_page(
        &mut store,
        &[
            "2026-10-14T00:00:00Z",
            "2026-10-14T01:00:00Z",
            "2026-10-14T02:00:00Z",
        ],
        "2026-10-14T03:20:00Z",
    );
    assert!(matches!(late, Err(LabError::Conflict(_))));
    // No candle is needed: the check runs on the tick itself.
    assert_eq!(
        store.automation_fail_closed_withdrawn_absence_proofs(
            &session_id,
            time("2026-10-14T03:20:01Z")
        )?,
        AutomationProofRecheck::Recovered("PROVIDER_ABSENCE_PROOF_CONTRADICTED")
    );
    assert_eq!(
        recovery_reason(&store, &session_id, "2026-10-14T03:20:01Z")?.0,
        AutomationSessionState::NeedsReconciliation
    );
    Ok(())
}

/// One unconfirmed read of the 01:00 absence, then the session's first look
/// at the post-gap candle and the durable wait record, both at `seen_at`.
fn begin_confirmation_wait(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    pending_read_at: &str,
    seen_at: &str,
) -> Result<(), LabError> {
    let opens = ["2026-10-14T00:00:00Z", "2026-10-14T02:00:00Z"];
    assert!(observe_h1_page(store, &opens, pending_read_at)?.pending_confirmation);
    let waited = record_post_gap_decision(store, session_id, seen_at);
    assert!(
        matches!(&waited, Err(LabError::BlockedEvidence(reason)) if reason.contains("AWAITING_PROVIDER_ABSENCE_CONFIRMATION")),
        "{waited:?}"
    );
    let post_gap = completed_test_observation("2026-10-14T02:00:00Z", "2026-10-14T03:00:00Z")?;
    assert!(store.automation_record_absence_confirmation_wait(
        session_id,
        &post_gap,
        time(seen_at)
    )?);
    // One record per gap.
    assert!(!store.automation_record_absence_confirmation_wait(
        session_id,
        &post_gap,
        time(seen_at)
    )?);
    Ok(())
}

fn still_waiting(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    at: &str,
) -> bool {
    matches!(
        record_post_gap_decision(store, session_id, at),
        Err(LabError::BlockedEvidence(reason)) if reason.contains("AWAITING_PROVIDER_ABSENCE_CONFIRMATION")
    )
}

#[test]
fn a_confirmation_wait_that_outlasts_the_feed_age_limit_enters_recovery() -> Result<(), LabError> {
    // max_feed_age_seconds is 60; the wait begins at 03:00:02.
    let root = TestRoot::new("wait-timeout");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-wait-timeout")?;
    begin_confirmation_wait(
        &mut store,
        &session_id,
        "2026-10-14T03:00:01Z",
        "2026-10-14T03:00:02Z",
    )?;
    assert!(still_waiting(
        &mut store,
        &session_id,
        "2026-10-14T03:01:02Z"
    ));
    assert!(!record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:01:03Z"
    )?);
    assert_eq!(
        recovery_reason(&store, &session_id, "2026-10-14T03:01:03Z")?
            .1
            .as_deref(),
        Some("PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT")
    );
    assert_eq!(durable_counts(&store, &session_id)?, (1, 1));
    Ok(())
}

#[test]
fn a_stale_gap_seen_first_long_after_its_close_waits_and_steps_once_confirmed()
-> Result<(), LabError> {
    // The post-gap candle closed at 03:00; the session first sees the gap two
    // hours later (restart, sleep or a stalled feed).
    let root = TestRoot::new("stale-wait");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-stale-wait")?;
    begin_confirmation_wait(
        &mut store,
        &session_id,
        "2026-10-14T05:00:01Z",
        "2026-10-14T05:00:02Z",
    )?;
    let opens = ["2026-10-14T00:00:00Z", "2026-10-14T02:00:00Z"];
    assert_eq!(
        observe_h1_page(&mut store, &opens, "2026-10-14T05:00:03Z")?
            .confirmed_spans
            .len(),
        1
    );
    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T05:00:04Z"
    )?);
    assert_eq!(
        store
            .automation_get_session(&session_id, time("2026-10-14T05:00:04Z"))?
            .last_finalized_candle_at,
        Some(time("2026-10-14T03:00:00Z"))
    );
    Ok(())
}

#[test]
fn a_restart_keeps_the_durable_start_of_a_confirmation_wait() -> Result<(), LabError> {
    let root = TestRoot::new("wait-restart");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-wait-restart")?;
    begin_confirmation_wait(
        &mut store,
        &session_id,
        "2026-10-14T05:00:01Z",
        "2026-10-14T05:00:02Z",
    )?;
    drop(store);
    let mut reopened = Store::open(&root.0)?;
    assert!(still_waiting(
        &mut reopened,
        &session_id,
        "2026-10-14T05:01:02Z"
    ));
    // Not restarted by the reopen: 61 s after the recorded start.
    assert!(!record_post_gap_decision(
        &mut reopened,
        &session_id,
        "2026-10-14T05:01:03Z"
    )?);
    assert_eq!(
        recovery_reason(&reopened, &session_id, "2026-10-14T05:01:03Z")?
            .1
            .as_deref(),
        Some("PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT")
    );
    Ok(())
}

#[test]
fn a_session_scans_only_new_events_and_still_sees_a_later_consumed_proof() -> Result<(), LabError> {
    let root = TestRoot::new("incremental-scan");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-incremental")?;
    // Scanned once with no consumed proof ...
    assert_eq!(
        store.automation_fail_closed_withdrawn_absence_proofs(
            &session_id,
            time("2026-10-14T01:30:00Z")
        )?,
        AutomationProofRecheck::Standing
    );
    // ... then a gap is stepped and its proof contradicted.
    confirm_one_hour_absence(&mut store)?;
    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:03Z"
    )?);
    assert_eq!(
        store.automation_fail_closed_withdrawn_absence_proofs(
            &session_id,
            time("2026-10-14T03:00:04Z")
        )?,
        AutomationProofRecheck::Standing
    );
    let late = observe_h1_page(
        &mut store,
        &[
            "2026-10-14T00:00:00Z",
            "2026-10-14T01:00:00Z",
            "2026-10-14T02:00:00Z",
        ],
        "2026-10-14T03:20:00Z",
    );
    assert!(matches!(late, Err(LabError::Conflict(_))));
    assert_eq!(
        store.automation_fail_closed_withdrawn_absence_proofs(
            &session_id,
            time("2026-10-14T03:20:01Z")
        )?,
        AutomationProofRecheck::Recovered("PROVIDER_ABSENCE_PROOF_CONTRADICTED")
    );
    Ok(())
}

#[test]
fn the_tick_check_sees_a_consumed_proof_record_changed_since() -> Result<(), LabError> {
    let root = TestRoot::new("tick-corrupt");
    let mut store = Store::open(&root.0)?;
    let session_id = seed_session_with_first_candle(&mut store, "gap-tick-corrupt")?;
    confirm_one_hour_absence(&mut store)?;
    assert!(record_post_gap_decision(
        &mut store,
        &session_id,
        "2026-10-14T03:00:03Z"
    )?);
    corrupt_stored_proof(&store)?;
    assert_eq!(
        store.automation_fail_closed_withdrawn_absence_proofs(
            &session_id,
            time("2026-10-14T03:30:00Z")
        )?,
        AutomationProofRecheck::Recovered("PROVIDER_ABSENCE_EVIDENCE_CORRUPT")
    );
    Ok(())
}
