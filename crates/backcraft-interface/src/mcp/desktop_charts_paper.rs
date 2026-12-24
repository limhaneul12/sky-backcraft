//! Desktop UI fast-batch endpoints for backtest charts, exact Decimal CSV export,
//! single-trip policy revision reads, and paper-trading overview / batch stop.

#[path = "desktop_charts_paper/ledger_csv.rs"]
mod ledger_csv;
#[path = "desktop_charts_paper/paper_overview.rs"]
mod paper_overview;
#[path = "desktop_charts_paper/policy_detail.rs"]
mod policy_detail;
#[path = "desktop_charts_paper/run_chart.rs"]
mod run_chart;
#[cfg(test)]
#[path = "desktop_charts_paper/tests.rs"]
pub(in crate::mcp) mod tests;

pub(super) use ledger_csv::run_ledger_csv;
pub use ledger_csv::{RunLedgerCsvRequest, RunLedgerCsvResponse};
pub use paper_overview::{
    PaperMarketOverviewDto, PaperOverviewResponse, PaperReconnectItemDto, PaperSessionOverviewDto,
    PaperStopAllResponse, PaperWsBannerDto,
};
pub(super) use paper_overview::{paper_overview, paper_stop_all};
pub use policy_detail::PolicyDetailRequest;
pub(super) use policy_detail::policy_detail;
pub(super) use run_chart::run_chart_bundle;
pub use run_chart::{
    ChartMarkerDto, ChartOverlayPointDto, RunChartBundleRequest, RunChartBundleResponse,
};

#[cfg(test)]
use crate::contracts::{
    PaperFreshness, PaperSessionState, ProviderRecoveryProgressSummary, RealtimeConnectionState,
    RealtimeFeedStatus, RealtimeReconnectSample, RunId,
};
#[cfg(test)]
use axum::http::StatusCode;
#[cfg(test)]
use paper_overview::{
    PaperMarketWsStatusDto, build_paper_ws_banner, format_paper_recent_reconnects,
    paper_market_ws_status,
};
#[cfg(test)]
use run_chart::{compute_chart_emas_from_series, format_worst_drawdown_ratio};

use crate::contracts::{FillTiming, UtcTimestamp};
use backcraft_storage::storage::ModelResultSummary;
use rust_decimal::Decimal;

pub(super) fn compute_net_pnl_decimal(model: &ModelResultSummary) -> Option<String> {
    let terminal = model.terminal_equity?;
    terminal
        .get()
        .checked_sub(model.initial_cash.get())
        .map(format_exact_decimal)
}

pub(super) const fn fill_timing_timestamp(timing: &FillTiming) -> UtcTimestamp {
    match timing {
        FillTiming::Exact { at } => *at,
        FillTiming::Interval { accounting_at, .. } => *accounting_at,
    }
}

pub(super) fn format_exact_decimal(value: Decimal) -> String {
    let normalized = value.normalize();
    if normalized.is_zero() {
        "0".to_owned()
    } else {
        normalized.to_string()
    }
}
