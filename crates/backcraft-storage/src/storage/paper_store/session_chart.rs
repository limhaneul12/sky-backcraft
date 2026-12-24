//! Bounded read of one paper session's chart: the stored candles its events referenced, and
//! its fills. Candles come from `candle_observations` by the referenced observation id, never
//! by market/interval slot, so a bar the session never saw cannot appear.

use super::{Store, enum_text, json_error, load_session_view, sql_error};
use crate::storage::market::observation::validate_observation_identity;
use backcraft_contracts::{
    CandleInterval, CandleObservation, ContentHash, EpisodeRecord, EpisodeStatus, FillId,
    FillRecord, LabError, MAX_SESSION_CHART_CANDLES, MAX_SESSION_CHART_NATIVE_CANDLES, MarketId,
    ObservationId, PaperSessionId, PaperSessionState, SignedAmount, UtcTimestamp,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};

/// Which referenced bars a paper chart reads.
#[derive(Debug, Clone, Copy)]
pub enum PaperChartWindow {
    /// The newest `max_candles` bars whose close is at or before `end` (any when `None`).
    Recent {
        max_candles: u32,
        end: Option<UtcTimestamp>,
    },
    /// The whole session, up to [`MAX_SESSION_CHART_NATIVE_CANDLES`] newest native bars.
    Session,
}

/// The chart facts of one market of a paper session.
#[derive(Debug)]
pub struct PaperSessionChartSource {
    pub market: MarketId,
    /// Every market of the session, in session order.
    pub markets: Vec<MarketId>,
    pub interval: CandleInterval,
    pub state: PaperSessionState,
    /// Native observations, ascending by open time.
    pub observations: Vec<CandleObservation>,
    /// Referenced observations no longer in storage; they are left out, never filled.
    pub missing_candles: usize,
    /// The session referenced bars older than the first one read.
    pub has_older: bool,
    pub fills: Vec<FillRecord>,
    /// The closing fill of each closed round trip, with that round trip's stored net P&L.
    pub closing_fills: BTreeMap<FillId, SignedAmount>,
}

impl Store {
    /// The distinct candles the session's events referenced for `market` (its first market
    /// when `None`) and decision interval within `window`, that market's fills and the stored
    /// net result of each closed round trip.
    ///
    /// # Errors
    /// `InvalidConfig` for an unknown session, a market the session does not trade or a
    /// zero/over-cap count, `ResourceLimit` past `max_fills`, and `DataCorrupt` when a stored
    /// candle does not match its reference.
    pub fn paper_session_chart_source(
        &self,
        session_id: &PaperSessionId,
        market: Option<&str>,
        window: PaperChartWindow,
        max_fills: usize,
    ) -> Result<PaperSessionChartSource, LabError> {
        let (wanted, end) = match window {
            PaperChartWindow::Recent { max_candles, end } => {
                if !(1..=MAX_SESSION_CHART_CANDLES).contains(&max_candles) {
                    return Err(LabError::InvalidConfig(format!(
                        "session chart candle count must be 1..={MAX_SESSION_CHART_CANDLES}"
                    )));
                }
                let wanted = usize::try_from(max_candles).map_err(|_| {
                    LabError::InvalidConfig("session chart candle count is too large".into())
                })?;
                (wanted, end)
            }
            PaperChartWindow::Session => (MAX_SESSION_CHART_NATIVE_CANDLES, None),
        };
        let session = load_session_view(&self.connection, session_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown paper session: {}", session_id.as_str()))
        })?;
        let markets = session
            .markets
            .iter()
            .map(|snapshot| snapshot.market.clone())
            .collect::<Vec<_>>();
        let market = chart_market(&markets, market)?;
        let interval = session.decision_interval;
        let referenced =
            load_referenced_candles(&self.connection, session_id, &market, interval, wanted, end)?;
        let (fills, closing_fills) =
            load_market_fills(&self.connection, session_id, &market, max_fills)?;
        Ok(PaperSessionChartSource {
            market,
            markets,
            interval,
            state: session.state,
            observations: referenced.observations,
            missing_candles: referenced.missing,
            has_older: referenced.has_older,
            fills,
            closing_fills,
        })
    }
}

