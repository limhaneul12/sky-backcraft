//! Desktop UI fast-batch endpoints for backtest charts, exact Decimal CSV export,
//! single-trip policy revision reads, and paper-trading overview / batch stop.

use super::{DesktopApiState, error_response, json_response, lab_error_response};
use crate::contracts::{
    CandleInterval, EpisodeRecord, FillRecord, FillTiming, LabError, LedgerSection, ModelId,
    OrderRecord, PaperFreshness, PaperSessionState, PaperSessionView, PolicyId, PolicyRevisionId,
    ProviderRecoveryProgressSummary, RealtimeConnectionState, RealtimeFeedStatus,
    RealtimeReconnectSample, RealtimeStatus, RunId, Side, SignalRecord, StrategyKind, UtcTimestamp,
};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response};
use backcraft_storage::storage::{
    EquityChartProjection, ModelCostSummary, ModelResultSummary, ModelSectionRecords,
    RunChartBundleInputs, RunResultSummary,
};
use chrono::Duration;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const DEFAULT_CHART_BUNDLE_MAX_POINTS: u32 = 1_024;
const MAX_CHART_MARKERS: usize = 4_000;
const PAPER_OVERVIEW_LIMIT: u32 = 50;
const MAX_PAPER_RECENT_RECONNECTS: usize = 4;

/// Request payload for `POST /desktop/ui/run-chart-bundle`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunChartBundleRequest {
    pub run_id: RunId,
    #[serde(default)]
    pub model_id: Option<ModelId>,
    #[serde(default)]
    pub preferred_policy_id: Option<PolicyId>,
    #[serde(default)]
    pub max_points: Option<usize>,
}

/// One causal indicator overlay point computed on the full-resolution series before downsampling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartOverlayPointDto {
    pub time_utc: UtcTimestamp,
    pub value: f64,
}

/// One confirmed fill or blocked-signal marker positioned on the chart time axis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChartMarkerDto {
    pub time_utc: UtcTimestamp,
    pub side: String,
    pub text: String,
}

/// Combined summary, cost attribution, sampled equity projection, exact KPIs,
/// causal EMA(20/60) overlays, and chart markers for one run model.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunChartBundleResponse {
    pub summary: RunResultSummary,
    pub selected_model_id: ModelId,
    pub model_costs: ModelCostSummary,
    pub equity_chart: EquityChartProjection,
    pub net_pnl: Option<String>,
    pub max_drawdown_ratio: Option<String>,
    pub ema_20: Vec<ChartOverlayPointDto>,
    pub ema_60: Vec<ChartOverlayPointDto>,
    pub markers: Vec<ChartMarkerDto>,
}

/// Request payload for `POST /desktop/ui/run-ledger-csv`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunLedgerCsvRequest {
    pub run_id: RunId,
    pub model_id: ModelId,
    pub section: String,
}

/// Exact-Decimal RFC-4180 CSV response payload for one run/model ledger section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunLedgerCsvResponse {
    pub filename: String,
    pub csv: String,
    pub row_count: usize,
}

/// Request payload for `POST /desktop/ui/policy-detail`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyDetailRequest {
    pub policy_id: PolicyId,
    #[serde(default)]
    pub run_id: Option<RunId>,
    /// Exact revision of `policy_id`; takes precedence over `run_id` and never falls back.
    #[serde(default)]
    pub revision_id: Option<PolicyRevisionId>,
}

/// WebSocket continuity banner summary for the Paper Arena header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperWsBannerDto {
    pub tone: String,
    pub pulse: bool,
    pub headline_ko: String,
    pub events_last_60s: u64,
    pub last_received_at_utc: Option<UtcTimestamp>,
    pub recovery_pages_scanned: Option<u32>,
    pub recovery_page_limit: Option<u32>,
}

/// Formatted recent reconnect item for the Paper Arena continuity strip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperReconnectItemDto {
    pub disconnected_at_utc: UtcTimestamp,
    pub reconnected_at_utc: UtcTimestamp,
    pub duration_ms: u64,
    pub reason: String,
    pub disconnected_hm_kst: String,
    pub duration_ko: String,
}

/// Per-market realtime readiness and exact return projection for one paper session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperMarketOverviewDto {
    pub market: String,
    pub ws_status_label_ko: String,
    pub ws_status_tone: String,
    pub return_ratio: Option<String>,
    pub last_ws_received_at_utc: Option<UtcTimestamp>,
    pub recovery_progress: Option<ProviderRecoveryProgressSummary>,
}

/// Paper session joined with strategy metadata and Korean UI status projections.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaperSessionOverviewDto {
    pub session: PaperSessionView,
    pub strategy_name: String,
    pub rules_summary: String,
    pub interval_label_ko: String,
    pub state_label_ko: String,
    pub state_tone: String,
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

/// `POST /desktop/ui/run-chart-bundle`: 1-trip summary, costs, sampled equity,
/// exact Decimal Net `PnL` & MDD, causal EMA(20/60), and trade/blocked markers.
pub(super) async fn run_chart_bundle(
    State(state): State<DesktopApiState>,
    body: Bytes,
) -> Response {
    let request: RunChartBundleRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                &format!("invalid run-chart-bundle payload: {error}"),
            );
        }
    };
    let max_points = match request.max_points {
        Some(raw) => match u32::try_from(raw) {
            Ok(value) => value,
            Err(_) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "INVALID_REQUEST",
                    "max_points exceeds u32 range",
                );
            }
        },
        None => DEFAULT_CHART_BUNDLE_MAX_POINTS,
    };
    let run_id = request.run_id;
    let requested_model_id = request.model_id;
    let preferred_policy_id = request.preferred_policy_id;
    let result = state
        .database
        .call("desktop_ui_run_chart_bundle", move |store| {
            let RunChartBundleInputs {
                summary,
                selected_model_id,
                model_costs,
                equity_chart,
                worst_drawdown_abs,
                mark_time_bounds,
                fallback_mark_prices,
                dataset_closes,
                fills,
                blocked_signal_times,
            } = store.load_run_chart_bundle_inputs(
                &run_id,
                requested_model_id.as_ref(),
                preferred_policy_id.as_ref(),
                max_points,
            )?;

            let selected_model = summary
                .models
                .iter()
                .find(|entry| entry.model_id == selected_model_id)
                .ok_or_else(|| LabError::InvalidConfig("unknown run/model ID".into()))?;
            let net_pnl = compute_net_pnl_decimal(selected_model);
            let max_drawdown_ratio = format_worst_drawdown_ratio(worst_drawdown_abs);
            let (ema_20, ema_60) = compute_chart_emas_from_series(
                &dataset_closes,
                mark_time_bounds,
                &fallback_mark_prices,
                usize::try_from(max_points).unwrap_or(DEFAULT_CHART_BUNDLE_MAX_POINTS as usize),
            );
            let markers = build_chart_markers_from_blocked_times(&fills, &blocked_signal_times);

            Ok(RunChartBundleResponse {
                summary,
                selected_model_id,
                model_costs,
                equity_chart,
                net_pnl,
                max_drawdown_ratio,
                ema_20,
                ema_60,
                markers,
            })
        })
        .await;
    match result {
        Ok(bundle) => json_response(StatusCode::OK, &bundle),
        Err(error) => lab_error_response(&error),
    }
}

