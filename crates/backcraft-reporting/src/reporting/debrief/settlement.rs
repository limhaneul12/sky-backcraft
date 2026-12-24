//! Account-level composite KST daily settlement inputs, projection, external flows and valuation delta.

use super::receipts::match_composite_alexandria_receipt;
use super::session_metrics::derive_session_accounting_metrics;
use super::session_slice::{project_bounded_session_slice, project_snapshot_session_slice};
use super::validation::validate_debrief_equity_pair;
use super::{BoundedDailyDebriefSource, classify_completeness, push_reason};
use crate::reporting::metrics::{kst_day_utc_bounds, utc_to_kst_date_string};
use backcraft_contracts::{
    AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION, AccountExternalFlowEvidence,
    AlexandriaDebriefReceipt, AlexandriaSessionDigest, AutomationAccountDailySettlement,
    AutomationDailyDebriefUnavailableReason as Unavailable, AutomationReviewSnapshot,
    AutomationSessionDailySettlementItem, AutomationSessionId, AutomationSessionMode, ContentHash,
    DebriefEquityObservation, DebriefSourceDigestVersion, LabError, QuoteAmount, SignedAmount,
    UtcTimestamp, alexandria_daily_debrief_logical_key,
};
use rust_decimal::Decimal;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// One session's persisted evidence for account-level KST daily settlement.
#[derive(Debug, Clone, Copy)]
pub enum AccountDailySettlementSessionInput<'a> {
    Full(&'a AutomationReviewSnapshot),
    Bounded(&'a BoundedDailyDebriefSource),
}

impl AccountDailySettlementSessionInput<'_> {
    fn session_id(&self) -> &AutomationSessionId {
        match self {
            Self::Full(snapshot) => &snapshot.session.session_id,
            Self::Bounded(bounded) => &bounded.session_id,
        }
    }

    fn mode(&self) -> AutomationSessionMode {
        match self {
            Self::Full(snapshot) => snapshot.session.mode,
            Self::Bounded(bounded) => bounded.mode,
        }
    }
}

/// Owned per-session daily evidence loaded from storage before pure reporting projection.
#[derive(Debug, Clone)]
pub enum OwnedDailySettlementSession {
    Full(Box<AutomationReviewSnapshot>),
    Bounded(Box<BoundedDailyDebriefSource>),
}

impl OwnedDailySettlementSession {
    #[must_use]
    pub fn as_input(&self) -> AccountDailySettlementSessionInput<'_> {
        match self {
            Self::Full(snapshot) => AccountDailySettlementSessionInput::Full(snapshot),
            Self::Bounded(bounded) => AccountDailySettlementSessionInput::Bounded(bounded),
        }
    }
}

/// Owned account-level daily settlement inputs loaded on the storage owner thread and
/// projected purely on the bounded review worker.
#[derive(Debug, Clone)]
pub struct OwnedAccountDailySettlementInputs {
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub kst_date: String,
    pub observed_at_utc: UtcTimestamp,
    pub opening_equity: Option<DebriefEquityObservation>,
    pub observed_equity: Option<DebriefEquityObservation>,
    pub external_flows: Option<AccountExternalFlowEvidence>,
    pub sessions: Vec<OwnedDailySettlementSession>,
    pub day_receipt: Option<AlexandriaDebriefReceipt>,
    pub has_persisted_account_activity: bool,
}

impl OwnedAccountDailySettlementInputs {
    /// Project these loaded inputs into an [`AutomationAccountDailySettlement`].
    ///
    /// When `override_receipt` is `Some(receipt)`, evaluates receipt matching against that
    /// candidate instead of `self.day_receipt`.
    ///
    /// # Errors
    /// Propagates validation and exact-decimal accounting errors from [`project_account_daily_settlement`].
    pub fn project(
        &self,
        override_receipt: Option<Option<&AlexandriaDebriefReceipt>>,
    ) -> Result<AutomationAccountDailySettlement, LabError> {
        let session_refs = self
            .sessions
            .iter()
            .map(OwnedDailySettlementSession::as_input)
            .collect::<Vec<_>>();
        let receipt = match override_receipt {
            Some(candidate) => candidate,
            None => self.day_receipt.as_ref(),
        };
        project_account_daily_settlement(&AccountDailySettlementInput {
            account_identity: &self.account_identity,
            mode: self.mode,
            kst_date: &self.kst_date,
            observed_at_utc: self.observed_at_utc,
            opening_equity: self.opening_equity.as_ref(),
            observed_equity: self.observed_equity.as_ref(),
            external_flows: self.external_flows.as_ref(),
            sessions: &session_refs,
            alexandria_receipt: receipt,
        })
    }
}

