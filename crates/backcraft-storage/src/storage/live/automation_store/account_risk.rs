//! Account risk projection: effective loss, notional and order usage, and reservations.

use super::{
    AdmissionBlockCheckInput, StoredLiveActivationReference, account_flow, capital_allocation,
    compute_admission_block_reasons, daily_loss_is_below_limit, freshness, from_sql_u64,
    is_terminal_session_state, json_error, latest_account_market_mark_with_time,
    load_account_day_baseline_view, load_legacy_mock_baseline_view, load_live_activation_reference,
    parse_mode, sql_error, value_live_activation_balances,
};
use backcraft_contracts::{
    AssetQuantity, AutomationAccountDayBaselineView, AutomationActivationValuationState,
    AutomationBalanceProjection, AutomationBaselineVerificationState, AutomationCapabilities,
    AutomationDataSource, AutomationEffectiveLossProjection, AutomationFeedProjection,
    AutomationFreshness, AutomationLegacyMockBaselineView, AutomationLossReferenceBasis,
    AutomationMockAssumptions, AutomationRiskPolicy, AutomationRiskUsageProjection,
    AutomationSessionMode, AutomationSessionState, LabError, MarketId, QuoteAmount, UtcTimestamp,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{Connection, OptionalExtension, params};
use rust_decimal::Decimal;

#[derive(Clone, Copy)]
pub(super) struct AccountRiskProjectionInput<'a> {
    pub(super) session_id: &'a backcraft_contracts::AutomationSessionId,
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) session_state: AutomationSessionState,
    pub(super) recovery_reason: Option<&'a str>,
    pub(super) market: &'a MarketId,
    pub(super) interval: backcraft_contracts::CandleInterval,
    pub(super) risk: &'a AutomationRiskPolicy,
    pub(super) feed_close: Option<UtcTimestamp>,
    pub(super) feed_received: Option<UtcTimestamp>,
    pub(super) now: UtcTimestamp,
    pub(super) live_execution_policy: LiveExecutionPolicy,
}

fn strictest_live_activation_limits(
    connection: &Connection,
    account_identity: &str,
) -> Result<Option<(QuoteAmount, u32)>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT risk_json FROM automation_sessions WHERE account_identity=?1 AND mode='LIVE' \
             ORDER BY created_at_utc,session_id",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([account_identity], |row| row.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    drop(statement);
    let mut strictest_limit: Option<QuoteAmount> = None;
    let mut strictest_feed_age: Option<u32> = None;
    for row in rows {
        let risk: AutomationRiskPolicy = serde_json::from_str(&row).map_err(json_error)?;
        risk.validate_for_mode(AutomationSessionMode::Live)?;
        let Some(limit) = risk.activation_loss_limit_krw else {
            continue;
        };
        if strictest_limit.is_none_or(|current| limit.get() < current.get()) {
            strictest_limit = Some(limit);
        }
        strictest_feed_age = Some(
            strictest_feed_age.map_or(risk.max_feed_age_seconds, |current| {
                current.min(risk.max_feed_age_seconds)
            }),
        );
    }
    Ok(strictest_limit.zip(strictest_feed_age))
}

