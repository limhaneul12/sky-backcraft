//! Raw-object publication root: durable same-filesystem publication of bounded
//! source bytes, verified reads, and the `raw_objects` catalog rows.

use super::super::capacity::RootCapacity;
use super::super::codec::{enum_text, io_error, json_error, sql_error, timestamp_ms, u64_to_i64};
use super::super::fs_guard::{
    create_directory, ensure_root, reject_symlink, reject_symlink_chain, reject_symlink_chain_with,
    sync_directory, validate_relative_path, write_synced,
};
use super::super::{BODY_FILE, MAX_RAW_OBJECT_BYTES, META_FILE, RAW_DIR, Store, TEMP_SEQUENCE};
use backcraft_contracts::{
    ContentHash, LabError, MarketDataOrigin, RawObjectId, RawObjectRef, RawWebSocketTransport,
    UtcTimestamp,
};
use flate2::{Compression, GzBuilder};
use rusqlite::{OptionalExtension, Transaction, params};
#[cfg(any(test, feature = "test-support"))]
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

#[derive(Debug)]
pub struct RawObjectInput {
    pub source_url: String,
    pub fetched_at: UtcTimestamp,
    pub persisted_at: UtcTimestamp,
    pub http_status: u16,
    pub remaining_req: Option<String>,
    pub origin: MarketDataOrigin,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub struct PublishedRaw {
    pub object: RawObjectRef,
    pub body: Vec<u8>,
}

#[derive(Debug)]
pub struct RawObjectStore {
    pub(in crate::storage) root: PathBuf,
    pub(in crate::storage) capacity: RootCapacity,
}

impl RawObjectStore {
    /// Open or create the single raw-object publication root.
    pub(in crate::storage) fn open(data_root: impl AsRef<Path>) -> Result<Self, LabError> {
        let root = data_root.as_ref().to_path_buf();
        ensure_root(&root)?;
        let raw_root = root.join(RAW_DIR);
        create_directory(&raw_root)?;
        reject_symlink(&raw_root)?;
        sync_directory(&raw_root)?;
        sync_directory(&root)?;
        Ok(Self {
            capacity: RootCapacity::new(root.clone()),
            root,
        })
    }

    /// Publish bounded source bytes by durable same-filesystem directory rename.
    fn publish(&self, input: RawObjectInput) -> Result<PublishedRaw, LabError> {
        self.publish_with_transport(input, None)
    }

