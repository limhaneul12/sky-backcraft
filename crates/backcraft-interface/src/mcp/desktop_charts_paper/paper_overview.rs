//! Paper Arena overview projection and atomic stop-all endpoints for the Desktop UI.

use super::format_exact_decimal;
use crate::contracts::{
    PaperFreshness, PaperSessionState, PaperSessionView, ProviderRecoveryProgressSummary,
    RealtimeConnectionState, RealtimeFeedStatus, RealtimeReconnectSample, RealtimeStatus,
    UtcTimestamp,
};
use crate::mcp::desktop_api::{DesktopApiState, error_response, json_response, lab_error_response};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const PAPER_OVERVIEW_LIMIT: u32 = 50;
const MAX_PAPER_RECENT_RECONNECTS: usize = 4;

/// WebSocket continuity banner facts for the Paper Arena header (UI derives tone and copy).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperWsBannerDto {
    pub state: RealtimeConnectionState,
    pub is_recovering: bool,
    pub events_last_60s: u64,
    pub last_received_at_utc: Option<UtcTimestamp>,
    pub recovery_pages_scanned: Option<u32>,
    pub recovery_page_limit: Option<u32>,
}

/// Recent reconnect sample for the Paper Arena continuity strip (UI formats KST clock & duration).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperReconnectItemDto {
    pub disconnected_at_utc: UtcTimestamp,
    pub reconnected_at_utc: UtcTimestamp,
    pub duration_ms: u64,
    pub reason: String,
}

/// Typed domain status for one market's paper realtime stream (UI renders badge tone & copy).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PaperMarketWsStatusDto {
    RecoveringRest,
    ConfirmingRest,
    SessionStopped,
    SessionPaused,
    RealtimeOk,
    FeedDelayed,
    Connecting,
}

/// Per-market realtime readiness and exact return projection for one paper session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperMarketOverviewDto {
    pub market: String,
    pub ws_status: PaperMarketWsStatusDto,
    pub return_ratio: Option<String>,
    pub last_ws_received_at_utc: Option<UtcTimestamp>,
    pub recovery_progress: Option<ProviderRecoveryProgressSummary>,
}

/// Paper session joined with strategy metadata and per-market realtime projections.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionOverviewDto {
    pub session: PaperSessionView,
    pub strategy_name: String,
    pub rules_summary: String,
    pub market_views: Vec<PaperMarketOverviewDto>,
}

/// Single-trip Paper Arena overview response (`GET /desktop/ui/paper-overview`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperOverviewResponse {
    pub active_count: usize,
    pub stopped_count: usize,
    pub ws_banner: PaperWsBannerDto,
    pub recent_reconnects: Vec<PaperReconnectItemDto>,
    pub sessions: Vec<PaperSessionOverviewDto>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PaperStopAllRequest {}

/// Response payload for `POST /desktop/ui/paper-stop-all`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperStopAllResponse {
    pub stopped_count: usize,
}

/// `GET /desktop/ui/paper-overview`: single-trip join of paper sessions, policy metadata,
/// and live WebSocket continuity status.
pub(in crate::mcp::desktop_api) async fn paper_overview(
    State(state): State<DesktopApiState>,
) -> Response {
    let now = UtcTimestamp::now();
    let realtime = state.jobs.as_ref().map_or_else(
        || RealtimeStatus {
            observed_at_utc: now,
            market: RealtimeFeedStatus::unavailable(),
            private: RealtimeFeedStatus::unavailable(),
        },
        backcraft_runtime::jobs::JobService::realtime_status,
    );
    let result = state
        .database
        .call("desktop_ui_paper_overview", move |store| {
            let page = store.paper_list_sessions(None, PAPER_OVERVIEW_LIMIT, now)?;
            let policies = store.list_policies_overview()?;
            Ok(build_paper_overview_response(
                page.items,
                policies.items,
                &realtime.market,
            ))
        })
        .await;
    match result {
        Ok(overview) => json_response(StatusCode::OK, &overview),
        Err(error) => lab_error_response(&error),
    }
}

/// `POST /desktop/ui/paper-stop-all`: atomically stop all non-`STOPPED` paper sessions.
pub(in crate::mcp::desktop_api) async fn paper_stop_all(
    State(state): State<DesktopApiState>,
    body: Bytes,
) -> Response {
    if !body.is_empty()
        && let Err(error) = serde_json::from_slice::<PaperStopAllRequest>(&body)
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            &format!("invalid paper-stop-all payload: {error}"),
        );
    }
    let now = UtcTimestamp::now();
    let result = state
        .database
        .call("desktop_ui_paper_stop_all", move |store| {
            store.stop_all_active_paper_sessions(now)
        })
        .await;
    match result {
        Ok(stopped_count) => json_response(StatusCode::OK, &PaperStopAllResponse { stopped_count }),
        Err(error) => lab_error_response(&error),
    }
}

