//! Local readback receipts and account-level settlement loading for Alexandria debrief notes.

use super::{
    LiveExecutionPolicy, Store, account_flow, json_error, load_live_activation_reference,
    mode_name, sql_error, validate_account_identity,
};
use backcraft_contracts::{
    AccountExternalFlowEvidence, AlexandriaDebriefReceipt, AutomationAccountDailySettlement,
    AutomationDailyDebriefUnavailableReason as Unavailable, AutomationSessionId,
    AutomationSessionMode, DebriefReceiptImportResult, DebriefSourceDigestVersion, LabError,
    MAX_AUTOMATION_REVIEW_FACTS, UtcTimestamp,
};
use backcraft_reporting::reporting::debrief::{
    OwnedAccountDailySettlementInputs, OwnedDailySettlementSession,
    is_valid_debrief_equity_observation,
};
use backcraft_reporting::reporting::metrics::{kst_day_utc_bounds, utc_to_kst_date_string};
use rusqlite::{OptionalExtension, params};

const MAX_ACCOUNT_SETTLEMENT_SESSIONS: usize = 256;
const DEFAULT_EMPTY_ACCOUNT_EQUITY_MAX_AGE_SECONDS: u32 = 3_600;

impl Store {
    /// Store a validated readback receipt under its account, KST day and source digest.
    ///
    /// Historical rows with distinct `source_digest` values are preserved untouched so
    /// late-fill amendments and migration `0031` version boundaries never overwrite prior receipts.
    ///
    /// # Errors
    /// Rejects invalid or conflicting logical-note identities, unverified `supersedes_source_digest`
    /// pointers, and stale replacements.
    pub fn automation_import_debrief_receipt(
        &mut self,
        receipt: &AlexandriaDebriefReceipt,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        validate_receipt_clock_and_scope(receipt, now)?;
        let mode = mode_name(receipt.mode);
        let json = serde_json::to_string(receipt).map_err(json_error)?;
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let already_imported = receipt_already_imported(
            &transaction,
            &receipt.account_identity,
            mode,
            &receipt.kst_date,
            receipt.source_digest.as_str(),
            &json,
        )?;
        if already_imported {
            return Ok(false);
        }
        if let Some(superseded_digest) = receipt.supersedes_source_digest.as_ref() {
            let superseded_row: Option<String> = transaction
                .query_row(
                    "SELECT receipt_json FROM automation_debrief_receipts
                 WHERE account_identity=?1 AND source_mode=?2 AND kst_date=?3
                   AND source_digest=?4",
                    params![
                        receipt.account_identity,
                        mode,
                        receipt.kst_date,
                        superseded_digest.as_str()
                    ],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql_error)?;
            let Some(superseded_json) = superseded_row else {
                return Err(LabError::Conflict(
                    "Alexandria receipt supersedes_source_digest does not match any saved prior receipt for this KST day".into(),
                ));
            };
            let superseded: AlexandriaDebriefReceipt =
                serde_json::from_str(&superseded_json).map_err(json_error)?;
            superseded.validate()?;
            if superseded.note_id != receipt.note_id {
                return Err(LabError::Conflict(
                    "Alexandria amended receipt note_id does not match the superseded receipt"
                        .into(),
                ));
            }
            if superseded.observed_at_utc >= receipt.observed_at_utc {
                return Err(LabError::Conflict(
                    "Alexandria amended receipt is not newer than the superseded receipt".into(),
                ));
            }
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

    /// Re-read persisted daily settlement facts for `(account_identity, mode, kst_date)`,
    /// verify `receipt.source_digest` and `receipt.session_digests` completeness against the
    /// server's own computed digest, and persist the receipt idempotently.
    ///
    /// # Errors
    /// Rejects malformed receipts, future clocks, hash mismatches, partial multi-session
    /// coverage, pre-migration-0031 digest boundary mismatches, and conflicting note identities.
    pub fn automation_verify_and_import_debrief_receipt(
        &mut self,
        receipt: &AlexandriaDebriefReceipt,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
        require_persisted_evidence: bool,
    ) -> Result<DebriefReceiptImportResult, LabError> {
        validate_receipt_clock_and_scope(receipt, now)?;
        let mode = mode_name(receipt.mode);
        let json = serde_json::to_string(receipt).map_err(json_error)?;
        if receipt_already_imported(
            &self.connection,
            &receipt.account_identity,
            mode,
            &receipt.kst_date,
            receipt.source_digest.as_str(),
            &json,
        )? {
            let session_count = u64::try_from(receipt.session_digests.len()).unwrap_or(u64::MAX);
            return Ok(DebriefReceiptImportResult {
                stored: false,
                logical_key: receipt.logical_key.clone(),
                source_digest: receipt.source_digest.clone(),
                source_digest_version: receipt.source_digest_version,
                session_count,
            });
        }

        let inputs = self.automation_account_daily_settlement_inputs(
            &receipt.account_identity,
            receipt.mode,
            &receipt.kst_date,
            now,
            live_execution_policy,
        )?;
        let settlement = inputs.project(Some(Some(receipt)))?;
        let receipt_claims_structured = !receipt.session_digests.is_empty()
            || receipt.source_digest_version.is_some()
            || receipt.supersedes_source_digest.is_some();

        let standalone_offline_allowed = !require_persisted_evidence
            && !inputs.has_persisted_account_activity
            && !receipt_claims_structured;

        if !standalone_offline_allowed {
            let matches_composite = settlement.alexandria_receipt.as_ref() == Some(receipt);
            let matches_single_session = settlement.sessions.len() == 1
                && receipt.session_digests.is_empty()
                && receipt.source_digest == settlement.sessions[0].source_digest
                && receipt
                    .source_digest_version
                    .is_none_or(|ver| ver == settlement.sessions[0].source_digest_version);
            if !matches_composite && !matches_single_session {
                if settlement
                    .unavailable_reasons
                    .contains(&Unavailable::AlexandriaReceiptPreV31DigestBoundary)
                {
                    return Err(LabError::Conflict(
                        "Alexandria debrief receipt matches pre-0031 fill digest boundary rather than current post-0031 source_digest".into(),
                    ));
                }
                if settlement
                    .unavailable_reasons
                    .contains(&Unavailable::AlexandriaReceiptPartialSessionCoverage)
                    || (settlement.sessions.len() > 1 && receipt.session_digests.is_empty())
                {
                    return Err(LabError::Conflict(
                        "Alexandria debrief receipt does not cover every session for this account, mode, and KST date".into(),
                    ));
                }
                return Err(LabError::Conflict(
                    "Alexandria debrief receipt source_digest does not match server-computed daily settlement digest".into(),
                ));
            }
        }

        let stored = self.automation_import_debrief_receipt(receipt, now)?;
        let session_count = u64::try_from(settlement.sessions.len())
            .map_err(|_| LabError::ResourceLimit("settlement session count overflow".into()))?;
        Ok(DebriefReceiptImportResult {
            stored,
            logical_key: receipt.logical_key.clone(),
            source_digest: receipt.source_digest.clone(),
            source_digest_version: receipt.source_digest_version.or(Some(
                if settlement.alexandria_receipt.as_ref() == Some(receipt) {
                    DebriefSourceDigestVersion::AccountCompositeV1
                } else {
                    settlement
                        .sessions
                        .first()
                        .map_or(DebriefSourceDigestVersion::AccountCompositeV1, |s| {
                            s.source_digest_version
                        })
                },
            )),
            session_count,
        })
    }

    /// Load all persisted sessions (with automatic bounded fallback for sessions exceeding
    /// `50,000` facts / `32 MiB`), boundary equity observations, external flows, and latest
    /// day receipt for `(account_identity, mode, kst_date)`.
    ///
    /// # Errors
    /// Rejects invalid identity/date, future KST days, session caps, or storage corruption.
    pub fn automation_account_daily_settlement_inputs(
        &mut self,
        account_identity: &str,
        mode: AutomationSessionMode,
        kst_date: &str,
        observed_at: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<OwnedAccountDailySettlementInputs, LabError> {
        validate_account_identity(mode, account_identity)?;
        let (kst_start, kst_end) = kst_day_utc_bounds(kst_date)?;
        if kst_start > observed_at {
            return Err(LabError::InvalidConfig(
                "daily settlement day is in the future".into(),
            ));
        }
        let current_kst_date = utc_to_kst_date_string(observed_at)?;
        let historical_day = kst_date != current_kst_date;
        let exact_end = (kst_end <= observed_at).then_some(kst_end);

        let session_ids = load_account_session_ids_for_day(
            &self.connection,
            account_identity,
            mode,
            kst_end,
            observed_at,
        )?;
        let mut views = Vec::with_capacity(session_ids.len());
        for session_id in &session_ids {
            views.push(self.automation_get_session_with_policy(
                session_id,
                observed_at,
                live_execution_policy,
            )?);
        }

        let (max_balance_age, max_feed_age) =
            resolve_account_equity_freshness_bounds(&self.connection, account_identity, &views)?;

        let (opening_equity, observed_equity) = self.automation_account_debrief_equity(
            account_identity,
            mode,
            max_balance_age,
            max_feed_age,
            kst_start,
            exact_end,
            observed_at,
        )?;

        let mut sessions = Vec::with_capacity(views.len());
        for view in &views {
            match self.automation_review_snapshot(&view.session_id) {
                Ok(snapshot) => {
                    sessions.push(OwnedDailySettlementSession::Full(Box::new(snapshot)));
                }
                Err(LabError::ResourceLimit(_)) => {
                    let bounded = self.automation_bounded_daily_debrief_inputs(
                        view,
                        kst_date,
                        kst_start,
                        kst_end,
                        observed_at,
                        opening_equity.as_ref(),
                        observed_equity.as_ref(),
                    )?;
                    sessions.push(OwnedDailySettlementSession::Bounded(Box::new(bounded)));
                }
                Err(error) => return Err(error),
            }
        }

        let external_flows = load_account_settlement_external_flows(
            &self.connection,
            account_identity,
            mode,
            kst_start,
            kst_end,
            observed_at,
            historical_day,
            opening_equity.as_ref(),
            observed_equity.as_ref(),
        )?;

        let day_receipt = self.automation_latest_debrief_receipt(
            account_identity,
            mode,
            observed_at,
            Some(kst_date),
        )?;
        let has_persisted_account_activity = !sessions.is_empty()
            || opening_equity.is_some()
            || observed_equity.is_some()
            || has_account_snapshot_before(&self.connection, account_identity, mode, kst_end)?;

        Ok(OwnedAccountDailySettlementInputs {
            account_identity: account_identity.to_owned(),
            mode,
            kst_date: kst_date.to_owned(),
            observed_at_utc: observed_at,
            opening_equity,
            observed_equity,
            external_flows,
            sessions,
            day_receipt,
            has_persisted_account_activity,
        })
    }

    /// Compute the account-level composite KST daily settlement directly on the storage owner.
    ///
    /// # Errors
    /// Propagates input loading, validation, and accounting projection failures.
    pub fn automation_account_daily_settlement(
        &mut self,
        account_identity: &str,
        mode: AutomationSessionMode,
        kst_date: &str,
        observed_at: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationAccountDailySettlement, LabError> {
        let inputs = self.automation_account_daily_settlement_inputs(
            account_identity,
            mode,
            kst_date,
            observed_at,
            live_execution_policy,
        )?;
        inputs.project(None)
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

fn resolve_account_equity_freshness_bounds(
    connection: &rusqlite::Connection,
    account_identity: &str,
    views: &[backcraft_contracts::AutomationSessionView],
) -> Result<(u32, u32), LabError> {
    if views.is_empty() {
        let ref_age = load_live_activation_reference(connection, account_identity)?
            .map_or(DEFAULT_EMPTY_ACCOUNT_EQUITY_MAX_AGE_SECONDS, |reference| {
                reference.view.reference_max_feed_age_seconds
            });
        return Ok((DEFAULT_EMPTY_ACCOUNT_EQUITY_MAX_AGE_SECONDS, ref_age));
    }
    let balance_age = views
        .iter()
        .map(|view| view.risk.max_balance_age_seconds)
        .min()
        .unwrap_or(DEFAULT_EMPTY_ACCOUNT_EQUITY_MAX_AGE_SECONDS);
    let feed_age = views
        .iter()
        .map(|view| view.risk.max_feed_age_seconds)
        .min()
        .unwrap_or(DEFAULT_EMPTY_ACCOUNT_EQUITY_MAX_AGE_SECONDS);
    Ok((balance_age, feed_age))
}

#[expect(
    clippy::too_many_arguments,
    reason = "binds account scope, KST window boundaries, and validated equity observations for external flow loading"
)]
fn load_account_settlement_external_flows(
    connection: &rusqlite::Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    kst_start: UtcTimestamp,
    kst_end: UtcTimestamp,
    observed_at: UtcTimestamp,
    historical_day: bool,
    opening_equity: Option<&backcraft_contracts::DebriefEquityObservation>,
    observed_equity: Option<&backcraft_contracts::DebriefEquityObservation>,
) -> Result<Option<AccountExternalFlowEvidence>, LabError> {
    match mode {
        AutomationSessionMode::Mock => Ok(Some(AccountExternalFlowEvidence::zero()?)),
        AutomationSessionMode::Live => {
            let opening_valid = opening_equity.filter(|obs| {
                is_valid_debrief_equity_observation(
                    obs,
                    account_identity,
                    mode,
                    observed_at,
                    Some(kst_start),
                    None,
                )
            });
            let observed_valid = observed_equity.filter(|obs| {
                is_valid_debrief_equity_observation(
                    obs,
                    account_identity,
                    mode,
                    observed_at,
                    historical_day.then_some(kst_end),
                    Some(kst_start),
                )
            });
            match (opening_valid, observed_valid) {
                (Some(open), Some(close)) if close.snapshot_sequence >= open.snapshot_sequence => {
                    let cap = i64::try_from(MAX_AUTOMATION_REVIEW_FACTS).unwrap_or(i64::MAX - 1);
                    Ok(Some(account_flow::acknowledged_account_flow_between(
                        connection,
                        account_identity,
                        open.snapshot_sequence,
                        close.snapshot_sequence,
                        cap,
                    )?))
                }
                _ => Ok(None),
            }
        }
    }
}

fn validate_receipt_clock_and_scope(
    receipt: &AlexandriaDebriefReceipt,
    now: UtcTimestamp,
) -> Result<(), LabError> {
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
    Ok(())
}

fn receipt_already_imported(
    connection: &rusqlite::Connection,
    account_identity: &str,
    mode: &str,
    kst_date: &str,
    source_digest: &str,
    receipt_json: &str,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_debrief_receipts
         WHERE account_identity=?1 AND source_mode=?2 AND kst_date=?3
           AND source_digest=?4 AND receipt_json=?5)",
            params![
                account_identity,
                mode,
                kst_date,
                source_digest,
                receipt_json
            ],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sql_error)
}

fn load_account_session_ids_for_day(
    connection: &rusqlite::Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    kst_end: UtcTimestamp,
    observed_at: UtcTimestamp,
) -> Result<Vec<AutomationSessionId>, LabError> {
    let cap = i64::try_from(MAX_ACCOUNT_SETTLEMENT_SESSIONS)
        .map_err(|_| LabError::ResourceLimit("settlement session cap overflow".into()))?;
    let mut statement = connection
        .prepare(
            "SELECT session_id, created_at_utc FROM automation_sessions
             WHERE account_identity=?1 AND mode=?2
             ORDER BY session_id ASC LIMIT ?3",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(params![account_identity, mode_name(mode), cap + 1], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    if rows.len() > MAX_ACCOUNT_SETTLEMENT_SESSIONS {
        return Err(LabError::ResourceLimit(
            "account daily settlement session cap exceeded".into(),
        ));
    }
    let mut ids = Vec::with_capacity(rows.len());
    for (raw_id, raw_created) in rows {
        let created_at = UtcTimestamp::parse_rfc3339(&raw_created)?;
        if created_at < kst_end && created_at <= observed_at {
            ids.push(AutomationSessionId::new(raw_id)?);
        }
    }
    Ok(ids)
}

fn has_account_snapshot_before(
    connection: &rusqlite::Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    kst_end: UtcTimestamp,
) -> Result<bool, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT observed_at_utc FROM automation_account_snapshots
             WHERE account_identity=?1 AND source_mode=?2
             ORDER BY observed_at_utc ASC LIMIT 1",
        )
        .map_err(sql_error)?;
    let earliest: Option<String> = statement
        .query_row(params![account_identity, mode_name(mode)], |row| row.get(0))
        .optional()
        .map_err(sql_error)?;
    earliest
        .as_deref()
        .map(|raw| Ok::<bool, LabError>(UtcTimestamp::parse_rfc3339(raw)? < kst_end))
        .transpose()
        .map(|opt| opt.unwrap_or(false))
}

