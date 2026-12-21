use super::*;
use backcraft_contracts::{
    AssetQuantity, CandleRecord, ObservationId, PriceKrw, QuoteAmount, UtcRange, observation_digest,
};
use std::str::FromStr;

#[test]
fn duplicate_conflicts_block_admission_and_resampling_preserves_exact_constituents() {
    let request = CollectRequest {
        request_id: RequestId::new("request-conflict").expect("request ID"),
        markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
        range: UtcRange::new(time(0), time(1)).expect("range"),
        data_resolution: CandleInterval::H1,
        warmup_bars: 0,
        completed_only: true,
    };
    let first = observation(CandleInterval::H1, 0, "100", "105", "1", "raw-a");
    let conflict = observation(CandleInterval::H1, 0, "101", "105", "1", "raw-b");
    let snapshot = assemble_dataset(
        request.clone(),
        &[
            page(&request, 0, first, "raw-a"),
            page(&request, 1, conflict, "raw-b"),
        ],
        &[],
        &ReuseInputs::default(),
    )
    .expect("assemble conflicting pages");
    assert_eq!(snapshot.manifest.status, DatasetStatus::BlockedData);
    assert!(snapshot.manifest.quality_issues.iter().any(|issue| {
        issue.kind == QualityKind::DuplicateConflict && issue.severity == QualitySeverity::Error
    }));

    let fine: Vec<_> = (0..12)
        .map(|index| {
            observation(
                CandleInterval::M5,
                index * 5,
                &format!("{}", 100 + index),
                &format!("{}", 101 + index),
                "2",
                &format!("raw-{index}"),
            )
        })
        .collect();
    let aggregated = resample(&fine, CandleInterval::H1).expect("resample full hour");
    assert_eq!(aggregated.len(), 1);
    assert_eq!(aggregated[0].candle.open, fine[0].candle.open);
    assert_eq!(aggregated[0].candle.close, fine[11].candle.close);
    assert_eq!(aggregated[0].candle.volume.get(), Decimal::from(24));
    assert_eq!(aggregated[0].constituent_ids.len(), 12);
    assert_eq!(
        aggregated[0].constituent_ids,
        fine.iter().map(|row| row.id.clone()).collect::<Vec<_>>()
    );
    // Trailing boundary 0-volume constituent is accepted (minutes 00..55 present, 55..60 omitted)
    let trailing_zero_vol =
        resample(&fine[..11], CandleInterval::H1).expect("resample trailing 0-vol");
    assert_eq!(trailing_zero_vol.len(), 1);
    assert_eq!(trailing_zero_vol[0].candle.open, fine[0].candle.open);
    assert_eq!(trailing_zero_vol[0].candle.close, fine[10].candle.close);
    assert_eq!(trailing_zero_vol[0].candle.volume.get(), Decimal::from(22));

    // Leading boundary 0-volume constituent is accepted (minute 00 omitted, minutes 05..60 present)
    let leading_zero_vol =
        resample(&fine[1..], CandleInterval::H1).expect("resample leading 0-vol");
    assert_eq!(leading_zero_vol.len(), 1);
    assert_eq!(leading_zero_vol[0].candle.open, fine[1].candle.open);
    assert_eq!(leading_zero_vol[0].candle.close, fine[11].candle.close);
    assert_eq!(leading_zero_vol[0].candle.volume.get(), Decimal::from(22));

    // Both boundaries 0-volume constituent is accepted (minutes 05..55 present)
    let both_boundaries_zero_vol =
        resample(&fine[1..11], CandleInterval::H1).expect("resample both boundaries 0-vol");
    assert_eq!(both_boundaries_zero_vol.len(), 1);
    assert_eq!(both_boundaries_zero_vol[0].candle.open, fine[1].candle.open);
    assert_eq!(
        both_boundaries_zero_vol[0].candle.close,
        fine[10].candle.close
    );
    assert_eq!(
        both_boundaries_zero_vol[0].candle.volume.get(),
        Decimal::from(20)
    );

    // Overlapping constituents are strictly rejected
    let mut overlapping = fine.clone();
    overlapping.push(fine[0].clone());
    overlapping.sort_by_key(|r| r.candle.open_time_utc);
    assert!(matches!(
        resample(&overlapping, CandleInterval::H1),
        Err(LabError::DataGap(_))
    ));
}

