//! Operator acknowledgements of external flows on a LIVE account.
//!
//! A deposit or withdrawal, or a coin bought, sold or moved outside the app,
//! makes the account read diverge from the activation reference plus durable
//! fills and fees, which fences the account's RUNNING and plain PAUSED LIVE
//! sessions (with none RUNNING, PAUSED or held, the read is only recorded). The
//! operator can explain exactly that difference. The activation reference row
//! is never rewritten: the ledger check and the activation loss guard add the
//! append-only acknowledgements to it. A pure KRW inflow is acknowledged by the
//! server on the same path (`auto_acknowledge_krw_inflow`), without a pause.
//!
//! Attribution per asset: the ledger expects the activation reference plus
//! every own fill plus acknowledged flows. The sessions' part of an asset is
//! their net own fills in its KRW market (a session keeps it after it stops);
//! the rest is the user's own. An acknowledged non-KRW difference moves only
//! the user's own part, so it is accepted only while the exchange still holds
//! at least the sessions' part. Its value at the finalized mark moves the
//! activation loss reference, as a KRW flow does.
//!
//! Applicability follows recording order: an acknowledgement belongs to the
//! account read it was computed from (`snapshot_sequence`) and to every read
//! recorded after it, never to a read recorded before it.

use super::{
    ACCOUNT_FLOW_RECONCILIATION_REASON, AccountLedgerComparison, AccountSnapshotRead,
    AccountSnapshotSettlement, AutomationActivationValuationState, AutomationCommandOutcome,
    AutomationEventKind, AutomationSessionCommandResponse, AutomationSessionMode,
    AutomationSessionReceipt, AutomationSessionState, AutomationSessionWrite, Connection,
    ContentHash, Decimal, LabError, LiveExecutionPolicy, RequestId, Store,
    StoredLiveActivationReference, Transaction, UpbitAccountBalance, UtcTimestamp,
    account_has_nonterminal_orders, compare_account_balance_ledger, from_sql_u64,
    insert_account_snapshot, insert_event, insert_request, is_terminal_automation_rejection,
    latest_account_market_mark_with_time, load_live_activation_reference, load_view_with_policy,
    next_event_sequence, params, parse_state, reject_reserved_orders_for_session, request_action,
    request_digest, settle_account_snapshot, sql_error, to_sql_u64,
};
use backcraft_contracts::{
    ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION, AccountExternalAssetFlow,
    AccountExternalFlowEvidence, AssetQuantity, AutomationAccountAssetDelta,
    AutomationAccountFlowAcknowledgementView, AutomationAccountFlowAffectedSession,
    AutomationAccountFlowSessionPreview, AutomationAcknowledgedAssetFlow,
    AutomationAutoAcknowledgedDeposit, AutomationExternalAccountFlowProjection,
    AutomationPositionRelease, AutomationPositionReleaseRequest, AutomationRequestReadbackState,
    AutomationSessionId, AutomationUnexplainedAccountFlow, CandleObservation, MarketId,
    QuoteAmount, RefusalReasonCode, SignedAmount,
};
use rusqlite::OptionalExtension;
use std::collections::{BTreeMap, BTreeSet};

/// The cash currency; every other currency is an asset with a market mark.
const ACKNOWLEDGEABLE_CURRENCY: &str = "KRW";
const ACKNOWLEDGED_EVENT_REASON: &str = "EXTERNAL_ACCOUNT_FLOW_ACKNOWLEDGED";
const PAUSED_EVENT_REASON: &str = "ACCOUNT_FLOW_ACKNOWLEDGED_EXPLICIT_RESUME_REQUIRED";

/// Acknowledged flows that apply to one account read.
pub(super) struct AcknowledgedAccountFlow {
    /// Net KRW cash flow, which the ledger adds to the KRW baseline.
    pub(super) total_krw: Decimal,
    /// Net acknowledged quantity per non-KRW currency, which the ledger adds
    /// to the user's own baseline of that asset.
    pub(super) asset_quantities: BTreeMap<String, Decimal>,
    /// Net flow in KRW, cash at par and coins at their acknowledgement mark:
    /// what moves the activation loss reference.
    pub(super) reference_adjustment_krw: Decimal,
    /// Sum of positive flows in KRW.
    pub(super) deposits_krw: Decimal,
    /// Magnitude of the sum of negative flows in KRW.
    pub(super) withdrawals_krw: Decimal,
    /// Acknowledgements (request ids), not rows.
    pub(super) count: u32,
}

