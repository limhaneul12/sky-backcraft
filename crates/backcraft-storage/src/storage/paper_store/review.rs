//! Query-only, fixed-prefix views of existing paper facts. No evaluator or feed access.

use super::{MAX_EVENT_LIST_LIMIT, load_session_view};
use crate::storage::{Store, json_error, sql_error, u64_to_i64};
use backcraft_contracts::{
    EpisodeRecord, EpisodeStatus, FillId, FillRecord, OrderId, OrderRecord, PaperEpisodeExit,
    SignalRecord,
};
use backcraft_contracts::{
    LabError, PaperEventCursor, PaperMarketStart, PaperSessionEvent, PaperSessionEventPage,
    PaperSessionId,
};
use backcraft_contracts::{PaperSessionReviewPage, PaperSessionStartRequest};
use rusqlite::params;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;

impl Store {
    /// Read an immutable event prefix without polling or reconciling the session.
    ///
    /// # Errors
    /// Rejects unknown sessions, invalid cursors, oversized pages and corrupt facts.
    pub fn paper_review_events(
        &self,
        session_id: &PaperSessionId,
        after_sequence: Option<u64>,
        as_of_sequence: Option<u64>,
        limit: u32,
    ) -> Result<PaperSessionReviewPage, LabError> {
        if after_sequence.is_some() && as_of_sequence.is_none() {
            return Err(LabError::InvalidConfig(
                "paper review continuation requires as_of_sequence".into(),
            ));
        }
        let transaction = self.connection.unchecked_transaction().map_err(sql_error)?;
        let session = load_session_view(&transaction, session_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown paper session: {session_id}"))
        })?;
        let (sequence, latency_ms, execution_json): (i64, i64, String) = transaction
            .query_row(
                "SELECT sequence, latency_ms, execution_json FROM paper_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(sql_error)?;
        if &session.session_id != session_id
            || u64::try_from(sequence).ok() != Some(session.sequence)
        {
            return Err(LabError::DataCorrupt(
                "paper review SQL/JSON session identity or sequence mismatch".into(),
            ));
        }
        let cutoff = as_of_sequence.unwrap_or(session.sequence);
        let after = after_sequence.unwrap_or(0);
        if cutoff > session.sequence || after > cutoff {
            return Err(LabError::InvalidConfig(
                "paper review cursor exceeds saved sequence range".into(),
            ));
        }
        let configuration = PaperSessionStartRequest {
            request_id: session.origin_request_id,
            policy_ref: session.policy_ref,
            decision_interval: session.decision_interval,
            execution_resolution: session.execution_resolution,
            latency_ms: u64::try_from(latency_ms)
                .map_err(|_| LabError::DataCorrupt("negative paper latency".into()))?,
            execution: serde_json::from_str(&execution_json).map_err(json_error)?,
            markets: session
                .markets
                .into_iter()
                .map(|market| PaperMarketStart {
                    market: market.market,
                    initial_cash: market.initial_cash,
                    costs: market.costs,
                    market_rules: market.market_rules,
                })
                .collect(),
        };
        let mut page = load_event_page(
            &transaction,
            session_id,
            after_sequence,
            u64_to_i64(cutoff)?,
            limit,
            backcraft_contracts::MAX_PAPER_REVIEW_EVENT_BYTES,
            OversizedEvent::Refuse,
        )?;
        // The cursor carries its own fence, so it alone continues this prefix.
        if let Some(next) = page.next_cursor.as_mut() {
            next.as_of_sequence = Some(cutoff);
        }
        if page.total_count != cutoff {
            return Err(LabError::DataCorrupt(
                "paper review event prefix is incomplete".into(),
            ));
        }
        transaction.commit().map_err(sql_error)?;
        Ok(PaperSessionReviewPage {
            schema_version: "1.0".into(),
            mode: session.mode,
            configuration,
            as_of_sequence: cutoff,
            after_sequence: after,
            page,
            episode_exits: Vec::new(),
        })
    }

