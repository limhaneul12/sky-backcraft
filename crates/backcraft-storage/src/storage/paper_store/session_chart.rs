//! Bounded read of one paper session's chart: the stored candles its events referenced, and
//! its fills. Candles come from `candle_observations` by the referenced observation id, never
//! by market/interval slot, so a bar the session never saw cannot appear.

use super::{Store, enum_text, json_error, load_session_view, sql_error};
use crate::storage::observation::validate_observation_identity;
use backcraft_contracts::{
    CandleInterval, CandleObservation, CandleRecord, ContentHash, FillRecord, LabError,
    MAX_SESSION_CHART_CANDLES, MarketId, ObservationId, PaperSessionId,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

/// The chart facts of a paper session's first market.
#[derive(Debug)]
pub struct PaperSessionChartSource {
    pub market: MarketId,
    pub interval: CandleInterval,
    pub market_count: usize,
    /// Ascending by open time.
    pub candles: Vec<CandleRecord>,
    /// Referenced observations no longer in storage; they are left out, never filled.
    pub missing_candles: usize,
    pub fills: Vec<FillRecord>,
}

impl Store {
    /// The newest `max_candles` distinct candles the session's events referenced for its first
    /// market and decision interval, and that market's fills.
    ///
    /// # Errors
    /// `InvalidConfig` for an unknown session or a zero/over-cap count, `ResourceLimit` past
    /// `max_fills`, and `DataCorrupt` when a stored candle does not match its reference.
    pub fn paper_session_chart_source(
        &self,
        session_id: &PaperSessionId,
        max_candles: u32,
        max_fills: usize,
    ) -> Result<PaperSessionChartSource, LabError> {
        if !(1..=MAX_SESSION_CHART_CANDLES).contains(&max_candles) {
            return Err(LabError::InvalidConfig(format!(
                "session chart candle count must be 1..={MAX_SESSION_CHART_CANDLES}"
            )));
        }
        let session = load_session_view(&self.connection, session_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown paper session: {}", session_id.as_str()))
        })?;
        let market = session
            .markets
            .first()
            .map(|snapshot| snapshot.market.clone())
            .ok_or_else(|| LabError::DataCorrupt("paper session has no market".into()))?;
        let interval = session.decision_interval;
        let (candles, missing_candles) =
            load_referenced_candles(&self.connection, session_id, &market, interval, max_candles)?;
        let fills = load_market_fills(&self.connection, session_id, &market, max_fills)?;
        Ok(PaperSessionChartSource {
            market,
            interval,
            market_count: session.markets.len(),
            candles,
            missing_candles,
            fills,
        })
    }
}

fn load_referenced_candles(
    connection: &Connection,
    session_id: &PaperSessionId,
    market: &MarketId,
    interval: CandleInterval,
    max_candles: u32,
) -> Result<(Vec<CandleRecord>, usize), LabError> {
    let wanted = usize::try_from(max_candles)
        .map_err(|_| LabError::InvalidConfig("session chart candle count is too large".into()))?;
    let mut references = Vec::new();
    let mut seen = BTreeSet::new();
    {
        // Newest first; stops reading as soon as enough distinct observations are found.
        let mut statement = connection
            .prepare(
                "SELECT json_extract(event_json,'$.candle.observation_id'), \
                        json_extract(event_json,'$.candle.content_digest') \
                 FROM paper_session_events \
                 WHERE session_id=?1 AND market=?2 \
                   AND json_extract(event_json,'$.candle.interval')=?3 \
                 ORDER BY sequence DESC",
            )
            .map_err(sql_error)?;
        let mut rows = statement
            .query(params![
                session_id.as_str(),
                market.code(),
                enum_text(&interval)?
            ])
            .map_err(sql_error)?;
        while references.len() < wanted
            && let Some(row) = rows.next().map_err(sql_error)?
        {
            let id = ObservationId::new(row.get::<_, String>(0).map_err(sql_error)?)?;
            let digest = ContentHash::try_from(row.get::<_, String>(1).map_err(sql_error)?)?;
            if seen.insert(id.clone()) {
                references.push((id, digest));
            }
        }
    }
    let mut statement = connection
        .prepare("SELECT observation_json FROM candle_observations WHERE id=?1")
        .map_err(sql_error)?;
    let mut candles = Vec::with_capacity(references.len());
    let mut missing = 0_usize;
    for (id, digest) in references {
        let Some(json) = statement
            .query_row([id.as_str()], |row| row.get::<_, String>(0))
            .optional()
            .map_err(sql_error)?
        else {
            missing += 1;
            continue;
        };
        let observation: CandleObservation = serde_json::from_str(&json).map_err(json_error)?;
        validate_observation_identity(&observation)
            .map_err(|_| LabError::DataCorrupt("stored paper candle identity mismatch".into()))?;
        if observation.id != id
            || observation.content_digest != digest
            || observation.candle.market != market.code()
            || observation.candle.interval != interval
        {
            return Err(LabError::DataCorrupt(
                "stored paper candle differs from the session's reference".into(),
            ));
        }
        candles.push(observation.candle);
    }
    candles.sort_by_key(|candle| candle.open_time_utc);
    Ok((candles, missing))
}