fn strictest_live_daily_limits(
    connection: &Connection,
    account_identity: &str,
    fallback_limit: QuoteAmount,
    fallback_feed_age: u32,
) -> Result<(QuoteAmount, u32), LabError> {
    let mut statement = connection
        .prepare(
            "SELECT risk_json FROM automation_sessions WHERE account_identity=?1 AND mode='LIVE' \
             AND state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION') \
             ORDER BY created_at_utc,session_id",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([account_identity], |row| row.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    drop(statement);
    let mut strictest_limit: Option<QuoteAmount> = None;
    let mut strictest_feed_age: Option<u32> = None;
    for row in rows {
        let risk: AutomationRiskPolicy = serde_json::from_str(&row).map_err(json_error)?;
        risk.validate_for_mode(AutomationSessionMode::Live)?;
        if strictest_limit.is_none_or(|cur| risk.max_daily_loss_krw.get() < cur.get()) {
            strictest_limit = Some(risk.max_daily_loss_krw);
        }
        strictest_feed_age = Some(strictest_feed_age.map_or(risk.max_feed_age_seconds, |cur| {
            cur.min(risk.max_feed_age_seconds)
        }));
    }
    Ok((
        strictest_limit.unwrap_or(fallback_limit),
        strictest_feed_age.unwrap_or(fallback_feed_age),
    ))
}

fn append_live_daily_loss_block_reasons(
    block_reasons: &mut Vec<String>,
    day_baseline: Option<&AutomationAccountDayBaselineView>,
    daily_loss: Option<QuoteAmount>,
    daily_limit: QuoteAmount,
) {
    match day_baseline {
        None => {
            block_reasons.push("DAILY_START_BASELINE_MISSING".into());
        }
        Some(baseline) if !baseline.sufficient_for_risk_admission => {
            block_reasons.push("DAILY_START_BASELINE_BLOCKED".into());
            block_reasons.extend(
                baseline
                    .block_reasons
                    .iter()
                    .map(|reason| format!("BASELINE:{reason}")),
            );
        }
        Some(_) => {}
    }
    if let Some(loss) = daily_loss {
        if !daily_loss_is_below_limit(loss, daily_limit) {
            block_reasons.push("DAILY_LOSS_LIMIT_REACHED".into());
        }
    } else {
        block_reasons.push("DAILY_LOSS_UNKNOWN".into());
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_live_daily_loss(
    connection: &Connection,
    account_identity: &str,
    day_baseline: Option<&AutomationAccountDayBaselineView>,
    snapshot_sequence: Option<u64>,
    has_snapshot: bool,
    balances: &[UpbitAccountBalance],
    now: UtcTimestamp,
    max_feed_age_seconds: u32,
) -> Result<Option<QuoteAmount>, LabError> {
    if !has_snapshot {
        return Ok(None);
    }
    let Some(baseline) = day_baseline else {
        return Ok(None);
    };
    if baseline.mode != AutomationSessionMode::Live {
        return Err(LabError::DataCorrupt(
            "account day baseline mode differs from the frozen automation session".into(),
        ));
    }
    if !baseline.sufficient_for_risk_admission
        || baseline.verification_state != AutomationBaselineVerificationState::Verified
    {
        return Ok(None);
    }
    let Some(baseline_equity) = baseline.total_equity_krw else {
        return Ok(None);
    };
    let same_day_flow_krw = match (
        baseline
            .exchange_evidence
            .as_ref()
            .and_then(|evidence| evidence.snapshot_sequence),
        snapshot_sequence,
    ) {
        (Some(open_seq), Some(curr_seq)) if curr_seq >= open_seq => {
            account_flow::acknowledged_account_flow_between(
                connection,
                account_identity,
                open_seq,
                curr_seq,
                i64::MAX - 1,
            )?
            .net_external_flows_krw
            .get()
        }
        _ => Decimal::ZERO,
    };
    let (_, current_equity) = match value_live_activation_balances(
        connection,
        account_identity,
        balances,
        now,
        max_feed_age_seconds,
    ) {
        Ok(valued) => valued,
        Err(LabError::BlockedEvidence(_) | LabError::InvalidConfig(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let adjusted_start = baseline_equity
        .get()
        .checked_add(same_day_flow_krw)
        .ok_or_else(|| {
            LabError::AccountingInvariant("adjusted daily baseline exceeds Decimal".into())
        })?;
    let loss = adjusted_start
        .checked_sub(current_equity)
        .ok_or_else(|| LabError::AccountingInvariant("daily equity delta exceeds Decimal".into()))?
        .max(Decimal::ZERO);
    Ok(Some(QuoteAmount::new(loss)?))
}

#[allow(clippy::too_many_arguments)]
#[expect(
    clippy::too_many_lines,
    reason = "one projection selects the explicit loss basis and preserves all associated risk block reasons"
)]
fn effective_loss_projection(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
    risk: &AutomationRiskPolicy,
    daily_loss: Option<QuoteAmount>,
    day_baseline: Option<&AutomationAccountDayBaselineView>,
    legacy_mock_baseline: Option<&AutomationLegacyMockBaselineView>,
    activation_reference: Option<&StoredLiveActivationReference>,
    live_ledger: Option<&mut account_flow::LiveLedgerRead>,
    acknowledged_flow_krw: Decimal,
    balance_freshness: AutomationFreshness,
    feed_freshness: AutomationFreshness,
    balances: &[UpbitAccountBalance],
    now: UtcTimestamp,
) -> Result<AutomationEffectiveLossProjection, LabError> {
    if mode == AutomationSessionMode::Live && risk.activation_loss_limit_krw.is_some() {
        let (limit, feed_age) = strictest_live_activation_limits(connection, account_identity)?
            .ok_or_else(|| {
                LabError::DataCorrupt(
                    "activation loss policy has no account-scoped persisted session".into(),
                )
            })?;
        let mut block_reasons = Vec::new();
        let mut used = None;
        match activation_reference {
            None => block_reasons.push("LIVE_ACTIVATION_REFERENCE_MISSING".into()),
            Some(reference)
                if reference.view.valuation_state
                    != AutomationActivationValuationState::Verified =>
            {
                block_reasons.push("LIVE_ACTIVATION_REFERENCE_MARKS_PENDING".into());
            }
            Some(_) if live_ledger.is_none() => {
                block_reasons.push("LIVE_ACTIVATION_ACCOUNT_SNAPSHOT_MISSING".into());
            }
            Some(_) if balance_freshness != AutomationFreshness::Fresh => {
                block_reasons.push("LIVE_ACTIVATION_ACCOUNT_SNAPSHOT_NOT_FRESH".into());
            }
            Some(_) if feed_freshness != AutomationFreshness::Fresh => {
                block_reasons.push("LIVE_ACTIVATION_FEED_NOT_FRESH".into());
            }
            Some(reference) => {
                let reconciles = match live_ledger {
                    Some(ledger) => ledger.reconciles()?,
                    None => false,
                };
                if !reconciles {
                    block_reasons.push("LIVE_ACCOUNT_FLOW_UNRECONCILED".into());
                }
                if block_reasons.is_empty() {
                    match value_live_activation_balances(
                        connection,
                        account_identity,
                        balances,
                        now,
                        feed_age,
                    ) {
                        Ok((_, current_equity)) => {
                            // The reference row is immutable; acknowledged
                            // external flows that apply to this latest read
                            // move the comparison point instead.
                            let reference_equity = reference
                                .view
                                .reference_equity_krw
                                .ok_or_else(|| {
                                    LabError::DataCorrupt(
                                        "verified activation reference omitted its equity".into(),
                                    )
                                })?
                                .get()
                                .checked_add(acknowledged_flow_krw)
                                .ok_or_else(|| {
                                    LabError::AccountingInvariant(
                                        "adjusted activation reference exceeds Decimal".into(),
                                    )
                                })?;
                            let loss = reference_equity
                                .checked_sub(current_equity)
                                .ok_or_else(|| {
                                    LabError::AccountingInvariant(
                                        "activation equity delta exceeds Decimal".into(),
                                    )
                                })?
                                .max(Decimal::ZERO);
                            used = Some(QuoteAmount::new(loss)?);
                        }
                        Err(LabError::BlockedEvidence(_)) => {
                            block_reasons.push("LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH".into());
                        }
                        Err(LabError::InvalidConfig(_)) => {
                            block_reasons.push("LIVE_ACTIVATION_CURRENT_MARK_UNSUPPORTED".into());
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        let structural_block = !block_reasons.is_empty();
        if used.is_some_and(|loss| !daily_loss_is_below_limit(loss, limit)) {
            block_reasons.push("LIVE_ACTIVATION_LOSS_LIMIT_REACHED".into());
        }
        if !structural_block {
            let (daily_limit, _) = strictest_live_daily_limits(
                connection,
                account_identity,
                risk.max_daily_loss_krw,
                risk.max_feed_age_seconds,
            )?;
            append_live_daily_loss_block_reasons(
                &mut block_reasons,
                day_baseline,
                daily_loss,
                daily_limit,
            );
        }
        return Ok(AutomationEffectiveLossProjection {
            basis: AutomationLossReferenceBasis::LiveActivationObserved,
            limit_krw: Some(limit),
            used_krw: used,
            admission_blocked: !block_reasons.is_empty(),
            block_reasons,
        });
    }

    let mut block_reasons = Vec::new();
    let effective_daily_limit = if mode == AutomationSessionMode::Live {
        match day_baseline {
            None if legacy_mock_baseline.is_none() => {
                block_reasons.push("DAILY_START_BASELINE_MISSING".into());
            }
            Some(baseline) if !baseline.sufficient_for_risk_admission => {
                block_reasons.push("DAILY_START_BASELINE_BLOCKED".into());
                block_reasons.extend(
                    baseline
                        .block_reasons
                        .iter()
                        .map(|reason| format!("BASELINE:{reason}")),
                );
            }
            Some(_) | None => {}
        }
        strictest_live_daily_limits(
            connection,
            account_identity,
            risk.max_daily_loss_krw,
            risk.max_feed_age_seconds,
        )?
        .0
    } else {
        risk.max_daily_loss_krw
    };
    if let Some(loss) = daily_loss {
        if !daily_loss_is_below_limit(loss, effective_daily_limit) {
            block_reasons.push("DAILY_LOSS_LIMIT_REACHED".into());
        }
    } else {
        block_reasons.push("DAILY_LOSS_UNKNOWN".into());
    }
    Ok(AutomationEffectiveLossProjection {
        basis: AutomationLossReferenceBasis::UtcDayBaseline,
        limit_krw: Some(effective_daily_limit),
        used_krw: daily_loss,
        admission_blocked: !block_reasons.is_empty(),
        block_reasons,
    })
}

#[allow(clippy::too_many_lines)] // One projection ties the account, risk, feed and capability readouts to the same session scope.
pub(super) fn load_account_risk_projection(
    connection: &Connection,
    input: AccountRiskProjectionInput<'_>,
) -> Result<backcraft_contracts::AutomationAccountRiskProjection, LabError> {
    let AccountRiskProjectionInput {
        session_id,
        account_identity,
        mode,
        session_state,
        recovery_reason,
        market,
        interval,
        risk,
        feed_close,
        feed_received,
        now,
        live_execution_policy,
    } = input;
    let latest: Option<(String, String, String, String, i64)> = connection
        .query_row(
            "SELECT source_mode,observed_at_utc,created_at_utc,balances_json,snapshot_sequence \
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
    let has_snapshot = latest.is_some();
    let (source_mode, observed_at, received_at, balances, snapshot_sequence) =
        if let Some(row) = latest {
            (
                parse_mode(&row.0)?,
                Some(UtcTimestamp::parse_rfc3339(&row.1)?),
                Some(UtcTimestamp::parse_rfc3339(&row.2)?),
                serde_json::from_str::<Vec<UpbitAccountBalance>>(&row.3).map_err(json_error)?,
                Some(from_sql_u64(row.4)?),
            )
        } else {
            (mode, None, None, Vec::new(), None)
        };
    if source_mode != mode {
        return Err(LabError::DataCorrupt(
            "account snapshot source mode differs from the frozen automation session".into(),
        ));
    }
    let data_source = match source_mode {
        AutomationSessionMode::Mock => AutomationDataSource::DurableMockVenue,
        AutomationSessionMode::Live => AutomationDataSource::UpbitLiveRead,
    };
    let quote = balances.iter().find(|balance| balance.currency == "KRW");
    let base_code = market.base.code();
    let base = balances
        .iter()
        .find(|balance| balance.currency == base_code);
    let quote_amounts = if has_snapshot {
        Some(quote.map_or((Decimal::ZERO, Decimal::ZERO), |item| {
            (item.balance, item.locked)
        }))
    } else {
        None
    };
    let base_amounts = if has_snapshot {
        Some(base.map_or((Decimal::ZERO, Decimal::ZERO), |item| {
            (item.balance, item.locked)
        }))
    } else {
        None
    };
    let quote_amounts = account_amounts(quote_amounts)?;
    let base_amounts = asset_amounts(base_amounts)?;
    let (quote_local, local_base) = local_reservations(connection, account_identity, base_code)?;
    let balance_freshness = freshness(observed_at, risk.max_balance_age_seconds, now);
    let feed_freshness = freshness(feed_received, risk.max_feed_age_seconds, now);
    let daily_notional = daily_notional_used(connection, account_identity, now)?;
    let order_counts = order_usage(connection, account_identity, interval, now)?;
    let open_count = count_open_orders(connection, account_identity)?;
    let owned_cancelable_order_count = count_session_cancelable_orders(connection, session_id)?;
    let emergency_latched: bool = connection
        .query_row(
            "SELECT emergency_latched FROM trading_control_state WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let order_admission_blocked: bool = connection
        .query_row(
            "SELECT order_admission_blocked FROM trading_control_state WHERE singleton=1",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sql_error)?;
    let live_grant_active = connection
        .query_row(
            "SELECT state='RUNNING' AND order_admission_blocked=0 AND emergency_latched=0 \
             FROM trading_control_state WHERE singleton=1",
            [],
            |row| row.get::<_, bool>(0),
        )
        .map_err(sql_error)?;
    let mark_price = latest_mark_price(connection, session_id)?;
    let asset_exposure = base_amounts
        .total
        .zip(mark_price)
        .and_then(|(quantity, price)| quantity.get().checked_mul(price))
        .map(QuoteAmount::new)
        .transpose()?;
    let day = now.0.format("%Y-%m-%d").to_string();
    let day_baseline = load_account_day_baseline_view(connection, account_identity, &day)?;
    let legacy_mock_baseline = if day_baseline.is_none() {
        load_legacy_mock_baseline_view(connection, account_identity, mode, &day, now)?
    } else {
        None
    };
    let daily_loss = if mode == AutomationSessionMode::Live {
        let (_, daily_feed_age) = strictest_live_daily_limits(
            connection,
            account_identity,
            risk.max_daily_loss_krw,
            risk.max_feed_age_seconds,
        )?;
        compute_live_daily_loss(
            connection,
            account_identity,
            day_baseline.as_ref(),
            snapshot_sequence,
            has_snapshot,
            &balances,
            now,
            daily_feed_age,
        )?
    } else {
        let other_assets_equity = resolve_other_held_assets_equity_krw(
            connection,
            account_identity,
            &balances,
            base_code,
            now,
            risk.max_feed_age_seconds,
        )?;
        daily_loss_used_with_other_assets(
            account_identity,
            mode,
            day_baseline.as_ref(),
            legacy_mock_baseline.as_ref(),
            CurrentAccountRiskBalance {
                now,
                quote_total: quote_amounts.total,
                base_total: base_amounts.total,
                mark: mark_price,
                balances: &balances,
                base_currency: base_code,
            },
            other_assets_equity,
        )?
    };
    let activation_reference = if mode == AutomationSessionMode::Live {
        load_live_activation_reference(connection, account_identity)?
    } else {
        None
    };
    // One ledger comparison and one acknowledged-flow sum per view, shared by
    // the activation loss guard and the external-flow projection.
    let acknowledged_flow = activation_reference
        .as_ref()
        .map(|_| account_flow::current_acknowledged_account_flow(connection, account_identity))
        .transpose()?;
    // A read whose comparison cannot be computed still renders: the loss guard
    // shows a block reason and the projection has no unexplained flow.
    let mut live_ledger = match (
        activation_reference.as_ref(),
        snapshot_sequence.zip(observed_at),
    ) {
        (Some(_), Some((snapshot_sequence, observed_at))) => {
            Some(account_flow::LiveLedgerRead::load(
                connection,
                account_identity,
                snapshot_sequence,
                observed_at,
                &balances,
            )?)
        }
        _ => None,
    };
    let effective_loss = effective_loss_projection(
        connection,
        account_identity,
        mode,
        risk,
        daily_loss,
        day_baseline.as_ref(),
        legacy_mock_baseline.as_ref(),
        activation_reference.as_ref(),
        live_ledger.as_mut(),
        acknowledged_flow
            .as_ref()
            .map_or(Decimal::ZERO, |flow| flow.reference_adjustment_krw),
        balance_freshness,
        feed_freshness,
        &balances,
        now,
    )?;
    let external_account_flow = activation_reference
        .as_ref()
        .zip(acknowledged_flow.as_ref())
        .map(|(reference, acknowledged)| {
            account_flow::external_account_flow_projection(
                connection,
                account_identity,
                reference,
                acknowledged,
                live_ledger.as_ref(),
            )
        })
        .transpose()?;
    let has_open_order = open_count > 0;
    let account_projection = AutomationBalanceProjection {
        source: data_source,
        observed_at_utc: observed_at,
        received_at_utc: received_at,
        freshness: balance_freshness,
        quote_currency: "KRW".into(),
        quote_total: quote_amounts.total,
        quote_free: quote_amounts.free,
        quote_exchange_locked: quote_amounts.locked,
        quote_local_reserved: quote_local,
        base_currency: base_code.to_owned(),
        base_total: base_amounts.total,
        base_free: base_amounts.free,
        base_exchange_locked: base_amounts.locked,
        base_local_reserved: Some(AssetQuantity::new(local_base)?),
    };
    let exposure_limit = risk.max_asset_exposure_krw;
    let usage = AutomationRiskUsageProjection {
        daily_notional_used_krw: daily_notional,
        daily_notional_limit_krw: risk.max_daily_notional_krw,
        daily_loss_used_krw: daily_loss,
        daily_loss_limit_krw: risk.max_daily_loss_krw,
        asset_exposure_krw: asset_exposure,
        asset_exposure_limit_krw: exposure_limit,
        open_order_count: open_count,
        open_order_limit: risk.max_open_orders,
        orders_in_interval: order_counts,
        orders_per_interval_limit: risk.max_orders_per_interval,
        emergency_latched,
        live_grant_active,
    };
    let capital_allocation = capital_allocation::load_session_capital_projection_in_tx(
        connection,
        capital_allocation::SessionCapitalProjectionInput {
            session_id,
            account_identity,
            mode,
            risk,
            balances: &balances,
            snapshot_quote_free: quote_amounts.free.map(QuoteAmount::get),
            local_reserved_quote: quote_local.map_or(Decimal::ZERO, QuoteAmount::get),
            mark_price,
            external_flow: external_account_flow.as_ref(),
            now,
        },
    )?;
    let mut admission_block_reasons = compute_admission_block_reasons(
        connection,
        AdmissionBlockCheckInput {
            account_identity,
            mode,
            session_state,
            recovery_reason,
            emergency_latched,
            order_admission_blocked,
            live_grant_active,
            live_execution_policy,
            balance_freshness,
            feed_freshness,
            effective_loss: &effective_loss,
            asset_exposure,
        },
    )?;
    let mut capital_blocks_new_risk = false;
    if let Some(cap) = &capital_allocation {
        if !cap.currently_valid_for_new_risk {
            admission_block_reasons.push("CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK".into());
            capital_blocks_new_risk = true;
        }
        if cap.strategy_loss_limit_reached {
            admission_block_reasons.push("STRATEGY_LOSS_LIMIT_REACHED".into());
            capital_blocks_new_risk = true;
        }
    }
    let capabilities = AutomationCapabilities {
        can_pause: session_state == AutomationSessionState::Running,
        can_resume: session_state == AutomationSessionState::Paused
            && !has_open_order
            && recovery_reason.is_none()
            && (mode == AutomationSessionMode::Mock
                || live_execution_policy.is_enabled()
                    && live_grant_active
                    && !effective_loss.admission_blocked),
        can_stop: !is_terminal_session_state(session_state),
        can_cancel_order: mode == AutomationSessionMode::Mock && owned_cancelable_order_count > 0,
        can_submit_orders: session_state == AutomationSessionState::Running
            && !emergency_latched
            && (mode == AutomationSessionMode::Mock || !order_admission_blocked)
            && balance_freshness == AutomationFreshness::Fresh
            && feed_freshness == AutomationFreshness::Fresh
            && !effective_loss.admission_blocked
            && !capital_blocks_new_risk
            && asset_exposure.as_ref().is_some()
            && (mode == AutomationSessionMode::Mock
                || (live_execution_policy.is_enabled() && live_grant_active)),
        live_effects_enabled: live_execution_policy.is_enabled(),
        explicit_approval_required: mode == AutomationSessionMode::Live,
    };
    let feed = AutomationFeedProjection {
        source: AutomationDataSource::UpbitPublicFeed,
        observation_close_at_utc: feed_close,
        received_at_utc: feed_received,
        freshness: feed_freshness,
    };
    let mock_assumptions = if mode == AutomationSessionMode::Mock {
        Some(AutomationMockAssumptions {
            initial_quote_balance_krw: QuoteAmount::new(Decimal::new(10_000_000, 0))?,
            initial_base_balance: AssetQuantity::new(Decimal::ZERO)?,
            fee_rate: "0.0005".into(),
            fill_model: "immediate completed-candle close".into(),
        })
    } else {
        None
    };
    Ok(backcraft_contracts::AutomationAccountRiskProjection {
        balance: account_projection,
        risk: usage,
        effective_loss,
        activation_reference: activation_reference.map(|reference| reference.view),
        external_account_flow,
        feed,
        capabilities,
        mock_assumptions,
        legacy_mock_baseline,
        day_baseline,
        admission_block_reasons,
        capital_allocation: capital_allocation.map(Box::new),
    })
}

struct AmountProjection<T> {
    total: Option<T>,
    free: Option<T>,
    locked: Option<T>,
}

fn account_amounts(
    amounts: Option<(Decimal, Decimal)>,
) -> Result<AmountProjection<QuoteAmount>, LabError> {
    let Some((free, locked)) = amounts else {
        return Ok(AmountProjection {
            total: None,
            free: None,
            locked: None,
        });
    };
    let total = free.checked_add(locked).ok_or_else(|| {
        LabError::DataCorrupt("account quote total exceeds decimal capacity".into())
    })?;
    Ok(AmountProjection {
        total: Some(QuoteAmount::new(total)?),
        free: Some(QuoteAmount::new(free)?),
        locked: Some(QuoteAmount::new(locked)?),
    })
}

fn asset_amounts(
    amounts: Option<(Decimal, Decimal)>,
) -> Result<AmountProjection<AssetQuantity>, LabError> {
    let Some((free, locked)) = amounts else {
        return Ok(AmountProjection {
            total: None,
            free: None,
            locked: None,
        });
    };
    let total = free.checked_add(locked).ok_or_else(|| {
        LabError::DataCorrupt("account base total exceeds decimal capacity".into())
    })?;
    Ok(AmountProjection {
        total: Some(AssetQuantity::new(total)?),
        free: Some(AssetQuantity::new(free)?),
        locked: Some(AssetQuantity::new(locked)?),
    })
}

pub(super) fn local_reservations(
    connection: &Connection,
    account_identity: &str,
    base_code: &str,
) -> Result<(Option<QuoteAmount>, Decimal), LabError> {
    let quote_rows = connection
        .prepare(
            "SELECT r.quote_reserved_krw FROM automation_risk_reservations r \
             JOIN automation_orders o USING(client_identifier) WHERE r.state='ACTIVE' AND r.account_identity=?1",
        )
        .map_err(sql_error)?
        .query_map([account_identity], |row| row.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let quote = sum_decimal_strings(&quote_rows)?;
    let base_rows = connection
        .prepare(
            "SELECT r.asset_reserved_volume FROM automation_risk_reservations r \
             JOIN automation_orders o USING(client_identifier) WHERE r.state='ACTIVE' \
             AND r.account_identity=?1 AND r.asset_reserved=?2",
        )
        .map_err(sql_error)?
        .query_map(params![account_identity, base_code], |row| {
            row.get::<_, String>(0)
        })
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    Ok((
        Some(QuoteAmount::new(quote)?),
        sum_decimal_strings(&base_rows)?,
    ))
}

pub(super) fn sum_decimal_strings(values: &[String]) -> Result<Decimal, LabError> {
    values.iter().try_fold(Decimal::ZERO, |total, value| {
        let amount = Decimal::from_str_exact(value).map_err(|error| {
            LabError::DataCorrupt(format!("invalid persisted decimal: {error}"))
        })?;
        total.checked_add(amount).ok_or_else(|| {
            LabError::DataCorrupt("persisted decimal sum exceeds decimal capacity".into())
        })
    })
}

pub(super) fn daily_notional_used(
    connection: &Connection,
    account_identity: &str,
    now: UtcTimestamp,
) -> Result<Option<QuoteAmount>, LabError> {
    let day = now.0.format("%Y-%m-%d").to_string();
    let rows = connection
        .prepare(
            "SELECT requested_notional_krw FROM automation_orders WHERE account_identity=?1 \
             AND created_at_utc>=?2 AND state!='REJECTED' ORDER BY created_at_utc,client_identifier",
        )
        .map_err(sql_error)?
        .query_map(params![account_identity, format!("{day}T00:00:00Z")], |row| row.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    Ok(Some(QuoteAmount::new(sum_decimal_strings(&rows)?)?))
}

fn order_usage(
    connection: &Connection,
    account_identity: &str,
    interval: backcraft_contracts::CandleInterval,
    now: UtcTimestamp,
) -> Result<Option<u32>, LabError> {
    let since = now.0 - interval.duration();
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_orders o JOIN automation_intents i USING(intent_id) \
             WHERE o.account_identity=?1 AND i.decision_time_utc>=?2 AND o.state!='REJECTED'",
            params![account_identity, UtcTimestamp(since).to_rfc3339()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    u32::try_from(count)
        .map(Some)
        .map_err(|_| LabError::DataCorrupt("negative automation order usage".into()))
}

fn count_open_orders(connection: &Connection, account_identity: &str) -> Result<u32, LabError> {
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE account_identity=?1 \
             AND state NOT IN ('FILLED','CANCELLED','REJECTED')",
            [account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    u32::try_from(count)
        .map_err(|_| LabError::DataCorrupt("negative automation open-order count".into()))
}

fn count_session_cancelable_orders(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<u32, LabError> {
    let count: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1 \
             AND state IN ('OPEN','PARTIALLY_FILLED')",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    u32::try_from(count)
        .map_err(|_| LabError::DataCorrupt("negative automation cancelable-order count".into()))
}

pub(super) fn latest_mark_price(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<Option<Decimal>, LabError> {
    let json = connection
        .query_row(
            "SELECT c.candle_json FROM automation_candles c WHERE c.session_id=?1 \
             AND NOT EXISTS (SELECT 1 FROM automation_synthetic_observations so \
                             WHERE so.session_id=c.session_id AND so.observation_id=c.observation_id) \
             ORDER BY c.close_time_utc DESC LIMIT 1",
            [session_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    json.map(|value| {
        let observation: backcraft_contracts::CandleObservation =
            serde_json::from_str(&value).map_err(json_error)?;
        Ok(observation.candle.close.get())
    })
    .transpose()
}

#[derive(Clone, Copy)]
struct CurrentAccountRiskBalance<'a> {
    now: UtcTimestamp,
    quote_total: Option<QuoteAmount>,
    base_total: Option<AssetQuantity>,
    mark: Option<Decimal>,
    balances: &'a [UpbitAccountBalance],
    base_currency: &'a str,
}

fn resolve_other_held_assets_equity_krw(
    connection: &Connection,
    account_identity: &str,
    balances: &[UpbitAccountBalance],
    base_currency: &str,
    now: UtcTimestamp,
    max_feed_age_seconds: u32,
) -> Result<Option<Decimal>, LabError> {
    let mut total = Decimal::ZERO;
    for balance in balances {
        if balance.currency == "KRW" || balance.currency == base_currency {
            continue;
        }
        let quantity = balance.balance.checked_add(balance.locked).ok_or_else(|| {
            LabError::DataCorrupt("automation balance total exceeds decimal capacity".into())
        })?;
        if quantity == Decimal::ZERO {
            continue;
        }
        let Ok(market) = MarketId::parse_upbit(&format!("KRW-{}", balance.currency)) else {
            return Ok(None);
        };
        let observation = match latest_account_market_mark_with_time(
            connection,
            account_identity,
            &market,
            now,
            max_feed_age_seconds,
        ) {
            Ok(observation) => observation,
            Err(LabError::BlockedEvidence(_) | LabError::InvalidConfig(_)) => return Ok(None),
            Err(err) => return Err(err),
        };
        let value = quantity
            .checked_mul(observation.candle.close.get())
            .ok_or_else(|| {
                LabError::DataCorrupt("automation asset value exceeds decimal capacity".into())
            })?;
        total = total.checked_add(value).ok_or_else(|| {
            LabError::DataCorrupt("automation equity exceeds decimal capacity".into())
        })?;
    }
    Ok(Some(total))
}

fn daily_loss_used_with_other_assets(
    account_identity: &str,
    mode: AutomationSessionMode,
    contract_baseline: Option<&AutomationAccountDayBaselineView>,
    legacy_mock_baseline: Option<&AutomationLegacyMockBaselineView>,
    current: CurrentAccountRiskBalance<'_>,
    other_assets_equity: Option<Decimal>,
) -> Result<Option<QuoteAmount>, LabError> {
    let CurrentAccountRiskBalance {
        now,
        quote_total,
        base_total,
        mark,
        balances,
        base_currency,
    } = current;
    let day = now.0.format("%Y-%m-%d").to_string();
    let baseline = match (contract_baseline, legacy_mock_baseline) {
        (Some(view), None) => {
            if view.mode != mode {
                return Err(LabError::DataCorrupt(
                    "account day baseline mode differs from the frozen automation session".into(),
                ));
            }
            if mode == AutomationSessionMode::Live
                || !view.sufficient_for_risk_admission
                || view.verification_state != AutomationBaselineVerificationState::Verified
            {
                return Ok(None);
            }
            view.total_equity_krw.map(|equity| equity.get().to_string())
        }
        (None, Some(legacy)) if mode == AutomationSessionMode::Mock => {
            if legacy.account_identity != account_identity || legacy.day_utc != day {
                return Err(LabError::DataCorrupt(
                    "legacy MOCK baseline projection differs from the frozen account/day scope"
                        .into(),
                ));
            }
            Some(legacy.baseline_equity_krw.get().to_string())
        }
        (None, None) => None,
        _ => {
            return Err(LabError::DataCorrupt(
                "typed and legacy MOCK baselines overlap or have an invalid session mode".into(),
            ));
        }
    };
    let has_other_nonzero = balances.iter().any(|balance| {
        balance.currency != "KRW"
            && balance.currency != base_currency
            && (balance.balance != Decimal::ZERO || balance.locked != Decimal::ZERO)
    });
    let other_equity = if has_other_nonzero {
        let Some(value) = other_assets_equity else {
            return Ok(None);
        };
        value
    } else {
        Decimal::ZERO
    };
    let (Some(baseline), Some(quote), Some(base), Some(mark)) =
        (baseline, quote_total, base_total, mark)
    else {
        return Ok(None);
    };
    let baseline = Decimal::from_str_exact(&baseline).map_err(|error| {
        LabError::DataCorrupt(format!("invalid automation day baseline: {error}"))
    })?;
    let equity = quote
        .get()
        .checked_add(base.get().checked_mul(mark).ok_or_else(|| {
            LabError::DataCorrupt("automation asset value exceeds decimal capacity".into())
        })?)
        .and_then(|value| value.checked_add(other_equity))
        .ok_or_else(|| {
            LabError::DataCorrupt("automation equity exceeds decimal capacity".into())
        })?;
    let loss = (baseline - equity).max(Decimal::ZERO);
    Ok(Some(QuoteAmount::new(loss)?))
}