    /// The user-facing review read: `paper_review_events` plus `episode_exits`.
    /// Internal readers use the core, which skips the exit lookups. The exit rows
    /// are saved facts at or before the page's last sequence, so reading them
    /// after the core's transaction ends cannot disagree with the page.
    ///
    /// # Errors
    /// As `paper_review_events`, plus SQL or JSON errors of the exit rows.
    pub fn paper_review_events_with_exits(
        &self,
        session_id: &PaperSessionId,
        after_sequence: Option<u64>,
        as_of_sequence: Option<u64>,
        limit: u32,
    ) -> Result<PaperSessionReviewPage, LabError> {
        let mut review =
            self.paper_review_events(session_id, after_sequence, as_of_sequence, limit)?;
        review.episode_exits = paper_episode_exits(&self.connection, session_id, &review.page)?;
        Ok(review)
    }
}

fn last_of(episode: &EpisodeRecord) -> Option<(&FillId, &OrderId)> {
    episode.fill_ids.last().zip(episode.order_ids.last())
}

/// Resolve each episode closed on this page through its closing fill, order and
/// signal read by id from the database, so a page cut cannot hide the signal.
/// An episode whose closing facts cannot be found or agree is omitted, never an error.
pub(super) fn paper_episode_exits(
    connection: &rusqlite::Connection,
    session_id: &PaperSessionId,
    page: &PaperSessionEventPage,
) -> Result<Vec<PaperEpisodeExit>, LabError> {
    let Some(last) = page.items.last() else {
        return Ok(Vec::new());
    };
    let closed = page
        .items
        .iter()
        .flat_map(|event| &event.episodes)
        .filter(|episode| episode.status == EpisodeStatus::Closed)
        .map(|episode| (episode.episode_id.as_str(), episode))
        .collect::<BTreeMap<_, _>>();
    if closed.is_empty() {
        return Ok(Vec::new());
    }
    let mut fill_ids = Vec::new();
    let mut order_ids = Vec::new();
    for (fill_id, order_id) in closed.values().filter_map(|episode| last_of(episode)) {
        fill_ids.push(fill_id.as_str());
        order_ids.push(order_id.as_str());
    }
    let max_sequence = u64_to_i64(last.sequence)?;
    let fills = linked_facts::<FillRecord>(
        connection,
        session_id,
        max_sequence,
        &["$.fills"],
        "$.fill_id",
        &fill_ids,
    )?;
    let orders = linked_facts::<OrderRecord>(
        connection,
        session_id,
        max_sequence,
        &["$.orders", "$.order_events"],
        "$.order_id",
        &order_ids,
    )?;
    let signal_ids = orders
        .values()
        .map(|order| order.parent_signal_id.as_str())
        .collect::<Vec<_>>();
    let signals = linked_facts::<SignalRecord>(
        connection,
        session_id,
        max_sequence,
        &["$.signals"],
        "$.signal_id",
        &signal_ids,
    )?;
    let mut exits = Vec::new();
    for episode in closed.values() {
        let resolved = last_of(episode).and_then(|(fill_id, order_id)| {
            let fill = fills.get(fill_id.as_str())?;
            let order = orders.get(order_id.as_str())?;
            let signal = signals.get(order.parent_signal_id.as_str())?;
            Some((fill, order, signal))
        });
        let Some(closing) = resolved else {
            continue;
        };
        // Links that do not agree are not an exit this projection can state.
        let Ok(details) =
            backcraft_reporting::reporting::episode_exit_details(episode, Some(closing))
        else {
            continue;
        };
        exits.push(PaperEpisodeExit {
            episode_id: episode.episode_id.clone(),
            closing_signal_id: details.closing_signal_id,
            strategy_exit_reasons: details.strategy_exit_reasons,
            strategy_exit_rule_id: details.strategy_exit_rule_id,
        });
    }
    Ok(exits)
}

