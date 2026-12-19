//! Bounded read of the paper book's intraday P&L per KST day.
//!
//! A mark is dated by its `context.accounting_event_time`, the clock the session snapshot
//! verifies `last_account_mark_at` against; `occurred_at_utc` is only a coarse prefilter.
//! Every market of a paper session runs its own cash account, so each series is one
//! `(session, market)` and session and book P&L are sums over those series.

use super::{Store, sql_error};
use backcraft_contracts::{
    FillRecord, FillTiming, LabError, PnlWaveformDay, PnlWaveformFill, PnlWaveformPoint,
    QuoteAmount, SignedAmount, UtcTimestamp,
};
use chrono::Timelike;
use rusqlite::{Connection, Statement, params};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

const KST_OFFSET_SECONDS: i64 = 9 * 3_600;
/// Marks are accounted at simulated bar time, at or before the row's `occurred_at_utc` (the
/// candle close); the text prefilter still reaches back one day so it can never drop a mark that
/// belongs to the window.
const PREFILTER_SLACK_SECONDS: i64 = 86_400;
/// Rows scanned back from a series' first bucket to find its opening mark.
const MAX_OPEN_LOOKBACK_ROWS: i64 = 64;

/// Last mark per `(session, market, KST day, 5-minute bucket)`. A bucket whose last mark is
/// malformed is skipped whole and counted; rows whose mark time does not parse fall into a NULL
/// day group and are only counted.
const BUCKET_SQL: &str = "\
    SELECT session_id, market, date(kst_s, 'unixepoch') AS day, \
           (kst_s % 86400) / 300 * 5 AS minute, MAX(sequence), equity, COUNT(*) \
    FROM ( \
        SELECT session_id, market, sequence, \
               json_extract(event_json, '$.account_marks[#-1].equity') AS equity, \
               unixepoch(json_extract(event_json, \
                   '$.account_marks[#-1].context.accounting_event_time')) + 32400 AS kst_s \
        FROM paper_session_events \
        WHERE occurred_at_utc >= ?1 AND json_array_length(event_json, '$.account_marks') > 0 \
    ) \
    WHERE kst_s IS NULL OR kst_s >= ?2 \
    GROUP BY session_id, market, day, minute \
    ORDER BY session_id, market, day, minute";

const OPEN_SQL: &str = "\
    SELECT json_extract(event_json, '$.account_marks[#-1].equity'), \
           unixepoch(json_extract(event_json, '$.account_marks[#-1].context.accounting_event_time')) \
    FROM paper_session_events \
    WHERE session_id = ?1 AND market = ?2 AND sequence < ?3 \
      AND json_array_length(event_json, '$.account_marks') > 0 \
    ORDER BY sequence DESC LIMIT ?4";

const FILLS_SQL: &str = "\
    SELECT session_id, json_extract(event_json, '$.fills') FROM paper_session_events \
    WHERE occurred_at_utc >= ?1 AND json_array_length(event_json, '$.fills') > 0 \
    ORDER BY occurred_at_utc DESC, sequence DESC";

/// The paper book's P&L waveform from `window_start` (a KST midnight) onward.
#[derive(Debug)]
pub struct PaperPnlWaveformSource {
    /// Oldest first; only days with at least one mark.
    pub days: Vec<PnlWaveformDay>,
    pub session_count: u32,
    /// Sum of every series' newest mark equity; `None` when the window has no mark.
    pub latest_equity: Option<QuoteAmount>,
    /// Mark or fill rows skipped because a needed field was missing or did not parse.
    pub skipped_rows: usize,
    /// Older fills were dropped to keep the newest `max_fills`.
    pub fills_capped: bool,
}

struct Bucket {
    day: String,
    minute: u16,
    sequence: i64,
    equity: Decimal,
}

impl Store {
    /// Intraday P&L per KST day for every paper session, plus the window's newest fills.
    ///
    /// # Errors
    /// Storage failures, and `DataCorrupt` when exact decimal arithmetic overflows.
    pub fn paper_pnl_waveform(
        &self,
        window_start: UtcTimestamp,
        max_fills: usize,
    ) -> Result<PaperPnlWaveformSource, LabError> {
        pnl_waveform(&self.connection, window_start, max_fills)
    }
}