/// The requested market when the session trades it, else the session's first market.
fn chart_market(markets: &[MarketId], requested: Option<&str>) -> Result<MarketId, LabError> {
    let Some(requested) = requested else {
        return markets
            .first()
            .cloned()
            .ok_or_else(|| LabError::DataCorrupt("paper session has no market".into()));
    };
    markets
        .iter()
        .find(|market| market.code() == requested)
        .cloned()
        .ok_or_else(|| {
            let allowed = markets.iter().map(MarketId::code).collect::<Vec<_>>();
            LabError::InvalidConfig(format!(
                "market {requested} is not traded by this paper session; allowed: {}",
                allowed.join(", ")
            ))
        })
}

struct ReferencedCandles {
    observations: Vec<CandleObservation>,
    missing: usize,
    has_older: bool,
}

fn load_referenced_candles(
    connection: &Connection,
    session_id: &PaperSessionId,
    market: &MarketId,
    interval: CandleInterval,
    wanted: usize,
    end: Option<UtcTimestamp>,
) -> Result<ReferencedCandles, LabError> {
    let mut references = Vec::new();
    let mut seen = BTreeSet::new();
    let mut has_older = false;
    {
        // Newest first; stops at the first distinct reference past the ones wanted.
        let mut statement = connection
            .prepare(
                "SELECT json_extract(event_json,'$.candle.observation_id'), \
                        json_extract(event_json,'$.candle.content_digest'), \
                        json_extract(event_json,'$.candle.close_time') \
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
        while let Some(row) = rows.next().map_err(sql_error)? {
            // Compared as instants: stored and requested text may differ in precision.
            if let Some(end) = end
                && UtcTimestamp::parse_rfc3339(&row.get::<_, String>(2).map_err(sql_error)?)? > end
            {
                continue;
            }
            let id = ObservationId::new(row.get::<_, String>(0).map_err(sql_error)?)?;
            if seen.contains(&id) {
                continue;
            }
            if references.len() == wanted {
                has_older = true;
                break;
            }
            let digest = ContentHash::try_from(row.get::<_, String>(1).map_err(sql_error)?)?;
            seen.insert(id.clone());
            references.push((id, digest));
        }
    }
    let mut statement = connection
        .prepare("SELECT observation_json FROM candle_observations WHERE id=?1")
        .map_err(sql_error)?;
    let mut observations = Vec::with_capacity(references.len());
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
        observations.push(observation);
    }
    observations.sort_by_key(|observation| observation.candle.open_time_utc);
    Ok(ReferencedCandles {
        observations,
        missing,
        has_older,
    })
}