/// Facts of one kind by id from events up to `max_sequence`, keyed by that id.
/// Every record version of an id carries the same identity links, so any one
/// serves. The scan walks back from `max_sequence` and stops once every id is
/// found, so it costs the distance to the oldest needed fact, not the whole
/// prefix; only an id that does not exist reads on to sequence 1.
fn linked_facts<T: DeserializeOwned>(
    connection: &rusqlite::Connection,
    session_id: &PaperSessionId,
    max_sequence: i64,
    arrays: &[&str],
    id_path: &str,
    ids: &[&str],
) -> Result<BTreeMap<String, T>, LabError> {
    let wanted = ids.iter().collect::<std::collections::BTreeSet<_>>().len();
    let ids_json = serde_json::to_string(ids).map_err(json_error)?;
    let arrays_json = serde_json::to_string(arrays).map_err(json_error)?;
    let mut statement = connection
        .prepare(
            "SELECT json_extract(fact.value,?5),fact.value FROM paper_session_events e \
             JOIN json_each(?4) path \
             JOIN json_each(e.event_json,path.value) fact \
             WHERE e.session_id=?1 AND e.sequence<=?2 \
             AND json_extract(fact.value,?5) IN (SELECT value FROM json_each(?3)) \
             ORDER BY e.sequence DESC",
        )
        .map_err(sql_error)?;
    let mut rows = statement
        .query(params![
            session_id.as_str(),
            max_sequence,
            ids_json,
            arrays_json,
            id_path
        ])
        .map_err(sql_error)?;
    let mut facts = BTreeMap::new();
    while facts.len() < wanted {
        let Some(row) = rows.next().map_err(sql_error)? else {
            break;
        };
        let id: String = row.get(0).map_err(sql_error)?;
        let raw: String = row.get(1).map_err(sql_error)?;
        if let std::collections::btree_map::Entry::Vacant(slot) = facts.entry(id) {
            slot.insert(serde_json::from_str(&raw).map_err(json_error)?);
        }
    }
    Ok(facts)
}

/// What a page does with a first event that alone exceeds the byte budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OversizedEvent {
    /// Fail the read; the fixed-prefix review keeps every page inside its budget.
    Refuse,
    /// Return that event as a page of one so a cursor walk can always advance.
    ReturnAlone,
}

