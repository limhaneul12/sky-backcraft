//! Backtest chart bundle endpoint, causal EMA overlays, and fill/blocked markers.

use super::{compute_net_pnl_decimal, fill_timing_timestamp};
use crate::contracts::{FillRecord, LabError, ModelId, PolicyId, RunId, Side, UtcTimestamp};
use crate::mcp::desktop_api::{DesktopApiState, error_response, json_response, lab_error_response};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response};
use backcraft_storage::storage::{
    EquityChartProjection, ModelCostSummary, RunChartBundleInputs, RunResultSummary,
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};

const DEFAULT_CHART_BUNDLE_MAX_POINTS: u32 = 1_024;
const MAX_CHART_MARKERS: usize = 4_000;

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

/// `POST /desktop/ui/run-chart-bundle`: 1-trip summary, costs, sampled equity,
/// exact Decimal Net `PnL` & MDD, causal EMA(20/60), and trade/blocked markers.
pub(in crate::mcp::desktop_api) async fn run_chart_bundle(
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

pub(super) fn format_worst_drawdown_ratio(worst: Option<Decimal>) -> Option<String> {
    worst.map(|magnitude| {
        let normalized = magnitude.normalize();
        if normalized.is_zero() {
            "0".to_owned()
        } else {
            (-normalized).to_string()
        }
    })
}

pub(super) fn compute_chart_emas_from_series(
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