/// Acknowledged flows recorded at or before `through_snapshot` (all of them
/// when `None`, i.e. for the account's current read).
pub(super) fn acknowledged_account_flow(
    connection: &Connection,
    account_identity: &str,
    through_snapshot: Option<u64>,
    cap: i64,
) -> Result<AcknowledgedAccountFlow, LabError> {
    let through = through_snapshot.map(to_sql_u64).transpose()?;
    // (request id, currency, quantity, KRW value); a KRW row's value is its amount.
    let rows = connection
        .prepare(
            "SELECT request_id,'KRW',amount_krw,amount_krw,snapshot_sequence \
             FROM automation_account_flow_acknowledgements \
             WHERE account_identity=?1 AND (?2 IS NULL OR snapshot_sequence<=?2) \
             UNION ALL \
             SELECT request_id,currency,quantity,value_krw,snapshot_sequence \
             FROM automation_account_asset_flow_acknowledgements \
             WHERE account_identity=?1 AND (?2 IS NULL OR snapshot_sequence<=?2) \
             ORDER BY 5,2 LIMIT ?3",
        )
        .map_err(sql_error)?
        .query_map(
            params![account_identity, through, cap.saturating_add(1)],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    if i64::try_from(rows.len()).unwrap_or(i64::MAX) > cap {
        return Err(LabError::ResourceLimit(
            "account review acknowledged-flow budget exceeded".into(),
        ));
    }
    let overflow =
        || LabError::DataCorrupt("acknowledged account flows exceed decimal capacity".into());
    let parse = |raw: &str| {
        Decimal::from_str_exact(raw).map_err(|error| {
            LabError::DataCorrupt(format!("invalid acknowledged account flow: {error}"))
        })
    };
    let mut total_krw = Decimal::ZERO;
    let mut asset_quantities = BTreeMap::<String, Decimal>::new();
    let mut deposits = Decimal::ZERO;
    let mut withdrawals = Decimal::ZERO;
    let mut requests = BTreeSet::new();
    for (request_id, currency, raw_quantity, raw_value) in &rows {
        let quantity = parse(raw_quantity)?;
        let value = parse(raw_value)?;
        if quantity.is_zero() {
            return Err(LabError::DataCorrupt(
                "acknowledged account flow is zero".into(),
            ));
        }
        if currency == ACKNOWLEDGEABLE_CURRENCY {
            total_krw = total_krw.checked_add(quantity).ok_or_else(overflow)?;
        } else {
            let held = asset_quantities.entry(currency.clone()).or_default();
            *held = held.checked_add(quantity).ok_or_else(overflow)?;
        }
        if value.is_sign_positive() {
            deposits = deposits.checked_add(value).ok_or_else(overflow)?;
        } else {
            withdrawals = withdrawals.checked_sub(value).ok_or_else(overflow)?;
        }
        requests.insert(request_id.as_str());
    }
    let reference_adjustment_krw = deposits.checked_sub(withdrawals).ok_or_else(overflow)?;
    let count = u32::try_from(requests.len())
        .map_err(|_| LabError::ResourceLimit("acknowledged account flow count overflow".into()))?;
    Ok(AcknowledgedAccountFlow {
        total_krw,
        asset_quantities,
        reference_adjustment_krw,
        deposits_krw: deposits,
        withdrawals_krw: withdrawals,
        count,
    })
}

/// All acknowledged flows of an account, applied to its current read.
pub(super) fn current_acknowledged_account_flow(
    connection: &Connection,
    account_identity: &str,
) -> Result<AcknowledgedAccountFlow, LabError> {
    acknowledged_account_flow(connection, account_identity, None, i64::MAX - 1)
}

/// Net acknowledged external KRW and non-KRW asset flows recorded strictly inside
/// `(after_snapshot_sequence, through_snapshot_sequence]` for a KST daily settlement window.
pub(super) fn acknowledged_account_flow_between(
    connection: &Connection,
    account_identity: &str,
    after_snapshot_sequence: u64,
    through_snapshot_sequence: u64,
    cap: i64,
) -> Result<AccountExternalFlowEvidence, LabError> {
    if through_snapshot_sequence < after_snapshot_sequence {
        return Err(LabError::InvalidConfig(
            "daily settlement snapshot range is inverted".into(),
        ));
    }
    if through_snapshot_sequence == after_snapshot_sequence {
        return AccountExternalFlowEvidence::zero();
    }
    let after = to_sql_u64(after_snapshot_sequence)?;
    let through = to_sql_u64(through_snapshot_sequence)?;
    let rows = connection
        .prepare(
            "SELECT request_id,'KRW',amount_krw,amount_krw,snapshot_sequence \
             FROM automation_account_flow_acknowledgements \
             WHERE account_identity=?1 AND snapshot_sequence>?2 AND snapshot_sequence<=?3 \
             UNION ALL \
             SELECT request_id,currency,quantity,value_krw,snapshot_sequence \
             FROM automation_account_asset_flow_acknowledgements \
             WHERE account_identity=?1 AND snapshot_sequence>?2 AND snapshot_sequence<=?3 \
             ORDER BY 5,2 LIMIT ?4",
        )
        .map_err(sql_error)?
        .query_map(
            params![account_identity, after, through, cap.saturating_add(1)],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    if i64::try_from(rows.len()).unwrap_or(i64::MAX) > cap {
        return Err(LabError::ResourceLimit(
            "account settlement acknowledged-flow budget exceeded".into(),
        ));
    }
    let overflow =
        || LabError::DataCorrupt("acknowledged account flows exceed decimal capacity".into());
    let parse = |raw: &str| {
        Decimal::from_str_exact(raw).map_err(|error| {
            LabError::DataCorrupt(format!("invalid acknowledged account flow: {error}"))
        })
    };
    let mut krw_flow = Decimal::ZERO;
    let mut asset_totals = BTreeMap::<String, (Decimal, Decimal)>::new();
    let mut net_total = Decimal::ZERO;
    let mut requests = BTreeSet::new();
    for (request_id, currency, raw_quantity, raw_value) in &rows {
        let quantity = parse(raw_quantity)?;
        let value = parse(raw_value)?;
        if quantity.is_zero() {
            return Err(LabError::DataCorrupt(
                "acknowledged account flow is zero".into(),
            ));
        }
        if currency == ACKNOWLEDGEABLE_CURRENCY {
            krw_flow = krw_flow.checked_add(quantity).ok_or_else(overflow)?;
        } else {
            let entry = asset_totals
                .entry(currency.clone())
                .or_insert((Decimal::ZERO, Decimal::ZERO));
            entry.0 = entry.0.checked_add(quantity).ok_or_else(overflow)?;
            entry.1 = entry.1.checked_add(value).ok_or_else(overflow)?;
        }
        net_total = net_total.checked_add(value).ok_or_else(overflow)?;
        requests.insert(request_id.as_str());
    }
    let asset_flows = asset_totals
        .into_iter()
        .map(|(currency, (quantity, value_krw))| {
            Ok(AccountExternalAssetFlow {
                currency,
                quantity: SignedAmount::new(quantity)?,
                value_krw: SignedAmount::new(value_krw)?,
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    let acknowledgement_count = u32::try_from(requests.len())
        .map_err(|_| LabError::ResourceLimit("acknowledged account flow count overflow".into()))?;
    let evidence = AccountExternalFlowEvidence {
        krw_flow_krw: SignedAmount::new(krw_flow)?,
        asset_flows,
        net_external_flows_krw: SignedAmount::new(net_total)?,
        acknowledgement_count,
    };
    evidence.validate()?;
    Ok(evidence)
}

fn has_active_reservations(
    connection: &Connection,
    account_identity: &str,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_risk_reservations \
             WHERE account_identity=?1 AND state='ACTIVE')",
            [account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

fn emergency_latched(connection: &Connection) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT emergency_latched FROM trading_control_state WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

fn reference_is_verified(reference: Option<&StoredLiveActivationReference>) -> bool {
    reference.is_some_and(|reference| {
        reference.view.valuation_state == AutomationActivationValuationState::Verified
    })
}

/// The account's own position in `currency`: every session's net fills in
/// that asset's KRW market minus its operator release, and each session
/// holding a positive part. A stopped session keeps its claim until released.
pub(super) fn session_positions(
    connection: &Connection,
    account_identity: &str,
    currency: &str,
) -> Result<(Decimal, Vec<(String, Decimal)>), LabError> {
    let rows = connection
        .prepare(
            "SELECT o.session_id,f.side,f.volume FROM automation_fills f \
             JOIN automation_orders o USING(client_identifier) \
             WHERE o.account_identity=?1 AND f.market=?2 \
             UNION ALL SELECT session_id,'RELEASE',quantity FROM automation_position_releases \
             WHERE account_identity=?1 AND market=?2",
        )
        .map_err(sql_error)?
        .query_map(
            params![account_identity, format!("KRW-{currency}")],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let overflow = || LabError::DataCorrupt("session position exceeds decimal capacity".into());
    let mut positions = BTreeMap::<String, Decimal>::new();
    for (session, side, raw_volume) in rows {
        let volume = Decimal::from_str_exact(&raw_volume)
            .map_err(|error| LabError::DataCorrupt(format!("invalid fill volume: {error}")))?;
        let position = positions.entry(session).or_default();
        *position = match side.as_str() {
            "BID" => position.checked_add(volume),
            "ASK" | "RELEASE" => position.checked_sub(volume),
            _ => return Err(LabError::DataCorrupt("unknown persisted fill side".into())),
        }
        .ok_or_else(overflow)?;
    }
    let total = positions
        .values()
        .try_fold(Decimal::ZERO, |total, position| {
            total.checked_add(*position)
        })
        .ok_or_else(overflow)?;
    let holders = positions
        .into_iter()
        .filter(|(_, position)| *position > Decimal::ZERO)
        .collect();
    Ok((total, holders))
}

/// What a release of `session_id` must name as `expected_quantity`: the
/// session's own net fills minus its releases, 0 when it holds none.
pub(super) fn session_releasable_quantity(
    connection: &Connection,
    account_identity: &str,
    market: &MarketId,
    session_id: &str,
) -> Result<Decimal, LabError> {
    let (_, holders) = session_positions(connection, account_identity, market.base.code())?;
    Ok(holders
        .into_iter()
        .find(|(holder, _)| holder == session_id)
        .map_or(Decimal::ZERO, |(_, position)| position))
}

/// The finalized mark that values an acknowledged asset, if a fresh one exists.
fn asset_mark(
    connection: &Connection,
    account_identity: &str,
    currency: &str,
    now: UtcTimestamp,
    max_age_seconds: u32,
) -> Result<Option<CandleObservation>, LabError> {
    let Ok(market) = MarketId::parse_upbit(&format!("KRW-{currency}")) else {
        return Ok(None);
    };
    match latest_account_market_mark_with_time(
        connection,
        account_identity,
        &market,
        now,
        max_age_seconds,
    ) {
        Ok(observation) => Ok(Some(observation)),
        Err(LabError::BlockedEvidence(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Every differing non-KRW currency with its observed-minus-expected total.
fn asset_deltas(
    comparison: &AccountLedgerComparison,
) -> Result<Vec<AutomationAccountAssetDelta>, LabError> {
    comparison
        .differing_currencies()
        .into_iter()
        .filter(|currency| currency != ACKNOWLEDGEABLE_CURRENCY)
        .map(|currency| {
            let delta = SignedAmount::new(comparison.difference(&currency)?)?;
            Ok(AutomationAccountAssetDelta { currency, delta })
        })
        .collect()
}

/// Reasons the current divergence cannot be acknowledged, in a stable order.
fn acknowledgement_block_reasons(
    connection: &Connection,
    account_identity: &str,
    reference: Option<&StoredLiveActivationReference>,
    comparison: &AccountLedgerComparison,
    observed_at: UtcTimestamp,
) -> Result<Vec<String>, LabError> {
    let mut reasons = Vec::new();
    let mut shortfall = false;
    let mut unpriced = false;
    for asset in asset_deltas(comparison)? {
        let (_, observed) = comparison.totals(&asset.currency);
        let (claimed, _) = session_positions(connection, account_identity, &asset.currency)?;
        shortfall |= observed < claimed;
        if let Some(reference) = reference {
            unpriced |= asset_mark(
                connection,
                account_identity,
                &asset.currency,
                observed_at,
                reference.view.reference_max_feed_age_seconds,
            )?
            .is_none();
        }
    }
    if shortfall {
        reasons.push("NON_KRW_POSITION_SHORTFALL".to_owned());
    }
    if unpriced {
        reasons.push("ASSET_MARK_UNAVAILABLE".to_owned());
    }
    if account_has_nonterminal_orders(connection, account_identity)?
        || has_active_reservations(connection, account_identity)?
    {
        reasons.push("OPEN_OR_RESERVED_ORDERS".to_owned());
    }
    if emergency_latched(connection)? {
        reasons.push("EMERGENCY_LATCHED".to_owned());
    }
    if !reference_is_verified(reference) {
        reasons.push("ACTIVATION_REFERENCE_NOT_VERIFIED".to_owned());
    }
    Ok(reasons)
}

/// The latest recorded account read compared once against the ledger, shared
/// by the activation loss guard and the external-flow projection of one view.
pub(super) struct LiveLedgerRead {
    snapshot_sequence: u64,
    observed_at: UtcTimestamp,
    /// `None` when the read cannot be evaluated at all (for example it
    /// predates a durable fill); such a read is not reconciled evidence.
    comparison: Option<AccountLedgerComparison>,
    /// Why the comparison could not be computed, when the cause is neither
    /// missing evidence nor a conflict. The view still renders without it;
    /// only the loss guard of a fresh read returns it, as it did before the
    /// comparison was shared.
    failure: Option<LabError>,
    /// Currencies the read holds (balance plus locked above zero).
    held_currencies: BTreeSet<String>,
}

impl LiveLedgerRead {
    pub(super) fn load(
        connection: &Connection,
        account_identity: &str,
        snapshot_sequence: u64,
        observed_at: UtcTimestamp,
        balances: &[UpbitAccountBalance],
    ) -> Result<Self, LabError> {
        let (comparison, failure) = match compare_account_balance_ledger(
            connection,
            account_identity,
            observed_at,
            balances,
            None,
        ) {
            Ok(comparison) => (Some(comparison), None),
            Err(LabError::BlockedEvidence(_) | LabError::Conflict(_)) => (None, None),
            Err(error @ (LabError::Internal(_) | LabError::StoragePressure(_))) => {
                return Err(error);
            }
            Err(error) => (None, Some(error)),
        };
        let held_currencies = balances
            .iter()
            .filter(|balance| balance_holds_asset(balance))
            .map(|balance| balance.currency.clone())
            .collect();
        Ok(Self {
            snapshot_sequence,
            observed_at,
            comparison,
            failure,
            held_currencies,
        })
    }

    /// Whether the read reconciles with the ledger. A recorded evaluation
    /// failure is returned instead, once.
    pub(super) fn reconciles(&mut self) -> Result<bool, LabError> {
        if let Some(error) = self.failure.take() {
            return Err(error);
        }
        Ok(self
            .comparison
            .as_ref()
            .is_some_and(|comparison| comparison.first_divergence().is_none()))
    }
}

/// Read-side view of acknowledged flows and, while the latest read does not
/// reconcile, its unexplained difference. A read whose ledger cannot be
/// evaluated at all has no computable difference and shows none.
pub(super) fn external_account_flow_projection(
    connection: &Connection,
    account_identity: &str,
    reference: &StoredLiveActivationReference,
    acknowledged: &AcknowledgedAccountFlow,
    latest: Option<&LiveLedgerRead>,
) -> Result<AutomationExternalAccountFlowProjection, LabError> {
    let adjusted_reference_equity_krw = if reference_is_verified(Some(reference)) {
        reference
            .view
            .reference_equity_krw
            .map(|equity| {
                equity
                    .get()
                    .checked_add(acknowledged.reference_adjustment_krw)
                    .ok_or_else(|| {
                        LabError::AccountingInvariant(
                            "adjusted activation reference exceeds Decimal".into(),
                        )
                    })
                    .and_then(SignedAmount::new)
            })
            .transpose()?
    } else {
        None
    };
    let mut unexplained = None;
    if let Some(read) = latest
        && let Some(comparison) = read.comparison.as_ref()
        && comparison.first_divergence().is_some()
    {
        let differing_currencies = comparison.differing_currencies();
        // 0 when only coins differ: the request takes it verbatim.
        let delta_krw = Some(SignedAmount::new(
            comparison.difference(ACKNOWLEDGEABLE_CURRENCY)?,
        )?);
        let blocked_reasons = acknowledgement_block_reasons(
            connection,
            account_identity,
            Some(reference),
            comparison,
            read.observed_at,
        )?;
        unexplained = Some(AutomationUnexplainedAccountFlow {
            snapshot_sequence: read.snapshot_sequence,
            observed_at_utc: read.observed_at,
            differing_currencies,
            delta_krw,
            asset_deltas: asset_deltas(comparison)?,
            acknowledgeable: blocked_reasons.is_empty(),
            blocked_reasons,
            affected_sessions: Some(acknowledgement_session_preview(
                connection,
                account_identity,
                &read.held_currencies,
            )?),
        });
    }
    Ok(AutomationExternalAccountFlowProjection {
        acknowledged_flow_krw: SignedAmount::new(acknowledged.reference_adjustment_krw)?,
        acknowledged_deposits_krw: QuoteAmount::new(acknowledged.deposits_krw)?,
        acknowledged_withdrawals_krw: QuoteAmount::new(acknowledged.withdrawals_krw)?,
        acknowledgement_count: acknowledged.count,
        adjusted_reference_equity_krw,
        unexplained,
        last_auto_acknowledgement: last_auto_acknowledgement(connection, account_identity)?,
    })
}

/// The latest automatic KRW inflow acknowledgement on the account, read from
/// its session event, whose `source` no operator request can set.
fn last_auto_acknowledgement(
    connection: &Connection,
    account_identity: &str,
) -> Result<Option<AutomationAutoAcknowledgedDeposit>, LabError> {
    // The account's acknowledgements, newest read first, on the
    // (account_identity, snapshot_sequence) index; the read's observation
    // time comes from its snapshot row by primary key.
    connection
        .query_row(
            "SELECT a.amount_krw,s.observed_at_utc \
             FROM automation_account_flow_acknowledgements a \
             JOIN automation_account_snapshots s USING(snapshot_sequence) \
             WHERE a.account_identity=?1 AND substr(a.request_id,1,length(?2))=?2 \
             ORDER BY a.snapshot_sequence DESC LIMIT 1",
            params![account_identity, AUTO_REQUEST_ID_PREFIX],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_error)?
        .map(|(amount, observed_at)| {
            Ok(AutomationAutoAcknowledgedDeposit {
                amount_krw: QuoteAmount::new(Decimal::from_str_exact(&amount).map_err(
                    |error| {
                        LabError::DataCorrupt(format!("invalid auto-acknowledged amount: {error}"))
                    },
                )?)?,
                observed_at_utc: UtcTimestamp::parse_rfc3339(&observed_at)?,
            })
        })
        .transpose()
}

/// The sessions an acknowledgement would settle, read from the same selection
/// it settles, with whether the read holds each market's base asset.
fn acknowledgement_session_preview(
    connection: &Connection,
    account_identity: &str,
    held_currencies: &BTreeSet<String>,
) -> Result<Vec<AutomationAccountFlowSessionPreview>, LabError> {
    let mut statement = connection
        .prepare(&format!(
            "SELECT session_id,state,market FROM automation_sessions {ACKNOWLEDGED_SESSIONS_FILTER}"
        ))
        .map_err(sql_error)?;
    let rows = statement
        .query_map([account_identity], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    rows.into_iter()
        .map(|(raw_id, raw_state, raw_market)| {
            let market = MarketId::parse_upbit(&raw_market)?;
            Ok(AutomationAccountFlowSessionPreview {
                session_id: AutomationSessionId::new(raw_id)?,
                state: parse_state(&raw_state)?,
                holds_position: held_currencies.contains(market.base.code()),
            })
        })
        .collect()
}

/// The LIVE sessions on one account an acknowledgement settles.
const ACKNOWLEDGED_SESSIONS_FILTER: &str = "WHERE account_identity=?1 AND mode='LIVE' \
     AND state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION') ORDER BY session_id";

fn balance_holds_asset(balance: &UpbitAccountBalance) -> bool {
    balance.balance > Decimal::ZERO || balance.locked > Decimal::ZERO
}

struct AcknowledgementRequest<'a> {
    request_id: &'a RequestId,
    session_id: &'a AutomationSessionId,
    expected_sequence: u64,
    expected_delta_krw: Decimal,
    /// The named non-KRW differences, by currency.
    expected_asset_deltas: BTreeMap<&'a str, Decimal>,
}

impl Store {
    /// Acknowledge the exact external KRW flow shown by a fresh account read.
    ///
    /// The read is recorded, compared with the activation reference plus fills,
    /// fees and earlier acknowledgements, and accepted only when KRW is the
    /// only differing currency and its non-zero difference equals
    /// `expected_delta_krw`. Fenced sessions settle to PAUSED; nothing resumes.
    /// The acting session is RUNNING, PAUSED or held, or STOPPED while no LIVE
    /// session on the account is any of those; a STOPPED one stays STOPPED.
    ///
    /// # Errors
    /// Rejections are durable and terminal for the request id; a request id
    /// reused with another payload is a conflict. A refusal for one of the
    /// [`RefusalReasonCode`] causes carries that code. Two rejections carry
    /// none, so an absent code means unclassified: the reused request id
    /// (`CONFLICT`), and a read the ledger cannot judge because a recorded
    /// fill, fee or baseline is later than it (`BLOCKED_EVIDENCE`).
    pub fn automation_acknowledge_account_flow_with_policy(
        &mut self,
        write: &AutomationSessionWrite,
        observed_at: UtcTimestamp,
        balances: &[UpbitAccountBalance],
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let (request_id, _) = request_action(write);
        // Refused before anything is recorded under the reserved id.
        if request_id.as_str().starts_with(AUTO_REQUEST_ID_PREFIX) {
            return Err(LabError::InvalidConfig(format!(
                "request_id prefix {AUTO_REQUEST_ID_PREFIX} is reserved for the server's \
                 automatic acknowledgements"
            )));
        }
        let initial = self.automation_begin_request(write, None, observed_at)?;
        match initial.state {
            AutomationRequestReadbackState::Applied => {
                let mut response = initial.response.ok_or_else(|| {
                    LabError::DataCorrupt("applied automation request omitted its response".into())
                })?;
                response.receipt.outcome = AutomationCommandOutcome::Replayed;
                return Ok(response);
            }
            AutomationRequestReadbackState::Rejected => {
                return Err(LabError::replayed_rejection(initial.reason.unwrap_or_else(
                    || "automation command was previously rejected".into(),
                )));
            }
            AutomationRequestReadbackState::Pending
            | AutomationRequestReadbackState::NotRecorded => {}
        }
        let digest = request_digest(write, None)?;
        let result = self.apply_account_flow_acknowledgement(
            write,
            &digest,
            observed_at,
            balances,
            live_execution_policy,
        );
        if let Err(error) = &result
            && is_terminal_automation_rejection(error)
        {
            self.automation_reject_request(request_id, &digest, &error.to_string())?;
        }
        result
    }

    fn apply_account_flow_acknowledgement(
        &mut self,
        write: &AutomationSessionWrite,
        digest: &ContentHash,
        now: UtcTimestamp,
        balances: &[UpbitAccountBalance],
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let AutomationSessionWrite::AcknowledgeAccountFlow {
            request_id,
            session_id,
            expected_sequence,
            expected_delta_krw,
            confirmation,
            expected_asset_deltas,
        } = write
        else {
            return Err(LabError::Internal(
                "account-flow acknowledgement received another command".into(),
            ));
        };
        if confirmation != ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION {
            return Err(
                RefusalReasonCode::ConfirmationRequired.invalid_config(format_args!(
                    "acknowledge_account_flow requires confirmation \
                     {ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION}"
                )),
            );
        }
        let mut named_assets = BTreeMap::new();
        for asset in expected_asset_deltas {
            if asset.currency.is_empty()
                || asset.currency == ACKNOWLEDGEABLE_CURRENCY
                || asset.delta.get().is_zero()
                || named_assets
                    .insert(asset.currency.as_str(), asset.delta.get())
                    .is_some()
            {
                return Err(LabError::InvalidConfig(
                    "expected_asset_deltas names each non-KRW currency once with a non-zero \
                     delta"
                        .into(),
                ));
            }
        }
        let request = AcknowledgementRequest {
            request_id,
            session_id,
            expected_sequence: *expected_sequence,
            expected_delta_krw: expected_delta_krw.get(),
            expected_asset_deltas: named_assets,
        };
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let response = acknowledge_in_transaction(
            &transaction,
            &request,
            digest,
            now,
            balances,
            live_execution_policy,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "admission checks, the bound account read, the durable fact and session settlement commit as one acknowledgement"
)]
fn acknowledge_in_transaction(
    transaction: &Transaction<'_>,
    request: &AcknowledgementRequest<'_>,
    digest: &ContentHash,
    now: UtcTimestamp,
    balances: &[UpbitAccountBalance],
    live_execution_policy: LiveExecutionPolicy,
) -> Result<AutomationSessionCommandResponse, LabError> {
    let session_id = request.session_id;
    let view = load_view_with_policy(transaction, session_id, now, live_execution_policy)?
        .ok_or_else(|| {
            RefusalReasonCode::UnknownSession
                .invalid_config(format_args!("unknown automation session: {session_id}"))
        })?;
    if view.mode != AutomationSessionMode::Live {
        return Err(RefusalReasonCode::NotLiveSession.invalid_config(
            "acknowledge_account_flow applies only to LIVE sessions; a MOCK account has no \
             external cash flow to acknowledge",
        ));
    }
    if !live_execution_policy.is_enabled() {
        return Err(RefusalReasonCode::LiveTradingDisabled.blocked_bare());
    }
    if view.sequence != request.expected_sequence {
        return Err(
            RefusalReasonCode::SessionSequenceConflict.conflict(format_args!(
                "automation session sequence conflict for {session_id}: expected {}, current {}",
                request.expected_sequence, view.sequence
            )),
        );
    }
    if emergency_latched(transaction)? {
        return Err(RefusalReasonCode::EmergencyLatched
            .blocked("clear the emergency latch before acknowledging an account flow"));
    }
    let account_identity = view.account_identity.as_str();
    // A STOPPED session acts only for an account no session could act for
    // otherwise; it stays STOPPED.
    let acting_state_allowed = match view.state {
        AutomationSessionState::Running
        | AutomationSessionState::Paused
        | AutomationSessionState::NeedsReconciliation => true,
        AutomationSessionState::Stopped => !transaction
            .query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM automation_sessions \
                     {ACKNOWLEDGED_SESSIONS_FILTER})"
                ),
                [account_identity],
                |row| row.get::<_, bool>(0),
            )
            .map_err(sql_error)?,
        AutomationSessionState::BlockedApproval | AutomationSessionState::Faulted => false,
    };
    if !acting_state_allowed {
        return Err(
            RefusalReasonCode::SessionStateNotAcknowledgeable.conflict(format_args!(
                "cannot acknowledge an account flow from a {:?} automation session; a STOPPED \
                 one acts only while no LIVE session on the account is running, paused or held",
                view.state
            )),
        );
    }
    if account_has_nonterminal_orders(transaction, account_identity)?
        || has_active_reservations(transaction, account_identity)?
    {
        return Err(RefusalReasonCode::OpenOrReservedOrders.conflict(
            "cannot acknowledge an account flow while the account has open, unresolved or \
             reserved orders",
        ));
    }
    let reference = load_live_activation_reference(transaction, account_identity)?;
    match reference.as_ref() {
        None => {
            return Err(RefusalReasonCode::LiveActivationReferenceMissing
                .blocked("no activation reference to adjust"));
        }
        Some(reference)
            if reference.view.valuation_state != AutomationActivationValuationState::Verified =>
        {
            return Err(RefusalReasonCode::LiveActivationReferenceMarksPending
                .blocked("the activation reference is not VERIFIED"));
        }
        Some(_) => {}
    }

    let read = AccountSnapshotRead {
        account_identity,
        mode: AutomationSessionMode::Live,
        observed_at: now,
        received_at: now,
        balances,
    };
    let recorded = insert_account_snapshot(transaction, &read)?;
    let comparison =
        compare_account_balance_ledger(transaction, account_identity, now, balances, None)?;
    let differing = comparison.differing_currencies();
    if differing.is_empty() {
        return Err(RefusalReasonCode::NoKrwDifference
            .conflict("the fresh account read reconciles; nothing to acknowledge"));
    }
    let assets = asset_deltas(&comparison)?;
    if request.expected_asset_deltas.is_empty() && !assets.is_empty() {
        return Err(
            RefusalReasonCode::NonKrwCurrencyDiffers.conflict(format_args!(
                "name every differing non-KRW currency in expected_asset_deltas; differing \
                 currencies: {}",
                differing.join(",")
            )),
        );
    }
    let computed = comparison.difference(ACKNOWLEDGEABLE_CURRENCY)?;
    if computed != request.expected_delta_krw {
        return Err(
            RefusalReasonCode::AccountFlowDeltaMismatch.conflict(format_args!(
                "expected_delta_krw {} does not equal the computed unexplained KRW difference \
                 {computed}",
                request.expected_delta_krw
            )),
        );
    }
    let observed_assets = assets
        .iter()
        .map(|asset| (asset.currency.as_str(), asset.delta.get()))
        .collect::<BTreeMap<_, _>>();
    if observed_assets != request.expected_asset_deltas {
        return Err(
            RefusalReasonCode::AccountFlowDeltaMismatch.conflict(format_args!(
                "expected_asset_deltas {:?} do not equal the computed unexplained differences \
                 {observed_assets:?}",
                request.expected_asset_deltas
            )),
        );
    }
    let max_mark_age = reference
        .as_ref()
        .map_or(0, |reference| reference.view.reference_max_feed_age_seconds);
    let mut asset_flows = Vec::with_capacity(assets.len());
    let mut marks = Vec::with_capacity(assets.len());
    for asset in &assets {
        // The exchange must still cover every session's ledger position: the
        // difference is the user's own, never a session's.
        let (_, observed) = comparison.totals(&asset.currency);
        let (claimed, holders) = session_positions(transaction, account_identity, &asset.currency)?;
        if observed < claimed {
            let sessions = holders
                .iter()
                .map(|(session, position)| format!("{session}={position}"))
                .collect::<Vec<_>>()
                .join(",");
            return Err(
                RefusalReasonCode::NonKrwPositionShortfall.conflict(format_args!(
                    "the exchange holds {observed} {currency}, {shortfall} less than the \
                     sessions' ledger positions {claimed} ({sessions}); stop those sessions' \
                     positions before acknowledging",
                    currency = asset.currency,
                    shortfall = claimed - observed,
                )),
            );
        }
        let mark = asset_mark(
            transaction,
            account_identity,
            &asset.currency,
            now,
            max_mark_age,
        )?
        .ok_or_else(|| {
            RefusalReasonCode::AssetMarkUnavailable.blocked(format_args!(
                "no fresh finalized KRW-{} mark values the acknowledged quantity",
                asset.currency
            ))
        })?;
        let mark_price = mark.candle.close;
        let value = asset
            .delta
            .get()
            .checked_mul(mark_price.get())
            .ok_or_else(|| {
                LabError::AccountingInvariant("acknowledged asset value exceeds Decimal".into())
            })?;
        asset_flows.push(AutomationAcknowledgedAssetFlow {
            currency: asset.currency.clone(),
            quantity: asset.delta,
            mark_price_krw: mark_price,
            value_krw: SignedAmount::new(value)?,
        });
        marks.push(mark.id);
    }

    let next_sequence = view
        .sequence
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("automation session sequence exhausted".into()))?;
    let updated = transaction
        .execute(
            "UPDATE automation_sessions SET sequence=?1,updated_at_utc=?2 \
             WHERE session_id=?3 AND sequence=?4",
            params![
                to_sql_u64(next_sequence)?,
                now.to_rfc3339(),
                session_id.as_str(),
                to_sql_u64(view.sequence)?,
            ],
        )
        .map_err(sql_error)?;
    if updated != 1 {
        return Err(RefusalReasonCode::SessionChanged
            .conflict("automation session changed during account-flow acknowledgement"));
    }
    let (mut acknowledgement, affected) = record_acknowledgement(
        transaction,
        &AcknowledgementFacts {
            request_id: request.request_id,
            session_id,
            account_identity,
            amount_krw: computed,
            asset_flows,
            mark_ids: &marks,
            snapshot_sequence: recorded.sequence,
            observed_at: now,
            source: AcknowledgementSource::Operator,
        },
        now,
    )?;
    // Settlement moves sessions fenced for the account flow to PAUSED.
    match settle_account_snapshot(transaction, &read, &recorded, live_execution_policy, false)? {
        AccountSnapshotSettlement::Settled => {}
        AccountSnapshotSettlement::FlowFenced(reason)
        | AccountSnapshotSettlement::DivergedWithoutActiveSession(reason) => {
            return Err(LabError::Internal(format!(
                "acknowledged account read did not reconcile: {reason}"
            )));
        }
    }
    acknowledgement.affected_sessions = affected_session_outcomes(transaction, affected, balances)?;
    let refreshed = load_view_with_policy(transaction, session_id, now, live_execution_policy)?
        .ok_or_else(|| {
            LabError::DataCorrupt("automation session disappeared after acknowledgement".into())
        })?;
    let action = backcraft_contracts::AutomationAction::AcknowledgeAccountFlow;
    let response = AutomationSessionCommandResponse {
        receipt: AutomationSessionReceipt {
            request_id: request.request_id.clone(),
            action,
            outcome: AutomationCommandOutcome::Applied,
            sequence: refreshed.sequence,
            observed_at_utc: now,
            reason: Some(
                if refreshed.state == AutomationSessionState::Stopped {
                    "external account flow acknowledged through a STOPPED session; no LIVE \
                     session on the account was active and none changed state"
                } else {
                    "external account flow acknowledged; running and fenced LIVE sessions on the \
                     account are PAUSED and need an explicit resume"
                }
                .into(),
            ),
        },
        session: refreshed,
        order: None,
        baseline: None,
        stop_report: None,
        account_flow_acknowledgement: Some(acknowledgement),
    };
    insert_request(
        transaction,
        request.request_id,
        session_id,
        action,
        digest,
        &response,
        now,
    )?;
    Ok(response)
}

/// Who acknowledged an external flow, and so what it does to the sessions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AcknowledgementSource {
    /// An explicit operator request: every RUNNING LIVE session on the
    /// account is PAUSED and needs an explicit resume.
    Operator,
    /// The server, for a compared read that differs only by a KRW inflow:
    /// no session changes state.
    SystemKrwInflow,
}

/// The actor recorded on an automatic KRW inflow acknowledgement: the prefix
/// of its request id and the `source` of its session events.
pub(super) const SYSTEM_AUTO_KRW_INFLOW: &str = "SYSTEM_AUTO_KRW_INFLOW";

/// The request-id prefix reserved for automatic acknowledgements; an operator
/// or agent acknowledgement naming it is refused.
const AUTO_REQUEST_ID_PREFIX: &str = "SYSTEM_AUTO_KRW_INFLOW-";

/// One acknowledgement's durable facts, bound to the account read it explains.
struct AcknowledgementFacts<'a> {
    request_id: &'a RequestId,
    /// The operator's acting session (its sequence already advanced), or for
    /// an automatic acknowledgement the first LIVE session on the account.
    session_id: &'a AutomationSessionId,
    account_identity: &'a str,
    amount_krw: Decimal,
    asset_flows: Vec<AutomationAcknowledgedAssetFlow>,
    mark_ids: &'a [backcraft_contracts::ObservationId],
    snapshot_sequence: u64,
    observed_at: UtcTimestamp,
    source: AcknowledgementSource,
}

/// The shared acknowledgement core: the append-only acknowledgement rows,
/// the event and sequence advance on every LIVE session of the account, and,
/// for an operator acknowledgement only, the pause of its RUNNING sessions.
/// Settling the read against the ledger is the caller's.
fn record_acknowledgement(
    transaction: &Transaction<'_>,
    facts: &AcknowledgementFacts<'_>,
    now: UtcTimestamp,
) -> Result<
    (
        AutomationAccountFlowAcknowledgementView,
        Vec<AcknowledgedSession>,
    ),
    LabError,
> {
    let account_identity = facts.account_identity;
    let control_sequence: i64 = transaction
        .query_row(
            "SELECT sequence FROM trading_control_state WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if !facts.amount_krw.is_zero() {
        transaction
            .execute(
                "INSERT INTO automation_account_flow_acknowledgements(\
                     request_id,account_identity,session_id,currency,amount_krw,\
                     snapshot_sequence,control_sequence,acknowledged_at_utc\
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    facts.request_id.as_str(),
                    account_identity,
                    facts.session_id.as_str(),
                    ACKNOWLEDGEABLE_CURRENCY,
                    facts.amount_krw.to_string(),
                    to_sql_u64(facts.snapshot_sequence)?,
                    control_sequence,
                    now.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
    }
    for (flow, mark_id) in facts.asset_flows.iter().zip(facts.mark_ids) {
        transaction
            .execute(
                "INSERT INTO automation_account_asset_flow_acknowledgements(\
                     request_id,currency,account_identity,session_id,quantity,mark_price_krw,\
                     mark_observation_id,value_krw,snapshot_sequence,control_sequence,\
                     acknowledged_at_utc\
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                params![
                    facts.request_id.as_str(),
                    flow.currency,
                    account_identity,
                    facts.session_id.as_str(),
                    flow.quantity.get().to_string(),
                    flow.mark_price_krw.get().to_string(),
                    mark_id.as_str(),
                    flow.value_krw.get().to_string(),
                    to_sql_u64(facts.snapshot_sequence)?,
                    control_sequence,
                    now.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
    }
    let affected = record_acknowledgement_on_sessions(transaction, facts, now)?;
    if facts.source == AcknowledgementSource::Operator {
        // No session trades the explained cash without an explicit resume,
        // even when no account read had fenced it yet. Sessions in
        // NEEDS_RECONCILIATION keep that state and reason.
        pause_running_live_sessions(transaction, account_identity, facts.request_id, now)?;
    }
    let acknowledgement = AutomationAccountFlowAcknowledgementView {
        request_id: facts.request_id.clone(),
        account_identity: account_identity.to_owned(),
        session_id: facts.session_id.clone(),
        currency: ACKNOWLEDGEABLE_CURRENCY.to_owned(),
        amount_krw: SignedAmount::new(facts.amount_krw)?,
        snapshot_sequence: facts.snapshot_sequence,
        control_sequence: from_sql_u64(control_sequence)?,
        acknowledged_at_utc: now,
        asset_flows: facts.asset_flows.clone(),
        affected_sessions: Vec::new(),
    };
    Ok((acknowledgement, affected))
}

/// Acknowledge, inside the read's own transaction, a compared LIVE read that
/// differs from the ledger only by a KRW inflow, under every precondition of
/// an operator acknowledgement. Reads only until it decides; `false` writes
/// nothing and leaves the fence to the caller.
///
/// Refused (fenced as before): any non-KRW difference, a KRW outflow, any
/// locked amount (a pending withdrawal or an order placed outside the app),
/// any open, unresolved or reserved order, the emergency latch, a missing or
/// unverified activation reference, a RUNNING, PAUSED or held LIVE session on
/// the account with a recovery reason other than the account flow, or no LIVE
/// session to record it on.
pub(super) fn auto_acknowledge_krw_inflow(
    transaction: &Transaction<'_>,
    read: &AccountSnapshotRead<'_>,
    snapshot_sequence: u64,
) -> Result<bool, LabError> {
    let account_identity = read.account_identity;
    if read
        .balances
        .iter()
        .any(|balance| !balance.locked.is_zero())
    {
        return Ok(false);
    }
    let comparison = compare_account_balance_ledger(
        transaction,
        account_identity,
        read.observed_at,
        read.balances,
        None,
    )?;
    let inflow = comparison.difference(ACKNOWLEDGEABLE_CURRENCY)?;
    if comparison.differing_currencies() != [ACKNOWLEDGEABLE_CURRENCY] || inflow <= Decimal::ZERO {
        return Ok(false);
    }
    let reference = load_live_activation_reference(transaction, account_identity)?;
    if !acknowledgement_block_reasons(
        transaction,
        account_identity,
        reference.as_ref(),
        &comparison,
        read.observed_at,
    )?
    .is_empty()
    {
        return Ok(false);
    }
    let sessions = transaction
        .prepare(&format!(
            "SELECT session_id,state,recovery_reason FROM automation_sessions \
             {ACKNOWLEDGED_SESSIONS_FILTER}"
        ))
        .map_err(sql_error)?
        .query_map([account_identity], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    // A session held or paused for another reason (for example an order
    // readback) may stand on a ledger that misses an own effect.
    if sessions.iter().any(|(_, _, reason)| {
        reason
            .as_deref()
            .is_some_and(|reason| reason != ACCOUNT_FLOW_RECONCILIATION_REASON)
    }) {
        return Ok(false);
    }
    // The deposit funds no session beyond its allocation: a LIVE session with
    // no allocation bound never buys (`CAPITAL_ALLOCATION_REQUIRED`), a bound
    // one's buys are capped by its allocation, and its sizing base follows it.
    let Some((attributed, _, _)) = sessions.into_iter().next() else {
        return Ok(false);
    };
    let request_id = RequestId::new(format!("{AUTO_REQUEST_ID_PREFIX}{snapshot_sequence}"))?;
    // Never trade the fence for a SQL error that would block every later read:
    // an acknowledgement already holding this id or read fences instead.
    let taken: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_account_flow_acknowledgements \
             WHERE request_id=?1 OR snapshot_sequence=?2)",
            params![request_id.as_str(), to_sql_u64(snapshot_sequence)?],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if taken {
        return Ok(false);
    }
    record_acknowledgement(
        transaction,
        &AcknowledgementFacts {
            request_id: &request_id,
            session_id: &AutomationSessionId::new(attributed)?,
            account_identity,
            amount_krw: inflow,
            asset_flows: Vec::new(),
            mark_ids: &[],
            snapshot_sequence,
            observed_at: read.observed_at,
            source: AcknowledgementSource::SystemKrwInflow,
        },
        read.received_at,
    )?;
    Ok(true)
}

/// A LIVE session that received the acknowledgement, with its state before
/// settlement.
struct AcknowledgedSession {
    session_id: AutomationSessionId,
    previous_state: AutomationSessionState,
    market: MarketId,
}

/// Records the acknowledgement on every RUNNING, PAUSED or held LIVE session of
/// the account, and on the acting session (a STOPPED one when none of those
/// exists), and advances each sequence, so a command prepared before the
/// acknowledgement conflicts instead of acting on the settled session.
fn record_acknowledgement_on_sessions(
    transaction: &Transaction<'_>,
    facts: &AcknowledgementFacts<'_>,
    now: UtcTimestamp,
) -> Result<Vec<AcknowledgedSession>, LabError> {
    let account_identity = facts.account_identity;
    let rows = {
        // UNION drops the acting row when the filter already selected it; the
        // trailing ORDER BY of the filter orders the whole union.
        let mut statement = transaction
            .prepare(&format!(
                "SELECT session_id,state,sequence,market FROM automation_sessions \
                 WHERE session_id=?2 UNION \
                 SELECT session_id,state,sequence,market FROM automation_sessions \
                 {ACKNOWLEDGED_SESSIONS_FILTER}"
            ))
            .map_err(sql_error)?;
        statement
            .query_map(
                params![account_identity, facts.session_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
    };
    let mut sessions = Vec::with_capacity(rows.len());
    for (raw_id, raw_state, raw_sequence, raw_market) in rows {
        let affected_id = AutomationSessionId::new(raw_id)?;
        // An operator's acting session already advanced with its own check.
        if facts.source != AcknowledgementSource::Operator || &affected_id != facts.session_id {
            let sequence = from_sql_u64(raw_sequence)?;
            let next_sequence = sequence.checked_add(1).ok_or_else(|| {
                LabError::ResourceLimit("automation sequence exhausted by acknowledgement".into())
            })?;
            let changed = transaction
                .execute(
                    "UPDATE automation_sessions SET sequence=?1,updated_at_utc=?2 \
                     WHERE session_id=?3 AND sequence=?4",
                    params![
                        to_sql_u64(next_sequence)?,
                        now.to_rfc3339(),
                        affected_id.as_str(),
                        to_sql_u64(sequence)?,
                    ],
                )
                .map_err(sql_error)?;
            if changed != 1 {
                return Err(RefusalReasonCode::SessionChanged
                    .conflict("automation session changed while recording an acknowledged flow"));
            }
        }
        let mut detail = serde_json::json!({
            "reason": ACKNOWLEDGED_EVENT_REASON,
            "request_id": facts.request_id.as_str(),
            "acknowledging_session_id": facts.session_id.as_str(),
            "currency": ACKNOWLEDGEABLE_CURRENCY,
            "amount_krw": facts.amount_krw.to_string(),
            "snapshot_sequence": facts.snapshot_sequence,
        });
        if !facts.asset_flows.is_empty() {
            detail["asset_flows"] = serde_json::to_value(&facts.asset_flows)?;
        }
        if facts.source == AcknowledgementSource::SystemKrwInflow {
            detail["source"] = SYSTEM_AUTO_KRW_INFLOW.into();
            detail["observed_at_utc"] = facts.observed_at.to_rfc3339().into();
        }
        insert_event(
            transaction,
            &affected_id,
            next_event_sequence(transaction, &affected_id)?,
            AutomationEventKind::BaselineRecorded,
            now,
            detail,
        )?;
        sessions.push(AcknowledgedSession {
            session_id: affected_id,
            previous_state: parse_state(&raw_state)?,
            market: MarketId::parse_upbit(&raw_market)?,
        });
    }
    Ok(sessions)
}

/// The settled state of each acknowledged session and whether the acknowledged
/// account read holds its market's base asset.
fn affected_session_outcomes(
    transaction: &Transaction<'_>,
    sessions: Vec<AcknowledgedSession>,
    balances: &[UpbitAccountBalance],
) -> Result<Vec<AutomationAccountFlowAffectedSession>, LabError> {
    sessions
        .into_iter()
        .map(|session| {
            let state: String = transaction
                .query_row(
                    "SELECT state FROM automation_sessions WHERE session_id=?1",
                    [session.session_id.as_str()],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            let base = session.market.base.code();
            let holds_position = balances
                .iter()
                .any(|balance| balance.currency == base && balance_holds_asset(balance));
            Ok(AutomationAccountFlowAffectedSession {
                session_id: session.session_id,
                previous_state: session.previous_state,
                state: parse_state(&state)?,
                holds_position,
            })
        })
        .collect()
}

fn pause_running_live_sessions(
    transaction: &Transaction<'_>,
    account_identity: &str,
    request_id: &RequestId,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let running = {
        let mut statement = transaction
            .prepare(
                "SELECT session_id,sequence FROM automation_sessions \
                 WHERE account_identity=?1 AND mode='LIVE' AND state='RUNNING' \
                 ORDER BY session_id",
            )
            .map_err(sql_error)?;
        statement
            .query_map([account_identity], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
    };
    for (raw_id, raw_sequence) in running {
        let session_id = AutomationSessionId::new(raw_id)?;
        let sequence = from_sql_u64(raw_sequence)?;
        let next_sequence = sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation sequence exhausted by acknowledgement".into())
        })?;
        let changed = transaction
            .execute(
                "UPDATE automation_sessions SET state='PAUSED',sequence=?1,updated_at_utc=?2 \
                 WHERE session_id=?3 AND state='RUNNING' AND sequence=?4",
                params![
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    to_sql_u64(sequence)?,
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(RefusalReasonCode::SessionChanged
                .conflict("automation session changed while pausing for an acknowledged flow"));
        }
        reject_reserved_orders_for_session(
            transaction,
            &session_id,
            "SESSION_PAUSED_BEFORE_SEND",
            now,
        )?;
        insert_event(
            transaction,
            &session_id,
            next_event_sequence(transaction, &session_id)?,
            AutomationEventKind::Paused,
            now,
            serde_json::json!({
                "reason": PAUSED_EVENT_REASON,
                "request_id": request_id.as_str(),
            }),
        )?;
    }
    Ok(())
}

/// Event reason on a session whose remaining position the operator released.
const RELEASED_EVENT_REASON: &str = "OPERATOR_POSITION_RELEASE";

impl Store {
    /// Release a STOPPED LIVE session's whole remaining position claim, for
    /// coins the owner sold or moved outside the app. One append-only record;
    /// nothing is sold and no fill or price is recorded. The session's
    /// position becomes its net fills minus the released quantity, so the
    /// coins left on the exchange become the user's own once an account-flow
    /// acknowledgement explains the difference. The same request id replays.
    ///
    /// # Errors
    /// Refusals carry their [`RefusalReasonCode`]: unknown or non-LIVE
    /// session, a session not STOPPED, the emergency latch, unresolved own
    /// orders on the account, no position, or `expected_quantity` not the
    /// remaining position. A request id reused differently is a plain
    /// conflict; SQLite and decoding failures.
    pub fn automation_release_session_position(
        &mut self,
        request: &AutomationPositionReleaseRequest,
        approval_evidence: &str,
        now: UtcTimestamp,
    ) -> Result<AutomationPositionRelease, LabError> {
        let reason = request.reason.trim();
        if reason.is_empty() || reason.chars().count() > 512 {
            return Err(LabError::InvalidConfig(
                "a position release requires a stated reason of 1..=512 characters".into(),
            ));
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        if let Some(stored) = read_position_release(&transaction, request.request_id.as_str())? {
            if stored.session_id != request.session_id
                || stored.quantity != request.expected_quantity
                || stored.reason != reason
            {
                return Err(LabError::Conflict(
                    "position release request_id was already used for a different command".into(),
                ));
            }
            return Ok(stored);
        }
        let session_id = &request.session_id;
        let (account_identity, market) = releasable_session(&transaction, session_id)?;
        let (_, holders) = session_positions(&transaction, &account_identity, market.base.code())?;
        let remaining = holders
            .into_iter()
            .find(|(holder, _)| holder == session_id.as_str())
            .map(|(_, position)| position)
            .ok_or_else(|| {
                RefusalReasonCode::NoPositionToRelease
                    .conflict(format_args!("session {session_id} holds no position"))
            })?;
        if remaining != request.expected_quantity.get() {
            return Err(
                RefusalReasonCode::PositionReleaseQuantityMismatch.conflict(format_args!(
                    "expected_quantity {} is not the session's remaining position {remaining}",
                    request.expected_quantity.get()
                )),
            );
        }
        // The market-wide fold must still hold what is released: another
        // session may already have sold coins this session's fills bought.
        let attributed =
            super::account_market_strategy_quantity(&transaction, &account_identity, &market)?;
        if remaining > attributed {
            return Err(
                RefusalReasonCode::ReleaseExceedsAccountPosition.conflict(format_args!(
                    "releasing {remaining} would exceed the {attributed} the account's \
                     {} books still attribute to sessions",
                    market.code()
                )),
            );
        }
        transaction
            .execute(
                "INSERT INTO automation_position_releases(request_id,session_id,account_identity,\
                 market,quantity,reason,approval_evidence,released_at_utc) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    request.request_id.as_str(),
                    session_id.as_str(),
                    account_identity,
                    market.code(),
                    remaining.to_string(),
                    reason,
                    approval_evidence,
                    now.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        insert_event(
            &transaction,
            session_id,
            next_event_sequence(&transaction, session_id)?,
            AutomationEventKind::BaselineRecorded,
            now,
            serde_json::json!({
                "reason": RELEASED_EVENT_REASON,
                "request_id": request.request_id.as_str(),
                "released_quantity": remaining.to_string(),
                "note": backcraft_contracts::POSITION_RELEASE_NOTE,
            }),
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(AutomationPositionRelease {
            request_id: request.request_id.clone(),
            session_id: session_id.clone(),
            market,
            quantity: request.expected_quantity,
            reason: reason.to_owned(),
            approval_evidence: approval_evidence.to_owned(),
            released_at_utc: now,
            note: backcraft_contracts::POSITION_RELEASE_NOTE.to_owned(),
            replayed: false,
        })
    }
}

/// The account and market of a session whose position may be released: a
/// STOPPED LIVE session, no emergency latch, no unresolved own order.
fn releasable_session(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<(String, MarketId), LabError> {
    let (mode, state, account_identity, market): (String, String, String, String) = connection
        .query_row(
            "SELECT mode,state,account_identity,market FROM automation_sessions \
             WHERE session_id=?1",
            [session_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(sql_error)?
        .ok_or_else(|| {
            RefusalReasonCode::UnknownSession
                .invalid_config(format_args!("unknown automation session: {session_id}"))
        })?;
    if mode != "LIVE" {
        return Err(RefusalReasonCode::NotLiveSession
            .invalid_config("a position release applies only to LIVE sessions"));
    }
    if parse_state(&state)? != AutomationSessionState::Stopped {
        return Err(RefusalReasonCode::SessionNotStopped
            .conflict("stop the session before releasing its position"));
    }
    if emergency_latched(connection)? {
        return Err(RefusalReasonCode::EmergencyLatched
            .blocked("clear the emergency latch before releasing a position"));
    }
    if account_has_nonterminal_orders(connection, &account_identity)?
        || has_active_reservations(connection, &account_identity)?
    {
        return Err(RefusalReasonCode::OpenOrReservedOrders.conflict(
            "cannot release a position while the account has open, unresolved or reserved orders",
        ));
    }
    Ok((account_identity, MarketId::parse_upbit(&market)?))
}

fn read_position_release(
    connection: &Connection,
    request_id: &str,
) -> Result<Option<AutomationPositionRelease>, LabError> {
    let row = connection
        .query_row(
            "SELECT session_id,market,quantity,reason,approval_evidence,released_at_utc \
             FROM automation_position_releases WHERE request_id=?1",
            [request_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    row.map(|(session, market, quantity, reason, evidence, at)| {
        Ok(AutomationPositionRelease {
            request_id: RequestId::new(request_id)?,
            session_id: AutomationSessionId::new(session)?,
            market: MarketId::parse_upbit(&market)?,
            quantity: AssetQuantity::new(Decimal::from_str_exact(&quantity).map_err(|error| {
                LabError::DataCorrupt(format!("invalid released quantity: {error}"))
            })?)?,
            reason,
            approval_evidence: evidence,
            released_at_utc: UtcTimestamp::parse_rfc3339(&at)?,
            note: backcraft_contracts::POSITION_RELEASE_NOTE.to_owned(),
            replayed: true,
        })
    })
    .transpose()
}