/// Persisted inputs for building one account-level composite KST daily settlement.
#[derive(Debug, Clone, Copy)]
pub struct AccountDailySettlementInput<'a> {
    pub account_identity: &'a str,
    pub mode: AutomationSessionMode,
    pub kst_date: &'a str,
    pub observed_at_utc: UtcTimestamp,
    pub opening_equity: Option<&'a DebriefEquityObservation>,
    pub observed_equity: Option<&'a DebriefEquityObservation>,
    pub external_flows: Option<&'a AccountExternalFlowEvidence>,
    pub sessions: &'a [AccountDailySettlementSessionInput<'a>],
    pub alexandria_receipt: Option<&'a AlexandriaDebriefReceipt>,
}

#[derive(Serialize)]
struct AccountDailySettlementSourceProjection<'a> {
    schema_version: &'static str,
    source_digest_version: DebriefSourceDigestVersion,
    mode: AutomationSessionMode,
    account_identity: &'a str,
    kst_date: &'a str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    opening_equity: Option<&'a DebriefEquityObservation>,
    observed_equity: Option<&'a DebriefEquityObservation>,
    external_flows: Option<&'a AccountExternalFlowEvidence>,
    session_digests: &'a [AlexandriaSessionDigest],
}

/// Build an account-level composite KST `[00:00, next 00:00)` daily settlement across all
/// sessions of `(account_identity, mode)` with independent 4-way equity decomposition and
/// composite Alexandria receipt binding.
///
/// # Errors
/// Rejects malformed identity/date, duplicate or wrong-mode sessions, invalid external flows,
/// invalid receipt metadata, or exact decimal overflow.
#[expect(
    clippy::too_many_lines,
    reason = "binds KST boundary equity, every session slice, independent 4-way decomposition, and composite receipt verification atomically"
)]
pub fn project_account_daily_settlement(
    input: &AccountDailySettlementInput<'_>,
) -> Result<AutomationAccountDailySettlement, LabError> {
    let current_kst_date = utc_to_kst_date_string(input.observed_at_utc)?;
    let (kst_day_start_utc, kst_day_end_utc) = kst_day_utc_bounds(input.kst_date)?;
    let logical_key = alexandria_daily_debrief_logical_key(input.account_identity, input.kst_date)?;
    let historical_day = input.kst_date != current_kst_date;

    let (opening_valid, current_valid, mut unavailable_reasons) = validate_debrief_equity_pair(
        input.account_identity,
        input.mode,
        kst_day_start_utc,
        kst_day_end_utc,
        input.observed_at_utc,
        historical_day,
        input.opening_equity,
        input.observed_equity,
    );

    let mut ordered_sessions = input.sessions.to_vec();
    ordered_sessions
        .sort_by(|left, right| left.session_id().as_str().cmp(right.session_id().as_str()));
    for pair in ordered_sessions.windows(2) {
        if pair[0].session_id() == pair[1].session_id() {
            return Err(LabError::InvalidConfig(
                "duplicate session_id in account daily settlement input".into(),
            ));
        }
    }
    for session in &ordered_sessions {
        if session.mode() != input.mode {
            return Err(LabError::InvalidConfig(
                "account daily settlement session mode does not match account mode".into(),
            ));
        }
    }

    let mut items = Vec::with_capacity(ordered_sessions.len());
    let mut session_digests = Vec::with_capacity(ordered_sessions.len());
    let mut legacy_session_digests = Vec::with_capacity(ordered_sessions.len());
    let mut any_legacy_diff = false;
    let mut executed_fill_count = 0_u64;
    let mut late_received_fill_count = 0_u64;
    let mut latest_late_fill_recorded_at_utc: Option<UtcTimestamp> = None;
    let mut observed_until_utc = opening_valid
        .into_iter()
        .chain(current_valid)
        .map(|obs| obs.observed_at_utc)
        .filter(|time| *time <= input.observed_at_utc)
        .max();
    let mut has_daily_evidence = opening_valid.is_some() || current_valid.is_some();
    let mut all_sessions_boundary_exact = true;

    for session in ordered_sessions {
        let (projected, market, bounded_fallback_used, session_id) = match session {
            AccountDailySettlementSessionInput::Full(snapshot) => (
                project_snapshot_session_slice(
                    snapshot,
                    input.account_identity,
                    input.kst_date,
                    kst_day_start_utc,
                    kst_day_end_utc,
                    input.observed_at_utc,
                    historical_day,
                    input.opening_equity,
                    input.observed_equity,
                    opening_valid,
                    current_valid,
                )?,
                snapshot.session.market.clone(),
                false,
                snapshot.session.session_id.clone(),
            ),
            AccountDailySettlementSessionInput::Bounded(bounded) => (
                project_bounded_session_slice(
                    bounded,
                    input.account_identity,
                    input.kst_date,
                    kst_day_start_utc,
                    kst_day_end_utc,
                    input.observed_at_utc,
                    input.opening_equity,
                    input.observed_equity,
                    opening_valid,
                    current_valid,
                )?,
                bounded.market.clone(),
                true,
                bounded.session_id.clone(),
            ),
        };

        let metrics = derive_session_accounting_metrics(projected.accounting)?;
        for reason in &metrics.unavailable_reasons {
            push_reason(&mut unavailable_reasons, *reason);
        }
        all_sessions_boundary_exact &= !matches!(
            projected.accounting.unavailable_reason,
            Some("UNRECONCILED_ORDER_OR_FILL_COVERAGE" | "FILL_RECEIPT_ORDER_UNCERTAIN")
        ) && !projected.accounting.fill_at_start_boundary;
        executed_fill_count = executed_fill_count
            .checked_add(projected.executed_fill_count)
            .ok_or_else(|| {
                LabError::ResourceLimit("account settlement executed fill count overflow".into())
            })?;
        late_received_fill_count = late_received_fill_count
            .checked_add(projected.late_received_fill_count)
            .ok_or_else(|| {
                LabError::ResourceLimit("account settlement late fill count overflow".into())
            })?;
        latest_late_fill_recorded_at_utc = max_timestamp(
            latest_late_fill_recorded_at_utc,
            projected.latest_late_fill_recorded_at_utc,
        );
        observed_until_utc = max_timestamp(observed_until_utc, projected.observed_until_utc);
        has_daily_evidence |= projected.has_daily_evidence;

        session_digests.push(AlexandriaSessionDigest {
            session_id: session_id.clone(),
            source_digest: projected.source_digest.clone(),
            source_digest_version: Some(projected.source_digest_version),
        });
        if let Some(legacy_digest) = projected.legacy_pre_v31_digest {
            any_legacy_diff = true;
            legacy_session_digests.push(AlexandriaSessionDigest {
                session_id: session_id.clone(),
                source_digest: legacy_digest,
                source_digest_version: Some(DebriefSourceDigestVersion::PreV31FillOrder),
            });
        } else {
            legacy_session_digests.push(AlexandriaSessionDigest {
                session_id: session_id.clone(),
                source_digest: projected.source_digest.clone(),
                source_digest_version: Some(projected.source_digest_version),
            });
        }
        items.push(AutomationSessionDailySettlementItem {
            session_id,
            market,
            source_digest: projected.source_digest,
            source_digest_version: projected.source_digest_version,
            bounded_fallback_used,
            opening_strategy_quantity: projected.opening_strategy_quantity,
            intraday_realized_pnl_krw: metrics.intraday_realized_pnl_krw,
            intraday_net_pnl_krw: metrics.intraday_net_pnl_krw,
            cumulative_session_net_pnl_krw: metrics.cumulative_session_net_pnl_krw,
            session_mark_at_utc: projected.accounting.end_mark_at_utc,
            intraday_fees_krw: metrics.intraday_fees_krw,
            executed_fill_count: projected.executed_fill_count,
            late_received_fill_count: projected.late_received_fill_count,
            unavailable_reasons: metrics.unavailable_reasons,
        });
    }

    let StrategyTotals {
        net: strategy_net_pnl_total_krw,
        realized: strategy_realized_pnl_total_krw,
        fees: strategy_fees_total_krw,
    } = sum_strategy_totals(&items)?;

    let opening_equity_krw = opening_valid.and_then(|value| value.equity_krw);
    let observed_equity_krw = current_valid.and_then(|value| value.equity_krw);
    let observed_equity_at_utc = current_valid.map(|value| value.observed_at_utc);
    let account_equity_change_krw = match (opening_equity_krw, observed_equity_krw) {
        (Some(opening), Some(observed)) => Some(SignedAmount::new(
            observed.get().checked_sub(opening.get()).ok_or_else(|| {
                LabError::AccountingInvariant("account equity change overflow".into())
            })?,
        )?),
        _ => None,
    };

    let normalized_flows = resolve_external_flows(
        input.mode,
        input.external_flows,
        opening_valid.is_some() && current_valid.is_some(),
        &mut unavailable_reasons,
    )?;
    let net_external_flows_krw = normalized_flows
        .as_ref()
        .map(|flows| flows.net_external_flows_krw);

    let non_strategy_valuation_delta_krw = compute_independent_non_strategy_valuation_delta(
        opening_valid,
        current_valid,
        normalized_flows.as_ref(),
        &items,
        &mut unavailable_reasons,
    )?;

    let reconciliation_residual_krw = match (
        account_equity_change_krw,
        strategy_net_pnl_total_krw,
        net_external_flows_krw,
        non_strategy_valuation_delta_krw,
    ) {
        (Some(change), Some(strategy), Some(flows), Some(non_strategy)) => {
            let explained = strategy
                .get()
                .checked_add(flows.get())
                .and_then(|sum| sum.checked_add(non_strategy.get()))
                .ok_or_else(|| {
                    LabError::AccountingInvariant(
                        "account settlement explained sum overflow".into(),
                    )
                })?;
            let residual = change.get().checked_sub(explained).ok_or_else(|| {
                LabError::AccountingInvariant("account settlement residual overflow".into())
            })?;
            Some(SignedAmount::new(residual)?)
        }
        _ => None,
    };
    let balance_reconciled = reconciliation_residual_krw.map(|delta| delta.get() == Decimal::ZERO);

    let source_digest = ContentHash::of_value(&AccountDailySettlementSourceProjection {
        schema_version: AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION,
        source_digest_version: DebriefSourceDigestVersion::AccountCompositeV1,
        mode: input.mode,
        account_identity: input.account_identity,
        kst_date: input.kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        opening_equity: input.opening_equity,
        observed_equity: input.observed_equity,
        external_flows: normalized_flows.as_ref(),
        session_digests: &session_digests,
    })?;
    let legacy_composite_digest = if any_legacy_diff {
        let legacy_hash = ContentHash::of_value(&AccountDailySettlementSourceProjection {
            schema_version: AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION,
            source_digest_version: DebriefSourceDigestVersion::AccountCompositeV1,
            mode: input.mode,
            account_identity: input.account_identity,
            kst_date: input.kst_date,
            kst_day_start_utc,
            kst_day_end_utc,
            opening_equity: input.opening_equity,
            observed_equity: input.observed_equity,
            external_flows: normalized_flows.as_ref(),
            session_digests: &legacy_session_digests,
        })?;
        (legacy_hash != source_digest).then_some(legacy_hash)
    } else {
        None
    };

    let receipt_outcome = match_composite_alexandria_receipt(
        input.alexandria_receipt,
        input.mode,
        input.account_identity,
        input.kst_date,
        &logical_key,
        &source_digest,
        &session_digests,
        any_legacy_diff.then_some(legacy_session_digests.as_slice()),
        legacy_composite_digest.as_ref(),
        late_received_fill_count,
        latest_late_fill_recorded_at_utc,
        &mut unavailable_reasons,
    )?;

    let exact_boundary_coverage = historical_day
        && opening_valid.is_some()
        && current_valid.is_some_and(|obs| obs.observed_at_utc == kst_day_end_utc)
        && all_sessions_boundary_exact;
    let (completeness, missing_from_utc) = classify_completeness(
        has_daily_evidence,
        exact_boundary_coverage,
        executed_fill_count,
        opening_valid,
        current_valid,
        kst_day_start_utc,
        kst_day_end_utc,
        observed_until_utc,
    );

    Ok(AutomationAccountDailySettlement {
        schema_version: AUTOMATION_ACCOUNT_DAILY_SETTLEMENT_SCHEMA_VERSION.into(),
        account_identity: input.account_identity.to_owned(),
        mode: input.mode,
        kst_date: input.kst_date.to_owned(),
        kst_day_start_utc,
        kst_day_end_utc,
        observed_until_utc,
        missing_from_utc,
        completeness,
        source_digest,
        source_digest_version: DebriefSourceDigestVersion::AccountCompositeV1,
        opening_equity_krw,
        observed_equity_krw,
        observed_equity_at_utc,
        account_equity_change_krw,
        strategy_net_pnl_total_krw,
        strategy_realized_pnl_total_krw,
        strategy_fees_total_krw,
        net_external_flows_krw,
        non_strategy_valuation_delta_krw,
        reconciliation_residual_krw,
        balance_reconciled,
        executed_fill_count,
        late_received_fill_count,
        sessions: items,
        unavailable_reasons,
        alexandria_receipt: receipt_outcome.matched,
        amendment_required: receipt_outcome.amendment_required,
        prior_verified_source_digest: receipt_outcome.prior_verified_source_digest,
        superseded_alexandria_receipt: receipt_outcome.superseded_receipt,
    })
}

