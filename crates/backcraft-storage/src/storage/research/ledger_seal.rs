//! Run ledger sealing: verified run ledgers move from SQLite rows into
//! content-addressed gzip NDJSON chunk files, and the detail rows compact.
//!
//! Lifecycle per run: `DETAIL` (SQLite rows are the only copy) -> `SEALED`
//! (chunk files published and catalogued, detail rows still present) ->
//! `COMPACTED` (detail rows removed; chunk files are the only copy). Readers
//! fall back to chunk files whenever detail rows are absent, so queries,
//! export, replay, accounting verification and hard delete keep working.
//!
//! Chunk files are immutable and content-addressed by the SHA-256 of their
//! compressed bytes, mirroring the raw-object store layout.

use super::super::{
    Store, io_error, json_error, nonnegative_u64, reject_symlink_chain, sql_error, sync_directory,
    u64_to_i64, validate_relative_path,
};
use backcraft_contracts::{
    AccountMark, ContentHash, EpisodeRecord, FillRecord, LabError, LedgerSection, ModelId,
    OrderRecord, RunId, SignalRecord,
};
use flate2::{Compression, GzBuilder, read::GzDecoder};
use rusqlite::{OptionalExtension, params};
use std::borrow::Cow;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};

/// Storage format identifier recorded per chunk row.
pub(crate) const LEDGER_CHUNK_FORMAT: &str = "ndjson-gzip-v1";
/// Maximum detailed ledger events per sealed chunk file.
pub(crate) const LEDGER_CHUNK_EVENTS: usize = 10_000;
const LEDGERS_DIR: &str = "ledgers";
const LEDGER_FILE_SUFFIX: &str = ".json.gz";
/// Runs whose ledger still awaits sealing or compaction: published (only
/// `publish_attempt` sets a semantic digest, so failed, cancelled and
/// interrupted attempts never match), DETAIL, or SEALED with catalogued
/// chunks. A SEALED run without chunks has an empty ledger (every model
/// blocked) and nothing to compact, so SEALED is final for it.
const RUNS_AWAITING_SEAL: &str = "semantic_digest IS NOT NULL AND (ledger_state='DETAIL' \
     OR (ledger_state='SEALED' AND EXISTS(SELECT 1 FROM run_ledger_chunks c WHERE c.run_id=runs.id)))";
/// Name prefix of a chunk file still being written.
const CHUNK_TEMP_PREFIX: &str = ".tmp-chunk-";
/// Hard upper bound per decompressed chunk (10k events, generous record size).
const MAX_CHUNK_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
/// Hard upper bound per compressed chunk file.
const MAX_CHUNK_COMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

/// Lifecycle of a run's detailed ledger payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(crate) enum RunLedgerState {
    Detail,
    Sealed,
    Compacted,
}

impl RunLedgerState {
    fn from_text(value: &str) -> Result<Self, LabError> {
        serde_json::from_value(serde_json::Value::String(value.to_owned()))
            .map_err(|error| LabError::DataCorrupt(format!("run ledger state: {error}")))
    }
}

/// Zero-DOM borrowed view of one detailed ledger line inside a sealed chunk.
///
/// Validates envelope fields and `record_json` syntax in place so callers can
/// skip unselected models/sections with zero heap allocations and deserialize
/// matching records directly into typed structs without an intermediate
/// `serde_json::Value` tree.
#[derive(Debug)]
pub(crate) struct BorrowedLedgerLine<'a> {
    pub section: LedgerSection,
    pub model_id: Cow<'a, str>,
    pub event_seq: u64,
    pub accounting_event_time_ms: i64,
    pub liquidity_source_bar_id: Option<Cow<'a, str>>,
    pub liquidity_source_close_time_ms: Option<i64>,
    pub record_json: &'a str,
}

impl<'a> BorrowedLedgerLine<'a> {
    pub(crate) fn from_line(line: &'a str) -> Result<Self, LabError> {
        let Some(fields) = try_scan_top_level_object(line)? else {
            return Err(parse_line_error_via_value(line));
        };
        let raw_kind = fields
            .kind
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks kind".into()))?;
        let kind_str = decode_json_string(raw_kind)
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks kind".into()))?;
        let section = parse_section_kind(&kind_str)?;

        let raw_model = fields
            .model
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks model".into()))?;
        let model_id = decode_json_string(raw_model)
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks model".into()))?;
        ModelId::validate_str(&model_id)?;

        let event_seq = fields
            .seq
            .and_then(|raw| serde_json::from_str::<u64>(raw).ok())
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks seq".into()))?;
        let accounting_event_time_ms = fields
            .time
            .and_then(|raw| serde_json::from_str::<i64>(raw).ok())
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks time".into()))?;
        let liquidity_source_bar_id = match fields.lsb {
            None | Some("null") => None,
            Some(raw) => Some(decode_json_string(raw).ok_or_else(|| {
                LabError::DataCorrupt("sealed chunk line has invalid lsb".into())
            })?),
        };
        let liquidity_source_close_time_ms =
            match fields.lst {
                None | Some("null") => None,
                Some(raw) => Some(serde_json::from_str::<i64>(raw).map_err(|_| {
                    LabError::DataCorrupt("sealed chunk line has invalid lst".into())
                })?),
            };
        let record_json = fields
            .record
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks record".into()))?;

        Ok(Self {
            section,
            model_id,
            event_seq,
            accounting_event_time_ms,
            liquidity_source_bar_id,
            liquidity_source_close_time_ms,
            record_json,
        })
    }

    pub(crate) fn into_owned(self) -> Result<LedgerLine, LabError> {
        Ok(LedgerLine {
            section: self.section,
            model_id: ModelId::new(self.model_id.into_owned())?,
            event_seq: self.event_seq,
            accounting_event_time_ms: self.accounting_event_time_ms,
            liquidity_source_bar_id: self.liquidity_source_bar_id.map(Cow::into_owned),
            liquidity_source_close_time_ms: self.liquidity_source_close_time_ms,
            record: serde_json::from_str(self.record_json).map_err(json_error)?,
        })
    }
}

#[derive(Default)]
struct ScannedEnvelopeFields<'a> {
    kind: Option<&'a str>,
    model: Option<&'a str>,
    seq: Option<&'a str>,
    time: Option<&'a str>,
    lsb: Option<&'a str>,
    lst: Option<&'a str>,
    record: Option<&'a str>,
}

fn parse_section_kind(kind: &str) -> Result<LedgerSection, LabError> {
    match kind {
        "SIGNAL" => Ok(LedgerSection::Signals),
        "ORDER" => Ok(LedgerSection::Orders),
        "ORDER_EVENT" => Ok(LedgerSection::OrderEvents),
        "FILL" => Ok(LedgerSection::Fills),
        "ACCOUNT_MARK" => Ok(LedgerSection::Equity),
        other => Err(LabError::DataCorrupt(format!(
            "sealed chunk line has unknown kind {other}"
        ))),
    }
}

fn decode_json_string(raw: &str) -> Option<Cow<'_, str>> {
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        let inner = &raw[1..raw.len() - 1];
        if !inner.as_bytes().contains(&b'\\') && !inner.as_bytes().iter().any(|&byte| byte < 0x20) {
            return Some(Cow::Borrowed(inner));
        }
    }
    serde_json::from_str::<String>(raw).ok().map(Cow::Owned)
}

fn skip_json_ws(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && matches!(bytes[index], b' ' | b'\t' | b'\n' | b'\r') {
        index += 1;
    }
    index
}

fn scan_json_string_token(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = index.checked_add(2)?,
            b'"' => return Some(index + 1),
            byte if byte < 0x20 => return None,
            _ => index += 1,
        }
    }
    None
}

fn scan_json_value_token(bytes: &[u8], start: usize) -> Option<(usize, usize)> {
    let first = *bytes.get(start)?;
    if first == b'"' {
        return scan_json_string_token(bytes, start).map(|end| (end, 0));
    }
    let mut index = start;
    let mut depth = 0_usize;
    let mut max_depth = 0_usize;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                index = scan_json_string_token(bytes, index)?;
                if depth == 0 {
                    return Some((index, max_depth));
                }
                continue;
            }
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    max_depth = depth;
                }
                if max_depth >= 127 {
                    return None;
                }
            }
            b'}' | b']' => {
                if depth == 0 {
                    return (index > start).then_some((index, max_depth));
                }
                depth -= 1;
                if depth == 0 {
                    return Some((index + 1, max_depth));
                }
            }
            b',' | b' ' | b'\t' | b'\n' | b'\r' if depth == 0 => {
                return (index > start).then_some((index, max_depth));
            }
            _ => {}
        }
        index += 1;
    }
    (depth == 0 && index > start).then_some((index, max_depth))
}

