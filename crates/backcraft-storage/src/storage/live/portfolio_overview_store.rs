//! Read-only facts for the cross-session portfolio overview: exact per-state session counts and
//! a bounded paper roster with each session's closed-episode net results. Writes nothing.

use super::super::{Store, json_error, sql_error};
use backcraft_contracts::{EpisodeRecord, EpisodeStatus, LabError, PaperSessionView, SignedAmount};
use rusqlite::{Connection, params};
use std::collections::BTreeSet;

/// A paper session's saved event log is longer than the overview scans.
pub const PAPER_EVENT_LOG_OVER_BOUND: &str = "PAPER_EVENT_LOG_OVER_BOUND";
/// A paper session holds more closed episodes than the overview reads.
pub const PAPER_CLOSED_EPISODES_OVER_BOUND: &str = "PAPER_CLOSED_EPISODES_OVER_BOUND";
/// A paper session's ledger repeats a closed episode identity.
pub const PAPER_DUPLICATE_CLOSED_EPISODE: &str = "PAPER_DUPLICATE_CLOSED_EPISODE";

/// Exact session counts by persisted state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionStateCounts {
    pub total: u64,
    pub running: u64,
    pub paused: u64,
    pub needing_attention: u64,
}

/// The paper roster of the overview, read in one consistent snapshot.
#[derive(Debug, Clone)]
pub struct PaperOverviewRoster {
    pub counts: SessionStateCounts,
    /// Non-terminal sessions first, then newest.
    pub views: Vec<PaperSessionView>,
    /// More paper sessions exist than `views` holds.
    pub truncated: bool,
}

impl Store {
    /// Exact LIVE automation session counts by persisted state.
    ///
    /// # Errors
    /// Propagates SQLite failures.
    pub fn portfolio_live_session_counts(&self) -> Result<SessionStateCounts, LabError> {
        state_counts(
            &self.connection,
            "SELECT COUNT(*), COALESCE(SUM(state='RUNNING'),0), COALESCE(SUM(state='PAUSED'),0), \
             COALESCE(SUM(state IN ('NEEDS_RECONCILIATION','BLOCKED_APPROVAL','FAULTED')),0) \
             FROM automation_sessions WHERE mode='LIVE'",
        )
    }

    /// Exact paper counts and at most `limit` session views.
    ///
    /// # Errors
    /// Propagates SQLite failures and corrupt stored JSON.
    pub fn portfolio_paper_roster(&self, limit: usize) -> Result<PaperOverviewRoster, LabError> {
        let fetch = i64::try_from(limit)
            .ok()
            .and_then(|limit| limit.checked_add(1))
            .ok_or_else(|| LabError::ResourceLimit("paper roster bound overflow".into()))?;
        let snapshot = self.connection.unchecked_transaction().map_err(sql_error)?;
        let counts = state_counts(
            &snapshot,
            "SELECT COUNT(*), COALESCE(SUM(state='RUNNING'),0), COALESCE(SUM(state='PAUSED'),0), \
             COALESCE(SUM(state='RECOVERY_REQUIRED'),0) FROM paper_sessions",
        )?;
        let mut rows = {
            let mut statement = snapshot
                .prepare(
                    "SELECT view_json FROM paper_sessions \
                     ORDER BY state='STOPPED', created_at_utc DESC, session_id ASC LIMIT ?1",
                )
                .map_err(sql_error)?;
            statement
                .query_map([fetch], |row| row.get::<_, String>(0))
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?
        };
        snapshot.commit().map_err(sql_error)?;
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        let views = rows
            .iter()
            .map(|json| serde_json::from_str(json).map_err(json_error))
            .collect::<Result<Vec<PaperSessionView>, LabError>>()?;
        Ok(PaperOverviewRoster {
            counts,
            views,
            truncated,
        })
    }

    /// Closed `EpisodeRecord` net results saved up to the view's sequence, in ledger order, or
    /// the reason they are not read: the log is longer than `max_events` or holds more than
    /// `max_episodes` closed episodes, or repeats one.
    ///
    /// # Errors
    /// Propagates SQLite failures and corrupt stored JSON.
    pub fn portfolio_paper_closed_episode_nets(
        &self,
        view: &PaperSessionView,
        max_events: u64,
        max_episodes: usize,
    ) -> Result<Result<Vec<SignedAmount>, &'static str>, LabError> {
        if view.event_count > max_events {
            return Ok(Err(PAPER_EVENT_LOG_OVER_BOUND));
        }
        closed_episode_nets(&self.connection, view, max_episodes)
    }
}

