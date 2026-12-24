//! Order and fill read views over the automation order ledger.

use super::{from_sql_u64, parse_decimal, parse_order_state, parse_side, sql_error};
use backcraft_contracts::{
    AssetQuantity, AutomationFillView, AutomationIntentId, AutomationOrderIdentifier,
    AutomationOrderView, LabError, MarketId, QuoteAmount, UtcTimestamp,
};
use rusqlite::{Connection, OptionalExtension, params};

pub(in crate::storage) fn load_orders(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    limit: u32,
    offset: i64,
) -> Result<Vec<AutomationOrderView>, LabError> {
    load_session_orders(connection, session_id, limit, offset, true)
}

pub(super) fn load_session_orders(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    limit: u32,
    offset: i64,
    include_terminal: bool,
) -> Result<Vec<AutomationOrderView>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT client_identifier,intent_id,market,side,state,venue_order_uuid, \
                    requested_notional_krw,reserved_fee_krw,executed_volume,paid_fee_krw, \
                    locked_amount,locked_currency,trades_count,created_at_utc,updated_at_utc \
             FROM automation_orders WHERE session_id=?1 AND \
                (?4 OR state IN ('RESERVED','SUBMITTED_UNKNOWN','OPEN','PARTIALLY_FILLED','NEEDS_RECONCILIATION')) \
             ORDER BY created_at_utc,client_identifier LIMIT ?2 OFFSET ?3",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(
            params![
                session_id.as_str(),
                i64::from(limit),
                offset,
                include_terminal
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, i64>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                ))
            },
        )
        .map_err(sql_error)?;
    let rows = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
    rows.into_iter()
        .map(|row| {
            let side = parse_side(&row.3)?;
            let locked = parse_decimal(&row.10)?;
            let (locked_quote_krw, locked_base) = match (side, row.11.as_str()) {
                (backcraft_contracts::AutomationSide::Bid, "KRW") => {
                    (Some(QuoteAmount::new(locked)?), None)
                }
                (backcraft_contracts::AutomationSide::Ask, currency)
                    if currency == MarketId::parse_upbit(&row.2)?.base.code() =>
                {
                    (None, Some(AssetQuantity::new(locked)?))
                }
                _ => {
                    return Err(LabError::DataCorrupt(
                        "stored order locked currency differs from side and market".into(),
                    ));
                }
            };
            Ok(AutomationOrderView {
                client_identifier: AutomationOrderIdentifier::new(row.0)?,
                intent_id: AutomationIntentId::new(row.1)?,
                market: MarketId::parse_upbit(&row.2)?,
                side,
                state: parse_order_state(&row.4)?,
                venue_order_uuid: row.5,
                requested_notional_krw: QuoteAmount::new(parse_decimal(&row.6)?)?,
                reserved_fee_krw: QuoteAmount::new(parse_decimal(&row.7)?)?,
                executed_volume: AssetQuantity::new(parse_decimal(&row.8)?)?,
                paid_fee_krw: QuoteAmount::new(parse_decimal(&row.9)?)?,
                locked_quote_krw,
                locked_base,
                trade_count: from_sql_u64(row.12)?,
                created_at_utc: UtcTimestamp::parse_rfc3339(&row.13)?,
                updated_at_utc: UtcTimestamp::parse_rfc3339(&row.14)?,
            })
        })
        .collect()
}

pub(in crate::storage) fn load_fills(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
    limit: u32,
    offset: i64,
) -> Result<Vec<AutomationFillView>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT trade_uuid,client_identifier,market,side,price_krw,volume,funds_krw,trade_time_utc \
             FROM automation_fills WHERE session_id=?1 \
             ORDER BY trade_time_utc,receipt_sequence LIMIT ?2 OFFSET ?3",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(
            params![session_id.as_str(), i64::from(limit), offset],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            },
        )
        .map_err(sql_error)?;
    let rows = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
    rows.into_iter()
        .map(|row| {
            Ok(AutomationFillView {
                trade_uuid: row.0,
                client_identifier: AutomationOrderIdentifier::new(row.1)?,
                market: MarketId::parse_upbit(&row.2)?,
                side: parse_side(&row.3)?,
                price_krw: backcraft_contracts::PriceKrw::new(parse_decimal(&row.4)?)?,
                volume: AssetQuantity::new(parse_decimal(&row.5)?)?,
                funds_krw: QuoteAmount::new(parse_decimal(&row.6)?)?,
                observed_at_utc: UtcTimestamp::parse_rfc3339(&row.7)?,
            })
        })
        .collect()
}

pub(super) fn load_order_view(
    connection: &Connection,
    identifier: &AutomationOrderIdentifier,
) -> Result<Option<AutomationOrderView>, LabError> {
    let row = connection
        .query_row(
            "SELECT client_identifier,intent_id,market,side,state,venue_order_uuid, \
                    requested_notional_krw,reserved_fee_krw,executed_volume,paid_fee_krw, \
                    locked_amount,locked_currency,trades_count,created_at_utc,updated_at_utc \
             FROM automation_orders WHERE client_identifier=?1",
            [identifier.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, i64>(12)?,
                    row.get::<_, String>(13)?,
                    row.get::<_, String>(14)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    row.map(|row| {
        let side = parse_side(&row.3)?;
        let market = MarketId::parse_upbit(&row.2)?;
        let locked_amount = parse_decimal(&row.10)?;
        let (locked_quote_krw, locked_base) = match (side, row.11.as_str()) {
            (backcraft_contracts::AutomationSide::Bid, "KRW") => {
                (Some(QuoteAmount::new(locked_amount)?), None)
            }
            (backcraft_contracts::AutomationSide::Ask, currency)
                if currency == market.base.code() =>
            {
                (None, Some(AssetQuantity::new(locked_amount)?))
            }
            _ => {
                return Err(LabError::DataCorrupt(
                    "order lock unit does not match side".into(),
                ));
            }
        };
        Ok(AutomationOrderView {
            client_identifier: AutomationOrderIdentifier::new(row.0)?,
            intent_id: AutomationIntentId::new(row.1)?,
            market,
            side,
            state: parse_order_state(&row.4)?,
            venue_order_uuid: row.5,
            requested_notional_krw: QuoteAmount::new(parse_decimal(&row.6)?)?,
            reserved_fee_krw: QuoteAmount::new(parse_decimal(&row.7)?)?,
            executed_volume: AssetQuantity::new(parse_decimal(&row.8)?)?,
            paid_fee_krw: QuoteAmount::new(parse_decimal(&row.9)?)?,
            locked_quote_krw,
            locked_base,
            trade_count: from_sql_u64(row.12)?,
            created_at_utc: UtcTimestamp::parse_rfc3339(&row.13)?,
            updated_at_utc: UtcTimestamp::parse_rfc3339(&row.14)?,
        })
    })
    .transpose()
}
