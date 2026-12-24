//! The live-ops roster selects LIVE sessions by mode, so a LIVE session
//! behind more than one page of newer MOCK sessions is still listed, and a
//! roster over its bound says so.

use super::{LiveOpsTempRoot, post_live_ops};
use crate::contracts::{
    AutomationRiskPolicy, AutomationSessionMode, AutomationSessionState, AutomationSessionWrite,
    CandleInterval, ContentHash, FrozenPolicyRevision, MarketId, PolicyRevisionRef, PolicyWrite,
    RequestId, UtcTimestamp,
};
use axum::http::StatusCode;
use backcraft_storage::storage::Store;
use backcraft_storage::storage::owner::DatabaseOwner;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use std::collections::HashSet;

/// Newer MOCK sessions than one session-list page holds.
const NEWER_MOCK_SESSIONS: i64 = 55;

fn start() -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339("2026-10-15T00:00:00Z").expect("valid time")
}

fn risk() -> AutomationRiskPolicy {
    serde_json::from_value(serde_json::json!({
        "max_order_notional_krw": "100000",
        "max_daily_notional_krw": "1000000",
        "max_asset_exposure_krw": "500000",
        "max_daily_loss_krw": "50000",
        "max_open_orders": 2,
        "max_orders_per_interval": 1,
        "max_balance_age_seconds": 30,
        "max_feed_age_seconds": 90,
        "hard_stop_loss_bps": 500,
        "max_orderbook_age_seconds": 5,
        "max_spread_bps": 30,
        "max_estimated_slippage_bps": 30
    }))
    .expect("risk policy")
}

async fn seed_policy(owner: &DatabaseOwner) -> (PolicyRevisionRef, FrozenPolicyRevision) {
    let definition =
        backcraft_engine::engine::test_support::always_long_policy("roster-scan-policy").definition;
    let revision = owner
        .handle()
        .call("seed_roster_scan_policy", move |store| {
            store.write_policy(
                &PolicyWrite::Create {
                    request_id: RequestId::new("roster-scan-policy")?,
                    definition,
                },
                start(),
            )
        })
        .await
        .expect("create policy");
    (
        revision.snapshot.reference.clone(),
        revision.snapshot.clone(),
    )
}

/// Start one session of `mode` at `start() + offset_seconds`; a MOCK one is
/// stopped right away.
fn start_session(
    store: &mut Store,
    policy: &(PolicyRevisionRef, FrozenPolicyRevision),
    label: &str,
    market: &str,
    mode: AutomationSessionMode,
    offset_seconds: i64,
) -> Result<(), crate::contracts::LabError> {
    let stop = mode == AutomationSessionMode::Mock;
    start_session_then(store, policy, label, market, mode, offset_seconds, stop)
}