fn try_scan_top_level_object(line: &str) -> Result<Option<ScannedEnvelopeFields<'_>>, LabError> {
    let bytes = line.as_bytes();
    let mut index = skip_json_ws(bytes, 0);
    if bytes.get(index) != Some(&b'{') {
        return Ok(None);
    }
    index = skip_json_ws(bytes, index + 1);
    let mut fields = ScannedEnvelopeFields::default();
    if bytes.get(index) == Some(&b'}') {
        let tail = skip_json_ws(bytes, index + 1);
        return Ok((tail == bytes.len()).then_some(fields));
    }
    loop {
        let Some(key_end) = scan_json_string_token(bytes, index) else {
            return Ok(None);
        };
        let raw_key = &line[index..key_end];
        let _: serde::de::IgnoredAny = serde_json::from_str(raw_key).map_err(json_error)?;
        let Some(key) = decode_json_string(raw_key) else {
            return Ok(None);
        };
        index = skip_json_ws(bytes, key_end);
        if bytes.get(index) != Some(&b':') {
            return Ok(None);
        }
        let val_start = skip_json_ws(bytes, index + 1);
        let Some((val_end, _)) = scan_json_value_token(bytes, val_start) else {
            return Ok(None);
        };
        let raw_val = &line[val_start..val_end];
        let _: serde::de::IgnoredAny = serde_json::from_str(raw_val).map_err(json_error)?;
        match key.as_ref() {
            "kind" => fields.kind = Some(raw_val),
            "model" => fields.model = Some(raw_val),
            "seq" => fields.seq = Some(raw_val),
            "t" => fields.time = Some(raw_val),
            "lsb" => fields.lsb = Some(raw_val),
            "lst" => fields.lst = Some(raw_val),
            "r" => fields.record = Some(raw_val),
            _ => {}
        }
        index = skip_json_ws(bytes, val_end);
        match bytes.get(index) {
            Some(b',') => {
                index = skip_json_ws(bytes, index + 1);
                if bytes.get(index) != Some(&b'"') {
                    return Ok(None);
                }
            }
            Some(b'}') => {
                let tail = skip_json_ws(bytes, index + 1);
                return Ok((tail == bytes.len()).then_some(fields));
            }
            _ => return Ok(None),
        }
    }
}

fn parse_line_error_via_value(line: &str) -> LabError {
    match LedgerLine::from_line_value(line) {
        Ok(_) => LabError::Internal("unexpected borrowed ledger line fallback".into()),
        Err(error) => error,
    }
}

/// One detailed ledger record line inside a sealed chunk.
#[derive(Debug)]
pub(crate) struct LedgerLine {
    pub section: LedgerSection,
    pub model_id: ModelId,
    pub event_seq: u64,
    pub accounting_event_time_ms: i64,
    /// Denormalized fills columns cross-checked on read.
    pub liquidity_source_bar_id: Option<String>,
    pub liquidity_source_close_time_ms: Option<i64>,
    pub record: serde_json::Value,
}

/// One compressed chunk staged for publication and its catalogue row.
#[derive(Debug)]
struct PreparedChunk {
    chunk_index: u64,
    relative_path: String,
    sha256: String,
    event_seq_start: u64,
    event_seq_end: u64,
    event_count: u64,
    compressed_bytes: u64,
    uncompressed_bytes: u64,
}

const fn section_kind(section: LedgerSection) -> &'static str {
    match section {
        LedgerSection::Signals => "SIGNAL",
        LedgerSection::Orders => "ORDER",
        LedgerSection::OrderEvents => "ORDER_EVENT",
        LedgerSection::Fills => "FILL",
        LedgerSection::Equity => "ACCOUNT_MARK",
        LedgerSection::Episodes => "EPISODE",
    }
}

impl LedgerLine {
    pub(crate) fn kind(&self) -> &'static str {
        section_kind(self.section)
    }

    fn to_line(&self) -> Result<String, LabError> {
        let line = serde_json::json!({
            "kind": self.kind(),
            "model": self.model_id.as_str(),
            "seq": self.event_seq,
            "t": self.accounting_event_time_ms,
            "lsb": self.liquidity_source_bar_id,
            "lst": self.liquidity_source_close_time_ms,
            "r": self.record,
        });
        serde_json::to_string(&line).map_err(json_error)
    }

    fn from_line_value(line: &str) -> Result<Self, LabError> {
        let value: serde_json::Value = serde_json::from_str(line).map_err(json_error)?;
        let kind = value
            .get("kind")
            .and_then(|kind| kind.as_str())
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks kind".into()))?;
        let section = parse_section_kind(kind)?;
        let model = value
            .get("model")
            .and_then(|model| model.as_str())
            .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks model".into()))?;
        Ok(Self {
            section,
            model_id: ModelId::new(model)?,
            event_seq: parse_u64(value.get("seq"), "seq")?,
            accounting_event_time_ms: value
                .get("t")
                .and_then(serde_json::Value::as_i64)
                .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks time".into()))?,
            liquidity_source_bar_id: value.get("lsb").and_then(|v| v.as_str()).map(str::to_owned),
            liquidity_source_close_time_ms: value.get("lst").and_then(serde_json::Value::as_i64),
            record: value
                .get("r")
                .cloned()
                .ok_or_else(|| LabError::DataCorrupt("sealed chunk line lacks record".into()))?,
        })
    }
}

fn parse_u64(value: Option<&serde_json::Value>, label: &str) -> Result<u64, LabError> {
    value
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| LabError::DataCorrupt(format!("sealed chunk line lacks {label}")))
}

/// Counts reported by a successful sealing pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunLedgerSealStats {
    pub chunks: u64,
    pub events: u64,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
    pub already_sealed: bool,
}

fn chunk_line(
    section: LedgerSection,
    model_id: &str,
    event_seq: i64,
    time_ms: i64,
    record_json: &str,
) -> Result<LedgerLine, LabError> {
    Ok(LedgerLine {
        section,
        model_id: ModelId::new(model_id)?,
        event_seq: u64::try_from(event_seq)
            .map_err(|_| LabError::DataCorrupt("negative ledger event_seq".into()))?,
        accounting_event_time_ms: time_ms,
        liquidity_source_bar_id: None,
        liquidity_source_close_time_ms: None,
        record: serde_json::from_str(record_json).map_err(json_error)?,
    })
}

/// Detail sections sealed into chunks, in the order their lines are gathered
/// before the stable `(event_seq, model, kind)` sort.
pub(super) const SEAL_SECTIONS: [LedgerSection; 5] = [
    LedgerSection::Signals,
    LedgerSection::OrderEvents,
    LedgerSection::Fills,
    LedgerSection::Orders,
    LedgerSection::Equity,
];

/// Which rows of one detail section a read returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SectionPage {
    /// Every row of the section in one statement.
    Whole,
    /// Up to `limit` rows with `event_seq > after_seq`. Only valid for
    /// sections whose `event_seq` is unique per run, so the keyset order is
    /// exactly the whole-section order.
    After { after_seq: i64, limit: i64 },
}

/// True when `(run_id, event_seq)` is unique in the section's table, so the
/// section can be paged by `event_seq` without changing its row order.
/// Orders are keyed by order id and may share an event sequence.
pub(super) fn section_pages_by_seq(section: LedgerSection) -> bool {
    !matches!(section, LedgerSection::Orders)
}

fn section_from_clause(section: LedgerSection) -> (&'static str, &'static str, &'static str) {
    // The join mirrors QueryTable::source(): event-keyed sections take their
    // accounting time from run_events; Orders carries it denormalized.
    const EVENT_TIME: &str = "e.accounting_event_time_ms";
    match section {
        LedgerSection::Signals => (
            "signals s JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq",
            EVENT_TIME,
            "",
        ),
        LedgerSection::OrderEvents => (
            "order_events s JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq",
            EVENT_TIME,
            "",
        ),
        LedgerSection::Fills => (
            "fills s JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq",
            EVENT_TIME,
            ",s.liquidity_source_bar_id,s.liquidity_source_close_time_ms",
        ),
        LedgerSection::Orders => ("orders s", "s.accounting_event_time_ms", ""),
        LedgerSection::Equity => (
            "account_marks s JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq",
            EVENT_TIME,
            "",
        ),
        LedgerSection::Episodes => unreachable!("episodes stay in the catalog"),
    }
}

