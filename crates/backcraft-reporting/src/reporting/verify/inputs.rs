//! Input identity, dataset snapshot, observation and READY-grid checks.

use super::Verifier;
use super::{input_digest, semantic_digest};
use crate::contracts::{ContentHash, experiment_config_digest};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

impl Verifier<'_> {
    pub(super) fn verify_inputs(&mut self) {
        self.verify_datasets();
        if Decimal::from_str_exact(&self.bundle.manifest.numeric_tolerance).ok()
            != Some(crate::contracts::NUMERIC_TOLERANCE)
        {
            self.finding("run manifest numeric tolerance differs from the contract");
        }
        match experiment_config_digest(&self.bundle.plan.spec, &self.bundle.plan.policy_revisions) {
            Ok(digest) if digest != self.bundle.plan.config_digest => {
                self.finding("plan config_digest does not hash the exact frozen experiment");
            }
            Err(error) => self.finding(format!("invalid frozen policy/configuration: {error}")),
            Ok(_) => {}
        }

        let datasets: BTreeMap<_, _> = self
            .bundle
            .datasets
            .iter()
            .map(|dataset| {
                (
                    dataset.manifest.id.as_str(),
                    &dataset.manifest.semantic_digest,
                )
            })
            .collect();
        if datasets.len() != self.bundle.datasets.len() {
            self.finding("duplicate dataset IDs in RunBundle");
        }
        if self.bundle.plan.dataset_digests.len() != self.bundle.datasets.len() {
            self.finding("plan dataset digest catalog does not cover every bundled dataset");
        }
        let specified_datasets: BTreeSet<_> = self
            .bundle
            .plan
            .spec
            .dataset_ids
            .iter()
            .map(crate::contracts::DatasetId::as_str)
            .collect();
        if specified_datasets.len() != self.bundle.plan.spec.dataset_ids.len()
            || specified_datasets != datasets.keys().copied().collect()
        {
            self.finding("experiment dataset IDs do not exactly cover bundled snapshots");
        }
        for (id, digest) in &self.bundle.plan.dataset_digests {
            if datasets.get(id.as_str()).copied() != Some(digest) {
                self.finding(format!("dataset digest/reference mismatch for {id}"));
            }
        }

        match input_digest(self.bundle) {
            Ok(digest) if digest != self.bundle.plan.input_digest => {
                self.finding("plan input_digest does not match config/dataset digest projection");
            }
            Err(error) => self.finding(format!("could not calculate input digest: {error}")),
            Ok(_) => {}
        }
        match semantic_digest(self.bundle) {
            Ok(digest) if digest != self.bundle.semantic_digest => {
                self.finding("run semantic_digest mismatch");
            }
            Err(error) => self.finding(format!("could not calculate semantic digest: {error}")),
            Ok(_) => {}
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one independent boundary validates complete exported dataset identity and closure"
    )]
    fn verify_datasets(&mut self) {
        let mut observations: BTreeMap<String, Vec<&crate::contracts::CandleObservation>> =
            BTreeMap::new();
        let mut raw_objects: BTreeMap<String, ContentHash> = BTreeMap::new();
        for snapshot in &self.bundle.datasets {
            for raw in &snapshot.manifest.raw_objects {
                match ContentHash::of_value(raw) {
                    Ok(identity) => match raw_objects.entry(raw.id.as_str().to_owned()) {
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            entry.insert(identity);
                        }
                        std::collections::btree_map::Entry::Occupied(entry)
                            if entry.get() != &identity =>
                        {
                            self.finding(format!(
                                "raw object {} has conflicting metadata across datasets",
                                raw.id
                            ));
                        }
                        std::collections::btree_map::Entry::Occupied(_) => {}
                    },
                    Err(error) => self.finding(format!(
                        "raw object {} metadata hashing failed: {error}",
                        raw.id
                    )),
                }
            }
            for observation in &snapshot.observations {
                observations
                    .entry(observation.id.as_str().to_owned())
                    .or_default()
                    .push(observation);
            }
        }
        for (id, candidates) in &observations {
            let canonical = candidates.first().map(|row| &row.content_digest);
            if candidates
                .iter()
                .any(|row| Some(&row.content_digest) != canonical)
            {
                self.finding(format!(
                    "observation {id} has conflicting economic identities across datasets"
                ));
            }
        }

        for snapshot in &self.bundle.datasets {
            match crate::contracts::dataset_digests(snapshot) {
                Ok(digests) => {
                    if snapshot.manifest.semantic_digest != digests.semantic
                        || snapshot.manifest.provenance_digest != digests.provenance
                        || snapshot.manifest.id != crate::contracts::dataset_id(&digests)
                    {
                        self.finding(format!(
                            "dataset {} canonical identity mismatch",
                            snapshot.manifest.id
                        ));
                    }
                }
                Err(error) => self.finding(format!(
                    "dataset {} canonical hashing failed: {error}",
                    snapshot.manifest.id
                )),
            }
            self.verify_snapshot_structure(snapshot, &observations);
        }
    }

    fn verify_snapshot_structure(
        &mut self,
        snapshot: &crate::contracts::DatasetSnapshot,
        observations: &BTreeMap<String, Vec<&crate::contracts::CandleObservation>>,
    ) {
        let manifest = &snapshot.manifest;
        let row_count = u64::try_from(snapshot.observations.len()).unwrap_or(u64::MAX);
        let stable_order = snapshot.observations.windows(2).all(|pair| {
            (&pair[0].candle.market, pair[0].candle.open_time_utc)
                < (&pair[1].candle.market, pair[1].candle.open_time_utc)
        });
        if manifest.row_count != row_count || !stable_order {
            self.finding(format!(
                "dataset {} row count or stable member order mismatch",
                manifest.id
            ));
        }
        if manifest.status == crate::contracts::DatasetStatus::Ready
            && manifest
                .quality_issues
                .iter()
                .any(|issue| issue.severity == crate::contracts::QualitySeverity::Error)
        {
            self.finding(format!(
                "READY dataset {} contains ERROR quality issues",
                manifest.id
            ));
        }
        let raw_ids: BTreeSet<_> = manifest
            .raw_objects
            .iter()
            .map(|object| object.id.as_str())
            .collect();
        if raw_ids.len() != manifest.raw_objects.len() {
            self.finding(format!(
                "dataset {} has duplicate raw object IDs",
                manifest.id
            ));
        }
        let coverage_valid = manifest.request.completed_only
            && manifest
                .request
                .range
                .with_warmup(
                    manifest.request.warmup_bars,
                    manifest.request.data_resolution,
                )
                .is_ok_and(|coverage| coverage == manifest.coverage);
        let raw_catalog_valid = manifest
            .raw_objects
            .iter()
            .all(|raw| raw.origin == manifest.origin)
            && manifest.quality_issues.iter().all(|issue| {
                issue
                    .raw_object_ids
                    .iter()
                    .all(|id| raw_ids.contains(id.as_str()))
            });
        if !coverage_valid || !raw_catalog_valid {
            self.finding(format!(
                "dataset {} coverage or raw catalog contract mismatch",
                manifest.id
            ));
        }
        let derived_rows = snapshot
            .observations
            .iter()
            .filter(|row| !row.constituent_ids.is_empty())
            .count();
        if derived_rows != 0 && derived_rows != snapshot.observations.len() {
            self.finding(format!(
                "dataset {} mixes source and derived observations",
                manifest.id
            ));
        }
        if derived_rows != 0
            && manifest.normalizer_version
                != format!(
                    "{}+{}",
                    crate::contracts::NORMALIZER_VERSION,
                    crate::contracts::RESAMPLE_VERSION
                )
        {
            self.finding(format!(
                "derived dataset {} has an unknown transform version",
                manifest.id
            ));
        }
        for row in &snapshot.observations {
            self.verify_observation(snapshot, row, &raw_ids, observations);
        }
        if manifest.status == crate::contracts::DatasetStatus::Ready {
            self.verify_ready_grid(snapshot);
        }
    }

    fn verify_observation(
        &mut self,
        snapshot: &crate::contracts::DatasetSnapshot,
        row: &crate::contracts::CandleObservation,
        raw_ids: &BTreeSet<&str>,
        observations: &BTreeMap<String, Vec<&crate::contracts::CandleObservation>>,
    ) {
        let candle = &row.candle;
        let close = candle
            .open_time_utc
            .0
            .checked_add_signed(candle.interval.duration())
            .map(crate::contracts::UtcTimestamp);
        let identity_valid = crate::contracts::observation_digest(candle).is_ok_and(|digest| {
            row.content_digest == digest
                && row.id == crate::contracts::ObservationId::from_seed(digest.as_str())
        });
        let shape_valid = candle.interval == snapshot.manifest.request.data_resolution
            && snapshot
                .manifest
                .request
                .markets
                .iter()
                .any(|market| market.code() == candle.market)
            && snapshot.manifest.coverage.contains(candle.open_time_utc)
            && close == Some(candle.close_time_utc)
            && candle.completed
            && candle.low <= candle.open
            && candle.low <= candle.close
            && candle.high >= candle.open
            && candle.high >= candle.close;
        let raw_valid = !row.raw_object_ids.is_empty()
            && row
                .raw_object_ids
                .iter()
                .all(|id| raw_ids.contains(id.as_str()));
        if !identity_valid || !shape_valid || !raw_valid {
            self.finding(format!(
                "dataset {} observation {} identity/shape/raw closure mismatch",
                snapshot.manifest.id, row.id
            ));
        }
        if !row.constituent_ids.is_empty() {
            self.verify_derived_observation(snapshot, row, observations);
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "derived-bar proof checks order, partition, exact aggregation and raw closure together"
    )]
    fn verify_derived_observation(
        &mut self,
        snapshot: &crate::contracts::DatasetSnapshot,
        derived: &crate::contracts::CandleObservation,
        observations: &BTreeMap<String, Vec<&crate::contracts::CandleObservation>>,
    ) {
        let mut seen = BTreeSet::new();
        let mut constituents = Vec::with_capacity(derived.constituent_ids.len());
        for id in &derived.constituent_ids {
            if id == &derived.id || !seen.insert(id.as_str()) {
                self.finding(format!(
                    "derived observation {} has self/duplicate constituents",
                    derived.id
                ));
                return;
            }
            let Some(row) = observations
                .get(id.as_str())
                .and_then(|candidates| candidates.first())
                .copied()
            else {
                self.finding(format!(
                    "derived observation {} constituent {} is absent from export",
                    derived.id, id
                ));
                return;
            };
            constituents.push(row);
        }
        let Some(first) = constituents.first().copied() else {
            return;
        };
        let Some(last) = constituents.last().copied() else {
            return;
        };
        let target_step = derived.candle.interval.duration().num_seconds();
        let source_step = first.candle.interval.duration().num_seconds();
        let expected_count = usize::try_from(target_step / source_step).ok();
        let partition_valid = source_step > 0
            && source_step < target_step
            && target_step % source_step == 0
            && expected_count == Some(constituents.len())
            && first.candle.open_time_utc == derived.candle.open_time_utc
            && last.candle.close_time_utc == derived.candle.close_time_utc
            && constituents.iter().all(|row| {
                row.candle.market == derived.candle.market
                    && row.candle.interval == first.candle.interval
                    && row.candle.completed
            })
            && constituents
                .windows(2)
                .all(|pair| pair[0].candle.close_time_utc == pair[1].candle.open_time_utc);
        let mut high = first.candle.high;
        let mut low = first.candle.low;
        let mut volume = Decimal::ZERO;
        let mut turnover = Decimal::ZERO;
        let derived_raw: BTreeSet<_> = derived
            .raw_object_ids
            .iter()
            .map(crate::contracts::RawObjectId::as_str)
            .collect();
        let mut constituent_raw = BTreeSet::new();
        let mut arithmetic_valid = true;
        for (id, row) in derived.constituent_ids.iter().zip(&constituents) {
            high = high.max(row.candle.high);
            low = low.min(row.candle.low);
            let Some(next_volume) = volume.checked_add(row.candle.volume.get()) else {
                arithmetic_valid = false;
                break;
            };
            volume = next_volume;
            let Some(next_turnover) = turnover.checked_add(row.candle.quote_turnover.get()) else {
                arithmetic_valid = false;
                break;
            };
            turnover = next_turnover;
            if let Some(candidate) = observations.get(id.as_str()).and_then(|candidates| {
                candidates.iter().copied().find(|candidate| {
                    candidate
                        .raw_object_ids
                        .iter()
                        .all(|raw| derived_raw.contains(raw.as_str()))
                })
            }) {
                constituent_raw.extend(
                    candidate
                        .raw_object_ids
                        .iter()
                        .map(crate::contracts::RawObjectId::as_str),
                );
            } else {
                arithmetic_valid = false;
            }
        }
        let aggregate_valid = arithmetic_valid
            && partition_valid
            && derived.candle.open == first.candle.open
            && derived.candle.close == last.candle.close
            && derived.candle.high == high
            && derived.candle.low == low
            && derived.candle.volume.get() == volume
            && derived.candle.quote_turnover.get() == turnover
            && constituent_raw == derived_raw;
        if !aggregate_valid {
            self.finding(format!(
                "derived observation {} ordered partition/aggregation/raw closure mismatch in dataset {}",
                derived.id, snapshot.manifest.id
            ));
        }
    }

    fn verify_ready_grid(&mut self, snapshot: &crate::contracts::DatasetSnapshot) {
        if let Some(finding) = ready_grid_finding(snapshot) {
            self.finding(finding);
        }
    }
}