    fn publish_with_transport(
        &self,
        input: RawObjectInput,
        transport: Option<RawWebSocketTransport>,
    ) -> Result<PublishedRaw, LabError> {
        if input.source_url.is_empty()
            || input.source_url.len() > 2_048
            || input
                .remaining_req
                .as_ref()
                .is_some_and(|value| value.len() > 4_096)
            || !(100..=599).contains(&input.http_status)
        {
            return Err(LabError::InvalidConfig(
                "raw response metadata exceeds bounds or has invalid HTTP status".into(),
            ));
        }
        validate_raw_input(&input, transport.as_ref())?;
        let raw_sha256 = ContentHash::of_bytes(&input.body);
        let compressed = deterministic_gzip(&input.body)?;
        let compressed_sha256 = ContentHash::of_bytes(&compressed);
        let seed = serde_json::to_string(&(
            raw_sha256.as_str(),
            compressed_sha256.as_str(),
            &input.source_url,
            input.fetched_at,
            input.http_status,
            &input.remaining_req,
            input.origin,
        ))
        .map_err(json_error)?;
        // Preserve every historical HTTP raw identity and serialized shape.
        // New socket evidence also binds the connection/message receipt metadata.
        let seed = if let Some(metadata) = &transport {
            serde_json::to_string(&(seed, metadata)).map_err(json_error)?
        } else {
            seed
        };
        let id = RawObjectId::from_seed(&seed);
        let shard = &raw_sha256.as_str()[..2];
        let relative_path = format!("{RAW_DIR}/{shard}/{id}");
        validate_relative_path(&relative_path)?;
        let parent = self.root.join(RAW_DIR).join(shard);
        create_directory(&parent)?;
        reject_symlink(&parent)?;
        sync_directory(&self.root.join(RAW_DIR))?;
        let destination = self.root.join(&relative_path);
        let object = RawObjectRef {
            id,
            relative_path,
            source_url: input.source_url,
            fetched_at: input.fetched_at,
            persisted_at: input.persisted_at,
            http_status: input.http_status,
            remaining_req: input.remaining_req,
            raw_sha256,
            compressed_sha256,
            raw_bytes: input.body.len() as u64,
            compressed_bytes: compressed.len() as u64,
            origin: input.origin,
            transport,
        };

        if destination.exists() {
            let stored: RawObjectRef = serde_json::from_slice(
                &fs::read(destination.join(META_FILE))
                    .map_err(io_error("read existing raw metadata"))?,
            )
            .map_err(json_error)?;
            self.verify(&stored)?;
            return Ok(PublishedRaw {
                object: stored,
                body: input.body,
            });
        }
        let metadata = serde_json::to_vec_pretty(&object).map_err(json_error)?;
        let additional =
            u64::try_from(compressed.len().saturating_add(metadata.len())).map_err(|_| {
                LabError::ResourceLimit("raw publication size exceeds platform capacity".into())
            })?;
        self.capacity.admit(additional)?;

        let temporary = parent.join(format!(
            ".tmp-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&temporary).map_err(io_error("create raw temporary directory"))?;
        let publication = (|| {
            write_synced(&temporary.join(BODY_FILE), &compressed)?;
            write_synced(&temporary.join(META_FILE), &metadata)?;
            sync_directory(&temporary)?;
            fs::rename(&temporary, &destination).map_err(io_error("publish raw object"))?;
            sync_directory(&parent)
        })();
        if publication.is_err() && temporary.exists() {
            let _ignored = fs::remove_dir_all(&temporary);
        }
        publication?;
        self.capacity.record_raw_publication(additional);
        Ok(PublishedRaw {
            object,
            body: input.body,
        })
    }

    pub(in crate::storage) fn verify(&self, object: &RawObjectRef) -> Result<(), LabError> {
        self.read_verified(object)?;
        Ok(())
    }

    /// Inspect one already path-validated input without treating absence as a storage fault.
    /// # Errors
    /// Reports missing inputs as invalid configuration, unsafe symlinks as corrupt data, and
    /// other filesystem failures as storage errors.
    pub(in crate::storage) fn inspect_job_input_path(
        &self,
        path: &Path,
        label: &str,
    ) -> Result<fs::Metadata, LabError> {
        if !path.starts_with(&self.root) {
            return Err(LabError::InvalidConfig(
                "job input path escapes the store root".into(),
            ));
        }
        reject_symlink_chain_with(&self.root, path, |error| job_input_io_error(label, error))?;
        let metadata =
            fs::symlink_metadata(path).map_err(|error| job_input_io_error(label, error))?;
        if metadata.file_type().is_symlink() {
            return Err(LabError::DataCorrupt(format!("{label} is a symlink")));
        }
        Ok(metadata)
    }

    /// Read raw bytes only after path, length, compressed hash, and raw hash verification.
    ///
    /// # Errors
    /// Returns an error for unsafe paths, missing/corrupt content, or invalid metadata.
    pub fn read_verified(&self, object: &RawObjectRef) -> Result<Vec<u8>, LabError> {
        if let Some(metadata) = &object.transport {
            validate_websocket_raw_metadata(
                &object.source_url,
                object.http_status,
                object.fetched_at,
                metadata,
            )
            .map_err(|_| LabError::DataCorrupt("invalid WebSocket raw provenance".into()))?;
        }
        validate_object_path(object)?;
        let directory = self.root.join(&object.relative_path);
        reject_symlink_chain(&self.root, &directory)?;
        let metadata = fs::symlink_metadata(&directory).map_err(io_error("inspect raw object"))?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(LabError::DataCorrupt(format!(
                "raw object {} is not a regular directory",
                object.id
            )));
        }
        reject_symlink(&directory.join(BODY_FILE))?;
        reject_symlink(&directory.join(META_FILE))?;
        let compressed = fs::read(directory.join(BODY_FILE)).map_err(io_error("read raw body"))?;
        if compressed.len() as u64 != object.compressed_bytes
            || ContentHash::of_bytes(&compressed) != object.compressed_sha256
        {
            return Err(LabError::DataCorrupt(format!(
                "compressed raw object hash mismatch: {}",
                object.id
            )));
        }
        let body = bounded_gunzip(&compressed, object.raw_bytes)?;
        if ContentHash::of_bytes(&body) != object.raw_sha256 {
            return Err(LabError::DataCorrupt(format!(
                "uncompressed raw object hash mismatch: {}",
                object.id
            )));
        }
        let stored: RawObjectRef = serde_json::from_slice(
            &fs::read(directory.join(META_FILE)).map_err(io_error("read raw metadata"))?,
        )
        .map_err(json_error)?;
        if &stored != object {
            return Err(LabError::DataCorrupt(format!(
                "raw object metadata mismatch: {}",
                object.id
            )));
        }
        Ok(body)
    }
}

impl Store {
    /// Persist one bounded raw response before any database reference is created.
    ///
    /// # Errors
    /// Returns an error for capacity, path, compression, or durable publication failure.
    pub fn publish_raw(&self, input: RawObjectInput) -> Result<PublishedRaw, LabError> {
        self.raw.publish(input)
    }