/// One detail row as stored, before its record JSON is parsed.
#[derive(Debug)]
pub(super) struct RawLedgerRow {
    model_id: String,
    event_seq: i64,
    time_ms: i64,
    record_json: String,
    liquidity_source_bar_id: Option<String>,
    liquidity_source_close_time_ms: Option<i64>,
}

impl RawLedgerRow {
    pub(super) fn event_seq(&self) -> i64 {
        self.event_seq
    }
}

/// Read one section's detail rows without parsing them. Runs on the owner.
pub(super) fn read_section_rows(
    store: &Store,
    run_id: &RunId,
    section: LedgerSection,
    page: SectionPage,
) -> Result<Vec<RawLedgerRow>, LabError> {
    let (source, time_column, extra_columns) = section_from_clause(section);
    let (filter, limit) = match page {
        SectionPage::Whole => ("", ""),
        SectionPage::After { .. } => {
            if !section_pages_by_seq(section) {
                return Err(LabError::Internal(
                    "ledger section without unique event sequence cannot be paged".into(),
                ));
            }
            (" AND s.event_seq>?2", " LIMIT ?3")
        }
    };
    let sql = format!(
        "SELECT s.model_id,s.event_seq,{time_column},s.record_json{extra_columns} \
         FROM {source} WHERE s.run_id=?1{filter} \
         ORDER BY s.event_seq,s.model_id{limit}"
    );
    let mut statement = store.connection.prepare(&sql).map_err(sql_error)?;
    let read_fill_extras = section == LedgerSection::Fills;
    let map_row = |row: &rusqlite::Row<'_>| {
        Ok(RawLedgerRow {
            model_id: row.get(0)?,
            event_seq: row.get(1)?,
            time_ms: row.get(2)?,
            record_json: row.get(3)?,
            liquidity_source_bar_id: if read_fill_extras { row.get(4)? } else { None },
            liquidity_source_close_time_ms: if read_fill_extras { row.get(5)? } else { None },
        })
    };
    let rows = match page {
        SectionPage::Whole => statement.query_map([run_id.as_str()], map_row),
        SectionPage::After { after_seq, limit } => {
            statement.query_map(params![run_id.as_str(), after_seq, limit], map_row)
        }
    }
    .map_err(sql_error)?
    .collect::<Result<Vec<_>, _>>()
    .map_err(sql_error)?;
    Ok(rows)
}

/// Count the rows a whole-section read returns.
fn count_section_rows(
    connection: &rusqlite::Connection,
    run_id: &RunId,
    section: LedgerSection,
) -> Result<u64, LabError> {
    let (source, _, _) = section_from_clause(section);
    let count: i64 = connection
        .query_row(
            &format!("SELECT COUNT(*) FROM {source} WHERE s.run_id=?1"),
            [run_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    nonnegative_u64(count, "ledger section row count")
}

fn gzip_bytes(payload: &[u8]) -> Result<Vec<u8>, LabError> {
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .operating_system(255)
        .write(Vec::new(), Compression::default());
    encoder
        .write_all(payload)
        .map_err(|error| LabError::Internal(format!("chunk gzip write: {error}")))?;
    encoder
        .finish()
        .map_err(|error| LabError::Internal(format!("chunk gzip finish: {error}")))
}

fn gunzip_bytes(bytes: &[u8]) -> Result<Vec<u8>, LabError> {
    gunzip_bytes_bounded(bytes, MAX_CHUNK_DECOMPRESSED_BYTES)
}

fn gunzip_bytes_bounded(
    bytes: &[u8],
    maximum_uncompressed_bytes: u64,
) -> Result<Vec<u8>, LabError> {
    let read_limit = maximum_uncompressed_bytes
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("sealed chunk size bound overflow".into()))?;
    let decoder = GzDecoder::new(bytes);
    let mut payload = Vec::new();
    decoder
        .take(read_limit)
        .read_to_end(&mut payload)
        .map_err(|error| LabError::DataCorrupt(format!("sealed chunk decode: {error}")))?;
    if u64::try_from(payload.len())
        .map_err(|_| LabError::ResourceLimit("sealed payload exceeds u64".into()))?
        > maximum_uncompressed_bytes
    {
        return Err(LabError::DataCorrupt(
            "sealed chunk exceeds size bound".into(),
        ));
    }
    Ok(payload)
}

fn read_bounded_chunk_bytes(reader: impl Read, maximum_bytes: u64) -> Result<Vec<u8>, LabError> {
    let read_limit = maximum_bytes
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("sealed chunk size bound overflow".into()))?;
    let mut bytes = Vec::new();
    reader
        .take(read_limit)
        .read_to_end(&mut bytes)
        .map_err(io_error("read sealed chunk"))?;
    let byte_count = u64::try_from(bytes.len())
        .map_err(|_| LabError::ResourceLimit("sealed chunk exceeds u64".into()))?;
    if byte_count > maximum_bytes {
        return Err(LabError::DataCorrupt(
            "sealed chunk exceeds size bound".into(),
        ));
    }
    Ok(bytes)
}

fn read_verified_compressed_chunk(
    root: &Path,
    relative_path: &str,
    sha256: &str,
) -> Result<Vec<u8>, LabError> {
    validate_relative_path(relative_path)?;
    let path = root.join(relative_path);
    reject_symlink_chain(root, &path)?;
    let file = fs::File::open(path).map_err(io_error("read sealed chunk"))?;
    let compressed = read_bounded_chunk_bytes(file, MAX_CHUNK_COMPRESSED_BYTES)?;
    let actual_sha = ContentHash::of_bytes(&compressed);
    if actual_sha.as_str() != sha256 {
        return Err(LabError::InputHashMismatch(
            "sealed chunk compressed hash mismatch".into(),
        ));
    }
    Ok(compressed)
}

fn line_is_nonblank(byte_count: u64, last_byte: Option<u8>) -> bool {
    byte_count > 0 && !(byte_count == 1 && last_byte == Some(b'\r'))
}

fn parse_streamed_borrowed_line(
    line: &mut Vec<u8>,
    terminated_by_newline: bool,
    visitor: &mut impl for<'a> FnMut(BorrowedLedgerLine<'a>),
) -> Result<(), LabError> {
    if terminated_by_newline && line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.is_empty() {
        return Ok(());
    }
    let text = std::str::from_utf8(line).map_err(|_| {
        LabError::DataCorrupt("sealed chunk line read: stream did not contain valid UTF-8".into())
    })?;
    visitor(BorrowedLedgerLine::from_line(text)?);
    Ok(())
}

