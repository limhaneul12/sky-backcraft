//! Bounded saved-evidence projection for the automation dashboard.

use super::JobService;
use crate::contracts::{
    AlexandriaDebriefReceipt, AutomationOperationalDashboard, AutomationOperationalReview,
    AutomationReviewSnapshot, AutomationSessionId, AutomationSessionView, CandleObservation,
    DebriefEquityObservation, LabError, ProbeCount, RealtimeStatus, UtcTimestamp,
};
use backcraft_reporting::reporting::{metrics, operational_regime};
use backcraft_storage::storage::Store;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use serde_json::Value;

impl JobService {
    pub(super) async fn automation_operational_dashboard(
        &self,
        session_id: AutomationSessionId,
        kst_date: Option<String>,
    ) -> Result<Value, LabError> {
        let policy = self.live_execution_policy();
        let observed_at = UtcTimestamp::now();
        let kst_date = kst_date.map_or_else(|| metrics::utc_to_kst_date_string(observed_at), Ok)?;
        let (kst_start, kst_end) = metrics::kst_day_utc_bounds(&kst_date)?;
        if kst_start > observed_at {
            return Err(LabError::InvalidConfig(
                "dashboard debrief day is in the future".into(),
            ));
        }
        let period = DebriefPeriod {
            kst_date,
            start: kst_start,
            exact_end: (kst_end <= observed_at).then_some(kst_end),
        };
        let realtime = self.realtime_status();
        let live_send_enabled = policy.is_enabled()
            && self
                .inner
                .automation_live_venue
                .live_order_send_gate()
                .is_some_and(|gate| gate.is_enabled());
        let dashboard = self
            .bounded_saved_review(
                "automation_operational_dashboard",
                move |store| load_dashboard_inputs(store, &session_id, observed_at, policy, period),
                move |input| project_dashboard(input, observed_at, realtime, live_send_enabled),
            )
            .await?;
        Ok(serde_json::to_value(dashboard)?)
    }
}

struct DebriefPeriod {
    kst_date: String,
    start: UtcTimestamp,
    exact_end: Option<UtcTimestamp>,
}

struct DashboardInputs {
    kst_date: String,
    day_receipt: Option<AlexandriaDebriefReceipt>,
    session: AutomationSessionView,
    snapshot: Option<AutomationReviewSnapshot>,
    candles: Vec<CandleObservation>,
    opening_equity: Option<DebriefEquityObservation>,
    observed_equity: Option<DebriefEquityObservation>,
    latest_receipt: Option<AlexandriaDebriefReceipt>,
}

fn load_dashboard_inputs(
    store: &mut Store,
    session_id: &AutomationSessionId,
    observed_at: UtcTimestamp,
    policy: LiveExecutionPolicy,
    period: DebriefPeriod,
) -> Result<DashboardInputs, LabError> {
    let session = store.automation_get_session_with_policy(session_id, observed_at, policy)?;
    let snapshot = match store.automation_review_snapshot(session_id) {
        Ok(snapshot) => Some(snapshot),
        Err(LabError::ResourceLimit(_)) => None,
        Err(error) => return Err(error),
    };
    let count = u32::try_from(operational_regime::OBSERVATION_BARS)
        .map_err(|_| LabError::Internal("operational regime window exceeds capacity".into()))?;
    let candles = match session.last_finalized_candle_at {
        Some(cutoff) if cutoff <= observed_at => {
            store.automation_review_candle_tail(&session, cutoff, ProbeCount::try_from(count)?)?
        }
        _ => Vec::new(),
    };
    let (opening_equity, observed_equity) = if snapshot.is_some() {
        store.automation_debrief_equity(&session, period.start, period.exact_end, observed_at)?
    } else {
        (None, None)
    };
    let latest_receipt = store.automation_latest_debrief_receipt(
        &session.account_identity,
        session.mode,
        observed_at,
        None,
    )?;
    let day_receipt = match latest_receipt.as_ref() {
        Some(receipt) if receipt.kst_date == period.kst_date => Some(receipt.clone()),
        Some(_) => store.automation_latest_debrief_receipt(
            &session.account_identity,
            session.mode,
            observed_at,
            Some(&period.kst_date),
        )?,
        None => None,
    };
    Ok(DashboardInputs {
        kst_date: period.kst_date,
        day_receipt,
        session,
        snapshot,
        candles,
        opening_equity,
        observed_equity,
        latest_receipt,
    })
}

fn project_dashboard(
    input: DashboardInputs,
    observed_at_utc: UtcTimestamp,
    realtime: RealtimeStatus,
    live_send_enabled: bool,
) -> Result<AutomationOperationalDashboard, LabError> {
    let DashboardInputs {
        kst_date,
        day_receipt,
        session,
        snapshot,
        candles,
        opening_equity,
        observed_equity,
        latest_receipt,
    } = input;
    let market_readiness = realtime
        .market
        .subscription_readiness
        .into_iter()
        .find(|item| item.market == session.market && item.interval == session.decision_interval);
    let market_regime = operational_regime::project(
        &session.market,
        session.decision_interval,
        &candles,
        session.last_finalized_candle_at,
        observed_at_utc,
        session.risk.max_feed_age_seconds,
    )?;
    let daily_debrief = snapshot
        .as_ref()
        .map(|snapshot| {
            backcraft_reporting::reporting::debrief::project_automation_debrief(
                snapshot,
                &session.account_identity,
                &kst_date,
                observed_at_utc,
                opening_equity.as_ref(),
                observed_equity.as_ref(),
                day_receipt.as_ref(),
            )
        })
        .transpose()?;
    let review = snapshot
        .as_ref()
        .map(backcraft_reporting::reporting::automation_review::build_performance)
        .transpose()?
        .map(|report| AutomationOperationalReview {
            snapshot_digest: report.snapshot_digest,
            snapshot_at_utc: report.snapshot_at_utc,
            mark_at_utc: report.mark_at_utc,
            strategy_quantity: report.remaining_volume,
            strategy_cost_krw: report.remaining_cost_krw,
            cumulative_net_pnl_krw: report.total_pnl_krw,
            max_drawdown_ratio: report.max_drawdown_ratio,
            position_releases: report.position_releases,
        });
    let entry_readiness = backcraft_reporting::reporting::operational_entry::project(
        &session,
        snapshot.as_ref(),
        review.as_ref(),
        live_send_enabled,
    )?;
    Ok(AutomationOperationalDashboard {
        session,
        observed_at_utc,
        feed_observed_at_utc: realtime.observed_at_utc,
        market_readiness,
        market_regime: Some(market_regime),
        entry_readiness,
        daily_debrief,
        latest_alexandria_receipt: latest_receipt,
        review,
        review_limit_reached: snapshot.is_none(),
    })
}
