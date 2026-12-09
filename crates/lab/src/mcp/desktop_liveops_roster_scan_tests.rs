//! The live-ops roster reads past the first session page, so a LIVE session
//! behind more than one page of newer MOCK sessions is still listed.

use super::{LiveOpsTempRoot, post_live_ops};
use crate::contracts::{
    AutomationRiskPolicy, AutomationSessionMode, AutomationSessionWrite, CandleInterval,
    ContentHash, MarketId, PolicyWrite, RequestId, UtcTimestamp,
};
use crate::storage::owner::DatabaseOwner;
use axum::http::StatusCode;

/// Newer MOCK sessions than one session-list page holds.
const NEWER_MOCK_SESSIONS: i64 = 55;

#[tokio::test]
async fn live_session_behind_a_page_of_newer_mock_sessions_stays_in_the_roster() {
    let root = LiveOpsTempRoot::new("roster-scan");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open db");
    let start = UtcTimestamp::parse_rfc3339("2026-10-15T00:00:00Z").expect("valid time");

    let (_, _, definition) = crate::contracts::builtin_policy_definitions()
        .expect("builtin defs")
        .into_iter()
        .next()
        .expect("at least one builtin");
    let revision = owner
        .handle()
        .call("seed_roster_scan_policy", move |store| {
            store.write_policy(
                &PolicyWrite::Create {
                    request_id: RequestId::new("roster-scan-policy")?,
                    definition,
                },
                start,
            )
        })
        .await
        .expect("create policy");
    let reference = revision.snapshot.reference.clone();
    let snapshot = revision.snapshot.clone();

    owner
        .handle()
        .call("seed_roster_scan_sessions", move |store| {
            let risk: AutomationRiskPolicy = serde_json::from_value(serde_json::json!({
                "max_order_notional_krw": "100000",
                "max_daily_notional_krw": "1000000",
                "max_asset_exposure_krw": "500000",
                "max_daily_loss_krw": "50000",
                "max_open_orders": 2,
                "max_orders_per_interval": 1,
                "max_balance_age_seconds": 30,
                "max_feed_age_seconds": 90
            }))?;
            store.automation_write(
                &AutomationSessionWrite::Start {
                    request_id: RequestId::new("roster-scan-live")?,
                    policy_ref: reference.clone(),
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    decision_interval: CandleInterval::H1,
                    mode: AutomationSessionMode::Live,
                    risk: risk.clone(),
                },
                Some(snapshot.clone()),
                Some(format!(
                    "live:upbit:{}",
                    ContentHash::of_bytes(b"roster-scan-acct")
                )),
                start,
            )?;
            for index in 1..=NEWER_MOCK_SESSIONS {
                let at = UtcTimestamp(start.0 + chrono::Duration::seconds(index));
                let started = store.automation_write(
                    &AutomationSessionWrite::Start {
                        request_id: RequestId::new(format!("roster-scan-mock-{index}"))?,
                        policy_ref: reference.clone(),
                        market: MarketId::parse_upbit("KRW-ETH")?,
                        decision_interval: CandleInterval::H1,
                        mode: AutomationSessionMode::Mock,
                        risk: risk.clone(),
                    },
                    Some(snapshot.clone()),
                    Some("mock:upbit-default".to_owned()),
                    at,
                )?;
                store.automation_write(
                    &AutomationSessionWrite::Stop {
                        request_id: RequestId::new(format!("roster-scan-stop-{index}"))?,
                        session_id: started.session.session_id.clone(),
                        expected_sequence: started.session.sequence,
                    },
                    None,
                    None,
                    at,
                )?;
            }
            Ok(())
        })
        .await
        .expect("seed sessions");

    let app = super::super::super::router(owner.handle(), None);
    let (status, body) = post_live_ops(app, b"{}").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let roster = body["roster"].as_array().expect("roster array");
    assert_eq!(roster.len(), 1, "{body}");
    assert_eq!(roster[0]["session"]["mode"], "LIVE");
    assert_eq!(roster[0]["session"]["market"], "KRW-BTC");
    assert_eq!(body["roster_truncated"], false);

    owner.shutdown().expect("shutdown owner");
}