struct StrategyTotals {
    net: Option<SignedAmount>,
    realized: Option<SignedAmount>,
    fees: Option<QuoteAmount>,
}

fn sum_strategy_totals(
    items: &[AutomationSessionDailySettlementItem],
) -> Result<StrategyTotals, LabError> {
    let mut net = Some(Decimal::ZERO);
    let mut realized = Some(Decimal::ZERO);
    let mut fees = Some(Decimal::ZERO);
    for item in items {
        net = match (net, item.intraday_net_pnl_krw) {
            (Some(acc), Some(value)) => Some(acc.checked_add(value.get()).ok_or_else(|| {
                LabError::AccountingInvariant("strategy net PnL total overflow".into())
            })?),
            _ => None,
        };
        realized = match (realized, item.intraday_realized_pnl_krw) {
            (Some(acc), Some(value)) => Some(acc.checked_add(value.get()).ok_or_else(|| {
                LabError::AccountingInvariant("strategy realized PnL total overflow".into())
            })?),
            _ => None,
        };
        fees = match (fees, item.intraday_fees_krw) {
            (Some(acc), Some(value)) => Some(acc.checked_add(value.get()).ok_or_else(|| {
                LabError::AccountingInvariant("strategy fees total overflow".into())
            })?),
            _ => None,
        };
    }
    Ok(StrategyTotals {
        net: net.map(SignedAmount::new).transpose()?,
        realized: realized.map(SignedAmount::new).transpose()?,
        fees: fees.map(QuoteAmount::new).transpose()?,
    })
}

