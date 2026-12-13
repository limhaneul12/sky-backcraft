//! KST equity observations from the SQLite account and finalized-mark owners.

use super::{
    Connection, HistoricalLedgerRead, Store, UpbitAccountBalance, json_error, mode_name,
    parse_decimal, sql_error, validate_account_balance_ledger_at, value_live_activation_balances,
};
use backcraft_contracts::{
    AssetQuantity, AutomationSessionMode, AutomationSessionView, ContentHash,
    DebriefEquityAssetEvidence, DebriefEquityMarkBasis, DebriefEquityObservation,
    DebriefEquityUnavailableReason, LabError, PriceKrw, QuoteAmount, UtcTimestamp,
};
use rusqlite::{OptionalExtension, params};

struct AccountEquityScope<'a> {
    account_identity: &'a str,
    mode: AutomationSessionMode,
    max_balance_age_seconds: u32,
    max_feed_age_seconds: u32,
}

impl Store {
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_debrief_equity(
        &self,
        session: &AutomationSessionView,
        start: UtcTimestamp,
        exact_end: Option<UtcTimestamp>,
        as_of: UtcTimestamp,
    ) -> Result<
        (
            Option<DebriefEquityObservation>,
            Option<DebriefEquityObservation>,
        ),
        LabError,
    > {
        self.automation_account_debrief_equity(
            &session.account_identity,
            session.mode,
            session.risk.max_balance_age_seconds,
            session.risk.max_feed_age_seconds,
            start,
            exact_end,
            as_of,
        )
    }

    /// Load opening and closing/observed KST equity observations for one account and mode.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[expect(
        clippy::too_many_arguments,
        reason = "account equity lookup binds identity, mode, freshness bounds, and KST window boundaries explicitly"
    )]
    pub fn automation_account_debrief_equity(
        &self,
        account_identity: &str,
        mode: AutomationSessionMode,
        max_balance_age_seconds: u32,
        max_feed_age_seconds: u32,
        start: UtcTimestamp,
        exact_end: Option<UtcTimestamp>,
        as_of: UtcTimestamp,
    ) -> Result<
        (
            Option<DebriefEquityObservation>,
            Option<DebriefEquityObservation>,
        ),
        LabError,
    > {
        let scope = AccountEquityScope {
            account_identity,
            mode,
            max_balance_age_seconds,
            max_feed_age_seconds,
        };
        let (closing_from, closing_to) = exact_end.map_or((start, as_of), |end| (end, end));
        Ok((
            load_equity(&self.connection, &scope, start, start, as_of)?,
            load_equity(&self.connection, &scope, closing_from, closing_to, as_of)?,
        ))
    }
}

