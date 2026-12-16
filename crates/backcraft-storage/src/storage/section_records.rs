//! Ordered ledger section records for CSV export: fills, orders, episodes and
//! signals, from sealed chunks or detail rows.

use super::codec::{json_error, sql_error};
use super::{Store, ledger_seal};
use backcraft_contracts::LabError;
use rusqlite::params;

#[derive(Debug, Clone)]
pub enum ModelSectionRecords {
    Fills(Vec<backcraft_contracts::FillRecord>),
    Orders(Vec<backcraft_contracts::OrderRecord>),
    Episodes(Vec<backcraft_contracts::EpisodeRecord>),
    Signals(Vec<backcraft_contracts::SignalRecord>),
}

impl Store {
    /// Load all ordered records for one ledger CSV section (`fills`, `orders`, `episodes`, `signals`).
    ///
    /// # Errors
    /// Rejects unsupported sections or corrupt stored ledger rows/chunks.
    pub fn load_model_section_records(
        &self,
        run_id: &backcraft_contracts::RunId,
        model_id: &backcraft_contracts::ModelId,
        section: backcraft_contracts::LedgerSection,
    ) -> Result<ModelSectionRecords, LabError> {
        use backcraft_contracts::LedgerSection;

        if section == LedgerSection::Episodes {
            let records = self.load_model_json_rows(
                "SELECT record_json FROM episodes WHERE run_id=?1 AND model_id=?2 ORDER BY opened_at_ms,episode_id",
                run_id,
                model_id,
            )?;
            return Ok(ModelSectionRecords::Episodes(records));
        }

        if !matches!(
            section,
            LedgerSection::Fills | LedgerSection::Orders | LedgerSection::Signals
        ) {
            return Err(LabError::InvalidConfig(
                "CSV export section must be fills, orders, episodes, or signals".into(),
            ));
        }

        let mut raw_records: Vec<(u64, String)> = Vec::new();
        let sealed = ledger_seal::visit_run_ledger_source_borrowed(self, run_id, |line| {
            if line.section == section && line.model_id.as_ref() == model_id.as_str() {
                raw_records.push((line.event_seq, line.record_json.to_owned()));
            }
        })?;
        if sealed {
            raw_records.sort_by_key(|(seq, _)| *seq);
            return match section {
                LedgerSection::Fills => {
                    Ok(ModelSectionRecords::Fills(decode_records(raw_records)?))
                }
                LedgerSection::Orders => {
                    Ok(ModelSectionRecords::Orders(decode_records(raw_records)?))
                }
                LedgerSection::Signals => {
                    Ok(ModelSectionRecords::Signals(decode_records(raw_records)?))
                }
                _ => unreachable!("validated section above"),
            };
        }

        match section {
            LedgerSection::Fills => Ok(ModelSectionRecords::Fills(self.load_model_json_rows(
                "SELECT record_json FROM fills WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
                run_id,
                model_id,
            )?)),
            LedgerSection::Orders => Ok(ModelSectionRecords::Orders(self.load_model_json_rows(
                "SELECT record_json FROM orders WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
                run_id,
                model_id,
            )?)),
            LedgerSection::Signals => Ok(ModelSectionRecords::Signals(self.load_model_json_rows(
                "SELECT record_json FROM signals WHERE run_id=?1 AND model_id=?2 ORDER BY event_seq",
                run_id,
                model_id,
            )?)),
            _ => unreachable!("validated section above"),
        }
    }

    fn load_model_json_rows<T: serde::de::DeserializeOwned>(
        &self,
        sql: &'static str,
        run_id: &backcraft_contracts::RunId,
        model_id: &backcraft_contracts::ModelId,
    ) -> Result<Vec<T>, LabError> {
        let mut stmt = self.connection.prepare(sql).map_err(sql_error)?;
        let rows = stmt
            .query_map(params![run_id.as_str(), model_id.as_str()], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sql_error)?;
        let mut out = Vec::new();
        for row in rows {
            let json = row.map_err(sql_error)?;
            out.push(serde_json::from_str(&json).map_err(json_error)?);
        }
        Ok(out)
    }
}

fn decode_records<T: serde::de::DeserializeOwned>(
    raw_records: Vec<(u64, String)>,
) -> Result<Vec<T>, LabError> {
    let mut out = Vec::with_capacity(raw_records.len());
    for (_, raw) in raw_records {
        out.push(serde_json::from_str(&raw).map_err(json_error)?);
    }
    Ok(out)
}
