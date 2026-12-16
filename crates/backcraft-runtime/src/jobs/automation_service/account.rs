//! Account reads, snapshots and the LIVE UTC-day baseline.

use super::{
    AUTOMATION_LIVE_DISABLED_REASON, age_seconds, automation_mode_enabled, client_error,
    read_and_reconcile_clock, verify_venue_mode,
};
use crate::contracts::{
    AutomationAccountDayBaselineStatus, AutomationSessionId, AutomationSessionMode,
    AutomationSessionState, AutomationSessionWrite, ContentHash, LabError, PriceKrw, RequestId,
    UtcTimestamp,
};
use crate::jobs::JobService;
use backcraft_engine::automation::{AutomationAccountPosition, AutomationRuntimeRecord};
use backcraft_storage::storage::{AccountReadOutcome, AccountReadRequest};
use backcraft_upbit::upbit::client::UpbitOrderDetail;

impl JobService {
    /// Idempotent UTC `00:00:00Z` LIVE day baseline rollover watchdog.
    ///
    /// When the current UTC day has no persisted baseline and the prior UTC day
    /// has a `VERIFIED` LIVE baseline, fetches live venue balances and verifies
    /// exact ledger continuity (`prior_baseline + fills - fees == snapshot`) plus
    /// finalized `00:00:00Z` candle marks before persisting a
    /// `PRIOR_DAY_VERIFIED_LEDGER_ROLLOVER` baseline under a deterministic
    /// `RequestId`. Fails closed without silent adjustment on any missing or
    /// mismatched precondition.
    pub(super) async fn try_auto_rollover_live_day_baseline(
        &self,
        record: &mut AutomationRuntimeRecord,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        if record.view.mode != AutomationSessionMode::Live
            || record.view.state != AutomationSessionState::Running
        {
            return Ok(false);
        }
        let venue = self.automation_venue(AutomationSessionMode::Live);
        if verify_venue_mode(venue, AutomationSessionMode::Live).is_err() {
            return Ok(false);
        }
        let expected_identity = venue.account_identity();
        if record.account_identity != expected_identity
            || record.view.account_identity != expected_identity
        {
            return Ok(false);
        }
        let account_identity = record.account_identity.clone();
        let eligible = self
            .inner
            .database
            .call("automation_live_day_rollover_eligible", move |store| {
                store.automation_live_day_rollover_eligible(&account_identity, now)
            })
            .await?;
        if !eligible {
            return Ok(false);
        }
        let balances = to_upbit_balances(venue.account_balances().await.map_err(client_error)?);
        let account_identity = record.account_identity.clone();
        let session_id = record.view.session_id.clone();
        let live_execution_policy = self.live_execution_policy();
        let applied = self
            .inner
            .database
            .call("automation_live_day_baseline_auto_rollover", move |store| {
                let Some(baseline_input) = store.automation_prepare_live_day_rollover_input(
                    &account_identity,
                    &balances,
                    now,
                )?
                else {
                    return Ok(None);
                };
                let request_id =
                    auto_rollover_request_id(&account_identity, &baseline_input.day_utc)?;
                store.automation_record_account_snapshot_with_policy(
                    &account_identity,
                    AutomationSessionMode::Live,
                    now,
                    now,
                    &balances,
                    live_execution_policy,
                )?;
                let current = store.automation_get_session_with_policy(
                    &session_id,
                    now,
                    live_execution_policy,
                )?;
                let write = AutomationSessionWrite::RecordBaseline {
                    request_id,
                    session_id,
                    expected_sequence: current.sequence,
                    baseline: baseline_input,
                };
                let response = store.automation_write_with_policy(
                    &write,
                    None,
                    None,
                    now,
                    live_execution_policy,
                )?;
                Ok(Some(response))
            })
            .await?;
        if let Some(response) = applied {
            let day_utc = response
                .baseline
                .as_ref()
                .map(|view| view.day_utc.as_str())
                .unwrap_or_default();
            let verified = response
                .baseline
                .as_ref()
                .is_some_and(|view| view.sufficient_for_risk_admission);
            tracing::info!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_live_day_baseline_auto_rollover",
                session_id = %response.session.session_id,
                day_utc,
                verified,
                "automatic UTC midnight live day baseline rollover applied"
            );
            record.view = response.session;
            return Ok(true);
        }
        Ok(false)
    }

    /// Read the account through `source` and record the read under the
    /// storage comparability rule. A LIVE read that differs from the ledger
    /// while own orders are in flight is not comparable yet: those orders are
    /// read back first, then one fresh read is recorded the same way. A
    /// transient venue failure of that readback still takes the fresh read;
    /// any other failure propagates.
    pub(super) async fn record_account_read(
        &self,
        mode: AutomationSessionMode,
        account_identity: &str,
        source: AccountReadSource,
    ) -> Result<(), LabError> {
        let first = self
            .record_one_account_read(mode, account_identity, source, false)
            .await?;
        if first
            != (AccountReadOutcome::NotComparable {
                diverges: true,
                own_orders_in_flight: true,
            })
        {
            return Ok(());
        }
        // Only a transient venue failure is tolerated: the fresh read below is
        // then still not comparable within the bound and is judged past it.
        // Corrupt responses, scope violations and storage failures propagate.
        match self
            .readback_account_orders(mode, account_identity, source)
            .await
        {
            Ok(()) => {}
            Err(
                error @ (LabError::NetworkUnavailable(_)
                | LabError::RateLimited(_)
                | LabError::TemporarilyBlocked(_)),
            ) => tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_account_read_order_readback_failed",
                error = %error,
                disposition = "READ_JUDGED_ONLY_PAST_THE_BOUND"
            ),
            Err(error) => return Err(error),
        }
        self.record_one_account_read(mode, account_identity, source, true)
            .await
            .map(|_| ())
    }

    async fn record_one_account_read(
        &self,
        mode: AutomationSessionMode,
        account_identity: &str,
        source: AccountReadSource,
        own_orders_read_back: bool,
    ) -> Result<AccountReadOutcome, LabError> {
        let requested_at = read_and_reconcile_clock();
        let balances = match source {
            AccountReadSource::Venue => to_upbit_balances(
                self.automation_venue(mode)
                    .account_balances()
                    .await
                    .map_err(client_error)?,
            ),
            AccountReadSource::PrivateClient { generation } => self
                .inner
                .automation_live_venue
                .get_accounts()
                .await
                .map_err(|error| self.private_readback_error(generation, error))?,
        };
        // Private account responses do not carry an authoritative historical
        // as-of clock; bind the local observation to when the response arrived.
        let observed_at = read_and_reconcile_clock();
        let identity = account_identity.to_owned();
        let live_execution_policy = self.live_execution_policy();
        self.inner
            .database
            .call("automation_record_account_read", move |store| {
                store.automation_record_account_read_with_policy(
                    &AccountReadRequest {
                        account_identity: &identity,
                        mode,
                        requested_at,
                        observed_at,
                        received_at: observed_at,
                        balances: &balances,
                        own_orders_read_back,
                    },
                    live_execution_policy,
                )
            })
            .await
    }

    /// Read back every own order of the account that is in flight and
    /// reconcile what the venue reports, without the account refresh a
    /// terminal readback triggers elsewhere. An order the venue cannot report
    /// stays in flight.
    async fn readback_account_orders(
        &self,
        mode: AutomationSessionMode,
        account_identity: &str,
        source: AccountReadSource,
    ) -> Result<(), LabError> {
        let account = account_identity.to_owned();
        let targets = self
            .inner
            .database
            .call("automation_account_order_readback_targets", move |store| {
                store.automation_account_order_readback_targets(&account)
            })
            .await?;
        let venue = self.automation_venue(mode);
        for order in targets {
            if order.account_identity != account_identity {
                return Err(LabError::DataCorrupt(
                    "account-scoped order readback returned another account".into(),
                ));
            }
            let Some(detail) = venue
                .order_by_identifier(&order.request.client_identifier)
                .await
                .map_err(|error| match source {
                    AccountReadSource::Venue => client_error(error),
                    AccountReadSource::PrivateClient { generation } => {
                        self.private_readback_error(generation, error)
                    }
                })?
            else {
                continue;
            };
            let detail: UpbitOrderDetail = detail.into();
            let now = UtcTimestamp::now();
            self.inner
                .database
                .call("automation_account_read_order_reconcile", move |store| {
                    store.automation_reconcile_order(&detail, now)
                })
                .await?;
        }
        Ok(())
    }

    pub(super) async fn refresh_account(
        &self,
        mode: AutomationSessionMode,
        expected_account_identity: &str,
    ) -> Result<(), LabError> {
        if !automation_mode_enabled(mode, self.live_execution_policy()) {
            return Err(LabError::BlockedEvidence(
                AUTOMATION_LIVE_DISABLED_REASON.into(),
            ));
        }
        let venue = self.automation_venue(mode);
        verify_venue_mode(venue, mode)?;
        let identity = venue.account_identity();
        if identity != expected_account_identity {
            return Err(LabError::Conflict(
                "account refresh adapter identity differs from the durable session scope".into(),
            ));
        }
        Box::pin(self.record_account_read(mode, &identity, AccountReadSource::Venue)).await
    }

    pub(super) async fn read_account_position(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        mark: PriceKrw,
        now: UtcTimestamp,
    ) -> Result<AutomationAccountPosition, LabError> {
        let id = session_id.clone();
        self.inner
            .database
            .call("automation_account_position", move |store| {
                store.automation_account_position(&id, mark, now)
            })
            .await
    }

    /// Read the current or requested `UTC`-day account baseline status for an automation session
    /// without intermediate `serde_json::Value` serialization.
    ///
    /// # Errors
    /// Rejects invalid `day_utc` dates and propagates session-lookup or storage failures.
    pub async fn automation_baseline_status_typed(
        &self,
        session_id: AutomationSessionId,
        day_utc: Option<String>,
    ) -> Result<AutomationAccountDayBaselineStatus, LabError> {
        let now = UtcTimestamp::now();
        let live_execution_policy = self.live_execution_policy();
        self.inner
            .database
            .call("automation_baseline_status", move |store| {
                store.automation_baseline_status_with_policy(
                    &session_id,
                    day_utc.as_deref(),
                    now,
                    live_execution_policy,
                )
            })
            .await
    }
}