fn build_paper_overview_response(
    sessions: Vec<PaperSessionView>,
    policies: Vec<backcraft_storage::storage::PolicyOverviewEntry>,
    market_feed: &RealtimeFeedStatus,
) -> PaperOverviewResponse {
    let policy_lookup: HashMap<String, (String, String)> = policies
        .into_iter()
        .map(|entry| (entry.policy_id, (entry.name, entry.rules_summary)))
        .collect();

    let ws_banner = build_paper_ws_banner(market_feed);
    let recent_reconnects = format_paper_recent_reconnects(&market_feed.recent_reconnects);

    let mut active_count = 0_usize;
    let mut stopped_count = 0_usize;
    let mut session_views = Vec::with_capacity(sessions.len());

    for session in sessions {
        if session.state == PaperSessionState::Stopped {
            stopped_count = stopped_count.saturating_add(1);
        } else {
            active_count = active_count.saturating_add(1);
        }
        let (strategy_name, rules_summary) = policy_lookup
            .get(session.policy_ref.policy_id.as_str())
            .cloned()
            .unwrap_or_else(|| ("전략".to_owned(), String::new()));
        let market_views = session
            .markets
            .iter()
            .map(|market_snapshot| {
                let sub = market_feed.subscription_readiness.iter().find(|entry| {
                    entry.market == market_snapshot.market
                        && entry.interval == session.decision_interval
                });
                let ws_status =
                    paper_market_ws_status(session.state, market_snapshot.freshness, sub);
                let return_ratio = market_snapshot.equity.and_then(|equity| {
                    let initial = market_snapshot.initial_cash.get();
                    if initial <= Decimal::ZERO {
                        return None;
                    }
                    equity
                        .get()
                        .checked_sub(initial)
                        .and_then(|pnl| pnl.checked_div(initial))
                        .map(format_exact_decimal)
                });
                let last_ws_received_at_utc = sub
                    .and_then(|entry| entry.last_received_at_utc)
                    .or(market_snapshot.last_source_event_at);
                let recovery_progress = sub
                    .and_then(|entry| entry.provider_recovery_progress.as_ref())
                    .filter(|progress| is_active_recovery_progress(progress))
                    .cloned();
                PaperMarketOverviewDto {
                    market: market_snapshot.market.code(),
                    ws_status,
                    return_ratio,
                    last_ws_received_at_utc,
                    recovery_progress,
                }
            })
            .collect();

        session_views.push(PaperSessionOverviewDto {
            session,
            strategy_name,
            rules_summary,
            market_views,
        });
    }

    PaperOverviewResponse {
        active_count,
        stopped_count,
        ws_banner,
        recent_reconnects,
        sessions: session_views,
    }
}

const fn is_active_recovery_progress(progress: &ProviderRecoveryProgressSummary) -> bool {
    progress.next_page_to_utc.is_some() || progress.pending_absence_confirmation
}

pub(super) fn build_paper_ws_banner(market_feed: &RealtimeFeedStatus) -> PaperWsBannerDto {
    let active_recovery = market_feed.subscription_readiness.iter().find_map(|sub| {
        sub.provider_recovery_progress
            .as_ref()
            .filter(|progress| is_active_recovery_progress(progress))
    });
    let is_recovering =
        market_feed.state == RealtimeConnectionState::Recovering || active_recovery.is_some();

    PaperWsBannerDto {
        state: market_feed.state,
        is_recovering,
        events_last_60s: market_feed.events_last_60s,
        last_received_at_utc: market_feed.last_received_at_utc,
        recovery_pages_scanned: active_recovery.map(|progress| progress.pages_scanned),
        recovery_page_limit: active_recovery.map(|progress| progress.page_limit),
    }
}

pub(super) fn format_paper_recent_reconnects(
    samples: &[RealtimeReconnectSample],
) -> Vec<PaperReconnectItemDto> {
    let mut ordered = samples.to_vec();
    ordered.sort_by_key(|sample| std::cmp::Reverse(sample.reconnected_at_utc));
    ordered
        .into_iter()
        .take(MAX_PAPER_RECENT_RECONNECTS)
        .map(|sample| PaperReconnectItemDto {
            disconnected_at_utc: sample.disconnected_at_utc,
            reconnected_at_utc: sample.reconnected_at_utc,
            duration_ms: sample.duration_ms,
            reason: sample.reason,
        })
        .collect()
}

pub(super) fn paper_market_ws_status(
    session_state: PaperSessionState,
    freshness: PaperFreshness,
    sub: Option<&crate::contracts::RealtimeSubscriptionReadiness>,
) -> PaperMarketWsStatusDto {
    if sub
        .and_then(|entry| entry.provider_recovery_progress.as_ref())
        .is_some_and(is_active_recovery_progress)
    {
        return PaperMarketWsStatusDto::RecoveringRest;
    }
    if sub.is_some_and(|entry| entry.pending_rest_confirmation) {
        return PaperMarketWsStatusDto::ConfirmingRest;
    }
    if session_state == PaperSessionState::Stopped {
        return PaperMarketWsStatusDto::SessionStopped;
    }
    if session_state == PaperSessionState::Paused {
        return PaperMarketWsStatusDto::SessionPaused;
    }
    if sub.is_some_and(|entry| entry.ready) || freshness == PaperFreshness::Live {
        return PaperMarketWsStatusDto::RealtimeOk;
    }
    if matches!(freshness, PaperFreshness::Delayed | PaperFreshness::Stale) {
        return PaperMarketWsStatusDto::FeedDelayed;
    }
    PaperMarketWsStatusDto::Connecting
}