fn visit_decompressed_chunk_borrowed(
    compressed: &[u8],
    event_count: u64,
    uncompressed_bytes: u64,
    maximum_uncompressed_bytes: u64,
    mut visitor: impl for<'a> FnMut(BorrowedLedgerLine<'a>),
) -> Result<(), LabError> {
    let read_limit = maximum_uncompressed_bytes
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("sealed chunk size bound overflow".into()))?;
    let decoder = GzDecoder::new(compressed);
    let mut reader = BufReader::with_capacity(64 * 1024, decoder.take(read_limit));
    let mut line = Vec::with_capacity(16 * 1024);
    let mut line_bytes = 0_u64;
    let mut line_last_byte = None;
    let mut decoded_bytes = 0_u64;
    let mut decoded_lines = 0_u64;
    let mut first_parse_error = None;

    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) => {
                return Err(LabError::DataCorrupt(format!(
                    "sealed chunk decode: {error}"
                )));
            }
        };
        if available.is_empty() {
            break;
        }

        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |index| index + 1);
        let content_bytes = newline.unwrap_or(consumed);
        let segment_bytes = u64::try_from(consumed)
            .map_err(|_| LabError::ResourceLimit("sealed payload exceeds u64".into()))?;
        let next_decoded_bytes = decoded_bytes.saturating_add(segment_bytes);
        if next_decoded_bytes > maximum_uncompressed_bytes {
            return Err(LabError::DataCorrupt(
                "sealed chunk exceeds size bound".into(),
            ));
        }
        if first_parse_error.is_none() {
            line.extend_from_slice(&available[..content_bytes]);
        }
        line_bytes = line_bytes.saturating_add(
            u64::try_from(content_bytes)
                .map_err(|_| LabError::ResourceLimit("sealed line exceeds u64".into()))?,
        );
        if let Some(last_byte) = available[..content_bytes].last() {
            line_last_byte = Some(*last_byte);
        }

        if newline.is_some() {
            if line_is_nonblank(line_bytes, line_last_byte) {
                decoded_lines = decoded_lines.saturating_add(1);
            }
            if first_parse_error.is_none()
                && line_bytes > 0
                && let Err(error) = parse_streamed_borrowed_line(&mut line, true, &mut visitor)
            {
                first_parse_error = Some(error);
            }
            line.clear();
            line_bytes = 0;
            line_last_byte = None;
        }

        reader.consume(consumed);
        decoded_bytes = next_decoded_bytes;
    }

    if line_bytes > 0 {
        if line_is_nonblank(line_bytes, line_last_byte) {
            decoded_lines = decoded_lines.saturating_add(1);
        }
        if first_parse_error.is_none()
            && let Err(error) = parse_streamed_borrowed_line(&mut line, false, &mut visitor)
        {
            first_parse_error = Some(error);
        }
    }

    if decoded_bytes != uncompressed_bytes {
        return Err(LabError::InputHashMismatch(
            "sealed chunk decompressed length mismatch".into(),
        ));
    }
    if decoded_lines != event_count {
        return Err(LabError::InputHashMismatch(
            "sealed chunk event count mismatch".into(),
        ));
    }
    if let Some(error) = first_parse_error {
        return Err(error);
    }
    Ok(())
}

fn publish_chunk_file(
    root: &Path,
    compressed: &[u8],
    sha256: &ContentHash,
) -> Result<PathBuf, LabError> {
    let relative_path = format!(
        "{LEDGERS_DIR}/{}/{}{LEDGER_FILE_SUFFIX}",
        &sha256.as_str()[..2],
        sha256.as_str()
    );
    validate_relative_path(&relative_path)?;
    let destination = root.join(&relative_path);
    if destination.exists() {
        // Content-addressed: identical bytes already published are a no-op.
        return Ok(PathBuf::from(relative_path));
    }
    let parent = destination
        .parent()
        .ok_or_else(|| LabError::Internal("chunk path has no parent".into()))?
        .to_path_buf();
    fs::create_dir_all(&parent).map_err(io_error("create ledger chunk directory"))?;
    reject_symlink_chain(root, &destination)?;
    let temporary = parent.join(format!(
        "{CHUNK_TEMP_PREFIX}{}-{}",
        std::process::id(),
        super::super::TEMP_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if let Err(error) = write_chunk_temp(root, &temporary, compressed) {
        let _ignored = fs::remove_file(&temporary);
        return Err(error);
    }
    fs::rename(&temporary, &destination).map_err(io_error("publish ledger chunk"))?;
    sync_directory(&parent)?;
    Ok(PathBuf::from(relative_path))
}

/// Remove `.tmp-chunk-*` files under `ledgers/*/` not modified for `min_age`.
///
/// A live seal creates, writes, fsyncs and renames its temp file within one
/// chunk publication, so a temp file untouched for `min_age` belongs to no
/// live seal. Only plain files with the temp prefix are considered; chunk
/// files and anything else are never touched. Best effort; returns the count.
pub(super) fn sweep_stale_chunk_temps(chunk_root: &Path, min_age: std::time::Duration) -> usize {
    let Ok(prefixes) = fs::read_dir(chunk_root.join(LEDGERS_DIR)) else {
        return 0;
    };
    let mut removed = 0;
    for prefix in prefixes.flatten() {
        if !prefix.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Ok(entries) = fs::read_dir(prefix.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with(CHUNK_TEMP_PREFIX)
            {
                continue;
            }
            let stale = entry.metadata().is_ok_and(|metadata| {
                metadata.is_file()
                    && metadata
                        .modified()
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age >= min_age)
            });
            if !stale {
                continue;
            }
            match fs::remove_file(entry.path()) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => tracing::warn!(
                    target: crate::storage::log_target::LEDGER_SEAL,
                    event = "stale_ledger_chunk_temp_remove_failed",
                    error = %error,
                ),
            }
        }
    }
    removed
}

/// Create, write and fsync one chunk temp file.
///
/// Hard delete removes empty `ledgers/xx` directories on the owner, which can
/// land between an off-owner seal's directory creation and its file creation.
/// On `NotFound` the directory is re-created and the create retried once.
fn write_chunk_temp(root: &Path, temporary: &Path, compressed: &[u8]) -> Result<(), LabError> {
    let parent = temporary
        .parent()
        .ok_or_else(|| LabError::Internal("chunk temp path has no parent".into()))?;
    let mut file = match fs::File::create(temporary) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(parent).map_err(io_error("create ledger chunk directory"))?;
            reject_symlink_chain(root, temporary)?;
            fs::File::create(temporary).map_err(io_error("create chunk temp"))?
        }
        Err(error) => return Err(io_error("create chunk temp")(error)),
    };
    file.write_all(compressed)
        .map_err(io_error("write chunk bytes"))?;
    file.sync_all().map_err(io_error("sync chunk bytes"))
}

/// Read and verify one published chunk file, returning its decoded payload.
fn read_verified_chunk(
    root: &Path,
    relative_path: &str,
    sha256: &str,
    event_count: u64,
    uncompressed_bytes: u64,
) -> Result<Vec<u8>, LabError> {
    let compressed = read_verified_compressed_chunk(root, relative_path, sha256)?;
    let payload = gunzip_bytes(&compressed)?;
    let payload_bytes = u64::try_from(payload.len())
        .map_err(|_| LabError::ResourceLimit("sealed payload exceeds u64".into()))?;
    if payload_bytes != uncompressed_bytes {
        return Err(LabError::InputHashMismatch(
            "sealed chunk decompressed length mismatch".into(),
        ));
    }
    let lines = payload
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.strip_suffix(b"\r").unwrap_or(line).is_empty())
        .count();
    let lines = u64::try_from(lines)
        .map_err(|_| LabError::ResourceLimit("sealed line count exceeds u64".into()))?;
    if lines != event_count {
        return Err(LabError::InputHashMismatch(
            "sealed chunk event count mismatch".into(),
        ));
    }
    Ok(payload)
}

/// Identity of a DETAIL run ledger captured before any off-owner sealing work.
///
/// A sealing commit only proceeds when the run still matches this identity:
/// the run row exists, is still DETAIL, and its committed sequence, creation
/// time and per-section row counts are unchanged. Ledger rows are append-only
/// and never updated in place, so an unchanged identity means the rows the
/// worker sealed are the rows the catalog will describe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SealSnapshot {
    last_committed_event_seq: i64,
    created_at_ms: i64,
    section_rows: [u64; SEAL_SECTIONS.len()],
}

