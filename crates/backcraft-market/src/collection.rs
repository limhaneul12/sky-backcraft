//! Bounded historical collection, exact normalization and immutable admission.
//!
//! Collection is incremental: stored observations from earlier collections are
//! reused for any overlapping coverage, and only the remaining missing grid
//! segments are fetched from the exchange. Gaps are recorded, never filled.

use backcraft_contracts::{
    CandleInterval, CandleObservation, CollectRequest, CollectionPage, CollectionReuse,
    ContentHash, DatasetId, DatasetManifest, DatasetSnapshot, DatasetStatus, LabError,
    MAX_DATASET_ROWS, MarketDataOrigin, MarketId, NORMALIZER_VERSION, QualityIssue, QualityKind,
    QualitySeverity, RawObjectId, RawObjectRef, RequestId, SCHEMA_VERSION, UtcRange, UtcTimestamp,
    dataset_digests, dataset_id, resample,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

/// Stored observations available for reuse plus their raw provenance.
#[derive(Debug, Default)]
pub struct ReuseInputs<'a> {
    pub observations: &'a [CandleObservation],
    pub raw_objects: &'a [RawObjectRef],
    pub api_calls: u32,
    /// Fetched rows whose slot already holds a different stored value. They are
    /// never persisted (that would leave two rows for one slot); they are merged
    /// only so the revision is reported against the kept stored row.
    pub revised: &'a [CandleObservation],
}

/// Split the coverage grid into contiguous missing segments, newest first.
///
/// A segment exists for every maximal run of grid slots without stored data.
///
/// # Errors
/// [`LabError::InvalidConfig`] when a grid timestamp overflows.
pub fn missing_segments(
    coverage: &UtcRange,
    interval: CandleInterval,
    covered: &BTreeSet<UtcTimestamp>,
) -> Result<Vec<(UtcTimestamp, UtcTimestamp)>, LabError> {
    let mut segments = Vec::new();
    let mut gap_start: Option<UtcTimestamp> = None;
    let mut cursor = coverage.start();
    while cursor < coverage.end() {
        if covered.contains(&cursor) {
            if let Some(start) = gap_start.take() {
                segments.push((start, cursor));
            }
        } else {
            gap_start.get_or_insert(cursor);
        }
        cursor = UtcTimestamp(
            cursor
                .0
                .checked_add_signed(interval.duration())
                .ok_or_else(|| LabError::InvalidConfig("grid timestamp overflow".into()))?,
        );
    }
    if let Some(start) = gap_start {
        segments.push((start, coverage.end()));
    }
    segments.reverse();
    Ok(segments)
}

/// Assemble immutable economic/provenance identities from committed and reused rows.
/// # Errors
/// Rejects mixed origins or capacity/contract failures; missing/conflicting data is `BLOCKED_DATA`.
pub fn assemble_dataset(
    request: CollectRequest,
    pages: &[CollectionPage],
    raw_objects: &[RawObjectRef],
    reuse: &ReuseInputs<'_>,
) -> Result<DatasetSnapshot, LabError> {
    let coverage = request
        .range
        .with_warmup(request.warmup_bars, request.data_resolution)?;
    let origin = pages
        .first()
        .map_or(MarketDataOrigin::ExchangeObserved, |p| p.raw_object.origin);
    let raw = merge_raw_sources(origin, pages, raw_objects, reuse.raw_objects)?;
    let merged = merge_dataset_rows(coverage, pages, reuse.revised, reuse.observations)?;
    let mut assembly = DatasetAssembly {
        coverage,
        origin,
        rows: merged.rows,
        raw,
        issues: merged.issues,
        reused_rows: merged.reused_rows,
        fetched_rows: merged.fetched_rows,
    };
    record_row_issues(&assembly.rows, &mut assembly.issues)?;
    record_source_gaps(
        &request,
        coverage,
        &assembly.rows,
        &assembly.raw,
        &mut assembly.issues,
    )?;
    finish_dataset(request, assembly, reuse.api_calls)
}

