//! Collection requests and pages: request registration, raw-response links
//! under the per-request byte budget, slim page commits and rebuilds, and
//! reuse of stored completed observations.

use super::super::codec::{enum_text, json_error, sql_error, timestamp_ms, usize_to_i64};
use super::super::{MAX_COLLECTION_BYTES, MAX_PAGE_OBSERVATIONS, Store};
use super::observation::{insert_observations, validate_observation_identity};
use super::raw_object::insert_raw;
use backcraft_contracts::{
    CandleObservation, CollectRequest, CollectionPage, ContentHash, LabError, MAX_COLLECTION_CALLS,
    MarketId, RawObjectRef, RequestId, UtcTimestamp, normalized_request_digest,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use std::collections::BTreeMap;

/// Storage format marker for slim collection page rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredPageFormat {
    SlimV1,
}

/// New-format persisted collection page: cursor, order, raw link and version
/// only. Candle bodies live once in `candle_observations` and are restored
/// through `collection_page_members`; legacy rows keep their full-body JSON.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::storage) struct SlimCollectionPage {
    format: StoredPageFormat,
    request_id: RequestId,
    market: MarketId,
    requested_to: UtcTimestamp,
    next_to: Option<UtcTimestamp>,
    raw_object: RawObjectRef,
    page_index: u32,
    observation_count: u32,
}

impl SlimCollectionPage {
    pub(in crate::storage) fn from_collection_page(
        page: &CollectionPage,
    ) -> Result<Self, LabError> {
        Ok(Self {
            format: StoredPageFormat::SlimV1,
            request_id: page.request_id.clone(),
            market: page.market.clone(),
            requested_to: page.requested_to,
            next_to: page.next_to,
            raw_object: page.raw_object.clone(),
            page_index: page.page_index,
            observation_count: u32::try_from(page.observations.len())
                .map_err(|_| LabError::ResourceLimit("page observation count overflow".into()))?,
        })
    }
}