    /// Publish an actual socket message before cataloging or financial decisions.
    /// The caller supplies the observed successful upgrade status in `input`.
    /// # Errors
    /// Rejects secret-bearing URLs, invalid receipt coordinates or unsafe storage.
    pub fn publish_websocket_raw(
        &self,
        input: RawObjectInput,
        transport: RawWebSocketTransport,
    ) -> Result<PublishedRaw, LabError> {
        self.raw.publish_with_transport(input, Some(transport))
    }

    #[must_use]
    pub fn raw_objects(&self) -> &RawObjectStore {
        &self.raw
    }

    /// Catalog a previously published and verified raw object without a collection page.
    ///
    /// # Errors
    /// Rejects missing/corrupt evidence, immutable identity conflicts, or SQLite failure.
    pub fn catalog_raw(&mut self, object: &RawObjectRef) -> Result<(), LabError> {
        self.raw.verify(object)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        insert_raw(&transaction, object)?;
        transaction.commit().map_err(sql_error)
    }

    /// List published raw directories that have no database reference. Never deletes them.
    /// Test-visible diagnostic; production cleanup goes through hard delete.
    ///
    /// # Errors
    /// Returns an error for unsafe filesystem entries or failed filesystem/SQLite reads.
    #[cfg(any(test, feature = "test-support"))]
    pub fn scan_orphans(&self) -> Result<Vec<String>, LabError> {
        let mut known = BTreeSet::new();
        let mut statement = self
            .connection
            .prepare("SELECT relative_path FROM raw_objects")
            .map_err(sql_error)?;
        for row in statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
        {
            known.insert(row.map_err(sql_error)?);
        }
        let mut found = Vec::new();
        let raw_root = self.raw.root.join(RAW_DIR);
        for shard in read_directories(&raw_root)? {
            for object in read_directories(&shard)? {
                let relative = object
                    .strip_prefix(&self.raw.root)
                    .map_err(|error| LabError::Internal(format!("orphan path: {error}")))?
                    .to_string_lossy()
                    .replace('\\', "/");
                if !known.contains(&relative) {
                    found.push(relative);
                }
            }
        }
        found.sort();
        Ok(found)
    }
}
pub(in crate::storage) fn insert_raw(
    transaction: &Transaction<'_>,
    object: &RawObjectRef,
) -> Result<(), LabError> {
    insert_raw_batch(transaction, std::slice::from_ref(object))
}

pub(super) fn insert_raw_batch(
    transaction: &Transaction<'_>,
    objects: &[RawObjectRef],
) -> Result<(), LabError> {
    if objects.is_empty() {
        return Ok(());
    }
    let mut select_raw = transaction
        .prepare("SELECT object_json FROM raw_objects WHERE id=?1")
        .map_err(sql_error)?;
    let mut insert_raw_stmt: Option<rusqlite::Statement<'_>> = None;
    for object in objects {
        let json = serde_json::to_string(object).map_err(json_error)?;
        let existing: Option<String> = select_raw
            .query_row([object.id.as_str()], |row| row.get(0))
            .optional()
            .map_err(sql_error)?;
        if let Some(existing) = existing {
            if existing == json {
                continue;
            }
            return Err(LabError::Conflict(
                "raw object id already has different metadata".into(),
            ));
        }
        let stmt = if let Some(stmt) = insert_raw_stmt.as_mut() {
            stmt
        } else {
            insert_raw_stmt.insert(
                transaction
                    .prepare(
                        "INSERT INTO raw_objects(id,relative_path,source_url,fetched_at_ms,persisted_at_ms,http_status,remaining_req,raw_sha256,compressed_sha256,raw_bytes,compressed_bytes,origin,object_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                    )
                    .map_err(sql_error)?,
            )
        };
        stmt.execute(params![
            object.id.as_str(),
            object.relative_path,
            object.source_url,
            timestamp_ms(object.fetched_at),
            timestamp_ms(object.persisted_at),
            object.http_status,
            object.remaining_req,
            object.raw_sha256.as_str(),
            object.compressed_sha256.as_str(),
            u64_to_i64(object.raw_bytes)?,
            u64_to_i64(object.compressed_bytes)?,
            enum_text(&object.origin)?,
            json
        ])
        .map_err(sql_error)?;
    }
    Ok(())
}

fn deterministic_gzip(body: &[u8]) -> Result<Vec<u8>, LabError> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), Compression::default());
    encoder
        .write_all(body)
        .map_err(io_error("compress raw body"))?;
    encoder.finish().map_err(io_error("finish raw compression"))
}

