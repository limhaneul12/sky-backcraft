//! Venue account snapshot reads: comparability, recording, settlement and the account-flow fence.

use super::{
    ACCOUNT_FLOW_RECONCILIATION_REASON, AutomaticMockDayBaseline, LiveDayBaselineCapture, Store,
    account_day_baseline_exists, account_day_baseline_if_trustworthy, account_day_exists,
    account_flow, account_has_any_day_baseline, activation_reference_exists,
    capture_live_activation_reference, compare_account_balance_ledger,
    complete_pending_live_activation_valuation, from_sql_u64, insert_automatic_mock_day_baseline,
    insert_event, json_error, mode_name, next_event_sequence, reject_reserved_orders_for_session,
    sql_error, to_sql_u64, try_capture_live_day_baseline, validate_account_balance_ledger,
    validate_account_identity,
};
use backcraft_contracts::{
    AutomationEventKind, AutomationSessionMode, ContentHash, LabError, UtcTimestamp,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{OptionalExtension, Transaction, params};
use rust_decimal::Decimal;

/// One complete account read about to be recorded.
#[derive(Clone, Copy)]
pub(super) struct AccountSnapshotRead<'a> {
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) observed_at: UtcTimestamp,
    pub(super) received_at: UtcTimestamp,
    pub(super) balances: &'a [UpbitAccountBalance],
}

/// One complete account read and the clock its request was sent on.
#[derive(Clone, Copy)]
pub struct AccountReadRequest<'a> {
    pub account_identity: &'a str,
    pub mode: AutomationSessionMode,
    /// When the read request was sent; the read may reflect any own effect
    /// from then on.
    pub requested_at: UtcTimestamp,
    /// When the response arrived: the read's ledger clock.
    pub observed_at: UtcTimestamp,
    pub received_at: UtcTimestamp,
    pub balances: &'a [UpbitAccountBalance],
    /// The account's in-flight own orders were read back before this read
    /// was requested (or the attempt failed transiently): a difference past
    /// the comparability bound is then judged instead of read back again.
    pub own_orders_read_back: bool,
}

/// What became of one account read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountReadOutcome {
    /// Recorded and settled against the ledger.
    Recorded,
    /// Recorded, but it differs from the ledger while no LIVE session on the
    /// account is `RUNNING`, `PAUSED` or `NEEDS_RECONCILIATION`: nothing to fence,
    /// so no session changed. The divergence stays in the account-flow
    /// projection of the latest read, and every later read compares again.
    DivergedWithoutActiveSession,
    /// Not comparable with the ledger yet: nothing was recorded and no session
    /// changed. `diverges` says whether it differed from the ledger anyway;
    /// `own_orders_in_flight` whether an own order readback may make the next
    /// read comparable.
    NotComparable {
        diverges: bool,
        own_orders_in_flight: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotComparableCause {
    OwnOrdersInFlight,
    OwnEffectAfterRequest,
}

/// Why a LIVE read under an enabled policy, on an account with a starting
/// reference, is not comparable with the ledger yet; `None` when it is.
fn account_read_not_comparable(
    transaction: &Transaction<'_>,
    request: &AccountReadRequest<'_>,
    live_execution_policy: LiveExecutionPolicy,
) -> Result<Option<NotComparableCause>, LabError> {
    let account = request.account_identity;
    if request.mode != AutomationSessionMode::Live
        || !live_execution_policy.is_enabled()
        || !(account_has_any_day_baseline(transaction, account)?
            || activation_reference_exists(transaction, account)?)
    {
        return Ok(None);
    }
    let in_flight: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_orders WHERE account_identity=?1 \
             AND state IN ('SUBMITTED_UNKNOWN','OPEN','PARTIALLY_FILLED','NEEDS_RECONCILIATION'))",
            [account],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if in_flight {
        return Ok(Some(NotComparableCause::OwnOrdersInFlight));
    }
    // Each own effect is judged by when this process recorded it, on the same
    // local clock as the request start, never by a venue clock: an effect
    // recorded before the request was sent happened before the venue computed
    // the read. Stored times are truncated to whole seconds, so an effect
    // recorded in the request's second counts as after it.
    //
    // Local recording times: a fill's `created_at_utc`, a fee accrual's
    // `observed_at_utc`, a day baseline record's `created_at_utc`, the
    // activation reference's `created_at_utc` (its read's arrival) and an
    // acknowledgement's `acknowledged_at_utc` (its read's arrival). A day row
    // without a baseline record has only its reference time; it gets one
    // extra second of margin.
    let requested_second = request.requested_at.0.timestamp();
    let effect_after: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_fills f JOIN automation_orders o \
               USING(client_identifier) WHERE o.account_identity=?1 \
               AND unixepoch(f.created_at_utc)>=?2) \
             OR EXISTS(SELECT 1 FROM automation_fee_accruals f JOIN automation_orders o \
               USING(client_identifier) WHERE o.account_identity=?1 \
               AND unixepoch(f.observed_at_utc)>=?2) \
             OR EXISTS(SELECT 1 FROM automation_account_day_baselines \
               WHERE account_identity=?1 AND unixepoch(created_at_utc)>=?2) \
             OR EXISTS(SELECT 1 FROM automation_account_days d WHERE d.account_identity=?1 \
               AND NOT EXISTS(SELECT 1 FROM automation_account_day_baselines b \
                 WHERE b.account_identity=d.account_identity AND b.day_utc=d.day_utc) \
               AND unixepoch(d.created_at_utc)+1>=?2) \
             OR EXISTS(SELECT 1 FROM automation_live_activation_references \
               WHERE account_identity=?1 AND unixepoch(created_at_utc)>=?2) \
             OR EXISTS(SELECT 1 FROM automation_account_flow_acknowledgements \
               WHERE account_identity=?1 AND unixepoch(acknowledged_at_utc)>=?2) \
             OR EXISTS(SELECT 1 FROM automation_account_asset_flow_acknowledgements \
               WHERE account_identity=?1 AND unixepoch(acknowledged_at_utc)>=?2)",
            params![account, requested_second],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    Ok(effect_after.then_some(NotComparableCause::OwnEffectAfterRequest))
}