/// `POST /desktop/ui/run-ledger-csv`: server-side RFC-4180 CSV with exact Decimal strings.
pub(super) async fn run_ledger_csv(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let request: RunLedgerCsvRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                &format!("invalid run-ledger-csv payload: {error}"),
            );
        }
    };
    let section_name = request.section.trim().to_ascii_lowercase();
    let section = match section_name.as_str() {
        "fills" => LedgerSection::Fills,
        "orders" => LedgerSection::Orders,
        "episodes" => LedgerSection::Episodes,
        "signals" => LedgerSection::Signals,
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_CONFIG",
                "section must be one of fills, orders, episodes, or signals",
            );
        }
    };
    let run_id = request.run_id;
    let model_id = request.model_id;
    let result = state
        .database
        .call("desktop_ui_run_ledger_csv", move |store| {
            let summary = store
                .load_run_summary(&run_id)?
                .ok_or_else(|| LabError::InvalidConfig("unknown run ID".into()))?;
            let model = summary
                .models
                .iter()
                .find(|entry| entry.model_id == model_id)
                .ok_or_else(|| LabError::InvalidConfig("unknown run/model ID".into()))?;
            let run_created_at = store
                .load_run_header(&run_id)?
                .map(|header| header.manifest.created_at);
            let strategy_name = resolve_strategy_name(store, model)?;
            let records = store.load_model_section_records(&run_id, &model_id, section)?;
            build_ledger_csv_response(
                &summary.run_id,
                model,
                &strategy_name,
                run_created_at,
                &section_name,
                &records,
            )
        })
        .await;
    match result {
        Ok(payload) => json_response(StatusCode::OK, &payload),
        Err(error) => lab_error_response(&error),
    }
}

/// `POST /desktop/ui/policy-detail`: load the requested, run-bound or head `PolicyRevision` in
/// 1 DB call.
pub(super) async fn policy_detail(State(state): State<DesktopApiState>, body: Bytes) -> Response {
    let request: PolicyDetailRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                &format!("invalid policy-detail payload: {error}"),
            );
        }
    };
    let policy_id = request.policy_id;
    let run_id = request.run_id;
    let revision_id = request.revision_id;
    let result = state
        .database
        .call("desktop_ui_policy_detail", move |store| {
            if let Some(revision_id) = revision_id {
                return store
                    .load_policy_revision_of(&policy_id, &revision_id)?
                    .ok_or_else(|| {
                        LabError::InvalidConfig(format!(
                            "unknown policy revision: {policy_id} {revision_id}"
                        ))
                    });
            }
            if let Some(run_id) = run_id
                && let Some(header) = store.load_run_header(&run_id)?
                && let Some(plan) = store.load_plan(&header.plan_id)?
                && let Some(matched) = plan
                    .resolved
                    .policy_revisions
                    .iter()
                    .find(|revision| revision.reference.policy_id == policy_id)
                && let Some(revision) = store.load_policy_revision(&matched.reference)?
            {
                return Ok(revision);
            }
            store
                .load_head_policy_revision(&policy_id)?
                .ok_or_else(|| LabError::InvalidConfig(format!("unknown policy ID: {policy_id}")))
        })
        .await;
    match result {
        Ok(revision) => json_response(StatusCode::OK, &revision),
        Err(error) => lab_error_response(&error),
    }
}

