//! Account UTC-day starting baseline verification, legacy MOCK compatibility,
//! and verified prior-day ledger rollover.

use super::{
    Store, activation_reference_exists, from_sql_u64, json_error,
    latest_account_market_mark_with_time, load_mock_venue_balances, mock_account_snapshot_matches,
    mock_venue_has_any_trade, mock_wallet_matches_genesis, mode_name, parse_decimal, parse_mode,
    sql_error, validate_account_balance_ledger, validate_account_identity,
};
use backcraft_contracts::{
    AssetQuantity, AutomationAccountDayBaselineInput, AutomationAccountDayBaselineView,
    AutomationAssetValuationBasis, AutomationBaselineAssetEntry, AutomationBaselineAssetInput,
    AutomationBaselineExchangeEvidence, AutomationBaselineId, AutomationBaselineSource,
    AutomationBaselineVerificationState, AutomationLegacyMockBaselineView, AutomationRiskPolicy,
    AutomationSessionMode, CandleObservation, ContentHash, LabError, MarketId, ObservationId,
    PriceKrw, QuoteAmount, RequestId, UtcTimestamp, observation_digest, parse_day_start_utc,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

impl Store {
    /// Fast read-only eligibility check for automatic UTC midnight LIVE day baseline rollover.
    ///
    /// Returns `Ok(true)` only when the current UTC day has no recorded baseline yet,
    /// the prior UTC day (`day - 1`) has a `VERIFIED` LIVE baseline, and the account has
    /// neither nonterminal orders nor same-day fill/fee activity.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_live_day_rollover_eligible(
        &self,
        account_identity: &str,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        validate_account_identity(AutomationSessionMode::Live, account_identity)?;
        let current_day = now.0.format("%Y-%m-%d").to_string();
        let day_start = parse_day_start_utc(&current_day)?;
        if account_day_baseline_exists(&self.connection, account_identity, &current_day)? {
            return Ok(false);
        }
        let prev_day = (day_start.0 - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let Some(previous) =
            load_account_day_baseline_view(&self.connection, account_identity, &prev_day)?
        else {
            return Ok(false);
        };
        if previous.mode != AutomationSessionMode::Live
            || !previous.sufficient_for_risk_admission
            || previous.verification_state != AutomationBaselineVerificationState::Verified
        {
            return Ok(false);
        }
        if account_has_nonterminal_orders(&self.connection, account_identity)?
            || account_day_has_recorded_activity(
                &self.connection,
                account_identity,
                AutomationSessionMode::Live,
                day_start,
                now,
            )?
        {
            return Ok(false);
        }
        Ok(true)
    }

    /// Validate all LIVE rollover preconditions against fresh venue balances and finalized
    /// `00:00:00Z` candle marks before persisting any snapshot or baseline row.
    ///
    /// Returns `Ok(None)` when rollover is not currently needed or when a finalized
    /// `00:00:00Z` candle mark is not yet persisted (failing closed without poisoning
    /// the day with a blocked baseline). Returns `Err(LabError::Conflict)` if venue
    /// balances diverge from `prior_day_baseline + fills - fees`.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_prepare_live_day_rollover_input(
        &self,
        account_identity: &str,
        balances: &[UpbitAccountBalance],
        now: UtcTimestamp,
    ) -> Result<Option<AutomationAccountDayBaselineInput>, LabError> {
        if !self.automation_live_day_rollover_eligible(account_identity, now)? {
            return Ok(None);
        }
        let current_day = now.0.format("%Y-%m-%d").to_string();
        let day_start = parse_day_start_utc(&current_day)?;
        let prev_day = (day_start.0 - chrono::Duration::days(1))
            .format("%Y-%m-%d")
            .to_string();
        let Some(previous) =
            load_account_day_baseline_view(&self.connection, account_identity, &prev_day)?
        else {
            return Ok(None);
        };
        validate_balances_against_prior_day_baseline(
            &self.connection,
            account_identity,
            &previous,
            now,
            balances,
        )?;
        if account_has_any_day_baseline(&self.connection, account_identity)?
            || activation_reference_exists(&self.connection, account_identity)?
        {
            validate_account_balance_ledger(&self.connection, account_identity, now, balances)?;
        }

        let mut sorted = balances.to_vec();
        sorted.sort_by(|lhs, rhs| lhs.currency.cmp(&rhs.currency));
        let mut assets = Vec::with_capacity(sorted.len() + 1);
        let mut has_krw = false;
        for balance in &sorted {
            let free = AssetQuantity::new(balance.balance)?;
            let locked = AssetQuantity::new(balance.locked)?;
            let total_dec = balance.balance.checked_add(balance.locked).ok_or_else(|| {
                LabError::DataCorrupt("live rollover balance total exceeds decimal capacity".into())
            })?;
            if balance.currency == "KRW" {
                has_krw = true;
                assets.push(AutomationBaselineAssetInput {
                    currency: "KRW".into(),
                    free,
                    locked,
                    valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                    mark_price_krw: None,
                });
            } else if total_dec == Decimal::ZERO {
                assets.push(AutomationBaselineAssetInput {
                    currency: balance.currency.clone(),
                    free,
                    locked,
                    valuation_basis: AutomationAssetValuationBasis::ZeroBalance,
                    mark_price_krw: None,
                });
            } else {
                let market = MarketId::parse_upbit(&format!("KRW-{}", balance.currency))?;
                let Some((close_price, _, _)) = resolve_midnight_candle_observation(
                    &self.connection,
                    account_identity,
                    &market,
                    day_start,
                )?
                else {
                    return Ok(None);
                };
                assets.push(AutomationBaselineAssetInput {
                    currency: balance.currency.clone(),
                    free,
                    locked,
                    valuation_basis: AutomationAssetValuationBasis::FinalizedCandleClose,
                    mark_price_krw: Some(close_price),
                });
            }
        }
        if !has_krw {
            assets.push(AutomationBaselineAssetInput {
                currency: "KRW".into(),
                free: AssetQuantity::new(Decimal::ZERO)?,
                locked: AssetQuantity::new(Decimal::ZERO)?,
                valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                mark_price_krw: None,
            });
            assets.sort_by(|lhs, rhs| lhs.currency.cmp(&rhs.currency));
        }

        let input = AutomationAccountDayBaselineInput {
            account_identity: account_identity.to_owned(),
            day_utc: current_day,
            reference_time_utc: day_start,
            source: AutomationBaselineSource::PriorDayVerifiedLedgerRollover,
            assets,
            operator_note: Some("automatic UTC midnight verified ledger rollover".into()),
        };
        input.validate()?;
        Ok(Some(input))
    }
}

pub(super) fn account_day_exists(
    connection: &Connection,
    account_identity: &str,
    day: &str,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT 1 FROM automation_account_days WHERE account_identity=?1 AND day_utc=?2",
            params![account_identity, day],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
        .map_err(sql_error)
}

