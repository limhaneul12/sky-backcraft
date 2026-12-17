//! Read-only evidence for the LIVE stop-loss dashboard.

use super::{
    AutomationSessionMode, AutomationSessionState, AutomationSessionView, LabError, Store,
    VerifiedMarketRules,
};
use rusqlite::{OptionalExtension, params};

impl Store {
    /// Return this session's last saved rules and whether its loss reasons
    /// allow a reducing exit. The caller must still check age, size and funds.
    ///
    /// # Errors
    /// Propagates database read failures. Missing or undecodable rules are unknown.
    pub fn automation_protection_evidence(
        &self,
        session: &AutomationSessionView,
    ) -> Result<(Option<VerifiedMarketRules>, bool), LabError> {
        if session.mode != AutomationSessionMode::Live {
            return Ok((None, false));
        }
        let saved: Option<String> = self
            .connection
            .query_row(
                "SELECT rules_snapshot_json FROM automation_orders \
                 WHERE session_id=?1 AND account_identity=?2 AND market=?3 \
                 ORDER BY created_at_utc DESC,rowid DESC LIMIT 1",
                params![
                    session.session_id.as_str(),
                    session.account_identity,
                    session.market.code(),
                ],
                |row| row.get(0),
            )
            .optional()
            .map_err(super::sql_error)?;
        let rules = saved.and_then(|json| serde_json::from_str(&json).ok());
        // A held session's stop is the protective class, with its waiver.
        let class = if session.state != AutomationSessionState::Running
            && super::protective_exit::in_protective_scope(
                session.mode,
                super::state_name(session.state),
                session.recovery_reason.as_deref(),
            ) {
            super::AdmissionClass::ProtectiveExitUnderFence
        } else {
            super::AdmissionClass::Strategy
        };
        let loss_waiver = session.account_risk.as_ref().is_some_and(|account| {
            super::protective_exit::loss_block_waived(class, &account.effective_loss.block_reasons)
        });
        Ok((rules, loss_waiver))
    }
}
