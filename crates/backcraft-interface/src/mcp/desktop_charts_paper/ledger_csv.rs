//! Server-side RFC-4180 CSV ledger export endpoint with exact Decimal formatting.

use super::{compute_net_pnl_decimal, fill_timing_timestamp, format_exact_decimal};
use crate::contracts::{
    EpisodeRecord, FillRecord, LabError, LedgerSection, ModelId, OrderRecord, RunId, SignalRecord,
    StrategyKind, UtcTimestamp,
};
use crate::mcp::desktop_api::{DesktopApiState, error_response, json_response, lab_error_response};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response};
use backcraft_storage::storage::{ModelResultSummary, ModelSectionRecords};
use serde::{Deserialize, Serialize};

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

/// `POST /desktop/ui/run-ledger-csv`: server-side RFC-4180 CSV with exact Decimal strings.
pub(in crate::mcp::desktop_api) async fn run_ledger_csv(
    State(state): State<DesktopApiState>,
    body: Bytes,
) -> Response {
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
