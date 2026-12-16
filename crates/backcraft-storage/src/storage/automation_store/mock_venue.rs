//! Deterministic mock venue wallet, genesis checks and simulated order application.

#[cfg(any(test, feature = "test-support"))]
use super::json_error;
use super::{Store, parse_decimal, sql_error};
#[cfg(any(test, feature = "test-support"))]
use backcraft_contracts::{
    AutomationOrderIdentifier, AutomationOrderKind, AutomationOrderRequest, MarketId, UtcTimestamp,
};
use backcraft_contracts::{ContentHash, LabError};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
#[cfg(any(test, feature = "test-support"))]
use backcraft_upbit::upbit::client::{UpbitOrderChance, UpbitOrderDetail};
use rusqlite::Transaction;
#[cfg(any(test, feature = "test-support"))]
use rusqlite::{OptionalExtension, params};
use rust_decimal::Decimal;

pub(super) fn load_mock_venue_balances(
    transaction: &Transaction<'_>,
) -> Result<Vec<UpbitAccountBalance>, LabError> {
    let mut statement = transaction
        .prepare(
            "SELECT currency,balance,locked,avg_buy_price,avg_buy_price_modified,unit_currency \
             FROM automation_mock_venue_accounts ORDER BY currency",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(sql_error)?;
    rows.map(|row| {
        let (currency, balance, locked, avg_buy_price, modified, unit_currency) =
            row.map_err(sql_error)?;
        Ok(UpbitAccountBalance {
            currency,
            balance: parse_decimal(&balance)?,
            locked: parse_decimal(&locked)?,
            avg_buy_price: parse_decimal(&avg_buy_price)?,
            avg_buy_price_modified: modified,
            unit_currency,
        })
    })
    .collect::<Result<Vec<_>, LabError>>()
}

pub(super) fn mock_account_snapshot_matches(
    transaction: &Transaction<'_>,
    balances: &[UpbitAccountBalance],
) -> Result<bool, LabError> {
    let mut venue_balances = load_mock_venue_balances(transaction)?;
    let mut snapshot_balances = balances.to_vec();
    venue_balances.sort_by(|lhs, rhs| lhs.currency.cmp(&rhs.currency));
    snapshot_balances.sort_by(|lhs, rhs| lhs.currency.cmp(&rhs.currency));
    Ok(ContentHash::of_value(&venue_balances)? == ContentHash::of_value(&snapshot_balances)?)
}

pub(super) fn mock_venue_has_any_trade(transaction: &Transaction<'_>) -> Result<bool, LabError> {
    transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_mock_venue_trades)",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)
}