/// Start one session of `mode` at `start() + offset_seconds`, and stop it
/// right away when `stop` is set.
fn start_session_then(
    store: &mut Store,
    policy: &(PolicyRevisionRef, FrozenPolicyRevision),
    label: &str,
    market: &str,
    mode: AutomationSessionMode,
    offset_seconds: i64,
    stop: bool,
) -> Result<(), crate::contracts::LabError> {
    let at = UtcTimestamp(start().0 + chrono::Duration::seconds(offset_seconds));
    let account = match mode {
        AutomationSessionMode::Live => {
            format!("live:upbit:{}", ContentHash::of_bytes(b"roster-scan-acct"))
        }
        AutomationSessionMode::Mock => "mock:upbit-default".to_owned(),
    };
    let mut start_write = AutomationSessionWrite::Start {
        request_id: RequestId::new(format!("roster-scan-{label}"))?,
        policy_ref: policy.0.clone(),
        market: MarketId::parse_upbit(market)?,
        decision_interval: CandleInterval::H1,
        mode,
        risk: risk(),
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    if mode == AutomationSessionMode::Live {
        let approval_id =
            backcraft_storage::storage::test_support::register_matching_live_approval_for_test(
                store,
                &account,
                &policy.1,
                &start_write,
                at,
            )?;
        if let AutomationSessionWrite::Start {
            approval_id: slot, ..
        } = &mut start_write
        {
            *slot = Some(approval_id);
        }
    }
    let started =
        store.automation_write(&start_write, Some(policy.1.clone()), Some(account), at)?;
    if stop {
        store.automation_write(
            &AutomationSessionWrite::Stop {
                request_id: RequestId::new(format!("roster-scan-stop-{label}"))?,
                session_id: started.session.session_id.clone(),
                expected_sequence: started.session.sequence,
            },
            None,
            None,
            at,
        )?;
    }
    Ok(())
}

#[tokio::test]
async fn live_session_behind_a_page_of_newer_mock_sessions_stays_in_the_roster() {
    let root = LiveOpsTempRoot::new("roster-scan");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open db");
    let policy = seed_policy(&owner).await;
    owner
        .handle()
        .call("seed_roster_scan_sessions", move |store| {
            start_session(
                store,
                &policy,
                "live",
                "KRW-BTC",
                AutomationSessionMode::Live,
                0,
            )?;
            for index in 1..=NEWER_MOCK_SESSIONS {
                start_session(
                    store,
                    &policy,
                    &format!("mock-{index}"),
                    "KRW-ETH",
                    AutomationSessionMode::Mock,
                    index,
                )?;
            }
            Ok(())
        })
        .await
        .expect("seed sessions");

    let app = super::super::super::router(owner.handle());
    let (status, body) = post_live_ops(app, b"{}").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let roster = body["roster"].as_array().expect("roster array");
    assert_eq!(roster.len(), 1, "{body}");
    assert_eq!(roster[0]["session"]["mode"], "LIVE");
    assert_eq!(roster[0]["session"]["market"], "KRW-BTC");
    assert_eq!(body["roster_truncated"], false);

    owner.shutdown().expect("shutdown owner");
}

#[tokio::test]
async fn live_sessions_over_the_bound_are_cut_newest_first_and_flagged() {
    let root = LiveOpsTempRoot::new("roster-bound");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open db");
    let policy = seed_policy(&owner).await;
    let read = owner
        .handle()
        .call("seed_and_read_roster_bound", move |store| {
            for (index, market) in [(0, "KRW-BTC"), (2, "KRW-XRP"), (4, "KRW-ETH")] {
                start_session(
                    store,
                    &policy,
                    &format!("live-{index}"),
                    market,
                    AutomationSessionMode::Live,
                    index,
                )?;
                start_session(
                    store,
                    &policy,
                    &format!("mock-{index}"),
                    "KRW-ETH",
                    AutomationSessionMode::Mock,
                    index + 1,
                )?;
            }
            let now = start();
            Ok((
                store.automation_live_session_views(2, now, LiveExecutionPolicy::Disabled)?,
                store.automation_live_session_views(3, now, LiveExecutionPolicy::Disabled)?,
            ))
        })
        .await
        .expect("seed and read");

    let ((cut, cut_flag), (whole, whole_flag)) = read;
    let markets = |views: &[crate::contracts::AutomationSessionView]| {
        views
            .iter()
            .map(|view| view.market.code())
            .collect::<Vec<_>>()
    };
    assert!(cut_flag);
    assert_eq!(markets(&cut), ["KRW-ETH", "KRW-XRP"]);
    assert!(!whole_flag);
    assert_eq!(markets(&whole), ["KRW-ETH", "KRW-XRP", "KRW-BTC"]);
    assert!(
        whole
            .iter()
            .all(|view| view.mode == AutomationSessionMode::Live)
    );
    let ids = whole
        .iter()
        .map(|view| view.session_id.clone())
        .collect::<HashSet<_>>();
    assert_eq!(ids.len(), whole.len());

    owner.shutdown().expect("shutdown owner");
}

#[tokio::test]
async fn a_running_live_session_behind_newer_stopped_ones_stays_within_the_bound() {
    let root = LiveOpsTempRoot::new("roster-terminal-last");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open db");
    let policy = seed_policy(&owner).await;
    let (cut, truncated) = owner
        .handle()
        .call("seed_and_read_roster_terminal_last", move |store| {
            start_session(
                store,
                &policy,
                "live-running",
                "KRW-BTC",
                AutomationSessionMode::Live,
                0,
            )?;
            // More stopped LIVE sessions than the bound, all newer.
            for index in 1..=3 {
                start_session_then(
                    store,
                    &policy,
                    &format!("live-stopped-{index}"),
                    "KRW-ETH",
                    AutomationSessionMode::Live,
                    index,
                    true,
                )?;
            }
            store.automation_live_session_views(2, start(), LiveExecutionPolicy::Disabled)
        })
        .await
        .expect("seed and read");

    assert!(truncated);
    assert_eq!(cut.len(), 2);
    assert_eq!(cut[0].market.code(), "KRW-BTC");
    assert_ne!(cut[0].state, AutomationSessionState::Stopped);
    assert_eq!(cut[1].state, AutomationSessionState::Stopped);
    assert_eq!(cut[1].market.code(), "KRW-ETH");

    owner.shutdown().expect("shutdown owner");
}