/// Check that a READY dataset accounts for its complete UTC grid.
///
/// Every grid point is either an observation or lies inside a recorded
/// no-trade span: a `ZERO_VOLUME` warning that is bounded on both sides by
/// observed bars, contains no observation, and counts exactly the points it
/// covers. Collection records such spans because Upbit emits no candle for a
/// period without trades. Any other missing point is truncation or corruption.
pub(in crate::reporting) fn ready_grid_finding(
    snapshot: &crate::contracts::DatasetSnapshot,
) -> Option<String> {
    let manifest = &snapshot.manifest;
    let resolution = manifest.request.data_resolution;
    let members: BTreeSet<_> = snapshot
        .observations
        .iter()
        .map(|row| (row.candle.market.as_str(), row.candle.open_time_utc))
        .collect();
    let codes: Vec<String> = manifest
        .request
        .markets
        .iter()
        .map(crate::contracts::MarketId::code)
        .collect();
    let recorded = recorded_no_trade_points(manifest, &codes, &members);
    let expected = manifest
        .coverage
        .bars(resolution)
        .ok()
        .and_then(|bars| bars.checked_mul(manifest.request.markets.len()));
    if members.len() != snapshot.observations.len()
        || expected != snapshot.observations.len().checked_add(recorded.len())
    {
        return Some(format!("READY dataset {} grid count mismatch", manifest.id));
    }
    for market in &manifest.request.markets {
        let code = market.code();
        let mut cursor = manifest.coverage.start();
        while cursor < manifest.coverage.end() {
            if !members.contains(&(code.as_str(), cursor))
                && !recorded.contains(&(code.as_str(), cursor))
            {
                return Some(format!(
                    "READY dataset {} has a UTC grid gap for {} at {}",
                    manifest.id, code, cursor
                ));
            }
            let Some(next) = cursor
                .0
                .checked_add_signed(manifest.request.data_resolution.duration())
            else {
                return Some(format!("dataset {} grid timestamp overflow", manifest.id));
            };
            cursor = crate::contracts::UtcTimestamp(next);
        }
    }
    None
}

