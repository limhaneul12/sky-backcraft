//! Account-market position episodes: strategy quantity, entry basis and fee allocation.

use super::{
    AutomationSessionStopFacts, Store, capital_allocation, from_sql_u64, json_error,
    load_session_orders, parse_decimal, parse_mode, reservation_totals_for_admission, sql_error,
    validate_account_balance_ledger,
};
use backcraft_contracts::{
    AssetQuantity, AutomationRiskPolicy, LabError, MarketId, QuoteAmount, UtcTimestamp,
};
use backcraft_engine::automation::VerifiedMarketRules;
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::{Connection, OptionalExtension, params};
use rust_decimal::Decimal;

pub(super) struct AccountMarketEpisodeFacts {
    pub(super) opened_at: Option<UtcTimestamp>,
    average_entry_price_krw: Option<backcraft_contracts::PriceKrw>,
    strategy_reference_price_krw: Option<backcraft_contracts::PriceKrw>,
    pub(super) price_basis_krw: Decimal,
    pub(super) allocated_entry_fee_krw: Decimal,
    pub(super) cumulative_realized_pnl_krw: Decimal,
    pub(super) cumulative_fees_krw: Decimal,
    last_ask_fee_rate: Option<Decimal>,
    execution: Option<backcraft_engine::strategy::ExecutionContextSnapshot>,
    pub(super) strategy_qty: Decimal,
    pub(super) user_held_qty: Decimal,
}

impl AccountMarketEpisodeFacts {
    pub(super) fn protection(
        &self,
        hard_stop_loss_bps: Option<u32>,
        mark: Option<backcraft_contracts::PriceKrw>,
    ) -> Result<backcraft_contracts::PositionProtectionState, LabError> {
        if self.strategy_qty.is_zero() {
            return Ok(backcraft_contracts::PositionProtectionState::inactive(
                None, None,
            ));
        }
        let estimated_liquidation_price = match (mark, self.last_ask_fee_rate) {
            (Some(mark), Some(fee)) if fee < Decimal::ONE => {
                Some(backcraft_contracts::PriceKrw::new(
                    mark.get()
                        .checked_mul(Decimal::ONE - fee)
                        .ok_or_else(|| LabError::DataCorrupt("liquidation price overflow".into()))?
                        .round_dp(8),
                )?)
            }
            _ => None,
        };
        Ok(
            backcraft_engine::engine::protection::compute_position_protection(
                AssetQuantity::new(self.strategy_qty)?,
                self.average_entry_price_krw,
                self.strategy_reference_price_krw,
                hard_stop_loss_bps,
                estimated_liquidation_price,
            ),
        )
    }
}

/// One fill or release in economic order, with its separate local receipt time.
struct EpisodeRow {
    side: String,
    volume: Decimal,
    funds: Decimal,
    at: UtcTimestamp,
    price: Decimal,
    identifier: String,
    paid: Decimal,
    rules_raw: String,
    decision_mark_raw: String,
    recorded_at: UtcTimestamp,
    fill_fee: Decimal,
}

/// A release's bound is checked against every fill recorded before it, so the
/// fold applies it there: after those fills and before any recorded later,
/// whatever their venue trade times. Stable sorting retains economic order
/// within each span and leaves per-order fee allocations unchanged.
/// `recorded` gives a row's `(is_release, recorded_at)`.
pub(super) fn releases_after_fills_recorded_before_them<T>(
    rows: &mut [T],
    recorded: impl Fn(&T) -> (bool, UtcTimestamp),
) {
    let mut releases = rows
        .iter()
        .map(&recorded)
        .filter_map(|(is_release, at)| is_release.then_some(at))
        .collect::<Vec<_>>();
    if !releases.is_empty() {
        releases.sort_unstable();
        rows.sort_by_key(|row| {
            let (is_release, at) = recorded(row);
            let span = releases.partition_point(|release| *release < at);
            (span, is_release)
        });
    }
}

/// What the account's fills and releases on `market` still attribute to
/// its sessions, whatever the venue now holds.
pub(super) fn account_market_strategy_quantity(
    connection: &Connection,
    account_identity: &str,
    market: &MarketId,
) -> Result<Decimal, LabError> {
    Ok(account_market_episode(connection, account_identity, market, Decimal::MAX)?.strategy_qty)
}

