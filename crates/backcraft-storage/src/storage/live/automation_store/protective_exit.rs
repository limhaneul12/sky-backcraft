//! The hard stop kept running while ordinary orders are held (owner
//! decisions 2026-12-16: keep the fence, keep the stop-loss running under it;
//! an explicit Pause keeps the stop too).
//!
//! In scope are LIVE sessions in three shapes. `NEEDS_RECONCILIATION` for
//! `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`: the latest account read
//! differs from the ledger, so the ordinary decision, admission and send
//! claim all refuse. `PAUSED` with that same reason: paused while under the
//! fence (Pause keeps the reason). `PAUSED` with no recovery reason: the
//! owner or the AI paused (around a macro event, say) or an account-flow
//! fence cleared to PAUSED, and no one may be at the app to close a losing
//! position. One
//! order class is still admitted there: a sell of the session's own coins
//! after its hard stop was breached on a fresh finalized bar. It is admitted
//! only while the venue holds at least the base coins the fill ledger
//! expects; a surplus is the owner's own and is never sold, a shortfall may be
//! an own sell fill the ledger missed and refuses. Neither the fence nor the
//! pause is cleared or advanced: entries and strategy exits stay refused.
//!
//! Not admitted: an order-readback or restart recovery reason (an own
//! order's venue state is unknown), STOPPED, FAULTED or `BLOCKED_APPROVAL`, a
//! MOCK session; the emergency latch, LIVE sending OFF and an inactive grant
//! refuse as for every order.

use super::{
    Store, account_flow, account_market_episode, compare_account_balance_ledger, json_error,
    parse_mode, reservation_totals_for_admission, sql_error,
};
use backcraft_contracts::{
    AssetQuantity, AutomationOrderKind, AutomationRiskPolicy, AutomationSessionMode,
    AutomationSide, LabError, MarketId, PositionProtectionState, PriceKrw, UtcTimestamp,
};
use backcraft_engine::automation::AutomationOrderAdmission;
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::{Connection, OptionalExtension};
use rust_decimal::Decimal;

/// The evaluation key that marks a protective-exit decision. The intent's
/// evaluation is bound into the order's request digest, so the send claim
/// reads the class back from it.
pub const PROTECTIVE_EXIT_MARKER: &str = "protective_exit_under_fence";

const STRANDED_REASON: &str = "PROTECTIVE_EXIT_STRANDED_AFTER_FENCE_CLEARED";

const FENCED_REASON: &str = "SESSION_FENCED_BEFORE_SEND";

const ACCOUNT_FLOW_FENCE: &str = super::ACCOUNT_FLOW_RECONCILIATION_REASON;

/// The one reason this class waives beyond an ordinary exit's loss-value
/// reasons (`exit_risk`): the flow divergence itself. A stop is never refused
/// for a loss reason the same session's stop passes while RUNNING; snapshot,
/// feed and every other reason still block.
///
/// That includes `LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH`. This reverses the
/// owner rule of 2026-12-16 that freshness is never waived for the stop: the
/// reason values every coin on the account with marks only from session
/// candles, so a coin the owner holds (or dust) with no running session of
/// its market blocked a held session's stop for good. The stop's own bar,
/// feed and account-read freshness are still checked.
const FLOW_DIVERGENCE_REASON: &str = "LIVE_ACCOUNT_FLOW_UNRECONCILED";

/// Which admission rules an order is held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdmissionClass {
    /// A RUNNING session's strategy or stop order, under the full ledger check.
    Strategy,
    /// A hard-stop sell of the session's own coins in the protective scope:
    /// under the account-flow fence or PAUSED with no recovery reason.
    ProtectiveExitUnderFence,
}