fn load_market_fills(
    connection: &Connection,
    session_id: &PaperSessionId,
    market: &MarketId,
    max_fills: usize,
) -> Result<Vec<FillRecord>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT json_extract(event_json,'$.fills') FROM paper_session_events \
             WHERE session_id=?1 AND market=?2 AND json_array_length(event_json,'$.fills')>0 \
             ORDER BY sequence",
        )
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![session_id.as_str(), market.code()])
        .map_err(sql_error)?;
    let mut fills = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let json: String = row.get(0).map_err(sql_error)?;
        fills.extend(serde_json::from_str::<Vec<FillRecord>>(&json).map_err(json_error)?);
        if fills.len() > max_fills {
            return Err(LabError::ResourceLimit(format!(
                "paper session has more than {max_fills} fills; the chart refuses to drop markers"
            )));
        }
    }
    Ok(fills)
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        AssetQuantity, PriceKrw, QuoteAmount, UtcTimestamp, observation_digest,
    };
    use rust_decimal::Decimal;

    fn observation(minute: u32) -> Result<CandleObservation, LabError> {
        let open = UtcTimestamp::parse_rfc3339(&format!("2026-12-01T00:{minute:02}:00Z"))?;
        let close = UtcTimestamp::parse_rfc3339(&format!("2026-12-01T00:{:02}:00Z", minute + 1))?;
        let price = PriceKrw::new(Decimal::from(100 + minute))?;
        let candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::M1,
            open_time_utc: open,
            close_time_utc: close,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: AssetQuantity::new(Decimal::ONE)?,
            quote_turnover: QuoteAmount::new(Decimal::from(100 + minute))?,
            completed: true,
        };
        let content_digest = observation_digest(&candle)?;
        Ok(CandleObservation {
            id: ObservationId::from_seed(content_digest.as_str()),
            candle,
            content_digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        })
    }

    #[test]
    fn chart_keeps_newest_distinct_references_ascending_and_never_fills_a_missing_candle()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE paper_session_events(session_id TEXT, sequence INTEGER, market TEXT,
                event_json TEXT, PRIMARY KEY(session_id, sequence));
             CREATE TABLE candle_observations(id TEXT PRIMARY KEY, observation_json TEXT);",
        )?;
        let session_id = PaperSessionId::new("chart-fixture")?;
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let bars = (0..4).map(observation).collect::<Result<Vec<_>, _>>()?;
        // Minute 3 is referenced twice (processed, then recovery); minute 2 was pruned.
        for (sequence, bar) in [
            (1, &bars[0]),
            (2, &bars[1]),
            (3, &bars[2]),
            (4, &bars[3]),
            (5, &bars[3]),
        ] {
            let event = serde_json::json!({
                "candle": {
                    "observation_id": bar.id,
                    "interval": "m1",
                    "content_digest": bar.content_digest,
                },
                "fills": [],
            });
            connection.execute(
                "INSERT INTO paper_session_events VALUES (?1,?2,'KRW-BTC',?3)",
                params![session_id.as_str(), sequence, event.to_string()],
            )?;
        }
        for bar in [&bars[0], &bars[1], &bars[3]] {
            connection.execute(
                "INSERT INTO candle_observations VALUES (?1,?2)",
                params![bar.id.as_str(), serde_json::to_string(bar)?],
            )?;
        }

        let (candles, missing) =
            load_referenced_candles(&connection, &session_id, &market, CandleInterval::M1, 3)?;

        // Newest three distinct references are minutes 3, 2, 1; minute 2 is gone.
        assert_eq!(missing, 1);
        assert_eq!(
            candles.iter().map(|c| c.open_time_utc).collect::<Vec<_>>(),
            vec![bars[1].candle.open_time_utc, bars[3].candle.open_time_utc]
        );
        Ok(())
    }
}
