//! Paged queries across live detail tables and compacted sealed ledger chunks.

use crate::storage::research::ledger_seal::{
    borrowed_line_in_range, visit_run_ledger_source_borrowed,
};
use crate::storage::{Store, json_error, nonnegative_u64, sql_error, timestamp_ms, u64_to_i64};
use backcraft_contracts::{LabError, LedgerSection, ModelId, Page, QueryCursor, ResultQuery};
use rusqlite::{OptionalExtension, params};

#[derive(Clone, Copy)]
pub(super) enum QueryTable {
    Signals,
    Orders,
    OrderEvents,
    Fills,
    Episodes,
    Marks,
}

impl QueryTable {
    fn section(self) -> LedgerSection {
        match self {
            Self::Signals => LedgerSection::Signals,
            Self::Orders => LedgerSection::Orders,
            Self::OrderEvents => LedgerSection::OrderEvents,
            Self::Fills => LedgerSection::Fills,
            Self::Episodes => LedgerSection::Episodes,
            Self::Marks => LedgerSection::Equity,
        }
    }

    fn source(self) -> &'static str {
        match self {
            Self::Signals => {
                "signals s JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq"
            }
            Self::Orders => "orders s",
            Self::OrderEvents => {
                "order_events s JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq"
            }
            Self::Fills => {
                "fills s JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq"
            }
            Self::Episodes => "episodes s",
            Self::Marks => {
                "account_marks s JOIN run_events e ON e.run_id=s.run_id AND e.event_seq=s.event_seq"
            }
        }
    }
    fn time_column(self) -> &'static str {
        match self {
            Self::Orders => "s.accounting_event_time_ms",
            Self::Episodes => "s.opened_at_ms",
            _ => "e.accounting_event_time_ms",
        }
    }
    fn order_column(self) -> &'static str {
        match self {
            Self::Episodes => "s.opened_at_ms,s.episode_id",
            _ => "s.event_seq",
        }
    }
}