/// Whether the account's last recorded read is older than the smallest
/// balance freshness limit of the LIVE sessions a fence would hold; never
/// while no such session exists.
fn comparable_read_overdue(
    transaction: &Transaction<'_>,
    request: &AccountReadRequest<'_>,
) -> Result<bool, LabError> {
    let bound: Option<i64> = transaction
        .query_row(
            "SELECT MIN(CAST(json_extract(risk_json,'$.max_balance_age_seconds') AS INTEGER)) \
             FROM automation_sessions WHERE account_identity=?1 AND mode='LIVE' \
             AND state IN ('RUNNING','PAUSED')",
            [request.account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let Some(bound) = bound else {
        return Ok(false);
    };
    let last: Option<String> = transaction
        .query_row(
            "SELECT observed_at_utc FROM automation_account_snapshots WHERE account_identity=?1 \
             ORDER BY snapshot_sequence DESC LIMIT 1",
            [request.account_identity],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    Ok(match last {
        Some(last) => {
            (request.observed_at.0 - UtcTimestamp::parse_rfc3339(&last)?.0).num_seconds() > bound
        }
        None => true,
    })
}

pub(super) struct RecordedAccountSnapshot {
    pub(super) sequence: u64,
    balances_json: String,
    balances_digest: String,
}

pub(super) enum AccountSnapshotSettlement {
    Settled,
    /// The read diverged from the ledger; the account fence is durable in the
    /// transaction and the caller must commit it before reporting the block.
    FlowFenced(String),
    /// The read diverged from the ledger, but no LIVE session on the account
    /// is `RUNNING`, `PAUSED` or `NEEDS_RECONCILIATION`: nothing was fenced.
    /// A session started later is refused by the ledger check at admission
    /// and at the send claim, and fenced by its first divergent read.
    DivergedWithoutActiveSession(String),
}

/// Fence the account for a divergent read, unless no LIVE session on it is
/// `RUNNING`, `PAUSED` or `NEEDS_RECONCILIATION`: then there is nothing to
/// fence or keep fenced.
fn fence_divergent_read(
    transaction: &Transaction<'_>,
    account_identity: &str,
    now: UtcTimestamp,
    reason: String,
) -> Result<AccountSnapshotSettlement, LabError> {
    let held: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_sessions WHERE account_identity=?1 \
             AND mode='LIVE' AND state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION'))",
            [account_identity],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    if !held {
        return Ok(AccountSnapshotSettlement::DivergedWithoutActiveSession(
            reason,
        ));
    }
    persist_account_flow_reconciliation(transaction, account_identity, now, &reason)?;
    Ok(AccountSnapshotSettlement::FlowFenced(reason))
}

/// Validate and append one account read. Settlement happens separately so an
/// acknowledgement can bind itself to the read before the ledger is checked.
pub(super) fn insert_account_snapshot(
    transaction: &Transaction<'_>,
    read: &AccountSnapshotRead<'_>,
) -> Result<RecordedAccountSnapshot, LabError> {
    let AccountSnapshotRead {
        account_identity,
        mode,
        observed_at,
        received_at,
        balances,
    } = *read;
    validate_account_identity(mode, account_identity)?;
    if observed_at > received_at {
        return Err(LabError::DataCorrupt(
            "account observation timestamp is in the future".into(),
        ));
    }
    let mut currencies = std::collections::BTreeSet::new();
    for balance in balances {
        if balance.currency.is_empty()
            || balance.currency.len() > 15
            || !balance
                .currency
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            || balance.balance < Decimal::ZERO
            || balance.locked < Decimal::ZERO
            || balance.avg_buy_price < Decimal::ZERO
            || !currencies.insert(balance.currency.clone())
        {
            return Err(LabError::DataCorrupt(
                "account snapshot has duplicate or invalid currency amounts".into(),
            ));
        }
    }
    let balances_json = serde_json::to_string(balances).map_err(json_error)?;
    let balances_digest = ContentHash::of_value(&balances)?.to_string();
    let sequence: Option<i64> = transaction
        .query_row(
            "SELECT MAX(snapshot_sequence) FROM automation_account_snapshots",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let sequence = sequence.unwrap_or(0).checked_add(1).ok_or_else(|| {
        LabError::ResourceLimit("automation account snapshot sequence overflow".into())
    })?;
    transaction
        .execute(
            "INSERT INTO automation_account_snapshots(\
                 snapshot_sequence,account_identity,observed_at_utc,source_mode,balances_json,balances_digest,created_at_utc\
             ) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                sequence,
                account_identity,
                observed_at.to_rfc3339(),
                mode_name(mode),
                balances_json,
                balances_digest,
                received_at.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    // Once a post-reconciliation account read includes an accepted venue
    // order's lock, stop subtracting the same amount as a local reservation.
    // Keep the reservation active for order/daily limits until terminal proof.
    transaction
        .execute(
            "UPDATE automation_risk_reservations SET quote_reserved_krw='0',asset_reserved_volume='0' \
             WHERE state='ACTIVE' AND account_identity=?1 AND client_identifier IN ( \
               SELECT client_identifier FROM automation_orders WHERE account_identity=?1 \
                 AND state IN ('OPEN','PARTIALLY_FILLED') AND detail_json IS NOT NULL \
                 AND updated_at_utc<=?2 \
             )",
            params![account_identity, received_at.to_rfc3339()],
        )
        .map_err(sql_error)?;
    transaction
        .execute(
            "UPDATE automation_sessions SET last_balance_observed_at_utc=?1 \
             WHERE account_identity=?2 AND state IN ('RUNNING','PAUSED','NEEDS_RECONCILIATION')",
            params![observed_at.to_rfc3339(), account_identity],
        )
        .map_err(sql_error)?;
    Ok(RecordedAccountSnapshot {
        sequence: from_sql_u64(sequence)?,
        balances_json,
        balances_digest,
    })
}

/// Trusted day-baseline creation, activation capture, and the account ledger
/// check for a just-inserted read, in the caller's transaction.
///
/// `auto_ack`: the read is provably comparable with the ledger,
/// so a LIVE divergence that is only a KRW inflow is acknowledged by the
/// server instead of fencing (see `account_flow::auto_acknowledge_krw_inflow`).
pub(super) fn settle_account_snapshot(
    transaction: &Transaction<'_>,
    read: &AccountSnapshotRead<'_>,
    recorded: &RecordedAccountSnapshot,
    live_execution_policy: LiveExecutionPolicy,
    auto_ack: bool,
) -> Result<AccountSnapshotSettlement, LabError> {
    settle_account_snapshot_inner(
        transaction,
        read,
        recorded,
        live_execution_policy,
        auto_ack,
        true,
    )
}

fn settle_account_snapshot_inner(
    transaction: &Transaction<'_>,
    read: &AccountSnapshotRead<'_>,
    recorded: &RecordedAccountSnapshot,
    live_execution_policy: LiveExecutionPolicy,
    auto_ack: bool,
    capture_live_day_baseline: bool,
) -> Result<AccountSnapshotSettlement, LabError> {
    let AccountSnapshotRead {
        account_identity,
        mode,
        observed_at,
        received_at,
        balances,
    } = *read;
    let day = observed_at.0.format("%Y-%m-%d").to_string();
    let day_start = UtcTimestamp::parse_rfc3339(&format!("{day}T00:00:00Z"))?;
    record_automatic_mock_day_baseline_if_needed(transaction, read, recorded, &day, day_start)?;
    let has_daily_baseline = account_has_any_day_baseline(transaction, account_identity)?;
    let mut has_activation_reference = activation_reference_exists(transaction, account_identity)?;
    if mode == AutomationSessionMode::Live
        && live_execution_policy.is_enabled()
        && !has_activation_reference
    {
        capture_live_activation_reference(
            transaction,
            account_identity,
            recorded.sequence,
            observed_at,
            received_at,
            balances,
            &recorded.balances_json,
            &recorded.balances_digest,
        )?;
        has_activation_reference = activation_reference_exists(transaction, account_identity)?;
    }
    if has_daily_baseline || has_activation_reference {
        match validate_account_balance_ledger(transaction, account_identity, observed_at, balances)
        {
            Ok(()) => {
                if mode == AutomationSessionMode::Live {
                    clear_account_flow_reconciliation(transaction, account_identity, received_at)?;
                }
            }
            Err(LabError::Conflict(reason))
                if mode == AutomationSessionMode::Live && live_execution_policy.is_enabled() =>
            {
                if !(auto_ack && auto_acknowledge_krw_inflow(transaction, read, recorded.sequence)?)
                {
                    return fence_divergent_read(
                        transaction,
                        account_identity,
                        received_at,
                        reason,
                    );
                }
            }
            Err(error) => return Err(error),
        }
    }
    if has_activation_reference {
        complete_pending_live_activation_valuation(transaction, account_identity, received_at)?;
    }
    if capture_live_day_baseline {
        capture_live_day_baseline_if_needed(
            transaction,
            read,
            recorded,
            live_execution_policy,
            &day,
            day_start,
        )?;
    }
    Ok(AccountSnapshotSettlement::Settled)
}

fn record_automatic_mock_day_baseline_if_needed(
    transaction: &Transaction<'_>,
    read: &AccountSnapshotRead<'_>,
    recorded: &RecordedAccountSnapshot,
    day: &str,
    day_start: UtcTimestamp,
) -> Result<(), LabError> {
    let had_prior_day_baseline = account_has_any_day_baseline(transaction, read.account_identity)?;
    if !account_day_exists(transaction, read.account_identity, day)?
        && !account_day_baseline_exists(transaction, read.account_identity, day)?
        && let Some((equity, baseline_at)) = account_day_baseline_if_trustworthy(
            transaction,
            read.account_identity,
            read.mode,
            day_start,
            read.received_at,
            read.balances,
        )?
    {
        transaction
            .execute(
                "INSERT INTO automation_account_days(\
                     account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,baseline_balances_json,created_at_utc\
                 ) VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    read.account_identity,
                    day,
                    equity.to_string(),
                    recorded.balances_digest,
                    recorded.balances_json,
                    baseline_at.to_rfc3339()
                ],
            )
            .map_err(sql_error)?;
        insert_automatic_mock_day_baseline(
            transaction,
            AutomaticMockDayBaseline {
                account_identity: read.account_identity,
                day,
                day_start,
                baseline_at,
                observed_at: read.observed_at,
                received_at: read.received_at,
                snapshot_sequence: recorded.sequence,
                balances: read.balances,
                balances_digest: &recorded.balances_digest,
                equity,
                had_prior_day_baseline,
            },
        )?;
    }
    Ok(())
}

fn capture_live_day_baseline_if_needed(
    transaction: &Transaction<'_>,
    read: &AccountSnapshotRead<'_>,
    recorded: &RecordedAccountSnapshot,
    live_execution_policy: LiveExecutionPolicy,
    day: &str,
    day_start: UtcTimestamp,
) -> Result<(), LabError> {
    if read.mode != AutomationSessionMode::Live
        || !live_execution_policy.is_enabled()
        || account_day_baseline_exists(transaction, read.account_identity, day)?
    {
        return Ok(());
    }
    try_capture_live_day_baseline(
        transaction,
        LiveDayBaselineCapture {
            account_identity: read.account_identity,
            day,
            day_start,
            observed_at: read.observed_at,
            received_at: read.received_at,
            snapshot_sequence: recorded.sequence,
            balances: read.balances,
            balances_json: &recorded.balances_json,
            balances_digest: &recorded.balances_digest,
        },
    )
}

/// The server's acknowledgement of a divergent LIVE read that is only a KRW
/// inflow, checked to explain the read exactly; `false` when not eligible.
fn auto_acknowledge_krw_inflow(
    transaction: &Transaction<'_>,
    read: &AccountSnapshotRead<'_>,
    snapshot_sequence: u64,
) -> Result<bool, LabError> {
    if !account_flow::auto_acknowledge_krw_inflow(transaction, read, snapshot_sequence)? {
        return Ok(false);
    }
    // If the acknowledgement does not explain the read exactly, the whole
    // read rolls back: never half-acknowledged.
    validate_account_balance_ledger(
        transaction,
        read.account_identity,
        read.observed_at,
        read.balances,
    )
    .map_err(|error| {
        LabError::Internal(format!(
            "automatically acknowledged KRW inflow did not reconcile: {error}"
        ))
    })?;
    // Sessions an earlier read fenced settle to PAUSED, as on any later
    // matching read; nothing resumes.
    clear_account_flow_reconciliation(transaction, read.account_identity, read.received_at)?;
    Ok(true)
}

// Fences RUNNING and plain PAUSED LIVE sessions only. A session already in
// NEEDS_RECONCILIATION, or PAUSED with a recovery reason, keeps its own reason
// (for example order or restart readback): replacing it would let the
// acknowledgement's clear step release that hold as PAUSED and lose the
// pending readback. One PAUSED with the flow reason is already fenced, and
// re-fencing would undo the operator's pause. Leaving them is safe because
// orders stay blocked while the flow is unexplained: the ledger check runs at
// admission and again at the send claim, and every later divergent read
// fences again.
fn persist_account_flow_reconciliation(
    transaction: &Transaction<'_>,
    account_identity: &str,
    now: UtcTimestamp,
    detail: &str,
) -> Result<(), LabError> {
    let sessions = {
        let mut statement = transaction
            .prepare(
                "SELECT session_id,state,sequence FROM automation_sessions \
                 WHERE account_identity=?1 AND mode='LIVE' \
                   AND (state='RUNNING' OR (state='PAUSED' AND recovery_reason IS NULL)) \
                 ORDER BY session_id",
            )
            .map_err(sql_error)?;
        statement
            .query_map([account_identity], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
    };
    for (raw_id, state, raw_sequence) in sessions {
        let session_id = backcraft_contracts::AutomationSessionId::new(raw_id)?;
        let sequence = from_sql_u64(raw_sequence)?;
        let next_sequence = sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit(
                "automation sequence exhausted during account flow fence".into(),
            )
        })?;
        let changed = transaction
            .execute(
                "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION',recovery_reason=?1, \
                     sequence=?2,updated_at_utc=?3 \
                 WHERE session_id=?4 AND sequence=?5 AND state=?6",
                params![
                    ACCOUNT_FLOW_RECONCILIATION_REASON,
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    to_sql_u64(sequence)?,
                    state,
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "automation session changed while persisting account flow fence".into(),
            ));
        }
        reject_reserved_orders_for_session(
            transaction,
            &session_id,
            "LIVE_ACCOUNT_FLOW_UNRECONCILED_BEFORE_SEND",
            now,
        )?;
        insert_event(
            transaction,
            &session_id,
            next_event_sequence(transaction, &session_id)?,
            AutomationEventKind::NeedsReconciliation,
            now,
            serde_json::json!({
                "reason": ACCOUNT_FLOW_RECONCILIATION_REASON,
                "detail": detail,
            }),
        )?;
    }
    Ok(())
}

/// Release every LIVE session held only for the account flow, fenced or
/// explicitly paused under the fence, to PAUSED without a reason; nothing
/// resumes, and any other recovery reason stays.
fn clear_account_flow_reconciliation(
    transaction: &Transaction<'_>,
    account_identity: &str,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let sessions = {
        let mut statement = transaction
            .prepare(
                "SELECT session_id,state,sequence FROM automation_sessions \
                 WHERE account_identity=?1 AND mode='LIVE' \
                   AND state IN ('NEEDS_RECONCILIATION','PAUSED') \
                   AND recovery_reason=?2 ORDER BY session_id",
            )
            .map_err(sql_error)?;
        statement
            .query_map(
                params![account_identity, ACCOUNT_FLOW_RECONCILIATION_REASON],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?
    };
    for (raw_id, state, raw_sequence) in sessions {
        let session_id = backcraft_contracts::AutomationSessionId::new(raw_id)?;
        let sequence = from_sql_u64(raw_sequence)?;
        let next_sequence = sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit(
                "automation sequence exhausted after account reconciliation".into(),
            )
        })?;
        let changed = transaction
            .execute(
                "UPDATE automation_sessions SET state='PAUSED',recovery_reason=NULL,sequence=?1, \
                     updated_at_utc=?2 WHERE session_id=?3 AND state=?6 \
                     AND recovery_reason=?4 AND sequence=?5",
                params![
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    ACCOUNT_FLOW_RECONCILIATION_REASON,
                    to_sql_u64(sequence)?,
                    state,
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            return Err(LabError::Conflict(
                "automation session changed while clearing account flow fence".into(),
            ));
        }
        // A session already PAUSED is not paused again: its release is an
        // account bookkeeping event, as an acknowledgement's is.
        let kind = if state == "PAUSED" {
            AutomationEventKind::BaselineRecorded
        } else {
            AutomationEventKind::Paused
        };
        insert_event(
            transaction,
            &session_id,
            next_event_sequence(transaction, &session_id)?,
            kind,
            now,
            serde_json::json!({
                "reason": "ACCOUNT_FLOW_RECONCILED_EXPLICIT_RESUME_REQUIRED",
            }),
        )?;
    }
    Ok(())
}

impl Store {
    /// Persist a complete account read using the default-off LIVE effect policy.
    /// # Errors
    /// Propagates account integrity and storage failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_record_account_snapshot(
        &mut self,
        account_identity: &str,
        mode: AutomationSessionMode,
        observed_at: UtcTimestamp,
        received_at: UtcTimestamp,
        balances: &[UpbitAccountBalance],
    ) -> Result<(), LabError> {
        self.automation_record_account_snapshot_with_policy(
            account_identity,
            mode,
            observed_at,
            received_at,
            balances,
            LiveExecutionPolicy::Disabled,
        )
    }

    /// Persist the account read and, only after explicit LIVE policy and control
    /// grant, freeze the first account-scoped activation observation.
    /// Decimal values remain text in durable storage.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    ///
    /// The read's request start is unknown here, so it is taken as
    /// `observed_at`. A read that is not comparable with the ledger yet is
    /// refused as `BLOCKED_EVIDENCE` and leaves nothing recorded. With the
    /// request start unknown, comparability is not proven, so a KRW inflow is
    /// never acknowledged automatically here: it fences.
    pub fn automation_record_account_snapshot_with_policy(
        &mut self,
        account_identity: &str,
        mode: AutomationSessionMode,
        observed_at: UtcTimestamp,
        received_at: UtcTimestamp,
        balances: &[UpbitAccountBalance],
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<(), LabError> {
        self.record_snapshot_inner(
            account_identity,
            mode,
            observed_at,
            received_at,
            balances,
            live_execution_policy,
            true,
        )
    }

    /// Persist a verified LIVE rollover snapshot right before an explicit
    /// `PRIOR_DAY_VERIFIED_LEDGER_ROLLOVER` baseline write, leaving the UTC-day
    /// baseline slot open for that immediately following rollover command.
    ///
    /// # Errors
    /// As [`Self::automation_record_account_snapshot_with_policy`].
    pub fn automation_record_account_snapshot_for_rollover_with_policy(
        &mut self,
        account_identity: &str,
        mode: AutomationSessionMode,
        observed_at: UtcTimestamp,
        received_at: UtcTimestamp,
        balances: &[UpbitAccountBalance],
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<(), LabError> {
        self.record_snapshot_inner(
            account_identity,
            mode,
            observed_at,
            received_at,
            balances,
            live_execution_policy,
            false,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared snapshot helper binds exact observation metadata and rollover deferral flag"
    )]
    fn record_snapshot_inner(
        &mut self,
        account_identity: &str,
        mode: AutomationSessionMode,
        observed_at: UtcTimestamp,
        received_at: UtcTimestamp,
        balances: &[UpbitAccountBalance],
        live_execution_policy: LiveExecutionPolicy,
        capture_live_day_baseline: bool,
    ) -> Result<(), LabError> {
        let read = AccountReadRequest {
            account_identity,
            mode,
            requested_at: observed_at,
            observed_at,
            received_at,
            balances,
            own_orders_read_back: false,
        };
        match self.record_account_read(
            &read,
            live_execution_policy,
            false,
            capture_live_day_baseline,
        )? {
            AccountReadOutcome::Recorded | AccountReadOutcome::DivergedWithoutActiveSession => {
                Ok(())
            }
            AccountReadOutcome::NotComparable { .. } => Err(LabError::BlockedEvidence(
                "LIVE_ACCOUNT_READ_NOT_COMPARABLE: own order effects are in flight or newer \
                 than the read"
                    .into(),
            )),
        }
    }

    /// Record one account read and settle it against the ledger, unless it is
    /// not comparable with the ledger yet.
    ///
    /// A LIVE read is comparable only if the ledger holds every own effect the
    /// read could reflect and the read was computed after every own effect the
    /// ledger holds. It is not comparable while an own order on the account
    /// is in flight (sent without a final venue state: `SUBMITTED_UNKNOWN`,
    /// `OPEN`, `PARTIALLY_FILLED` or `NEEDS_RECONCILIATION`), or when an own
    /// fill, fee accrual, day baseline, activation reference or flow
    /// acknowledgement was recorded, on the local clock, in or after the whole
    /// second the read was requested in. Such a read is not recorded and
    /// changes no session: no fence and no release.
    ///
    /// Not comparable is bounded. Once the account's last recorded read is
    /// older than the smallest `max_balance_age_seconds` of its RUNNING or
    /// PAUSED LIVE sessions (the age at which order admission already refuses
    /// the balance as stale), the read is compared like a comparable one: a
    /// match is recorded and changes no session, a difference fences. A
    /// difference while own orders are in flight is judged only on a read
    /// taken after their readback (`own_orders_read_back`).
    ///
    /// A comparable LIVE read that differs only by a KRW inflow, under every
    /// precondition of an operator acknowledgement, is acknowledged
    /// automatically in the same transaction (`SYSTEM_AUTO_KRW_INFLOW`):
    /// recorded, the loss reference moved by the inflow, no session state
    /// changed. Every other difference fences, unless the account has no LIVE
    /// session `RUNNING`, `PAUSED` or `NEEDS_RECONCILIATION`: then there is nothing
    /// to fence and the read is recorded as
    /// [`AccountReadOutcome::DivergedWithoutActiveSession`].
    ///
    /// # Errors
    /// As [`Self::automation_record_account_snapshot_with_policy`]; a
    /// compared read that diverges with a session to fence is
    /// `BLOCKED_EVIDENCE: LIVE_ACCOUNT_FLOW_UNRECONCILED` after the fence is
    /// committed.
    pub fn automation_record_account_read_with_policy(
        &mut self,
        request: &AccountReadRequest<'_>,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AccountReadOutcome, LabError> {
        self.record_account_read(request, live_execution_policy, true, true)
    }

    /// `auto_ack`: the caller knows when the read was requested, so a read
    /// found comparable may be acknowledged automatically as a KRW inflow.
    fn record_account_read(
        &mut self,
        request: &AccountReadRequest<'_>,
        live_execution_policy: LiveExecutionPolicy,
        auto_ack: bool,
        capture_live_day_baseline: bool,
    ) -> Result<AccountReadOutcome, LabError> {
        let read = AccountSnapshotRead {
            account_identity: request.account_identity,
            mode: request.mode,
            observed_at: request.observed_at,
            received_at: request.received_at,
            balances: request.balances,
        };
        let transaction = self.connection.transaction().map_err(sql_error)?;
        if request.requested_at > request.observed_at {
            return Err(LabError::DataCorrupt(
                "account read request started after its observation".into(),
            ));
        }
        let not_comparable =
            account_read_not_comparable(&transaction, request, live_execution_policy)?;
        if let Some(cause) = not_comparable {
            let diverges = compare_account_balance_ledger(
                &transaction,
                request.account_identity,
                request.observed_at,
                request.balances,
                None,
            )?
            .first_divergence()
            .is_some();
            let own_orders_in_flight = cause == NotComparableCause::OwnOrdersInFlight;
            // Within the bound nothing is judged. Past it the read is
            // compared like any other, so a real divergence cannot hide;
            // a difference while own orders are in flight first gets their
            // readback and one fresh read.
            if !comparable_read_overdue(&transaction, request)?
                || (diverges && own_orders_in_flight && !request.own_orders_read_back)
            {
                return Ok(AccountReadOutcome::NotComparable {
                    diverges,
                    own_orders_in_flight,
                });
            }
        }
        let recorded = insert_account_snapshot(&transaction, &read)?;
        // Only a provably comparable read may be acknowledged automatically:
        // one judged only because it is overdue fences, which is recoverable;
        // an append-only acknowledgement is not.
        match settle_account_snapshot_inner(
            &transaction,
            &read,
            &recorded,
            live_execution_policy,
            auto_ack && not_comparable.is_none(),
            capture_live_day_baseline,
        )? {
            AccountSnapshotSettlement::Settled => {
                transaction.commit().map_err(sql_error)?;
                Ok(AccountReadOutcome::Recorded)
            }
            AccountSnapshotSettlement::DivergedWithoutActiveSession(reason) => {
                // shortcut: logs once per distinct balances read, not per distinct ledger
                // divergence; with no session no own fill moves the ledger, so they coincide.
                let previous_digest: Option<String> = transaction
                    .query_row(
                        "SELECT balances_digest FROM automation_account_snapshots \
                         WHERE account_identity=?1 AND snapshot_sequence<?2 \
                         ORDER BY snapshot_sequence DESC LIMIT 1",
                        params![request.account_identity, to_sql_u64(recorded.sequence)?],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(sql_error)?;
                transaction.commit().map_err(sql_error)?;
                if previous_digest.as_deref() != Some(recorded.balances_digest.as_str()) {
                    tracing::info!(
                        target: crate::storage::log_target::STORAGE,
                        event = "live_account_divergence_without_active_session",
                        snapshot_sequence = recorded.sequence,
                        reason = %reason,
                        disposition = "RECORDED_NOTHING_TO_FENCE"
                    );
                }
                Ok(AccountReadOutcome::DivergedWithoutActiveSession)
            }
            AccountSnapshotSettlement::FlowFenced(reason) => {
                // Keep the observed snapshot and the account-scoped session
                // fence durable even though the read cannot be admitted as
                // reconciled evidence. A later fresh matching snapshot, or an
                // explicit acknowledgement of the external flow, may move
                // fenced sessions to PAUSED, never RUNNING.
                transaction.commit().map_err(sql_error)?;
                Err(LabError::BlockedEvidence(format!(
                    "LIVE_ACCOUNT_FLOW_UNRECONCILED: {reason}"
                )))
            }
        }
    }
}