fn pnl_waveform(
    connection: &Connection,
    window_start: UtcTimestamp,
    max_fills: usize,
) -> Result<PaperPnlWaveformSource, LabError> {
    let start_seconds = window_start.0.timestamp();
    let prefilter =
        UtcTimestamp(window_start.0 - chrono::Duration::seconds(PREFILTER_SLACK_SECONDS))
            .to_string();
    let mut skipped_rows = 0_usize;
    let series = load_buckets(connection, &prefilter, start_seconds, &mut skipped_rows)?;

    let mut by_day = DayBuckets::new();
    let mut sessions = BTreeSet::new();
    let mut latest_equity: Option<Decimal> = None;
    let mut open_statement = connection.prepare(OPEN_SQL).map_err(sql_error)?;
    for (index, ((session, market), buckets)) in series.iter().enumerate() {
        let Some(first) = buckets.first() else {
            continue;
        };
        let mut carry = opening_equity(
            &mut open_statement,
            session,
            market,
            first.sequence,
            start_seconds,
            &mut skipped_rows,
        )?;
        let mut day_open: Option<(&str, Decimal)> = None;
        for bucket in buckets {
            let open = match day_open {
                Some((day, open)) if day == bucket.day => open,
                _ => {
                    let open = carry.unwrap_or(bucket.equity);
                    day_open = Some((&bucket.day, open));
                    open
                }
            };
            let pnl = checked(bucket.equity.checked_sub(open))?;
            by_day
                .entry(bucket.day.clone())
                .or_default()
                .entry(bucket.minute)
                .or_default()
                .push((index, pnl));
            carry = Some(bucket.equity);
        }
        sessions.insert(session.as_str());
        if let Some(last) = carry {
            latest_equity = Some(checked(
                latest_equity.unwrap_or_default().checked_add(last),
            )?);
        }
    }

    let mut days = day_curves(by_day)?;

    let (fills, fills_capped) = window_fills(
        connection,
        &prefilter,
        window_start,
        max_fills,
        &mut skipped_rows,
    )?;
    for (day_kst, fill) in fills {
        // A fill comes with an after-fill mark, so its day exists unless that mark was skipped.
        if let Some(day) = days.iter_mut().find(|day| day.day_kst == day_kst) {
            day.fills.push(fill);
        } else {
            skipped_rows = skipped_rows.saturating_add(1);
        }
    }
    for day in &mut days {
        day.fills.sort_by_key(|fill| fill.time_utc);
    }

    Ok(PaperPnlWaveformSource {
        days,
        session_count: u32::try_from(sessions.len()).unwrap_or(u32::MAX),
        latest_equity: latest_equity.map(QuoteAmount::new).transpose()?,
        skipped_rows,
        fills_capped,
    })
}

type Series = BTreeMap<(String, String), Vec<Bucket>>;
/// KST day -> bucket minute -> (series index, series P&L at the bucket end).
type DayBuckets = BTreeMap<String, BTreeMap<u16, Vec<(usize, Decimal)>>>;

/// Bucket rows per `(session, market)`, ascending by day and minute.
fn load_buckets(
    connection: &Connection,
    prefilter: &str,
    start_seconds: i64,
    skipped_rows: &mut usize,
) -> Result<Series, LabError> {
    let mut series = Series::new();
    let mut statement = connection.prepare(BUCKET_SQL).map_err(sql_error)?;
    let mut rows = statement
        .query(params![prefilter, start_seconds + KST_OFFSET_SECONDS])
        .map_err(sql_error)?;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let session = row.get::<_, String>(0).map_err(sql_error)?;
        let market = row.get::<_, Option<String>>(1).ok().flatten();
        let day = row.get::<_, Option<String>>(2).ok().flatten();
        let minute = row
            .get::<_, Option<i64>>(3)
            .ok()
            .flatten()
            .and_then(|minute| u16::try_from(minute).ok());
        let sequence = row.get::<_, i64>(4).map_err(sql_error)?;
        let equity = decimal_text(row.get::<_, Option<String>>(5).ok().flatten());
        let (Some(market), Some(day), Some(minute), Some(equity)) = (market, day, minute, equity)
        else {
            let count = row.get::<_, i64>(6).map_err(sql_error)?;
            *skipped_rows = skipped_rows.saturating_add(usize::try_from(count).unwrap_or(1));
            continue;
        };
        series.entry((session, market)).or_default().push(Bucket {
            day,
            minute,
            sequence,
            equity,
        });
    }
    Ok(series)
}