pub(super) fn mock_wallet_matches_genesis(transaction: &Transaction<'_>) -> Result<bool, LabError> {
    let mut statement = transaction
        .prepare(
            "SELECT currency,balance,locked,avg_buy_price,avg_buy_price_modified,unit_currency \
             FROM automation_mock_venue_accounts ORDER BY currency",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, bool>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(sql_error)?;
    let actual = rows
        .map(|row| {
            let (currency, balance, locked, average, modified, unit) = row.map_err(sql_error)?;
            Ok(UpbitAccountBalance {
                currency,
                balance: parse_decimal(&balance)?,
                locked: parse_decimal(&locked)?,
                avg_buy_price: parse_decimal(&average)?,
                avg_buy_price_modified: modified,
                unit_currency: unit,
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    let expected = [
        ("BTC", Decimal::ZERO),
        ("ETH", Decimal::ZERO),
        ("KRW", Decimal::from(10_000_000)),
        ("XRP", Decimal::ZERO),
    ]
    .into_iter()
    .map(|(currency, amount)| UpbitAccountBalance {
        currency: currency.into(),
        balance: amount,
        locked: Decimal::ZERO,
        avg_buy_price: Decimal::ZERO,
        avg_buy_price_modified: false,
        unit_currency: "KRW".into(),
    })
    .collect::<Vec<_>>();
    Ok(ContentHash::of_value(&actual)? == ContentHash::of_value(&expected)?)
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub(super) struct MockAccount {
    pub(super) balance: Decimal,
    pub(super) locked: Decimal,
    pub(super) avg_buy_price: Decimal,
    pub(super) avg_buy_price_modified: bool,
    unit_currency: String,
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn read_mock_account(
    transaction: &Transaction<'_>,
    currency: &str,
) -> Result<MockAccount, LabError> {
    let row = transaction
        .query_row(
            "SELECT balance,locked,avg_buy_price,avg_buy_price_modified,unit_currency \
             FROM automation_mock_venue_accounts WHERE currency=?1",
            [currency],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some(row) = row else {
        if currency != "KRW" && backcraft_contracts::Asset::new(currency).is_ok() {
            return Ok(MockAccount {
                balance: Decimal::ZERO,
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            });
        }
        return Err(LabError::DataCorrupt(format!(
            "mock account lacks currency {currency}"
        )));
    };
    Ok(MockAccount {
        balance: parse_decimal(&row.0)?,
        locked: parse_decimal(&row.1)?,
        avg_buy_price: parse_decimal(&row.2)?,
        avg_buy_price_modified: row.3,
        unit_currency: row.4,
    })
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn write_mock_account(
    transaction: &Transaction<'_>,
    currency: &str,
    account: &MockAccount,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    if account.balance < Decimal::ZERO || account.locked < Decimal::ZERO {
        return Err(LabError::AccountingInvariant(
            "mock venue account would become negative".into(),
        ));
    }
    transaction
        .execute(
            "INSERT INTO automation_mock_venue_accounts(\
                 currency,balance,locked,avg_buy_price,avg_buy_price_modified,unit_currency,updated_at_utc\
             ) VALUES (?7,?1,?2,?3,?4,?5,?6) \
             ON CONFLICT(currency) DO UPDATE SET \
                 balance=excluded.balance,\
                 locked=excluded.locked,\
                 avg_buy_price=excluded.avg_buy_price,\
                 avg_buy_price_modified=excluded.avg_buy_price_modified,\
                 unit_currency=excluded.unit_currency,\
                 updated_at_utc=excluded.updated_at_utc",
            params![
                account.balance.to_string(),
                account.locked.to_string(),
                account.avg_buy_price.to_string(),
                account.avg_buy_price_modified,
                account.unit_currency,
                now.to_rfc3339(),
                currency,
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
fn adjust_mock_account(
    transaction: &Transaction<'_>,
    currency: &str,
    balance_delta: Decimal,
    locked_delta: Decimal,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let mut account = read_mock_account(transaction, currency)?;
    account.balance = account.balance.checked_add(balance_delta).ok_or_else(|| {
        LabError::AccountingInvariant("mock account balance exceeds decimal capacity".into())
    })?;
    account.locked = account.locked.checked_add(locked_delta).ok_or_else(|| {
        LabError::AccountingInvariant("mock account lock exceeds decimal capacity".into())
    })?;
    write_mock_account(transaction, currency, &account, now)
}

#[cfg(any(test, feature = "test-support"))]
#[allow(clippy::too_many_lines)] // Mock exchange state and its account balances update atomically as one venue fact.
fn mock_prepare_and_apply_order(
    transaction: &Transaction<'_>,
    request: &AutomationOrderRequest,
    decision_mark: backcraft_contracts::PriceKrw,
    now: UtcTimestamp,
) -> Result<UpbitOrderDetail, LabError> {
    const FEE_RATE: Decimal = Decimal::from_parts(5, 0, 0, false, 4);
    const MIN_NOTIONAL: Decimal = Decimal::from_parts(5_000, 0, 0, false, 0);
    const MAX_NOTIONAL: Decimal = Decimal::from_parts(1_000_000_000, 0, 0, false, 0);
    let mark = decision_mark.get();
    let market = request.market.code();
    let base = request.market.base.code().to_owned();
    let (side, order_type, requested_price, requested_volume, budget) = match &request.order {
        AutomationOrderKind::Limit { volume, price } => (
            request.side,
            "limit",
            Some(price.get()),
            Some(volume.get()),
            None,
        ),
        AutomationOrderKind::MarketBuy { budget } => (
            backcraft_contracts::AutomationSide::Bid,
            "price",
            Some(budget.get()),
            None,
            Some(budget.get()),
        ),
        AutomationOrderKind::MarketSell { volume } => (
            backcraft_contracts::AutomationSide::Ask,
            "market",
            None,
            Some(volume.get()),
            None,
        ),
    };
    let side_text = match side {
        backcraft_contracts::AutomationSide::Bid => "bid",
        backcraft_contracts::AutomationSide::Ask => "ask",
    };
    let limit_notional = match (requested_price, requested_volume, budget) {
        (Some(price), Some(volume), _) => price.checked_mul(volume),
        (Some(price), None, Some(_)) => Some(price),
        (None, Some(volume), None) => mark.checked_mul(volume),
        _ => None,
    }
    .ok_or_else(|| LabError::AccountingInvariant("mock order notional overflow".into()))?;
    if limit_notional < MIN_NOTIONAL || limit_notional > MAX_NOTIONAL {
        return Err(LabError::InvalidConfig(
            "mock venue order is outside its explicit 5,000..=1,000,000,000 KRW rule".into(),
        ));
    }
    let limit_price = requested_price.filter(|_| order_type == "limit");
    let marketable = match (side, limit_price) {
        (backcraft_contracts::AutomationSide::Bid, Some(price)) => mark <= price,
        (backcraft_contracts::AutomationSide::Ask, Some(price)) => mark >= price,
        (_, None) => true,
    };
    let fill_price = mark;
    let mut fill_volume = requested_volume.unwrap_or(Decimal::ZERO);
    if let Some(budget) = budget {
        fill_volume =
            (budget / mark).round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero);
        if fill_volume <= Decimal::ZERO {
            return Err(LabError::InvalidConfig(
                "mock market-buy budget rounds to zero base volume".into(),
            ));
        }
    }
    if !marketable && requested_volume.is_none() {
        return Err(LabError::Internal(
            "mock market order cannot be non-marketable".into(),
        ));
    }
    let filled = marketable;
    let funds = if filled {
        fill_price
            .checked_mul(fill_volume)
            .ok_or_else(|| LabError::AccountingInvariant("mock fill notional overflow".into()))?
    } else {
        limit_notional
    };
    if filled && (funds < MIN_NOTIONAL || funds > MAX_NOTIONAL) {
        return Err(LabError::InvalidConfig(
            "mock fill is outside its explicit venue notional bounds".into(),
        ));
    }
    let fee_basis = if filled { funds } else { limit_notional };
    let fee = fee_basis
        .checked_mul(FEE_RATE)
        .ok_or_else(|| LabError::AccountingInvariant("mock fee calculation overflow".into()))?;
    let mut locked_amount = Decimal::ZERO;

    if side == backcraft_contracts::AutomationSide::Bid {
        let mut quote = read_mock_account(transaction, "KRW")?;
        if filled {
            let debit = funds
                .checked_add(fee)
                .ok_or_else(|| LabError::AccountingInvariant("mock buy debit overflow".into()))?;
            if quote.balance < debit {
                return Err(LabError::InvalidConfig(
                    "mock venue has insufficient KRW".into(),
                ));
            }
            quote.balance -= debit;
            let mut asset = read_mock_account(transaction, &base)?;
            let prior_total = asset.balance.checked_add(asset.locked).ok_or_else(|| {
                LabError::AccountingInvariant("mock base balance overflow".into())
            })?;
            let cost_basis = asset
                .avg_buy_price
                .checked_mul(prior_total)
                .and_then(|value| value.checked_add(funds))
                .ok_or_else(|| {
                    LabError::AccountingInvariant("mock average price overflow".into())
                })?;
            let new_total = prior_total
                .checked_add(fill_volume)
                .ok_or_else(|| LabError::AccountingInvariant("mock base total overflow".into()))?;
            asset.balance = asset.balance.checked_add(fill_volume).ok_or_else(|| {
                LabError::AccountingInvariant("mock base free balance overflow".into())
            })?;
            asset.avg_buy_price = cost_basis.checked_div(new_total).ok_or_else(|| {
                LabError::AccountingInvariant("mock average price division failed".into())
            })?;
            asset.avg_buy_price_modified = false;
            write_mock_account(transaction, &base, &asset, now)?;
        } else {
            locked_amount = limit_notional.checked_add(fee).ok_or_else(|| {
                LabError::AccountingInvariant("mock limit reserve overflow".into())
            })?;
            if quote.balance < locked_amount {
                return Err(LabError::InvalidConfig(
                    "mock venue has insufficient KRW".into(),
                ));
            }
            quote.balance -= locked_amount;
            quote.locked = quote.locked.checked_add(locked_amount).ok_or_else(|| {
                LabError::AccountingInvariant("mock KRW locked amount overflow".into())
            })?;
        }
        write_mock_account(transaction, "KRW", &quote, now)?;
    } else {
        let mut asset = read_mock_account(transaction, &base)?;
        if filled {
            if asset.balance < fill_volume {
                return Err(LabError::InvalidConfig(
                    "mock venue has insufficient base asset".into(),
                ));
            }
            asset.balance -= fill_volume;
            if asset.balance + asset.locked == Decimal::ZERO {
                asset.avg_buy_price = Decimal::ZERO;
            }
            write_mock_account(transaction, &base, &asset, now)?;
            let net = funds.checked_sub(fee).ok_or_else(|| {
                LabError::AccountingInvariant("mock sell fee exceeds proceeds".into())
            })?;
            adjust_mock_account(transaction, "KRW", net, Decimal::ZERO, now)?;
        } else {
            if asset.balance < fill_volume {
                return Err(LabError::InvalidConfig(
                    "mock venue has insufficient base asset".into(),
                ));
            }
            asset.balance -= fill_volume;
            asset.locked = asset.locked.checked_add(fill_volume).ok_or_else(|| {
                LabError::AccountingInvariant("mock base locked amount overflow".into())
            })?;
            write_mock_account(transaction, &base, &asset, now)?;
            locked_amount = fill_volume;
        }
    }

    let identifier_digest = ContentHash::of_bytes(request.client_identifier.as_str().as_bytes());
    let uuid = format!("mock-order-{}", &identifier_digest.as_str()[..24]);
    let state = if filled { "done" } else { "wait" };
    let executed = if filled { fill_volume } else { Decimal::ZERO };
    let remaining = if filled {
        Decimal::ZERO
    } else {
        requested_volume.unwrap_or(fill_volume)
    };
    let paid_fee = if filled { fee } else { Decimal::ZERO };
    let (reserved_fee, remaining_fee) = if side_text == "ask" {
        // Upbit locks only base volume for sells; the fee is accrued from
        // proceeds after execution and never appears as a reserved fee.
        (Decimal::ZERO, Decimal::ZERO)
    } else {
        (fee, if filled { Decimal::ZERO } else { fee })
    };
    let trade = if filled {
        let trade_digest = ContentHash::of_bytes(
            format!("mock-trade:{}", request.client_identifier.as_str()).as_bytes(),
        );
        Some(serde_json::json!({
            "market": market,
            "uuid": format!("mock-trade-{}", &trade_digest.as_str()[..24]),
            "price": fill_price.to_string(),
            "volume": fill_volume.to_string(),
            "funds": funds.to_string(),
            "trend": "even",
            "created_at": now.to_rfc3339(),
            "side": side_text
        }))
    } else {
        None
    };
    let detail = UpbitOrderDetail {
        uuid,
        identifier: Some(request.client_identifier.as_str().to_owned()),
        side: side_text.to_owned(),
        ord_type: order_type.to_owned(),
        price: requested_price,
        state: state.to_owned(),
        market,
        created_at: now.to_rfc3339(),
        volume: Some(fill_volume),
        remaining_volume: Some(remaining),
        reserved_fee: Some(reserved_fee),
        remaining_fee: Some(remaining_fee),
        paid_fee: Some(paid_fee),
        locked: Some(locked_amount),
        executed_volume: Some(executed),
        trades_count: Some(u64::from(trade.is_some())),
        trades: trade.into_iter().collect(),
    };
    Ok(detail)
}

impl Store {
    /// Initialize the durable mock venue exactly once for this database root.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_seed_mock_venue(&mut self, now: UtcTimestamp) -> Result<(), LabError> {
        let exists = self
            .connection
            .query_row(
                "SELECT 1 FROM automation_mock_venue_seed WHERE singleton=1",
                [],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?
            .is_some();
        if exists {
            return Ok(());
        }
        let transaction = self.connection.transaction().map_err(sql_error)?;
        transaction
            .execute(
                "INSERT INTO automation_mock_venue_seed(singleton,seed_version,created_at_utc) VALUES (1,1,?1)",
                [now.to_rfc3339()],
            )
            .map_err(sql_error)?;
        for (currency, balance, unit) in [
            ("KRW", "10000000", "KRW"),
            ("BTC", "0", "KRW"),
            ("ETH", "0", "KRW"),
            ("XRP", "0", "KRW"),
        ] {
            transaction
                .execute(
                    "INSERT INTO automation_mock_venue_accounts(\
                         currency,balance,locked,avg_buy_price,avg_buy_price_modified,unit_currency,updated_at_utc\
                     ) VALUES (?1,?2,'0','0',0,?3,?4)",
                    params![currency, balance, unit, now.to_rfc3339()],
                )
                .map_err(sql_error)?;
        }
        transaction.commit().map_err(sql_error)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_mock_venue_accounts(&self) -> Result<Vec<UpbitAccountBalance>, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT currency,balance,locked,avg_buy_price,avg_buy_price_modified,unit_currency \
                 FROM automation_mock_venue_accounts ORDER BY currency ASC",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(sql_error)?;
        rows.map(|row| {
            let (currency, balance, locked, avg_buy_price, avg_buy_price_modified, unit_currency) =
                row.map_err(sql_error)?;
            Ok(UpbitAccountBalance {
                currency,
                balance: parse_decimal(&balance)?,
                locked: parse_decimal(&locked)?,
                avg_buy_price: parse_decimal(&avg_buy_price)?,
                avg_buy_price_modified,
                unit_currency,
            })
        })
        .collect()
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_mock_order_chance(
        &self,
        market: &MarketId,
    ) -> Result<UpbitOrderChance, LabError> {
        let code = market.code();
        let base_currency = market.base.code();
        let accounts = self.automation_mock_venue_accounts()?;
        let quote = accounts.iter().find(|row| row.currency == "KRW");
        let base = accounts.iter().find(|row| row.currency == base_currency);
        let account_json = |balance: Option<&UpbitAccountBalance>, currency: &str| match balance {
            Some(row) => {
                serde_json::json!({
                    "currency": row.currency,
                    "balance": row.balance.to_string(),
                    "locked": row.locked.to_string(),
                    "avg_buy_price": row.avg_buy_price.to_string(),
                    "avg_buy_price_modified": row.avg_buy_price_modified,
                    "unit_currency": row.unit_currency
                })
            }
            None => {
                serde_json::json!({
                    "currency":currency,"balance":"0","locked":"0","avg_buy_price":"0",
                    "avg_buy_price_modified":false,"unit_currency":"KRW"
                })
            }
        };
        Ok(UpbitOrderChance {
            bid_fee: Decimal::new(5, 4),
            ask_fee: Decimal::new(5, 4),
            maker_bid_fee: Some(Decimal::new(5, 4)),
            maker_ask_fee: Some(Decimal::new(5, 4)),
            market: serde_json::json!({
                "id": code,
                "name": format!("{base_currency}/KRW"),
                "order_sides": ["bid", "ask"],
                "bid_types": ["limit", "price"],
                "ask_types": ["limit", "market"],
                "bid": {"currency":"KRW","min_total":"5000","price_unit":null},
                "ask": {"currency":base_currency,"min_total":"5000","price_unit":null},
                "max_total":"1000000000",
                "state":"active"
            }),
            bid_account: Some(account_json(quote, "KRW")),
            ask_account: Some(account_json(base, base_currency)),
        })
    }

    /// Persist one mock order effect atomically with the mock account and trade facts.
    /// Reusing an identifier with the same request is a readback; changed payload is a conflict.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_mock_submit_order(
        &mut self,
        request: &AutomationOrderRequest,
        decision_mark: backcraft_contracts::PriceKrw,
        now: UtcTimestamp,
    ) -> Result<UpbitOrderDetail, LabError> {
        request.validate()?;
        let digest = ContentHash::of_value(request)?.to_string();
        let transaction = self.connection.transaction().map_err(sql_error)?;
        if let Some((existing_digest, detail_json)) = transaction
            .query_row(
                "SELECT i.request_digest,o.detail_json FROM automation_mock_venue_identifiers i \
                 JOIN automation_mock_venue_orders o USING(client_identifier) WHERE i.client_identifier=?1",
                [request.client_identifier.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?
        {
            if existing_digest != digest {
                return Err(LabError::Conflict(
                    "mock venue identifier was reused with different order terms".into(),
                ));
            }
            return serde_json::from_str(&detail_json).map_err(json_error);
        }
        let seeded = transaction
            .query_row(
                "SELECT 1 FROM automation_mock_venue_seed WHERE singleton=1",
                [],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?
            .is_some();
        if !seeded {
            return Err(LabError::DataCorrupt(
                "durable mock venue is not initialized".into(),
            ));
        }
        let result = mock_prepare_and_apply_order(&transaction, request, decision_mark, now)?;
        transaction
            .execute(
                "INSERT INTO automation_mock_venue_identifiers(client_identifier,request_digest,venue_uuid,created_at_utc) \
                 VALUES (?1,?2,?3,?4)",
                params![
                    request.client_identifier.as_str(),
                    digest,
                    result.uuid,
                    now.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        let detail_json = serde_json::to_string(&result).map_err(json_error)?;
        transaction
            .execute(
                "INSERT INTO automation_mock_venue_orders(client_identifier,venue_uuid,detail_json,updated_at_utc) \
                 VALUES (?1,?2,?3,?4)",
                params![
                    request.client_identifier.as_str(),
                    result.uuid,
                    detail_json,
                    now.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        for trade in &result.trades {
            let trade_uuid = trade
                .get("uuid")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| LabError::DataCorrupt("mock trade uuid missing".into()))?;
            transaction
                .execute(
                    "INSERT INTO automation_mock_venue_trades(trade_uuid,client_identifier,trade_json,created_at_utc) \
                     VALUES (?1,?2,?3,?4)",
                    params![
                        trade_uuid,
                        request.client_identifier.as_str(),
                        serde_json::to_string(trade).map_err(json_error)?,
                        now.to_rfc3339(),
                    ],
                )
                .map_err(sql_error)?;
        }
        transaction.commit().map_err(sql_error)?;
        Ok(result)
    }

    /// # Errors
    /// Propagates SQLite and stored-row decoding failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_mock_order_by_identifier(
        &self,
        identifier: &AutomationOrderIdentifier,
    ) -> Result<Option<UpbitOrderDetail>, LabError> {
        let json = self
            .connection
            .query_row(
                "SELECT detail_json FROM automation_mock_venue_orders WHERE client_identifier=?1",
                [identifier.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(sql_error)?;
        json.map(|value| serde_json::from_str(&value).map_err(json_error))
            .transpose()
    }

    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_mock_cancel_order(
        &mut self,
        uuid: &str,
        now: UtcTimestamp,
    ) -> Result<UpbitOrderDetail, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let row = transaction
            .query_row(
                "SELECT client_identifier,detail_json FROM automation_mock_venue_orders WHERE venue_uuid=?1",
                [uuid],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown durable mock order UUID".into()))?;
        let mut detail: UpbitOrderDetail = serde_json::from_str(&row.1).map_err(json_error)?;
        if !matches!(detail.state.as_str(), "done" | "cancel") {
            let locked = detail
                .locked
                .ok_or_else(|| LabError::DataCorrupt("mock order omitted locked amount".into()))?;
            if detail.side == "bid" {
                adjust_mock_account(&transaction, "KRW", locked, -locked, now)?;
            } else {
                let base = detail
                    .market
                    .split_once('-')
                    .map(|(_, base)| base)
                    .ok_or_else(|| {
                        LabError::DataCorrupt("mock order market has no base currency".into())
                    })?;
                adjust_mock_account(&transaction, base, locked, -locked, now)?;
            }
            detail.state = "cancel".into();
            detail.remaining_fee = Some(Decimal::ZERO);
            detail.locked = Some(Decimal::ZERO);
            let json = serde_json::to_string(&detail).map_err(json_error)?;
            transaction
                .execute(
                    "UPDATE automation_mock_venue_orders SET detail_json=?1,updated_at_utc=?2 \
                     WHERE client_identifier=?3",
                    params![json, now.to_rfc3339(), row.0],
                )
                .map_err(sql_error)?;
        }
        transaction.commit().map_err(sql_error)?;
        Ok(detail)
    }
}
