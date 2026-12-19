//! A LIVE session's own open position for display, cross-checked against the account episode.
//!
//! The view's average entry and stop come from the account-market episode, which pools every
//! session of the account on that market. They describe this session's position only when the
//! session's own fills and release, folded by the same rule (weighted average, gross of fees),
//! give the same quantity and average. Anything else is no position, never a pooled one.

use super::{
    Store, account_market_episode, parse_decimal, releases_after_fills_recorded_before_them,
    sql_error,
};
use backcraft_contracts::{AssetQuantity, AutomationSessionView, LabError, PriceKrw, UtcTimestamp};
use rusqlite::{Connection, params};
use rust_decimal::Decimal;

/// The session's fills and release in the account episode's economic order (columns 4..6) with
/// their local record time (column 7), which then places the release the same way.
const SESSION_ROWS_SQL: &str = "\
    SELECT side, volume, funds_krw, trade_time_utc, receipt_sequence, client_identifier, \
           created_at_utc \
    FROM automation_fills WHERE session_id=?1 AND market=?2 \
    UNION ALL \
    SELECT 'RELEASE', quantity, '0', released_at_utc, 0, request_id, released_at_utc \
    FROM automation_position_releases WHERE session_id=?1 AND market=?2 \
    ORDER BY 4, 5, 6";

impl Store {
    /// The session's own open quantity and average entry price when the account episode on its
    /// market reports exactly the same; `None` when flat, unfoldable or pooled with others.
    ///
    /// # Errors
    /// SQLite and stored-row decoding failures; the account episode's own corruption errors.
    pub fn automation_verified_session_position(
        &self,
        session: &AutomationSessionView,
    ) -> Result<Option<(AssetQuantity, PriceKrw)>, LabError> {
        verified_session_position(
            &self.connection,
            &session.account_identity,
            &session.market,
            session.session_id.as_str(),
        )
    }
}

pub(super) fn verified_session_position(
    connection: &Connection,
    account_identity: &str,
    market: &backcraft_contracts::MarketId,
    session_id: &str,
) -> Result<Option<(AssetQuantity, PriceKrw)>, LabError> {
    let Some((quantity, cost)) = session_fold(connection, market, session_id)? else {
        return Ok(None);
    };
    let account = account_market_episode(connection, account_identity, market, Decimal::MAX)?;
    if account.strategy_qty != quantity || account.strategy_qty.is_zero() {
        return Ok(None);
    }
    // The account episode rounds its average the same way.
    let average = (cost / quantity).round_dp(8);
    if (account.price_basis_krw / account.strategy_qty).round_dp(8) != average {
        return Ok(None);
    }
    Ok(Some((
        AssetQuantity::new(quantity)?,
        PriceKrw::new(average)?,
    )))
}

