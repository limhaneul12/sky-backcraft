//! Local readback receipts for externally verified Alexandria debrief notes.

use super::{Store, json_error, mode_name, sql_error, validate_account_identity};
use backcraft_contracts::{
    AlexandriaDebriefReceipt, AutomationSessionMode, LabError, UtcTimestamp,
};
use rusqlite::{OptionalExtension, params};

impl Store {
    /// Store a validated readback receipt under its account, KST day and source digest.
    ///
    /// # Errors
    /// Rejects invalid or conflicting logical-note identities and stale replacements.
    pub fn automation_import_debrief_receipt(
        &mut self,
        receipt: &AlexandriaDebriefReceipt,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        receipt.validate()?;
        validate_account_identity(receipt.mode, &receipt.account_identity)?;
        if receipt.observed_at_utc > now {
            return Err(LabError::InvalidConfig(
                "Alexandria receipt observation is in the future".into(),
            ));
        }
        let observed_kst = receipt
            .observed_at_utc
            .0
            .checked_add_signed(chrono::Duration::hours(9))
            .ok_or_else(|| {
                LabError::InvalidConfig("Alexandria receipt time is outside KST range".into())
            })?;
        if receipt.kst_date > observed_kst.date_naive().to_string() {
            return Err(LabError::InvalidConfig(
                "Alexandria receipt KST day is later than its observation".into(),
            ));
        }
        let mode = mode_name(receipt.mode);
        let json = serde_json::to_string(receipt).map_err(json_error)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let already_imported = transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM automation_debrief_receipts
             WHERE account_identity=?1 AND source_mode=?2 AND kst_date=?3
               AND source_digest=?4 AND receipt_json=?5)",
                params![
                    receipt.account_identity,
                    mode,
                    receipt.kst_date,
                    receipt.source_digest.as_str(),
                    json
                ],
                |row| row.get::<_, bool>(0),
            )
            .map_err(sql_error)?;
        if already_imported {
            return Ok(false);
        }
        let prior = transaction
            .query_row(
                "SELECT receipt_json FROM automation_debrief_receipts
             WHERE account_identity=?1 AND source_mode=?2 AND kst_date=?3
             ORDER BY observed_at_utc DESC LIMIT 1",
                params![receipt.account_identity, mode, receipt.kst_date],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?;
        if let Some(prior) = prior {
            let prior: AlexandriaDebriefReceipt =
                serde_json::from_str(&prior).map_err(json_error)?;
            prior.validate()?;
            if prior.note_id != receipt.note_id {
                return Err(LabError::Conflict(
                    "Alexandria logical day resolves to a different note".into(),
                ));
            }
            if prior.observed_at_utc >= receipt.observed_at_utc {
                return Err(LabError::Conflict(
                    "Alexandria receipt is older than the saved logical-day readback".into(),
                ));
            }
        }
        transaction.execute(
            "INSERT INTO automation_debrief_receipts(account_identity,source_mode,kst_date,logical_key,
                 source_digest,observed_at_utc,receipt_json) VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(account_identity,source_mode,kst_date,source_digest) DO UPDATE SET
                 observed_at_utc=excluded.observed_at_utc,receipt_json=excluded.receipt_json",
            params![
                receipt.account_identity, mode, receipt.kst_date, receipt.logical_key,
                receipt.source_digest.as_str(), receipt_clock(receipt.observed_at_utc), json,
            ],
        ).map_err(sql_error)?;
        transaction.commit().map_err(sql_error)?;
        Ok(true)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_latest_debrief_receipt(
        &self,
        account: &str,
        mode: AutomationSessionMode,
        as_of: UtcTimestamp,
        kst_date: Option<&str>,
    ) -> Result<Option<AlexandriaDebriefReceipt>, LabError> {
        self.connection
            .query_row(
                "SELECT kst_date,logical_key,source_digest,observed_at_utc,receipt_json
             FROM automation_debrief_receipts
             WHERE account_identity=?1 AND source_mode=?2 AND observed_at_utc<=?3
               AND (?4 IS NULL OR kst_date=?4)
             ORDER BY kst_date DESC, observed_at_utc DESC,source_digest LIMIT 1",
                params![account, mode_name(mode), receipt_clock(as_of), kst_date],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .map(|(date, key, digest, observed, json)| {
                let receipt: AlexandriaDebriefReceipt =
                    serde_json::from_str(&json).map_err(json_error)?;
                receipt.validate()?;
                if receipt.account_identity != account
                    || receipt.mode != mode
                    || receipt.kst_date != date
                    || receipt.logical_key != key
                    || receipt.source_digest.as_str() != digest
                    || receipt_clock(receipt.observed_at_utc) != observed
                {
                    return Err(LabError::DataCorrupt(
                        "Alexandria receipt does not match its stored identity".into(),
                    ));
                }
                Ok(receipt)
            })
            .transpose()
    }
}

fn receipt_clock(at: UtcTimestamp) -> String {
    at.0.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}