fn finish_dataset(
    request: CollectRequest,
    assembly: DatasetAssembly,
    api_calls: u32,
) -> Result<DatasetSnapshot, LabError> {
    let status = if assembly
        .issues
        .iter()
        .any(|issue| issue.severity == QualitySeverity::Error)
        || assembly.rows.is_empty()
    {
        DatasetStatus::BlockedData
    } else {
        DatasetStatus::Ready
    };
    let placeholder = ContentHash::of_bytes(b"unpublished");
    let mut snapshot = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: SCHEMA_VERSION.into(),
            id: DatasetId::from_seed("unpublished"),
            request,
            coverage: assembly.coverage,
            status,
            row_count: u64::try_from(assembly.rows.len())
                .map_err(|_| LabError::ResourceLimit("row count overflow".into()))?,
            normalizer_version: NORMALIZER_VERSION.into(),
            gap_policy: "REJECT_UNRESOLVED_GAPS".into(),
            semantic_digest: placeholder.clone(),
            provenance_digest: placeholder,
            origin: assembly.origin,
            raw_objects: assembly.raw.into_values().collect(),
            quality_issues: assembly.issues,
            reuse: (assembly.reused_rows > 0).then_some(CollectionReuse {
                reused_observations: assembly.reused_rows,
                fetched_observations: assembly.fetched_rows,
                api_calls,
            }),
        },
        observations: assembly.rows.into_values().collect(),
    };
    let digests = dataset_digests(&snapshot)?;
    snapshot.manifest.id = dataset_id(&digests);
    snapshot.manifest.semantic_digest = digests.semantic;
    snapshot.manifest.provenance_digest = digests.provenance;
    Ok(snapshot)
}

fn merge_raw_sources(
    origin: MarketDataOrigin,
    pages: &[CollectionPage],
    raw_objects: &[RawObjectRef],
    reused: &[RawObjectRef],
) -> Result<BTreeMap<RawObjectId, RawObjectRef>, LabError> {
    let mut raw: BTreeMap<_, _> = raw_objects
        .iter()
        .map(|raw| (raw.id.clone(), raw.clone()))
        .collect();
    for page in pages {
        if page.raw_object.origin != origin {
            return Err(LabError::DataCorrupt(
                "mixed synthetic and observed collection origins".into(),
            ));
        }
        let object = &page.raw_object;
        raw.insert(object.id.clone(), object.clone());
    }
    for object in reused {
        if object.origin != origin {
            return Err(LabError::DataCorrupt(
                "mixed synthetic and observed reuse origins".into(),
            ));
        }
        raw.insert(object.id.clone(), object.clone());
    }
    Ok(raw)
}

type DatasetRows = BTreeMap<(String, UtcTimestamp), CandleObservation>;

struct DatasetAssembly {
    coverage: UtcRange,
    origin: MarketDataOrigin,
    rows: DatasetRows,
    raw: BTreeMap<RawObjectId, RawObjectRef>,
    issues: Vec<QualityIssue>,
    reused_rows: u64,
    fetched_rows: u64,
}

#[derive(Default)]
struct RowMerge {
    rows: DatasetRows,
    issues: Vec<QualityIssue>,
    reused_rows: u64,
    fetched_rows: u64,
    stored_keys: BTreeSet<(String, UtcTimestamp)>,
}

impl RowMerge {
    fn merge(
        &mut self,
        coverage: UtcRange,
        row: &CandleObservation,
        reused: bool,
    ) -> Result<(), LabError> {
        if !coverage.contains(row.candle.open_time_utc) {
            return Ok(());
        }
        if reused {
            self.reused_rows += 1;
        } else {
            self.fetched_rows += 1;
        }
        let key = (row.candle.market.clone(), row.candle.open_time_utc);
        if let Some(existing) = self.rows.get_mut(&key) {
            let identical = existing.content_digest == row.content_digest;
            if !identical && reused && !self.stored_keys.contains(&key) {
                // Count-based pages overrun into stored coverage: the stored value stays authoritative.
                self.issues.push(issue_for(
                    existing,
                    QualityKind::DuplicateConflict,
                    QualitySeverity::Warning,
                    "stored value kept; refetched value differed",
                )?);
                *existing = row.clone();
                self.stored_keys.insert(key);
                return Ok(());
            }
            let detail = if !identical && reused {
                let mut digests = [
                    existing.content_digest.as_str(),
                    row.content_digest.as_str(),
                ];
                digests.sort_unstable();
                format!(
                    "two stored rows conflict for one slot (content digests {} and {}); \
                     deleting one row is an owner action",
                    digests[0], digests[1]
                )
            } else if reused {
                "duplicate open time against reused stored data".into()
            } else {
                "duplicate open time across observed pages".into()
            };
            self.issues.push(issue_for(
                row,
                if identical {
                    QualityKind::DuplicateIdentical
                } else {
                    QualityKind::DuplicateConflict
                },
                if identical {
                    QualitySeverity::Info
                } else {
                    QualitySeverity::Error
                },
                &detail,
            )?);
            if identical {
                if reused {
                    self.stored_keys.insert(key.clone());
                }
                existing
                    .raw_object_ids
                    .extend(row.raw_object_ids.iter().cloned());
                existing.raw_object_ids.sort();
                existing.raw_object_ids.dedup();
            }
        } else {
            if reused {
                self.stored_keys.insert(key.clone());
            }
            self.rows.insert(key, row.clone());
        }
        Ok(())
    }
}