/// What a protective stop needs to know about the session's position under
/// the fence, from the fill ledger and the latest recorded account read,
/// whatever its age: judging the stop needs no fresh read, while admission
/// takes one and refuses a stale read itself.
#[derive(Debug, Clone)]
pub struct AutomationProtectiveExitFacts {
    /// The session's own net fills minus its releases.
    pub session_quantity: AssetQuantity,
    /// The most a protective exit may sell now: the session's own quantity,
    /// within the coins the read shows free less other unsent sells, at the
    /// venue's 8-decimal volume precision.
    pub sellable_quantity: AssetQuantity,
    /// The hard stop of the account-market episode at `mark`.
    pub protection: PositionProtectionState,
    /// When the account-market episode opened; `None` when flat.
    pub episode_opened_at: Option<UtcTimestamp>,
    pub account_observed_at: UtcTimestamp,
}

pub(super) fn is_protective_evaluation(evaluation: &serde_json::Value) -> bool {
    evaluation
        .get(PROTECTIVE_EXIT_MARKER)
        .is_some_and(serde_json::Value::is_object)
}

/// Whether a reducing order's effective-loss block is waived for `class`.
pub(super) fn loss_block_waived(class: AdmissionClass, block_reasons: &[String]) -> bool {
    match class {
        AdmissionClass::Strategy => {
            super::exit_risk::loss_block_waived_for_reducing_order(block_reasons)
        }
        AdmissionClass::ProtectiveExitUnderFence => {
            !block_reasons.is_empty()
                && block_reasons.iter().all(|reason| {
                    reason == FLOW_DIVERGENCE_REASON
                        || super::exit_risk::loss_block_waived_for_reducing_order(
                            std::slice::from_ref(reason),
                        )
                })
        }
    }
}