/// `GET /desktop/ui/paper-overview`: single-trip join of paper sessions, policy metadata,
/// and live WebSocket continuity status.
pub(super) async fn paper_overview(State(state): State<DesktopApiState>) -> Response {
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
pub(super) async fn paper_stop_all(State(state): State<DesktopApiState>, body: Bytes) -> Response {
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

fn compute_net_pnl_decimal(model: &ModelResultSummary) -> Option<String> {
    let terminal = model.terminal_equity?;
    terminal
        .get()
        .checked_sub(model.initial_cash.get())
        .map(format_exact_decimal)
}

fn format_worst_drawdown_ratio(worst: Option<Decimal>) -> Option<String> {
    worst.map(|magnitude| {
        let normalized = magnitude.normalize();
        if normalized.is_zero() {
            "0".to_owned()
        } else {
            (-normalized).to_string()
        }
    })
}

#[cfg(test)]
fn compute_exact_max_drawdown_ratio(marks: &[crate::contracts::AccountMark]) -> Option<String> {
    let mut worst: Option<Decimal> = None;
    for mark in marks {
        let magnitude = mark.drawdown.get().abs();
        if worst.is_none_or(|current| magnitude > current) {
            worst = Some(magnitude);
        }
    }
    format_worst_drawdown_ratio(worst)
}

fn compute_chart_emas_from_series(
    dataset_closes: &[(UtcTimestamp, Decimal)],
    mark_time_bounds: Option<(UtcTimestamp, UtcTimestamp)>,
    fallback_mark_prices: &[(UtcTimestamp, f64)],
    max_points: usize,
) -> (Vec<ChartOverlayPointDto>, Vec<ChartOverlayPointDto>) {
    let using_dataset = !dataset_closes.is_empty();
    let raw_series: Vec<(UtcTimestamp, f64)> = if using_dataset {
        dataset_closes
            .iter()
            .filter_map(|(time, price)| {
                price.to_f64().filter(|v| v.is_finite()).map(|v| (*time, v))
            })
            .collect()
    } else {
        fallback_mark_prices.to_vec()
    };

    let deduped = deduplicate_price_series(&raw_series);
    let mut ema_20 = compute_causal_ema(&deduped, 20);
    let mut ema_60 = compute_causal_ema(&deduped, 60);

    if using_dataset && let Some((start, end)) = mark_time_bounds {
        let filtered_20: Vec<ChartOverlayPointDto> = ema_20
            .iter()
            .filter(|pt| pt.time_utc >= start && pt.time_utc <= end)
            .cloned()
            .collect();
        let filtered_60: Vec<ChartOverlayPointDto> = ema_60
            .iter()
            .filter(|pt| pt.time_utc >= start && pt.time_utc <= end)
            .cloned()
            .collect();
        if !filtered_20.is_empty() {
            ema_20 = filtered_20;
            ema_60 = filtered_60;
        }
    }

    (
        downsample_overlay(ema_20, max_points),
        downsample_overlay(ema_60, max_points),
    )
}

#[cfg(test)]
fn compute_chart_emas(
    dataset_closes: &[(UtcTimestamp, Decimal)],
    marks: &[crate::contracts::AccountMark],
    max_points: usize,
) -> (Vec<ChartOverlayPointDto>, Vec<ChartOverlayPointDto>) {
    let mark_time_bounds = marks.first().zip(marks.last()).map(|(first, last)| {
        (
            first.context.accounting_event_time,
            last.context.accounting_event_time,
        )
    });
    let fallback_prices: Vec<(UtcTimestamp, f64)> = if dataset_closes.is_empty() {
        marks
            .iter()
            .filter_map(|mark| {
                mark.mark_price
                    .get()
                    .to_f64()
                    .filter(|v| v.is_finite())
                    .map(|v| (mark.context.accounting_event_time, v))
            })
            .collect()
    } else {
        Vec::new()
    };
    compute_chart_emas_from_series(
        dataset_closes,
        mark_time_bounds,
        &fallback_prices,
        max_points,
    )
}

fn deduplicate_price_series(series: &[(UtcTimestamp, f64)]) -> Vec<(UtcTimestamp, f64)> {
    let mut ordered = series.to_vec();
    ordered.sort_by_key(|(time, _)| *time);
    let mut deduped: Vec<(UtcTimestamp, f64)> = Vec::with_capacity(ordered.len());
    for (time, value) in ordered {
        let sec = time.0.timestamp();
        if let Some(last) = deduped.last_mut()
            && last.0.0.timestamp() == sec
        {
            *last = (time, value);
        } else {
            deduped.push((time, value));
        }
    }
    deduped
}

fn compute_causal_ema(series: &[(UtcTimestamp, f64)], period: u32) -> Vec<ChartOverlayPointDto> {
    let Some(&(_, first_price)) = series.first() else {
        return Vec::new();
    };
    let k = 2.0 / (f64::from(period) + 1.0);
    let one_minus_k = 1.0 - k;
    let mut ema = first_price;
    let mut out = Vec::with_capacity(series.len());
    for &(time_utc, price) in series {
        if !price.is_finite() {
            continue;
        }
        ema = price * k + ema * one_minus_k;
        if ema.is_finite() {
            out.push(ChartOverlayPointDto {
                time_utc,
                value: ema,
            });
        }
    }
    out
}

fn downsample_overlay(
    points: Vec<ChartOverlayPointDto>,
    max_points: usize,
) -> Vec<ChartOverlayPointDto> {
    if max_points == 0 || points.len() <= max_points {
        return points;
    }
    if max_points == 1 {
        return points.last().cloned().into_iter().collect();
    }
    let last_idx = points.len() - 1;
    let denom = max_points - 1;
    let mut out = Vec::with_capacity(max_points);
    for slot in 0..max_points {
        let idx = slot.saturating_mul(last_idx) / denom;
        out.push(points[idx].clone());
    }
    out
}

fn build_chart_markers_from_blocked_times(
    fills: &[FillRecord],
    blocked_signal_times: &[UtcTimestamp],
) -> Vec<ChartMarkerDto> {
    let mut fill_markers: Vec<ChartMarkerDto> = fills
        .iter()
        .map(|fill| {
            let (side, text) = match fill.side {
                Side::Buy => ("BUY", "매수"),
                Side::Sell => ("SELL", "매도"),
            };
            ChartMarkerDto {
                time_utc: fill_timing_timestamp(&fill.timing),
                side: side.to_owned(),
                text: text.to_owned(),
            }
        })
        .collect();

    if fill_markers.len() > MAX_CHART_MARKERS {
        fill_markers.truncate(MAX_CHART_MARKERS);
    }
    let remaining_budget = MAX_CHART_MARKERS.saturating_sub(fill_markers.len());
    let mut markers = fill_markers;
    markers.extend(
        blocked_signal_times
            .iter()
            .take(remaining_budget)
            .map(|&time_utc| ChartMarkerDto {
                time_utc,
                side: "BLOCKED".to_owned(),
                text: "차단".to_owned(),
            }),
    );
    markers.sort_by(|left, right| {
        left.time_utc
            .cmp(&right.time_utc)
            .then_with(|| marker_sort_priority(&left.side).cmp(&marker_sort_priority(&right.side)))
    });
    markers
}

const fn marker_sort_priority(side: &str) -> u8 {
    match side.as_bytes() {
        b"BUY" => 0,
        b"SELL" => 1,
        _ => 2,
    }
}

const fn fill_timing_timestamp(timing: &FillTiming) -> UtcTimestamp {
    match timing {
        FillTiming::Exact { at } => *at,
        FillTiming::Interval { accounting_at, .. } => *accounting_at,
    }
}

fn resolve_strategy_name(
    store: &backcraft_storage::storage::Store,
    model: &ModelResultSummary,
) -> Result<String, LabError> {
    if let Some(policy_ref) = &model.policy_ref
        && let Some(name) = store.load_policy_name(&policy_ref.policy_id)?
    {
        return Ok(name);
    }
    Ok(strategy_kind_korean_label(model.strategy).to_owned())
}

const fn strategy_kind_korean_label(kind: StrategyKind) -> &'static str {
    match kind {
        StrategyKind::S1 => "S1 변동성 돌파",
        StrategyKind::S2 => "S2 돈치안 채널",
        StrategyKind::S3 => "S3 RSI 눌림목",
        StrategyKind::S4 => "S4 변동성 타겟팅",
        StrategyKind::S5 => "S5 추세 밴드",
        StrategyKind::BuyAndHold => "단순 보유 (Buy & Hold)",
        StrategyKind::S1CoverageControl => "S1 커버리지 대조",
        StrategyKind::Other => "사용자 전략",
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "single RFC-4180 CSV builder covers all four ledger sections and the empty-section summary row"
)]
fn build_ledger_csv_response(
    run_id: &RunId,
    model: &ModelResultSummary,
    strategy_name: &str,
    run_created_at: Option<UtcTimestamp>,
    section_name: &str,
    records: &ModelSectionRecords,
) -> Result<RunLedgerCsvResponse, LabError> {
    const HEADERS: [&str; 13] = [
        "run_id",
        "model_id",
        "market",
        "strategy",
        "policy_id",
        "revision_id",
        "section",
        "timestamp_utc",
        "side_or_status",
        "price_or_pnl",
        "quantity",
        "fee",
        "detail_json",
    ];
    let policy_id = model
        .policy_ref
        .as_ref()
        .map_or("UNAVAILABLE", |reference| reference.policy_id.as_str());
    let revision_id = model
        .policy_ref
        .as_ref()
        .map_or("UNAVAILABLE", |reference| reference.revision_id.as_str());

    let mut rows: Vec<[String; 13]> = Vec::new();
    match records {
        ModelSectionRecords::Fills(fills) => {
            for fill in fills {
                rows.push(csv_row_from_fill(
                    run_id,
                    model,
                    strategy_name,
                    policy_id,
                    revision_id,
                    fill,
                )?);
            }
        }
        ModelSectionRecords::Orders(orders) => {
            for order in orders {
                rows.push(csv_row_from_order(
                    run_id,
                    model,
                    strategy_name,
                    policy_id,
                    revision_id,
                    order,
                )?);
            }
        }
        ModelSectionRecords::Episodes(episodes) => {
            for episode in episodes {
                rows.push(csv_row_from_episode(
                    run_id,
                    model,
                    strategy_name,
                    policy_id,
                    revision_id,
                    episode,
                )?);
            }
        }
        ModelSectionRecords::Signals(signals) => {
            for signal in signals {
                rows.push(csv_row_from_signal(
                    run_id,
                    model,
                    strategy_name,
                    policy_id,
                    revision_id,
                    signal,
                )?);
            }
        }
    }

    let row_count = rows.len();
    if rows.is_empty() {
        let status = model
            .status
            .map_or_else(|| "COMPLETED".to_owned(), enum_screaming_text);
        let net_pnl = compute_net_pnl_decimal(model).unwrap_or_else(|| "UNAVAILABLE".to_owned());
        let initial = format_exact_decimal(model.initial_cash.get());
        let terminal = model.terminal_equity.map_or_else(
            || "UNAVAILABLE".to_owned(),
            |v| format_exact_decimal(v.get()),
        );
        let ret = model.total_return_ratio.map_or_else(
            || "UNAVAILABLE".to_owned(),
            |v| format_exact_decimal(v.get()),
        );
        let total_fees = model.total_fees.map_or_else(
            || "UNAVAILABLE".to_owned(),
            |v| format_exact_decimal(v.get()),
        );
        rows.push([
            run_id.as_str().to_owned(),
            model.model_id.as_str().to_owned(),
            model.market.code(),
            strategy_name.to_owned(),
            policy_id.to_owned(),
            revision_id.to_owned(),
            "summary".to_owned(),
            run_created_at.map_or_else(|| "UNAVAILABLE".to_owned(), UtcTimestamp::to_rfc3339),
            status,
            net_pnl,
            model.fill_count.to_string(),
            total_fees,
            format!("initial={initial};terminal={terminal};return={ret}"),
        ]);
    }

    let mut csv = String::with_capacity(256 + rows.len().saturating_mul(256));
    append_csv_line(&mut csv, &HEADERS);
    for row in &rows {
        let cells: [&str; 13] = std::array::from_fn(|idx| row[idx].as_str());
        append_csv_line(&mut csv, &cells);
    }

    Ok(RunLedgerCsvResponse {
        filename: format!(
            "sky-backcraft-{}-{}-{section_name}.csv",
            run_id.as_str(),
            model.model_id.as_str()
        ),
        csv,
        row_count,
    })
}

fn csv_row_from_fill(
    run_id: &RunId,
    model: &ModelResultSummary,
    strategy_name: &str,
    policy_id: &str,
    revision_id: &str,
    fill: &FillRecord,
) -> Result<[String; 13], LabError> {
    Ok([
        run_id.as_str().to_owned(),
        model.model_id.as_str().to_owned(),
        fill.context.market.code(),
        strategy_name.to_owned(),
        policy_id.to_owned(),
        revision_id.to_owned(),
        "fills".to_owned(),
        fill_timing_timestamp(&fill.timing).to_rfc3339(),
        enum_screaming_text(fill.side),
        format_exact_decimal(fill.price.get()),
        format_exact_decimal(fill.qty.get()),
        format_exact_decimal(fill.fee.get()),
        serde_json::to_string(fill)?,
    ])
}

fn csv_row_from_order(
    run_id: &RunId,
    model: &ModelResultSummary,
    strategy_name: &str,
    policy_id: &str,
    revision_id: &str,
    order: &OrderRecord,
) -> Result<[String; 13], LabError> {
    Ok([
        run_id.as_str().to_owned(),
        model.model_id.as_str().to_owned(),
        order.context.market.code(),
        strategy_name.to_owned(),
        policy_id.to_owned(),
        revision_id.to_owned(),
        "orders".to_owned(),
        order.created_at.to_rfc3339(),
        enum_screaming_text(order.side),
        order.requested_price.map_or_else(
            || "UNAVAILABLE".to_owned(),
            |price| format_exact_decimal(price.get()),
        ),
        format_exact_decimal(order.requested_qty.get()),
        "UNAVAILABLE".to_owned(),
        serde_json::to_string(order)?,
    ])
}

fn csv_row_from_episode(
    run_id: &RunId,
    model: &ModelResultSummary,
    strategy_name: &str,
    policy_id: &str,
    revision_id: &str,
    episode: &EpisodeRecord,
) -> Result<[String; 13], LabError> {
    Ok([
        run_id.as_str().to_owned(),
        model.model_id.as_str().to_owned(),
        episode.market.code(),
        strategy_name.to_owned(),
        policy_id.to_owned(),
        revision_id.to_owned(),
        "episodes".to_owned(),
        episode.opened_at.to_rfc3339(),
        enum_screaming_text(episode.status),
        format_exact_decimal(episode.net_realized.get()),
        format_exact_decimal(episode.max_qty.get()),
        format_exact_decimal(episode.fees.get()),
        serde_json::to_string(episode)?,
    ])
}

fn csv_row_from_signal(
    run_id: &RunId,
    model: &ModelResultSummary,
    strategy_name: &str,
    policy_id: &str,
    revision_id: &str,
    signal: &SignalRecord,
) -> Result<[String; 13], LabError> {
    Ok([
        run_id.as_str().to_owned(),
        model.model_id.as_str().to_owned(),
        signal.context.market.code(),
        strategy_name.to_owned(),
        policy_id.to_owned(),
        revision_id.to_owned(),
        "signals".to_owned(),
        signal.signal_time.to_rfc3339(),
        enum_screaming_text(signal.outcome),
        "UNAVAILABLE".to_owned(),
        "UNAVAILABLE".to_owned(),
        "UNAVAILABLE".to_owned(),
        serde_json::to_string(signal)?,
    ])
}

fn append_csv_line(out: &mut String, cells: &[&str]) {
    for (idx, cell) in cells.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        if cell.contains([',', '"', '\r', '\n']) {
            out.push('"');
            for ch in cell.chars() {
                if ch == '"' {
                    out.push('"');
                }
                out.push(ch);
            }
            out.push('"');
        } else {
            out.push_str(cell);
        }
    }
    out.push_str("\r\n");
}