impl SealSnapshot {
    fn read(
        connection: &rusqlite::Connection,
        run_id: &RunId,
        run_row: RunRow,
    ) -> Result<Self, LabError> {
        let mut section_rows = [0_u64; SEAL_SECTIONS.len()];
        for (rows, section) in section_rows.iter_mut().zip(SEAL_SECTIONS) {
            *rows = count_section_rows(connection, run_id, section)?;
        }
        Ok(Self {
            last_committed_event_seq: run_row.last_committed_event_seq,
            created_at_ms: run_row.created_at_ms,
            section_rows,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct RunRow {
    state: RunLedgerState,
    last_committed_event_seq: i64,
    created_at_ms: i64,
}

fn read_run_row(
    connection: &rusqlite::Connection,
    run_id: &RunId,
) -> Result<Option<RunRow>, LabError> {
    let row: Option<(String, i64, i64)> = connection
        .query_row(
            "SELECT ledger_state,last_committed_event_seq,created_at_ms FROM runs WHERE id=?1",
            [run_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(sql_error)?;
    row.map(|(state, last_committed_event_seq, created_at_ms)| {
        Ok(RunRow {
            state: RunLedgerState::from_text(&state)?,
            last_committed_event_seq,
            created_at_ms,
        })
    })
    .transpose()
}

/// First sealing step, on the owner: either the run is already sealed or it
/// is DETAIL and the identity to compare at commit is captured.
#[derive(Debug)]
pub(super) enum SealStart {
    AlreadySealed(RunLedgerSealStats),
    Detail {
        snapshot: SealSnapshot,
        chunk_root: PathBuf,
    },
}

/// Compressed, published and read-back-verified chunks awaiting catalog commit.
#[derive(Debug)]
pub(super) struct PreparedLedger {
    chunks: Vec<PreparedChunk>,
    total_events: u64,
}

/// Build, publish and verify the chunk files for one loaded DETAIL ledger.
///
/// Runs off the storage owner: it touches only the loaded rows and the chunk
/// directory. `sections` holds the rows of each entry of `SEAL_SECTIONS`, in
/// that order and in whole-section read order. `checkpoint` runs before each
/// section is parsed and before each chunk, so a stopping caller can abandon
/// the work between steps. Published files are content-addressed and
/// unreferenced until the catalog commit; each one is appended to `published`
/// as soon as it exists, also when a later step fails, so a caller whose
/// commit does not happen can discard them.
///
/// # Errors
/// Reports row-count drift against `snapshot`, corrupt rows, a ledger past
/// its committed sequence, file publication or verification failure, or the
/// checkpoint's error.
pub(super) fn build_sealed_chunks(
    chunk_root: &Path,
    snapshot: &SealSnapshot,
    sections: Vec<Vec<RawLedgerRow>>,
    checkpoint: &mut dyn FnMut() -> Result<(), LabError>,
    published: &mut Vec<String>,
) -> Result<PreparedLedger, LabError> {
    if sections.len() != SEAL_SECTIONS.len() {
        return Err(LabError::Internal(
            "ledger seal received an incomplete section set".into(),
        ));
    }
    let total_expected: usize = snapshot
        .section_rows
        .iter()
        .try_fold(0_usize, |acc, &count| {
            usize::try_from(count)
                .ok()
                .and_then(|value| acc.checked_add(value))
        })
        .ok_or_else(|| LabError::ResourceLimit("ledger row count exceeds usize".into()))?;
    let mut raw_rows = Vec::with_capacity(total_expected);
    for ((section, rows), expected_rows) in SEAL_SECTIONS
        .into_iter()
        .zip(sections)
        .zip(snapshot.section_rows)
    {
        checkpoint()?;
        let loaded_rows = u64::try_from(rows.len())
            .map_err(|_| LabError::ResourceLimit("ledger section exceeds u64".into()))?;
        if loaded_rows != expected_rows {
            return Err(LabError::Conflict(
                "run ledger changed while it was loaded for sealing".into(),
            ));
        }
        raw_rows.extend(rows.into_iter().map(|row| (section, row)));
    }
    raw_rows.sort_by(|(left_section, left), (right_section, right)| {
        (
            left.event_seq,
            left.model_id.as_str(),
            section_kind(*left_section),
        )
            .cmp(&(
                right.event_seq,
                right.model_id.as_str(),
                section_kind(*right_section),
            ))
    });
    let total_events = u64::try_from(raw_rows.len())
        .map_err(|_| LabError::ResourceLimit("sealed event count exceeds u64".into()))?;
    let expected_last = nonnegative_u64(snapshot.last_committed_event_seq, "run last sequence")?;
    if raw_rows.first().is_some_and(|(_, row)| row.event_seq < 0) {
        return Err(LabError::DataCorrupt("negative ledger event_seq".into()));
    }
    if raw_rows
        .last()
        .is_some_and(|(_, row)| u64::try_from(row.event_seq).is_ok_and(|seq| seq > expected_last))
    {
        return Err(LabError::DataCorrupt(
            "run ledger extends past its committed sequence".into(),
        ));
    }

    let mut chunks = Vec::new();
    for (chunk_index, group) in raw_rows.chunks_mut(LEDGER_CHUNK_EVENTS).enumerate() {
        checkpoint()?;
        chunks.push(seal_chunk_group(chunk_root, chunk_index, group, published)?);
    }
    Ok(PreparedLedger {
        chunks,
        total_events,
    })
}

fn seal_chunk_group(
    chunk_root: &Path,
    chunk_index: usize,
    group: &mut [(LedgerSection, RawLedgerRow)],
    published: &mut Vec<String>,
) -> Result<PreparedChunk, LabError> {
    let mut payload = Vec::new();
    let mut seq_start = u64::MAX;
    let mut seq_end = 0_u64;
    for (section, row) in group.iter_mut() {
        let raw_json = std::mem::take(&mut row.record_json);
        let mut line = chunk_line(
            *section,
            &row.model_id,
            row.event_seq,
            row.time_ms,
            &raw_json,
        )?;
        line.liquidity_source_bar_id = row.liquidity_source_bar_id.take();
        line.liquidity_source_close_time_ms = row.liquidity_source_close_time_ms;
        payload.extend_from_slice(line.to_line()?.as_bytes());
        payload.push(b'\n');
        seq_start = seq_start.min(line.event_seq);
        seq_end = seq_end.max(line.event_seq);
    }
    let compressed = gzip_bytes(&payload)?;
    let sha = ContentHash::of_bytes(&compressed);
    let relative_path = publish_chunk_file(chunk_root, &compressed, &sha)?;
    published.push(relative_path.to_string_lossy().into_owned());
    let event_count = u64::try_from(group.len())
        .map_err(|_| LabError::ResourceLimit("chunk event count exceeds u64".into()))?;
    let uncompressed_bytes = u64::try_from(payload.len())
        .map_err(|_| LabError::ResourceLimit("chunk payload exceeds u64".into()))?;
    read_verified_chunk(
        chunk_root,
        relative_path.to_string_lossy().as_ref(),
        sha.as_str(),
        event_count,
        uncompressed_bytes,
    )?;
    Ok(PreparedChunk {
        chunk_index: u64::try_from(chunk_index)
            .map_err(|_| LabError::Internal("chunk index overflow".into()))?,
        relative_path: relative_path.to_string_lossy().into_owned(),
        sha256: sha.as_str().to_owned(),
        event_seq_start: seq_start,
        event_seq_end: seq_end,
        event_count,
        compressed_bytes: u64::try_from(compressed.len())
            .map_err(|_| LabError::ResourceLimit("compressed chunk exceeds u64".into()))?,
        uncompressed_bytes,
    })
}

/// One catalogued chunk a compaction relies on, compared at commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChunkRef {
    relative_path: String,
    sha256: String,
    event_count: i64,
    uncompressed_bytes: i64,
}

fn read_chunk_refs(
    connection: &rusqlite::Connection,
    run_id: &RunId,
) -> Result<Vec<ChunkRef>, LabError> {
    connection
        .prepare(
            "SELECT relative_path,sha256,event_count,uncompressed_bytes FROM run_ledger_chunks WHERE run_id=?1 ORDER BY chunk_index",
        )
        .map_err(sql_error)?
        .query_map([run_id.as_str()], |row| {
            Ok(ChunkRef {
                relative_path: row.get(0)?,
                sha256: row.get(1)?,
                event_count: row.get(2)?,
                uncompressed_bytes: row.get(3)?,
            })
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)
}

/// First compaction step, on the owner.
#[derive(Debug)]
pub(super) enum CompactStart {
    AlreadyCompacted,
    Sealed {
        chunks: Vec<ChunkRef>,
        chunk_root: PathBuf,
    },
}

/// Verify every chunk a compaction will rely on. Runs off the storage owner.
///
/// # Errors
/// Reports missing, tampered or inconsistent chunk files, or the checkpoint's error.
pub(super) fn verify_chunk_refs(
    chunk_root: &Path,
    chunks: &[ChunkRef],
    checkpoint: &mut dyn FnMut() -> Result<(), LabError>,
) -> Result<(), LabError> {
    for chunk in chunks {
        checkpoint()?;
        read_verified_chunk(
            chunk_root,
            &chunk.relative_path,
            &chunk.sha256,
            nonnegative_u64(chunk.event_count, "sealed event count")?,
            nonnegative_u64(chunk.uncompressed_bytes, "sealed uncompressed byte count")?,
        )?;
    }
    Ok(())
}

impl Store {
    /// Seal a finalized run's detailed ledger into content-addressed chunks.
    ///
    /// Idempotent: a run already SEALED or COMPACTED reports its stats without
    /// rewriting. Any failure before the catalog commit leaves the run DETAIL
    /// with its SQLite ledger untouched. This synchronous form holds the owner
    /// for the whole seal; the job runner uses
    /// `seal_and_compact_run_ledger_off_owner`, which runs the same steps with
    /// the file work off the owner.
    ///
    /// # Errors
    /// Reports unknown runs, unverified chunk files, catalog conflicts, or SQLite failure.
    pub fn seal_run_ledger(&mut self, run_id: &RunId) -> Result<RunLedgerSealStats, LabError> {
        let (snapshot, chunk_root) = match self.ledger_seal_start(run_id)? {
            SealStart::AlreadySealed(stats) => return Ok(stats),
            SealStart::Detail {
                snapshot,
                chunk_root,
            } => (snapshot, chunk_root),
        };
        let sections = SEAL_SECTIONS
            .into_iter()
            .map(|section| read_section_rows(self, run_id, section, SectionPage::Whole))
            .collect::<Result<Vec<_>, _>>()?;
        let mut published = Vec::new();
        let sealed = build_sealed_chunks(
            &chunk_root,
            &snapshot,
            sections,
            &mut || Ok(()),
            &mut published,
        )
        .and_then(|prepared| self.commit_ledger_seal(run_id, &snapshot, &prepared));
        if sealed.is_err() {
            self.discard_unreferenced_chunk_files(run_id, &published);
        }
        sealed
    }

    /// Remove chunk files a seal attempt published but no catalog row
    /// references, after that attempt failed, was refused or was abandoned.
    ///
    /// Runs on the owner so no commit can start referencing a file between
    /// the reference check and the removal. Best effort: a file that cannot
    /// be checked or removed is kept and logged. Returns the files removed.
    ///
    /// Invariant relied on: at most one live sealer per run. Chunk bytes
    /// embed the run id, so only another seal of the same run can produce the
    /// same file, and that is excluded by there being one sequential job
    /// runner per process (inline seal and re-seal pass both run on it) and
    /// one process per data root (the owner lock, `database.rs`
    /// `acquire_root_lock`). A concurrent second attempt for the same run
    /// could publish or reuse a file between this attempt's reference check
    /// and its removal, before its own commit, and lose it.
    pub(super) fn discard_unreferenced_chunk_files(
        &self,
        run_id: &RunId,
        published: &[String],
    ) -> usize {
        let mut removed = 0;
        for relative_path in published {
            let discarded = (|| -> Result<bool, LabError> {
                let referenced: bool = self
                    .connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM run_ledger_chunks WHERE relative_path=?1)",
                        [relative_path],
                        |row| row.get(0),
                    )
                    .map_err(sql_error)?;
                if referenced {
                    return Ok(false);
                }
                validate_relative_path(relative_path)?;
                let path = self.raw.root.join(relative_path);
                reject_symlink_chain(&self.raw.root, &path)?;
                match fs::remove_file(&path) {
                    Ok(()) => Ok(true),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(io_error("remove unreferenced ledger chunk")(error)),
                }
            })();
            match discarded {
                Ok(true) => removed += 1,
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    target: crate::storage::log_target::LEDGER_SEAL,
                    event = "ledger_chunk_discard_failed",
                    run_id = %run_id,
                    relative_path = %relative_path,
                    error = %error,
                ),
            }
        }
        removed
    }

    /// Published runs whose ledger still awaits sealing or compaction, oldest first.
    ///
    /// # Errors
    /// Reports SQLite failure or corrupt run ids.
    pub(super) fn runs_awaiting_ledger_seal(&self, limit: usize) -> Result<Vec<RunId>, LabError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let ids: Vec<String> = self
            .connection
            .prepare(&format!(
                "SELECT id FROM runs WHERE {RUNS_AWAITING_SEAL} ORDER BY created_at_ms,id LIMIT ?1"
            ))
            .map_err(sql_error)?
            .query_map([limit], |row| row.get(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        ids.into_iter().map(RunId::new).collect()
    }

    /// Number of published runs whose ledger still awaits sealing or compaction.
    ///
    /// # Errors
    /// Reports SQLite failure.
    pub(in crate::storage) fn count_runs_awaiting_ledger_seal(&self) -> Result<u64, LabError> {
        let count: i64 = self
            .connection
            .query_row(
                &format!("SELECT COUNT(*) FROM runs WHERE {RUNS_AWAITING_SEAL}"),
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        nonnegative_u64(count, "runs awaiting seal")
    }

    /// True while any job attempt waits in the durable queue; the re-seal
    /// pass yields to it.
    ///
    /// # Errors
    /// Reports SQLite failure.
    pub(super) fn has_queued_job_attempt(&self) -> Result<bool, LabError> {
        self.connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM job_attempts WHERE status='QUEUED')",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)
    }

    /// Classify a run for sealing and capture the identity a commit must match.
    ///
    /// # Errors
    /// Reports unknown runs, corrupt state, or SQLite failure.
    pub(super) fn ledger_seal_start(&self, run_id: &RunId) -> Result<SealStart, LabError> {
        let run_row = read_run_row(&self.connection, run_id)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run for sealing".into()))?;
        if run_row.state != RunLedgerState::Detail {
            return self.sealed_run_stats(run_id).map(|stats| {
                SealStart::AlreadySealed(RunLedgerSealStats {
                    already_sealed: true,
                    ..stats
                })
            });
        }
        Ok(SealStart::Detail {
            snapshot: SealSnapshot::read(&self.connection, run_id, run_row)?,
            chunk_root: self.raw.root.clone(),
        })
    }

    /// Catalog verified chunks and mark the run SEALED in one short transaction,
    /// only if the run still matches the identity captured at the start.
    ///
    /// # Errors
    /// `Conflict` when the run was deleted, changed state or changed ledger
    /// since `snapshot`; otherwise catalog conflicts or SQLite failure.
    pub(super) fn commit_ledger_seal(
        &mut self,
        run_id: &RunId,
        snapshot: &SealSnapshot,
        prepared: &PreparedLedger,
    ) -> Result<RunLedgerSealStats, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let run_row = read_run_row(&transaction, run_id)?
            .ok_or_else(|| LabError::Conflict("run was deleted during sealing".into()))?;
        if run_row.state != RunLedgerState::Detail {
            return Err(LabError::Conflict(
                "run ledger state changed during sealing".into(),
            ));
        }
        if &SealSnapshot::read(&transaction, run_id, run_row)? != snapshot {
            return Err(LabError::Conflict(
                "run ledger changed during sealing".into(),
            ));
        }
        let chunks = &prepared.chunks;
        for chunk in chunks {
            transaction
                .execute(
                    "INSERT INTO run_ledger_chunks(run_id,chunk_index,event_seq_start,event_seq_end,event_count,sha256,uncompressed_bytes,compressed_bytes,format_version,relative_path) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    params![
                        run_id.as_str(),
                        u64_to_i64(chunk.chunk_index)?,
                        u64_to_i64(chunk.event_seq_start)?,
                        u64_to_i64(chunk.event_seq_end)?,
                        u64_to_i64(chunk.event_count)?,
                        chunk.sha256,
                        u64_to_i64(chunk.uncompressed_bytes)?,
                        u64_to_i64(chunk.compressed_bytes)?,
                        LEDGER_CHUNK_FORMAT,
                        &chunk.relative_path
                    ],
                )
                .map_err(sql_error)?;
        }
        let changed = transaction
            .execute(
                "UPDATE runs SET ledger_state='SEALED' WHERE id=?1 AND ledger_state='DETAIL'",
                params![run_id.as_str()],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "run ledger state changed during sealing".into(),
            ));
        }
        transaction.commit().map_err(sql_error)?;
        Ok(RunLedgerSealStats {
            chunks: u64::try_from(chunks.len())
                .map_err(|_| LabError::ResourceLimit("sealed chunk count exceeds u64".into()))?,
            events: prepared.total_events,
            compressed_bytes: chunks.iter().map(|c| c.compressed_bytes).sum(),
            uncompressed_bytes: chunks.iter().map(|c| c.uncompressed_bytes).sum(),
            already_sealed: false,
        })
    }

