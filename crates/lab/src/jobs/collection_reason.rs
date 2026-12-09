//! The reason a collection job ended `BLOCKED`, built from its dataset's
//! blocking quality issues so a caller can correct the request.

use crate::contracts::{
    CandleInterval, CollectRequest, FailureRecord, QualityIssue, QualityKind, QualitySeverity,
    UtcRange,
};

/// Public job reasons are bounded to this many characters.
const MAX_REASON_CHARS: usize = 512;

/// The `BLOCKED_INPUT` reason for a collection whose dataset is not ready:
/// each blocking (error-severity) quality issue, most specific first. A
/// leading source gap means the market's candles begin after the requested
/// coverage, and the reason names the first candle time when the dataset
/// holds one.
pub(super) fn collection_blocked_reason(
    request: &CollectRequest,
    issues: &[QualityIssue],
) -> FailureRecord {
    let coverage = request
        .range
        .with_warmup(request.warmup_bars, request.data_resolution)
        .ok();
    let parts = issues
        .iter()
        .filter(|issue| issue.severity == QualitySeverity::Error)
        .map(|issue| issue_reason(request, coverage, issue))
        .collect::<Vec<_>>();
    let message = if parts.is_empty() {
        "dataset is not ready; inspect its quality_issues with dataset_query".to_owned()
    } else {
        parts.join("; ")
    };
    FailureRecord {
        code: "BLOCKED_INPUT".into(),
        message: message.chars().take(MAX_REASON_CHARS).collect(),
    }
}

fn issue_reason(
    request: &CollectRequest,
    coverage: Option<UtcRange>,
    issue: &QualityIssue,
) -> String {
    let market = issue.market.code();
    let resolution = interval_code(request.data_resolution);
    let warmup = request.warmup_bars;
    let leading = issue.kind == QualityKind::UnknownSourceGap
        && coverage.is_some_and(|coverage| issue.start == coverage.start());
    match coverage {
        Some(coverage) if leading && issue.end < coverage.end() => format!(
            "SOURCE_STARTS_AFTER_COVERAGE: {market} {resolution}: first available candle is {}, \
             after the requested coverage start {} ({} bar(s) missing; coverage starts \
             warmup_bars={warmup} bar(s) before range.start); move range.start so the coverage \
             starts at or after {}",
            issue.end, issue.start, issue.count, issue.end
        ),
        Some(coverage) if leading => format!(
            "SOURCE_STARTS_AFTER_COVERAGE: {market} {resolution}: no candle exists in the \
             requested coverage {}..{}; the first available candle is at or after {} \
             (coverage starts warmup_bars={warmup} bar(s) before range.start); move the range \
             later",
            coverage.start(),
            coverage.end(),
            coverage.end()
        ),
        _ => format!(
            "{} {market} {resolution} {}..{} ({} bar(s)): {}",
            issue.kind.as_str(),
            issue.start,
            issue.end,
            issue.count,
            issue.detail
        ),
    }
}

fn interval_code(interval: CandleInterval) -> &'static str {
    match interval {
        CandleInterval::M1 => "m1",
        CandleInterval::M5 => "m5",
        CandleInterval::M15 => "m15",
        CandleInterval::H1 => "h1",
        CandleInterval::H4 => "h4",
        CandleInterval::D1 => "d1",
    }
}

#[cfg(test)]
mod tests;