fn enum_screaming_text(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        _ => "UNAVAILABLE".to_owned(),
    }
}

fn format_exact_decimal(value: Decimal) -> String {
    let normalized = value.normalize();
    if normalized.is_zero() {
        "0".to_owned()
    } else {
        normalized.to_string()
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
        let (state_label_ko, state_tone) = paper_session_state_meta(session.state);
        let interval_label_ko = paper_interval_label_ko(session.decision_interval).to_owned();
        let market_views = session
            .markets
            .iter()
            .map(|market_snapshot| {
                let sub = market_feed.subscription_readiness.iter().find(|entry| {
                    entry.market == market_snapshot.market
                        && entry.interval == session.decision_interval
                });
                let (ws_status_label_ko, ws_status_tone) =
                    paper_market_status_meta(session.state, market_snapshot.freshness, sub);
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
                    ws_status_label_ko: ws_status_label_ko.to_owned(),
                    ws_status_tone: ws_status_tone.to_owned(),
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
            interval_label_ko,
            state_label_ko: state_label_ko.to_owned(),
            state_tone: state_tone.to_owned(),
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

fn build_paper_ws_banner(market_feed: &RealtimeFeedStatus) -> PaperWsBannerDto {
    let active_recovery = market_feed.subscription_readiness.iter().find_map(|sub| {
        sub.provider_recovery_progress
            .as_ref()
            .filter(|progress| is_active_recovery_progress(progress))
    });
    let is_recovering =
        market_feed.state == RealtimeConnectionState::Recovering || active_recovery.is_some();

    let (tone, pulse, headline_ko) = if is_recovering {
        (
            "warn",
            true,
            "연결 단절 감지 → 끊긴 시간 구간 REST 캔들 보충 중",
        )
    } else {
        match market_feed.state {
            RealtimeConnectionState::Ready => ("ok", true, "실시간 Upbit WebSocket 수신 중"),
            RealtimeConnectionState::Connecting => {
                ("muted", false, "Upbit WebSocket 실시간 시세 접속 중…")
            }
            RealtimeConnectionState::Stale | RealtimeConnectionState::Error => (
                "err",
                true,
                "실시간 시세 수신 지연 감지 · 재연결 후 끊긴 구간을 REST 확정봉으로 자동 보충합니다",
            ),
            RealtimeConnectionState::Idle
            | RealtimeConnectionState::Stopped
            | RealtimeConnectionState::Unavailable
            | RealtimeConnectionState::Recovering => (
                "muted",
                false,
                "활성 실시간 구독 대기 중 · AI 에이전트가 모의투자를 시작하면 Upbit WebSocket 시세와 단절 시 REST 자동 보충이 즉시 가동됩니다",
            ),
        }
    };

    PaperWsBannerDto {
        tone: tone.to_owned(),
        pulse,
        headline_ko: headline_ko.to_owned(),
        events_last_60s: market_feed.events_last_60s,
        last_received_at_utc: market_feed.last_received_at_utc,
        recovery_pages_scanned: active_recovery.map(|progress| progress.pages_scanned),
        recovery_page_limit: active_recovery.map(|progress| progress.page_limit),
    }
}

fn format_paper_recent_reconnects(
    samples: &[RealtimeReconnectSample],
) -> Vec<PaperReconnectItemDto> {
    let mut ordered = samples.to_vec();
    ordered.sort_by_key(|sample| std::cmp::Reverse(sample.reconnected_at_utc));
    ordered
        .into_iter()
        .take(MAX_PAPER_RECENT_RECONNECTS)
        .map(|sample| PaperReconnectItemDto {
            disconnected_hm_kst: format_kst_hm(sample.disconnected_at_utc),
            duration_ko: format_duration_ko(sample.duration_ms),
            disconnected_at_utc: sample.disconnected_at_utc,
            reconnected_at_utc: sample.reconnected_at_utc,
            duration_ms: sample.duration_ms,
            reason: sample.reason,
        })
        .collect()
}

fn format_kst_hm(utc: UtcTimestamp) -> String {
    let kst = utc.0 + Duration::hours(9);
    kst.format("%H:%M").to_string()
}

fn format_duration_ko(duration_ms: u64) -> String {
    if duration_ms < 1_000 {
        return format!("{duration_ms}ms");
    }
    if duration_ms < 60_000 {
        let tenths = duration_ms.saturating_add(50) / 100;
        return format!("{}.{}초", tenths / 10, tenths % 10);
    }
    let total_secs = duration_ms.saturating_add(500) / 1_000;
    format!("{}분 {}초", total_secs / 60, total_secs % 60)
}

const fn paper_interval_label_ko(interval: CandleInterval) -> &'static str {
    match interval {
        CandleInterval::M1 => "1분봉 (m1)",
        CandleInterval::M5 => "5분봉 (m5)",
        CandleInterval::M15 => "15분봉 (m15)",
        CandleInterval::H1 => "1시간봉 (h1)",
        CandleInterval::H4 => "4시간봉 (h4)",
        CandleInterval::D1 => "일봉 (d1)",
    }
}

const fn paper_session_state_meta(state: PaperSessionState) -> (&'static str, &'static str) {
    match state {
        PaperSessionState::Running => ("실행 중", "ok"),
        PaperSessionState::Paused => ("일시정지", "warn"),
        PaperSessionState::RecoveryRequired => ("구간 복구 중", "err"),
        PaperSessionState::Stopped => ("종료됨", "muted"),
    }
}

fn paper_market_status_meta(
    session_state: PaperSessionState,
    freshness: PaperFreshness,
    sub: Option<&crate::contracts::RealtimeSubscriptionReadiness>,
) -> (&'static str, &'static str) {
    if sub
        .and_then(|entry| entry.provider_recovery_progress.as_ref())
        .is_some_and(is_active_recovery_progress)
    {
        return ("REST 구간 보충 중", "warn");
    }
    if sub.is_some_and(|entry| entry.pending_rest_confirmation) {
        return ("REST 확정봉 교차검증 중", "warn");
    }
    if session_state == PaperSessionState::Stopped {
        return ("세션 종료", "muted");
    }
    if session_state == PaperSessionState::Paused {
        return ("일시정지", "warn");
    }
    if sub.is_some_and(|entry| entry.ready) || freshness == PaperFreshness::Live {
        return ("실시간 WS 정상", "ok");
    }
    if matches!(freshness, PaperFreshness::Delayed | PaperFreshness::Stale) {
        return ("시세 지연 · 복구 대기", "warn");
    }
    ("WS 연결 대기", "muted")
}

#[cfg(test)]
pub(in crate::mcp) mod tests {
    use super::*;
    use crate::contracts::{
        AccountMark, AccountState, AssetQuantity, AttemptState, BasisPoints, ContentHash,
        CostPolicy, DatasetId, EventContext, ExecutionPolicy, JobOutput, JobPayload, JobStatus,
        JobSubmission, MarkKind, MarketId, ObservationId, PaperMarketRuleScenario,
        PaperMarketStart, PaperSessionWrite, PlanId, PlanRequest, PolicyWrite, PriceKrw,
        QuoteAmount, RealtimeSubscriptionReadiness, RequestId, RunHeader, RunRequest, SignedAmount,
        TickBand, Weight, experiment_config_digest,
    };
    use axum::Router;
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_storage::storage::{
        AttemptPublication, ModelFactBatch, RawObjectInput, Store, dataset_digests, dataset_id,
    };
    use std::path::PathBuf;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicU64, Ordering};

    static CHART_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "sky-backcraft-charts-paper-{label}-{}-{}",
                std::process::id(),
                CHART_TEST_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).expect("create test root");
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ignored = std::fs::remove_dir_all(&self.0);
        }
    }

    enum HttpMethod {
        Get,
        Post,
    }

    async fn call_route(
        app: Router,
        method: HttpMethod,
        uri: &str,
        body: &[u8],
    ) -> (StatusCode, serde_json::Value) {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = tcp.local_addr().expect("local addr");
        let stop = tokio_util::sync::CancellationToken::new();
        let server_stop = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(tcp, app)
                .with_graceful_shutdown(server_stop.cancelled_owned())
                .await
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}{uri}");
        let req = match method {
            HttpMethod::Get => client.get(url),
            HttpMethod::Post => client
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_vec()),
        };
        let resp = req.send().await.expect("send request");
        let status = StatusCode::from_u16(resp.status().as_u16()).expect("valid status");
        let bytes = resp.bytes().await.expect("read body");
        let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid json body");

        stop.cancel();
        server.await.expect("join server").expect("server ok");
        (status, json)
    }

    fn ts(rfc3339: &str) -> UtcTimestamp {
        UtcTimestamp::parse_rfc3339(rfc3339).expect("valid test timestamp")
    }

    fn dec(text: &str) -> Decimal {
        Decimal::from_str(text).expect("valid test decimal")
    }

    fn seed_completed_run_bundle(store: &mut Store) -> crate::contracts::RunBundle {
        seed_completed_run_bundle_with(store, |_| {})
    }

    /// [`seed_completed_run_bundle`] with `adjust` applied to the fixture
    /// bundle before anything is digested or stored.
    #[expect(
        clippy::too_many_lines,
        reason = "single end-to-end fixture builder materializes raw objects, dataset, plan, and verified run facts"
    )]
    pub(in crate::mcp) fn seed_completed_run_bundle_with(
        store: &mut Store,
        adjust: impl FnOnce(&mut crate::contracts::RunBundle),
    ) -> crate::contracts::RunBundle {
        #[derive(serde::Serialize)]
        struct Input<'a> {
            config_digest: &'a ContentHash,
            dataset_digests: &'a [(DatasetId, ContentHash)],
            evidence_digest: &'a Option<ContentHash>,
        }

        let mut expected = backcraft_reporting::reporting::test_support::multi_market_fixture();
        adjust(&mut expected);
        for dataset in &mut expected.datasets {
            let mut raw_ids = std::collections::BTreeMap::new();
            for raw in &mut dataset.manifest.raw_objects {
                let old_id = raw.id.clone();
                let published = store
                    .publish_raw(RawObjectInput {
                        source_url: raw.source_url.clone(),
                        fetched_at: raw.fetched_at,
                        persisted_at: raw.persisted_at,
                        http_status: raw.http_status,
                        remaining_req: raw.remaining_req.clone(),
                        origin: raw.origin,
                        body: format!("SYNTHETIC_CHART_TEST {old_id}").into_bytes(),
                    })
                    .expect("publish fixture raw");
                store
                    .catalog_raw(&published.object)
                    .expect("catalog fixture raw");
                raw_ids.insert(old_id, published.object.id.clone());
                *raw = published.object;
            }
            for observation in &mut dataset.observations {
                for raw_id in &mut observation.raw_object_ids {
                    *raw_id = raw_ids.get(raw_id).expect("mapped raw").clone();
                }
            }
            for issue in &mut dataset.manifest.quality_issues {
                for raw_id in &mut issue.raw_object_ids {
                    *raw_id = raw_ids.get(raw_id).expect("mapped issue raw").clone();
                }
            }
            let digests = dataset_digests(dataset).expect("dataset digests");
            dataset.manifest.id = dataset_id(&digests);
            dataset.manifest.semantic_digest = digests.semantic;
            dataset.manifest.provenance_digest = digests.provenance;
        }
        expected.plan.spec.dataset_ids = expected
            .datasets
            .iter()
            .map(|dataset| dataset.manifest.id.clone())
            .collect();
        expected.plan.dataset_digests = expected
            .datasets
            .iter()
            .map(|dataset| {
                (
                    dataset.manifest.id.clone(),
                    dataset.manifest.semantic_digest.clone(),
                )
            })
            .collect();
        expected.plan.config_digest =
            experiment_config_digest(&expected.plan.spec, &expected.plan.policy_revisions)
                .expect("config digest");
        expected.plan.input_digest = ContentHash::of_value(&Input {
            config_digest: &expected.plan.config_digest,
            dataset_digests: &expected.plan.dataset_digests,
            evidence_digest: &expected.plan.evidence_digest,
        })
        .expect("input digest");
        expected.plan.id = PlanId::from_seed(expected.plan.input_digest.as_str());

        let range_end = expected.plan.spec.range.end();
        for model in &mut expected.models {
            if let Some(terminal) = model.account_marks.last_mut() {
                terminal.kind = MarkKind::Terminal;
                assert_eq!(terminal.context.accounting_event_time, range_end);
            }
        }

        for dataset in &expected.datasets {
            store
                .begin_collection(&dataset.manifest.request)
                .expect("begin collection");
            store
                .finish_dataset(dataset)
                .expect("finish fixture dataset");
        }
        store
            .save_plan(
                &PlanRequest {
                    request_id: RequestId::new("charts-paper-fixture-plan").expect("req id"),
                    spec: expected.plan.spec.clone(),
                },
                &expected.plan,
            )
            .expect("save fixture plan");
        let run_request = RunRequest {
            request_id: RequestId::new("charts-paper-fixture-run").expect("req id"),
            plan_id: expected.plan.id.clone(),
            input_digest: expected.plan.input_digest.clone(),
            split_at_utc: None,
        };
        let job = store
            .submit_job(
                &JobSubmission {
                    request_id: RequestId::new("charts-paper-fixture-job").expect("req id"),
                    payload: JobPayload::Backtest {
                        request: run_request,
                    },
                },
                ts("2024-01-02T00:00:00Z"),
            )
            .expect("submit fixture job");
        let attempt = store
            .claim_next(ts("2024-01-02T00:00:01Z"))
            .expect("claim job")
            .expect("claimed attempt");
        expected.manifest.job_id = job.id;
        expected.manifest.attempt_id = attempt.id.clone();

        store
            .begin_run(&RunHeader {
                manifest: expected.manifest.clone(),
                plan_id: expected.plan.id.clone(),
                state: JobStatus::Running,
                last_committed_event_seq: 0,
                semantic_digest: None,
            })
            .expect("begin run");
        for model in &expected.models {
            store
                .append_model_facts(
                    &expected.manifest.run_id,
                    &model.model_id,
                    &ModelFactBatch {
                        signals: model.signals.clone(),
                        order_events: model.order_events.clone(),
                        fills: model.fills.clone(),
                        account_marks: model.account_marks.clone(),
                    },
                )
                .expect("append facts");
            store
                .finish_model(&expected.manifest.run_id, model)
                .expect("finish model");
        }
        expected.semantic_digest =
            backcraft_reporting::reporting::semantic_digest(&expected).expect("digest");
        let validation = backcraft_reporting::reporting::verify_run(&expected);
        let comparisons = backcraft_reporting::reporting::build_comparisons(
            &expected,
            &backcraft_research::research::causal_input_digest(
                &expected.plan,
                &expected.datasets,
                expected.evidence.as_ref(),
            )
            .expect("causal digest"),
        )
        .expect("comparisons");
        let model_count = u64::try_from(expected.models.len()).expect("model count");
        store
            .publish_attempt(
                &attempt.id,
                AttemptState::Completed {
                    ended_at: ts("2024-01-02T00:00:02Z"),
                    output: JobOutput::Run {
                        run_id: expected.manifest.run_id.clone(),
                        completed_models: model_count,
                        blocked_models: 0,
                    },
                },
                AttemptPublication::Run {
                    run_id: expected.manifest.run_id.clone(),
                    semantic_digest: expected.semantic_digest.clone(),
                    expected_models: model_count,
                    comparisons,
                    validation,
                },
            )
            .expect("publish run");
        store
            .release_terminal_job_input_hold(&attempt.id)
            .expect("release terminal hold");
        expected
    }

    #[test]
    fn causal_ema_computed_before_downsampling_has_zero_warmup_distortion() {
        let base = ts("2026-10-15T00:00:00Z");
        let mut full_series = Vec::with_capacity(80);
        for index in 0_i64..80 {
            let time = UtcTimestamp(base.0 + Duration::hours(index));
            let price = if index < 40 { dec("100") } else { dec("200") };
            full_series.push((time, price));
        }

        let (ema_20, ema_60) = compute_chart_emas(&full_series, &[], 10);
        assert_eq!(ema_20.len(), 10);
        assert_eq!(ema_60.len(), 10);
        assert!(
            ema_20
                .windows(2)
                .all(|pair| pair[0].time_utc < pair[1].time_utc)
        );

        // Hand-computed exact causal EMA(20) over all 80 bars:
        // bars 0..40 stay at 100.0; bars 40..80 step to 200.0 for 40 bars with k = 2/21.
        let k20: f64 = 2.0 / 21.0;
        let expected_final_ema20 = 200.0 - 100.0 * (1.0 - k20).powi(40);
        let actual_final_ema20 = ema_20.last().expect("final ema20").value;
        assert!(
            (actual_final_ema20 - expected_final_ema20).abs() < 1e-9,
            "expected {expected_final_ema20}, got {actual_final_ema20}"
        );

        // Naively computing EMA(20) after downsampling to 10 points would only see 5 bars at 200.0,
        // severely distorting the final EMA (~139.4 vs ~198.2).
        let naive_downsampled_final = 200.0 - 100.0 * (1.0 - k20).powi(5);
        assert!((actual_final_ema20 - naive_downsampled_final).abs() > 40.0);
    }

    #[test]
    fn exact_max_drawdown_ratio_uses_decimal_and_normalizes_zero() {
        assert_eq!(compute_exact_max_drawdown_ratio(&[]), None);

        let make_mark = |seq: u64, dd: &str| AccountMark {
            context: EventContext {
                run_id: RunId::new("run-mdd").expect("run"),
                model_id: ModelId::new("model-mdd").expect("model"),
                market: MarketId::parse_upbit("KRW-BTC").expect("market"),
                event_seq: seq,
                accounting_event_time: ts("2026-10-15T00:00:00Z"),
            },
            kind: MarkKind::ExecutionClose,
            state: AccountState {
                cash_total: QuoteAmount::new(dec("100000")).expect("cash"),
                cash_free: QuoteAmount::new(dec("100000")).expect("cash"),
                cash_reserved: QuoteAmount::new(Decimal::ZERO).expect("reserved"),
                qty: AssetQuantity::new(Decimal::ZERO).expect("qty"),
                price_basis: QuoteAmount::new(Decimal::ZERO).expect("basis"),
                gross_realized: SignedAmount::new(Decimal::ZERO).expect("pnl"),
                cumulative_fees: QuoteAmount::new(Decimal::ZERO).expect("fees"),
            },
            mark_price: PriceKrw::new(dec("100000000")).expect("price"),
            source_bar_id: ObservationId::new(format!("bar-{seq}")).expect("bar"),
            position_value: QuoteAmount::new(Decimal::ZERO).expect("pos"),
            gross_unrealized: SignedAmount::new(Decimal::ZERO).expect("unrealized"),
            equity: QuoteAmount::new(dec("100000")).expect("equity"),
            target_weight: Weight::new(Decimal::ZERO).expect("w"),
            actual_weight: Weight::new(Decimal::ZERO).expect("w"),
            peak_equity: QuoteAmount::new(dec("100000")).expect("peak"),
            drawdown: Weight::new(dec(dd)).expect("dd"),
        };

        assert_eq!(
            compute_exact_max_drawdown_ratio(&[make_mark(1, "0.0000")]),
            Some("0".to_owned())
        );
        assert_eq!(
            compute_exact_max_drawdown_ratio(&[
                make_mark(1, "0.015"),
                make_mark(2, "0.12345678"),
                make_mark(3, "0.05"),
            ]),
            Some("-0.12345678".to_owned())
        );
    }

    #[test]
    fn paper_ws_banner_and_recent_reconnects_format_kst_and_recovery_progress() {
        let mut feed = RealtimeFeedStatus::unavailable();
        feed.state = RealtimeConnectionState::Recovering;
        feed.events_last_60s = 48;
        feed.last_received_at_utc = Some(ts("2026-10-15T18:14:00Z"));
        feed.subscription_readiness
            .push(RealtimeSubscriptionReadiness {
                market: MarketId::parse_upbit("KRW-BTC").expect("market"),
                interval: CandleInterval::H1,
                ready: false,
                blockers: Vec::new(),
                pending_rest_confirmation: false,
                revision_snapshot_count: 0,
                last_revision_open_time_utc: None,
                last_revision_detected_at_utc: None,
                last_received_at_utc: Some(ts("2026-10-15T18:14:00Z")),
                provider_at_utc: None,
                latest_websocket_open_time_utc: None,
                latest_rest_close_time_utc: None,
                last_rest_fetched_at_utc: None,
                confirmed_provider_absence_spans: Vec::new(),
                provider_recovery_progress: Some(ProviderRecoveryProgressSummary {
                    next_page_to_utc: Some(ts("2026-10-15T12:00:00Z")),
                    pages_scanned: 3,
                    rows_scanned: 600,
                    page_limit: 12,
                    row_limit: 2_400,
                    pending_absence_confirmation: false,
                }),
            });
        let banner = build_paper_ws_banner(&feed);
        assert_eq!(banner.tone, "warn");
        assert!(banner.pulse);
        assert_eq!(banner.recovery_pages_scanned, Some(3));
        assert_eq!(banner.recovery_page_limit, Some(12));
        assert_eq!(
            paper_market_status_meta(
                PaperSessionState::Running,
                PaperFreshness::Live,
                feed.subscription_readiness.first(),
            ),
            ("REST 구간 보충 중", "warn")
        );

        // Once backwards paging finishes (`next_page_to_utc == None` and no pending absence),
        // the retained 1/64 bootstrap receipt must NOT keep the UI stuck in "REST 구간 보충 중".
        feed.state = RealtimeConnectionState::Ready;
        feed.subscription_readiness[0].ready = true;
        feed.subscription_readiness[0].provider_recovery_progress =
            Some(ProviderRecoveryProgressSummary {
                next_page_to_utc: None,
                pages_scanned: 1,
                rows_scanned: 199,
                page_limit: 64,
                row_limit: 12_800,
                pending_absence_confirmation: false,
            });
        let ready_banner = build_paper_ws_banner(&feed);
        assert_eq!(ready_banner.tone, "ok");
        assert_eq!(ready_banner.headline_ko, "실시간 Upbit WebSocket 수신 중");
        assert_eq!(ready_banner.recovery_pages_scanned, None);
        assert_eq!(ready_banner.recovery_page_limit, None);
        assert_eq!(
            paper_market_status_meta(
                PaperSessionState::Running,
                PaperFreshness::Live,
                feed.subscription_readiness.first(),
            ),
            ("실시간 WS 정상", "ok")
        );

        let reconnects = format_paper_recent_reconnects(&[
            RealtimeReconnectSample {
                disconnected_at_utc: ts("2026-10-15T18:14:00Z"),
                reconnected_at_utc: ts("2026-10-15T18:14:01.200Z"),
                duration_ms: 1_200,
                reason: "Remote EOF".to_owned(),
            },
            RealtimeReconnectSample {
                disconnected_at_utc: ts("2026-10-15T19:00:00Z"),
                reconnected_at_utc: ts("2026-10-15T19:01:05Z"),
                duration_ms: 65_000,
                reason: "Ping timeout".to_owned(),
            },
        ]);
        assert_eq!(reconnects.len(), 2);
        // Newest reconnect first.
        assert_eq!(reconnects[0].reason, "Ping timeout");
        assert_eq!(reconnects[0].disconnected_hm_kst, "04:00");
        assert_eq!(reconnects[0].duration_ko, "1분 5초");
        assert_eq!(reconnects[1].disconnected_hm_kst, "03:14");
        assert_eq!(reconnects[1].duration_ko, "1.2초");
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "single end-to-end HTTP journey verifies run-chart-bundle, exact CSV export, and atomic strategies_and_runs prune"
    )]
    async fn run_chart_bundle_csv_export_and_strategies_and_runs_prune_work_end_to_end() {
        let root = TestRoot::new("chart-csv-prune");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let now = ts("2026-10-15T00:00:00Z");

        let bundle_fixture = owner
            .handle()
            .call("seed_run_for_chart_and_csv", |store| {
                Ok(seed_completed_run_bundle(store))
            })
            .await
            .expect("seed completed run");
        let run_id = bundle_fixture.manifest.run_id.as_str().to_owned();
        let first_model_id = bundle_fixture.models[0].model_id.as_str().to_owned();

        // Also seed an unreferenced USER policy to verify atomic strategies_and_runs prune.
        let (_, _, mut unref_def) = crate::contracts::builtin_policy_definitions()
            .expect("builtins")
            .into_iter()
            .next()
            .expect("at least one builtin");
        unref_def.name = "Unreferenced Prune Target".to_owned();
        let unref_policy = owner
            .handle()
            .call("seed_unref_policy", move |store| {
                store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("charts-prune-unref-pol")?,
                        definition: unref_def,
                    },
                    now,
                )
            })
            .await
            .expect("create unreferenced policy");
        let unref_policy_id = unref_policy
            .snapshot
            .reference
            .policy_id
            .as_str()
            .to_owned();

        let app = super::super::router(owner.handle(), None);

        // 1. Auto-selected run-chart-bundle without explicit model_id
        let (bundle_status, bundle_json) = call_route(
            app.clone(),
            HttpMethod::Post,
            "/desktop/ui/run-chart-bundle",
            serde_json::to_vec(&serde_json::json!({
                "run_id": run_id,
                "max_points": 64
            }))
            .expect("serialize bundle req")
            .as_slice(),
        )
        .await;
        assert_eq!(bundle_status, StatusCode::OK);
        assert_eq!(bundle_json["selected_model_id"], first_model_id);
        assert!(bundle_json["net_pnl"].is_string());
        assert!(bundle_json["max_drawdown_ratio"].is_string());
        assert!(
            !bundle_json["ema_20"]
                .as_array()
                .expect("ema_20 array")
                .is_empty()
        );
        assert!(
            !bundle_json["ema_60"]
                .as_array()
                .expect("ema_60 array")
                .is_empty()
        );
        let markers = bundle_json["markers"].as_array().expect("markers array");
        assert!(
            markers
                .iter()
                .any(|marker| marker["side"] == "BUY" && marker["text"] == "매수")
        );

        // 2. Exact Decimal CSV export for fills + invalid section rejection
        let (csv_status, csv_json) = call_route(
            app.clone(),
            HttpMethod::Post,
            "/desktop/ui/run-ledger-csv",
            serde_json::to_vec(&serde_json::json!({
                "run_id": run_id,
                "model_id": first_model_id,
                "section": "fills"
            }))
            .expect("serialize csv req")
            .as_slice(),
        )
        .await;
        assert_eq!(csv_status, StatusCode::OK);
        assert_eq!(
            csv_json["filename"],
            format!("sky-backcraft-{run_id}-{first_model_id}-fills.csv")
        );
        let row_count = csv_json["row_count"].as_u64().expect("row_count");
        assert!(row_count >= 1);
        let csv_text = csv_json["csv"].as_str().expect("csv text");
        assert!(csv_text.starts_with(
            "run_id,model_id,market,strategy,policy_id,revision_id,section,timestamp_utc,side_or_status,price_or_pnl,quantity,fee,detail_json\r\n"
        ));
        assert!(csv_text.ends_with("\r\n"));

        let (bad_section_status, _) = call_route(
            app.clone(),
            HttpMethod::Post,
            "/desktop/ui/run-ledger-csv",
            serde_json::to_vec(&serde_json::json!({
                "run_id": run_id,
                "model_id": first_model_id,
                "section": "unknown"
            }))
            .expect("serialize bad csv req")
            .as_slice(),
        )
        .await;
        assert_eq!(bad_section_status, StatusCode::BAD_REQUEST);

        // 2b. Single-pass compacted chart bundle & CSV export must remain identical to DETAIL.
        let run_id_for_seal = RunId::new(run_id.clone()).expect("valid run id");
        owner
            .handle()
            .call("seal_and_compact_for_bundle_parity", move |store| {
                store
                    .seal_and_compact_run_ledger(&run_id_for_seal)
                    .map(|_| ())
            })
            .await
            .expect("seal and compact run");
        let (compacted_bundle_status, compacted_bundle_json) = call_route(
            app.clone(),
            HttpMethod::Post,
            "/desktop/ui/run-chart-bundle",
            serde_json::to_vec(&serde_json::json!({
                "run_id": run_id,
                "max_points": 64
            }))
            .expect("serialize compacted bundle req")
            .as_slice(),
        )
        .await;
        assert_eq!(compacted_bundle_status, StatusCode::OK);
        assert_eq!(compacted_bundle_json, bundle_json);
        let (compacted_csv_status, compacted_csv_json) = call_route(
            app.clone(),
            HttpMethod::Post,
            "/desktop/ui/run-ledger-csv",
            serde_json::to_vec(&serde_json::json!({
                "run_id": run_id,
                "model_id": first_model_id,
                "section": "fills"
            }))
            .expect("serialize compacted csv req")
            .as_slice(),
        )
        .await;
        assert_eq!(compacted_csv_status, StatusCode::OK);
        assert_eq!(compacted_csv_json, csv_json);

        // 3. Atomic strategies_and_runs prune deletes both completed runs and unreferenced USER policies.
        let (prune_status, prune_json) = call_route(
            app.clone(),
            HttpMethod::Post,
            "/desktop/ui/storage-prune",
            br#"{"target":"strategies_and_runs","keep_recent":0,"compact":false}"#,
        )
        .await;
        assert_eq!(prune_status, StatusCode::OK);
        assert_eq!(prune_json["target"], "strategies_and_runs");
        assert_eq!(prune_json["deleted_runs"], 1);
        assert_eq!(prune_json["deleted_policies"], 1);

        // Confirm deleted policy is gone while builtins remain intact.
        let (missing_pol_status, _) = call_route(
            app,
            HttpMethod::Post,
            "/desktop/ui/policy-detail",
            serde_json::to_vec(&serde_json::json!({ "policy_id": unref_policy_id }))
                .expect("serialize policy detail")
                .as_slice(),
        )
        .await;
        assert_eq!(missing_pol_status, StatusCode::BAD_REQUEST);

        owner.shutdown().expect("shutdown owner");
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "single end-to-end HTTP journey verifies 1-trip policy-detail, paper-overview join, and atomic paper-stop-all"
    )]
    async fn policy_detail_and_paper_overview_and_stop_all_work_end_to_end() {
        let root = TestRoot::new("policy-paper-overview");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
        let now = ts("2026-10-15T01:00:00Z");

        let (_, _, mut def_v1) = crate::contracts::builtin_policy_definitions()
            .expect("builtins")
            .into_iter()
            .next()
            .expect("at least one builtin");
        def_v1.name = "Paper Strategy v1".to_owned();
        let mut def_v2 = def_v1.clone();
        def_v2.name = "Paper Strategy v2".to_owned();

        let (rev_v1, rev_v2) = owner
            .handle()
            .call("seed_revised_policy", move |store| {
                let v1 = store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("paper-overview-pol-v1")?,
                        definition: def_v1,
                    },
                    now,
                )?;
                let v2 = store.write_policy(
                    &PolicyWrite::Revise {
                        request_id: RequestId::new("paper-overview-pol-v2")?,
                        policy_id: v1.snapshot.reference.policy_id.clone(),
                        expected_parent_revision_id: v1.snapshot.reference.revision_id.clone(),
                        definition: def_v2,
                    },
                    UtcTimestamp(now.0 + Duration::seconds(10)),
                )?;
                Ok((v1, v2))
            })
            .await
            .expect("create and revise policy");
        let policy_id = rev_v2.snapshot.reference.policy_id.as_str().to_owned();

        // Start 2 active paper sessions (1 RUNNING, 1 PAUSED) + 1 STOPPED session.
        let policy_ref = rev_v2.snapshot.reference.clone();
        let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps");
        owner
            .handle()
            .call("seed_paper_sessions", move |store| {
                let make_start = |req: &str| PaperSessionWrite::Start {
                    request_id: RequestId::new(req).expect("req id"),
                    policy_ref: policy_ref.clone(),
                    decision_interval: CandleInterval::H1,
                    execution_resolution: CandleInterval::H1,
                    latency_ms: 0,
                    execution: ExecutionPolicy::NextBarOpen {
                        participation_cap: Weight::new(Decimal::ONE).expect("weight"),
                    },
                    markets: vec![PaperMarketStart {
                        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
                        initial_cash: QuoteAmount::new(dec("100000")).expect("cash"),
                        costs: CostPolicy {
                            buy_fee_bps: zero,
                            sell_fee_bps: zero,
                            maker_fee_bps: zero,
                            half_spread_bps: zero,
                            slippage_bps: zero,
                            impact_bps: zero,
                            assumption_label: "test".to_owned(),
                            dynamic: None,
                        },
                        market_rules: PaperMarketRuleScenario::SimulatedScenario {
                            min_notional: QuoteAmount::new(dec("10")).expect("min"),
                            quantity_step: AssetQuantity::new(dec("0.0001")).expect("step"),
                            ticks: vec![TickBand {
                                lower_bound: QuoteAmount::new(Decimal::ZERO).expect("lb"),
                                tick: PriceKrw::new(Decimal::ONE).expect("tick"),
                            }],
                            assumption_label: "test".to_owned(),
                        },
                    }],
                };
                let _running = store.paper_write(&make_start("paper-ov-1"), now)?;
                let paused = store.paper_write(&make_start("paper-ov-2"), now)?;
                let _ = store.paper_write(
                    &PaperSessionWrite::Pause {
                        request_id: RequestId::new("paper-ov-2-pause")?,
                        session_id: paused.session.session_id,
                        expected_sequence: paused.session.sequence,
                    },
                    now,
                )?;
                let stopped = store.paper_write(&make_start("paper-ov-3"), now)?;
                let _ = store.paper_write(
                    &PaperSessionWrite::Stop {
                        request_id: RequestId::new("paper-ov-3-stop")?,
                        session_id: stopped.session.session_id,
                        expected_sequence: stopped.session.sequence,
                    },
                    now,
                )?;
                Ok(())
            })
            .await
            .expect("seed paper sessions");

        let app = super::super::router(owner.handle(), None);

        // 1. Policy detail returns head revision (v2) in 1 call.
        let (detail_status, detail_json) = call_route(
            app.clone(),
            HttpMethod::Post,
            "/desktop/ui/policy-detail",
            serde_json::to_vec(&serde_json::json!({ "policy_id": policy_id }))
                .expect("serialize policy detail")
                .as_slice(),
        )
        .await;
        assert_eq!(detail_status, StatusCode::OK);
        assert_eq!(detail_json["snapshot"]["revision_number"], 2);
        assert_eq!(
            detail_json["snapshot"]["reference"]["revision_id"],
            rev_v2.snapshot.reference.revision_id.as_str()
        );
        assert_ne!(
            detail_json["snapshot"]["reference"]["revision_id"],
            rev_v1.snapshot.reference.revision_id.as_str()
        );

        // 2. GET /desktop/ui/paper-overview joins policy metadata and counts active/stopped.
        let (ov_status, ov_json) = call_route(
            app.clone(),
            HttpMethod::Get,
            "/desktop/ui/paper-overview",
            b"",
        )
        .await;
        assert_eq!(ov_status, StatusCode::OK);
        assert_eq!(ov_json["active_count"], 2);
        assert_eq!(ov_json["stopped_count"], 1);
        let sessions = ov_json["sessions"].as_array().expect("sessions array");
        assert_eq!(sessions.len(), 3);
        assert!(sessions.iter().all(|entry| {
            entry["strategy_name"] == "Paper Strategy v2"
                && entry["interval_label_ko"] == "1시간봉 (h1)"
        }));
        assert!(sessions.iter().any(|entry| {
            entry["state_label_ko"] == "실행 중" && entry["state_tone"] == "ok"
        }));
        assert!(sessions.iter().any(|entry| {
            entry["state_label_ko"] == "일시정지" && entry["state_tone"] == "warn"
        }));
        assert!(sessions.iter().any(|entry| {
            entry["state_label_ko"] == "종료됨" && entry["state_tone"] == "muted"
        }));

        // 3. POST /desktop/ui/paper-stop-all stops both active sessions atomically.
        let (stop_status, stop_json) = call_route(
            app.clone(),
            HttpMethod::Post,
            "/desktop/ui/paper-stop-all",
            b"{}",
        )
        .await;
        assert_eq!(stop_status, StatusCode::OK);
        assert_eq!(stop_json["stopped_count"], 2);

        let (after_status, after_json) =
            call_route(app, HttpMethod::Get, "/desktop/ui/paper-overview", b"").await;
        assert_eq!(after_status, StatusCode::OK);
        assert_eq!(after_json["active_count"], 0);
        assert_eq!(after_json["stopped_count"], 3);

        owner.shutdown().expect("shutdown owner");
    }
}