    fn sealed_run_stats(&self, run_id: &RunId) -> Result<RunLedgerSealStats, LabError> {
        let row = self.connection.query_row(
            "SELECT COUNT(*),COALESCE(SUM(event_count),0),COALESCE(SUM(compressed_bytes),0),COALESCE(SUM(uncompressed_bytes),0) FROM run_ledger_chunks WHERE run_id=?1",
            [run_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            },
        ).map_err(sql_error)?;
        Ok(RunLedgerSealStats {
            chunks: nonnegative_u64(row.0, "sealed chunk count")?,
            events: nonnegative_u64(row.1, "sealed event count")?,
            compressed_bytes: nonnegative_u64(row.2, "sealed compressed byte count")?,
            uncompressed_bytes: nonnegative_u64(row.3, "sealed uncompressed byte count")?,
            already_sealed: true,
        })
    }

    /// Seal a finalized run, then compact its SQLite detail rows.
    ///
    /// Sealing is idempotent and compaction only proceeds on a SEALED run, so
    /// a failure anywhere leaves the run in DETAIL (unsealed) or SEALED (rows
    /// intact) — never a state where the SQLite ledger is gone without a
    /// verified chunk file. Synchronous form of
    /// `seal_and_compact_run_ledger_off_owner`.
    ///
    /// # Errors
    /// Reports unknown runs, chunk verification failures, or SQLite failure.
    pub fn seal_and_compact_run_ledger(
        &mut self,
        run_id: &RunId,
    ) -> Result<RunLedgerSealStats, LabError> {
        let stats = self.seal_run_ledger(run_id)?;
        self.compact_run_ledger(run_id)?;
        Ok(stats)
    }