fn state_counts(connection: &Connection, sql: &str) -> Result<SessionStateCounts, LabError> {
    let (total, running, paused, attention): (i64, i64, i64, i64) = connection
        .query_row(sql, [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .map_err(sql_error)?;
    let count = |n: i64| {
        u64::try_from(n).map_err(|_| LabError::DataCorrupt("negative session count".into()))
    };
    Ok(SessionStateCounts {
        total: count(total)?,
        running: count(running)?,
        paused: count(paused)?,
        needing_attention: count(attention)?,
    })
}

// shortcut: JSON-scans the session's bounded event log; add an episode index if logs grow large.
fn closed_episode_nets(
    connection: &Connection,
    view: &PaperSessionView,
    max: usize,
) -> Result<Result<Vec<SignedAmount>, &'static str>, LabError> {
    let fetch = i64::try_from(max)
        .ok()
        .and_then(|max| max.checked_add(1))
        .ok_or_else(|| LabError::ResourceLimit("paper episode bound overflow".into()))?;
    let sequence = i64::try_from(view.sequence)
        .map_err(|_| LabError::DataCorrupt("paper session sequence exceeds i64".into()))?;
    let mut statement = connection
        .prepare(
            "SELECT e.value FROM paper_session_events p, json_each(p.event_json, '$.episodes') e \
             WHERE p.session_id=?1 AND p.sequence<=?2 \
             AND json_extract(e.value, '$.status')='CLOSED' ORDER BY p.sequence, e.key LIMIT ?3",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![view.session_id.as_str(), sequence, fetch], |row| {
            row.get::<_, String>(0)
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    if rows.len() > max {
        return Ok(Err(PAPER_CLOSED_EPISODES_OVER_BOUND));
    }
    let mut seen = BTreeSet::new();
    let mut nets = Vec::with_capacity(rows.len());
    for json in rows {
        let episode: EpisodeRecord = serde_json::from_str(&json).map_err(json_error)?;
        if episode.status != EpisodeStatus::Closed {
            return Err(LabError::DataCorrupt(
                "paper closed-episode filter returned a non-closed episode".into(),
            ));
        }
        if !seen.insert(episode.episode_id) {
            return Ok(Err(PAPER_DUPLICATE_CLOSED_EPISODE));
        }
        nets.push(episode.net_realized);
    }
    Ok(Ok(nets))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(sequence: u64) -> Result<PaperSessionView, LabError> {
        serde_json::from_value(serde_json::json!({
            "session_id": "paper-1", "origin_request_id": "req-1", "state": "RUNNING",
            "sequence": sequence,
            "policy_ref": {
                "policy_id": backcraft_contracts::PolicyId::from_seed("p"),
                "revision_id": backcraft_contracts::PolicyRevisionId::from_seed("r"),
                "definition_digest": backcraft_contracts::ContentHash::of_bytes(b"d")
            },
            "decision_interval": "h1", "execution_resolution": "h1", "mode": "SIMULATED",
            "created_at": "2026-01-01T00:00:00Z", "started_at": "2026-01-01T00:00:00Z",
            "paused_at": null, "stopped_at": null, "last_evaluated_at": null,
            "event_count": sequence, "markets": []
        }))
        .map_err(json_error)
    }

    #[test]
    fn overview_reads_run_against_the_migrated_schema() -> Result<(), Box<dyn std::error::Error>> {
        let root = backcraft_paper::paper::test_support::PaperFeedTestRoot::new()?;
        let store = Store::open(&root.0)?;
        assert_eq!(
            store.portfolio_live_session_counts()?,
            SessionStateCounts::default()
        );
        let roster = store.portfolio_paper_roster(50)?;
        assert_eq!(roster.counts, SessionStateCounts::default());
        assert!(roster.views.is_empty() && !roster.truncated);
        assert_eq!(
            store.portfolio_paper_closed_episode_nets(&view(3)?, 10, 10)?,
            Ok(Vec::new())
        );
        assert_eq!(
            store.portfolio_paper_closed_episode_nets(&view(11)?, 10, 10)?,
            Err(PAPER_EVENT_LOG_OVER_BOUND)
        );
        Ok(())
    }

    #[test]
    fn closed_episode_scan_reads_only_closed_records_and_bounds_them() -> Result<(), LabError> {
        let connection = Connection::open_in_memory().map_err(sql_error)?;
        connection
            .execute_batch(
                "CREATE TABLE paper_session_events(session_id TEXT, sequence INTEGER, event_json TEXT);",
            )
            .map_err(sql_error)?;
        let episode = |id: &str, status: &str, net: &str| {
            serde_json::json!({
                "episode_id": id, "run_id": "run-1", "model_id": "model-1", "market": "KRW-BTC",
                "status": status, "opened_at": "2026-01-01T00:00:00Z",
                "closed_at": "2026-01-01T01:00:00Z", "fill_ids": [], "order_ids": [],
                "buy_vwap": "100", "sell_vwap": "110", "max_qty": "1",
                "time_weighted_avg_qty": "1", "holding_seconds": 3600,
                "realized_price_pnl": net, "fees": "0", "net_realized": net,
                "residual_basis": "0", "residual_qty": "0", "marked_unrealized": "0",
                "exit_reason": null, "start_equity": "1000", "mae_amount": "0",
                "mfe_amount": "0", "mae_pct_of_start_equity": "0",
                "mfe_pct_of_start_equity": "0", "time_to_mae_seconds": 0,
                "time_to_mfe_seconds": 0, "sampling_definition": "x",
                "exit_peak_giveback": "0"
            })
        };
        let rows = [
            (
                1,
                serde_json::json!({ "episodes": [episode("episode-a", "CLOSED", "10")] }),
            ),
            (
                2,
                serde_json::json!({ "episodes": [episode("episode-b", "OPEN", "99")] }),
            ),
            (
                3,
                serde_json::json!({ "episodes": [episode("episode-c", "CLOSED", "-4")] }),
            ),
            // Saved after the view was read: outside its snapshot.
            (
                4,
                serde_json::json!({ "episodes": [episode("episode-d", "CLOSED", "7")] }),
            ),
        ];
        for (sequence, event) in rows {
            connection
                .execute(
                    "INSERT INTO paper_session_events VALUES ('paper-1', ?1, ?2)",
                    params![sequence, event.to_string()],
                )
                .map_err(sql_error)?;
        }
        let view = view(3)?;
        let nets = closed_episode_nets(&connection, &view, 2)?
            .map_err(|reason| LabError::Internal(reason.into()))?;
        let values: Vec<String> = nets.iter().map(|n| n.get().to_string()).collect();
        assert_eq!(values, ["10", "-4"]);
        assert_eq!(
            closed_episode_nets(&connection, &view, 1)?,
            Err(PAPER_CLOSED_EPISODES_OVER_BOUND)
        );
        Ok(())
    }
}
