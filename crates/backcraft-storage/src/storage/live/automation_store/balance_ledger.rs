//! Comparison of a venue balance snapshot against the local fill and flow ledger.

use super::{account_flow, json_error, load_live_activation_reference, parse_decimal, sql_error};
use backcraft_contracts::{ContentHash, LabError, MarketId, UtcTimestamp};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::{Connection, OptionalExtension, params};
use rust_decimal::Decimal;

/// Why an account read is not judged against the ledger yet: a fill was booked
/// that traded after it. A later read settles it.
pub const ACCOUNT_SNAPSHOT_PREDATES_FILL_REASON: &str =
    "account snapshot predates a durable exchange fill";

/// The same for its fee, which counts from the time it was booked: a fill that
/// traded before the read can still be booked after it.
pub const ACCOUNT_SNAPSHOT_PREDATES_FEE_REASON: &str =
    "account snapshot predates a durable exchange fee accrual";

/// Validate the account's current read: the latest recorded snapshot or one
/// about to be recorded. Every acknowledged external flow applies to it.
pub(super) fn validate_account_balance_ledger(
    connection: &Connection,
    account_identity: &str,
    observed_at: UtcTimestamp,
    balances: &[UpbitAccountBalance],
) -> Result<(), LabError> {
    validate_account_balance_ledger_at(connection, account_identity, observed_at, balances, None)
}

/// A recorded account read judged again for review: facts after `cutoff` and
/// acknowledgements recorded after the read are not part of its ledger.
#[derive(Clone, Copy)]
pub(super) struct HistoricalLedgerRead {
    pub(super) snapshot_sequence: u64,
    pub(super) cutoff: UtcTimestamp,
}

pub(super) fn validate_account_balance_ledger_at(
    connection: &Connection,
    account_identity: &str,
    observed_at: UtcTimestamp,
    balances: &[UpbitAccountBalance],
    historical: Option<HistoricalLedgerRead>,
) -> Result<(), LabError> {
    let comparison = compare_account_balance_ledger(
        connection,
        account_identity,
        observed_at,
        balances,
        historical,
    )?;
    if let Some(currency) = comparison.first_divergence() {
        return Err(LabError::Conflict(format!(
            "manual or unreconciled account divergence for {currency}: venue total differs from baseline plus durable fills"
        )));
    }
    Ok(())
}

/// Per-currency totals (balance + locked) the ledger expects and the read shows.
pub(super) struct AccountLedgerComparison {
    pub(super) expected: std::collections::BTreeMap<String, Decimal>,
    pub(super) actual: std::collections::BTreeMap<String, Decimal>,
}

impl AccountLedgerComparison {
    pub(super) fn totals(&self, currency: &str) -> (Decimal, Decimal) {
        (
            self.expected
                .get(currency)
                .copied()
                .unwrap_or(Decimal::ZERO),
            self.actual.get(currency).copied().unwrap_or(Decimal::ZERO),
        )
    }

    fn diverges(&self, currency: &str) -> bool {
        let (expected, actual) = self.totals(currency);
        if currency == "KRW" {
            // The venue keeps KRW at 8 decimals and a fee of funds times the rate has more,
            // so every fill leaves the ledger a fraction of 1e-8 KRW away; no deposit,
            // withdrawal or trade is that small.
            // shortcut: a fixed 0.01 KRW covers a million fills of rounding, scale it with the fill count past that.
            return (expected - actual).abs() >= Decimal::new(1, 2);
        }
        expected != actual
    }

    pub(super) fn first_divergence(&self) -> Option<&str> {
        self.expected
            .keys()
            .chain(self.actual.keys())
            .find(|currency| self.diverges(currency))
            .map(String::as_str)
    }

