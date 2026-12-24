//! Read and fault-injection hooks over persisted paper-session rows for tests
//! in this crate and, through the `test-support` feature, in its consumers.

use super::load_session_checkpoints;
use crate::storage::{Store, enum_text, sql_error};
use backcraft_contracts::{CandleInterval, ContentHash, LabError, MarketId, PaperSessionId};
use backcraft_paper::paper::PaperMarketCheckpoint;
use rusqlite::params;

impl Store {
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn paper_checkpoint_digests_for_test(
        &self,
        session_id: &PaperSessionId,
    ) -> Result<Vec<ContentHash>, LabError> {
        load_session_checkpoints(&self.connection, session_id)?
            .iter()
            .map(PaperMarketCheckpoint::checkpoint_digest)
            .collect()
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn paper_stored_view_json_for_test(
        &self,
        session_id: &PaperSessionId,
    ) -> Result<String, LabError> {
        self.connection
            .query_row(
                "SELECT view_json FROM paper_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn paper_candle_observation_count_for_test(
        &self,
        market: &MarketId,
        interval: CandleInterval,
    ) -> Result<u64, LabError> {
        let count: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM candle_observations WHERE market=?1 AND interval=?2",
                params![market.code(), enum_text(&interval)?],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        u64::try_from(count)
            .map_err(|_| LabError::DataCorrupt("negative paper candle observation count".into()))
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn paper_resume_event_fault_for_test(&self, enabled: bool) -> Result<(), LabError> {
        let sql = if enabled {
            "CREATE TRIGGER synthetic_paper_resume_event_abort \
             BEFORE INSERT ON paper_session_events \
             BEGIN SELECT RAISE(ABORT, 'synthetic paper resume transaction fault'); END;"
        } else {
            "DROP TRIGGER IF EXISTS synthetic_paper_resume_event_abort;"
        };
        self.connection.execute_batch(sql).map_err(sql_error)
    }
}