fn bounded_gunzip(compressed: &[u8], expected: u64) -> Result<Vec<u8>, LabError> {
    if expected > MAX_RAW_OBJECT_BYTES as u64 {
        return Err(LabError::DataCorrupt(
            "raw object declares oversized body".into(),
        ));
    }
    let cursor = std::io::Cursor::new(compressed);
    let mut decoder = flate2::bufread::GzDecoder::new(cursor);
    let capacity = usize::try_from(expected)
        .map_err(|_| LabError::DataCorrupt("raw object size exceeds platform capacity".into()))?;
    let mut body = Vec::with_capacity(capacity);
    {
        decoder
            .by_ref()
            .take(MAX_RAW_OBJECT_BYTES as u64 + 1)
            .read_to_end(&mut body)
            .map_err(io_error("decompress raw body"))?;
    }
    let consumed = decoder.into_inner().position();
    if consumed != compressed.len() as u64 {
        return Err(LabError::DataCorrupt(
            "raw object contains trailing or concatenated gzip data".into(),
        ));
    }
    if body.len() as u64 != expected {
        return Err(LabError::DataCorrupt(
            "raw object uncompressed length mismatch".into(),
        ));
    }
    Ok(body)
}

fn job_input_io_error(label: &str, error: std::io::Error) -> LabError {
    match error.kind() {
        std::io::ErrorKind::NotFound => LabError::InvalidConfig(format!("{label} is missing")),
        std::io::ErrorKind::NotADirectory => {
            LabError::DataCorrupt(format!("{label} has a non-directory parent"))
        }
        _ => io_error("inspect job input")(error),
    }
}

pub(in crate::storage) fn validate_object_path(object: &RawObjectRef) -> Result<(), LabError> {
    validate_relative_path(&object.relative_path)?;
    let expected = format!(
        "{RAW_DIR}/{}/{}",
        &object.raw_sha256.as_str()[..2],
        object.id
    );
    if object.relative_path != expected {
        return Err(LabError::DataCorrupt(
            "raw object relative path does not match identity".into(),
        ));
    }
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::storage) fn read_directories(path: &Path) -> Result<Vec<PathBuf>, LabError> {
    let mut result = Vec::new();
    for entry in fs::read_dir(path).map_err(io_error("scan raw directories"))? {
        let entry = entry.map_err(io_error("scan raw directory entry"))?;
        let kind = entry
            .file_type()
            .map_err(io_error("inspect raw directory entry"))?;
        if kind.is_symlink() {
            return Err(LabError::DataCorrupt("symlink inside raw store".into()));
        }
        if kind.is_dir() {
            result.push(entry.path());
        }
    }
    Ok(result)
}

fn validate_raw_input(
    input: &RawObjectInput,
    transport: Option<&RawWebSocketTransport>,
) -> Result<(), LabError> {
    if input.body.len() > MAX_RAW_OBJECT_BYTES {
        return Err(LabError::ResourceLimit(format!(
            "raw response is {} bytes; limit is {MAX_RAW_OBJECT_BYTES}",
            input.body.len()
        )));
    }
    if let Some(metadata) = transport {
        validate_websocket_raw_metadata(
            &input.source_url,
            input.http_status,
            input.fetched_at,
            metadata,
        )?;
    } else if url::Url::parse(&input.source_url)
        .is_ok_and(|url| matches!(url.scheme(), "wss" | "ws"))
    {
        return Err(LabError::InvalidConfig(
            "WebSocket evidence requires explicit transport provenance".into(),
        ));
    }
    Ok(())
}

fn validate_websocket_raw_metadata(
    source_url: &str,
    handshake_status: u16,
    fetched_at: UtcTimestamp,
    transport: &RawWebSocketTransport,
) -> Result<(), LabError> {
    let url = url::Url::parse(source_url)
        .map_err(|_| LabError::InvalidConfig("invalid WebSocket evidence URL".into()))?;
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if !(url.scheme() == "wss" || (url.scheme() == "ws" && loopback))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || handshake_status != 101
        || transport.connection_epoch == 0
        || transport.message_sequence == 0
        || transport.received_at != fetched_at
    {
        return Err(LabError::InvalidConfig(
            "invalid WebSocket evidence transport metadata".into(),
        ));
    }
    Ok(())
}