fn auto_rollover_request_id(account_identity: &str, day_utc: &str) -> Result<RequestId, LabError> {
    let account_segment = account_identity
        .strip_prefix("live:upbit:")
        .filter(|rest| {
            !rest.is_empty()
                && rest.len() <= 64
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .map_or_else(
            || {
                ContentHash::of_bytes(account_identity.as_bytes())
                    .as_str()
                    .to_owned()
            },
            str::to_owned,
        );
    RequestId::new(format!("auto-rollover-{account_segment}-{day_utc}"))
}

pub(super) fn validate_account_position_freshness(
    position: &AutomationAccountPosition,
    now: UtcTimestamp,
    max_age_seconds: u32,
) -> Result<(), LabError> {
    let age = age_seconds(now, position.account_observed_at)?;
    if age > i64::from(max_age_seconds) {
        return Err(LabError::BlockedEvidence(
            "ACCOUNT_BALANCE_STALE: current-position sizing requires a fresh scoped snapshot"
                .into(),
        ));
    }
    Ok(())
}

/// Which client an account read goes through. In production both reach the
/// same LIVE account; the private client also serves the stream's myAsset
/// signal.
#[derive(Clone, Copy)]
pub(super) enum AccountReadSource {
    Venue,
    PrivateClient { generation: u64 },
}

pub(super) fn to_upbit_balances(
    balances: Vec<crate::contracts::venue::VenueAccountBalance>,
) -> Vec<backcraft_upbit::upbit::client::UpbitAccountBalance> {
    balances.into_iter().map(Into::into).collect()
}