/// One curve per KST day: per bucket, the sum of each series' latest P&L that day.
fn day_curves(by_day: DayBuckets) -> Result<Vec<PnlWaveformDay>, LabError> {
    let mut days = Vec::with_capacity(by_day.len());
    for (day_kst, minutes) in by_day {
        let mut current: BTreeMap<usize, Decimal> = BTreeMap::new();
        let mut points = Vec::with_capacity(minutes.len());
        for (minute, updates) in minutes {
            current.extend(updates);
            let mut total = Decimal::ZERO;
            for pnl in current.values() {
                total = checked(total.checked_add(*pnl))?;
            }
            points.push(PnlWaveformPoint {
                minute,
                pnl_krw: SignedAmount::new(total)?,
            });
        }
        let pnl_krw = points
            .last()
            .map_or(SignedAmount::new(Decimal::ZERO), |point| Ok(point.pnl_krw))?;
        days.push(PnlWaveformDay {
            day_kst,
            pnl_krw,
            points,
            fills: Vec::new(),
        });
    }
    Ok(days)
}

/// The series' last mark equity strictly before the window; with none, its earliest mark in the
/// first bucket, since the bucket row only carries the bucket's last mark.
fn opening_equity(
    statement: &mut Statement<'_>,
    session: &str,
    market: &str,
    first_sequence: i64,
    start_seconds: i64,
    skipped_rows: &mut usize,
) -> Result<Option<Decimal>, LabError> {
    let mut rows = statement
        .query(params![
            session,
            market,
            first_sequence,
            MAX_OPEN_LOOKBACK_ROWS
        ])
        .map_err(sql_error)?;
    let mut earliest_in_window = None;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let at = row.get::<_, Option<i64>>(1).ok().flatten();
        let equity = decimal_text(row.get::<_, Option<String>>(0).ok().flatten());
        match (at, equity) {
            (Some(at), Some(equity)) if at < start_seconds => return Ok(Some(equity)),
            (Some(_), Some(equity)) => earliest_in_window = Some(equity),
            _ => *skipped_rows = skipped_rows.saturating_add(1),
        }
    }
    Ok(earliest_in_window)
}

/// Newest-first fills accounted at or after `window_start`, keyed by KST day.
fn window_fills(
    connection: &Connection,
    prefilter: &str,
    window_start: UtcTimestamp,
    max_fills: usize,
    skipped_rows: &mut usize,
) -> Result<(Vec<(String, PnlWaveformFill)>, bool), LabError> {
    let mut statement = connection.prepare(FILLS_SQL).map_err(sql_error)?;
    let mut rows = statement.query(params![prefilter]).map_err(sql_error)?;
    let mut fills = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let session_id = row.get::<_, String>(0).map_err(sql_error)?;
        let Some(records) = row
            .get::<_, Option<String>>(1)
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str::<Vec<FillRecord>>(&json).ok())
        else {
            *skipped_rows = skipped_rows.saturating_add(1);
            continue;
        };
        for record in records.into_iter().rev() {
            // Same placement as the session chart markers.
            let time_utc = match record.timing {
                FillTiming::Exact { at } => at,
                FillTiming::Interval { accounting_at, .. } => accounting_at,
            };
            if time_utc < window_start {
                continue;
            }
            if fills.len() == max_fills {
                return Ok((fills, true));
            }
            let kst = time_utc.0 + chrono::Duration::seconds(KST_OFFSET_SECONDS);
            let minute = u16::try_from(kst.hour() * 60 + kst.minute())
                .map_err(|_| LabError::Internal("minute of day exceeds u16".into()))?;
            fills.push((
                kst.format("%Y-%m-%d").to_string(),
                PnlWaveformFill {
                    minute,
                    time_utc,
                    session_id: session_id.clone(),
                    market: record.context.market.code(),
                    side: record.side,
                    price: record.price,
                    quantity: record.qty,
                },
            ));
        }
    }
    Ok((fills, false))
}

