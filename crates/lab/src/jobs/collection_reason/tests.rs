//! A collection blocked by missing source coverage says where the source
//! begins, so the range can be corrected.

use super::*;
use crate::contracts::{
    CandleInterval, MarketId, QualityKind, QualitySeverity, RequestId, UtcRange, UtcTimestamp,
};

fn at(text: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(text).expect("timestamp")
}

fn request(start: &str, end: &str, warmup_bars: u32) -> CollectRequest {
    CollectRequest {
        request_id: RequestId::new("collect-reason").expect("request id"),
        markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
        range: UtcRange::new(at(start), at(end)).expect("range"),
        data_resolution: CandleInterval::D1,
        warmup_bars,
        completed_only: true,
    }
}

fn gap(start: &str, end: &str, count: u64, detail: &str) -> QualityIssue {
    QualityIssue {
        kind: QualityKind::UnknownSourceGap,
        severity: QualitySeverity::Error,
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        start: at(start),
        end: at(end),
        count,
        raw_object_ids: Vec::new(),
        detail: detail.into(),
    }
}

#[test]
fn coverage_before_the_first_candle_names_the_first_candle_time() {
    // The research repro: KRW-BTC d1 2017-09-01..2017-10-01; the source
    // begins on 2017-09-25.
    let reason = collection_blocked_reason(
        &request("2017-09-01T00:00:00Z", "2017-10-01T00:00:00Z", 0),
        &[gap(
            "2017-09-01T00:00:00Z",
            "2017-09-25T00:00:00Z",
            24,
            "source began after requested coverage start",
        )],
    );
    assert_eq!(reason.code, "BLOCKED_INPUT");
    assert_eq!(
        reason.message,
        "SOURCE_STARTS_AFTER_COVERAGE: KRW-BTC d1: the first candle in the requested \
         coverage is 2017-09-25T00:00:00Z, after the coverage start 2017-09-01T00:00:00Z \
         (24 bar(s) missing; coverage starts warmup_bars=0 bar(s) before range.start); \
         move range.start so the coverage starts at or after 2017-09-25T00:00:00Z"
    );
}

#[test]
fn an_empty_coverage_gives_no_direction() {
    // The same issue arises before a listing and after a delisting.
    let reason = collection_blocked_reason(
        &request("2017-08-01T00:00:00Z", "2017-08-11T00:00:00Z", 2),
        &[gap(
            "2017-07-30T00:00:00Z",
            "2017-08-11T00:00:00Z",
            12,
            "source ended before the requested completed grid was covered",
        )],
    );
    assert_eq!(
        reason.message,
        "NO_CANDLES_IN_COVERAGE: KRW-BTC d1: the source returned no candle in the \
         requested coverage 2017-07-30T00:00:00Z..2017-08-11T00:00:00Z (coverage starts \
         warmup_bars=2 bar(s) before range.start); it does not say whether the market's \
         candles begin after the coverage or ended before it"
    );
}

#[test]
fn other_blocking_issues_are_named_with_their_range_and_detail() {
    let mut trailing = gap(
        "2017-09-28T00:00:00Z",
        "2017-10-01T00:00:00Z",
        3,
        "source ended before the requested completed grid was covered",
    );
    trailing.severity = QualitySeverity::Error;
    let mut warning = gap(
        "2017-09-10T00:00:00Z",
        "2017-09-11T00:00:00Z",
        1,
        "zero volume",
    );
    warning.kind = QualityKind::ZeroVolume;
    warning.severity = QualitySeverity::Warning;
    let reason = collection_blocked_reason(
        &request("2017-09-01T00:00:00Z", "2017-10-01T00:00:00Z", 0),
        &[warning, trailing],
    );
    assert_eq!(
        reason.message,
        "UNKNOWN_SOURCE_GAP KRW-BTC d1 2017-09-28T00:00:00Z..2017-10-01T00:00:00Z \
         (3 bar(s)): source ended before the requested completed grid was covered"
    );
}