    /// Every currency whose totals differ, sorted and unique.
    pub(super) fn differing_currencies(&self) -> Vec<String> {
        self.expected
            .keys()
            .chain(self.actual.keys())
            .filter(|currency| self.diverges(currency))
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Observed minus expected total for one currency; absent counts as zero.
    pub(super) fn difference(&self, currency: &str) -> Result<Decimal, LabError> {
        let (expected, actual) = self.totals(currency);
        actual.checked_sub(expected).ok_or_else(|| {
            LabError::AccountingInvariant("account flow difference exceeds Decimal".into())
        })
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "baseline decoding and all-currency fill, fee and acknowledged-flow folding form one account-integrity fold"
)]
pub(super) fn compare_account_balance_ledger(
    connection: &Connection,
    account_identity: &str,
    observed_at: UtcTimestamp,
    balances: &[UpbitAccountBalance],
    historical: Option<HistoricalLedgerRead>,
) -> Result<AccountLedgerComparison, LabError> {
    let historical_cutoff = historical.map(|read| read.cutoff);
    let cutoff = historical_cutoff.map(UtcTimestamp::to_rfc3339);
    let cap = if cutoff.is_some() {
        i64::try_from(backcraft_contracts::MAX_AUTOMATION_REVIEW_FACTS)
            .map_err(|_| LabError::ResourceLimit("account review fact limit overflow".into()))?
    } else {
        i64::MAX - 1
    };
    let daily_baseline = connection
        .query_row(
            "SELECT baseline_balances_json,baseline_balances_digest,created_at_utc FROM automation_account_days \
             WHERE account_identity=?1 ORDER BY day_utc ASC LIMIT 1",
            [account_identity],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let (baseline, baseline_digest, baseline_at, baseline_kind) = if let Some(reference) =
        load_live_activation_reference(connection, account_identity)?
    {
        (
            reference.balances,
            reference.view.balances_digest.as_str().to_owned(),
            reference.view.reference_observed_at_utc,
            "activation",
        )
    } else if let Some((json, digest, at)) = daily_baseline {
        (
            serde_json::from_str::<Vec<UpbitAccountBalance>>(&json).map_err(json_error)?,
            digest,
            UtcTimestamp::parse_rfc3339(&at)?,
            "daily",
        )
    } else {
        return Err(LabError::BlockedEvidence(
            "shared account has no durable starting balance or LIVE activation reference".into(),
        ));
    };
    if baseline_at > observed_at {
        return Err(LabError::BlockedEvidence(
            "account snapshot predates its durable starting balance baseline".into(),
        ));
    }
    if ContentHash::of_value(&baseline)?.as_str() != baseline_digest {
        return Err(LabError::DataCorrupt(format!(
            "{baseline_kind} account balance reference digest mismatch"
        )));
    }
    let mut expected = std::collections::BTreeMap::<String, Decimal>::new();
    for balance in baseline {
        if balance.currency.is_empty()
            || balance.balance < Decimal::ZERO
            || balance.locked < Decimal::ZERO
            || expected.contains_key(&balance.currency)
        {
            return Err(LabError::DataCorrupt(
                "starting account baseline has invalid or duplicate currency amounts".into(),
            ));
        }
        let amount = balance.balance.checked_add(balance.locked).ok_or_else(|| {
            LabError::DataCorrupt("baseline account amount exceeds decimal capacity".into())
        })?;
        expected.insert(balance.currency, amount);
    }
    expected.entry("KRW".into()).or_insert(Decimal::ZERO);

    let mut statement = connection
        .prepare(
            "SELECT f.market,f.side,f.volume,f.funds_krw,f.trade_time_utc FROM automation_fills f \
             JOIN automation_orders o USING(client_identifier) WHERE o.account_identity=?1 \
             AND (?2 IS NULL OR f.trade_time_utc<=?2) \
             ORDER BY f.trade_time_utc,f.receipt_sequence LIMIT ?3",
        )
        .map_err(sql_error)?;
    let fills = statement
        .query_map(params![account_identity, cutoff, cap + 1], |row| {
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
    if i64::try_from(fills.len()).unwrap_or(i64::MAX) > cap {
        return Err(LabError::ResourceLimit(
            "account review fill budget exceeded".into(),
        ));
    }
    for (raw_market, side, volume, funds, raw_time) in fills {
        let at = UtcTimestamp::parse_rfc3339(&raw_time)?;
        if at > observed_at {
            return Err(LabError::BlockedEvidence(
                ACCOUNT_SNAPSHOT_PREDATES_FILL_REASON.into(),
            ));
        }
        if at < baseline_at {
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
                        LabError::DataCorrupt("expected account base balance overflow".into())
                    })?,
                );
                expected.insert(
                    "KRW".into(),
                    quote_current.checked_sub(funds).ok_or_else(|| {
                        LabError::DataCorrupt("expected account quote balance overflow".into())
                    })?,
                );
            }
            "ASK" => {
                expected.insert(
                    base_currency,
                    base_current.checked_sub(volume).ok_or_else(|| {
                        LabError::DataCorrupt("expected account base balance underflow".into())
                    })?,
                );
                expected.insert(
                    "KRW".into(),
                    quote_current.checked_add(funds).ok_or_else(|| {
                        LabError::DataCorrupt("expected account quote balance overflow".into())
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
             AND (?2 IS NULL OR f.observed_at_utc<=?2) \
             ORDER BY f.observed_at_utc,f.client_identifier,f.sequence LIMIT ?3",
        )
        .map_err(sql_error)?
        .query_map(params![account_identity, cutoff, cap + 1], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    if i64::try_from(fee_rows.len()).unwrap_or(i64::MAX) > cap {
        return Err(LabError::ResourceLimit(
            "account review fee budget exceeded".into(),
        ));
    }
    let mut fees = Decimal::ZERO;
    for (raw_fee, raw_time) in fee_rows {
        let fee_at = UtcTimestamp::parse_rfc3339(&raw_time)?;
        if fee_at > observed_at {
            return Err(LabError::BlockedEvidence(
                ACCOUNT_SNAPSHOT_PREDATES_FEE_REASON.into(),
            ));
        }
        if fee_at < baseline_at {
            continue;
        }
        let fee = parse_decimal(&raw_fee)?;
        if fee < Decimal::ZERO {
            return Err(LabError::DataCorrupt(
                "persisted cumulative order fee is negative".into(),
            ));
        }
        fees = fees.checked_add(fee).ok_or_else(|| {
            LabError::DataCorrupt("cumulative account fees exceed decimal capacity".into())
        })?;
    }
    let quote = expected.get("KRW").copied().unwrap_or(Decimal::ZERO);
    let quote = quote.checked_sub(fees).ok_or_else(|| {
        LabError::DataCorrupt("expected account quote balance underflow after fees".into())
    })?;
    // Operator-acknowledged external KRW flows extend only the activation
    // reference (an acknowledgement cannot exist without one). Applicability is
    // decided by recording order, not by a clock: an acknowledgement belongs to
    // the account read it was computed from and to every read recorded after it,
    // never to a read recorded before it. A read observed after the deposit but
    // recorded before the acknowledgement was judged unreconciled when it was
    // recorded and is judged the same way on review. Receipt clocks are kept at
    // second precision and can tie, recording order cannot.
    let acknowledged = if baseline_kind == "activation" {
        let through = historical.map(|read| read.snapshot_sequence);
        Some(account_flow::acknowledged_account_flow(
            connection,
            account_identity,
            through,
            cap,
        )?)
    } else {
        None
    };
    expected.insert(
        "KRW".into(),
        quote
            .checked_add(
                acknowledged
                    .as_ref()
                    .map_or(Decimal::ZERO, |flow| flow.total_krw),
            )
            .ok_or_else(|| {
                LabError::DataCorrupt("expected account quote balance overflow after flows".into())
            })?,
    );
    // Acknowledged non-KRW flows move the user's own baseline of each asset.
    for (currency, quantity) in acknowledged
        .map(|flow| flow.asset_quantities)
        .unwrap_or_default()
    {
        let current = expected.entry(currency).or_insert(Decimal::ZERO);
        *current = current.checked_add(quantity).ok_or_else(|| {
            LabError::DataCorrupt("expected account asset balance overflow after flows".into())
        })?;
    }

    let mut actual = std::collections::BTreeMap::<String, Decimal>::new();
    for balance in balances {
        if balance.balance < Decimal::ZERO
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
    Ok(AccountLedgerComparison { expected, actual })
}