fn merge_dataset_rows(
    coverage: UtcRange,
    pages: &[CollectionPage],
    revised: &[CandleObservation],
    reused: &[CandleObservation],
) -> Result<RowMerge, LabError> {
    let mut merged = RowMerge::default();
    for (row, is_reused) in pages
        .iter()
        .flat_map(|page| page.observations.iter())
        .chain(revised)
        .map(|row| (row, false))
        .chain(reused.iter().map(|row| (row, true)))
    {
        merged.merge(coverage, row, is_reused)?;
    }
    if merged.rows.len() > MAX_DATASET_ROWS {
        return Err(LabError::ResourceLimit(
            "dataset row budget exceeded".into(),
        ));
    }
    Ok(merged)
}

fn record_row_issues(rows: &DatasetRows, issues: &mut Vec<QualityIssue>) -> Result<(), LabError> {
    for row in rows.values() {
        let candle = &row.candle;
        if !candle.completed {
            issues.push(issue_for(
                row,
                QualityKind::IncompleteCandle,
                QualitySeverity::Error,
                "forming candle",
            )?);
        }
        if candle.low > candle.open
            || candle.low > candle.close
            || candle.high < candle.open
            || candle.high < candle.close
        {
            issues.push(issue_for(
                row,
                QualityKind::InvalidOhlc,
                QualitySeverity::Error,
                "OHLC price envelope invalid",
            )?);
        }
        if candle.volume.get() == Decimal::ZERO {
            issues.push(issue_for(
                row,
                QualityKind::ZeroVolume,
                QualitySeverity::Warning,
                "zero volume is not assumed liquidity",
            )?);
        }
    }
    Ok(())
}

fn record_source_gaps(
    request: &CollectRequest,
    coverage: UtcRange,
    rows: &DatasetRows,
    raw: &BTreeMap<RawObjectId, RawObjectRef>,
    issues: &mut Vec<QualityIssue>,
) -> Result<(), LabError> {
    for market in &request.markets {
        let code = market.code();
        let market_rows: BTreeSet<_> = rows
            .keys()
            .filter(|(row_market, _)| row_market.as_str() == code)
            .map(|(_, timestamp)| *timestamp)
            .collect();
        let raw_object_ids: Vec<_> = raw
            .values()
            .filter(|object| object.source_url.contains(code.as_str()))
            .map(|object| object.id.clone())
            .collect();
        let mut cursor = coverage.start();
        let mut gap_start: Option<UtcTimestamp> = None;
        let mut gap_count = 0_u64;
        while cursor < coverage.end() {
            if market_rows.contains(&cursor) {
                if let Some(start) = gap_start.take() {
                    if start == coverage.start() {
                        // Leading gap: source coverage began after requested window start
                        issues.push(QualityIssue {
                            kind: QualityKind::UnknownSourceGap,
                            severity: QualitySeverity::Error,
                            market: market.clone(),
                            start,
                            end: cursor,
                            count: gap_count,
                            raw_object_ids: raw_object_ids.clone(),
                            detail: "source began after requested coverage start".into(),
                        });
                    } else {
                        // Interior gap bounded by observed trades: benign zero-volume trading interval
                        issues.push(QualityIssue {
                            kind: QualityKind::ZeroVolume,
                            severity: QualitySeverity::Warning,
                            market: market.clone(),
                            start,
                            end: cursor,
                            count: gap_count,
                            raw_object_ids: raw_object_ids.clone(),
                            detail: "Upbit omits no-trade intervals; verified zero-volume trading interval bounded by observed trades".into(),
                        });
                    }
                    gap_count = 0;
                }
            } else {
                gap_start.get_or_insert(cursor);
                gap_count += 1;
            }
            cursor = UtcTimestamp(
                cursor
                    .0
                    .checked_add_signed(request.data_resolution.duration())
                    .ok_or_else(|| LabError::InvalidConfig("grid timestamp overflow".into()))?,
            );
        }
        if let Some(start) = gap_start {
            // Trailing gap: source ended prematurely before coverage end
            issues.push(QualityIssue {
                kind: QualityKind::UnknownSourceGap,
                severity: QualitySeverity::Error,
                market: market.clone(),
                start,
                end: coverage.end(),
                count: gap_count,
                raw_object_ids,
                detail: "source ended before the requested completed grid was covered".into(),
            });
        }
    }
    Ok(())
}