fn resolve_external_flows(
    mode: AutomationSessionMode,
    external_flows: Option<&AccountExternalFlowEvidence>,
    has_equity_pair: bool,
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<Option<AccountExternalFlowEvidence>, LabError> {
    if let Some(flows) = external_flows {
        flows.validate()?;
        return Ok(Some(flows.clone()));
    }
    match mode {
        AutomationSessionMode::Mock => Ok(Some(AccountExternalFlowEvidence::zero()?)),
        AutomationSessionMode::Live => {
            if has_equity_pair {
                push_reason(
                    unavailable_reasons,
                    Unavailable::ExternalFlowEvidenceUnavailable,
                );
            }
            Ok(None)
        }
    }
}

/// Independently compute non-strategy valuation delta without reading closing account quantities
/// or closing KRW balances so any unacknowledged manual trade or balance drift surfaces in
/// `reconciliation_residual_krw`.
fn compute_independent_non_strategy_valuation_delta(
    opening_valid: Option<&DebriefEquityObservation>,
    current_valid: Option<&DebriefEquityObservation>,
    external_flows: Option<&AccountExternalFlowEvidence>,
    sessions: &[AutomationSessionDailySettlementItem],
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<Option<SignedAmount>, LabError> {
    let (Some(opening), Some(closing), Some(flows)) =
        (opening_valid, current_valid, external_flows)
    else {
        return Ok(None);
    };

    let mut q_strat_open_by_ccy = BTreeMap::<&str, Decimal>::new();
    for item in sessions {
        let Some(opening_qty) = item.opening_strategy_quantity else {
            return Ok(None);
        };
        let entry = q_strat_open_by_ccy
            .entry(item.market.base.code())
            .or_insert(Decimal::ZERO);
        *entry = entry.checked_add(opening_qty.get()).ok_or_else(|| {
            LabError::AccountingInvariant("opening strategy quantity sum overflow".into())
        })?;
    }

    let mut q_acct_open_by_ccy = BTreeMap::<&str, Decimal>::new();
    let mut p_open_by_ccy = BTreeMap::<&str, Decimal>::new();
    for asset in &opening.assets {
        if asset.currency == "KRW" {
            continue;
        }
        q_acct_open_by_ccy.insert(asset.currency.as_str(), asset.quantity.get());
        if let Some(mark) = asset.mark_price_krw {
            p_open_by_ccy.insert(asset.currency.as_str(), mark.get());
        }
    }

    // Read ONLY verified closing mark prices P(c, t_close) — never Q_acct(c, t_close) or KRW(t_close).
    let mut p_close_by_ccy = BTreeMap::<&str, Decimal>::new();
    for asset in &closing.assets {
        if asset.currency == "KRW" {
            continue;
        }
        if let Some(mark) = asset.mark_price_krw {
            p_close_by_ccy.insert(asset.currency.as_str(), mark.get());
        }
    }

    let mut ext_by_ccy = BTreeMap::<&str, (Decimal, Decimal)>::new();
    for flow in &flows.asset_flows {
        ext_by_ccy.insert(
            flow.currency.as_str(),
            (flow.quantity.get(), flow.value_krw.get()),
        );
    }

    let currencies = q_acct_open_by_ccy
        .keys()
        .chain(q_strat_open_by_ccy.keys())
        .chain(ext_by_ccy.keys())
        .copied()
        .collect::<BTreeSet<_>>();

    let mut total_delta = Decimal::ZERO;
    for currency in currencies {
        let Some(contribution) = compute_non_strategy_currency_delta(
            q_acct_open_by_ccy
                .get(currency)
                .copied()
                .unwrap_or(Decimal::ZERO),
            q_strat_open_by_ccy
                .get(currency)
                .copied()
                .unwrap_or(Decimal::ZERO),
            ext_by_ccy
                .get(currency)
                .copied()
                .unwrap_or((Decimal::ZERO, Decimal::ZERO)),
            p_open_by_ccy.get(currency).copied(),
            p_close_by_ccy.get(currency).copied(),
            unavailable_reasons,
        )?
        else {
            return Ok(None);
        };
        total_delta = total_delta.checked_add(contribution).ok_or_else(|| {
            LabError::AccountingInvariant("total non-strategy valuation delta overflow".into())
        })?;
    }
    Ok(Some(SignedAmount::new(total_delta)?))
}

fn compute_non_strategy_currency_delta(
    q_acct_open: Decimal,
    q_strat_open: Decimal,
    (delta_q_ext, v_ext_asset): (Decimal, Decimal),
    p_open: Option<Decimal>,
    p_close: Option<Decimal>,
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<Option<Decimal>, LabError> {
    let q_user_open = q_acct_open.checked_sub(q_strat_open).ok_or_else(|| {
        LabError::AccountingInvariant("opening non-strategy quantity overflow".into())
    })?;
    if q_user_open < Decimal::ZERO {
        push_reason(
            unavailable_reasons,
            Unavailable::NonStrategyPositionUnderflow,
        );
        return Ok(None);
    }
    let q_user_after_ext = q_user_open.checked_add(delta_q_ext).ok_or_else(|| {
        LabError::AccountingInvariant("external coin flow quantity overflow".into())
    })?;
    if q_user_after_ext < Decimal::ZERO {
        push_reason(
            unavailable_reasons,
            Unavailable::NonStrategyPositionUnderflow,
        );
        return Ok(None);
    }
    let open_value = if q_user_open.is_zero() {
        Decimal::ZERO
    } else {
        let Some(price) = p_open else {
            push_reason(
                unavailable_reasons,
                Unavailable::NonStrategyAssetMarkMissing,
            );
            return Ok(None);
        };
        q_user_open.checked_mul(price).ok_or_else(|| {
            LabError::AccountingInvariant("opening non-strategy valuation overflow".into())
        })?
    };
    let close_value = if q_user_after_ext.is_zero() {
        Decimal::ZERO
    } else {
        let Some(price) = p_close else {
            push_reason(
                unavailable_reasons,
                Unavailable::NonStrategyAssetMarkMissing,
            );
            return Ok(None);
        };
        q_user_after_ext.checked_mul(price).ok_or_else(|| {
            LabError::AccountingInvariant("closing non-strategy valuation overflow".into())
        })?
    };
    let contribution = close_value
        .checked_sub(open_value)
        .and_then(|diff| diff.checked_sub(v_ext_asset))
        .ok_or_else(|| {
            LabError::AccountingInvariant("non-strategy valuation delta overflow".into())
        })?;
    Ok(Some(contribution))
}

fn max_timestamp(left: Option<UtcTimestamp>, right: Option<UtcTimestamp>) -> Option<UtcTimestamp> {
    match (left, right) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}