/// Grid points inside well-formed recorded no-trade spans (see
/// [`ready_grid_finding`]). A malformed span accounts for nothing.
fn recorded_no_trade_points<'a>(
    manifest: &crate::contracts::DatasetManifest,
    codes: &'a [String],
    members: &BTreeSet<(&str, crate::contracts::UtcTimestamp)>,
) -> BTreeSet<(&'a str, crate::contracts::UtcTimestamp)> {
    use crate::contracts::{QualityKind, QualitySeverity, UtcTimestamp};
    let step = manifest.request.data_resolution.duration();
    let mut points = BTreeSet::new();
    for issue in &manifest.quality_issues {
        let issue_code = issue.market.code();
        let Some(code) = codes.iter().find(|code| **code == issue_code) else {
            continue;
        };
        let code = code.as_str();
        let Some(before) = issue.start.0.checked_sub_signed(step).map(UtcTimestamp) else {
            continue;
        };
        if issue.kind != QualityKind::ZeroVolume
            || issue.severity != QualitySeverity::Warning
            || issue.start <= manifest.coverage.start()
            || issue.end >= manifest.coverage.end()
            || !members.contains(&(code, before))
            || !members.contains(&(code, issue.end))
        {
            continue;
        }
        let mut span = Vec::new();
        let mut cursor = issue.start;
        while cursor < issue.end {
            if members.contains(&(code, cursor)) {
                span.clear();
                break;
            }
            span.push((code, cursor));
            let Some(next) = cursor.0.checked_add_signed(step) else {
                span.clear();
                break;
            };
            cursor = UtcTimestamp(next);
        }
        if cursor == issue.end && u64::try_from(span.len()).is_ok_and(|len| len == issue.count) {
            points.extend(span);
        }
    }
    points
}