/// `(quantity, price basis)` of the session's open position; `None` when flat or when a sale or
/// release exceeds what the session holds.
fn session_fold(
    connection: &Connection,
    market: &backcraft_contracts::MarketId,
    session_id: &str,
) -> Result<Option<(Decimal, Decimal)>, LabError> {
    let mut statement = connection.prepare(SESSION_ROWS_SQL).map_err(sql_error)?;
    let mut query = statement
        .query(params![session_id, market.code()])
        .map_err(sql_error)?;
    let mut rows = Vec::new();
    while let Some(row) = query.next().map_err(sql_error)? {
        let text = |index: usize| row.get::<_, String>(index).map_err(sql_error);
        let side = text(0)?;
        rows.push((
            side == "BID",
            side == "RELEASE",
            parse_decimal(&text(1)?)?,
            parse_decimal(&text(2)?)?,
            UtcTimestamp::parse_rfc3339(&text(6)?)?,
        ));
    }
    releases_after_fills_recorded_before_them(&mut rows, |row| (row.1, row.4));
    let overflow = || LabError::DataCorrupt("session position overflow".into());
    let (mut quantity, mut cost) = (Decimal::ZERO, Decimal::ZERO);
    for (is_bid, _, volume, funds, _) in rows {
        if is_bid {
            quantity = quantity.checked_add(volume).ok_or_else(overflow)?;
            cost = cost.checked_add(funds).ok_or_else(overflow)?;
            continue;
        }
        if volume > quantity {
            return Ok(None);
        }
        let remaining = quantity - volume;
        cost = if remaining.is_zero() {
            Decimal::ZERO
        } else {
            cost.checked_mul(remaining).ok_or_else(overflow)? / quantity
        };
        quantity = remaining;
    }
    Ok((!quantity.is_zero()).then_some((quantity, cost)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::MarketId;

    /// Only the columns the account episode and the session fold read.
    fn fixture() -> Result<Connection, Box<dyn std::error::Error>> {
        let connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE automation_orders(client_identifier TEXT PRIMARY KEY,
                account_identity TEXT, market TEXT, state TEXT, paid_fee_krw TEXT,
                rules_snapshot_json TEXT, decision_mark_krw TEXT);
             CREATE TABLE automation_fills(trade_uuid TEXT PRIMARY KEY, client_identifier TEXT,
                session_id TEXT, market TEXT, side TEXT, price_krw TEXT, volume TEXT,
                funds_krw TEXT, trade_time_utc TEXT, created_at_utc TEXT,
                receipt_sequence INTEGER);
             CREATE TABLE automation_position_releases(request_id TEXT PRIMARY KEY,
                session_id TEXT, account_identity TEXT, market TEXT, quantity TEXT,
                released_at_utc TEXT);",
        )?;
        Ok(connection)
    }

    /// One filled order of `session` with one fill at minute `minute`.
    fn fill(
        connection: &Connection,
        session: &str,
        minute: u32,
        side: &str,
        price: &str,
        volume: &str,
        funds: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let id = format!("{session}-{minute}");
        let at = format!("2026-12-01T00:{minute:02}:00Z");
        connection.execute(
            "INSERT INTO automation_orders VALUES (?1,'acct','KRW-BTC','FILLED','0.1','',?2)",
            params![id, price],
        )?;
        connection.execute(
            "INSERT INTO automation_fills VALUES (?1,?1,?2,'KRW-BTC',?3,?4,?5,?6,?7,?7,?8)",
            params![id, session, side, price, volume, funds, at, minute],
        )?;
        Ok(())
    }

    fn release(
        connection: &Connection,
        session: &str,
        minute: u32,
        quantity: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        connection.execute(
            "INSERT INTO automation_position_releases VALUES (?1,?2,'acct','KRW-BTC',?3,?4)",
            params![
                format!("release-{session}"),
                session,
                quantity,
                format!("2026-12-01T00:{minute:02}:00Z")
            ],
        )?;
        Ok(())
    }

    fn position(
        connection: &Connection,
        session: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error>> {
        let market = MarketId::parse_upbit("KRW-BTC")?;
        Ok(
            verified_session_position(connection, "acct", &market, session)?
                .map(|(qty, avg)| format!("{} @ {}", qty.get().normalize(), avg.get().normalize())),
        )
    }

    #[test]
    fn a_single_session_reads_its_own_quantity_and_average_after_a_partial_exit()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = fixture()?;
        fill(&connection, "a", 1, "BID", "100", "2", "200")?;
        fill(&connection, "a", 2, "BID", "130", "1", "130")?;
        fill(&connection, "a", 3, "ASK", "150", "1.5", "225")?;

        // Basis 330 for 3, so 110 per unit; selling 1.5 keeps that average.
        assert_eq!(position(&connection, "a")?.as_deref(), Some("1.5 @ 110"));
        Ok(())
    }

    #[test]
    fn another_sessions_release_on_the_same_account_market_never_shows_a_pooled_average()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = fixture()?;
        fill(&connection, "a", 1, "BID", "100", "1", "100")?;
        fill(&connection, "b", 2, "BID", "200", "1", "200")?;
        release(&connection, "a", 3, "1")?;

        // The account keeps 1 at the pooled 150; B's own 1 cost 200, so no position for B,
        // and A, released, holds nothing.
        assert_eq!(position(&connection, "b")?, None);
        assert_eq!(position(&connection, "a")?, None);

        // At equal prices the pooled and own averages agree, and B's position is shown.
        let same = fixture()?;
        fill(&same, "a", 1, "BID", "100", "1", "100")?;
        fill(&same, "b", 2, "BID", "100", "2", "200")?;
        release(&same, "a", 3, "1")?;
        assert_eq!(position(&same, "b")?.as_deref(), Some("2 @ 100"));

        // Another session's sale moves the pooled average too: A's own 1 at 100 is not shown.
        let sold = fixture()?;
        fill(&sold, "a", 1, "BID", "100", "1", "100")?;
        fill(&sold, "b", 2, "BID", "200", "1", "200")?;
        fill(&sold, "b", 3, "ASK", "210", "1", "210")?;
        assert_eq!(position(&sold, "a")?, None);
        Ok(())
    }

    #[test]
    fn a_fill_traded_before_a_release_but_recorded_after_it_folds_after_the_release()
    -> Result<(), Box<dyn std::error::Error>> {
        let connection = fixture()?;
        fill(&connection, "a", 1, "BID", "100", "1", "100")?;
        fill(&connection, "a", 2, "BID", "130", "1", "130")?;
        connection.execute(
            "UPDATE automation_fills SET created_at_utc='2026-12-01T00:04:00Z' WHERE trade_uuid='a-2'",
            [],
        )?;
        release(&connection, "a", 3, "1")?;

        // The release took the 1 recorded before it; the late fill is the position that remains.
        assert_eq!(position(&connection, "a")?.as_deref(), Some("1 @ 130"));
        Ok(())
    }
}