#[test]
fn reuse_merges_stored_rows_reports_counts_and_keeps_duplicates_informational() {
    let request = CollectRequest {
        request_id: RequestId::new("request-reuse").expect("request ID"),
        markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
        range: UtcRange::new(time(0), time(3)).expect("range"),
        data_resolution: CandleInterval::H1,
        warmup_bars: 0,
        completed_only: true,
    };
    let coverage = request
        .range
        .with_warmup(0, CandleInterval::H1)
        .expect("coverage");
    let stored = vec![observation(
        CandleInterval::H1,
        60,
        "100",
        "105",
        "1",
        "raw-stored",
    )];
    let covered: std::collections::BTreeSet<_> =
        stored.iter().map(|row| row.candle.open_time_utc).collect();
    let segments = missing_segments(&coverage, CandleInterval::H1, &covered).expect("segments");
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0], (time(2), time(3)));
    assert_eq!(segments[1], (time(0), time(1)));

    let reuse = ReuseInputs {
        observations: &stored,
        raw_objects: &[raw_ref("raw-stored")],
        api_calls: 2,
        revised: &[],
    };
    let snapshot = assemble_dataset(
        request.clone(),
        &[
            page(
                &request,
                0,
                observation(CandleInterval::H1, 0, "100", "105", "1", "raw-a"),
                "raw-a",
            ),
            page(
                &request,
                1,
                observation(CandleInterval::H1, 120, "100", "105", "1", "raw-b"),
                "raw-b",
            ),
        ],
        &[],
        &reuse,
    )
    .expect("assemble with reuse");
    assert_eq!(snapshot.manifest.status, DatasetStatus::Ready);
    assert_eq!(snapshot.observations.len(), 3);
    let summary = snapshot.manifest.reuse.expect("reuse summary");
    assert_eq!(summary.reused_observations, 1);
    assert_eq!(summary.fetched_observations, 2);
    assert_eq!(summary.api_calls, 2);
    assert!(
        snapshot
            .manifest
            .raw_objects
            .iter()
            .any(|raw| raw.id == raw_ref("raw-stored").id)
    );

    let duplicate = assemble_dataset(
        request.clone(),
        &[
            page(
                &request,
                0,
                observation(CandleInterval::H1, 0, "100", "105", "1", "raw-a"),
                "raw-a",
            ),
            page(
                &request,
                1,
                observation(CandleInterval::H1, 120, "100", "105", "1", "raw-b"),
                "raw-b",
            ),
            page(
                &request,
                2,
                observation(CandleInterval::H1, 60, "100", "105", "1", "raw-dup"),
                "raw-dup",
            ),
        ],
        &[],
        &reuse,
    )
    .expect("assemble duplicate against reused row");
    assert!(
        duplicate
            .manifest
            .quality_issues
            .iter()
            .any(|issue| issue.kind == QualityKind::DuplicateIdentical)
    );
    assert_eq!(duplicate.manifest.status, DatasetStatus::Ready);
}

#[test]
fn refetched_value_differing_from_stored_row_keeps_stored_and_warns() {
    let request = CollectRequest {
        request_id: RequestId::new("request-refetch-conflict").expect("request ID"),
        markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
        range: UtcRange::new(time(0), time(1)).expect("range"),
        data_resolution: CandleInterval::H1,
        warmup_bars: 0,
        completed_only: true,
    };
    let stored = vec![observation(
        CandleInterval::H1,
        0,
        "100",
        "105",
        "1",
        "raw-stored",
    )];
    let refetched = observation(CandleInterval::H1, 0, "101", "105", "1", "raw-refetch");
    let snapshot = assemble_dataset(
        request.clone(),
        &[page(&request, 0, refetched, "raw-refetch")],
        &[],
        &ReuseInputs {
            observations: &stored,
            raw_objects: &[raw_ref("raw-stored")],
            api_calls: 1,
            revised: &[],
        },
    )
    .expect("assemble refetch against stored row");
    assert_eq!(snapshot.manifest.status, DatasetStatus::Ready);
    let conflicts: Vec<_> = snapshot
        .manifest
        .quality_issues
        .iter()
        .filter(|issue| issue.kind == QualityKind::DuplicateConflict)
        .collect();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].severity, QualitySeverity::Warning);
    assert_eq!(snapshot.observations.len(), 1);
    assert_eq!(
        snapshot.observations[0].content_digest,
        stored[0].content_digest
    );
}