/// The market's fills and, for every closed round trip, its last fill keyed to the round trip's
/// stored net result, read in one pass over the market's events.
fn load_market_fills(
    connection: &Connection,
    session_id: &PaperSessionId,
    market: &MarketId,
    max_fills: usize,
) -> Result<(Vec<FillRecord>, BTreeMap<FillId, SignedAmount>), LabError> {
    let mut statement = connection
        .prepare(
            "SELECT json_extract(event_json,'$.fills'), json_extract(event_json,'$.episodes') \
             FROM paper_session_events \
             WHERE session_id=?1 AND market=?2 \
               AND (json_array_length(event_json,'$.fills')>0 \
                    OR json_array_length(event_json,'$.episodes')>0) \
             ORDER BY sequence",
        )
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![session_id.as_str(), market.code()])
        .map_err(sql_error)?;
    let mut fills = Vec::new();
    let mut closing = BTreeMap::new();
    // Episode -> its closing fill; a repeated episode gets no label at all, since the overview
    // refuses such a session (PAPER_DUPLICATE_CLOSED_EPISODE) and either net may be the wrong one.
    let mut closed = BTreeMap::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        if let Some(json) = row.get::<_, Option<String>>(0).map_err(sql_error)? {
            fills.extend(serde_json::from_str::<Vec<FillRecord>>(&json).map_err(json_error)?);
            if fills.len() > max_fills {
                return Err(LabError::ResourceLimit(format!(
                    "paper session has more than {max_fills} fills; the chart refuses to drop markers"
                )));
            }
        }
        let Some(json) = row.get::<_, Option<String>>(1).map_err(sql_error)? else {
            continue;
        };
        for episode in serde_json::from_str::<Vec<EpisodeRecord>>(&json).map_err(json_error)? {
            if episode.status == EpisodeStatus::Closed
                && let Some(last) = episode.fill_ids.last()
            {
                if let Some(earlier) = closed.insert(episode.episode_id.clone(), last.clone()) {
                    closing.remove(&earlier);
                } else {
                    closing.insert(last.clone(), episode.net_realized);
                }
            }
        }
        if closed.len() > max_fills {
            return Err(LabError::ResourceLimit(format!(
                "paper session has more than {max_fills} closed round trips"
            )));
        }
    }
    Ok((fills, closing))
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        AssetQuantity, CandleRecord, PriceKrw, QuoteAmount, observation_digest,
    };
    use rust_decimal::Decimal;

    fn observation(minute: u32) -> Result<CandleObservation, LabError> {
        market_observation("KRW-BTC", minute)
    }

    fn market_observation(market: &str, minute: u32) -> Result<CandleObservation, LabError> {
        let open = UtcTimestamp::parse_rfc3339(&format!("2026-12-01T00:{minute:02}:00Z"))?;
        let close = UtcTimestamp::parse_rfc3339(&format!("2026-12-01T00:{:02}:00Z", minute + 1))?;
        let price = PriceKrw::new(Decimal::from(100 + minute))?;
        let candle = CandleRecord {
            market: market.into(),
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
                    "close_time": bar.candle.close_time_utc,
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

        let read = load_referenced_candles(
            &connection,
            &session_id,
            &market,
            CandleInterval::M1,
            3,
            None,
        )?;

        // Newest three distinct references are minutes 3, 2, 1; minute 2 is gone; 0 is older.
        assert_eq!(read.missing, 1);
        assert!(read.has_older);

        // A window ending at minute 1's close pages back past the newer references.
        let paged = load_referenced_candles(
            &connection,
            &session_id,
            &market,
            CandleInterval::M1,
            1,
            Some(bars[1].candle.close_time_utc),
        )?;
        assert_eq!(paged.observations[0].id, bars[1].id);
        assert!(paged.has_older);
        assert_eq!(
            read.observations
                .iter()
                .map(|o| o.candle.open_time_utc)
                .collect::<Vec<_>>(),
            vec![bars[1].candle.open_time_utc, bars[3].candle.open_time_utc]
        );
        Ok(())
    }

    #[test]
    fn chart_selects_a_named_market_and_refuses_one_the_session_does_not_trade()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE paper_session_events(session_id TEXT, sequence INTEGER, market TEXT,
                event_json TEXT, PRIMARY KEY(session_id, sequence));
             CREATE TABLE candle_observations(id TEXT PRIMARY KEY, observation_json TEXT);",
        )?;
        let session_id = PaperSessionId::new("chart-markets")?;
        let markets = vec![
            MarketId::parse_upbit("KRW-BTC")?,
            MarketId::parse_upbit("KRW-ETH")?,
        ];
        for (sequence, market) in [(1, "KRW-BTC"), (2, "KRW-ETH")] {
            let bar = market_observation(market, 0)?;
            let event = serde_json::json!({
                "candle": {
                    "observation_id": bar.id,
                    "interval": "m1",
                    "content_digest": bar.content_digest,
                },
                // Only the first market carries a fill row, and it is not a valid `FillRecord`:
                // reading it at all fails, so an Ok read proves the other market's rows are skipped.
                "fills": if market == "KRW-BTC" { serde_json::json!([{}]) } else { serde_json::json!([]) },
            });
            connection.execute(
                "INSERT INTO paper_session_events VALUES (?1,?2,?3,?4)",
                params![session_id.as_str(), sequence, market, event.to_string()],
            )?;
            connection.execute(
                "INSERT INTO candle_observations VALUES (?1,?2)",
                params![bar.id.as_str(), serde_json::to_string(&bar)?],
            )?;
        }

        assert_eq!(chart_market(&markets, None)?, markets[0]);
        let selected = chart_market(&markets, Some("KRW-ETH"))?;
        assert_eq!(selected, markets[1]);
        let read = load_referenced_candles(
            &connection,
            &session_id,
            &selected,
            CandleInterval::M1,
            10,
            None,
        )?;
        assert_eq!(read.missing, 0);
        assert_eq!(
            read.observations
                .iter()
                .map(|o| o.candle.market.as_str())
                .collect::<Vec<_>>(),
            vec!["KRW-ETH"]
        );
        assert!(
            load_market_fills(&connection, &session_id, &selected, 10)?
                .0
                .is_empty()
        );
        assert!(load_market_fills(&connection, &session_id, &markets[0], 10).is_err());

        let Err(LabError::InvalidConfig(message)) = chart_market(&markets, Some("KRW-XRP")) else {
            panic!("an untraded market must be refused");
        };
        assert!(message.contains("KRW-BTC, KRW-ETH"), "{message}");
        Ok(())
    }

    fn fill_json(id: &str, side: &str, qty: &str) -> serde_json::Value {
        let at = "2026-12-01T00:01:00Z";
        serde_json::json!({
            "context": { "run_id": "chart-run", "model_id": "chart-model", "market": "KRW-BTC",
                "event_seq": 1, "accounting_event_time": at },
            "fill_id": id, "order_id": format!("order-{id}"), "episode_id": "chart-episode",
            "side": side, "price": "100", "qty": qty, "notional": "100", "fee": "0.05",
            "fee_bps": "5", "fee_currency": "KRW", "timing": { "kind": "EXACT", "at": at },
            "source_bar_id": "chart-bar", "liquidity_source_bar_id": "chart-bar",
            "liquidity_source_close_time": at, "decision_reference": "100",
            "bar_open_proxy": "100", "arrival_mid": null, "arrival_mid_null_reason": "NONE",
            "adverse_slippage_bps": "0", "price_cost_attribution": "0",
            "liquidity_role_assumption": "SIMULATED", "execution_origin": "SIMULATED",
            "fill_observed": false, "model_version": "fixture",
            "artificial_terminal_exit": false, "accounting_mark_seq": 1,
        })
    }

    fn episode_json(status: &str, fill_ids: &[&str], net: &str) -> serde_json::Value {
        let at = "2026-12-01T00:01:00Z";
        serde_json::json!({
            "episode_id": "chart-episode", "run_id": "chart-run", "model_id": "chart-model",
            "market": "KRW-BTC", "status": status, "opened_at": at,
            "closed_at": (status == "CLOSED").then_some(at), "fill_ids": fill_ids,
            "order_ids": [], "buy_vwap": "100", "sell_vwap": null, "max_qty": "1",
            "time_weighted_avg_qty": "1", "holding_seconds": 60, "realized_price_pnl": net,
            "fees": "0", "net_realized": net, "residual_basis": "0", "residual_qty": "0",
            "marked_unrealized": "0", "exit_reason": null, "start_equity": "1000",
            "mae_amount": "0", "mfe_amount": "0", "mae_pct_of_start_equity": "0",
            "mfe_pct_of_start_equity": "0", "time_to_mae_seconds": 0, "time_to_mfe_seconds": 0,
            "sampling_definition": "fixture", "exit_peak_giveback": "0",
        })
    }

    #[test]
    fn a_round_trip_with_two_exits_puts_its_whole_net_result_on_the_last_exit_only()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE paper_session_events(session_id TEXT, sequence INTEGER, market TEXT,
                event_json TEXT, PRIMARY KEY(session_id, sequence));",
        )?;
        let session_id = PaperSessionId::new("chart-exits")?;
        // Buy, a partial exit while the round trip is still open, then the final exit.
        for (sequence, fill, episode) in [
            (
                1,
                fill_json("f1", "BUY", "1"),
                episode_json("OPEN", &["f1"], "0"),
            ),
            (
                2,
                fill_json("f2", "SELL", "0.4"),
                episode_json("OPEN", &["f1", "f2"], "3"),
            ),
            (
                3,
                fill_json("f3", "SELL", "0.6"),
                episode_json("CLOSED", &["f1", "f2", "f3"], "7.25"),
            ),
        ] {
            let event = serde_json::json!({ "fills": [fill], "episodes": [episode] });
            connection.execute(
                "INSERT INTO paper_session_events VALUES (?1,?2,'KRW-BTC',?3)",
                params![session_id.as_str(), sequence, event.to_string()],
            )?;
        }

        let (fills, closing) = load_market_fills(
            &connection,
            &session_id,
            &MarketId::parse_upbit("KRW-BTC")?,
            10,
        )?;

        assert_eq!(fills.len(), 3);
        assert_eq!(
            closing
                .iter()
                .map(|(id, net)| (id.as_str().to_owned(), net.get().to_string()))
                .collect::<Vec<_>>(),
            [("f3".to_owned(), "7.25".to_owned())]
        );

        // The same round trip stored closed again with another net: neither is labelled.
        let event = serde_json::json!({
            "fills": [], "episodes": [episode_json("CLOSED", &["f1", "f2", "f3"], "9")],
        });
        connection.execute(
            "INSERT INTO paper_session_events VALUES (?1,4,'KRW-BTC',?2)",
            params![session_id.as_str(), event.to_string()],
        )?;
        let (_, closing) = load_market_fills(
            &connection,
            &session_id,
            &MarketId::parse_upbit("KRW-BTC")?,
            10,
        )?;
        assert!(closing.is_empty());
        Ok(())
    }
}