pub(super) fn load_event_page(
    connection: &rusqlite::Connection,
    session_id: &PaperSessionId,
    after_sequence: Option<u64>,
    cutoff: i64,
    limit: u32,
    max_bytes: usize,
    oversized: OversizedEvent,
) -> Result<PaperSessionEventPage, LabError> {
    if !(1..=MAX_EVENT_LIST_LIMIT).contains(&limit) {
        return Err(LabError::InvalidConfig(format!(
            "paper event list limit must be 1..={MAX_EVENT_LIST_LIMIT}"
        )));
    }
    let after = u64_to_i64(after_sequence.unwrap_or(0))?;
    let total: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM paper_session_events WHERE session_id=?1 AND sequence<=?2",
            params![session_id.as_str(), cutoff],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let mut statement = connection.prepare(
        "SELECT sequence, length(CAST(event_json AS BLOB)), event_json FROM paper_session_events \
         WHERE session_id=?1 AND sequence>?2 AND sequence<=?3 ORDER BY sequence LIMIT ?4",
    ).map_err(sql_error)?;
    let mut rows = statement
        .query(params![
            session_id.as_str(),
            after,
            cutoff,
            i64::from(limit) + 1
        ])
        .map_err(sql_error)?;
    let capacity =
        usize::try_from(limit).map_err(|_| LabError::ResourceLimit("page limit".into()))?;
    let mut items = Vec::with_capacity(capacity);
    let mut bytes = 0_usize;
    let mut has_more = false;
    while let Some(row) = rows.next().map_err(sql_error)? {
        // Look ahead for a cursor without deserializing an event we will discard.
        if items.len() == capacity {
            has_more = true;
            break;
        }
        let size: i64 = row.get(1).map_err(sql_error)?;
        let next_bytes = bytes.saturating_add(
            usize::try_from(size)
                .map_err(|_| LabError::DataCorrupt("negative paper event size".into()))?,
        );
        if next_bytes > max_bytes && !(items.is_empty() && oversized == OversizedEvent::ReturnAlone)
        {
            // Only an event that alone exceeds the budget fails; otherwise the
            // page ends here and the cursor resumes at this event.
            if items.is_empty() {
                return Err(LabError::ResourceLimit(
                    "paper event page exceeds byte budget; request a smaller limit".into(),
                ));
            }
            has_more = true;
            break;
        }
        bytes = next_bytes;
        let sequence: i64 = row.get(0).map_err(sql_error)?;
        let json: String = row.get(2).map_err(sql_error)?;
        let event: PaperSessionEvent = serde_json::from_str(&json).map_err(json_error)?;
        if u64::try_from(sequence).ok() != Some(event.sequence) {
            return Err(LabError::DataCorrupt(
                "paper event SQL/JSON sequence mismatch".into(),
            ));
        }
        items.push(event);
    }
    let next_cursor = if has_more {
        items.last().map(|event| PaperEventCursor {
            sequence: event.sequence,
            as_of_sequence: None,
        })
    } else {
        None
    };
    Ok(PaperSessionEventPage {
        session_id: session_id.clone(),
        returned_count: u64::try_from(items.len())
            .map_err(|_| LabError::ResourceLimit("page count".into()))?,
        total_count: u64::try_from(total)
            .map_err(|_| LabError::DataCorrupt("negative paper event count".into()))?,
        items,
        next_cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_page_bounds_bytes_and_checks_identity_without_decoding_lookahead()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = rusqlite::Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE paper_session_events(session_id TEXT, sequence INTEGER, event_json TEXT,
             PRIMARY KEY(session_id, sequence));",
        )?;
        let session_id = PaperSessionId::new("review-byte-fixture")?;
        let mut event = PaperSessionEvent {
            preparation: None,
            sequence: 1,
            kind: backcraft_contracts::PaperEventKind::CandleProcessed,
            market: None,
            candle: None,
            source_event_at: None,
            finalized_at: None,
            control: None,
            provider_recovery: None,
            signals: Vec::new(),
            orders: Vec::new(),
            order_events: Vec::new(),
            fills: Vec::new(),
            account_marks: Vec::new(),
            episodes: Vec::new(),
        };
        let page = |after, cutoff, limit, budget| {
            load_event_page(
                &connection,
                &session_id,
                after,
                cutoff,
                limit,
                budget,
                OversizedEvent::Refuse,
            )
        };
        let json = serde_json::to_string(&event)?;
        connection.execute(
            "INSERT INTO paper_session_events VALUES(?1,1,?2)",
            params![session_id.as_str(), json],
        )?;
        // A single event larger than the whole budget still fails.
        assert!(matches!(
            page(None, 1, 1, 1),
            Err(LabError::ResourceLimit(_))
        ));
        event.sequence = 2;
        let second = serde_json::to_string(&event)?;
        connection.execute(
            "INSERT INTO paper_session_events VALUES(?1,2,?2)",
            params![session_id.as_str(), second],
        )?;
        // A budget that fits one event cuts the page there and returns a cursor.
        let budget = json.len() + second.len() - 1;
        let cut = page(None, 2, 2, budget)?;
        assert_eq!((cut.returned_count, cut.total_count), (1, 2));
        assert_eq!(cut.items[0].sequence, 1);
        assert_eq!(cut.next_cursor.expect("byte cut cursor").sequence, 1);
        let rest = page(Some(1), 2, 2, budget)?;
        assert_eq!((rest.returned_count, rest.total_count), (1, 2));
        assert_eq!(rest.items[0].sequence, 2);
        assert!(rest.next_cursor.is_none());
        connection.execute(
            "UPDATE paper_session_events SET event_json=?2 WHERE session_id=?1 AND sequence=2",
            params![session_id.as_str(), "not a decodable event".repeat(100)],
        )?;
        let first = page(None, 2, 1, 1024)?;
        assert_eq!(first.next_cursor.expect("lookahead").sequence, 1);
        assert_eq!(first.items.len(), 1);
        assert!(page(Some(1), 2, 1, 1024).is_err());
        connection.execute(
            "UPDATE paper_session_events SET sequence=3 WHERE sequence=1",
            [],
        )?;
        assert!(matches!(
            page(Some(2), 3, 1, 1024),
            Err(LabError::DataCorrupt(_))
        ));
        Ok(())
    }

    #[test]
    fn listed_events_are_cut_by_bytes_and_the_cursor_walk_visits_each_event_once()
    -> Result<(), Box<dyn std::error::Error>> {
        use backcraft_contracts::{CandleInterval, MAX_PAPER_REVIEW_EVENT_BYTES, UtcTimestamp};
        use backcraft_paper::paper::test_support::{
            PaperFeedTestRoot, paper_start_write_for_interval,
        };

        let root = PaperFeedTestRoot::new()?;
        let mut store = crate::storage::Store::open(&root.0)?;
        let now = UtcTimestamp::parse_rfc3339("2025-01-02T00:00:00Z")?;
        store
            .seed_builtin_policies_once(&backcraft_contracts::builtin_policy_definitions()?, now)?;
        let policy = store
            .paper_start_options()?
            .policy_options
            .into_iter()
            .find(|policy| policy.reference.policy_id.as_str() == "builtin-buy-and-hold")
            .ok_or("builtin policy")?
            .reference;
        let write =
            paper_start_write_for_interval("event-budget", policy, CandleInterval::H1, "KRW-BTC")?;
        let session_id = store.paper_write(&write, now)?.session.session_id;
        let first_sequence = store.paper_list_events(&session_id, None, 100)?.total_count + 1;
        // Twelve events of 60 KiB fill two budgets per limit-25 page; the last alone exceeds it.
        let sizes = [60 * 1024; 12]
            .into_iter()
            .chain([MAX_PAPER_REVIEW_EVENT_BYTES + 1])
            .collect::<Vec<_>>();
        for (offset, size) in (0_u64..).zip(sizes) {
            let sequence = first_sequence + offset;
            let event = PaperSessionEvent {
                preparation: None,
                sequence,
                kind: backcraft_contracts::PaperEventKind::CandleProcessed,
                market: None,
                candle: None,
                source_event_at: None,
                finalized_at: None,
                control: None,
                provider_recovery: None,
                signals: Vec::new(),
                orders: Vec::new(),
                order_events: Vec::new(),
                fills: Vec::new(),
                account_marks: Vec::new(),
                episodes: Vec::new(),
            };
            let json = serde_json::to_string(&event)?;
            // Trailing whitespace keeps the stored event valid JSON at the wanted size.
            let padded = format!("{json}{}", " ".repeat(size - json.len()));
            store.connection.execute(
                "INSERT INTO paper_session_events(session_id,sequence,market,kind,occurred_at_utc,event_json) \
                 VALUES (?1,?2,NULL,'CANDLE_PROCESSED',?3,?4)",
                params![session_id.as_str(), u64_to_i64(sequence)?, now.to_rfc3339(), padded],
            )?;
        }

        let mut seen = Vec::new();
        let mut cursor = None;
        let mut pages = 0;
        loop {
            let page = store.paper_list_events(&session_id, cursor, 25)?;
            pages += 1;
            assert!(page.returned_count >= 1, "every page advances");
            seen.extend(page.items.iter().map(|event| event.sequence));
            match page.next_cursor {
                Some(next) => cursor = Some(next.sequence),
                None => break,
            }
        }
        let total = store.paper_list_events(&session_id, None, 1)?.total_count;
        assert_eq!(seen, (1..=total).collect::<Vec<_>>());
        // 60 KiB events fit two to a 128 KiB page, and the oversized one comes alone.
        assert!(pages >= 7, "pages: {pages}");
        Ok(())
    }
}