fn decimal_text(text: Option<String>) -> Option<Decimal> {
    text.and_then(|text| Decimal::from_str_exact(&text).ok())
}

fn checked(value: Option<Decimal>) -> Result<Decimal, LabError> {
    value.ok_or_else(|| LabError::DataCorrupt("paper P&L waveform decimal overflow".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// `(side, price, quantity, accounted at)`; SELL fills use interval timing.
    type FillSpec = (&'static str, &'static str, &'static str, &'static str);
    type Row = (
        &'static str,
        i64,
        &'static str,
        Option<&'static str>,
        &'static [FillSpec],
    );

    // Window opens at KST 2026-12-02 00:00 = UTC 2026-12-01T15:00:00Z.
    const ROWS: [Row; 12] = [
        // KST 12-01 23:58 and 23:59:30: before the window; the later one is A's open.
        ("A", 1, "1000", Some("2026-12-01T14:58:00Z"), &[]),
        ("A", 2, "1010", Some("2026-12-01T14:59:30Z"), &[]),
        // KST 12-02 bucket 00:00 keeps its last mark (1030).
        ("A", 3, "1020", Some("2026-12-01T15:01:00Z"), &[]),
        ("A", 4, "1030", Some("2026-12-01T15:04:00.250Z"), &[]),
        // A is silent in bucket 00:05 and must carry +20 there.
        ("A", 5, "1005", Some("2026-12-01T15:12:00Z"), &[]),
        // KST 12-04 00:00 opens on A's last 12-02 mark (1005); KST 12-03 has no mark.
        (
            "A",
            6,
            "1100",
            Some("2026-12-03T15:00:00Z"),
            &[("BUY", "100.5", "0.25", "2026-12-03T15:00:00Z")],
        ),
        ("A", 7, "oops", Some("2026-12-03T15:20:00Z"), &[]),
        // Fills either side of KST 12-05 00:00, each with its after-fill mark.
        (
            "A",
            8,
            "1120",
            Some("2026-12-04T14:57:30Z"),
            &[
                ("BUY", "101", "0.5", "2026-12-04T14:56:00Z"),
                ("SELL", "102", "0.125", "2026-12-04T14:57:30Z"),
            ],
        ),
        (
            "A",
            9,
            "1090",
            Some("2026-12-04T15:03:00Z"),
            &[("SELL", "99", "0.625", "2026-12-04T15:03:00Z")],
        ),
        // B has no earlier mark, so it opens on its first mark of the day (500).
        ("B", 1, "500", Some("2026-12-01T15:06:00Z"), &[]),
        ("B", 2, "540", Some("2026-12-01T15:07:00Z"), &[]),
        ("B", 3, "999", None, &[]),
    ];

    fn fill((side, price, qty, at): FillSpec) -> Value {
        let timing = if side == "BUY" {
            json!({ "kind": "EXACT", "at": at })
        } else {
            json!({ "kind": "INTERVAL", "start": at, "end": at, "accounting_at": at })
        };
        json!({
            "context": { "run_id": "wave-run", "model_id": "wave-model", "market": "KRW-BTC",
                "event_seq": 1, "accounting_event_time": at },
            "fill_id": "wave-fill", "order_id": "wave-order", "episode_id": "wave-episode",
            "side": side, "price": price, "qty": qty, "notional": "1", "fee": "0",
            "fee_bps": "0", "fee_currency": "KRW", "timing": timing,
            "source_bar_id": "wave-bar", "liquidity_source_bar_id": "wave-bar",
            "liquidity_source_close_time": at, "decision_reference": price,
            "bar_open_proxy": price, "arrival_mid": null, "arrival_mid_null_reason": "NONE",
            "adverse_slippage_bps": "0", "price_cost_attribution": "0",
            "liquidity_role_assumption": "SIMULATED", "execution_origin": "SIMULATED",
            "fill_observed": false, "model_version": "fixture",
            "artificial_terminal_exit": false, "accounting_mark_seq": 2,
        })
    }

    fn fixture() -> Result<Connection, Box<dyn std::error::Error>> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE paper_session_events(session_id TEXT, sequence INTEGER, market TEXT,
                kind TEXT, occurred_at_utc TEXT, event_json TEXT,
                PRIMARY KEY(session_id, sequence));",
        )?;
        for (session, sequence, equity, at, fills) in ROWS {
            let context = at.map_or_else(|| json!({}), |at| json!({ "accounting_event_time": at }));
            let event = json!({
                "account_marks": [
                    { "equity": "0", "context": context },
                    { "equity": equity, "context": context },
                ],
                "fills": fills.iter().copied().map(fill).collect::<Vec<_>>(),
            });
            connection.execute(
                "INSERT INTO paper_session_events VALUES (?1,?2,?3,'CANDLE_PROCESSED',?4,?5)",
                params![
                    session,
                    sequence,
                    if session == "A" { "KRW-BTC" } else { "KRW-ETH" },
                    at.unwrap_or("2026-12-01T15:08:00Z"),
                    event.to_string()
                ],
            )?;
        }
        Ok(connection)
    }

    fn fill_lines(source: &PaperPnlWaveformSource) -> Vec<String> {
        let fills = source.days.iter().flat_map(|day| {
            day.fills.iter().map(move |fill| {
                format!(
                    "{} {} {} {} {} {:?} {} {}",
                    day.day_kst,
                    fill.minute,
                    fill.time_utc,
                    fill.session_id,
                    fill.market,
                    fill.side,
                    fill.price.get(),
                    fill.quantity.get()
                )
            })
        });
        fills.collect()
    }

    #[test]
    fn waveform_opens_on_prior_mark_carries_silent_series_and_emits_only_marked_kst_days()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = fixture()?;
        let start = UtcTimestamp::parse_rfc3339("2026-12-01T15:00:00Z")?;

        let source = pnl_waveform(&connection, start, 10)?;

        let curves = source
            .days
            .iter()
            .map(|day| {
                let points = day
                    .points
                    .iter()
                    .map(|point| format!("{}:{}", point.minute, point.pnl_krw.get()));
                format!(
                    "{} {} [{}]",
                    day.day_kst,
                    day.pnl_krw.get(),
                    points.collect::<Vec<_>>().join(" ")
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            curves,
            [
                "2026-12-02 35 [0:20 5:60 10:35]",
                "2026-12-04 115 [0:95 1435:115]",
                "2026-12-05 -30 [0:-30]",
            ]
        );
        assert_eq!(source.session_count, 2);
        assert_eq!(
            source.latest_equity.map(|equity| equity.get().to_string()),
            Some("1630".to_owned())
        );
        assert_eq!(source.skipped_rows, 2);
        // Exact KST minute, not the bucket start; ascending inside a day.
        assert_eq!(
            fill_lines(&source),
            [
                "2026-12-04 0 2026-12-03T15:00:00Z A KRW-BTC Buy 100.5 0.25",
                "2026-12-04 1436 2026-12-04T14:56:00Z A KRW-BTC Buy 101 0.5",
                "2026-12-04 1437 2026-12-04T14:57:30Z A KRW-BTC Sell 102 0.125",
                "2026-12-05 3 2026-12-04T15:03:00Z A KRW-BTC Sell 99 0.625",
            ]
        );
        assert!(!source.fills_capped);

        let capped = pnl_waveform(&connection, start, 1)?;
        assert_eq!(
            fill_lines(&capped),
            ["2026-12-05 3 2026-12-04T15:03:00Z A KRW-BTC Sell 99 0.625"]
        );
        assert!(capped.fills_capped);
        Ok(())
    }
}
