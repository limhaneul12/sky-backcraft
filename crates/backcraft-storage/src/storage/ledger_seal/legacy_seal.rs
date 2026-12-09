//! The synchronous seal and compaction exactly as they stood before the work
//! was split into owner and off-owner phases. Test-only reference: the
//! phased path must produce byte-identical chunk files and identical rows.

use super::*;

fn section_entries(
    store: &Store,
    run_id: &RunId,
    section: LedgerSection,
) -> Result<Vec<LedgerLine>, LabError> {
    // The join mirrors QueryTable::source(): event-keyed sections take their
    // accounting time from run_events; Orders carries it denormalized.
    let (source, time_column, extra_columns, has_join) = match section {
        LedgerSection::Signals => ("signals s", "e.accounting_event_time_ms", "", true),
        LedgerSection::OrderEvents => ("order_events s", "e.accounting_event_time_ms", "", true),
        LedgerSection::Fills => (
            "fills s",
            "e.accounting_event_time_ms",
            ",s.liquidity_source_bar_id,s.liquidity_source_close_time_ms",
            true,
        ),
        LedgerSection::Orders => ("orders s", "s.accounting_event_time_ms", "", false),
        LedgerSection::Equity => ("account_marks s", "e.accounting_event_time_ms", "", true),
        LedgerSection::Episodes => unreachable!("episodes stay in the catalog"),
    };
    let join = if has_join {
        " JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq"
    } else {
        ""
    };
    let sql = format!(
        "SELECT s.model_id,s.event_seq,{time_column},s.record_json{extra_columns} \
         FROM {source}{join} WHERE s.run_id=?1 \
         ORDER BY s.event_seq,s.model_id"
    );
    let mut statement = store.connection.prepare(&sql).map_err(sql_error)?;
    let read_fill_extras = section == LedgerSection::Fills;
    let rows = statement
        .query_map([run_id.as_str()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                if read_fill_extras {
                    row.get::<_, Option<String>>(4)?
                } else {
                    None
                },
                if read_fill_extras {
                    row.get::<_, Option<i64>>(5)?
                } else {
                    None
                },
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let mut lines = Vec::with_capacity(rows.len());
    for (model_id, event_seq, time_ms, record_json, lsb, lst) in rows {
        let mut line = chunk_line(section, &model_id, event_seq, time_ms, &record_json)?;
        line.liquidity_source_bar_id = lsb;
        line.liquidity_source_close_time_ms = lst;
        lines.push(line);
    }
    Ok(lines)
}

fn prepare_run_chunks(
    store: &Store,
    run_id: &RunId,
    last_seq: i64,
) -> Result<(Vec<PreparedChunk>, u64), LabError> {
    let mut lines = Vec::new();
    for section in [
        LedgerSection::Signals,
        LedgerSection::OrderEvents,
        LedgerSection::Fills,
        LedgerSection::Orders,
        LedgerSection::Equity,
    ] {
        lines.extend(section_entries(store, run_id, section)?);
    }
    lines.sort_by(|left, right| {
        (left.event_seq, left.model_id.as_str(), left.kind()).cmp(&(
            right.event_seq,
            right.model_id.as_str(),
            right.kind(),
        ))
    });
    let total_events = u64::try_from(lines.len())
        .map_err(|_| LabError::ResourceLimit("sealed event count exceeds u64".into()))?;
    let expected_last = stored_u64(last_seq, "run last sequence")?;
    if let Some(last_line) = lines.last()
        && last_line.event_seq > expected_last
    {
        return Err(LabError::DataCorrupt(
            "run ledger extends past its committed sequence".into(),
        ));
    }

    let mut chunks = Vec::new();
    for (chunk_index, group) in lines.chunks(LEDGER_CHUNK_EVENTS).enumerate() {
        let mut payload = Vec::new();
        let mut seq_start = u64::MAX;
        let mut seq_end = 0_u64;
        for line in group {
            payload.extend_from_slice(line.to_line()?.as_bytes());
            payload.push(b'\n');
            seq_start = seq_start.min(line.event_seq);
            seq_end = seq_end.max(line.event_seq);
        }
        let compressed = gzip_bytes(&payload)?;
        let sha = ContentHash::of_bytes(&compressed);
        let relative_path = publish_chunk_file(&store.raw.root, &compressed, &sha)?;
        let event_count = u64::try_from(group.len())
            .map_err(|_| LabError::ResourceLimit("chunk event count exceeds u64".into()))?;
        let uncompressed_bytes = u64::try_from(payload.len())
            .map_err(|_| LabError::ResourceLimit("chunk payload exceeds u64".into()))?;
        read_verified_chunk(
            &store.raw.root,
            relative_path.to_string_lossy().as_ref(),
            sha.as_str(),
            event_count,
            uncompressed_bytes,
        )?;
        chunks.push(PreparedChunk {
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
        });
    }
    Ok((chunks, total_events))
}

/// Pre-phasing `seal_run_ledger` and `compact_run_ledger`.
pub(super) trait LegacySeal {
    fn legacy_seal_run_ledger(&mut self, run_id: &RunId) -> Result<RunLedgerSealStats, LabError>;
    fn legacy_compact_run_ledger(&mut self, run_id: &RunId) -> Result<u64, LabError>;
}

impl LegacySeal for Store {
    fn legacy_seal_run_ledger(&mut self, run_id: &RunId) -> Result<RunLedgerSealStats, LabError> {
        let (state, last_seq): (String, i64) = self
            .connection
            .query_row(
                "SELECT ledger_state,last_committed_event_seq FROM runs WHERE id=?1",
                [run_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run for sealing".into()))?;
        if RunLedgerState::from_text(&state)? != RunLedgerState::Detail {
            return self
                .sealed_run_stats(run_id)
                .map(|stats| RunLedgerSealStats {
                    already_sealed: true,
                    ..stats
                });
        }
        let (chunks, total_events) = prepare_run_chunks(self, run_id, last_seq)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        for chunk in &chunks {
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
            events: total_events,
            compressed_bytes: chunks.iter().map(|c| c.compressed_bytes).sum(),
            uncompressed_bytes: chunks.iter().map(|c| c.uncompressed_bytes).sum(),
            already_sealed: false,
        })
    }

    fn legacy_compact_run_ledger(&mut self, run_id: &RunId) -> Result<u64, LabError> {
        let state: String = self
            .connection
            .query_row(
                "SELECT ledger_state FROM runs WHERE id=?1",
                [run_id.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown run for compaction".into()))?;
        match RunLedgerState::from_text(&state)? {
            RunLedgerState::Compacted => return Ok(0),
            RunLedgerState::Sealed => {}
            RunLedgerState::Detail => {
                return Err(LabError::Conflict(
                    "run ledger must be sealed before compaction".into(),
                ));
            }
        }
        // Every referenced chunk file must verify before any row is removed.
        let files: Vec<(String, String, i64, i64)> = self.connection.prepare(
            "SELECT relative_path,sha256,event_count,uncompressed_bytes FROM run_ledger_chunks WHERE run_id=?1 ORDER BY chunk_index",
        ).map_err(sql_error)?
        .query_map([run_id.as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
        if files.is_empty() {
            return Err(LabError::DataCorrupt(
                "sealed run has no ledger chunks".into(),
            ));
        }
        for (relative_path, sha256, event_count, uncompressed_bytes) in &files {
            read_verified_chunk(
                &self.raw.root,
                relative_path,
                sha256,
                stored_u64(*event_count, "sealed event count")?,
                stored_u64(*uncompressed_bytes, "sealed uncompressed byte count")?,
            )?;
        }
        // Materialize episode exit details before opening the transaction:
        // they are deterministic functions of the immutable detail rows, and
        // computing first keeps the single-owner borrow rules simple.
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
}