fn load_equity(
    connection: &Connection,
    scope: &AccountEquityScope<'_>,
    earliest: UtcTimestamp,
    latest: UtcTimestamp,
    as_of: UtcTimestamp,
) -> Result<Option<DebriefEquityObservation>, LabError> {
    let row = connection
        .query_row(
            "SELECT snapshot_sequence,observed_at_utc,created_at_utc,balances_digest,
                CASE WHEN length(CAST(balances_json AS BLOB))<=?6 THEN balances_json END
         FROM automation_account_snapshots
         WHERE account_identity=?1 AND source_mode=?2
           AND observed_at_utc>=?3 AND observed_at_utc<=?4 AND created_at_utc<=?5
         ORDER BY observed_at_utc DESC,snapshot_sequence DESC LIMIT 1",
            params![
                scope.account_identity,
                mode_name(scope.mode),
                earliest.to_rfc3339(),
                latest.to_rfc3339(),
                as_of.to_rfc3339(),
                i64::try_from(backcraft_contracts::MAX_AUTOMATION_REVIEW_BYTES).unwrap_or(i64::MAX),
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some((sequence, observed, recorded, digest, json)) = row else {
        return Ok(None);
    };
    let observed_at = UtcTimestamp::parse_rfc3339(&observed)?;
    let recorded_at = UtcTimestamp::parse_rfc3339(&recorded)?;
    if observed_at > recorded_at || recorded_at > as_of {
        return Err(LabError::DataCorrupt(
            "invalid automation equity observation clocks".into(),
        ));
    }
    let balances: Vec<UpbitAccountBalance> =
        serde_json::from_str(&json.ok_or_else(|| {
            LabError::ResourceLimit("account snapshot exceeds review budget".into())
        })?)
        .map_err(json_error)?;
    let balances_digest = ContentHash::try_from(digest)?;
    if ContentHash::of_value(&balances)? != balances_digest {
        return Err(LabError::DataCorrupt(
            "automation equity balance digest mismatch".into(),
        ));
    }
    let snapshot_sequence = u64::try_from(sequence)
        .map_err(|_| LabError::DataCorrupt("invalid equity snapshot sequence".into()))?;
    let mut observation = DebriefEquityObservation {
        account_identity: scope.account_identity.to_owned(),
        mode: scope.mode,
        snapshot_sequence,
        observed_at_utc: observed_at,
        recorded_at_utc: recorded_at,
        balances_digest,
        equity_krw: None,
        unavailable_reason: None,
        assets: Vec::new(),
    };
    match value_equity(
        connection,
        scope,
        &balances,
        HistoricalLedgerRead {
            snapshot_sequence,
            cutoff: observed_at,
        },
        latest,
        earliest == latest,
    )? {
        Ok((assets, equity)) => {
            observation.assets = assets;
            observation.equity_krw = Some(equity);
        }
        Err(reason) => observation.unavailable_reason = Some(reason),
    }
    Ok(Some(observation))
}

type EquityValuation =
    Result<(Vec<DebriefEquityAssetEvidence>, QuoteAmount), DebriefEquityUnavailableReason>;

fn value_equity(
    connection: &Connection,
    scope: &AccountEquityScope<'_>,
    balances: &[UpbitAccountBalance],
    read: HistoricalLedgerRead,
    requested_at: UtcTimestamp,
    require_boundary_mark: bool,
) -> Result<EquityValuation, LabError> {
    use DebriefEquityUnavailableReason::{
        MissingMark, NoExactBoundaryObservation, NonBoundaryMark, StaleBalanceObservation,
        UnreconciledBalanceSnapshot, UnsupportedCurrencyUnit,
    };
    let observed_at = read.cutoff;
    // Private venue balances carry local receipt clocks without a provider as-of boundary.
    if require_boundary_mark && scope.mode == AutomationSessionMode::Live {
        return Ok(Err(NoExactBoundaryObservation));
    }
    let max_age = chrono::Duration::seconds(i64::from(scope.max_balance_age_seconds));
    if requested_at.0 - observed_at.0 > max_age {
        return Ok(Err(StaleBalanceObservation));
    }
    if balances.iter().any(|asset| asset.unit_currency != "KRW") {
        return Ok(Err(UnsupportedCurrencyUnit));
    }
    if boundary_has_ambiguous_effect(connection, scope.account_identity, observed_at)? {
        return Ok(Err(UnreconciledBalanceSnapshot));
    }
    match validate_account_balance_ledger_at(
        connection,
        scope.account_identity,
        observed_at,
        balances,
        Some(read),
    ) {
        Ok(()) => {}
        Err(LabError::BlockedEvidence(_) | LabError::Conflict(_) | LabError::ResourceLimit(_)) => {
            return Ok(Err(UnreconciledBalanceSnapshot));
        }
        Err(error) => return Err(error),
    }
    let (assets, equity) = match value_live_activation_balances(
        connection,
        scope.account_identity,
        balances,
        observed_at,
        scope.max_feed_age_seconds,
    ) {
        Ok(valuation) => valuation,
        Err(LabError::BlockedEvidence(_)) => return Ok(Err(MissingMark)),
        Err(error) => return Err(error),
    };
    if require_boundary_mark
        && assets.iter().any(|asset| {
            asset
                .mark_close_at_utc
                .is_some_and(|mark| mark != observed_at)
        })
    {
        return Ok(Err(NonBoundaryMark));
    }
    let assets = assets
        .into_iter()
        .map(|asset| {
            let quantity = AssetQuantity::new(parse_decimal(&asset.quantity)?)?;
            let mark_basis = if asset.currency == "KRW" {
                DebriefEquityMarkBasis::QuoteCurrencyParity
            } else if quantity.get().is_zero() {
                DebriefEquityMarkBasis::ZeroBalance
            } else {
                DebriefEquityMarkBasis::FinalizedCandleClose
            };
            let mark_price_krw = asset
                .mark_price_krw
                .as_deref()
                .map(|price| PriceKrw::new(parse_decimal(price)?))
                .transpose()?;
            Ok(DebriefEquityAssetEvidence {
                currency: asset.currency,
                quantity,
                mark_basis: Some(mark_basis),
                mark_price_krw,
                mark_close_at_utc: asset.mark_close_at_utc,
                mark_observation_id: asset.mark_observation_id,
                mark_content_digest: asset.mark_content_digest,
                value_krw: Some(QuoteAmount::new(parse_decimal(&asset.value_krw)?)?),
                unavailable_reason: None,
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    Ok(Ok((assets, QuoteAmount::new(equity)?)))
}

fn boundary_has_ambiguous_effect(
    connection: &Connection,
    account_identity: &str,
    observed_at: UtcTimestamp,
) -> Result<bool, LabError> {
    // An account read and a venue event can have the same persisted second.
    // The boundary cannot then identify which side of the event it captured.
    connection
        .query_row(
            "SELECT EXISTS(
           SELECT 1 FROM automation_orders o JOIN automation_fills f USING(client_identifier)
           WHERE o.account_identity=?1 AND f.trade_time_utc=?2
         ) OR EXISTS(
           SELECT 1 FROM automation_orders o JOIN automation_fee_accruals f USING(client_identifier)
           WHERE o.account_identity=?1 AND f.observed_at_utc=?2
         )",
            params![account_identity, observed_at.to_rfc3339()],
            |row| row.get(0),
        )
        .map_err(sql_error)
}