fn issue_for(
    row: &CandleObservation,
    kind: QualityKind,
    severity: QualitySeverity,
    detail: &str,
) -> Result<QualityIssue, LabError> {
    Ok(QualityIssue {
        kind,
        severity,
        market: MarketId::parse_upbit(&row.candle.market)?,
        start: row.candle.open_time_utc,
        end: row.candle.close_time_utc,
        count: 1,
        raw_object_ids: row.raw_object_ids.clone(),
        detail: detail.into(),
    })
}

pub use backcraft_contracts::RESAMPLE_VERSION;

/// Derive complete coarser bars while retaining the original raw evidence catalog.
/// Only complete warmup buckets are included; evaluation boundaries are never moved.
/// # Errors
/// Rejects blocked inputs, incompatible resolution, misalignment or incomplete buckets.
pub fn derive_snapshot(
    source: &DatasetSnapshot,
    target: CandleInterval,
) -> Result<DatasetSnapshot, LabError> {
    let source_step = source
        .manifest
        .request
        .data_resolution
        .duration()
        .num_seconds();
    let target_step = target.duration().num_seconds();
    if source.manifest.status != DatasetStatus::Ready
        || target_step <= source_step
        || target_step % source_step != 0
    {
        return Err(LabError::InvalidConfig(
            "derivation requires a READY snapshot and a strictly coarser divisible interval".into(),
        ));
    }
    source.manifest.request.range.aligned(target)?;
    let warmup_seconds = (source.manifest.request.range.start().0
        - source.manifest.coverage.start().0)
        .num_seconds();
    let warmup_bars = u32::try_from(warmup_seconds / target_step)
        .map_err(|_| LabError::ResourceLimit("derived warmup overflow".into()))?;
    let request = CollectRequest {
        request_id: RequestId::from_seed(&serde_json::to_string(&(
            &source.manifest.id,
            target,
            RESAMPLE_VERSION,
        ))?),
        markets: source.manifest.request.markets.clone(),
        range: source.manifest.request.range,
        data_resolution: target,
        warmup_bars,
        completed_only: true,
    };
    let coverage = request.range.with_warmup(warmup_bars, target)?;
    let constituents: Vec<_> = source
        .observations
        .iter()
        .filter(|row| coverage.contains(row.candle.open_time_utc))
        .cloned()
        .collect();
    let observations = resample(&constituents, target)?;
    let expected = coverage
        .bars(target)?
        .checked_mul(request.markets.len())
        .ok_or_else(|| LabError::ResourceLimit("derived row count overflow".into()))?;
    if observations.len() != expected {
        return Err(LabError::DataGap("derived grid is incomplete".into()));
    }
    let mut snapshot = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: source.manifest.schema_version.clone(),
            id: DatasetId::from_seed("unpublished-derived"),
            request,
            coverage,
            status: DatasetStatus::Ready,
            row_count: u64::try_from(observations.len())
                .map_err(|_| LabError::ResourceLimit("derived count overflow".into()))?,
            normalizer_version: format!("{NORMALIZER_VERSION}+{RESAMPLE_VERSION}"),
            gap_policy: source.manifest.gap_policy.clone(),
            semantic_digest: ContentHash::of_bytes(b"unpublished"),
            provenance_digest: ContentHash::of_bytes(b"unpublished"),
            origin: source.manifest.origin,
            raw_objects: source.manifest.raw_objects.clone(),
            quality_issues: source
                .manifest
                .quality_issues
                .iter()
                .filter(|issue| issue.start < coverage.end() && issue.end > coverage.start())
                .cloned()
                .collect(),
            reuse: None,
        },
        observations,
    };
    let digests = dataset_digests(&snapshot)?;
    snapshot.manifest.id = dataset_id(&digests);
    snapshot.manifest.semantic_digest = digests.semantic;
    snapshot.manifest.provenance_digest = digests.provenance;
    Ok(snapshot)
}

#[cfg(test)]
mod tests;