fn receipt_clock(at: UtcTimestamp) -> String {
    at.0.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        AlexandriaSessionDigest, AssetQuantity, AutomationDailyDebriefCompleteness,
        AutomationIntentId, AutomationRiskPolicy, CandleInterval, CandleObservation, CandleRecord,
        ContentHash, FrozenPolicyRevision, ObservationId, PolicyId, PolicyOrigin, PolicyRevisionId,
        PolicyRevisionRef, PriceKrw, QuoteAmount, alexandria_daily_debrief_logical_key,
        observation_digest,
    };
    use backcraft_upbit::upbit::client::UpbitAccountBalance;
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn dec(raw: &str) -> Decimal {
        Decimal::from_str(raw).expect("valid decimal")
    }

    fn ts(raw: &str) -> UtcTimestamp {
        UtcTimestamp::parse_rfc3339(raw).expect("valid timestamp")
    }

    fn temp_root(label: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-debrief-store-{label}-{}-{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).expect("create temp root");
        root
    }

    fn frozen_policy() -> FrozenPolicyRevision {
        let (_, family, definition) = backcraft_contracts::builtin_policy_definitions()
            .expect("builtin seeds")
            .into_iter()
            .next()
            .expect("seed policy");
        FrozenPolicyRevision {
            reference: PolicyRevisionRef {
                policy_id: PolicyId::new("debrief-store-policy").expect("policy id"),
                revision_id: PolicyRevisionId::new("debrief-store-rev").expect("rev id"),
                definition_digest: ContentHash::of_value(&definition).expect("policy digest"),
            },
            revision_number: 1,
            parent_revision_id: None,
            family,
            origin: PolicyOrigin::Builtin,
            definition,
        }
    }

    fn risk_policy() -> AutomationRiskPolicy {
        AutomationRiskPolicy {
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_order_notional_krw: QuoteAmount::new(dec("500000")).expect("max order"),
            max_daily_notional_krw: QuoteAmount::new(dec("5000000")).expect("max daily"),
            max_asset_exposure_krw: QuoteAmount::new(dec("1000000")).expect("max exposure"),
            max_daily_loss_krw: QuoteAmount::new(dec("100000")).expect("max loss"),
            max_open_orders: 4,
            max_orders_per_interval: 2,
            max_balance_age_seconds: 3_600,
            max_feed_age_seconds: 3_600,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "seeds one deterministic flat round-trip session directly in SQLite for settlement and receipt verification"
    )]
    fn seed_round_trip_mock_session(
        store: &mut Store,
        session_id: &str,
        market: &str,
        buy_price: &str,
        sell_price: &str,
        qty: &str,
        buy_fee: &str,
        sell_fee: &str,
    ) -> Result<(), LabError> {
        let policy = frozen_policy();
        let risk = risk_policy();
        store
            .connection
            .execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                 ) VALUES (?1,?2,'mock:upbit-default','MOCK','RUNNING',1,?3,?4,?5,'h1',?6,'{}',\
                           '2026-01-01T00:00:00Z','2026-01-01T15:00:00Z')",
                params![
                    session_id,
                    format!("start-{session_id}"),
                    serde_json::to_string(&policy.reference).map_err(json_error)?,
                    serde_json::to_string(&policy).map_err(json_error)?,
                    market,
                    serde_json::to_string(&risk).map_err(json_error)?,
                ],
            )
            .map_err(sql_error)?;

        let sid = AutomationSessionId::new(session_id)?;
        let buy_funds = (dec(buy_price) * dec(qty)).to_string();
        let sell_funds = (dec(sell_price) * dec(qty)).to_string();

        for (hour, action, side, price_str, funds_str, fee_str) in [
            (1_u32, "BUY", "BID", buy_price, buy_funds.as_str(), buy_fee),
            (
                2_u32,
                "SELL",
                "ASK",
                sell_price,
                sell_funds.as_str(),
                sell_fee,
            ),
        ] {
            let close_str = format!("2026-01-01T{hour:02}:00:00Z");
            let open_str = format!("2026-01-01T{:02}:00:00Z", hour - 1);
            let candle = CandleRecord {
                market: market.into(),
                interval: CandleInterval::H1,
                open_time_utc: ts(&open_str),
                close_time_utc: ts(&close_str),
                open: PriceKrw::new(dec(price_str))?,
                high: PriceKrw::new(dec(price_str))?,
                low: PriceKrw::new(dec(price_str))?,
                close: PriceKrw::new(dec(price_str))?,
                volume: AssetQuantity::new(dec(qty))?,
                quote_turnover: QuoteAmount::new(dec(funds_str))?,
                completed: true,
            };
            let digest = observation_digest(&candle)?;
            let obs = CandleObservation {
                id: ObservationId::from_seed(digest.as_str()),
                candle,
                content_digest: digest,
                raw_object_ids: Vec::new(),
                constituent_ids: Vec::new(),
            };
            let intent_id = AutomationIntentId::from_seed(&format!("{session_id}-intent-{hour}"));
            assert!(store.automation_record_decision(
                &sid,
                &obs,
                "{}",
                &intent_id,
                action,
                &serde_json::json!({
                    "decision_time_utc": close_str,
                    "policy_ref": policy.reference,
                }),
                ts(&format!("2026-01-01T{hour:02}:00:01Z")),
            )?);
            let order_id = format!("auto-{session_id}-{hour}");
            let fill_uuid = format!("fill-{session_id}-{hour}");
            let fill_time = format!("2026-01-01T{hour:02}:00:05Z");
            let record_time = format!("2026-01-01T{hour:02}:00:06Z");
            let base = market.strip_prefix("KRW-").unwrap_or("BTC");
            let locked_currency = if side == "BID" { "KRW" } else { base };
            store
                .connection
                .execute(
                    "INSERT INTO automation_orders(\
                         client_identifier,intent_id,session_id,account_identity,order_request_json,\
                         rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                         decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                         reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                         locked_amount,locked_currency,trades_count,venue_created_at_utc,created_at_utc,updated_at_utc\
                     ) VALUES (?1,?2,?3,'mock:upbit-default','{}','{}',?4,?5,?6,'FILLED',\
                               ?7,?8,'0',?9,'0',?10,'0',?11,'0',?10,'0',?12,1,?13,?13,?14)",
                    params![
                        order_id,
                        intent_id.as_str(),
                        session_id,
                        ContentHash::of_bytes(order_id.as_bytes()).as_str(),
                        market,
                        side,
                        funds_str,
                        price_str,
                        base,
                        fee_str,
                        qty,
                        locked_currency,
                        format!("2026-01-01T{hour:02}:00:02Z"),
                        record_time,
                    ],
                )
                .map_err(sql_error)?;
            store
                .connection
                .execute(
                    "INSERT INTO automation_fills(\
                         trade_uuid,client_identifier,session_id,market,side,price_krw,volume,funds_krw,\
                         trade_time_utc,source_digest,created_at_utc\
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                    params![
                        fill_uuid,
                        order_id,
                        session_id,
                        market,
                        side,
                        price_str,
                        qty,
                        funds_str,
                        fill_time,
                        ContentHash::of_bytes(fill_uuid.as_bytes()).as_str(),
                        record_time,
                    ],
                )
                .map_err(sql_error)?;
            store
                .connection
                .execute(
                    "UPDATE automation_intents SET state='ORDER_RECONCILED' WHERE intent_id=?1",
                    [intent_id.as_str()],
                )
                .map_err(sql_error)?;
            store
                .connection
                .execute(
                    "INSERT INTO automation_fee_accruals(\
                         client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
                     ) VALUES (?1,1,?2,?2,?3)",
                    params![order_id, fee_str, record_time],
                )
                .map_err(sql_error)?;
        }
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end SQLite proof for multi-session settlement, pre-v31 preservation, partial rejection, idempotency, and late-fill amendment"
    )]
    fn multisession_settlement_receipt_import_preserves_pre_v31_and_late_fill_amendments()
    -> Result<(), LabError> {
        let root = temp_root("multisession-v31-late");
        let mut store = Store::open(&root)?;
        let day = "2026-01-01";
        let (day_start, day_end) = kst_day_utc_bounds(day)?;
        let account = "mock:upbit-default";

        // Seed opening daily baseline & exact KST midnight snapshots:
        // Opening: 1,000,000 KRW; BTC +30,000, ETH -10,000 => Closing: 1,020,000 KRW.
        let open_balances = vec![
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: dec("1000000"),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: Decimal::ZERO,
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "ETH".into(),
                balance: Decimal::ZERO,
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ];
        let close_balances = vec![
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: dec("1020000"),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: Decimal::ZERO,
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "ETH".into(),
                balance: Decimal::ZERO,
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ];
        let open_json = serde_json::to_string(&open_balances).map_err(json_error)?;
        let open_digest = ContentHash::of_value(&open_balances)?;
        store
            .connection
            .execute(
                "INSERT INTO automation_account_days(\
                     account_identity,day_utc,baseline_equity_krw,baseline_balances_json,\
                     baseline_balances_digest,created_at_utc\
                 ) VALUES (?1,'2025-12-31','1000000',?2,?3,?4)",
                params![
                    account,
                    open_json,
                    open_digest.as_str(),
                    day_start.to_rfc3339()
                ],
            )
            .map_err(sql_error)?;
        store.automation_record_account_snapshot(
            account,
            AutomationSessionMode::Mock,
            day_start,
            day_start,
            &open_balances,
        )?;
        store.automation_record_account_snapshot(
            account,
            AutomationSessionMode::Mock,
            ts("2026-01-01T00:50:00Z"),
            ts("2026-01-01T00:50:00Z"),
            &open_balances,
        )?;
        seed_round_trip_mock_session(
            &mut store, "sess-btc", "KRW-BTC", "100000", "131000", "1", "500", "500",
        )?;
        seed_round_trip_mock_session(
            &mut store, "sess-eth", "KRW-ETH", "50000", "40500", "1", "250", "250",
        )?;
        store.automation_record_account_snapshot(
            account,
            AutomationSessionMode::Mock,
            day_end,
            day_end,
            &close_balances,
        )?;

        let t1 = ts("2026-01-01T16:00:00Z");
        let settlement = store.automation_account_daily_settlement(
            account,
            AutomationSessionMode::Mock,
            day,
            t1,
            LiveExecutionPolicy::Disabled,
        )?;
        assert_eq!(
            settlement.completeness,
            AutomationDailyDebriefCompleteness::CompleteWithTrades
        );
        assert_eq!(
            settlement
                .strategy_net_pnl_total_krw
                .expect("strategy")
                .get(),
            dec("20000")
        );
        assert_eq!(
            settlement.account_equity_change_krw.expect("change").get(),
            dec("20000")
        );
        assert_eq!(
            settlement
                .reconciliation_residual_krw
                .expect("residual")
                .get(),
            Decimal::ZERO
        );

        // 1. Pre-v31 historical receipt stored before migration 0031: fail closed without rewriting!
        let btc_id = AutomationSessionId::new("sess-btc")?;
        let mut pre_v31_btc_snapshot = store.automation_review_snapshot(&btc_id)?;
        for fill in &mut pre_v31_btc_snapshot.fills {
            fill.receipt_sequence = None;
            fill.receipt_order_inferred = false;
        }
        let (open_eq, close_eq) = store.automation_account_debrief_equity(
            account,
            AutomationSessionMode::Mock,
            3_600,
            3_600,
            day_start,
            Some(day_end),
            t1,
        )?;
        let pre_v31_btc_debrief =
            backcraft_reporting::reporting::debrief::project_automation_debrief(
                &pre_v31_btc_snapshot,
                account,
                day,
                t1,
                open_eq.as_ref(),
                close_eq.as_ref(),
                None,
            )?;
        let logical_key = alexandria_daily_debrief_logical_key(account, day)?;
        let legacy_pre_v31_receipt = AlexandriaDebriefReceipt {
            mode: AutomationSessionMode::Mock,
            account_identity: account.into(),
            kst_date: day.into(),
            logical_key: logical_key.clone(),
            source_digest: pre_v31_btc_debrief.source_digest.clone(),
            source_digest_version: None,
            session_digests: Vec::new(),
            supersedes_source_digest: None,
            note_id: "alex-note-20260101".into(),
            note_content_hash: ContentHash::of_bytes(b"pre-v31 note"),
            canonical_identity_resolved: Some(true),
            source_readable: Some(true),
            indexed: Some(true),
            duplicate_safe: Some(true),
            vector_indexed: None,
            graph_linked: None,
            temporal_linked: None,
            provider_verified_at_utc: Some(ts("2026-01-01T15:30:00Z")),
            observed_at_utc: ts("2026-01-01T15:30:00Z"),
        };
        assert!(store.automation_import_debrief_receipt(&legacy_pre_v31_receipt, t1)?);

        let with_pre_v31 = store.automation_account_daily_settlement(
            account,
            AutomationSessionMode::Mock,
            day,
            t1,
            LiveExecutionPolicy::Disabled,
        )?;
        assert!(with_pre_v31.alexandria_receipt.is_none());
        assert!(
            with_pre_v31
                .unavailable_reasons
                .contains(&Unavailable::AlexandriaReceiptPreV31DigestBoundary)
        );
        // Trying to re-import a pre-v31 digest at a newer clock through verified import fails closed.
        let mut newer_pre_v31 = legacy_pre_v31_receipt.clone();
        newer_pre_v31.observed_at_utc = ts("2026-01-01T15:45:00Z");
        let pre_v31_err = store
            .automation_verify_and_import_debrief_receipt(
                &newer_pre_v31,
                t1,
                LiveExecutionPolicy::Disabled,
                true,
            )
            .expect_err("pre-v31 receipt must be rejected by verified importer");
        assert!(pre_v31_err.to_string().contains("pre-0031"));

        // 2. Partial session coverage (only BTC) is rejected fail-closed!
        let partial_receipt = AlexandriaDebriefReceipt {
            source_digest: settlement.sessions[0].source_digest.clone(),
            source_digest_version: Some(DebriefSourceDigestVersion::V31ReceiptSequence),
            session_digests: vec![AlexandriaSessionDigest {
                session_id: settlement.sessions[0].session_id.clone(),
                source_digest: settlement.sessions[0].source_digest.clone(),
                source_digest_version: Some(settlement.sessions[0].source_digest_version),
            }],
            supersedes_source_digest: Some(legacy_pre_v31_receipt.source_digest.clone()),
            observed_at_utc: t1,
            provider_verified_at_utc: Some(t1),
            ..legacy_pre_v31_receipt.clone()
        };
        let partial_err = store
            .automation_verify_and_import_debrief_receipt(
                &partial_receipt,
                t1,
                LiveExecutionPolicy::Disabled,
                true,
            )
            .expect_err("partial multi-session receipt must fail closed");
        assert!(
            partial_err
                .to_string()
                .contains("does not cover every session")
        );

        // 3. Valid composite receipt covering both BTC & ETH succeeds and is idempotent.
        let composite_r1 = AlexandriaDebriefReceipt {
            source_digest: settlement.source_digest.clone(),
            source_digest_version: Some(DebriefSourceDigestVersion::AccountCompositeV1),
            session_digests: settlement
                .sessions
                .iter()
                .map(|item| AlexandriaSessionDigest {
                    session_id: item.session_id.clone(),
                    source_digest: item.source_digest.clone(),
                    source_digest_version: Some(item.source_digest_version),
                })
                .collect(),
            supersedes_source_digest: Some(legacy_pre_v31_receipt.source_digest.clone()),
            note_content_hash: ContentHash::of_bytes(b"composite v1 note"),
            observed_at_utc: t1,
            provider_verified_at_utc: Some(t1),
            ..legacy_pre_v31_receipt.clone()
        };
        let imported_r1 = store.automation_verify_and_import_debrief_receipt(
            &composite_r1,
            t1,
            LiveExecutionPolicy::Disabled,
            true,
        )?;
        assert!(imported_r1.stored);
        assert_eq!(imported_r1.session_count, 2);

        let reimported_r1 = store.automation_verify_and_import_debrief_receipt(
            &composite_r1,
            t1,
            LiveExecutionPolicy::Disabled,
            true,
        )?;
        assert!(!reimported_r1.stored);

        // 4. Late fill arrives at 18:00Z for an order traded inside 2026-01-01 -> triggers amendment (`정정본`).
        let late_record = "2026-01-01T18:00:00Z";
        let late_trade = "2026-01-01T03:00:05Z";
        let late_intent = AutomationIntentId::from_seed("sess-btc-late-intent");
        let late_candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::H1,
            open_time_utc: ts("2026-01-01T02:00:00Z"),
            close_time_utc: ts("2026-01-01T03:00:00Z"),
            open: PriceKrw::new(dec("130000"))?,
            high: PriceKrw::new(dec("130000"))?,
            low: PriceKrw::new(dec("130000"))?,
            close: PriceKrw::new(dec("130000"))?,
            volume: AssetQuantity::new(dec("1"))?,
            quote_turnover: QuoteAmount::new(dec("130000"))?,
            completed: true,
        };
        let late_obs_digest = observation_digest(&late_candle)?;
        let late_obs = CandleObservation {
            id: ObservationId::from_seed(late_obs_digest.as_str()),
            candle: late_candle,
            content_digest: late_obs_digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        };
        assert!(store.automation_record_decision(
            &btc_id,
            &late_obs,
            "{}",
            &late_intent,
            "BUY",
            &serde_json::json!({
                "decision_time_utc": "2026-01-01T03:00:00Z",
                "policy_ref": frozen_policy().reference,
            }),
            ts("2026-01-01T03:00:01Z"),
        )?);
        store
            .connection
            .execute(
                "INSERT INTO automation_orders(\
                     client_identifier,intent_id,session_id,account_identity,order_request_json,\
                     rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                     decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                     reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                     locked_amount,locked_currency,trades_count,venue_created_at_utc,created_at_utc,updated_at_utc\
                 ) VALUES ('auto-sess-btc-late',?1,'sess-btc','mock:upbit-default','{}','{}',?2,'KRW-BTC','BID','FILLED',\
                           '13000','130000','0','BTC','0','0','0','0.1','0','0','0','KRW',1,?3,?3,?4)",
                params![
                    late_intent.as_str(),
                    ContentHash::of_bytes(b"auto-sess-btc-late").as_str(),
                    "2026-01-01T03:00:02Z",
                    late_record,
                ],
            )
            .map_err(sql_error)?;
        store
            .connection
            .execute(
                "INSERT INTO automation_fills(\
                     trade_uuid,client_identifier,session_id,market,side,price_krw,volume,funds_krw,\
                     trade_time_utc,source_digest,created_at_utc\
                 ) VALUES ('fill-sess-btc-late','auto-sess-btc-late','sess-btc','KRW-BTC','BID',\
                           '130000','0.1','13000',?1,?2,?3)",
                params![
                    late_trade,
                    ContentHash::of_bytes(b"fill-sess-btc-late").as_str(),
                    late_record,
                ],
            )
            .map_err(sql_error)?;

        let t2 = ts("2026-01-01T18:30:00Z");
        let after_late = store.automation_account_daily_settlement(
            account,
            AutomationSessionMode::Mock,
            day,
            t2,
            LiveExecutionPolicy::Disabled,
        )?;
        assert_eq!(after_late.late_received_fill_count, 1);
        assert!(after_late.alexandria_receipt.is_none());
        assert!(after_late.amendment_required);
        assert_eq!(
            after_late.prior_verified_source_digest,
            Some(composite_r1.source_digest.clone())
        );
        assert_eq!(
            after_late.superseded_alexandria_receipt,
            Some(composite_r1.clone())
        );

        // Retrying original R1 after a lost reply remains safely idempotent (stored: false).
        let retry_r1 = store.automation_verify_and_import_debrief_receipt(
            &composite_r1,
            t2,
            LiveExecutionPolicy::Disabled,
            true,
        )?;
        assert!(!retry_r1.stored);

        // Import amended receipt R2 referencing R1.source_digest.
        let composite_r2 = AlexandriaDebriefReceipt {
            source_digest: after_late.source_digest.clone(),
            source_digest_version: Some(DebriefSourceDigestVersion::AccountCompositeV1),
            session_digests: after_late
                .sessions
                .iter()
                .map(|item| AlexandriaSessionDigest {
                    session_id: item.session_id.clone(),
                    source_digest: item.source_digest.clone(),
                    source_digest_version: Some(item.source_digest_version),
                })
                .collect(),
            supersedes_source_digest: Some(composite_r1.source_digest.clone()),
            note_content_hash: ContentHash::of_bytes(b"amended composite v2 note"),
            observed_at_utc: t2,
            provider_verified_at_utc: Some(t2),
            ..composite_r1.clone()
        };
        let imported_r2 = store.automation_verify_and_import_debrief_receipt(
            &composite_r2,
            t2,
            LiveExecutionPolicy::Disabled,
            true,
        )?;
        assert!(imported_r2.stored);

        // All three historical rows (pre-v31, R1, R2) are preserved intact in SQLite!
        let row_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_debrief_receipts",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(row_count, 3);
        let pre_v31_still_intact: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_debrief_receipts WHERE source_digest=?1",
                [legacy_pre_v31_receipt.source_digest.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(pre_v31_still_intact, 1);

        let final_settlement = store.automation_account_daily_settlement(
            account,
            AutomationSessionMode::Mock,
            day,
            t2,
            LiveExecutionPolicy::Disabled,
        )?;
        assert_eq!(final_settlement.alexandria_receipt, Some(composite_r2));
        assert!(!final_settlement.amendment_required);

        store.close()?;
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