    /// Remove a sealed run's detail rows after its chunks are catalogued.
    ///
    /// Every catalogued chunk file is verified before any row is removed.
    /// Episode exit details are materialized while the detail rows still
    /// exist, so episode pages stay byte-identical after compaction. The
    /// removal is one transaction: an interrupted attempt leaves the run
    /// SEALED with detail rows intact.
    ///
    /// # Errors
    /// Rejects unsealed runs, sealed chunk verification failures, or SQLite failure.
    pub fn compact_run_ledger(&mut self, run_id: &RunId) -> Result<u64, LabError> {
        match self.ledger_compaction_start(run_id)? {
            CompactStart::AlreadyCompacted => Ok(0),
            CompactStart::Sealed { chunks, chunk_root } => {
                verify_chunk_refs(&chunk_root, &chunks, &mut || Ok(()))?;
                self.commit_ledger_compaction(run_id, &chunks)
            }
        }
    }

    /// Classify a run for compaction and list the chunks it relies on.
    ///
    /// # Errors
    /// Rejects unknown or unsealed runs, sealed runs without chunks, or SQLite failure.
    pub(super) fn ledger_compaction_start(&self, run_id: &RunId) -> Result<CompactStart, LabError> {
        let run_row = read_run_row(&self.connection, run_id)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run for compaction".into()))?;
        match run_row.state {
            RunLedgerState::Compacted => return Ok(CompactStart::AlreadyCompacted),
            RunLedgerState::Sealed => {}
            RunLedgerState::Detail => {
                return Err(LabError::Conflict(
                    "run ledger must be sealed before compaction".into(),
                ));
            }
        }
        let chunks = read_chunk_refs(&self.connection, run_id)?;
        if chunks.is_empty() {
            return Err(LabError::DataCorrupt(
                "sealed run has no ledger chunks".into(),
            ));
        }
        Ok(CompactStart::Sealed {
            chunks,
            chunk_root: self.raw.root.clone(),
        })
    }

    /// Remove the detail rows of a SEALED run whose catalogued chunks equal
    /// the `verified` set, in one short owner step.
    ///
    /// # Errors
    /// `Conflict` when the run was deleted, unsealed, or its chunk catalog
    /// changed since verification; otherwise SQLite failure.
    pub(super) fn commit_ledger_compaction(
        &mut self,
        run_id: &RunId,
        verified: &[ChunkRef],
    ) -> Result<u64, LabError> {
        let run_row = read_run_row(&self.connection, run_id)?
            .ok_or_else(|| LabError::Conflict("run was deleted during compaction".into()))?;
        match run_row.state {
            RunLedgerState::Compacted => return Ok(0),
            RunLedgerState::Sealed => {}
            RunLedgerState::Detail => {
                return Err(LabError::Conflict(
                    "run ledger state changed during compaction".into(),
                ));
            }
        }
        if verified.is_empty() || read_chunk_refs(&self.connection, run_id)? != verified {
            return Err(LabError::Conflict(
                "sealed ledger chunks changed during compaction".into(),
            ));
        }
        // Materialize episode exit details before opening the transaction:
        // they are deterministic functions of the immutable detail rows, and
        // computing first keeps the single-owner borrow rules simple. Nothing
        // else runs on the owner between these reads and the commit below.
        let mut materialized: Vec<(String, String, String)> = Vec::new();
        {
            let closed: Vec<(String, String, String)> = self
                .connection
                .prepare(
                    "SELECT model_id,episode_id,record_json FROM episodes WHERE run_id=?1 AND status='CLOSED' AND exit_details_json IS NULL ORDER BY model_id,episode_id",
                )
                .map_err(sql_error)?
                .query_map([run_id.as_str()], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?;
            for (model_id, episode_id, episode_record) in closed {
                let episode: EpisodeRecord =
                    serde_json::from_str(&episode_record).map_err(json_error)?;
                let details = self.episode_exit_details(&episode)?;
                materialized.push((
                    model_id,
                    episode_id,
                    serde_json::to_string(&details).map_err(json_error)?,
                ));
            }
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        for (model_id, episode_id, details_json) in &materialized {
            transaction
                .execute(
                    "UPDATE episodes SET exit_details_json=?1 WHERE run_id=?2 AND model_id=?3 AND episode_id=?4",
                    params![details_json, run_id.as_str(), model_id, episode_id],
                )
                .map_err(sql_error)?;
        }
        // Child links and identity tables first, then the event-keyed details.
        for sql in COMPACT_DELETES {
            transaction
                .execute(sql, params![run_id.as_str()])
                .map_err(sql_error)?;
        }
        let changed = transaction
            .execute(
                "UPDATE runs SET ledger_state='COMPACTED' WHERE id=?1 AND ledger_state='SEALED'",
                params![run_id.as_str()],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "run ledger state changed during compaction".into(),
            ));
        }
        let removed = transaction.changes();
        transaction.commit().map_err(sql_error)?;
        Ok(removed)
    }