#[test]
fn two_conflicting_stored_rows_stay_blocked_and_name_both_digests() {
    let request = CollectRequest {
        request_id: RequestId::new("request-stored-pair").expect("request ID"),
        markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
        range: UtcRange::new(time(0), time(1)).expect("range"),
        data_resolution: CandleInterval::H1,
        warmup_bars: 0,
        completed_only: true,
    };
    let stored = vec![
        observation(CandleInterval::H1, 0, "100", "105", "1", "raw-a"),
        observation(CandleInterval::H1, 0, "101", "105", "1", "raw-b"),
    ];
    let snapshot = assemble_dataset(
        request,
        &[],
        &[],
        &ReuseInputs {
            observations: &stored,
            raw_objects: &[],
            api_calls: 0,
            revised: &[],
        },
    )
    .expect("assemble conflicting stored pair");
    assert_eq!(snapshot.manifest.status, DatasetStatus::BlockedData);
    let conflict = snapshot
        .manifest
        .quality_issues
        .iter()
        .find(|issue| issue.kind == QualityKind::DuplicateConflict)
        .expect("stored pair conflict");
    assert_eq!(conflict.severity, QualitySeverity::Error);
    for row in &stored {
        assert!(conflict.detail.contains(row.content_digest.as_str()));
    }
    assert!(conflict.detail.contains("owner action"));
}

fn page(
    request: &CollectRequest,
    page_index: u32,
    observation: CandleObservation,
    raw_seed: &str,
) -> CollectionPage {
    let raw = raw_ref(raw_seed);
    let mut observation = observation;
    observation.raw_object_ids = vec![raw.id.clone()];
    CollectionPage {
        request_id: request.request_id.clone(),
        market: request.markets[0].clone(),
        requested_to: request.range.end(),
        next_to: Some(request.range.start()),
        raw_object: raw,
        observations: vec![observation],
        page_index,
    }
}

fn observation(
    interval: CandleInterval,
    offset_minutes: i64,
    open: &str,
    close: &str,
    volume: &str,
    raw_seed: &str,
) -> CandleObservation {
    let open_time = UtcTimestamp(
        time(0)
            .0
            .checked_add_signed(chrono::Duration::minutes(offset_minutes))
            .expect("fixture timestamp"),
    );
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval,
        open_time_utc: open_time,
        close_time_utc: UtcTimestamp(
            open_time
                .0
                .checked_add_signed(interval.duration())
                .expect("fixture close"),
        ),
        open: price(open),
        high: price("200"),
        low: price("50"),
        close: price(close),
        volume: quantity(volume),
        quote_turnover: amount("210"),
        completed: true,
    };
    let digest = observation_digest(&candle).expect("observation digest");
    CandleObservation {
        id: ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: vec![RawObjectId::from_seed(raw_seed)],
        constituent_ids: Vec::new(),
    }
}

fn raw_ref(seed: &str) -> RawObjectRef {
    RawObjectRef {
        id: RawObjectId::from_seed(seed),
        relative_path: format!("raw/{seed}"),
        source_url: format!("https://example.invalid/{seed}/KRW-BTC"),
        fetched_at: time(300),
        persisted_at: time(300),
        http_status: 200,
        remaining_req: None,
        raw_sha256: ContentHash::of_bytes(seed.as_bytes()),
        compressed_sha256: ContentHash::of_bytes(format!("gzip-{seed}").as_bytes()),
        raw_bytes: 1,
        compressed_bytes: 1,
        origin: MarketDataOrigin::SyntheticTestOnly,
        transport: None,
    }
}

fn time(hour: i64) -> UtcTimestamp {
    UtcTimestamp(
        UtcTimestamp::parse_rfc3339("2024-01-01T00:00:00Z")
            .expect("base time")
            .0
            .checked_add_signed(chrono::Duration::hours(hour))
            .expect("fixture time"),
    )
}

fn price(value: &str) -> PriceKrw {
    PriceKrw::new(Decimal::from_str(value).expect("price decimal")).expect("price")
}

fn quantity(value: &str) -> AssetQuantity {
    AssetQuantity::new(Decimal::from_str(value).expect("quantity decimal")).expect("quantity")
}

fn amount(value: &str) -> QuoteAmount {
    QuoteAmount::new(Decimal::from_str(value).expect("amount decimal")).expect("amount")
}
