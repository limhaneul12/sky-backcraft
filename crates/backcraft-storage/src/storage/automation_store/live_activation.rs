//! Live activation reference capture and its point-in-time balance valuation.

use super::{
    from_sql_u64, json_error, latest_account_market_mark_with_time, sql_error, to_sql_u64,
};
use backcraft_contracts::{
    AutomationActivationReferenceSource, AutomationActivationValuationState,
    AutomationLiveActivationReferenceView, AutomationRiskPolicy, AutomationSessionMode,
    ContentHash, LabError, MarketId, ObservationId, QuoteAmount, UtcTimestamp,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "state",
    rename_all = "SCREAMING_SNAKE_CASE",
    deny_unknown_fields
)]
pub(super) enum StoredLiveActivationValuation {
    PendingMarks {
        reason: String,
    },
    Verified {
        assets: Vec<LiveActivationAssetValuation>,
        total_equity_krw: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LiveActivationAssetValuation {
    pub(super) currency: String,
    pub(super) quantity: String,
    mark_basis: LiveActivationMarkBasis,
    pub(super) mark_price_krw: Option<String>,
    pub(super) mark_close_at_utc: Option<UtcTimestamp>,
    pub(super) mark_observation_id: Option<ObservationId>,
    pub(super) mark_content_digest: Option<ContentHash>,
    pub(super) value_krw: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum LiveActivationMarkBasis {
    QuoteCurrencyParity,
    FinalizedCandleClose,
}

#[derive(Debug, Clone)]
pub(super) struct StoredLiveActivationReference {
    pub(super) view: AutomationLiveActivationReferenceView,
    pub(super) balances: Vec<UpbitAccountBalance>,
    pub(super) valuation: StoredLiveActivationValuation,
}

pub(super) fn activation_reference_exists(
    connection: &Connection,
    account_identity: &str,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT 1 FROM automation_live_activation_references WHERE account_identity=?1",
            [account_identity],
            |_| Ok(()),
        )
        .optional()
        .map(|row| row.is_some())
        .map_err(sql_error)
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "capture binds one account snapshot and its exact provenance in one transaction"
)]
pub(super) fn capture_live_activation_reference(
    transaction: &Transaction<'_>,
    account_identity: &str,
    snapshot_sequence: u64,
    observed_at: UtcTimestamp,
    received_at: UtcTimestamp,
    balances: &[UpbitAccountBalance],
    balances_json: &str,
    balances_digest: &str,
) -> Result<(), LabError> {
    if activation_reference_exists(transaction, account_identity)? {
        return Ok(());
    }
    let mut statement = transaction
        .prepare(
            "SELECT risk_json FROM automation_sessions WHERE account_identity=?1 \
             AND mode='LIVE' AND (state='RUNNING' OR (state='NEEDS_RECONCILIATION' \
                 AND recovery_reason='PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK')) \
             ORDER BY session_id",
        )
        .map_err(sql_error)?;
    let risk_json = statement
        .query_map([account_identity], |row| row.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    drop(statement);
    if risk_json.is_empty() {
        return Ok(());
    }
    let active_risks = risk_json
        .iter()
        .map(|json| serde_json::from_str::<AutomationRiskPolicy>(json).map_err(json_error))
        .collect::<Result<Vec<_>, _>>()?;
    for risk in &active_risks {
        risk.validate_for_mode(AutomationSessionMode::Live)?;
    }
    if active_risks
        .iter()
        .any(|risk| risk.activation_loss_limit_krw.is_none())
    {
        return Ok(());
    }
    let max_feed_age_seconds = active_risks
        .iter()
        .map(|risk| risk.max_feed_age_seconds)
        .min()
        .ok_or_else(|| LabError::DataCorrupt("LIVE activation risk profile disappeared".into()))?;
    let control = transaction
        .query_row(
            "SELECT state,sequence,order_admission_blocked,emergency_latched \
             FROM trading_control_state WHERE singleton=1",
            [],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .map_err(sql_error)?;
    if control.0 != "RUNNING" || control.2 || control.3 {
        return Ok(());
    }
    let control_sequence = from_sql_u64(control.1)?;
    let valuation = match value_live_activation_balances(
        transaction,
        account_identity,
        balances,
        observed_at,
        max_feed_age_seconds,
    ) {
        Ok((assets, equity)) if equity > Decimal::ZERO => StoredLiveActivationValuation::Verified {
            assets,
            total_equity_krw: equity.to_string(),
        },
        Ok(_) => StoredLiveActivationValuation::PendingMarks {
            reason: "NON_POSITIVE_REFERENCE_EQUITY".into(),
        },
        Err(LabError::BlockedEvidence(_)) => StoredLiveActivationValuation::PendingMarks {
            reason: "FINALIZED_MARK_UNAVAILABLE_OR_STALE".into(),
        },
        Err(LabError::InvalidConfig(_)) => StoredLiveActivationValuation::PendingMarks {
            reason: "UNSUPPORTED_ASSET_MARKET".into(),
        },
        Err(error) => return Err(error),
    };
    let valuation_state = match valuation {
        StoredLiveActivationValuation::PendingMarks { .. } => "PENDING_MARKS",
        StoredLiveActivationValuation::Verified { .. } => "VERIFIED",
    };
    let equity = match &valuation {
        StoredLiveActivationValuation::PendingMarks { .. } => None,
        StoredLiveActivationValuation::Verified {
            total_equity_krw, ..
        } => Some(total_equity_krw.as_str()),
    };
    let valuation_json = serde_json::to_string(&valuation).map_err(json_error)?;
    let valuation_digest = ContentHash::of_value(&valuation)?.to_string();
    transaction
        .execute(
            "INSERT INTO automation_live_activation_references(\
                 account_identity,mode,source,snapshot_sequence,control_sequence,\
                 reference_max_feed_age_seconds,reference_observed_at_utc,reference_received_at_utc,\
                 valuation_recorded_at_utc,balances_json,balances_digest,valuation_state,\
                 valuation_json,valuation_digest,reference_equity_krw,created_at_utc\
             ) VALUES (?1,'LIVE','CURRENT_LOCAL_OBSERVED',?2,?3,?4,?5,?6,?6,?7,?8,?9,?10,?11,?12,?6) \
             ON CONFLICT(account_identity) DO NOTHING",
            params![
                account_identity,
                to_sql_u64(snapshot_sequence)?,
                to_sql_u64(control_sequence)?,
                i64::from(max_feed_age_seconds),
                observed_at.to_rfc3339(),
                received_at.to_rfc3339(),
                balances_json,
                balances_digest,
                valuation_state,
                valuation_json,
                valuation_digest,
                equity,
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(super) fn complete_pending_live_activation_valuation(
    connection: &Connection,
    account_identity: &str,
    valuation_recorded_at: UtcTimestamp,
) -> Result<(), LabError> {
    let Some(reference) = load_live_activation_reference(connection, account_identity)? else {
        return Ok(());
    };
    if matches!(
        reference.valuation,
        StoredLiveActivationValuation::Verified { .. }
    ) {
        return Ok(());
    }
    let StoredLiveActivationValuation::PendingMarks { .. } = reference.valuation else {
        return Ok(());
    };
    let (assets, equity) = match value_live_activation_balances(
        connection,
        account_identity,
        &reference.balances,
        reference.view.reference_observed_at_utc,
        reference.view.reference_max_feed_age_seconds,
    ) {
        Ok((assets, equity)) if equity > Decimal::ZERO => (assets, equity),
        Ok(_) | Err(LabError::BlockedEvidence(_) | LabError::InvalidConfig(_)) => {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let valuation = StoredLiveActivationValuation::Verified {
        assets,
        total_equity_krw: equity.to_string(),
    };
    let valuation_json = serde_json::to_string(&valuation).map_err(json_error)?;
    let valuation_digest = ContentHash::of_value(&valuation)?.to_string();
    let changed = connection
        .execute(
            "UPDATE automation_live_activation_references SET valuation_state='VERIFIED',\
                 valuation_json=?1,valuation_digest=?2,reference_equity_krw=?3,\
                 valuation_recorded_at_utc=?4 \
             WHERE account_identity=?5 AND valuation_state='PENDING_MARKS' \
               AND balances_digest=?6 AND snapshot_sequence=?7",
            params![
                valuation_json,
                valuation_digest,
                equity.to_string(),
                valuation_recorded_at.to_rfc3339(),
                account_identity,
                reference.view.balances_digest.as_str(),
                to_sql_u64(reference.view.snapshot_sequence)?,
            ],
        )
        .map_err(sql_error)?;
    if changed != 1 {
        let current = load_live_activation_reference(connection, account_identity)?;
        if current.is_none_or(|current| {
            current.view.valuation_state != AutomationActivationValuationState::Verified
                || current.view.valuation_digest.as_str() != valuation_digest
        }) {
            return Err(LabError::OutcomeUnknown(
                "activation valuation completion was not durably confirmed".into(),
            ));
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "reference decoding verifies its snapshot, balances, valuation and provenance as one stored contract"
)]
pub(super) fn load_live_activation_reference(
    connection: &Connection,
    account_identity: &str,
) -> Result<Option<StoredLiveActivationReference>, LabError> {
    let row = connection
        .query_row(
            "SELECT mode,source,snapshot_sequence,control_sequence,reference_max_feed_age_seconds,\
                    reference_observed_at_utc,reference_received_at_utc,valuation_recorded_at_utc,\
                    balances_json,balances_digest,valuation_state,valuation_json,valuation_digest,\
                    reference_equity_krw \
             FROM automation_live_activation_references WHERE account_identity=?1",
            [account_identity],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, String>(12)?,
                    row.get::<_, Option<String>>(13)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.0 != "LIVE" || row.1 != "CURRENT_LOCAL_OBSERVED" {
        return Err(LabError::DataCorrupt(
            "activation reference has an unsupported mode or source".into(),
        ));
    }
    let snapshot_sequence = from_sql_u64(row.2)?;
    let control_sequence = from_sql_u64(row.3)?;
    let reference_max_feed_age_seconds = u32::try_from(row.4)
        .map_err(|_| LabError::DataCorrupt("activation feed age is out of range".into()))?;
    if !(1..=86_400).contains(&reference_max_feed_age_seconds) {
        return Err(LabError::DataCorrupt(
            "activation feed age is outside supported bounds".into(),
        ));
    }
    let reference_observed_at_utc = UtcTimestamp::parse_rfc3339(&row.5)?;
    let reference_received_at_utc = UtcTimestamp::parse_rfc3339(&row.6)?;
    let valuation_recorded_at_utc = UtcTimestamp::parse_rfc3339(&row.7)?;
    if reference_observed_at_utc > reference_received_at_utc
        || valuation_recorded_at_utc < reference_received_at_utc
    {
        return Err(LabError::DataCorrupt(
            "activation reference observation timestamps are inconsistent".into(),
        ));
    }
    let balances: Vec<UpbitAccountBalance> = serde_json::from_str(&row.8).map_err(json_error)?;
    let balances_digest = ContentHash::of_value(&balances)?;
    if balances_digest.as_str() != row.9 {
        return Err(LabError::DataCorrupt(
            "activation reference balances digest mismatch".into(),
        ));
    }
    let snapshot = connection
        .query_row(
            "SELECT account_identity,source_mode,observed_at_utc,balances_json,balances_digest \
             FROM automation_account_snapshots WHERE snapshot_sequence=?1",
            [to_sql_u64(snapshot_sequence)?],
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
        .ok_or_else(|| LabError::DataCorrupt("activation snapshot was removed".into()))?;
    if snapshot.0 != account_identity
        || snapshot.1 != "LIVE"
        || snapshot.2 != reference_observed_at_utc.to_rfc3339()
        || snapshot.3 != row.8
        || snapshot.4 != row.9
    {
        return Err(LabError::DataCorrupt(
            "activation reference differs from its bound account snapshot".into(),
        ));
    }
    let valuation: StoredLiveActivationValuation =
        serde_json::from_str(&row.11).map_err(json_error)?;
    let valuation_digest = ContentHash::of_value(&valuation)?;
    if valuation_digest.as_str() != row.12 {
        return Err(LabError::DataCorrupt(
            "activation valuation digest mismatch".into(),
        ));
    }
    let (valuation_state, reference_equity_krw) = match (&valuation, row.10.as_str()) {
        (StoredLiveActivationValuation::PendingMarks { .. }, "PENDING_MARKS")
            if row.13.is_none() =>
        {
            (AutomationActivationValuationState::PendingMarks, None)
        }
        (
            StoredLiveActivationValuation::Verified {
                total_equity_krw, ..
            },
            "VERIFIED",
        ) => {
            let stored_equity = row.13.as_deref().ok_or_else(|| {
                LabError::DataCorrupt("verified activation reference has no equity".into())
            })?;
            let valuation_equity = Decimal::from_str_exact(total_equity_krw).map_err(|error| {
                LabError::DataCorrupt(format!("invalid activation reference equity: {error}"))
            })?;
            let stored = Decimal::from_str_exact(stored_equity).map_err(|error| {
                LabError::DataCorrupt(format!("invalid stored activation equity: {error}"))
            })?;
            if valuation_equity != stored || stored <= Decimal::ZERO {
                return Err(LabError::DataCorrupt(
                    "activation equity differs from its valuation record".into(),
                ));
            }
            let StoredLiveActivationValuation::Verified { assets, .. } = &valuation else {
                return Err(LabError::DataCorrupt(
                    "verified activation reference has a pending valuation payload".into(),
                ));
            };
            validate_live_activation_valuation(
                &balances,
                assets,
                valuation_equity,
                reference_observed_at_utc,
                reference_max_feed_age_seconds,
            )?;
            (
                AutomationActivationValuationState::Verified,
                Some(QuoteAmount::new(stored)?),
            )
        }
        _ => {
            return Err(LabError::DataCorrupt(
                "activation valuation state differs from its persisted payload".into(),
            ));
        }
    };
    Ok(Some(StoredLiveActivationReference {
        view: AutomationLiveActivationReferenceView {
            account_identity: account_identity.to_owned(),
            mode: AutomationSessionMode::Live,
            source: AutomationActivationReferenceSource::CurrentLocalObserved,
            reference_observed_at_utc,
            reference_received_at_utc,
            valuation_recorded_at_utc,
            snapshot_sequence,
            control_sequence,
            reference_max_feed_age_seconds,
            balances_digest,
            valuation_state,
            valuation_digest,
            reference_equity_krw,
        },
        balances,
        valuation,
    }))
}

pub(super) fn value_live_activation_balances(
    connection: &Connection,
    account_identity: &str,
    balances: &[UpbitAccountBalance],
    observed_at: UtcTimestamp,
    max_feed_age_seconds: u32,
) -> Result<(Vec<LiveActivationAssetValuation>, Decimal), LabError> {
    let mut ordered = balances.iter().collect::<Vec<_>>();
    ordered.sort_by(|left, right| left.currency.cmp(&right.currency));
    let mut assets = Vec::with_capacity(ordered.len());
    let mut equity = Decimal::ZERO;
    for balance in ordered {
        let quantity = balance.balance.checked_add(balance.locked).ok_or_else(|| {
            LabError::AccountingInvariant("activation balance total exceeds Decimal".into())
        })?;
        let (mark_basis, mark_price, mark_close, mark_id, mark_digest) =
            if balance.currency == "KRW" {
                (
                    LiveActivationMarkBasis::QuoteCurrencyParity,
                    Some(Decimal::ONE),
                    None,
                    None,
                    None,
                )
            } else if quantity == Decimal::ZERO {
                (
                    LiveActivationMarkBasis::FinalizedCandleClose,
                    None,
                    None,
                    None,
                    None,
                )
            } else {
                let market = MarketId::parse_upbit(&format!("KRW-{}", balance.currency))?;
                let observation = latest_account_market_mark_with_time(
                    connection,
                    account_identity,
                    &market,
                    observed_at,
                    max_feed_age_seconds,
                )?;
                (
                    LiveActivationMarkBasis::FinalizedCandleClose,
                    Some(observation.candle.close.get()),
                    Some(observation.candle.close_time_utc),
                    Some(observation.id),
                    Some(observation.content_digest),
                )
            };
        let value = match mark_price {
            Some(mark) => quantity.checked_mul(mark).ok_or_else(|| {
                LabError::AccountingInvariant("activation valuation exceeds Decimal".into())
            })?,
            None => Decimal::ZERO,
        };
        equity = equity.checked_add(value).ok_or_else(|| {
            LabError::AccountingInvariant("activation equity exceeds Decimal".into())
        })?;
        assets.push(LiveActivationAssetValuation {
            currency: balance.currency.clone(),
            quantity: quantity.to_string(),
            mark_basis,
            mark_price_krw: mark_price.map(|mark| mark.to_string()),
            mark_close_at_utc: mark_close,
            mark_observation_id: mark_id,
            mark_content_digest: mark_digest,
            value_krw: value.to_string(),
        });
    }
    Ok((assets, equity))
}

#[expect(
    clippy::too_many_lines,
    reason = "exact valuation verification covers each currency and its bound finalized mark before accepting the total"
)]
fn validate_live_activation_valuation(
    balances: &[UpbitAccountBalance],
    assets: &[LiveActivationAssetValuation],
    expected_equity: Decimal,
    reference_at: UtcTimestamp,
    max_feed_age_seconds: u32,
) -> Result<(), LabError> {
    let mut expected = std::collections::BTreeMap::new();
    for balance in balances {
        let quantity = balance.balance.checked_add(balance.locked).ok_or_else(|| {
            LabError::DataCorrupt("activation balance amount exceeds Decimal".into())
        })?;
        if expected
            .insert(balance.currency.as_str(), quantity)
            .is_some()
        {
            return Err(LabError::DataCorrupt(
                "activation reference contains duplicate balance currencies".into(),
            ));
        }
    }
    if assets.len() != expected.len() {
        return Err(LabError::DataCorrupt(
            "activation valuation does not cover every account currency".into(),
        ));
    }
    let mut total = Decimal::ZERO;
    let mut prior_currency: Option<&str> = None;
    for asset in assets {
        if prior_currency.is_some_and(|prior| prior >= asset.currency.as_str()) {
            return Err(LabError::DataCorrupt(
                "activation valuation currencies are not uniquely ordered".into(),
            ));
        }
        prior_currency = Some(&asset.currency);
        let quantity = Decimal::from_str_exact(&asset.quantity).map_err(|error| {
            LabError::DataCorrupt(format!("invalid activation quantity: {error}"))
        })?;
        if expected.get(asset.currency.as_str()) != Some(&quantity) {
            return Err(LabError::DataCorrupt(
                "activation valuation quantity differs from observed balances".into(),
            ));
        }
        let value = Decimal::from_str_exact(&asset.value_krw).map_err(|error| {
            LabError::DataCorrupt(format!("invalid activation asset value: {error}"))
        })?;
        let expected_value = match asset.mark_basis {
            LiveActivationMarkBasis::QuoteCurrencyParity if asset.currency == "KRW" => {
                if asset.mark_price_krw.as_deref() != Some("1")
                    || asset.mark_close_at_utc.is_some()
                    || asset.mark_observation_id.is_some()
                    || asset.mark_content_digest.is_some()
                {
                    return Err(LabError::DataCorrupt(
                        "KRW activation valuation has invalid quote-parity evidence".into(),
                    ));
                }
                quantity
            }
            LiveActivationMarkBasis::FinalizedCandleClose if asset.currency != "KRW" => {
                if quantity == Decimal::ZERO {
                    if asset.mark_price_krw.is_some()
                        || asset.mark_close_at_utc.is_some()
                        || asset.mark_observation_id.is_some()
                        || asset.mark_content_digest.is_some()
                    {
                        return Err(LabError::DataCorrupt(
                            "zero activation balance carries a fabricated mark".into(),
                        ));
                    }
                    Decimal::ZERO
                } else {
                    let mark = asset
                        .mark_price_krw
                        .as_deref()
                        .ok_or_else(|| {
                            LabError::DataCorrupt("held activation asset has no mark".into())
                        })
                        .and_then(|raw| {
                            Decimal::from_str_exact(raw).map_err(|error| {
                                LabError::DataCorrupt(format!("invalid activation mark: {error}"))
                            })
                        })?;
                    let close = asset.mark_close_at_utc.ok_or_else(|| {
                        LabError::DataCorrupt("held activation asset has no mark time".into())
                    })?;
                    if mark <= Decimal::ZERO
                        || close > reference_at
                        || (reference_at.0 - close.0).num_seconds()
                            > i64::from(max_feed_age_seconds)
                        || asset.mark_observation_id.is_none()
                        || asset.mark_content_digest.is_none()
                    {
                        return Err(LabError::DataCorrupt(
                            "activation mark is unsupported, stale, or missing identity".into(),
                        ));
                    }
                    quantity.checked_mul(mark).ok_or_else(|| {
                        LabError::DataCorrupt("activation mark value exceeds Decimal".into())
                    })?
                }
            }
            _ => {
                return Err(LabError::DataCorrupt(
                    "activation mark basis does not match its currency".into(),
                ));
            }
        };
        if value != expected_value {
            return Err(LabError::DataCorrupt(
                "activation asset value differs from its exact mark and quantity".into(),
            ));
        }
        total = total
            .checked_add(value)
            .ok_or_else(|| LabError::DataCorrupt("activation equity exceeds Decimal".into()))?;
    }
    if total != expected_equity {
        return Err(LabError::DataCorrupt(
            "activation equity differs from valued assets".into(),
        ));
    }
    Ok(())
}