    /// Detailed-ledger state of one run. Test-visible accessor; production
    /// readers branch on `run_ledger_source` instead.
    #[cfg(test)]
    pub(crate) fn run_ledger_state(&self, run_id: &RunId) -> Result<RunLedgerState, LabError> {
        let state: String = self
            .connection
            .query_row(
                "SELECT ledger_state FROM runs WHERE id=?1",
                [run_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run".into()))?;
        RunLedgerState::from_text(&state)
    }

    /// Decompressed detailed ledger lines for a sealed run, in commit order.
    ///
    /// Returns `None` when the run still keeps its detail rows in SQLite.
    ///
    /// # Errors
    /// Reports corrupt or tampered chunk files.
    pub(crate) fn load_run_ledger_lines(
        &self,
        run_id: &RunId,
    ) -> Result<Option<Vec<LedgerLine>>, LabError> {
        let mut lines = Vec::new();
        if self.visit_run_ledger_lines(run_id, |line| lines.push(line))? {
            Ok(Some(lines))
        } else {
            Ok(None)
        }
    }

    /// Visit verified lines from a sealed run without retaining the whole ledger.
    ///
    /// Returns `false` when the run has no chunk rows. Each compressed chunk
    /// hash is verified before streaming. The visitor may receive a valid
    /// prefix before a later decode or line-integrity error is returned, so
    /// callers must discard provisional results when this method returns `Err`.
    ///
    /// # Errors
    /// Reports corrupt or tampered chunk files.
    pub(crate) fn visit_run_ledger_lines(
        &self,
        run_id: &RunId,
        mut visitor: impl FnMut(LedgerLine),
    ) -> Result<bool, LabError> {
        let mut conversion_error = None;
        let visited = self.visit_run_ledger_lines_borrowed(run_id, |borrowed| {
            if conversion_error.is_none() {
                match borrowed.into_owned() {
                    Ok(owned) => visitor(owned),
                    Err(error) => conversion_error = Some(error),
                }
            }
        })?;
        if let Some(error) = conversion_error {
            return Err(error);
        }
        Ok(visited)
    }

    /// Visit verified lines from a sealed run as zero-DOM borrowed slices.
    ///
    /// # Errors
    /// Reports corrupt or tampered chunk files.
    pub(crate) fn visit_run_ledger_lines_borrowed(
        &self,
        run_id: &RunId,
        mut visitor: impl for<'a> FnMut(BorrowedLedgerLine<'a>),
    ) -> Result<bool, LabError> {
        let rows: Vec<(String, String, i64, i64)> = self.connection.prepare(
            "SELECT relative_path,sha256,event_count,uncompressed_bytes FROM run_ledger_chunks WHERE run_id=?1 ORDER BY chunk_index",
        ).map_err(sql_error)?
        .query_map([run_id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
        if rows.is_empty() {
            return Ok(false);
        }
        for (relative_path, sha256, event_count, uncompressed_bytes) in rows {
            let compressed =
                read_verified_compressed_chunk(&self.raw.root, &relative_path, &sha256)?;
            visit_decompressed_chunk_borrowed(
                &compressed,
                nonnegative_u64(event_count, "sealed event count")?,
                nonnegative_u64(uncompressed_bytes, "sealed uncompressed byte count")?,
                MAX_CHUNK_DECOMPRESSED_BYTES,
                &mut visitor,
            )?;
        }
        Ok(true)
    }
}

/// Child-first compaction deletes over the run scope. Episode rows stay (with
/// their materialized exit details); episode link rows go because their fill
/// and order targets are sealed away.
const COMPACT_DELETES: &[&str] = &[
    "DELETE FROM signal_source_bars WHERE run_id=?1",
    "DELETE FROM episode_fills WHERE run_id=?1",
    "DELETE FROM fills WHERE run_id=?1",
    "DELETE FROM order_events WHERE run_id=?1",
    "DELETE FROM orders WHERE run_id=?1",
    "DELETE FROM episode_orders WHERE run_id=?1",
    "DELETE FROM order_identities WHERE run_id=?1",
    "DELETE FROM signals WHERE run_id=?1",
    "DELETE FROM account_marks WHERE run_id=?1",
    "DELETE FROM run_events WHERE run_id=?1",
];

/// Where a run's detailed ledger rows currently live.
#[derive(Debug)]
pub(crate) enum RunLedgerSource {
    Detail,
    Sealed(Vec<LedgerLine>),
}

/// Read the persisted detail-ledger lifecycle state for one run.
///
/// # Errors
/// Reports corrupt stored state or chunk-file verification failures.
pub(crate) fn read_run_ledger_state(
    store: &Store,
    run_id: &RunId,
) -> Result<RunLedgerState, LabError> {
    let state: String = store
        .connection
        .query_row(
            "SELECT ledger_state FROM runs WHERE id=?1",
            [run_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::InvalidConfig("unknown run".into()))?;
    RunLedgerState::from_text(&state)
}

/// Visit a compacted run's verified lines as zero-DOM borrowed slices,
/// returning `false` for DETAIL/SEALED.
///
/// # Errors
/// Reports corrupt stored state, missing compacted chunks, or chunk verification failures.
pub(crate) fn visit_run_ledger_source_borrowed(
    store: &Store,
    run_id: &RunId,
    visitor: impl for<'a> FnMut(BorrowedLedgerLine<'a>),
) -> Result<bool, LabError> {
    match read_run_ledger_state(store, run_id)? {
        RunLedgerState::Compacted => store
            .visit_run_ledger_lines_borrowed(run_id, visitor)?
            .then_some(true)
            .ok_or_else(|| LabError::DataCorrupt("compacted run has no ledger chunks".into())),
        _ => Ok(false),
    }
}

/// Resolve a run source with a materialized sealed ledger for compatibility readers.
///
/// # Errors
/// Reports corrupt stored state, missing compacted chunks, or chunk verification failures.
pub(crate) fn run_ledger_source(
    store: &Store,
    run_id: &RunId,
) -> Result<RunLedgerSource, LabError> {
    match read_run_ledger_state(store, run_id)? {
        RunLedgerState::Compacted => store
            .load_run_ledger_lines(run_id)?
            .map(RunLedgerSource::Sealed)
            .ok_or_else(|| LabError::DataCorrupt("compacted run has no ledger chunks".into())),
        _ => Ok(RunLedgerSource::Detail),
    }
}

pub(crate) fn records_of_kind<T: serde::de::DeserializeOwned>(
    lines: &[LedgerLine],
    model_id: &ModelId,
    section: LedgerSection,
) -> Result<Vec<T>, LabError> {
    let mut records: Vec<(u64, T)> = lines
        .iter()
        .filter(|line| line.section == section && &line.model_id == model_id)
        .map(|line| {
            Ok((
                line.event_seq,
                serde_json::from_value(line.record.clone()).map_err(json_error)?,
            ))
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    records.sort_by_key(|(seq, _)| *seq);
    Ok(records.into_iter().map(|(_, record)| record).collect())
}

/// Rebuild the four event-keyed fact vectors for one model from sealed lines.
pub(crate) struct ModelFactVectors {
    pub signals: Vec<SignalRecord>,
    pub order_events: Vec<OrderRecord>,
    pub fills: Vec<FillRecord>,
    pub account_marks: Vec<AccountMark>,
}

pub(crate) fn sequenced_from_lines(
    lines: &[LedgerLine],
    model_id: &ModelId,
) -> Result<ModelFactVectors, LabError> {
    let signals: Vec<SignalRecord> = records_of_kind(lines, model_id, LedgerSection::Signals)?;
    let order_events: Vec<OrderRecord> =
        records_of_kind(lines, model_id, LedgerSection::OrderEvents)?;
    let mut fills: Vec<(u64, FillRecord)> = lines
        .iter()
        .filter(|line| line.section == LedgerSection::Fills && &line.model_id == model_id)
        .map(|line| {
            let fill: FillRecord =
                serde_json::from_value(line.record.clone()).map_err(json_error)?;
            // Preserve load_fills' denormalized-column cross-check semantics:
            // the sealed line re-records the columns the writer verified.
            if line.liquidity_source_bar_id.as_deref()
                != Some(fill.liquidity_source_bar_id.as_str())
            {
                return Err(LabError::DataCorrupt(
                    "sealed fill liquidity source mismatch".into(),
                ));
            }
            if line.liquidity_source_close_time_ms
                != Some(fill.liquidity_source_close_time.0.timestamp_millis())
            {
                return Err(LabError::DataCorrupt(
                    "sealed fill liquidity close time mismatch".into(),
                ));
            }
            Ok((line.event_seq, fill))
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    fills.sort_by_key(|(seq, _)| *seq);
    let marks: Vec<AccountMark> = records_of_kind(lines, model_id, LedgerSection::Equity)?;
    Ok(ModelFactVectors {
        signals,
        order_events,
        fills: fills.into_iter().map(|(_, fill)| fill).collect(),
        account_marks: marks,
    })
}

/// True when the line's accounting time is inside the half-open UTC range.
pub(crate) fn line_in_range(
    line: &LedgerLine,
    range: Option<&backcraft_contracts::UtcRange>,
) -> bool {
    timestamp_ms_in_range(line.accounting_event_time_ms, range)
}

/// True when a borrowed line's accounting time is inside the half-open UTC range.
pub(crate) fn borrowed_line_in_range(
    line: &BorrowedLedgerLine<'_>,
    range: Option<&backcraft_contracts::UtcRange>,
) -> bool {
    timestamp_ms_in_range(line.accounting_event_time_ms, range)
}

fn timestamp_ms_in_range(ms: i64, range: Option<&backcraft_contracts::UtcRange>) -> bool {
    match range {
        None => true,
        Some(range) => {
            ms >= range.start().0.timestamp_millis() && ms < range.end().0.timestamp_millis()
        }
    }
}

mod phased;
pub use phased::{LedgerResealer, seal_and_compact_run_ledger_off_owner};
#[cfg(test)]
pub(super) mod tests;