pub(super) fn account_has_any_day_baseline(
    connection: &Connection,
    account_identity: &str,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_account_days WHERE account_identity=?1)",
            [account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

pub(super) fn account_day_baseline_exists(
    connection: &Connection,
    account_identity: &str,
    day: &str,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_account_day_baselines \
             WHERE account_identity=?1 AND day_utc=?2)",
            params![account_identity, day],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

struct PersistedAccountDayBaseline {
    record_json: String,
    baseline_id: String,
    mode: String,
    reference_time_utc: String,
    source: String,
    verification_state: String,
    sufficient_for_risk_admission: bool,
    total_equity_krw: Option<String>,
    baseline_balances_digest: String,
    baseline_balances_json: String,
    valuation_evidence_json: String,
    block_reasons_json: String,
    baseline_digest: String,
    request_id: Option<String>,
    created_at_utc: String,
}

pub(super) fn load_account_day_baseline_view(
    connection: &Connection,
    account_identity: &str,
    day: &str,
) -> Result<Option<AutomationAccountDayBaselineView>, LabError> {
    let row = connection
        .query_row(
            "SELECT record_json,baseline_id,mode,reference_time_utc,source,verification_state,\
                    sufficient_for_risk_admission,total_equity_krw,baseline_balances_digest,\
                    baseline_balances_json,valuation_evidence_json,block_reasons_json,\
                    baseline_digest,request_id,created_at_utc \
             FROM automation_account_day_baselines \
             WHERE account_identity=?1 AND day_utc=?2",
            params![account_identity, day],
            |row| {
                Ok(PersistedAccountDayBaseline {
                    record_json: row.get(0)?,
                    baseline_id: row.get(1)?,
                    mode: row.get(2)?,
                    reference_time_utc: row.get(3)?,
                    source: row.get(4)?,
                    verification_state: row.get(5)?,
                    sufficient_for_risk_admission: row.get(6)?,
                    total_equity_krw: row.get(7)?,
                    baseline_balances_digest: row.get(8)?,
                    baseline_balances_json: row.get(9)?,
                    valuation_evidence_json: row.get(10)?,
                    block_reasons_json: row.get(11)?,
                    baseline_digest: row.get(12)?,
                    request_id: row.get(13)?,
                    created_at_utc: row.get(14)?,
                })
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let view: AutomationAccountDayBaselineView =
        serde_json::from_str(&row.record_json).map_err(json_error)?;
    if view.account_identity != account_identity
        || view.day_utc != day
        || view.baseline_id.as_str() != row.baseline_id
        || mode_name(view.mode) != row.mode
        || view.reference_time_utc.to_rfc3339() != row.reference_time_utc
        || baseline_source_name(view.source) != row.source
        || baseline_verification_state_name(view.verification_state) != row.verification_state
        || view.sufficient_for_risk_admission != row.sufficient_for_risk_admission
        || view.total_equity_krw.map(|equity| equity.get().to_string()) != row.total_equity_krw
        || serde_json::to_string(&view.exchange_evidence).map_err(json_error)?
            != row.valuation_evidence_json
        || serde_json::to_string(&view.block_reasons).map_err(json_error)? != row.block_reasons_json
        || view.baseline_digest.as_str() != row.baseline_digest
        || view.request_id.as_ref().map(RequestId::as_str) != row.request_id.as_deref()
        || view.recorded_at_utc.to_rfc3339() != row.created_at_utc
        || compute_baseline_digest(&view)? != view.baseline_digest
    {
        return Err(LabError::DataCorrupt(
            "persisted account day baseline failed record, status, identity, or digest verification"
                .into(),
        ));
    }
    let balances: Vec<UpbitAccountBalance> =
        serde_json::from_str(&row.baseline_balances_json).map_err(json_error)?;
    if ContentHash::of_value(&balances)?.as_str() != row.baseline_balances_digest {
        return Err(LabError::DataCorrupt(
            "persisted account day baseline failed balance digest verification".into(),
        ));
    }
    let input_assets = view
        .assets
        .iter()
        .map(|asset| AutomationBaselineAssetInput {
            currency: asset.currency.clone(),
            free: asset.free,
            locked: asset.locked,
            valuation_basis: asset.valuation_basis,
            mark_price_krw: asset.mark_price_krw,
        })
        .collect::<Vec<_>>();
    verify_baseline_assets_match_snapshot(&input_assets, &balances)?;
    Ok(Some(view))
}

#[expect(
    clippy::too_many_lines,
    reason = "exact prior-day baseline + fills - fees balance verification forms one atomic ledger invariant"
)]
fn validate_balances_against_prior_day_baseline(
    connection: &Connection,
    account_identity: &str,
    prior_day: &AutomationAccountDayBaselineView,
    observed_at: UtcTimestamp,
    balances: &[UpbitAccountBalance],
) -> Result<(), LabError> {
    if prior_day.reference_time_utc > observed_at {
        return Err(LabError::BlockedEvidence(
            "account snapshot predates the prior verified day baseline".into(),
        ));
    }
    let mut expected = BTreeMap::<String, Decimal>::new();
    for asset in &prior_day.assets {
        if asset.currency.is_empty()
            || asset.free.get() < Decimal::ZERO
            || asset.locked.get() < Decimal::ZERO
            || expected.contains_key(&asset.currency)
        {
            return Err(LabError::DataCorrupt(
                "prior verified day baseline has invalid or duplicate currency amounts".into(),
            ));
        }
        let amount = asset
            .free
            .get()
            .checked_add(asset.locked.get())
            .ok_or_else(|| {
                LabError::DataCorrupt(
                    "prior verified day baseline amount exceeds decimal capacity".into(),
                )
            })?;
        expected.insert(asset.currency.clone(), amount);
    }
    expected.entry("KRW".into()).or_insert(Decimal::ZERO);

    let mut statement = connection
        .prepare(
            "SELECT f.market,f.side,f.volume,f.funds_krw,f.trade_time_utc FROM automation_fills f \
             JOIN automation_orders o USING(client_identifier) WHERE o.account_identity=?1 \
             ORDER BY f.trade_time_utc,f.receipt_sequence",
        )
        .map_err(sql_error)?;
    let fills = statement
        .query_map([account_identity], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    drop(statement);

    for (raw_market, side, volume, funds, raw_time) in fills {
        let at = UtcTimestamp::parse_rfc3339(&raw_time)?;
        if at > observed_at {
            return Err(LabError::BlockedEvidence(
                super::balance_ledger::ACCOUNT_SNAPSHOT_PREDATES_FILL_REASON.into(),
            ));
        }
        if at < prior_day.reference_time_utc {
            continue;
        }
        let market = MarketId::parse_upbit(&raw_market)?;
        let volume = parse_decimal(&volume)?;
        let funds = parse_decimal(&funds)?;
        if volume <= Decimal::ZERO || funds <= Decimal::ZERO {
            return Err(LabError::DataCorrupt(
                "persisted account fill has a nonpositive amount".into(),
            ));
        }
        let base_currency = market.base.code().to_owned();
        let base_current = expected
            .get(&base_currency)
            .copied()
            .unwrap_or(Decimal::ZERO);
        let quote_current = expected.get("KRW").copied().unwrap_or(Decimal::ZERO);
        match side.as_str() {
            "BID" => {
                expected.insert(
                    base_currency,
                    base_current.checked_add(volume).ok_or_else(|| {
                        LabError::DataCorrupt("expected rollover base balance overflow".into())
                    })?,
                );
                expected.insert(
                    "KRW".into(),
                    quote_current.checked_sub(funds).ok_or_else(|| {
                        LabError::DataCorrupt("expected rollover quote balance underflow".into())
                    })?,
                );
            }
            "ASK" => {
                expected.insert(
                    base_currency,
                    base_current.checked_sub(volume).ok_or_else(|| {
                        LabError::DataCorrupt("expected rollover base balance underflow".into())
                    })?,
                );
                expected.insert(
                    "KRW".into(),
                    quote_current.checked_add(funds).ok_or_else(|| {
                        LabError::DataCorrupt("expected rollover quote balance overflow".into())
                    })?,
                );
            }
            _ => {
                return Err(LabError::DataCorrupt(
                    "unknown persisted automation fill side".into(),
                ));
            }
        }
    }

    let fee_rows = connection
        .prepare(
            "SELECT f.delta_paid_fee_krw,f.observed_at_utc FROM automation_fee_accruals f \
             JOIN automation_orders o USING(client_identifier) WHERE o.account_identity=?1 \
             ORDER BY f.observed_at_utc,f.client_identifier,f.sequence",
        )
        .map_err(sql_error)?
        .query_map([account_identity], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let mut fees = Decimal::ZERO;
    for (raw_fee, raw_time) in fee_rows {
        let fee_at = UtcTimestamp::parse_rfc3339(&raw_time)?;
        if fee_at > observed_at {
            return Err(LabError::BlockedEvidence(
                super::balance_ledger::ACCOUNT_SNAPSHOT_PREDATES_FEE_REASON.into(),
            ));
        }
        if fee_at < prior_day.reference_time_utc {
            continue;
        }
        let fee = parse_decimal(&raw_fee)?;
        if fee < Decimal::ZERO {
            return Err(LabError::DataCorrupt(
                "persisted cumulative order fee is negative".into(),
            ));
        }
        fees = fees.checked_add(fee).ok_or_else(|| {
            LabError::DataCorrupt("cumulative rollover fees exceed decimal capacity".into())
        })?;
    }
    let quote = expected.get("KRW").copied().unwrap_or(Decimal::ZERO);
    expected.insert(
        "KRW".into(),
        quote.checked_sub(fees).ok_or_else(|| {
            LabError::DataCorrupt("expected rollover quote balance underflow after fees".into())
        })?,
    );

    let mut actual = BTreeMap::<String, Decimal>::new();
    for balance in balances {
        if balance.currency.is_empty()
            || balance.balance < Decimal::ZERO
            || balance.locked < Decimal::ZERO
            || actual.contains_key(&balance.currency)
        {
            return Err(LabError::DataCorrupt(
                "current account snapshot has invalid or duplicate amounts".into(),
            ));
        }
        let amount = balance.balance.checked_add(balance.locked).ok_or_else(|| {
            LabError::DataCorrupt("current account amount exceeds decimal capacity".into())
        })?;
        actual.insert(balance.currency.clone(), amount);
    }
    for currency in expected.keys().chain(actual.keys()) {
        let expected_amount = expected.get(currency).copied().unwrap_or(Decimal::ZERO);
        let actual_amount = actual.get(currency).copied().unwrap_or(Decimal::ZERO);
        if expected_amount != actual_amount {
            return Err(LabError::Conflict(format!(
                "prior-day rollover ledger divergence for {currency}: venue total ({actual_amount}) differs from prior verified baseline plus durable fills minus fees ({expected_amount})"
            )));
        }
    }
    Ok(())
}

struct StoredLegacyMockBaselineRow {
    equity_krw: String,
    balances_digest: String,
    balances_json: String,
    recorded_at_utc: String,
}

struct ValidatedLegacyMockBaselineRecord {
    baseline_equity_krw: QuoteAmount,
    balances_digest: ContentHash,
    recorded_at_utc: UtcTimestamp,
}

pub(super) fn load_legacy_mock_baseline_view(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    day: &str,
    now: UtcTimestamp,
) -> Result<Option<AutomationLegacyMockBaselineView>, LabError> {
    if mode != AutomationSessionMode::Mock {
        return Ok(None);
    }
    validate_account_identity(mode, account_identity).map_err(|_| {
        LabError::DataCorrupt("legacy MOCK baseline has an invalid account identity".into())
    })?;
    let Some(row) = load_legacy_mock_baseline_row(connection, account_identity, day)? else {
        return Ok(None);
    };
    let Some(record) = validate_legacy_mock_baseline_record(connection, day, now, row)? else {
        return Ok(None);
    };
    if account_day_has_recorded_activity(
        connection,
        account_identity,
        AutomationSessionMode::Mock,
        parse_day_start_utc(day)?,
        record.recorded_at_utc,
    )? || !validate_legacy_mock_current_ledger(connection, account_identity, now)?
    {
        return Ok(None);
    }
    Ok(Some(AutomationLegacyMockBaselineView {
        account_identity: account_identity.to_owned(),
        day_utc: day.to_owned(),
        baseline_equity_krw: record.baseline_equity_krw,
        balances_digest: record.balances_digest,
        recorded_at_utc: record.recorded_at_utc,
    }))
}

fn load_legacy_mock_baseline_row(
    connection: &Connection,
    account_identity: &str,
    day: &str,
) -> Result<Option<StoredLegacyMockBaselineRow>, LabError> {
    connection
        .query_row(
            "SELECT baseline_equity_krw,baseline_balances_digest,\
                    baseline_balances_json,created_at_utc \
             FROM automation_account_days \
             WHERE account_identity=?1 AND day_utc=?2",
            params![account_identity, day],
            |row| {
                Ok(StoredLegacyMockBaselineRow {
                    equity_krw: row.get(0)?,
                    balances_digest: row.get(1)?,
                    balances_json: row.get(2)?,
                    recorded_at_utc: row.get(3)?,
                })
            },
        )
        .optional()
        .map_err(sql_error)
}

fn validate_legacy_mock_baseline_record(
    connection: &Connection,
    day: &str,
    now: UtcTimestamp,
    row: StoredLegacyMockBaselineRow,
) -> Result<Option<ValidatedLegacyMockBaselineRecord>, LabError> {
    let day_start = parse_day_start_utc(day)?;
    let recorded_at = UtcTimestamp::parse_rfc3339(&row.recorded_at_utc)?;
    if recorded_at.0.format("%Y-%m-%d").to_string() != day
        || recorded_at < day_start
        || recorded_at > now
    {
        return Err(LabError::DataCorrupt(
            "legacy MOCK baseline local record time does not match its UTC day or current read time"
                .into(),
        ));
    }
    let seed_at = connection
        .query_row(
            "SELECT created_at_utc FROM automation_mock_venue_seed \
             WHERE singleton=1 AND seed_version=1",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    let Some(seed_at) = seed_at else {
        return Ok(None);
    };
    if UtcTimestamp::parse_rfc3339(&seed_at)? > recorded_at {
        return Err(LabError::DataCorrupt(
            "legacy MOCK baseline local record time predates its durable venue seed".into(),
        ));
    }
    let balances: Vec<UpbitAccountBalance> =
        serde_json::from_str(&row.balances_json).map_err(json_error)?;
    let digest = ContentHash::try_from(row.balances_digest).map_err(|error| {
        LabError::DataCorrupt(format!(
            "invalid persisted MOCK legacy balance digest: {error}"
        ))
    })?;
    if ContentHash::of_value(&balances)? != digest {
        return Err(LabError::DataCorrupt(
            "persisted MOCK legacy day baseline failed balance digest verification".into(),
        ));
    }
    validate_mock_legacy_balances(&balances)?;
    let equity = Decimal::from_str_exact(&row.equity_krw).map_err(|error| {
        LabError::DataCorrupt(format!(
            "invalid persisted MOCK legacy day baseline equity: {error}"
        ))
    })?;
    if equity < Decimal::ZERO {
        return Err(LabError::DataCorrupt(
            "persisted MOCK legacy day baseline equity is negative".into(),
        ));
    }
    Ok(Some(ValidatedLegacyMockBaselineRecord {
        baseline_equity_krw: QuoteAmount::new(equity)?,
        balances_digest: digest,
        recorded_at_utc: recorded_at,
    }))
}

fn validate_mock_legacy_balances(balances: &[UpbitAccountBalance]) -> Result<(), LabError> {
    let mut currencies = BTreeSet::new();
    for balance in balances {
        if balance.currency.is_empty()
            || balance.balance < Decimal::ZERO
            || balance.locked < Decimal::ZERO
            || !currencies.insert(balance.currency.as_str())
        {
            return Err(LabError::DataCorrupt(
                "persisted MOCK legacy day baseline has invalid or duplicate currency amounts"
                    .into(),
            ));
        }
    }
    Ok(())
}

fn validate_legacy_mock_current_ledger(
    connection: &Connection,
    account_identity: &str,
    now: UtcTimestamp,
) -> Result<bool, LabError> {
    let latest: Option<(String, String, String, String, String)> = connection
        .query_row(
            "SELECT source_mode,observed_at_utc,created_at_utc,balances_json,balances_digest \
             FROM automation_account_snapshots WHERE account_identity=?1 \
             ORDER BY snapshot_sequence DESC LIMIT 1",
            [account_identity],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some((mode, observed_raw, received_raw, balances_json, balances_digest)) = latest else {
        return Ok(false);
    };
    if parse_mode(&mode)? != AutomationSessionMode::Mock {
        return Err(LabError::DataCorrupt(
            "legacy MOCK baseline has a non-MOCK account snapshot".into(),
        ));
    }
    let observed_at = UtcTimestamp::parse_rfc3339(&observed_raw)?;
    let received_at = UtcTimestamp::parse_rfc3339(&received_raw)?;
    if observed_at > received_at || received_at > now {
        return Err(LabError::DataCorrupt(
            "legacy MOCK baseline account snapshot has an invalid local observation/receipt time"
                .into(),
        ));
    }
    let balances: Vec<UpbitAccountBalance> =
        serde_json::from_str(&balances_json).map_err(json_error)?;
    if ContentHash::of_value(&balances)?.as_str() != balances_digest {
        return Err(LabError::DataCorrupt(
            "persisted MOCK account snapshot failed balance digest verification".into(),
        ));
    }
    match validate_account_balance_ledger(connection, account_identity, observed_at, &balances) {
        Ok(()) => Ok(true),
        Err(LabError::BlockedEvidence(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

fn compute_baseline_digest(
    view: &AutomationAccountDayBaselineView,
) -> Result<ContentHash, LabError> {
    ContentHash::of_value(&(
        &view.baseline_id,
        &view.account_identity,
        view.mode,
        &view.day_utc,
        view.reference_time_utc,
        view.source,
        view.verification_state,
        view.sufficient_for_risk_admission,
        view.total_equity_krw,
        &view.assets,
        &view.exchange_evidence,
        &view.block_reasons,
        &view.request_id,
    ))
}

#[expect(
    clippy::too_many_lines,
    reason = "baseline verification folds exchange snapshot proof, prior-day ledger continuity, and midnight valuation atomically"
)]
pub(super) fn evaluate_and_persist_baseline(
    transaction: &Transaction<'_>,
    request_id: &RequestId,
    account_identity: &str,
    mode: AutomationSessionMode,
    input: &AutomationAccountDayBaselineInput,
    day_start: UtcTimestamp,
    now: UtcTimestamp,
) -> Result<AutomationAccountDayBaselineView, LabError> {
    if input.reference_time_utc != day_start {
        return Err(LabError::InvalidConfig(format!(
            "daily starting baseline reference_time_utc ({}) must equal UTC midnight ({})",
            input.reference_time_utc.to_rfc3339(),
            day_start.to_rfc3339()
        )));
    }
    let mut reference_time_utc = input.reference_time_utc;
    let latest_snapshot: Option<(i64, String, String, String, String, String)> = transaction
        .query_row(
            "SELECT snapshot_sequence,observed_at_utc,created_at_utc,source_mode,balances_json,balances_digest \
             FROM automation_account_snapshots WHERE account_identity=?1 \
             ORDER BY snapshot_sequence DESC LIMIT 1",
            [account_identity],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;

    let mut canonical_balances = Vec::with_capacity(input.assets.len());
    for asset in &input.assets {
        canonical_balances.push(UpbitAccountBalance {
            currency: asset.currency.clone(),
            balance: asset.free.get(),
            locked: asset.locked.get(),
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        });
    }
    canonical_balances.sort_by(|lhs, rhs| lhs.currency.cmp(&rhs.currency));
    let canonical_balances_digest = ContentHash::of_value(&canonical_balances)?;
    let canonical_balances_json = serde_json::to_string(&canonical_balances).map_err(json_error)?;

    let mut parsed_snapshot: Option<(UtcTimestamp, Vec<UpbitAccountBalance>)> = None;
    if let Some((_, ref obs_str, _, ref src_mode_str, ref bal_json, _)) = latest_snapshot {
        if parse_mode(src_mode_str)? != mode {
            return Err(LabError::Conflict(
                "exchange account snapshot mode differs from session mode".into(),
            ));
        }
        let obs_at = UtcTimestamp::parse_rfc3339(obs_str)?;
        let snapshot_balances: Vec<UpbitAccountBalance> =
            serde_json::from_str(bal_json).map_err(json_error)?;
        if account_has_any_day_baseline(transaction, account_identity)? {
            validate_account_balance_ledger(
                transaction,
                account_identity,
                obs_at,
                &snapshot_balances,
            )?;
        }
        verify_baseline_assets_match_snapshot(&input.assets, &snapshot_balances)?;
        parsed_snapshot = Some((obs_at, snapshot_balances));
    }

    let mut block_reasons = Vec::new();
    let mut exchange_evidence = None;
    let mut prior_day_verified_digest = None;
    let mut prior_day_verified_live = None;

    let prev_day = (day_start.0 - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    match mode {
        AutomationSessionMode::Mock => {
            if let Some(previous) =
                load_account_day_baseline_view(transaction, account_identity, &prev_day)?
            {
                if previous.mode != AutomationSessionMode::Mock {
                    return Err(LabError::DataCorrupt(
                        "prior MOCK baseline has a non-MOCK persisted mode".into(),
                    ));
                }
                if previous.sufficient_for_risk_admission
                    && previous.verification_state == AutomationBaselineVerificationState::Verified
                {
                    prior_day_verified_digest = Some(previous.baseline_digest);
                }
            } else if let Some(previous) =
                load_legacy_mock_baseline_view(transaction, account_identity, mode, &prev_day, now)?
            {
                prior_day_verified_digest = Some(previous.balances_digest);
            }
        }
        AutomationSessionMode::Live => {
            if let Some(previous) =
                load_account_day_baseline_view(transaction, account_identity, &prev_day)?
            {
                if previous.mode != AutomationSessionMode::Live {
                    return Err(LabError::DataCorrupt(
                        "prior LIVE baseline has a non-LIVE persisted mode".into(),
                    ));
                }
                if previous.sufficient_for_risk_admission
                    && previous.verification_state == AutomationBaselineVerificationState::Verified
                {
                    prior_day_verified_digest = Some(previous.baseline_digest.clone());
                    prior_day_verified_live = Some(previous);
                }
            }
        }
    }

    let live_verified_rollover = mode == AutomationSessionMode::Live
        && input.source == AutomationBaselineSource::PriorDayVerifiedLedgerRollover
        && prior_day_verified_live.is_some();
    if mode == AutomationSessionMode::Live && !live_verified_rollover {
        // Current Upbit account reads expose local observation and receipt times,
        // but no provider-owned as-of timestamp for a UTC-day opening balance.
        block_reasons.push("LIVE_PROVIDER_AS_OF_UNAVAILABLE".into());
    }
    if live_verified_rollover
        && let (Some(prior_day), Some((obs_at, snapshot_balances))) =
            (prior_day_verified_live.as_ref(), parsed_snapshot.as_ref())
    {
        validate_balances_against_prior_day_baseline(
            transaction,
            account_identity,
            prior_day,
            *obs_at,
            snapshot_balances,
        )?;
    }

    let has_latest_snapshot = latest_snapshot.is_some();
    match input.source {
        AutomationBaselineSource::OperatorAttested => {
            block_reasons.push("OPERATOR_ATTESTED_BASELINE_REQUIRES_EXCHANGE_VERIFICATION".into());
        }
        AutomationBaselineSource::ExchangeObservedDayStart => {
            if mode != AutomationSessionMode::Live {
                block_reasons.push("EXCHANGE_DAY_START_REQUIRES_LIVE_PROVIDER_AS_OF".into());
            }
            if !has_latest_snapshot {
                block_reasons.push("EXCHANGE_ACCOUNT_SNAPSHOT_MISSING".into());
            }
        }
        AutomationBaselineSource::PriorDayVerifiedLedgerRollover => {
            if prior_day_verified_digest.is_none() {
                block_reasons.push("PRIOR_DAY_VERIFIED_BASELINE_MISSING".into());
            }
            if (mode == AutomationSessionMode::Mock || live_verified_rollover)
                && let Some((seq, obs_str, rec_str, _, _, bal_digest)) = latest_snapshot
            {
                let obs_at = UtcTimestamp::parse_rfc3339(&obs_str)?;
                let rec_at = UtcTimestamp::parse_rfc3339(&rec_str)?;
                if obs_at < day_start {
                    block_reasons
                        .push("POST_MIDNIGHT_EXCHANGE_SNAPSHOT_REQUIRED_FOR_ROLLOVER".into());
                }
                exchange_evidence = Some(AutomationBaselineExchangeEvidence {
                    snapshot_sequence: Some(from_sql_u64(seq)?),
                    snapshot_observed_at_utc: Some(obs_at),
                    snapshot_received_at_utc: Some(rec_at),
                    snapshot_balances_digest: Some(ContentHash::try_from(bal_digest)?),
                    prior_day_baseline_digest: prior_day_verified_digest,
                });
            } else if !has_latest_snapshot {
                block_reasons.push("EXCHANGE_ACCOUNT_SNAPSHOT_MISSING".into());
            }
        }
        AutomationBaselineSource::DurableMockVenueSeed => {
            if mode != AutomationSessionMode::Mock {
                return Err(LabError::InvalidConfig(
                    "DURABLE_MOCK_VENUE_SEED is only valid for MOCK sessions".into(),
                ));
            }
            let seed_at = transaction
                .query_row(
                    "SELECT created_at_utc FROM automation_mock_venue_seed \
                     WHERE singleton=1 AND seed_version=1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(sql_error)?;
            if let Some(seed_at) = seed_at {
                let seed_at = UtcTimestamp::parse_rfc3339(&seed_at)?;
                if seed_at > now {
                    return Err(LabError::DataCorrupt(
                        "durable MOCK venue seed timestamp is in the future".into(),
                    ));
                }
                if seed_at > day_start {
                    // A virtual seed becomes authoritative when it is created; preserve that
                    // actual reference time rather than projecting it back to UTC midnight.
                    reference_time_utc = seed_at;
                }
            } else {
                block_reasons.push("DURABLE_MOCK_SEED_MISSING".into());
            }
            if mock_venue_has_any_trade(transaction)? || !mock_wallet_matches_genesis(transaction)?
            {
                block_reasons.push("DURABLE_MOCK_SEED_GENESIS_MISMATCH".into());
            }
            let mock_balances = load_mock_venue_balances(transaction)?;
            verify_baseline_assets_match_snapshot(&input.assets, &mock_balances)?;
            if let Some((seq, obs_str, rec_str, _, _, bal_digest)) = latest_snapshot {
                exchange_evidence = Some(AutomationBaselineExchangeEvidence {
                    snapshot_sequence: Some(from_sql_u64(seq)?),
                    snapshot_observed_at_utc: Some(UtcTimestamp::parse_rfc3339(&obs_str)?),
                    snapshot_received_at_utc: Some(UtcTimestamp::parse_rfc3339(&rec_str)?),
                    snapshot_balances_digest: Some(ContentHash::try_from(bal_digest)?),
                    prior_day_baseline_digest: prior_day_verified_digest,
                });
            }
        }
    }

    let mut evaluated_assets = Vec::with_capacity(input.assets.len());
    let mut total_equity = Decimal::ZERO;
    let mut all_assets_valued = true;

    for asset in &input.assets {
        let total_qty = asset
            .free
            .get()
            .checked_add(asset.locked.get())
            .ok_or_else(|| {
                LabError::DataCorrupt("baseline asset total exceeds decimal capacity".into())
            })?;
        let total = AssetQuantity::new(total_qty)?;
        if asset.currency == "KRW" {
            let mark = PriceKrw::new(Decimal::ONE)?;
            let valuation = QuoteAmount::new(total_qty)?;
            total_equity = total_equity.checked_add(total_qty).ok_or_else(|| {
                LabError::DataCorrupt("baseline total equity exceeds decimal capacity".into())
            })?;
            evaluated_assets.push(AutomationBaselineAssetEntry {
                currency: asset.currency.clone(),
                free: asset.free,
                locked: asset.locked,
                total,
                valuation_basis: asset.valuation_basis,
                mark_price_krw: Some(mark),
                valuation_krw: Some(valuation),
                candle_observation_id: None,
                candle_content_digest: None,
            });
            continue;
        }
        if total_qty == Decimal::ZERO {
            evaluated_assets.push(AutomationBaselineAssetEntry {
                currency: asset.currency.clone(),
                free: asset.free,
                locked: asset.locked,
                total,
                valuation_basis: asset.valuation_basis,
                mark_price_krw: asset.mark_price_krw,
                valuation_krw: Some(QuoteAmount::new(Decimal::ZERO)?),
                candle_observation_id: None,
                candle_content_digest: None,
            });
            continue;
        }
        match asset.valuation_basis {
            AutomationAssetValuationBasis::OperatorAttestedPrice => {
                all_assets_valued = false;
                block_reasons.push(format!(
                    "OPERATOR_ATTESTED_VALUATION_INSUFFICIENT:{}",
                    asset.currency
                ));
                evaluated_assets.push(AutomationBaselineAssetEntry {
                    currency: asset.currency.clone(),
                    free: asset.free,
                    locked: asset.locked,
                    total,
                    valuation_basis: asset.valuation_basis,
                    mark_price_krw: asset.mark_price_krw,
                    valuation_krw: None,
                    candle_observation_id: None,
                    candle_content_digest: None,
                });
            }
            AutomationAssetValuationBasis::FinalizedCandleClose => {
                let market = MarketId::parse_upbit(&format!("KRW-{}", asset.currency))?;
                if let Some((close_price, obs_id, obs_digest)) =
                    resolve_midnight_candle_observation(
                        transaction,
                        account_identity,
                        &market,
                        day_start,
                    )?
                {
                    if let Some(supplied_mark) = asset.mark_price_krw
                        && supplied_mark != close_price
                    {
                        return Err(LabError::Conflict(format!(
                            "baseline mark_price_krw for {} ({}) does not match finalized midnight candle close ({})",
                            asset.currency,
                            supplied_mark.get(),
                            close_price.get()
                        )));
                    }
                    let val_dec = total_qty.checked_mul(close_price.get()).ok_or_else(|| {
                        LabError::DataCorrupt(
                            "baseline asset valuation exceeds decimal capacity".into(),
                        )
                    })?;
                    let valuation = QuoteAmount::new(val_dec)?;
                    total_equity = total_equity.checked_add(val_dec).ok_or_else(|| {
                        LabError::DataCorrupt(
                            "baseline total equity exceeds decimal capacity".into(),
                        )
                    })?;
                    evaluated_assets.push(AutomationBaselineAssetEntry {
                        currency: asset.currency.clone(),
                        free: asset.free,
                        locked: asset.locked,
                        total,
                        valuation_basis: asset.valuation_basis,
                        mark_price_krw: Some(close_price),
                        valuation_krw: Some(valuation),
                        candle_observation_id: Some(obs_id),
                        candle_content_digest: Some(obs_digest),
                    });
                } else {
                    all_assets_valued = false;
                    block_reasons.push(format!(
                        "MISSING_FINALIZED_MIDNIGHT_CANDLE_MARK:{}",
                        asset.currency
                    ));
                    evaluated_assets.push(AutomationBaselineAssetEntry {
                        currency: asset.currency.clone(),
                        free: asset.free,
                        locked: asset.locked,
                        total,
                        valuation_basis: asset.valuation_basis,
                        mark_price_krw: asset.mark_price_krw,
                        valuation_krw: None,
                        candle_observation_id: None,
                        candle_content_digest: None,
                    });
                }
            }
            AutomationAssetValuationBasis::QuoteCurrencyParity
            | AutomationAssetValuationBasis::ZeroBalance => {
                return Err(LabError::InvalidConfig(format!(
                    "invalid valuation_basis {:?} for non-zero non-KRW asset {}",
                    asset.valuation_basis, asset.currency
                )));
            }
        }
    }
    evaluated_assets.sort_by(|lhs, rhs| lhs.currency.cmp(&rhs.currency));

    let sufficient = block_reasons.is_empty() && all_assets_valued;
    let verification_state = if sufficient {
        AutomationBaselineVerificationState::Verified
    } else {
        AutomationBaselineVerificationState::BlockedInsufficientEvidence
    };
    let total_equity_krw = if sufficient {
        Some(QuoteAmount::new(total_equity)?)
    } else {
        None
    };
    let baseline_id = AutomationBaselineId::from_seed(&format!(
        "{}:{}:{}",
        account_identity,
        input.day_utc,
        request_id.as_str()
    ));
    let mut view = AutomationAccountDayBaselineView {
        baseline_id: baseline_id.clone(),
        account_identity: account_identity.to_owned(),
        mode,
        day_utc: input.day_utc.clone(),
        reference_time_utc,
        recorded_at_utc: now,
        source: input.source,
        verification_state,
        sufficient_for_risk_admission: sufficient,
        total_equity_krw,
        assets: evaluated_assets,
        exchange_evidence,
        block_reasons,
        baseline_digest: ContentHash::of_bytes(b"placeholder"),
        request_id: Some(request_id.clone()),
        operator_note: input.operator_note.clone(),
    };
    let digest = compute_baseline_digest(&view)?;
    view.baseline_digest = digest.clone();
    let record_json = serde_json::to_string(&view).map_err(json_error)?;
    let evidence_json = serde_json::to_string(&view.exchange_evidence).map_err(json_error)?;
    let block_reasons_json = serde_json::to_string(&view.block_reasons).map_err(json_error)?;

    transaction
        .execute(
            "INSERT INTO automation_account_day_baselines(\
                 baseline_id,account_identity,day_utc,mode,reference_time_utc,source,\
                 verification_state,sufficient_for_risk_admission,total_equity_krw,\
                 baseline_balances_digest,baseline_balances_json,valuation_evidence_json,\
                 block_reasons_json,baseline_digest,request_id,record_json,created_at_utc\
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                baseline_id.as_str(),
                account_identity,
                input.day_utc,
                mode_name(mode),
                reference_time_utc.to_rfc3339(),
                baseline_source_name(input.source),
                baseline_verification_state_name(verification_state),
                sufficient,
                total_equity_krw.map(|q| q.get().to_string()),
                canonical_balances_digest.as_str(),
                canonical_balances_json,
                evidence_json,
                block_reasons_json,
                digest.as_str(),
                request_id.as_str(),
                record_json,
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;

    if sufficient && !account_day_exists(transaction, account_identity, &input.day_utc)? {
        transaction
            .execute(
                "INSERT INTO automation_account_days(\
                     account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,baseline_balances_json,created_at_utc\
                 ) VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    account_identity,
                    input.day_utc,
                    total_equity.to_string(),
                    canonical_balances_digest.as_str(),
                    canonical_balances_json,
                    reference_time_utc.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
    }

    Ok(view)
}

fn verify_baseline_assets_match_snapshot(
    assets: &[AutomationBaselineAssetInput],
    snapshot: &[UpbitAccountBalance],
) -> Result<(), LabError> {
    let mut input_map = BTreeMap::<&str, (Decimal, Decimal)>::new();
    for asset in assets {
        input_map.insert(
            asset.currency.as_str(),
            (asset.free.get(), asset.locked.get()),
        );
    }
    let mut snap_map = BTreeMap::<&str, (Decimal, Decimal)>::new();
    for bal in snapshot {
        if snap_map
            .insert(bal.currency.as_str(), (bal.balance, bal.locked))
            .is_some()
        {
            return Err(LabError::DataCorrupt(format!(
                "exchange snapshot contains duplicate currency {}",
                bal.currency
            )));
        }
    }
    for (currency, (snap_free, snap_locked)) in &snap_map {
        let snap_total = snap_free.checked_add(*snap_locked).ok_or_else(|| {
            LabError::DataCorrupt("snapshot balance total exceeds decimal capacity".into())
        })?;
        match input_map.get(currency) {
            Some((in_free, in_locked)) => {
                if in_free != snap_free || in_locked != snap_locked {
                    return Err(LabError::Conflict(format!(
                        "baseline asset {currency} quantities (free={in_free}, locked={in_locked}) diverge from exchange snapshot (free={snap_free}, locked={snap_locked})"
                    )));
                }
            }
            None => {
                if snap_total > Decimal::ZERO {
                    return Err(LabError::Conflict(format!(
                        "baseline input is missing non-zero exchange asset {currency} (total={snap_total})"
                    )));
                }
            }
        }
    }
    for (currency, (in_free, in_locked)) in &input_map {
        let in_total = in_free.checked_add(*in_locked).ok_or_else(|| {
            LabError::DataCorrupt("baseline input balance total exceeds decimal capacity".into())
        })?;
        if !snap_map.contains_key(currency) && in_total > Decimal::ZERO {
            return Err(LabError::Conflict(format!(
                "baseline input declares non-zero asset {currency} (total={in_total}) absent from exchange snapshot"
            )));
        }
    }
    Ok(())
}

fn baseline_source_name(source: AutomationBaselineSource) -> &'static str {
    match source {
        AutomationBaselineSource::OperatorAttested => "OPERATOR_ATTESTED",
        AutomationBaselineSource::ExchangeObservedDayStart => "EXCHANGE_OBSERVED_DAY_START",
        AutomationBaselineSource::PriorDayVerifiedLedgerRollover => {
            "PRIOR_DAY_VERIFIED_LEDGER_ROLLOVER"
        }
        AutomationBaselineSource::DurableMockVenueSeed => "DURABLE_MOCK_VENUE_SEED",
    }
}

fn baseline_verification_state_name(state: AutomationBaselineVerificationState) -> &'static str {
    match state {
        AutomationBaselineVerificationState::Verified => "VERIFIED",
        AutomationBaselineVerificationState::BlockedInsufficientEvidence => {
            "BLOCKED_INSUFFICIENT_EVIDENCE"
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct AutomaticMockDayBaseline<'a> {
    pub(super) account_identity: &'a str,
    pub(super) day: &'a str,
    pub(super) day_start: UtcTimestamp,
    pub(super) baseline_at: UtcTimestamp,
    pub(super) observed_at: UtcTimestamp,
    pub(super) received_at: UtcTimestamp,
    pub(super) snapshot_sequence: u64,
    pub(super) balances: &'a [UpbitAccountBalance],
    pub(super) balances_digest: &'a str,
    pub(super) equity: Decimal,
    pub(super) had_prior_day_baseline: bool,
}

#[expect(
    clippy::too_many_lines,
    reason = "automatic mock baseline mirrors verified genesis/rollover state into the typed baseline contract table"
)]
pub(super) fn insert_automatic_mock_day_baseline(
    transaction: &Transaction<'_>,
    spec: AutomaticMockDayBaseline<'_>,
) -> Result<(), LabError> {
    let source = if spec.had_prior_day_baseline {
        AutomationBaselineSource::PriorDayVerifiedLedgerRollover
    } else {
        AutomationBaselineSource::DurableMockVenueSeed
    };
    let prev_day = (spec.day_start.0 - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let prior_digest: Option<String> = transaction
        .query_row(
            "SELECT baseline_digest FROM automation_account_day_baselines \
             WHERE account_identity=?1 AND day_utc=?2 AND verification_state='VERIFIED'",
            params![spec.account_identity, prev_day],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;

    let mut sorted_balances = spec.balances.to_vec();
    sorted_balances.sort_by(|lhs, rhs| lhs.currency.cmp(&rhs.currency));
    let mut assets = Vec::with_capacity(sorted_balances.len());
    for bal in &sorted_balances {
        let free = AssetQuantity::new(bal.balance)?;
        let locked = AssetQuantity::new(bal.locked)?;
        let total_dec = bal.balance.checked_add(bal.locked).ok_or_else(|| {
            LabError::DataCorrupt("mock baseline asset total exceeds decimal capacity".into())
        })?;
        let total = AssetQuantity::new(total_dec)?;
        if bal.currency == "KRW" {
            assets.push(AutomationBaselineAssetEntry {
                currency: bal.currency.clone(),
                free,
                locked,
                total,
                valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                mark_price_krw: Some(PriceKrw::new(Decimal::ONE)?),
                valuation_krw: Some(QuoteAmount::new(total_dec)?),
                candle_observation_id: None,
                candle_content_digest: None,
            });
        } else if total_dec == Decimal::ZERO {
            assets.push(AutomationBaselineAssetEntry {
                currency: bal.currency.clone(),
                free,
                locked,
                total,
                valuation_basis: AutomationAssetValuationBasis::ZeroBalance,
                mark_price_krw: None,
                valuation_krw: Some(QuoteAmount::new(Decimal::ZERO)?),
                candle_observation_id: None,
                candle_content_digest: None,
            });
        } else {
            let market = MarketId::parse_upbit(&format!("KRW-{}", bal.currency))?;
            let (close_price, obs_id, obs_digest) = resolve_midnight_candle_observation(
                transaction,
                spec.account_identity,
                &market,
                spec.day_start,
            )?
            .ok_or_else(|| {
                LabError::DataCorrupt(
                    "mock day baseline missing finalized midnight candle mark".into(),
                )
            })?;
            let val_dec = total_dec.checked_mul(close_price.get()).ok_or_else(|| {
                LabError::DataCorrupt("mock baseline asset value overflow".into())
            })?;
            assets.push(AutomationBaselineAssetEntry {
                currency: bal.currency.clone(),
                free,
                locked,
                total,
                valuation_basis: AutomationAssetValuationBasis::FinalizedCandleClose,
                mark_price_krw: Some(close_price),
                valuation_krw: Some(QuoteAmount::new(val_dec)?),
                candle_observation_id: Some(obs_id),
                candle_content_digest: Some(obs_digest),
            });
        }
    }

    let baseline_id = AutomationBaselineId::from_seed(&format!(
        "{}:{}:mock-auto:{}",
        spec.account_identity, spec.day, spec.snapshot_sequence
    ));
    let exchange_evidence = Some(AutomationBaselineExchangeEvidence {
        snapshot_sequence: Some(spec.snapshot_sequence),
        snapshot_observed_at_utc: Some(spec.observed_at),
        snapshot_received_at_utc: Some(spec.received_at),
        snapshot_balances_digest: Some(ContentHash::try_from(spec.balances_digest.to_owned())?),
        prior_day_baseline_digest: prior_digest.map(ContentHash::try_from).transpose()?,
    });
    let total_equity_krw = Some(QuoteAmount::new(spec.equity)?);
    let mut view = AutomationAccountDayBaselineView {
        baseline_id: baseline_id.clone(),
        account_identity: spec.account_identity.to_owned(),
        mode: AutomationSessionMode::Mock,
        day_utc: spec.day.to_owned(),
        reference_time_utc: spec.baseline_at,
        recorded_at_utc: spec.received_at,
        source,
        verification_state: AutomationBaselineVerificationState::Verified,
        sufficient_for_risk_admission: true,
        total_equity_krw,
        assets,
        exchange_evidence,
        block_reasons: Vec::new(),
        baseline_digest: ContentHash::of_bytes(b"placeholder"),
        request_id: None,
        operator_note: None,
    };
    let digest = compute_baseline_digest(&view)?;
    view.baseline_digest = digest.clone();
    let record_json = serde_json::to_string(&view).map_err(json_error)?;
    let evidence_json = serde_json::to_string(&view.exchange_evidence).map_err(json_error)?;
    let balances_json = serde_json::to_string(spec.balances).map_err(json_error)?;

    transaction
        .execute(
            "INSERT INTO automation_account_day_baselines(\
                 baseline_id,account_identity,day_utc,mode,reference_time_utc,source,\
                 verification_state,sufficient_for_risk_admission,total_equity_krw,\
                 baseline_balances_digest,baseline_balances_json,valuation_evidence_json,\
                 block_reasons_json,baseline_digest,request_id,record_json,created_at_utc\
             ) VALUES (?1,?2,?3,'MOCK',?4,?5,'VERIFIED',1,?6,?7,?8,?9,'[]',?10,NULL,?11,?12)",
            params![
                baseline_id.as_str(),
                spec.account_identity,
                spec.day,
                spec.baseline_at.to_rfc3339(),
                baseline_source_name(source),
                spec.equity.to_string(),
                spec.balances_digest,
                balances_json,
                evidence_json,
                digest.as_str(),
                record_json,
                spec.received_at.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct LiveDayBaselineCapture<'a> {
    pub(super) account_identity: &'a str,
    pub(super) day: &'a str,
    pub(super) day_start: UtcTimestamp,
    pub(super) observed_at: UtcTimestamp,
    pub(super) received_at: UtcTimestamp,
    pub(super) snapshot_sequence: u64,
    pub(super) balances: &'a [UpbitAccountBalance],
    pub(super) balances_json: &'a str,
    pub(super) balances_digest: &'a str,
}

#[expect(
    clippy::too_many_lines,
    reason = "automatic LIVE UTC-day baseline records one immutable opening equity snapshot and asset valuation proof"
)]
pub(super) fn try_capture_live_day_baseline(
    transaction: &Transaction<'_>,
    spec: LiveDayBaselineCapture<'_>,
) -> Result<(), LabError> {
    if spec.observed_at < spec.day_start
        || account_day_baseline_exists(transaction, spec.account_identity, spec.day)?
    {
        return Ok(());
    }
    let mut statement = transaction
        .prepare(
            "SELECT risk_json FROM automation_sessions WHERE account_identity=?1 \
             AND mode='LIVE' AND state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION') \
             ORDER BY session_id",
        )
        .map_err(sql_error)?;
    let risk_rows = statement
        .query_map([spec.account_identity], |row| row.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    drop(statement);
    if risk_rows.is_empty() {
        return Ok(());
    }
    let mut max_feed_age_seconds: Option<u32> = None;
    for raw_risk in &risk_rows {
        let risk: AutomationRiskPolicy = serde_json::from_str(raw_risk).map_err(json_error)?;
        risk.validate_for_mode(AutomationSessionMode::Live)?;
        max_feed_age_seconds = Some(
            max_feed_age_seconds.map_or(risk.max_feed_age_seconds, |cur| {
                cur.min(risk.max_feed_age_seconds)
            }),
        );
    }
    let Some(max_feed_age_seconds) = max_feed_age_seconds else {
        return Ok(());
    };

    let mut sorted_balances = spec.balances.to_vec();
    sorted_balances.sort_by(|lhs, rhs| lhs.currency.cmp(&rhs.currency));
    let mut assets = Vec::with_capacity(sorted_balances.len());
    let mut total_equity = Decimal::ZERO;
    for bal in &sorted_balances {
        let free = AssetQuantity::new(bal.balance)?;
        let locked = AssetQuantity::new(bal.locked)?;
        let total_dec = bal.balance.checked_add(bal.locked).ok_or_else(|| {
            LabError::DataCorrupt("live day baseline asset total exceeds decimal capacity".into())
        })?;
        let total = AssetQuantity::new(total_dec)?;
        if bal.currency == "KRW" {
            total_equity = total_equity.checked_add(total_dec).ok_or_else(|| {
                LabError::DataCorrupt("live day baseline equity exceeds decimal capacity".into())
            })?;
            assets.push(AutomationBaselineAssetEntry {
                currency: bal.currency.clone(),
                free,
                locked,
                total,
                valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                mark_price_krw: Some(PriceKrw::new(Decimal::ONE)?),
                valuation_krw: Some(QuoteAmount::new(total_dec)?),
                candle_observation_id: None,
                candle_content_digest: None,
            });
        } else if total_dec == Decimal::ZERO {
            assets.push(AutomationBaselineAssetEntry {
                currency: bal.currency.clone(),
                free,
                locked,
                total,
                valuation_basis: AutomationAssetValuationBasis::ZeroBalance,
                mark_price_krw: None,
                valuation_krw: Some(QuoteAmount::new(Decimal::ZERO)?),
                candle_observation_id: None,
                candle_content_digest: None,
            });
        } else {
            let Ok(market) = MarketId::parse_upbit(&format!("KRW-{}", bal.currency)) else {
                return Ok(());
            };
            let observation = match latest_account_market_mark_with_time(
                transaction,
                spec.account_identity,
                &market,
                spec.observed_at,
                max_feed_age_seconds,
            ) {
                Ok(obs) => obs,
                Err(LabError::BlockedEvidence(_) | LabError::InvalidConfig(_)) => return Ok(()),
                Err(error) => return Err(error),
            };
            let val_dec = total_dec
                .checked_mul(observation.candle.close.get())
                .ok_or_else(|| {
                    LabError::DataCorrupt("live day baseline asset value overflow".into())
                })?;
            total_equity = total_equity.checked_add(val_dec).ok_or_else(|| {
                LabError::DataCorrupt("live day baseline equity exceeds decimal capacity".into())
            })?;
            assets.push(AutomationBaselineAssetEntry {
                currency: bal.currency.clone(),
                free,
                locked,
                total,
                valuation_basis: AutomationAssetValuationBasis::FinalizedCandleClose,
                mark_price_krw: Some(observation.candle.close),
                valuation_krw: Some(QuoteAmount::new(val_dec)?),
                candle_observation_id: Some(observation.id),
                candle_content_digest: Some(observation.content_digest),
            });
        }
    }
    if total_equity <= Decimal::ZERO {
        return Ok(());
    }

    let prev_day = (spec.day_start.0 - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let prior_digest: Option<String> = transaction
        .query_row(
            "SELECT baseline_digest FROM automation_account_day_baselines \
             WHERE account_identity=?1 AND day_utc=?2 AND verification_state='VERIFIED'",
            params![spec.account_identity, prev_day],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;

    let baseline_id = AutomationBaselineId::from_seed(&format!(
        "{}:{}:live-auto:{}",
        spec.account_identity, spec.day, spec.snapshot_sequence
    ));
    let exchange_evidence = Some(AutomationBaselineExchangeEvidence {
        snapshot_sequence: Some(spec.snapshot_sequence),
        snapshot_observed_at_utc: Some(spec.observed_at),
        snapshot_received_at_utc: Some(spec.received_at),
        snapshot_balances_digest: Some(ContentHash::try_from(spec.balances_digest.to_owned())?),
        prior_day_baseline_digest: prior_digest.map(ContentHash::try_from).transpose()?,
    });
    let mut view = AutomationAccountDayBaselineView {
        baseline_id: baseline_id.clone(),
        account_identity: spec.account_identity.to_owned(),
        mode: AutomationSessionMode::Live,
        day_utc: spec.day.to_owned(),
        reference_time_utc: spec.observed_at,
        recorded_at_utc: spec.received_at,
        source: AutomationBaselineSource::ExchangeObservedDayStart,
        verification_state: AutomationBaselineVerificationState::Verified,
        sufficient_for_risk_admission: true,
        total_equity_krw: Some(QuoteAmount::new(total_equity)?),
        assets,
        exchange_evidence,
        block_reasons: Vec::new(),
        baseline_digest: ContentHash::of_bytes(b"placeholder"),
        request_id: None,
        operator_note: None,
    };
    let digest = compute_baseline_digest(&view)?;
    view.baseline_digest = digest.clone();
    let record_json = serde_json::to_string(&view).map_err(json_error)?;
    let evidence_json = serde_json::to_string(&view.exchange_evidence).map_err(json_error)?;

    transaction
        .execute(
            "INSERT INTO automation_account_day_baselines(\
                 baseline_id,account_identity,day_utc,mode,reference_time_utc,source,\
                 verification_state,sufficient_for_risk_admission,total_equity_krw,\
                 baseline_balances_digest,baseline_balances_json,valuation_evidence_json,\
                 block_reasons_json,baseline_digest,request_id,record_json,created_at_utc\
             ) VALUES (?1,?2,?3,'LIVE',?4,'EXCHANGE_OBSERVED_DAY_START','VERIFIED',1,?5,?6,?7,?8,'[]',?9,NULL,?10,?11) \
             ON CONFLICT(account_identity, day_utc) DO NOTHING",
            params![
                baseline_id.as_str(),
                spec.account_identity,
                spec.day,
                spec.observed_at.to_rfc3339(),
                total_equity.to_string(),
                spec.balances_digest,
                spec.balances_json,
                evidence_json,
                digest.as_str(),
                record_json,
                spec.received_at.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    if !account_day_exists(transaction, spec.account_identity, spec.day)?
        && !account_has_any_day_baseline(transaction, spec.account_identity)?
        && !activation_reference_exists(transaction, spec.account_identity)?
    {
        transaction
            .execute(
                "INSERT INTO automation_account_days(\
                     account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,baseline_balances_json,created_at_utc\
                 ) VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    spec.account_identity,
                    spec.day,
                    total_equity.to_string(),
                    spec.balances_digest,
                    spec.balances_json,
                    spec.observed_at.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
    }
    Ok(())
}

fn resolve_midnight_candle_observation(
    connection: &Connection,
    account_identity: &str,
    market: &MarketId,
    day_start: UtcTimestamp,
) -> Result<Option<(PriceKrw, ObservationId, ContentHash)>, LabError> {
    let session_candle_json = connection
        .query_row(
            "SELECT c.candle_json FROM automation_candles c \
             JOIN automation_sessions s USING(session_id) \
             WHERE s.account_identity=?1 AND s.market=?2 AND c.close_time_utc=?3 \
               AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                               WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) \
             ORDER BY s.created_at_utc DESC LIMIT 1",
            params![account_identity, market.code(), day_start.to_rfc3339()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    let candle_json = match session_candle_json {
        Some(json) => Some(json),
        None => connection
            .query_row(
                "SELECT observation_json FROM candle_observations \
                 WHERE market=?1 AND completed=1 AND close_time_ms=?2 \
                 ORDER BY id ASC LIMIT 1",
                params![market.code(), day_start.0.timestamp_millis()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?,
    };
    let Some(json) = candle_json else {
        return Ok(None);
    };
    let observation: CandleObservation = serde_json::from_str(&json).map_err(json_error)?;
    if !observation.candle.completed
        || observation.candle.market != market.code()
        || observation.candle.close_time_utc != day_start
        || observation.content_digest != observation_digest(&observation.candle)?
        || observation.id != ObservationId::from_seed(observation.content_digest.as_str())
    {
        return Err(LabError::DataCorrupt(
            "midnight mark is not a finalized identity-verified candle".into(),
        ));
    }
    Ok(Some((
        observation.candle.close,
        observation.id,
        observation.content_digest,
    )))
}

pub(super) fn account_day_baseline_if_trustworthy(
    transaction: &Transaction<'_>,
    account_identity: &str,
    mode: AutomationSessionMode,
    day_start: UtcTimestamp,
    received_at: UtcTimestamp,
    balances: &[UpbitAccountBalance],
) -> Result<Option<(Decimal, UtcTimestamp)>, LabError> {
    if account_has_nonterminal_orders(transaction, account_identity)?
        || account_day_has_recorded_activity(
            transaction,
            account_identity,
            mode,
            day_start,
            received_at,
        )?
    {
        return Ok(None);
    }
    match mode {
        // `GET /v1/accounts` has no provider-owned observation timestamp. A
        // local request made at UTC midnight cannot prove a midnight balance;
        // LIVE loss stays unknown until an authoritative timestamped baseline
        // import/rebaseline or verified prior-day rollover contract establishes it.
        AutomationSessionMode::Live => Ok(None),
        AutomationSessionMode::Mock => {
            let seed_at = transaction
                .query_row(
                    "SELECT created_at_utc FROM automation_mock_venue_seed WHERE singleton=1 AND seed_version=1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(sql_error)?;
            let Some(seed_at) = seed_at else {
                return Ok(None);
            };
            if !mock_account_snapshot_matches(transaction, balances)? {
                return Ok(None);
            }
            let has_prior_day_baseline =
                account_has_any_day_baseline(transaction, account_identity)?;
            let baseline_at = if has_prior_day_baseline {
                day_start
            } else {
                if mock_venue_has_any_trade(transaction)?
                    || !mock_wallet_matches_genesis(transaction)?
                {
                    return Ok(None);
                }
                let seed_at = UtcTimestamp::parse_rfc3339(&seed_at)?;
                seed_at.max(day_start)
            };
            Ok(
                account_equity_at_midnight(transaction, account_identity, balances, day_start)?
                    .map(|equity| (equity, baseline_at)),
            )
        }
    }
}

pub(super) fn account_day_has_recorded_activity(
    transaction: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    day_start: UtcTimestamp,
    activity_end: UtcTimestamp,
) -> Result<bool, LabError> {
    let start = day_start.to_rfc3339();
    let end = activity_end.to_rfc3339();
    let day_fill: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_fills f \
             JOIN automation_orders o USING(client_identifier) \
             WHERE o.account_identity=?1 AND f.trade_time_utc>=?2 AND f.trade_time_utc<=?3)",
            params![account_identity, start, end],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let day_fee: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_fee_accruals f \
             JOIN automation_orders o USING(client_identifier) \
             WHERE o.account_identity=?1 AND f.observed_at_utc>=?2 AND f.observed_at_utc<=?3)",
            params![account_identity, start, end],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let mock_trade = if mode == AutomationSessionMode::Mock {
        transaction
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM automation_mock_venue_trades \
                 WHERE created_at_utc>=?1 AND created_at_utc<=?2)",
                params![day_start.to_rfc3339(), activity_end.to_rfc3339()],
                |row| row.get::<_, bool>(0),
            )
            .map_err(sql_error)?
    } else {
        false
    };
    Ok(day_fill || day_fee || mock_trade)
}

pub(super) fn account_has_nonterminal_orders(
    connection: &Connection,
    account_identity: &str,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_orders WHERE account_identity=?1 \
             AND state NOT IN ('FILLED','CANCELLED','REJECTED'))",
            [account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

fn account_equity_at_midnight(
    transaction: &Transaction<'_>,
    account_identity: &str,
    balances: &[UpbitAccountBalance],
    day_start: UtcTimestamp,
) -> Result<Option<Decimal>, LabError> {
    let mut equity = Decimal::ZERO;
    for balance in balances {
        let quantity = balance.balance.checked_add(balance.locked).ok_or_else(|| {
            LabError::DataCorrupt("midnight account total exceeds decimal capacity".into())
        })?;
        if quantity == Decimal::ZERO {
            continue;
        }
        let value = if balance.currency == "KRW" {
            quantity
        } else {
            let market = MarketId::parse_upbit(&format!("KRW-{}", balance.currency))?;
            let Some(mark) =
                account_midnight_market_mark(transaction, account_identity, &market, day_start)?
            else {
                return Ok(None);
            };
            let Some(value) = quantity.checked_mul(mark) else {
                return Ok(None);
            };
            value
        };
        let Some(next_equity) = equity.checked_add(value) else {
            return Ok(None);
        };
        equity = next_equity;
    }
    Ok(Some(equity))
}

fn account_midnight_market_mark(
    transaction: &Transaction<'_>,
    account_identity: &str,
    market: &MarketId,
    day_start: UtcTimestamp,
) -> Result<Option<Decimal>, LabError> {
    let json = transaction
        .query_row(
            "SELECT c.candle_json FROM automation_candles c \
             JOIN automation_sessions s USING(session_id) \
             WHERE s.account_identity=?1 AND s.market=?2 AND c.close_time_utc=?3 \
               AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                               WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) \
             ORDER BY s.created_at_utc DESC LIMIT 1",
            params![account_identity, market.code(), day_start.to_rfc3339()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    let Some(json) = json else {
        return Ok(None);
    };
    let observation: CandleObservation = serde_json::from_str(&json).map_err(json_error)?;
    if !observation.candle.completed
        || observation.candle.market != market.code()
        || observation.candle.close_time_utc != day_start
        || observation.content_digest != observation_digest(&observation.candle)?
    {
        return Err(LabError::DataCorrupt(
            "midnight mark is not a finalized identity-verified candle".into(),
        ));
    }
    Ok(Some(observation.candle.close.get()))
}