/// The session's state, and whether it is in the protective scope: LIVE,
/// and under the account-flow fence (RUNNING-fenced or paused under it) or
/// PAUSED with no recovery reason.
/// `None` for an unknown session.
fn protective_scope(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<Option<(String, bool)>, LabError> {
    let row: Option<(String, String, Option<String>)> = connection
        .query_row(
            "SELECT mode,state,recovery_reason FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(sql_error)?;
    row.map(|(mode, state, reason)| {
        let in_scope = in_protective_scope(parse_mode(&mode)?, &state, reason.as_deref());
        Ok((state, in_scope))
    })
    .transpose()
}

/// Whether a session of this mode, stored state and recovery reason is held
/// with its hard stop still running (see the module doc).
pub(super) fn in_protective_scope(
    mode: AutomationSessionMode,
    state: &str,
    recovery_reason: Option<&str>,
) -> bool {
    mode == AutomationSessionMode::Live
        && matches!(
            (state, recovery_reason),
            ("NEEDS_RECONCILIATION" | "PAUSED", Some(ACCOUNT_FLOW_FENCE)) | ("PAUSED", None)
        )
}

/// The session is in the protective scope (see the module doc).
///
/// # Errors
/// `CONFLICT` when the session is outside the protective scope.
pub(super) fn ensure_protective_scope(
    connection: &Connection,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<(), LabError> {
    match protective_scope(connection, session_id)? {
        None => Err(LabError::InvalidConfig("unknown automation session".into())),
        Some((_, true)) => Ok(()),
        Some(_) => Err(LabError::Conflict(
            "a protective exit is admitted only for a LIVE session under the account-flow fence or paused with no other recovery reason"
                .into(),
        )),
    }
}

/// The read holds at least the total of `market`'s base currency the ledger
/// expects. A surplus (the owner bought or deposited more) does not refuse:
/// the exit sells only the session's own quantity. Other currencies may
/// differ: that is the fenced flow.
///
/// # Errors
/// `CONFLICT` when the venue holds less of the base currency than the
/// ledger: it may be an own sell fill the ledger missed, so selling again
/// could sell the owner's coins.
pub(super) fn ensure_base_reconciles(
    connection: &Connection,
    account_identity: &str,
    market: &MarketId,
    observed_at: UtcTimestamp,
    balances: &[UpbitAccountBalance],
) -> Result<(), LabError> {
    let comparison =
        compare_account_balance_ledger(connection, account_identity, observed_at, balances, None)?;
    let base = market.base.code();
    let (expected, actual) = comparison.totals(base);
    if actual < expected {
        return Err(LabError::Conflict(format!(
            "protective exit refused: the venue {base} total is below the ledger, so the session's own coins are unknown"
        )));
    }
    Ok(())
}

/// The order is a positive market sell of at most the session's own coins.
///
/// # Errors
/// `CONFLICT` for any other order.
pub(super) fn ensure_protective_order(
    connection: &Connection,
    account_identity: &str,
    market: &MarketId,
    session_id: &backcraft_contracts::AutomationSessionId,
    side: AutomationSide,
    order: &AutomationOrderKind,
) -> Result<(), LabError> {
    let AutomationOrderKind::MarketSell { volume } = order else {
        return Err(LabError::Conflict(
            "a protective exit is a market sell only".into(),
        ));
    };
    let own = account_flow::session_releasable_quantity(
        connection,
        account_identity,
        market,
        session_id.as_str(),
    )?;
    if side != AutomationSide::Ask || volume.get() <= Decimal::ZERO || volume.get() > own {
        return Err(LabError::Conflict(
            "a protective exit sells at most the session's own coins".into(),
        ));
    }
    Ok(())
}

/// Admission-time checks of the class beyond the shared ones.
///
/// # Errors
/// `CONFLICT` when the session or the order is outside the class.
pub(super) fn ensure_admissible(
    connection: &Connection,
    admission: &AutomationOrderAdmission,
    account_identity: &str,
    market: &MarketId,
) -> Result<(), LabError> {
    if !is_protective_evaluation(&admission.evaluation_json) {
        return Err(LabError::Conflict(
            "a protective exit needs a protective stop decision".into(),
        ));
    }
    ensure_protective_scope(connection, &admission.session_id)?;
    ensure_protective_order(
        connection,
        account_identity,
        market,
        &admission.session_id,
        admission.request.side,
        &admission.request.order,
    )
}

/// The class of a reserved order on a session that is not RUNNING: only a
/// protective exit whose session is still in the protective scope may be
/// claimed.
///
/// # Errors
/// `CONFLICT` for any other order or a session outside the scope.
pub(super) fn ensure_claimable_under_fence(
    connection: &Connection,
    identifier: &backcraft_contracts::AutomationOrderIdentifier,
    session_id: &backcraft_contracts::AutomationSessionId,
) -> Result<(), LabError> {
    let evaluation: Option<String> = connection
        .query_row(
            "SELECT i.evaluation_json FROM automation_orders o JOIN automation_intents i \
             ON i.intent_id=o.intent_id WHERE o.client_identifier=?1",
            [identifier.as_str()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    let protective = evaluation
        .map(|json| serde_json::from_str::<serde_json::Value>(&json).map_err(json_error))
        .transpose()?
        .is_some_and(|evaluation| is_protective_evaluation(&evaluation));
    if !protective {
        return Err(LabError::Conflict(
            "automation session is not running".into(),
        ));
    }
    ensure_protective_scope(connection, session_id)
}

impl Store {
    /// Once a session that is not RUNNING has left the protective scope (it
    /// moved to an order-readback or restart recovery, FAULTED,
    /// `BLOCKED_APPROVAL` or STOPPED), release what a protective exit left
    /// behind: its PENDING intent and its never-claimed RESERVED order. The
    /// RESERVED order counts as unresolved and would block Resume for good; a
    /// PENDING intent does not block Resume. A session still in scope keeps
    /// them: that is the live stop. So a protective intent left PENDING can
    /// survive an explicit Resume, and the RUNNING session may then admit it
    /// as an ordinary strategy sell under the full ledger check, of at most
    /// the session's own unreserved fills (`capital_allocation`).
    /// Accepted by design: cancelling it would drop a breached stop. A
    /// RUNNING session claims a left-over order under the full ledger check.
    /// A claimed (sent or unknown) order is never touched. Returns how many
    /// records were released.
    ///
    /// An ordinary RESERVED order is released in every state but RUNNING, in
    /// the protective scope too: no fence claims it, and as a non-terminal
    /// order it holds up the order recovery of every session on the account.
    ///
    /// # Errors
    /// Storage and decoding failures.
    pub fn automation_release_unsendable_orders(
        &mut self,
        session_id: &backcraft_contracts::AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<usize, LabError> {
        let transaction = self.connection.transaction().map_err(sql_error)?;
        let in_scope = match protective_scope(&transaction, session_id)? {
            Some((state, in_scope)) if state != "RUNNING" => in_scope,
            _ => return Ok(0),
        };
        let marked = |sql: &str| -> Result<Vec<String>, LabError> {
            let mut statement = transaction.prepare(sql).map_err(sql_error)?;
            let rows: Result<Vec<String>, _> = statement
                .query_map([session_id.as_str()], |row| row.get::<_, String>(0))
                .map_err(sql_error)?
                .collect();
            rows.map_err(sql_error)
        };
        // Unary `+` leaves the lookup on the pending index instead of the whole session.
        let intents = marked(
            "SELECT intent_id FROM automation_intents WHERE session_id=?1 AND state='PENDING' \
             AND json_type(evaluation_json,'$.protective_exit_under_fence')='object' \
             ORDER BY +observation_id",
        )?;
        let exits = marked(
            "SELECT o.client_identifier FROM automation_orders o JOIN automation_intents i \
             ON i.intent_id=o.intent_id WHERE o.session_id=?1 AND o.state='RESERVED' \
             AND json_type(i.evaluation_json,'$.protective_exit_under_fence')='object'",
        )?;
        let ordinary = marked(
            "SELECT o.client_identifier FROM automation_orders o JOIN automation_intents i \
             ON i.intent_id=o.intent_id WHERE o.session_id=?1 AND o.state='RESERVED' \
             AND json_type(i.evaluation_json,'$.protective_exit_under_fence') IS NOT 'object'",
        )?;
        let mut released = 0;
        if !in_scope {
            for intent in &intents {
                super::reject_pending_intent_in_transaction(
                    &transaction,
                    &backcraft_contracts::AutomationIntentId::new(intent.clone())?,
                    STRANDED_REASON,
                    now,
                )?;
            }
            released = intents.len();
        }
        let stranded = exits
            .iter()
            .filter(|_| !in_scope)
            .map(|order| (order, STRANDED_REASON));
        for (order, reason) in stranded.chain(ordinary.iter().map(|order| (order, FENCED_REASON))) {
            super::reject_reserved_order_in_transaction(
                &transaction,
                session_id,
                &backcraft_contracts::AutomationOrderIdentifier::new(order.clone())?,
                reason,
                now,
            )?;
            released += 1;
        }
        transaction.commit().map_err(sql_error)?;
        Ok(released)
    }

    /// Position facts for a protective stop in the protective scope, from the
    /// latest recorded account read. Nothing is written.
    ///
    /// # Errors
    /// `CONFLICT` outside the protective scope or when the venue holds less
    /// of the base currency than the ledger; `BLOCKED_EVIDENCE` without a recorded LIVE
    /// read; storage and decoding failures.
    pub fn automation_protective_exit_facts(
        &self,
        session_id: &backcraft_contracts::AutomationSessionId,
        mark: PriceKrw,
        now: UtcTimestamp,
    ) -> Result<AutomationProtectiveExitFacts, LabError> {
        ensure_protective_scope(&self.connection, session_id)?;
        let (account_identity, market, risk_json): (String, String, String) = self
            .connection
            .query_row(
                "SELECT account_identity,market,risk_json FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(sql_error)?;
        let market = MarketId::parse_upbit(&market)?;
        let risk: AutomationRiskPolicy = serde_json::from_str(&risk_json).map_err(json_error)?;
        let (observed_at, source_mode, balances_json): (String, String, String) = self
            .connection
            .query_row(
                "SELECT observed_at_utc,source_mode,balances_json FROM automation_account_snapshots \
                 WHERE account_identity=?1 ORDER BY snapshot_sequence DESC LIMIT 1",
                [&account_identity],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::BlockedEvidence("no account read is recorded".into()))?;
        let observed_at = UtcTimestamp::parse_rfc3339(&observed_at)?;
        if parse_mode(&source_mode)? != AutomationSessionMode::Live || observed_at > now {
            return Err(LabError::BlockedEvidence(
                "the latest account read is not a LIVE read".into(),
            ));
        }
        let balances: Vec<UpbitAccountBalance> =
            serde_json::from_str(&balances_json).map_err(json_error)?;
        ensure_base_reconciles(
            &self.connection,
            &account_identity,
            &market,
            observed_at,
            &balances,
        )?;
        let base = balances
            .iter()
            .find(|row| row.currency == market.base.code());
        let (base_free, base_total) = match base {
            Some(row) => (
                row.balance,
                row.balance.checked_add(row.locked).ok_or_else(|| {
                    LabError::DataCorrupt("base account total exceeds decimal capacity".into())
                })?,
            ),
            None => (Decimal::ZERO, Decimal::ZERO),
        };
        let episode =
            account_market_episode(&self.connection, &account_identity, &market, base_total)?;
        let protection = episode.protection(risk.hard_stop_loss_bps, Some(mark))?;
        let own = account_flow::session_releasable_quantity(
            &self.connection,
            &account_identity,
            &market,
            session_id.as_str(),
        )?;
        let (_, reserved_base, _) = reservation_totals_for_admission(
            &self.connection,
            &account_identity,
            market.base.code(),
        )?;
        let unclaimed_free = base_free.checked_sub(reserved_base).ok_or_else(|| {
            LabError::AccountingInvariant("unreserved base quantity underflow".into())
        })?;
        let sellable = own
            .min(episode.strategy_qty)
            .min(unclaimed_free)
            .max(Decimal::ZERO)
            .round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero);
        Ok(AutomationProtectiveExitFacts {
            session_quantity: AssetQuantity::new(own)?,
            sellable_quantity: AssetQuantity::new(sellable)?,
            protection,
            episode_opened_at: episode.opened_at,
            account_observed_at: observed_at,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flow_reason_is_waived_only_for_the_protective_class() {
        let flow = vec!["LIVE_ACCOUNT_FLOW_UNRECONCILED".to_owned()];
        assert!(loss_block_waived(
            AdmissionClass::ProtectiveExitUnderFence,
            &flow
        ));
        assert!(!loss_block_waived(AdmissionClass::Strategy, &flow));
        for waived in [
            "LIVE_ACTIVATION_REFERENCE_MARKS_PENDING",
            "LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH",
        ] {
            let reasons = vec![FLOW_DIVERGENCE_REASON.to_owned(), waived.to_owned()];
            assert!(loss_block_waived(
                AdmissionClass::ProtectiveExitUnderFence,
                &reasons
            ));
        }
        for readiness in [
            "LIVE_ACTIVATION_ACCOUNT_SNAPSHOT_MISSING",
            "LIVE_ACTIVATION_ACCOUNT_SNAPSHOT_NOT_FRESH",
            "LIVE_ACTIVATION_FEED_NOT_FRESH",
        ] {
            let reasons = vec![FLOW_DIVERGENCE_REASON.to_owned(), readiness.to_owned()];
            assert!(!loss_block_waived(
                AdmissionClass::ProtectiveExitUnderFence,
                &reasons
            ));
        }
    }
}