impl Store {
    /// Catalog every fetched response against its collection request.
    ///
    /// This includes responses rejected before parsing or page commitment, so
    /// retry/error traffic consumes the same durable 64 MiB request budget.
    ///
    /// # Errors
    /// Rejects unknown requests, corrupt evidence, budget excess, conflicts, or SQLite failure.
    pub fn catalog_collection_raw(
        &mut self,
        request_id: &RequestId,
        object: &RawObjectRef,
    ) -> Result<(), LabError> {
        self.raw.verify(object)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let request_exists = transaction
            .query_row(
                "SELECT 1 FROM collections WHERE request_id=?1",
                [request_id.as_str()],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?;
        if request_exists.is_none() {
            return Err(LabError::InvalidConfig(
                "collection request must be registered before cataloging raw responses".into(),
            ));
        }
        insert_raw(&transaction, object)?;
        link_collection_raw(&transaction, request_id, object)?;
        transaction.commit().map_err(sql_error)
    }

    /// Load all fetched raw responses for one collection in durable link order.
    ///
    /// # Errors
    /// Returns an error for corrupt metadata/evidence or SQLite failure.
    pub fn load_collection_raw_objects(
        &self,
        request_id: &RequestId,
    ) -> Result<Vec<RawObjectRef>, LabError> {
        let mut statement = self.connection.prepare(
            "SELECT r.object_json FROM collection_raw_objects c JOIN raw_objects r ON r.id=c.raw_object_id WHERE c.request_id=?1 ORDER BY c.linked_index",
        ).map_err(sql_error)?;
        let rows = statement
            .query_map([request_id.as_str()], |row| row.get::<_, String>(0))
            .map_err(sql_error)?;
        let mut objects = Vec::new();
        for row in rows {
            let object: RawObjectRef =
                serde_json::from_str(&row.map_err(sql_error)?).map_err(json_error)?;
            self.raw.verify(&object)?;
            objects.push(object);
        }
        Ok(objects)
    }

    /// Total uncompressed bytes linked to one collection request.
    ///
    /// # Errors
    /// Returns an error for negative/corrupt stored sizes or SQLite failure.
    pub fn collection_raw_bytes(&self, request_id: &RequestId) -> Result<u64, LabError> {
        query_collection_raw_bytes(&self.connection, request_id)
    }

    /// Register a normalized collection request before any page is committed.
    ///
    /// # Errors
    /// Rejects a reused request id whose normalized input differs, or a SQLite failure.
    pub fn begin_collection(&mut self, request: &CollectRequest) -> Result<ContentHash, LabError> {
        let digest = normalized_request_digest(request)?;
        if let Some(existing) = self
            .connection
            .query_row(
                "SELECT normalized_request_digest FROM collections WHERE request_id=?1",
                [request.request_id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?
        {
            return if existing == digest.as_str() {
                Ok(digest)
            } else {
                Err(LabError::Conflict(
                    "request id already names different normalized collection input".into(),
                ))
            };
        }
        let request_json = serde_json::to_string(request).map_err(json_error)?;
        self.connection.execute(
            "INSERT INTO collections(request_id,normalized_request_digest,request_json) VALUES (?1,?2,?3)",
            params![request.request_id.as_str(), digest.as_str(), request_json],
        ).map_err(sql_error)?;
        Ok(digest)
    }

    /// Commit one published raw reference, normalized rows, and resume cursor atomically.
    ///
    /// The candle bodies live once in `candle_observations`; the page row stores
    /// only the slim `slim_v1` header (cursor, order, raw link, version), and
    /// readers rebuild bodies through `collection_page_members`. Legacy
    /// full-body rows written by older builds stay readable as stored.
    ///
    /// # Errors
    /// Rejects unregistered/conflicting input, corrupt raw evidence, limits, or SQLite failure.
    pub fn commit_page(&mut self, page: &CollectionPage) -> Result<(), LabError> {
        let registered = self
            .connection
            .query_row(
                "SELECT request_json FROM collections WHERE request_id=?1",
                [page.request_id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?;
        let Some(registered) = registered else {
            return Err(LabError::InvalidConfig(
                "collection request must be registered before committing pages".into(),
            ));
        };
        let request: CollectRequest = serde_json::from_str(&registered).map_err(json_error)?;
        if !request.markets.contains(&page.market) {
            return Err(LabError::Conflict(
                "collection page market is absent from its registered request".into(),
            ));
        }
        if page.page_index >= MAX_COLLECTION_CALLS {
            return Err(LabError::ResourceLimit(format!(
                "collection page index exceeds {MAX_COLLECTION_CALLS} call limit"
            )));
        }
        if page.observations.len() > MAX_PAGE_OBSERVATIONS {
            return Err(LabError::ResourceLimit(format!(
                "collection page exceeds {MAX_PAGE_OBSERVATIONS} observations"
            )));
        }
        for observation in &page.observations {
            if observation.candle.market != page.market.code()
                || !observation
                    .raw_object_ids
                    .iter()
                    .any(|id| id == &page.raw_object.id)
            {
                return Err(LabError::Conflict(
                    "collection page observation market/raw provenance mismatch".into(),
                ));
            }
        }
        self.raw.verify(&page.raw_object)?;
        let stored_json = serde_json::to_string(&SlimCollectionPage::from_collection_page(page)?)
            .map_err(json_error)?;
        let page_digest = ContentHash::of_bytes(stored_json.as_bytes());
        if let Some(existing) = self.connection.query_row(
            "SELECT page_digest FROM collection_pages WHERE request_id=?1 AND market=?2 AND page_index=?3",
            params![page.request_id.as_str(), page.market.code(), page.page_index],
            |row| row.get::<_, String>(0),
        ).optional().map_err(sql_error)? {
            return if existing == page_digest.as_str() { Ok(()) } else {
                Err(LabError::Conflict("collection page identity already has different content".into()))
            };
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        insert_raw(&transaction, &page.raw_object)?;
        link_collection_raw(&transaction, &page.request_id, &page.raw_object)?;
        insert_observations(&transaction, &page.observations)?;
        transaction.execute(
            "INSERT INTO collection_pages(request_id,market,page_index,requested_to_ms,next_to_ms,raw_object_id,page_digest,page_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![page.request_id.as_str(), page.market.code(), page.page_index, timestamp_ms(page.requested_to), page.next_to.map(timestamp_ms), page.raw_object.id.as_str(), page_digest.as_str(), stored_json],
        ).map_err(sql_error)?;
        if !page.observations.is_empty() {
            let mut insert_member = transaction
                .prepare(
                    "INSERT INTO collection_page_members(request_id,market,page_index,observation_id,position) VALUES (?1,?2,?3,?4,?5)",
                )
                .map_err(sql_error)?;
            for (position, observation) in page.observations.iter().enumerate() {
                insert_member
                    .execute(params![
                        page.request_id.as_str(),
                        page.market.code(),
                        page.page_index,
                        observation.id.as_str(),
                        usize_to_i64(position)?
                    ])
                    .map_err(sql_error)?;
            }
        }
        transaction.commit().map_err(sql_error)
    }

    /// Read committed pages in page-index order to rebuild collection state after restart.
    ///
    /// Slim `slim_v1` pages rebuild their candle bodies through one batched
    /// members join; legacy full-body rows are read exactly as stored.
    ///
    /// # Errors
    /// Returns an error for corrupt/oversized persisted pages, raw evidence, or SQLite failure.
    pub fn load_collection_pages(
        &self,
        request: &RequestId,
        market: &MarketId,
    ) -> Result<Vec<CollectionPage>, LabError> {
        #[derive(Deserialize)]
        struct StoredPageFormatProbe {
            #[serde(default)]
            format: Option<String>,
        }
        let mut statement = self.connection.prepare(
            "SELECT page_index,page_json FROM collection_pages WHERE request_id=?1 AND market=?2 ORDER BY page_index LIMIT ?3",
        ).map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![
                    request.as_str(),
                    market.code(),
                    i64::from(MAX_COLLECTION_CALLS) + 1
                ],
                |row| Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(sql_error)?;
        let mut pages = Vec::new();
        let mut slim_pages = Vec::new();
        for row in rows {
            let (page_index, page_json) = row.map_err(sql_error)?;
            let probe: StoredPageFormatProbe =
                serde_json::from_str(&page_json).map_err(json_error)?;
            if probe.format.as_deref() == Some("slim_v1") {
                let slim: SlimCollectionPage =
                    serde_json::from_str(&page_json).map_err(json_error)?;
                if page_index != slim.page_index {
                    return Err(LabError::DataCorrupt(
                        "slim collection page index disagrees with its row".into(),
                    ));
                }
                self.raw.verify(&slim.raw_object)?;
                slim_pages.push((page_index, slim));
            } else {
                let page: CollectionPage = serde_json::from_str(&page_json).map_err(json_error)?;
                if page.page_index != page_index {
                    return Err(LabError::DataCorrupt(
                        "collection page index disagrees with its row".into(),
                    ));
                }
                self.raw.verify(&page.raw_object)?;
                for observation in &page.observations {
                    validate_observation_identity(observation)?;
                }
                pages.push(page);
            }
        }
        drop(statement);
        if !slim_pages.is_empty() {
            pages.extend(self.rebuild_slim_pages(request, market, &slim_pages)?);
        }
        pages.sort_by_key(|page| page.page_index);
        let page_limit = usize::try_from(MAX_COLLECTION_CALLS)
            .map_err(|_| LabError::ResourceLimit("page limit exceeds platform capacity".into()))?;
        if pages.len() > page_limit {
            return Err(LabError::DataCorrupt(
                "stored collection exceeds page limit".into(),
            ));
        }
        Ok(pages)
    }

    /// Rebuild slim pages' candle bodies with one batched members join.
    ///
    /// Page-time provenance is preserved: every observation committed to a page
    /// carried exactly that page's raw object, so reconstruction re-pins each
    /// body to the header's raw reference instead of reading the global
    /// observation projection, which later duplicate commits may have extended.
    fn rebuild_slim_pages(
        &self,
        request: &RequestId,
        market: &MarketId,
        slim_pages: &[(u32, SlimCollectionPage)],
    ) -> Result<Vec<CollectionPage>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT pm.page_index, o.observation_json \
             FROM collection_page_members pm \
             JOIN candle_observations o ON o.id=pm.observation_id \
             WHERE pm.request_id=?1 AND pm.market=?2 \
             ORDER BY pm.page_index, pm.position",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map(params![request.as_str(), market.code()], |row| {
                Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let slim_raw_objects: BTreeMap<u32, &RawObjectRef> = slim_pages
            .iter()
            .map(|(index, slim)| (*index, &slim.raw_object))
            .collect();
        let mut bodies: BTreeMap<u32, Vec<CandleObservation>> = BTreeMap::new();
        for (page_index, observation_json) in rows {
            let Some(raw_object) = slim_raw_objects.get(&page_index) else {
                continue;
            };
            let mut observation: CandleObservation =
                serde_json::from_str(&observation_json).map_err(json_error)?;
            observation.raw_object_ids = vec![raw_object.id.clone()];
            observation.constituent_ids = Vec::new();
            validate_observation_identity(&observation)?;
            bodies.entry(page_index).or_default().push(observation);
        }
        slim_pages
            .iter()
            .map(|(index, slim)| {
                let observations = bodies.remove(index).unwrap_or_default();
                if u32::try_from(observations.len())
                    .map_err(|_| LabError::ResourceLimit("slim page body count overflow".into()))?
                    != slim.observation_count
                {
                    return Err(LabError::DataCorrupt(format!(
                        "slim collection page {index} stored {} bodies but its header declares {}",
                        observations.len(),
                        slim.observation_count
                    )));
                }
                Ok(CollectionPage {
                    request_id: slim.request_id.clone(),
                    market: slim.market.clone(),
                    requested_to: slim.requested_to,
                    next_to: slim.next_to,
                    raw_object: slim.raw_object.clone(),
                    observations,
                    page_index: slim.page_index,
                })
            })
            .collect()
    }

    /// Load stored completed observations eligible for incremental reuse.
    ///
    /// Returns every previously stored completed observation for the markets and
    /// interval inside the half-open range, with its durable raw provenance, so a
    /// new collection request can reuse overlapping data instead of refetching.
    ///
    /// # Errors
    /// Returns an error for corrupt stored identities or SQLite failure.
    pub fn load_reusable_observations(
        &self,
        markets: &[MarketId],
        interval: backcraft_contracts::CandleInterval,
        start: UtcTimestamp,
        end: UtcTimestamp,
    ) -> Result<Vec<CandleObservation>, LabError> {
        if markets.is_empty() {
            return Ok(Vec::new());
        }
        let codes: Vec<String> = markets.iter().map(MarketId::code).collect();
        let mut statement = self
            .connection
            .prepare(
                "SELECT observation_json FROM candle_observations \
             WHERE market IN (SELECT value FROM json_each(?1)) AND interval=?2 AND completed=1 \
             AND open_time_ms>=?3 AND open_time_ms<?4 \
             ORDER BY market, open_time_ms, id",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![
                    serde_json::to_string(&codes).map_err(json_error)?,
                    enum_text(&interval)?,
                    timestamp_ms(start),
                    timestamp_ms(end)
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql_error)?;
        let mut observations = Vec::new();
        for row in rows {
            let observation: CandleObservation =
                serde_json::from_str(&row.map_err(sql_error)?).map_err(json_error)?;
            validate_observation_identity(&observation)?;
            observations.push(observation);
        }
        Ok(observations)
    }

    /// Load the raw-object provenance rows referenced by reusable observations.
    ///
    /// # Errors
    /// Returns an error for corrupt metadata or SQLite failure.
    pub fn load_reusable_raw_objects(
        &self,
        markets: &[MarketId],
        interval: backcraft_contracts::CandleInterval,
        start: UtcTimestamp,
        end: UtcTimestamp,
    ) -> Result<Vec<RawObjectRef>, LabError> {
        if markets.is_empty() {
            return Ok(Vec::new());
        }
        let codes: Vec<String> = markets.iter().map(MarketId::code).collect();
        let mut statement = self.connection.prepare(
            "SELECT DISTINCT r.object_json FROM observation_raw_objects o \
             JOIN candle_observations c ON c.id=o.observation_id \
             JOIN raw_objects r ON r.id=o.raw_object_id \
             WHERE c.market IN (SELECT value FROM json_each(?1)) AND c.interval=?2 AND c.completed=1 \
             AND c.open_time_ms>=?3 AND c.open_time_ms<?4",
        ).map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![
                    serde_json::to_string(&codes).map_err(json_error)?,
                    enum_text(&interval)?,
                    timestamp_ms(start),
                    timestamp_ms(end)
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql_error)?;
        let mut objects = Vec::new();
        for row in rows {
            let object: RawObjectRef =
                serde_json::from_str(&row.map_err(sql_error)?).map_err(json_error)?;
            objects.push(object);
        }
        Ok(objects)
    }
}
fn link_collection_raw(
    transaction: &Transaction<'_>,
    request_id: &RequestId,
    object: &RawObjectRef,
) -> Result<(), LabError> {
    let existing = transaction
        .query_row(
            "SELECT 1 FROM collection_raw_objects WHERE request_id=?1 AND raw_object_id=?2",
            params![request_id.as_str(), object.id.as_str()],
            |_| Ok(()),
        )
        .optional()
        .map_err(sql_error)?;
    if existing.is_some() {
        return Ok(());
    }
    let used = query_collection_raw_bytes(transaction, request_id)?;
    if used.saturating_add(object.raw_bytes) > MAX_COLLECTION_BYTES {
        return Err(LabError::ResourceLimit(format!(
            "collection raw bytes exceed {MAX_COLLECTION_BYTES}"
        )));
    }
    let next: i64 = transaction
        .query_row(
            "SELECT COALESCE(MAX(linked_index),-1)+1 FROM collection_raw_objects WHERE request_id=?1",
            [request_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    transaction
        .execute(
            "INSERT INTO collection_raw_objects(request_id,raw_object_id,linked_index) VALUES (?1,?2,?3)",
            params![request_id.as_str(), object.id.as_str(), next],
        )
        .map_err(sql_error)?;
    Ok(())
}

fn query_collection_raw_bytes(
    connection: &rusqlite::Connection,
    request_id: &RequestId,
) -> Result<u64, LabError> {
    let used: i64 = connection
        .query_row(
            "SELECT COALESCE(SUM(r.raw_bytes),0) FROM collection_raw_objects c JOIN raw_objects r ON r.id=c.raw_object_id WHERE c.request_id=?1",
            [request_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    u64::try_from(used).map_err(|_| LabError::DataCorrupt("negative collection byte usage".into()))
}