pub(super) fn resolve_query_model(store: &Store, query: &ResultQuery) -> Result<ModelId, LabError> {
    let selected = query
        .cursor
        .as_ref()
        .map(|cursor| cursor.model_id.clone())
        .or_else(|| query.model_id.clone());
    if let Some(selected) = selected {
        let exists = store
            .connection
            .query_row(
                "SELECT 1 FROM run_models WHERE run_id=?1 AND model_id=?2 AND status IS NOT NULL",
                params![query.run_id.as_str(), selected.as_str()],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?;
        return exists
            .map(|()| selected)
            .ok_or_else(|| LabError::InvalidConfig("unknown result model".into()));
    }
    let id = store
        .connection
        .query_row(
            "SELECT model_id FROM run_models WHERE run_id=?1 AND status IS NOT NULL ORDER BY model_id LIMIT 1",
            [query.run_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| LabError::InvalidConfig("run has no terminal result model".into()))?;
    ModelId::new(id)
}

pub(super) fn query_json_page<T: serde::de::DeserializeOwned>(
    store: &Store,
    query: &ResultQuery,
    model: &ModelId,
    offset: u64,
    table: QueryTable,
) -> Result<Page<T>, LabError> {
    if !matches!(table, QueryTable::Episodes)
        && let Some(page) = streamed_sealed_json_page(store, query, model, offset, table)?
    {
        return Ok(page);
    }
    let source = table.source();
    let time = table.time_column();
    let order = table.order_column();
    let filter = if query.range.is_some() {
        format!(" AND {time}>=?3 AND {time}<?4")
    } else {
        String::new()
    };
    let count_sql =
        format!("SELECT COUNT(*) FROM {source} WHERE s.run_id=?1 AND s.model_id=?2{filter}");
    let total: i64 = if let Some(range) = query.range {
        store
            .connection
            .query_row(
                &count_sql,
                params![
                    query.run_id.as_str(),
                    model.as_str(),
                    timestamp_ms(range.start()),
                    timestamp_ms(range.end())
                ],
                |row| row.get(0),
            )
            .map_err(sql_error)?
    } else {
        store
            .connection
            .query_row(
                &count_sql,
                params![query.run_id.as_str(), model.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?
    };
    let limit = i64::from(query.limit);
    let offset_sql = u64_to_i64(offset)?;
    let mut records = Vec::new();
    if let Some(range) = query.range {
        let select_sql = format!(
            "SELECT s.record_json FROM {source} WHERE s.run_id=?1 AND s.model_id=?2{filter} ORDER BY {order} LIMIT ?5 OFFSET ?6"
        );
        let mut statement = store.connection.prepare(&select_sql).map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![
                    query.run_id.as_str(),
                    model.as_str(),
                    timestamp_ms(range.start()),
                    timestamp_ms(range.end()),
                    limit,
                    offset_sql
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql_error)?;
        for row in rows {
            records.push(serde_json::from_str(&row.map_err(sql_error)?).map_err(json_error)?);
        }
    } else {
        let select_sql = format!(
            "SELECT s.record_json FROM {source} WHERE s.run_id=?1 AND s.model_id=?2 ORDER BY {order} LIMIT ?3 OFFSET ?4"
        );
        let mut statement = store.connection.prepare(&select_sql).map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![query.run_id.as_str(), model.as_str(), limit, offset_sql],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql_error)?;
        for row in rows {
            records.push(serde_json::from_str(&row.map_err(sql_error)?).map_err(json_error)?);
        }
    }
    let returned_count = u64::try_from(records.len())
        .map_err(|_| LabError::ResourceLimit("result count overflow".into()))?;
    let total_count = nonnegative_u64(total, "result count")?;
    let next_offset = offset
        .checked_add(returned_count)
        .ok_or_else(|| LabError::ResourceLimit("result cursor overflow".into()))?;
    Ok(Page {
        items: records,
        returned_count,
        total_count,
        next_cursor: (next_offset < total_count).then(|| QueryCursor {
            model_id: model.clone(),
            offset: next_offset,
        }),
        truncated_reason: (next_offset < total_count).then(|| "LIMIT".into()),
    })
}

fn streamed_sealed_json_page<T: serde::de::DeserializeOwned>(
    store: &Store,
    query: &ResultQuery,
    model: &ModelId,
    offset: u64,
    table: QueryTable,
) -> Result<Option<Page<T>>, LabError> {
    let section = table.section();
    let page_end = offset.saturating_add(u64::from(query.limit));
    let mut matching_count = 0_u64;
    let mut previous_sequence = None;
    let mut noncanonical = false;
    let mut selected: Vec<String> = Vec::with_capacity(query.limit as usize);
    let sealed = visit_run_ledger_source_borrowed(store, &query.run_id, |line| {
        if line.section != section
            || line.model_id.as_ref() != model.as_str()
            || !query
                .range
                .is_none_or(|range| borrowed_line_in_range(&line, Some(&range)))
        {
            return;
        }
        if previous_sequence.is_some_and(|previous| line.event_seq < previous) {
            noncanonical = true;
        }
        previous_sequence = Some(line.event_seq);
        if !noncanonical && matching_count >= offset && matching_count < page_end {
            selected.push(line.record_json.to_owned());
        }
        matching_count = matching_count.saturating_add(1);
    })?;
    if !sealed {
        return Ok(None);
    }

    if noncanonical {
        drop(selected);
        let lines = store
            .load_run_ledger_lines(&query.run_id)?
            .ok_or_else(|| LabError::DataCorrupt("compacted run has no ledger chunks".into()))?;
        return sealed_json_page(&lines, query, model, offset, table).map(Some);
    }

    // Match the old conversion point: verify the whole source before reporting an
    // unrepresentable cursor offset.
    let _ = usize::try_from(offset)
        .map_err(|_| LabError::ResourceLimit("result offset overflow".into()))?;
    let records = selected
        .into_iter()
        .map(|raw| serde_json::from_str(&raw).map_err(json_error))
        .collect::<Result<Vec<T>, LabError>>()?;
    let returned_count = u64::try_from(records.len())
        .map_err(|_| LabError::ResourceLimit("result count overflow".into()))?;
    let next_offset = offset
        .checked_add(returned_count)
        .ok_or_else(|| LabError::ResourceLimit("result cursor overflow".into()))?;
    Ok(Some(Page {
        items: records,
        returned_count,
        total_count: matching_count,
        next_cursor: (next_offset < matching_count).then(|| QueryCursor {
            model_id: model.clone(),
            offset: next_offset,
        }),
        truncated_reason: (next_offset < matching_count).then(|| "LIMIT".into()),
    }))
}

fn sealed_json_page<T: serde::de::DeserializeOwned>(
    lines: &[crate::storage::research::ledger_seal::LedgerLine],
    query: &ResultQuery,
    model: &ModelId,
    offset: u64,
    table: QueryTable,
) -> Result<Page<T>, LabError> {
    let section = match table {
        QueryTable::Signals => LedgerSection::Signals,
        QueryTable::Orders => LedgerSection::Orders,
        QueryTable::OrderEvents => LedgerSection::OrderEvents,
        QueryTable::Fills => LedgerSection::Fills,
        QueryTable::Episodes => LedgerSection::Episodes,
        QueryTable::Marks => LedgerSection::Equity,
    };
    let mut matching: Vec<(u64, &serde_json::Value)> = lines
        .iter()
        .filter(|line| {
            line.section == section
                && line.model_id == *model
                && query.range.is_none_or(|range| {
                    crate::storage::research::ledger_seal::line_in_range(line, Some(&range))
                })
        })
        .map(|line| (line.event_seq, &line.record))
        .collect();
    matching.sort_by_key(|(seq, _)| *seq);
    let total_count = u64::try_from(matching.len())
        .map_err(|_| LabError::ResourceLimit("result count overflow".into()))?;
    let start = usize::try_from(offset)
        .map_err(|_| LabError::ResourceLimit("result offset overflow".into()))?;
    let start = start.min(matching.len());
    let end = start
        .saturating_add(query.limit as usize)
        .min(matching.len());
    let records = matching[start..end]
        .iter()
        .map(|(_, record)| serde_json::from_value((*record).clone()).map_err(json_error))
        .collect::<Result<Vec<T>, LabError>>()?;
    let returned_count = u64::try_from(records.len())
        .map_err(|_| LabError::ResourceLimit("result count overflow".into()))?;
    let next_offset = offset
        .checked_add(returned_count)
        .ok_or_else(|| LabError::ResourceLimit("result cursor overflow".into()))?;
    Ok(Page {
        items: records,
        returned_count,
        total_count,
        next_cursor: (next_offset < total_count).then(|| QueryCursor {
            model_id: model.clone(),
            offset: next_offset,
        }),
        truncated_reason: (next_offset < total_count).then(|| "LIMIT".into()),
    })
}