/// Group by order without disturbing the interleaving of fills and releases.
/// The same allocation rule drives the review, daily report and CSV.
fn allocate_episode_fees(rows: &mut [EpisodeRow]) -> Result<(), LabError> {
    let mut groups = std::collections::BTreeMap::<String, Vec<&mut EpisodeRow>>::new();
    for row in rows {
        if row.side != "RELEASE" {
            groups.entry(row.identifier.clone()).or_default().push(row);
        }
    }
    for fills in groups.into_values() {
        let paid = fills[0].paid;
        let funds = fills.iter().map(|row| row.funds).collect::<Vec<_>>();
        let shares =
            backcraft_reporting::reporting::automation_review::allocate_order_fees(paid, &funds)?;
        for (row, fee) in fills.into_iter().zip(shares) {
            row.fill_fee = fee;
        }
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "one sequential fill ledger scan derives open episode cost basis, allocated fees, and execution provenance"
)]
pub(super) fn account_market_episode(
    connection: &Connection,
    account_identity: &str,
    market: &MarketId,
    observed_qty: Decimal,
) -> Result<AccountMarketEpisodeFacts, LabError> {
    let mut statement = connection
        .prepare(
            // An operator release leaves the position at its time, with no
            // proceeds, fee or price: it is not a sale. Trade and record times
            // are whole seconds. Use durable local receipt sequence for
            // equal trade times, including after database maintenance.
            "SELECT f.side,f.volume,f.funds_krw,f.trade_time_utc,f.price_krw, \
                    f.client_identifier,o.paid_fee_krw,o.rules_snapshot_json,o.decision_mark_krw, \
                    f.created_at_utc,f.receipt_sequence \
             FROM automation_fills f \
             JOIN automation_orders o USING(client_identifier) \
             WHERE o.account_identity=?1 AND f.market=?2 \
             UNION ALL \
             SELECT 'RELEASE',quantity,'0',released_at_utc,'0',request_id,'0','','0',released_at_utc,0 \
             FROM automation_position_releases WHERE account_identity=?1 AND market=?2 \
             ORDER BY 4,11,6",
        )
        .map_err(sql_error)?;
    let mut query = statement
        .query(params![account_identity, market.code()])
        .map_err(sql_error)?;
    let mut rows = Vec::new();
    while let Some(row) = query.next().map_err(sql_error)? {
        let text = |index: usize| row.get::<_, String>(index).map_err(sql_error);
        rows.push(EpisodeRow {
            side: text(0)?,
            volume: parse_decimal(&text(1)?)?,
            funds: parse_decimal(&text(2)?)?,
            at: UtcTimestamp::parse_rfc3339(&text(3)?)?,
            price: parse_decimal(&text(4)?)?,
            identifier: text(5)?,
            paid: parse_decimal(&text(6)?)?,
            rules_raw: text(7)?,
            decision_mark_raw: text(8)?,
            recorded_at: UtcTimestamp::parse_rfc3339(&text(9)?)?,
            fill_fee: Decimal::ZERO,
        });
    }
    allocate_episode_fees(&mut rows)?;
    releases_after_fills_recorded_before_them(&mut rows, |row| {
        (row.side == "RELEASE", row.recorded_at)
    });
    let mut quantity = Decimal::ZERO;
    let mut cost_basis = Decimal::ZERO;
    let mut allocated_entry_fee = Decimal::ZERO;
    let mut cumulative_realized_pnl = Decimal::ZERO;
    let mut cumulative_fees = Decimal::ZERO;
    let mut opened = None;
    let mut reference = None;
    let mut episode_fill_count = 0_u64;
    let mut episode_buy_fill_count = 0_u64;
    let mut episode_sell_fill_count = 0_u64;
    let mut last_ask_fee_rate = None;
    let mut last_fill = None;
    for EpisodeRow {
        side,
        volume,
        funds,
        at,
        price,
        rules_raw,
        decision_mark_raw,
        fill_fee,
        ..
    } in rows
    {
        cumulative_fees = cumulative_fees
            .checked_add(fill_fee)
            .ok_or_else(|| LabError::DataCorrupt("cumulative fee overflow".into()))?;
        if let Ok(rules) = serde_json::from_str::<VerifiedMarketRules>(&rules_raw)
            && rules.ask_fee >= Decimal::ZERO
        {
            last_ask_fee_rate = Some(rules.ask_fee);
        }
        match side.as_str() {
            "BID" => {
                if quantity == Decimal::ZERO {
                    opened = Some(at);
                    reference =
                        backcraft_contracts::PriceKrw::new(parse_decimal(&decision_mark_raw)?).ok();
                    episode_fill_count = 0;
                    episode_buy_fill_count = 0;
                    episode_sell_fill_count = 0;
                }
                quantity = quantity.checked_add(volume).ok_or_else(|| {
                    LabError::DataCorrupt("fill position quantity overflow".into())
                })?;
                cost_basis = cost_basis.checked_add(funds).ok_or_else(|| {
                    LabError::DataCorrupt("fill position cost basis overflow".into())
                })?;
                allocated_entry_fee =
                    allocated_entry_fee.checked_add(fill_fee).ok_or_else(|| {
                        LabError::DataCorrupt("fill position entry fee overflow".into())
                    })?;
                episode_fill_count = episode_fill_count.saturating_add(1);
                episode_buy_fill_count = episode_buy_fill_count.saturating_add(1);
                last_fill = Some((backcraft_contracts::Side::Buy, price, volume, at));
            }
            "ASK" => {
                if volume > quantity {
                    return Err(LabError::DataCorrupt(
                        "account fill ledger sells more than its owned position".into(),
                    ));
                }
                let removed_basis = if volume == quantity {
                    cost_basis
                } else {
                    cost_basis
                        .checked_mul(volume)
                        .ok_or_else(|| LabError::DataCorrupt("removed basis overflow".into()))?
                        / quantity
                };
                let realized_pnl = funds
                    .checked_sub(removed_basis)
                    .ok_or_else(|| LabError::DataCorrupt("realized price pnl overflow".into()))?;
                cumulative_realized_pnl = cumulative_realized_pnl
                    .checked_add(realized_pnl)
                    .ok_or_else(|| {
                        LabError::DataCorrupt("cumulative realized pnl overflow".into())
                    })?;
                let remaining = quantity - volume;
                if remaining == Decimal::ZERO {
                    quantity = Decimal::ZERO;
                    cost_basis = Decimal::ZERO;
                    allocated_entry_fee = Decimal::ZERO;
                    opened = None;
                    reference = None;
                    episode_fill_count = 0;
                    episode_buy_fill_count = 0;
                    episode_sell_fill_count = 0;
                    last_fill = None;
                } else {
                    cost_basis = cost_basis.checked_mul(remaining).ok_or_else(|| {
                        LabError::DataCorrupt("fill cost basis scaling overflow".into())
                    })? / quantity;
                    allocated_entry_fee =
                        allocated_entry_fee.checked_mul(remaining).ok_or_else(|| {
                            LabError::DataCorrupt("fill entry fee scaling overflow".into())
                        })? / quantity;
                    quantity = remaining;
                    episode_fill_count = episode_fill_count.saturating_add(1);
                    episode_sell_fill_count = episode_sell_fill_count.saturating_add(1);
                    last_fill = Some((backcraft_contracts::Side::Sell, price, volume, at));
                }
            }
            "RELEASE" => {
                if volume > quantity {
                    return Err(LabError::DataCorrupt(
                        "a position release exceeds the owned position".into(),
                    ));
                }
                // The released part's basis leaves the strategy's books
                // without a realized result; the coins become the user's own.
                let remaining = quantity - volume;
                if remaining == Decimal::ZERO {
                    quantity = Decimal::ZERO;
                    cost_basis = Decimal::ZERO;
                    allocated_entry_fee = Decimal::ZERO;
                    opened = None;
                    reference = None;
                    episode_fill_count = 0;
                    episode_buy_fill_count = 0;
                    episode_sell_fill_count = 0;
                    last_fill = None;
                } else {
                    cost_basis = cost_basis.checked_mul(remaining).ok_or_else(|| {
                        LabError::DataCorrupt("released cost basis scaling overflow".into())
                    })? / quantity;
                    allocated_entry_fee =
                        allocated_entry_fee.checked_mul(remaining).ok_or_else(|| {
                            LabError::DataCorrupt("released entry fee scaling overflow".into())
                        })? / quantity;
                    quantity = remaining;
                }
            }
            other => return Err(LabError::DataCorrupt(format!("unknown fill side {other}"))),
        }
    }
    if observed_qty < quantity {
        return Err(LabError::Conflict(format!(
            "manual account divergence for {}: venue base balance is lower than strategy-acquired fills (venue: {observed_qty}, fills: {quantity})",
            market.code()
        )));
    }
    let user_held_qty = observed_qty - quantity;
    let strategy_qty = quantity;
    let pending_order_count: u64 = connection
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE account_identity=?1 AND market=?2 \
             AND state NOT IN ('FILLED','CANCELLED','REJECTED')",
            params![account_identity, market.code()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(sql_error)
        .and_then(from_sql_u64)?;
    let execution = if quantity > Decimal::ZERO || pending_order_count > 0 {
        Some(backcraft_engine::strategy::ExecutionContextSnapshot {
            episode_fill_count,
            episode_buy_fill_count,
            episode_sell_fill_count,
            last_fill_price: last_fill
                .map(|(_, p, _, _)| backcraft_contracts::PriceKrw::new(p))
                .transpose()?,
            last_fill_qty: last_fill
                .map(|(_, _, q, _)| AssetQuantity::new(q))
                .transpose()?,
            last_fill_at: last_fill.map(|(_, _, _, t)| t),
            last_fill_side: last_fill.map(|(s, _, _, _)| s),
            has_pending_order: pending_order_count > 0,
            pending_remaining_notional_krw: QuoteAmount::new(Decimal::ZERO)?,
            pending_partially_filled: false,
        })
    } else {
        None
    };
    let average_entry_price = if quantity > Decimal::ZERO && cost_basis > Decimal::ZERO {
        Some(backcraft_contracts::PriceKrw::new(
            (cost_basis / quantity).round_dp(8),
        )?)
    } else {
        None
    };
    Ok(AccountMarketEpisodeFacts {
        opened_at: opened,
        average_entry_price_krw: average_entry_price,
        strategy_reference_price_krw: reference,
        price_basis_krw: cost_basis,
        allocated_entry_fee_krw: allocated_entry_fee,
        cumulative_realized_pnl_krw: cumulative_realized_pnl,
        cumulative_fees_krw: cumulative_fees,
        last_ask_fee_rate,
        execution,
        strategy_qty,
        user_held_qty,
    })
}

impl Store {
    /// Resolve actual position context from one account snapshot plus unique exchange fills.
    /// Any unowned balance divergence or missing session mark blocks evaluation; an unpriced
    /// non-session account asset leaves `equity_krw` as `None` so new entries fail closed while
    /// recovery, risk-reducing exits, and hard stops continue.
    ///
    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[allow(clippy::too_many_lines)] // Snapshot, all-currency valuation and fill-episode consistency are one position-read authority.
    pub fn automation_account_position(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        mark: backcraft_contracts::PriceKrw,
        now: UtcTimestamp,
    ) -> Result<backcraft_engine::automation::AutomationAccountPosition, LabError> {
        let (account_identity, mode, market, risk_json) = self
            .connection
            .query_row(
                "SELECT account_identity,mode,market,risk_json FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?,row.get::<_, String>(2)?,row.get::<_, String>(3)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown automation session".into()))?;
        let mode = parse_mode(&mode)?;
        let market = MarketId::parse_upbit(&market)?;
        let risk: AutomationRiskPolicy = serde_json::from_str(&risk_json).map_err(json_error)?;
        let snapshot = self
            .connection
            .query_row(
                "SELECT observed_at_utc,source_mode,balances_json FROM automation_account_snapshots \
                 WHERE account_identity=?1 ORDER BY snapshot_sequence DESC LIMIT 1",
                [&account_identity],
                |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::BlockedEvidence("no complete account snapshot is available".into()))?;
        let observed_at = UtcTimestamp::parse_rfc3339(&snapshot.0)?;
        if parse_mode(&snapshot.1)? != mode
            || observed_at > now
            || (now.0 - observed_at.0).num_seconds() > i64::from(risk.max_balance_age_seconds)
        {
            return Err(LabError::BlockedEvidence(
                "account snapshot source or freshness does not satisfy the frozen risk policy"
                    .into(),
            ));
        }
        let balances: Vec<UpbitAccountBalance> =
            serde_json::from_str(&snapshot.2).map_err(json_error)?;
        validate_account_balance_ledger(
            &self.connection,
            &account_identity,
            observed_at,
            &balances,
        )?;
        for balance in &balances {
            if balance.currency == "KRW" || balance.currency == market.base.code() {
                continue;
            }
            let Ok(other_market) = MarketId::parse_upbit(&format!("KRW-{}", balance.currency))
            else {
                continue;
            };
            let has_automation_activity: bool = self
                .connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM automation_orders WHERE account_identity=?1 AND market=?2)",
                    params![account_identity, other_market.code()],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            if has_automation_activity {
                let quantity = balance.balance.checked_add(balance.locked).ok_or_else(|| {
                    LabError::DataCorrupt("account currency total exceeds decimal capacity".into())
                })?;
                let _ = account_market_episode(
                    &self.connection,
                    &account_identity,
                    &other_market,
                    quantity,
                )?;
            }
        }
        let base = balances
            .iter()
            .find(|row| row.currency == market.base.code());
        let venue_qty = if let Some(base) = base {
            base.balance.checked_add(base.locked).ok_or_else(|| {
                LabError::DataCorrupt("base account total exceeds decimal capacity".into())
            })?
        } else {
            Decimal::ZERO
        };
        let episode =
            account_market_episode(&self.connection, &account_identity, &market, venue_qty)?;
        let episode_opened_at = episode.opened_at;
        let actual_qty = episode.strategy_qty;
        let mut equity = Decimal::ZERO;
        let mut all_other_assets_valued = true;
        for balance in &balances {
            let quantity = balance.balance.checked_add(balance.locked).ok_or_else(|| {
                LabError::DataCorrupt("account currency total exceeds decimal capacity".into())
            })?;
            if quantity == Decimal::ZERO {
                continue;
            }
            let value = if balance.currency == "KRW" {
                quantity
            } else if balance.currency == market.base.code() {
                quantity.checked_mul(mark.get()).ok_or_else(|| {
                    LabError::DataCorrupt("market position value exceeds decimal capacity".into())
                })?
            } else {
                match MarketId::parse_upbit(&format!("KRW-{}", balance.currency)).and_then(
                    |other_market| {
                        self.latest_account_market_mark(
                            &account_identity,
                            &other_market,
                            now,
                            risk.max_feed_age_seconds,
                        )
                    },
                ) {
                    Ok(other_mark) => quantity.checked_mul(other_mark).ok_or_else(|| {
                        LabError::BlockedEvidence(
                            "other account asset value exceeds decimal capacity".into(),
                        )
                    })?,
                    Err(LabError::BlockedEvidence(_) | LabError::InvalidConfig(_)) => {
                        all_other_assets_valued = false;
                        Decimal::ZERO
                    }
                    Err(error) => return Err(error),
                }
            };
            equity = equity.checked_add(value).ok_or_else(|| {
                LabError::DataCorrupt("account equity exceeds decimal capacity".into())
            })?;
        }
        if actual_qty > Decimal::ZERO && episode_opened_at.is_none() {
            return Err(LabError::Conflict(
                "account holds unowned base inventory with no durable automation fill episode"
                    .into(),
            ));
        }
        if actual_qty == Decimal::ZERO && episode_opened_at.is_some() {
            return Err(LabError::DataCorrupt(
                "fill ledger episode remains open while exchange account is flat".into(),
            ));
        }
        let position_value_krw = actual_qty.checked_mul(mark.get()).ok_or_else(|| {
            LabError::DataCorrupt("position value exceeds decimal capacity".into())
        })?;
        let actual_weight = if equity == Decimal::ZERO {
            backcraft_contracts::Weight::new(Decimal::ZERO)?
        } else {
            backcraft_contracts::Weight::new(position_value_krw / equity)?
        };
        let (cash_free_krw, cash_locked_krw) = balances
            .iter()
            .find(|row| row.currency == "KRW")
            .map_or((Decimal::ZERO, Decimal::ZERO), |row| {
                (row.balance, row.locked)
            });
        let cash_total_krw = cash_free_krw
            .checked_add(cash_locked_krw)
            .ok_or_else(|| LabError::DataCorrupt("KRW balance total overflow".into()))?;
        // Admission funds a bid from exactly this amount; see
        // `load_account_reservation_facts` and `capital_allocation`.
        let (reserved_quote_krw, _, _) = reservation_totals_for_admission(
            &self.connection,
            &account_identity,
            market.base.code(),
        )?;
        let unreserved_krw = capital_allocation::effective_session_unreserved_quote_in_tx(
            &self.connection,
            &account_identity,
            mode,
            session_id,
            cash_free_krw,
            reserved_quote_krw,
            now,
        )?;
        let accounting = if actual_qty > Decimal::ZERO {
            let price_basis_krw = episode.price_basis_krw;
            if price_basis_krw <= Decimal::ZERO {
                return Err(LabError::DataCorrupt(
                    "filled account position has non-positive cost basis".into(),
                ));
            }
            let allocated_entry_fee_krw = episode.allocated_entry_fee_krw;
            let total_cost_basis_krw = price_basis_krw
                .checked_add(allocated_entry_fee_krw)
                .ok_or_else(|| LabError::DataCorrupt("total cost basis overflow".into()))?;
            let avg_entry_price_krw =
                backcraft_contracts::PriceKrw::new(price_basis_krw / actual_qty)?;
            let avg_cost_price_krw =
                backcraft_contracts::PriceKrw::new(total_cost_basis_krw / actual_qty)?;
            let gross_unrealized_pnl_krw = position_value_krw
                .checked_sub(price_basis_krw)
                .ok_or_else(|| LabError::DataCorrupt("gross unrealized pnl overflow".into()))?;
            let net_unrealized_pnl_krw = position_value_krw
                .checked_sub(total_cost_basis_krw)
                .ok_or_else(|| LabError::DataCorrupt("net unrealized pnl overflow".into()))?;
            let ask_fee_rate = episode
                .last_ask_fee_rate
                .unwrap_or_else(|| Decimal::new(5, 4));
            let estimated_exit_fee_krw = position_value_krw
                .checked_mul(ask_fee_rate)
                .ok_or_else(|| LabError::DataCorrupt("estimated exit fee overflow".into()))?;
            let estimated_liquidation_net_pnl_krw = position_value_krw
                .checked_sub(estimated_exit_fee_krw)
                .and_then(|value| value.checked_sub(total_cost_basis_krw))
                .ok_or_else(|| {
                    LabError::DataCorrupt("estimated liquidation net pnl overflow".into())
                })?;
            Some(backcraft_engine::strategy::PositionAccountingSnapshot {
                avg_entry_price_krw,
                avg_cost_price_krw,
                price_basis_krw: QuoteAmount::new(price_basis_krw)?,
                allocated_entry_fee_krw: QuoteAmount::new(allocated_entry_fee_krw)?,
                allocated_entry_embedded_cost_krw: QuoteAmount::new(Decimal::ZERO)?,
                total_cost_basis_krw: QuoteAmount::new(total_cost_basis_krw)?,
                position_value_krw: QuoteAmount::new(position_value_krw)?,
                gross_unrealized_pnl_krw: backcraft_contracts::SignedAmount::new(
                    gross_unrealized_pnl_krw,
                )?,
                net_unrealized_pnl_krw: backcraft_contracts::SignedAmount::new(
                    net_unrealized_pnl_krw,
                )?,
                estimated_exit_price_krw: mark,
                estimated_exit_notional_krw: QuoteAmount::new(position_value_krw)?,
                estimated_exit_fee_krw: QuoteAmount::new(estimated_exit_fee_krw)?,
                estimated_exit_embedded_cost_krw: QuoteAmount::new(Decimal::ZERO)?,
                estimated_liquidation_net_pnl_krw: backcraft_contracts::SignedAmount::new(
                    estimated_liquidation_net_pnl_krw,
                )?,
                cash_total_krw: QuoteAmount::new(cash_total_krw)?,
                cash_free_krw: QuoteAmount::new(cash_free_krw)?,
                cash_locked_krw: QuoteAmount::new(cash_locked_krw)?,
                equity_krw: QuoteAmount::new(equity)?,
                cumulative_realized_pnl_krw: backcraft_contracts::SignedAmount::new(
                    episode.cumulative_realized_pnl_krw,
                )?,
                cumulative_fees_krw: QuoteAmount::new(episode.cumulative_fees_krw)?,
            })
        } else {
            None
        };
        let protection = (actual_qty > Decimal::ZERO)
            .then(|| episode.protection(risk.hard_stop_loss_bps, Some(mark)))
            .transpose()?;
        Ok(backcraft_engine::automation::AutomationAccountPosition {
            actual_qty: AssetQuantity::new(actual_qty)?,
            actual_weight,
            equity_krw: all_other_assets_valued
                .then(|| QuoteAmount::new(equity))
                .transpose()?,
            unreserved_krw: QuoteAmount::new(unreserved_krw)?,
            episode_opened_at,
            account_observed_at: observed_at,
            execution: episode.execution,
            accounting,
            protection,
        })
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    pub fn automation_session_stop_facts(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
    ) -> Result<AutomationSessionStopFacts, LabError> {
        const MAX_STOP_REPORT_ORDERS: u32 = 500;
        let (account_identity, market_code): (String, String) = self
            .connection
            .query_row(
                "SELECT account_identity, market FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(sql_error)?;
        let market = MarketId::parse_upbit(&market_code)?;
        let orders = load_session_orders(
            &self.connection,
            session_id,
            MAX_STOP_REPORT_ORDERS + 1,
            0,
            false,
        )?;
        if u32::try_from(orders.len()).is_ok_and(|len| len > MAX_STOP_REPORT_ORDERS) {
            return Err(LabError::ResourceLimit(
                "stop report exceeds the unresolved order readback limit".into(),
            ));
        }

        let snapshot = self
            .connection
            .query_row(
                "SELECT observed_at_utc,balances_json FROM automation_account_snapshots \
                 WHERE account_identity=?1 ORDER BY snapshot_sequence DESC LIMIT 1",
                [&account_identity],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?;
        let venue_qty = if let Some((observed_at, json)) = snapshot {
            let latest_fill_recorded_at: Option<String> = self
                .connection
                .query_row(
                    "SELECT MAX(f.created_at_utc) FROM automation_fills f \
                     JOIN automation_orders o USING(client_identifier) \
                     WHERE o.account_identity=?1 AND f.market=?2",
                    params![account_identity, market.code()],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            // Persisted clocks have one-second precision, so equal clocks
            // cannot prove that the snapshot already includes the fill.
            if latest_fill_recorded_at.is_some_and(|fill_at| fill_at >= observed_at) {
                return Ok((orders, None, None));
            }
            let balances: Vec<backcraft_upbit::upbit::client::UpbitAccountBalance> =
                serde_json::from_str(&json).map_err(json_error)?;
            Some(
                match balances.iter().find(|b| b.currency == market.base.code()) {
                    Some(balance) => {
                        balance.balance.checked_add(balance.locked).ok_or_else(|| {
                            LabError::DataCorrupt("stop report venue quantity overflow".into())
                        })?
                    }
                    None => Decimal::ZERO,
                },
            )
        } else {
            None
        };
        let Some(venue_qty) = venue_qty else {
            return Ok((orders, None, None));
        };
        match account_market_episode(&self.connection, &account_identity, &market, venue_qty) {
            Ok(episode) => Ok((
                orders,
                Some(episode.strategy_qty),
                Some(episode.user_held_qty),
            )),
            Err(LabError::Conflict(_)) => Ok((orders, None, None)),
            Err(error) => Err(error),
        }
    }
}
