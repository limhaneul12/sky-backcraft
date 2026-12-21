//! Immutable dataset publication and reads: snapshot validation, derived
//! (UTC-resampled) lineage, identity-conflict checks and member/quality rows.

use super::Store;
use super::codec::{enum_text, json_error, sql_error, timestamp_ms, u64_to_i64, usize_to_i64};
use super::observation::{insert_observations, validate_observation_identity};
use super::raw_object::insert_raw_batch;
use backcraft_contracts::{
    CandleObservation, ContentHash, DatasetDigests, DatasetId, DatasetSnapshot, DatasetStatus,
    LabError, MAX_DATASET_ROWS, MarketId, ObservationId, QualitySeverity, RawObjectId, RequestId,
    dataset_digests, dataset_id,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::collections::BTreeSet;

const MAX_SNAPSHOT_LINKS: usize = 120_000;

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatasetDerivation {
    pub derived_dataset_id: DatasetId,
    pub source_dataset_id: DatasetId,
    pub transform_version: String,
    pub target_interval: backcraft_contracts::CandleInterval,
    pub closure_digest: ContentHash,
}

pub(super) struct PendingDerivation {
    source_dataset_id: DatasetId,
    transform_version: String,
    target_interval: backcraft_contracts::CandleInterval,
    closure_digest: ContentHash,
}

pub(super) struct PreparedDatasetPublication {
    pub(super) digests: DatasetDigests,
}

impl Store {
    /// Validate and freeze an immutable dataset. Repeated identical calls are idempotent.
    ///
    /// # Errors
    /// Rejects invalid identities, conflicting requests, corrupt evidence, or SQLite failure.
    pub fn finish_dataset(&mut self, snapshot: &DatasetSnapshot) -> Result<DatasetId, LabError> {
        self.finish_dataset_internal(snapshot, None)
    }

    /// Atomically publish one exact UTC-resampled snapshot and its source lineage.
    ///
    /// # Errors
    /// Rejects invalid source/target closure, incomplete buckets, identity conflicts, or SQLite failure.
    pub fn finish_derived_dataset(
        &mut self,
        source_dataset_id: &DatasetId,
        snapshot: &DatasetSnapshot,
        transform_version: &str,
    ) -> Result<DatasetId, LabError> {
        let source = self.load_dataset(source_dataset_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown source dataset {source_dataset_id}"))
        })?;
        let pending = validate_derived_snapshot(&source, snapshot, transform_version)?;
        self.finish_dataset_internal(snapshot, Some(&pending))
    }

    fn finish_dataset_internal(
        &mut self,
        snapshot: &DatasetSnapshot,
        derivation: Option<&PendingDerivation>,
    ) -> Result<DatasetId, LabError> {
        self.begin_collection(&snapshot.manifest.request)?;
        let prepared = self.prepare_dataset_publication(snapshot)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        insert_dataset_rows(&transaction, snapshot, &prepared, derivation)?;
        transaction.commit().map_err(sql_error)?;
        Ok(snapshot.manifest.id.clone())
    }

    pub(super) fn prepare_dataset_publication(
        &self,
        snapshot: &DatasetSnapshot,
    ) -> Result<PreparedDatasetPublication, LabError> {
        validate_snapshot(snapshot)?;
        let digests = dataset_digests(snapshot)?;
        let registered: String = self
            .connection
            .query_row(
                "SELECT normalized_request_digest FROM collections WHERE request_id=?1",
                [snapshot.manifest.request.request_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| {
                LabError::InvalidConfig(
                    "dataset request must be registered before publication".into(),
                )
            })?;
        if registered != digests.normalized_request.as_str()
            || snapshot.manifest.semantic_digest != digests.semantic
            || snapshot.manifest.provenance_digest != digests.provenance
            || snapshot.manifest.id != dataset_id(&digests)
        {
            return Err(LabError::InputHashMismatch(
                "dataset request/id/digests do not match immutable snapshot".into(),
            ));
        }
        for raw in &snapshot.manifest.raw_objects {
            self.raw.verify(raw)?;
        }
        validate_dataset_identity_conflict(&self.connection, snapshot, &digests)?;
        Ok(PreparedDatasetPublication { digests })
    }

    /// Load explicit local lineage for one derived dataset. Test-visible
    /// accessor; the write path owns derivation validation.
    ///
    /// # Errors
    /// Returns an error for corrupt lineage fields or SQLite failure.
    #[cfg(test)]
    pub fn load_dataset_derivation(
        &self,
        derived_dataset_id: &DatasetId,
    ) -> Result<Option<DatasetDerivation>, LabError> {
        self.connection.query_row(
            "SELECT source_dataset_id,transform_version,target_interval,closure_digest FROM dataset_derivations WHERE derived_dataset_id=?1",
            [derived_dataset_id.as_str()],
            |row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?,row.get::<_, String>(2)?,row.get::<_, String>(3)?)),
        ).optional().map_err(sql_error)?.map(|row| Ok(DatasetDerivation {
            derived_dataset_id: derived_dataset_id.clone(),
            source_dataset_id: DatasetId::new(row.0)?,
            transform_version: row.1,
            target_interval: backcraft_contracts::CandleInterval::parse_code(&row.2)?,
            closure_digest: ContentHash::try_from(row.3)?,
        })).transpose()
    }

    /// Load only the immutable manifest, without members or raw links.
    ///
    /// # Errors
    /// Returns an error for corrupt serialized state or SQLite failure.
    pub fn load_dataset_manifest(
        &self,
        id: &DatasetId,
    ) -> Result<Option<backcraft_contracts::DatasetManifest>, LabError> {
        self.connection
            .query_row(
                "SELECT manifest_json FROM datasets WHERE id=?1",
                [id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?
            .map(|json| serde_json::from_str(&json).map_err(json_error))
            .transpose()
    }

    /// Load one immutable dataset snapshot in its stored member order.
    ///
    /// # Errors
    /// Returns an error for corrupt serialized state, invalid identities, or SQLite failure.
    pub fn load_dataset(&self, id: &DatasetId) -> Result<Option<DatasetSnapshot>, LabError> {
        let Some(manifest) = self.load_dataset_manifest(id)? else {
            return Ok(None);
        };
        let member_capacity = usize::try_from(manifest.row_count)
            .unwrap_or(0)
            .min(MAX_DATASET_ROWS);
        let mut members = Vec::with_capacity(member_capacity);
        {
            let mut statement = self.connection.prepare(
                "SELECT m.position,m.observation_id,o.observation_json FROM dataset_members m JOIN candle_observations o ON o.id=m.observation_id WHERE m.dataset_id=?1 ORDER BY m.position",
            ).map_err(sql_error)?;
            let rows = statement
                .query_map([id.as_str()], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })
                .map_err(sql_error)?;
            for row in rows {
                let (position, member_id, observation_json) = row.map_err(sql_error)?;
                let mut observation: CandleObservation =
                    serde_json::from_str(&observation_json).map_err(json_error)?;
                if observation.id.as_str() != member_id.as_str() {
                    return Err(LabError::DataCorrupt(
                        "dataset member ID disagrees with stored observation JSON".into(),
                    ));
                }
                observation.raw_object_ids = Vec::new();
                observation.constituent_ids = Vec::new();
                members.push((position, observation));
            }
        }

        {
            let mut raw_statement = self.connection.prepare(
                "SELECT m.position,r.raw_object_id FROM dataset_members m JOIN dataset_observation_raw_objects r ON r.dataset_id=m.dataset_id AND r.observation_id=m.observation_id WHERE m.dataset_id=?1 ORDER BY m.position,r.position",
            ).map_err(sql_error)?;
            let raw_rows = raw_statement
                .query_map([id.as_str()], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(sql_error)?;
            let mut member_index = 0;
            for row in raw_rows {
                let (position, raw_id) = row.map_err(sql_error)?;
                while member_index < members.len() && members[member_index].0 < position {
                    member_index += 1;
                }
                let Some((member_position, observation)) = members.get_mut(member_index) else {
                    return Err(LabError::DataCorrupt(
                        "dataset raw link has no matching member".into(),
                    ));
                };
                if *member_position != position {
                    return Err(LabError::DataCorrupt(
                        "dataset raw link position has no matching member".into(),
                    ));
                }
                observation.raw_object_ids.push(RawObjectId::new(raw_id)?);
            }
        }

        {
            let mut constituent_statement = self.connection.prepare(
                "SELECT m.position,c.constituent_id FROM dataset_members m JOIN dataset_observation_constituents c ON c.dataset_id=m.dataset_id AND c.observation_id=m.observation_id WHERE m.dataset_id=?1 ORDER BY m.position,c.position",
            ).map_err(sql_error)?;
            let constituent_rows = constituent_statement
                .query_map([id.as_str()], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(sql_error)?;
            let mut member_index = 0;
            for row in constituent_rows {
                let (position, constituent_id) = row.map_err(sql_error)?;
                while member_index < members.len() && members[member_index].0 < position {
                    member_index += 1;
                }
                let Some((member_position, observation)) = members.get_mut(member_index) else {
                    return Err(LabError::DataCorrupt(
                        "dataset constituent link has no matching member".into(),
                    ));
                };
                if *member_position != position {
                    return Err(LabError::DataCorrupt(
                        "dataset constituent link position has no matching member".into(),
                    ));
                }
                observation
                    .constituent_ids
                    .push(ObservationId::new(constituent_id)?);
            }
        }

        let observations = members
            .into_iter()
            .map(|(_, observation)| observation)
            .collect();
        Ok(Some(DatasetSnapshot {
            manifest,
            observations,
        }))
    }

    /// List a bounded page of dataset identities, newest first, starting
    /// `offset` datasets in, with the count of all datasets.
    ///
    /// # Errors
    /// Rejects an out-of-range limit or corrupt/failed SQLite results.
    pub fn list_datasets(
        &self,
        offset: u64,
        limit: usize,
    ) -> Result<(Vec<DatasetId>, u64), LabError> {
        if limit == 0 || limit > 1_000 {
            return Err(LabError::ResourceLimit(
                "dataset list limit must be 1..=1000".into(),
            ));
        }
        let total: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM datasets", [], |row| row.get(0))
            .map_err(sql_error)?;
        let total = u64::try_from(total)
            .map_err(|_| LabError::DataCorrupt("negative dataset count".into()))?;
        let mut statement = self
            .connection
            .prepare("SELECT id FROM datasets ORDER BY rowid DESC LIMIT ?1 OFFSET ?2")
            .map_err(sql_error)?;
        let rows = statement
            .query_map(params![usize_to_i64(limit)?, u64_to_i64(offset)?], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql_error)?;
        let ids = rows
            .map(|row| DatasetId::new(row.map_err(sql_error)?))
            .collect::<Result<Vec<_>, _>>()?;
        Ok((ids, total))
    }
}
fn validate_derived_snapshot(
    source: &DatasetSnapshot,
    derived: &DatasetSnapshot,
    transform_version: &str,
) -> Result<PendingDerivation, LabError> {
    if source.manifest.status != DatasetStatus::Ready
        || transform_version.is_empty()
        || transform_version.len() > 96
    {
        return Err(LabError::InvalidConfig(
            "derived publication requires READY source and bounded transform version".into(),
        ));
    }
    let source_interval = source.manifest.request.data_resolution;
    let target = derived.manifest.request.data_resolution;
    let source_seconds = source_interval.duration().num_seconds();
    let target_seconds = target.duration().num_seconds();
    if target_seconds <= source_seconds || target_seconds % source_seconds != 0 {
        return Err(LabError::InvalidConfig(
            "derived resolution must be strictly coarser and exactly divisible".into(),
        ));
    }
    derived.manifest.request.range.aligned(target)?;
    if derived.manifest.request.markets != source.manifest.request.markets
        || derived.manifest.request.range != source.manifest.request.range
        || derived.manifest.request.completed_only != source.manifest.request.completed_only
        || derived.manifest.schema_version != source.manifest.schema_version
        || derived.manifest.status != DatasetStatus::Ready
        || derived.manifest.gap_policy != source.manifest.gap_policy
        || derived.manifest.origin != source.manifest.origin
        || derived.manifest.normalizer_version
            != format!(
                "{}+{transform_version}",
                backcraft_contracts::NORMALIZER_VERSION
            )
    {
        return Err(LabError::Conflict(
            "derived snapshot metadata differs from immutable source contract".into(),
        ));
    }
    let request_seed =
        serde_json::to_string(&(source.manifest.id.clone(), target, transform_version))
            .map_err(json_error)?;
    if derived.manifest.request.request_id != RequestId::from_seed(&request_seed) {
        return Err(LabError::InputHashMismatch(
            "derived request id does not match source/target/transform identity".into(),
        ));
    }
    let warmup_seconds = (source.manifest.request.range.start().0
        - source.manifest.coverage.start().0)
        .num_seconds();
    if warmup_seconds < 0 {
        return Err(LabError::DataCorrupt(
            "source coverage begins after evaluation range".into(),
        ));
    }
    let warmup_bars = u32::try_from(warmup_seconds / target_seconds)
        .map_err(|_| LabError::ResourceLimit("derived warmup count overflow".into()))?;
    let expected_coverage = derived
        .manifest
        .request
        .range
        .with_warmup(warmup_bars, target)?;
    if derived.manifest.request.warmup_bars != warmup_bars
        || derived.manifest.coverage != expected_coverage
    {
        return Err(LabError::Conflict(
            "derived warmup/coverage is not the complete target-grid floor".into(),
        ));
    }
    if derived.manifest.raw_objects != source.manifest.raw_objects {
        return Err(LabError::Conflict(
            "derived snapshot must preserve the full ordered source raw catalog".into(),
        ));
    }
    validate_derived_closure(source, derived, target, expected_coverage)?;
    let digests = dataset_digests(derived)?;
    let closure_digest = ContentHash::of_value(&serde_json::json!({
        "source_dataset_id": source.manifest.id,
        "source_semantic_digest": source.manifest.semantic_digest,
        "source_provenance_digest": source.manifest.provenance_digest,
        "derived_dataset_id": derived.manifest.id,
        "derived_semantic_digest": digests.semantic,
        "derived_provenance_digest": digests.provenance,
        "transform_version": transform_version,
        "target_interval": enum_text(&target)?
    }))?;
    Ok(PendingDerivation {
        source_dataset_id: source.manifest.id.clone(),
        transform_version: transform_version.into(),
        target_interval: target,
        closure_digest,
    })
}

fn validate_derived_closure(
    source: &DatasetSnapshot,
    derived: &DatasetSnapshot,
    target: backcraft_contracts::CandleInterval,
    expected_coverage: backcraft_contracts::UtcRange,
) -> Result<(), LabError> {
    let source_rows = source
        .observations
        .iter()
        .filter(|row| {
            expected_coverage.contains(row.candle.open_time_utc)
                && row.candle.close_time_utc <= expected_coverage.end()
        })
        .cloned()
        .collect::<Vec<_>>();
    let expected_rows = backcraft_contracts::resample(&source_rows, target)?;
    if expected_rows != derived.observations
        || derived.manifest.row_count != derived.observations.len() as u64
    {
        return Err(LabError::InputHashMismatch(
            "derived observations are not the exact complete resampling closure".into(),
        ));
    }
    let expected_quality = source
        .manifest
        .quality_issues
        .iter()
        .filter(|issue| {
            derived.manifest.request.markets.contains(&issue.market)
                && issue.start < expected_coverage.end()
                && issue.end > expected_coverage.start()
        })
        .cloned()
        .collect::<Vec<_>>();
    if expected_quality != derived.manifest.quality_issues {
        return Err(LabError::Conflict(
            "derived quality provenance does not match overlapping source issues".into(),
        ));
    }
    Ok(())
}

fn validate_existing_derivation(
    connection: &Connection,
    derived_dataset_id: &DatasetId,
    expected: &PendingDerivation,
) -> Result<(), LabError> {
    let row = connection
        .query_row(
            "SELECT source_dataset_id,transform_version,target_interval,closure_digest FROM dataset_derivations WHERE derived_dataset_id=?1",
            [derived_dataset_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let expected_interval = enum_text(&expected.target_interval)?;
    match row {
        Some((source, version, interval, digest))
            if source == expected.source_dataset_id.as_str()
                && version == expected.transform_version
                && interval == expected_interval
                && digest == expected.closure_digest.as_str() =>
        {
            Ok(())
        }
        Some(_) => Err(LabError::Conflict(
            "derived dataset identity already has different lineage".into(),
        )),
        None => Err(LabError::DataCorrupt(
            "derived dataset exists without atomic lineage".into(),
        )),
    }
}

fn validate_snapshot(snapshot: &DatasetSnapshot) -> Result<(), LabError> {
    validate_snapshot_bounds(snapshot)?;
    if snapshot.manifest.row_count != snapshot.observations.len() as u64 {
        return Err(LabError::DataCorrupt(
            "dataset row_count does not match members".into(),
        ));
    }
    if snapshot.manifest.status == DatasetStatus::Ready && snapshot.observations.is_empty() {
        return Err(LabError::DataCorrupt(
            "READY dataset must contain observations".into(),
        ));
    }
    if snapshot.manifest.status == DatasetStatus::Ready
        && snapshot
            .manifest
            .quality_issues
            .iter()
            .any(|issue| issue.severity == QualitySeverity::Error)
    {
        return Err(LabError::DataCorrupt(
            "READY dataset cannot contain ERROR quality issues".into(),
        ));
    }
    let raw_ids: BTreeSet<_> = snapshot
        .manifest
        .raw_objects
        .iter()
        .map(|raw| raw.id.as_str())
        .collect();
    if raw_ids.len() != snapshot.manifest.raw_objects.len() {
        return Err(LabError::Conflict(
            "duplicate raw object in dataset manifest".into(),
        ));
    }
    validate_snapshot_observations(snapshot, &raw_ids)?;
    validate_quality_sources(snapshot, &raw_ids)
}

fn validate_snapshot_bounds(snapshot: &DatasetSnapshot) -> Result<(), LabError> {
    if snapshot.observations.len() > MAX_DATASET_ROWS
        || snapshot.manifest.raw_objects.len() > MAX_DATASET_ROWS
    {
        return Err(LabError::ResourceLimit(
            "dataset exceeds row or raw-object bounds".into(),
        ));
    }
    let observation_links = snapshot
        .observations
        .iter()
        .try_fold(0_usize, |total, observation| {
            total
                .checked_add(observation.raw_object_ids.len())
                .and_then(|value| value.checked_add(observation.constituent_ids.len()))
        })
        .ok_or_else(|| LabError::ResourceLimit("dataset provenance link count overflow".into()))?;
    let link_count = snapshot
        .manifest
        .quality_issues
        .iter()
        .try_fold(observation_links, |total, issue| {
            total.checked_add(issue.raw_object_ids.len())
        })
        .ok_or_else(|| LabError::ResourceLimit("dataset provenance link count overflow".into()))?;
    if link_count > MAX_SNAPSHOT_LINKS {
        return Err(LabError::ResourceLimit(format!(
            "dataset exceeds {MAX_SNAPSHOT_LINKS} provenance links"
        )));
    }
    Ok(())
}

fn validate_snapshot_observations(
    snapshot: &DatasetSnapshot,
    raw_ids: &BTreeSet<&str>,
) -> Result<(), LabError> {
    let request_markets: BTreeSet<_> = snapshot
        .manifest
        .request
        .markets
        .iter()
        .map(MarketId::code)
        .collect();
    // Every member is checked against this one resolution below, so its text is constant.
    let interval_text = enum_text(&snapshot.manifest.request.data_resolution)?;
    let mut ids = BTreeSet::new();
    let mut previous_key = None;
    for observation in &snapshot.observations {
        validate_observation_identity(observation)?;
        if !request_markets.contains(observation.candle.market.as_str())
            || observation.candle.interval != snapshot.manifest.request.data_resolution
        {
            return Err(LabError::Conflict(
                "dataset observation is outside its requested market/resolution".into(),
            ));
        }
        if observation.raw_object_ids.is_empty()
            || observation
                .raw_object_ids
                .iter()
                .any(|raw| !raw_ids.contains(raw.as_str()))
        {
            return Err(LabError::DataCorrupt(
                "dataset observation provenance is absent from its raw manifest".into(),
            ));
        }
        let source_count = observation
            .raw_object_ids
            .iter()
            .map(RawObjectId::as_str)
            .collect::<BTreeSet<_>>()
            .len();
        if source_count != observation.raw_object_ids.len() {
            return Err(LabError::Conflict(
                "duplicate raw source on observation".into(),
            ));
        }
        if !ids.insert(observation.id.as_str()) {
            return Err(LabError::Conflict(
                "duplicate observation id in dataset".into(),
            ));
        }
        let key = (
            observation.candle.market.as_str(),
            interval_text.as_str(),
            timestamp_ms(observation.candle.open_time_utc),
            observation.id.as_str(),
        );
        if previous_key
            .as_ref()
            .is_some_and(|previous| previous > &key)
        {
            return Err(LabError::InvalidConfig(
                "dataset observations must use stable market/interval/open-time order".into(),
            ));
        }
        previous_key = Some(key);
    }
    Ok(())
}

fn validate_quality_sources(
    snapshot: &DatasetSnapshot,
    raw_ids: &BTreeSet<&str>,
) -> Result<(), LabError> {
    for issue in &snapshot.manifest.quality_issues {
        let issue_source_count = issue
            .raw_object_ids
            .iter()
            .map(RawObjectId::as_str)
            .collect::<BTreeSet<_>>()
            .len();
        if issue_source_count != issue.raw_object_ids.len() {
            return Err(LabError::Conflict(
                "duplicate raw source on quality issue".into(),
            ));
        }
        if issue
            .raw_object_ids
            .iter()
            .any(|raw| !raw_ids.contains(raw.as_str()))
        {
            return Err(LabError::DataCorrupt(
                "quality issue references raw evidence outside its dataset".into(),
            ));
        }
    }
    Ok(())
}

fn validate_dataset_identity_conflict(
    connection: &Connection,
    snapshot: &DatasetSnapshot,
    digests: &DatasetDigests,
) -> Result<(), LabError> {
    let existing = connection
        .query_row(
            "SELECT id,normalized_request_digest,semantic_digest,provenance_digest FROM datasets WHERE request_id=?1",
            [snapshot.manifest.request.request_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    match existing {
        Some((id, request, semantic, provenance))
            if id == snapshot.manifest.id.as_str()
                && request == digests.normalized_request.as_str()
                && semantic == digests.semantic.as_str()
                && provenance == digests.provenance.as_str() =>
        {
            Ok(())
        }
        Some(_) => Err(LabError::Conflict(
            "request id already names a different normalized dataset".into(),
        )),
        None => Ok(()),
    }
}

pub(super) fn insert_dataset_rows(
    transaction: &Transaction<'_>,
    snapshot: &DatasetSnapshot,
    prepared: &PreparedDatasetPublication,
    derivation: Option<&PendingDerivation>,
) -> Result<(), LabError> {
    let exists = transaction
        .query_row(
            "SELECT 1 FROM datasets WHERE id=?1",
            [snapshot.manifest.id.as_str()],
            |_| Ok(()),
        )
        .optional()
        .map_err(sql_error)?;
    if exists.is_some() {
        if let Some(derivation) = derivation {
            validate_existing_derivation(transaction, &snapshot.manifest.id, derivation)?;
        }
        return Ok(());
    }
    insert_raw_batch(transaction, &snapshot.manifest.raw_objects)?;
    insert_observations(transaction, &snapshot.observations)?;
    let manifest_json = serde_json::to_string(&snapshot.manifest).map_err(json_error)?;
    transaction.execute(
        "INSERT INTO datasets(id,request_id,normalized_request_digest,schema_version,status,coverage_start_ms,coverage_end_ms,row_count,normalizer_version,gap_policy,semantic_digest,provenance_digest,origin,manifest_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
        params![snapshot.manifest.id.as_str(), snapshot.manifest.request.request_id.as_str(), prepared.digests.normalized_request.as_str(), snapshot.manifest.schema_version, enum_text(&snapshot.manifest.status)?, timestamp_ms(snapshot.manifest.coverage.start()), timestamp_ms(snapshot.manifest.coverage.end()), u64_to_i64(snapshot.manifest.row_count)?, snapshot.manifest.normalizer_version, snapshot.manifest.gap_policy, prepared.digests.semantic.as_str(), prepared.digests.provenance.as_str(), enum_text(&snapshot.manifest.origin)?, manifest_json],
    ).map_err(sql_error)?;
    insert_dataset_members(transaction, snapshot)?;
    insert_dataset_quality(transaction, snapshot)?;
    if let Some(derivation) = derivation {
        transaction.execute(
            "INSERT INTO dataset_derivations(derived_dataset_id,source_dataset_id,transform_kind,transform_version,target_interval,closure_digest) VALUES (?1,?2,'UTC_RESAMPLE',?3,?4,?5)",
            params![snapshot.manifest.id.as_str(), derivation.source_dataset_id.as_str(), derivation.transform_version, enum_text(&derivation.target_interval)?, derivation.closure_digest.as_str()],
        ).map_err(sql_error)?;
    }
    Ok(())
}

fn insert_dataset_members(
    transaction: &Transaction<'_>,
    snapshot: &DatasetSnapshot,
) -> Result<(), LabError> {
    if !snapshot.observations.is_empty() {
        let mut insert_member = transaction
            .prepare(
                "INSERT INTO dataset_members(dataset_id,observation_id,position) VALUES (?1,?2,?3)",
            )
            .map_err(sql_error)?;
        for (position, observation) in snapshot.observations.iter().enumerate() {
            insert_member
                .execute(params![
                    snapshot.manifest.id.as_str(),
                    observation.id.as_str(),
                    usize_to_i64(position)?
                ])
                .map_err(sql_error)?;
        }
    }
    if !snapshot.manifest.raw_objects.is_empty() {
        let mut insert_dataset_raw = transaction
            .prepare(
                "INSERT INTO dataset_raw_objects(dataset_id,raw_object_id,position) VALUES (?1,?2,?3)",
            )
            .map_err(sql_error)?;
        for (position, raw) in snapshot.manifest.raw_objects.iter().enumerate() {
            insert_dataset_raw
                .execute(params![
                    snapshot.manifest.id.as_str(),
                    raw.id.as_str(),
                    usize_to_i64(position)?
                ])
                .map_err(sql_error)?;
        }
    }
    if !snapshot.observations.is_empty() {
        let mut insert_obs_raw = transaction
            .prepare(
                "INSERT INTO dataset_observation_raw_objects(dataset_id,observation_id,raw_object_id,position) VALUES (?1,?2,?3,?4)",
            )
            .map_err(sql_error)?;
        let mut insert_obs_constituent: Option<rusqlite::Statement<'_>> = None;
        for observation in &snapshot.observations {
            for (position, raw) in observation.raw_object_ids.iter().enumerate() {
                insert_obs_raw
                    .execute(params![
                        snapshot.manifest.id.as_str(),
                        observation.id.as_str(),
                        raw.as_str(),
                        usize_to_i64(position)?
                    ])
                    .map_err(sql_error)?;
            }
            if !observation.constituent_ids.is_empty() {
                let stmt = if let Some(stmt) = insert_obs_constituent.as_mut() {
                    stmt
                } else {
                    insert_obs_constituent.insert(
                        transaction
                            .prepare(
                                "INSERT INTO dataset_observation_constituents(dataset_id,observation_id,constituent_id,position) VALUES (?1,?2,?3,?4)",
                            )
                            .map_err(sql_error)?,
                    )
                };
                for (position, constituent) in observation.constituent_ids.iter().enumerate() {
                    stmt.execute(params![
                        snapshot.manifest.id.as_str(),
                        observation.id.as_str(),
                        constituent.as_str(),
                        usize_to_i64(position)?
                    ])
                    .map_err(sql_error)?;
                }
            }
        }
    }
    Ok(())
}

fn insert_dataset_quality(
    transaction: &Transaction<'_>,
    snapshot: &DatasetSnapshot,
) -> Result<(), LabError> {
    if snapshot.manifest.quality_issues.is_empty() {
        return Ok(());
    }
    let mut insert_issue = transaction
        .prepare(
            "INSERT INTO quality_issues(dataset_id,issue_index,kind,severity,market,start_ms,end_ms,issue_count,detail,issue_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        )
        .map_err(sql_error)?;
    let mut insert_issue_raw = transaction
        .prepare(
            "INSERT INTO quality_issue_raw_objects(dataset_id,issue_index,raw_object_id,position) VALUES (?1,?2,?3,?4)",
        )
        .map_err(sql_error)?;
    for (index, issue) in snapshot.manifest.quality_issues.iter().enumerate() {
        let index_sql = usize_to_i64(index)?;
        insert_issue
            .execute(params![
                snapshot.manifest.id.as_str(),
                index_sql,
                enum_text(&issue.kind)?,
                enum_text(&issue.severity)?,
                issue.market.code(),
                timestamp_ms(issue.start),
                timestamp_ms(issue.end),
                u64_to_i64(issue.count)?,
                issue.detail,
                serde_json::to_string(issue).map_err(json_error)?
            ])
            .map_err(sql_error)?;
        for (position, raw) in issue.raw_object_ids.iter().enumerate() {
            insert_issue_raw
                .execute(params![
                    snapshot.manifest.id.as_str(),
                    index_sql,
                    raw.as_str(),
                    usize_to_i64(position)?
                ])
                .map_err(sql_error)?;
        }
    }
    Ok(())
}
