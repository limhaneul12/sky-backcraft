//! Candle observation catalog: canonical identity checks and idempotent
//! observation, raw-link and constituent inserts.

use super::codec::{
    canonical_decimal, enum_text, json_error, sql_error, timestamp_ms, usize_to_i64,
};
use super::public_feed_recovery;
use backcraft_contracts::{CandleObservation, LabError, ObservationId, observation_digest};
use rusqlite::{OptionalExtension, Transaction, params};

pub(super) fn validate_observation_identity(
    observation: &CandleObservation,
) -> Result<(), LabError> {
    let digest = observation_digest(&observation.candle)?;
    if observation.content_digest != digest
        || observation.id != ObservationId::from_seed(digest.as_str())
    {
        return Err(LabError::InputHashMismatch(
            "observation id or content digest is not its canonical economic identity".into(),
        ));
    }
    Ok(())
}

pub(super) fn insert_observation(
    transaction: &Transaction<'_>,
    observation: &CandleObservation,
) -> Result<(), LabError> {
    insert_observations(transaction, std::slice::from_ref(observation))
}

struct ObservationLinkStatements<'stmt> {
    count_raw_links: Option<rusqlite::Statement<'stmt>>,
    insert_raw_link: rusqlite::Statement<'stmt>,
    select_constituents: Option<rusqlite::Statement<'stmt>>,
    insert_constituent: Option<rusqlite::Statement<'stmt>>,
}

pub(super) fn insert_observations(
    transaction: &Transaction<'_>,
    observations: &[CandleObservation],
) -> Result<(), LabError> {
    if observations.is_empty() {
        return Ok(());
    }
    let mut select_digest = transaction
        .prepare("SELECT content_digest FROM candle_observations WHERE id=?1")
        .map_err(sql_error)?;
    let mut insert_obs: Option<rusqlite::Statement<'_>> = None;
    let mut link_stmts = ObservationLinkStatements {
        count_raw_links: None,
        insert_raw_link: transaction
            .prepare(
                "INSERT OR IGNORE INTO observation_raw_objects(observation_id,raw_object_id,position) VALUES (?1,?2,?3)",
            )
            .map_err(sql_error)?,
        select_constituents: None,
        insert_constituent: None,
    };
    for observation in observations {
        validate_observation_identity(observation)?;
        public_feed_recovery::record_observation_absence_conflicts(transaction, observation)?;
        let existing: Option<String> = select_digest
            .query_row([observation.id.as_str()], |row| row.get(0))
            .optional()
            .map_err(sql_error)?;
        let is_new = if let Some(existing) = existing {
            if existing != observation.content_digest.as_str() {
                return Err(LabError::Conflict(
                    "observation id already has different content".into(),
                ));
            }
            false
        } else {
            let json = serde_json::to_string(observation).map_err(json_error)?;
            let candle = &observation.candle;
            let stmt = if let Some(stmt) = insert_obs.as_mut() {
                stmt
            } else {
                insert_obs.insert(
                    transaction
                        .prepare(
                            "INSERT INTO candle_observations(id,market,interval,open_time_ms,close_time_ms,open_decimal,high_decimal,low_decimal,close_decimal,volume_decimal,quote_turnover_decimal,completed,content_digest,observation_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                        )
                        .map_err(sql_error)?,
                )
            };
            stmt.execute(params![
                observation.id.as_str(),
                candle.market,
                enum_text(&candle.interval)?,
                timestamp_ms(candle.open_time_utc),
                timestamp_ms(candle.close_time_utc),
                canonical_decimal(candle.open.get()),
                canonical_decimal(candle.high.get()),
                canonical_decimal(candle.low.get()),
                canonical_decimal(candle.close.get()),
                canonical_decimal(candle.volume.get()),
                canonical_decimal(candle.quote_turnover.get()),
                candle.completed,
                observation.content_digest.as_str(),
                json
            ])
            .map_err(sql_error)?;
            true
        };
        insert_observation_links_with_stmts(transaction, observation, is_new, &mut link_stmts)?;
    }
    Ok(())
}

fn insert_observation_links_with_stmts<'stmt>(
    transaction: &'stmt Transaction<'_>,
    observation: &CandleObservation,
    is_new: bool,
    stmts: &mut ObservationLinkStatements<'stmt>,
) -> Result<(), LabError> {
    if !observation.raw_object_ids.is_empty() {
        let raw_offset: i64 = if is_new {
            0
        } else {
            let count_stmt = if let Some(stmt) = stmts.count_raw_links.as_mut() {
                stmt
            } else {
                stmts.count_raw_links.insert(
                    transaction
                        .prepare(
                            "SELECT COUNT(*) FROM observation_raw_objects WHERE observation_id=?1",
                        )
                        .map_err(sql_error)?,
                )
            };
            count_stmt
                .query_row([observation.id.as_str()], |row| row.get(0))
                .map_err(sql_error)?
        };
        for (position, raw) in observation.raw_object_ids.iter().enumerate() {
            stmts
                .insert_raw_link
                .execute(params![
                    observation.id.as_str(),
                    raw.as_str(),
                    raw_offset + usize_to_i64(position)?
                ])
                .map_err(sql_error)?;
        }
    }
    if observation.constituent_ids.is_empty() {
        return Ok(());
    }
    let should_insert = if is_new {
        true
    } else {
        let select_stmt = if let Some(stmt) = stmts.select_constituents.as_mut() {
            stmt
        } else {
            stmts.select_constituents.insert(
                transaction
                    .prepare(
                        "SELECT constituent_id FROM observation_constituents WHERE observation_id=?1 ORDER BY position",
                    )
                    .map_err(sql_error)?,
            )
        };
        let constituents: Vec<String> = select_stmt
            .query_map([observation.id.as_str()], |row| row.get(0))
            .map_err(sql_error)?
            .collect::<Result<_, _>>()
            .map_err(sql_error)?;
        // Direct exchange observations add independent raw evidence to the same
        // economic identity; an absent derivation must not erase an existing one.
        if !constituents.is_empty()
            && (constituents.len() != observation.constituent_ids.len()
                || constituents
                    .iter()
                    .zip(&observation.constituent_ids)
                    .any(|(stored, requested)| stored != requested.as_str()))
        {
            return Err(LabError::Conflict(
                "observation identity has different constituents".into(),
            ));
        }
        constituents.is_empty()
    };
    if should_insert {
        let insert_stmt = if let Some(stmt) = stmts.insert_constituent.as_mut() {
            stmt
        } else {
            stmts.insert_constituent.insert(
                transaction
                    .prepare(
                        "INSERT INTO observation_constituents(observation_id,constituent_id,position) VALUES (?1,?2,?3)",
                    )
                    .map_err(sql_error)?,
            )
        };
        for (position, constituent) in observation.constituent_ids.iter().enumerate() {
            insert_stmt
                .execute(params![
                    observation.id.as_str(),
                    constituent.as_str(),
                    usize_to_i64(position)?
                ])
                .map_err(sql_error)?;
        }
    }
    Ok(())
}
