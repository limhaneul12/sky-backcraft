//! Finalized-candle decisions: bounded fetch, gap evidence, causal policy
//! sources, protection breach and the atomic decision record.

use super::account::validate_account_position_freshness;
use super::{ACCOUNT_FLOW_FENCE_REASON, ORDER_READBACK_FENCE_REASON, age_seconds};
use crate::contracts::{
    AutomationIntentId, AutomationSessionId, AutomationSessionMode, AutomationSessionState,
    AutomationSide, CandleInterval, CandleObservation, LabError, UtcTimestamp,
    VerifiedProviderCoverage, Weight,
};
use crate::jobs::JobService;
use backcraft_engine::automation::{
    AutomationAccountPosition, AutomationCheckpoint, AutomationCursorGap, AutomationProofRecheck,
    AutomationRuntimeRecord,
};
use backcraft_engine::strategy::StrategyEvaluation;
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::BTreeMap;

const AUTOMATION_CATCHUP_LIMIT: usize = 32;
const AUTOMATION_MAX_CANDLES: u32 = 199;

/// The HOLD reason of a bar saved while a reserved exit waits to be sent.
const EXIT_WAITING_DISPOSITION: &str = "RESERVED_EXIT_AWAITING_SEND";

/// What a pass over the due candles may do with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DecisionPass {
    /// Judge the newest fresh bar.
    Current,
    /// As `Current` for a session under a recovery reason.
    RestartReplay,
    /// Save every bar as a HOLD: the session's exit is reserved and unsent.
    ExitWaiting,
}

impl JobService {
    #[expect(
        clippy::too_many_lines,
        reason = "one bounded evaluator pass preserves finalized-candle causality through catch-up and durable intent"
    )]
    pub(super) async fn process_next_decision_batch(
        &self,
        record: &mut AutomationRuntimeRecord,
        pass: DecisionPass,
    ) -> Result<bool, LabError> {
        let restart_replay = pass == DecisionPass::RestartReplay;
        let exit_waiting = pass == DecisionPass::ExitWaiting;
        let now = UtcTimestamp::now();
        if let Some(last) = record.view.last_finalized_candle_at
            && catch_up_fetch(last, record.view.decision_interval, now)?.count == 0
        {
            return Ok(false);
        }
        let decision_guard = if record.view.mode == AutomationSessionMode::Live {
            self.inner
                .automation_live_venue
                .live_order_send_gate()
                .map(|gate| {
                    let generation = gate.generation();
                    (gate, generation)
                })
        } else {
            None
        };
        let mut checkpoint = restore_checkpoint(record)?;
        verify_checkpoint_cursor(&checkpoint, &record.view)?;
        let fetch = decision_fetch_count(record, &checkpoint, now)?;
        if fetch.count == 0 {
            return Ok(false);
        }
        let observations = self
            .poll_observations(
                &record.view.market,
                record.view.decision_interval,
                fetch.count,
            )
            .await?;
        // The fetch is bounded. Without verified absence evidence for the span
        // before its first candidate the session fails closed below, like any
        // other unexplained gap; only a clamped backlog is named as such.
        let page_exceeded =
            backlog_page_misses_cursor(record.view.last_finalized_candle_at, fetch, &observations);
        let candidates = observations
            .into_iter()
            .filter(|observation| {
                record
                    .view
                    .last_finalized_candle_at
                    .is_none_or(|cursor| observation.candle.close_time_utc > cursor)
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Ok(false);
        }

        // A source that needs more bars than one bounded page can never be
        // fed: its cursor only ages. Fence it like the other source gaps; poll
        // failures below stay transient and propagate.
        let plan = match cross_source_fetch_plan(&checkpoint, UtcTimestamp::now()) {
            Ok(plan) => plan,
            // As at a candle gap below: no recovery while an exit waits.
            Err(error @ LabError::DataGap(_)) if exit_waiting => {
                return Err(LabError::BlockedEvidence(error.to_string()));
            }
            Err(error @ LabError::DataGap(_)) => {
                self.hold_automation_source_gap(record, &error).await?;
                *record = self
                    .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                    .await?;
                return Ok(true);
            }
            Err(error) => return Err(error),
        };
        let source_bars = self.load_cross_interval_bars(plan).await?;
        let batch_end = candidates.len().min(AUTOMATION_CATCHUP_LIMIT);
        for index in 0..batch_end {
            if self.inner.stop.is_cancelled() {
                return Err(LabError::Cancelled(
                    "automation candle processing stopped".into(),
                ));
            }
            let observation = candidates[index].clone();
            let is_last_available = index + 1 == candidates.len();
            let paused = record.view.state == AutomationSessionState::Paused;
            let fence = if exit_waiting {
                Some(EXIT_WAITING_DISPOSITION)
            } else if paused {
                Some("SESSION_PAUSED")
            } else {
                [ACCOUNT_FLOW_FENCE_REASON, ORDER_READBACK_FENCE_REASON]
                    .into_iter()
                    .find(|reason| record.view.recovery_reason.as_deref() == Some(*reason))
                    .filter(|_| record.view.state == AutomationSessionState::NeedsReconciliation)
            };
            let bar_fresh = age_seconds(UtcTimestamp::now(), observation.candle.close_time_utc)?
                <= i64::from(record.view.risk.max_feed_age_seconds);
            let fresh_last = is_last_available && bar_fresh;
            let is_current_eligible = fence.is_none() && fresh_last;
            // In the protective scope (account-flow fence, LIVE pause) the
            // newest fresh bar still gets its hard stop judged (see
            // `protective_stop_under_fence`).
            let protective_scope = super::in_protective_scope(&record.view);
            let protective_bar = fresh_last && protective_scope && !exit_waiting;
            let boundary_gap = match record.view.last_finalized_candle_at {
                Some(cursor) => observation.candle.open_time_utc != cursor,
                None => {
                    observation.candle.close_time_utc > record.view.created_at_utc
                        && observation.candle.close_time_utc
                            != first_close_after(
                                record.view.created_at_utc,
                                record.view.decision_interval,
                            )?
                }
            };
            // A provider-confirmed absent bar is not a gap: the next actual bar
            // is admitted with the same verified coverage paper sessions use.
            let mut coverage = VerifiedProviderCoverage::empty();
            if boundary_gap {
                match self.automation_cursor_gap(record, &observation).await? {
                    AutomationCursorGap::ProviderConfirmedAbsent(verified) => coverage = verified,
                    AutomationCursorGap::AwaitingProviderConfirmation => {
                        // Bounded in storage: once the wait recorded for this
                        // gap has lasted `max_feed_age_seconds` the gap
                        // classifies as PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT.
                        if self
                            .record_absence_confirmation_wait(record, &observation)
                            .await?
                        {
                            tracing::warn!(
                                target: crate::log_target::AUTOMATION_SERVICE,
                                event = "automation_awaiting_provider_absence_confirmation",
                                session_id = %record.view.session_id,
                                market = %record.view.market.code(),
                                blocked_candle_open = %observation.candle.open_time_utc,
                                blocked_candle_close = %observation.candle.close_time_utc,
                                recovery_after_seconds_past_wait_start =
                                    record.view.risk.max_feed_age_seconds,
                                outcome = "NO_DECISION_UNTIL_CONFIRMED_OR_RECOVERY"
                            );
                        }
                        return Err(LabError::BlockedEvidence(format!(
                            "AWAITING_PROVIDER_ABSENCE_CONFIRMATION: {} {:?} candle gap before {}",
                            record.view.market.code(),
                            record.view.decision_interval,
                            observation.candle.open_time_utc
                        )));
                    }
                    // A gap recovery keeps no hard stop and would take the
                    // reserved exit with it. The cursor stops here instead:
                    // the exit can still go out until the feed age releases
                    // it, and the next pass then enters the recovery.
                    AutomationCursorGap::RecoveryRequired if exit_waiting => {
                        return Err(LabError::BlockedEvidence(
                            "RESERVED_EXIT_BEFORE_CANDLE_GAP_RECOVERY".into(),
                        ));
                    }
                    AutomationCursorGap::RecoveryRequired => {
                        // Storage re-judges the evidence in the same transaction
                        // that enters recovery; evidence that changed meanwhile
                        // is retried on the next pass, never acted on here.
                        let page_exceeded = index == 0 && page_exceeded;
                        return match self
                            .fail_closed_candle_gap(record, &observation, page_exceeded)
                            .await?
                        {
                            AutomationCursorGap::RecoveryRequired => Ok(true),
                            _ => Err(LabError::BlockedEvidence(
                                "AUTOMATION_GAP_EVIDENCE_CHANGED_DURING_PROCESSING".into(),
                            )),
                        };
                    }
                    AutomationCursorGap::Contiguous => {
                        return Err(LabError::Conflict(
                            "automation candle cursor changed during finalized-candle processing"
                                .into(),
                        ));
                    }
                }
            }

            if let Err(error) = feed_causal_sources(
                &mut checkpoint,
                &source_bars,
                observation.candle.close_time_utc,
            ) {
                self.record_preparation(
                    record,
                    &observation,
                    &checkpoint,
                    crate::contracts::DecisionPreparationStatus::AwaitingPolicySources,
                )
                .await?;
                if exit_waiting && matches!(error, LabError::DataGap(_)) {
                    return Err(LabError::BlockedEvidence(error.to_string()));
                }
                if matches!(error, LabError::DataGap(_)) {
                    self.hold_automation_source_gap(record, &error).await?;
                    *record = self
                        .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                        .await?;
                    return Ok(true);
                }
                return Err(error);
            }
            let pre_start = observation.candle.close_time_utc <= record.view.created_at_utc;
            if pre_start || !is_current_eligible {
                let cash = backcraft_engine::strategy::PositionView::cash()?;
                let evaluation =
                    checkpoint.observe_with_provider_coverage(&observation, cash, &coverage)?;
                checkpoint.last_observation = Some(observation.clone());
                if pre_start {
                    checkpoint.episode_opened_at = None;
                    checkpoint.held_decision_bars = 0;
                } else {
                    // No sent order is in flight while catching up (an exit
                    // may wait unsent), so a position held at the cursor is
                    // still held: count the real bar and
                    // keep its low for the next fresh bar's protection check.
                    if checkpoint.episode_opened_at.is_some() {
                        checkpoint.held_decision_bars = checkpoint
                            .held_decision_bars
                            .checked_add(1)
                            .ok_or_else(|| {
                                LabError::ResourceLimit("held decision bar count overflow".into())
                            })?;
                    }
                    // In the protective scope only a bar within the feed age
                    // of now may count toward the stop. A pause outside it
                    // (MOCK, restart readback) keeps no stop: on resume only
                    // the price then counts, not a dip that recovered.
                    let note_low = if protective_scope {
                        bar_fresh
                    } else {
                        !paused && (fence != Some(ACCOUNT_FLOW_FENCE_REASON) || bar_fresh)
                    };
                    if note_low {
                        checkpoint.note_catch_up_low(observation.candle.low);
                    }
                }
                let protective = if protective_bar && !pre_start {
                    Some(
                        self.protective_stop_under_fence(
                            record,
                            &observation,
                            &mut checkpoint,
                            decision_guard.as_ref(),
                        )
                        .await?,
                    )
                } else {
                    None
                };
                // Stale-low rule under the fence: a judged bar consumes the
                // saved lows (breach or not), and a refused bar drops them, so
                // a dip seen while the stop could not act never fires later.
                // Only an unresolved own order keeps them for the next bar.
                if let Some(stop) = &protective {
                    let retryable = matches!(stop, ProtectiveStop::Hold(detail)
                        if detail["reason"] == "OWN_ORDER_UNRESOLVED");
                    if !retryable {
                        checkpoint.catch_up_low = None;
                    }
                }
                if pre_start {
                    self.persist_warmup_candle(record, &observation, &checkpoint, restart_replay)
                        .await?;
                } else if let Some(ProtectiveStop::Exit(mut evaluation_json)) = protective {
                    checkpoint.reentry_cooldown =
                        backcraft_engine::engine::protection::ReentryCooldown::after_hard_stop(
                            record.view.risk.reentry_cooldown_bars,
                        );
                    evaluation_json["policy_evaluation"] = serde_json::json!(
                        evaluation
                            .as_ref()
                            .map(|evaluation| evaluation_to_value(evaluation, None))
                    );
                    let intent_id = decision_intent_id(&record.view.session_id, &observation);
                    self.record_decision(
                        &record.view.session_id,
                        &observation,
                        &checkpoint,
                        &intent_id,
                        "SELL",
                        &evaluation_json,
                        UtcTimestamp::now(),
                        restart_replay,
                        decision_guard.clone(),
                    )
                    .await?;
                } else {
                    let reason = if let Some(fence) = fence {
                        fence
                    } else if age_seconds(UtcTimestamp::now(), observation.candle.close_time_utc)?
                        > i64::from(record.view.risk.max_feed_age_seconds)
                    {
                        "FEED_STALE"
                    } else {
                        "SUPERSEDED_BY_CURRENT_CAUSAL_CANDLE"
                    };
                    self.persist_catchup_decision(
                        record,
                        &observation,
                        &checkpoint,
                        evaluation.as_ref(),
                        reason,
                        match protective {
                            Some(ProtectiveStop::Hold(detail)) => Some(detail),
                            _ => None,
                        },
                    )
                    .await?;
                }
                record.view.last_finalized_candle_at = Some(observation.candle.close_time_utc);
                continue;
            }

            if !crate::jobs::realtime_runtime::live_private_readiness_is_open(
                self,
                record.view.mode,
            ) {
                self.record_preparation(
                    record,
                    &observation,
                    &checkpoint,
                    crate::contracts::DecisionPreparationStatus::PrivateReadinessBlocked,
                )
                .await?;
                return Ok(true);
            }

            self.refresh_account(record.view.mode, &record.account_identity)
                .await?;
            let received_at = UtcTimestamp::now();
            let position = self
                .read_account_position(
                    &record.view.session_id,
                    observation.candle.close,
                    received_at,
                )
                .await?;
            validate_account_position_freshness(
                &position,
                received_at,
                record.view.risk.max_balance_age_seconds,
            )?;
            let position_view = advance_position_checkpoint(
                &mut checkpoint,
                &position,
                observation.candle.close_time_utc,
                observation.candle.interval,
            )?;
            let evaluation = checkpoint.observe_with_provider_coverage(
                &observation,
                position_view,
                &coverage,
            )?;
            checkpoint.last_observation = Some(observation.clone());
            if let Some(mut evaluation) = evaluation {
                if evaluation.decision_time != observation.candle.close_time_utc {
                    return Err(LabError::DataCorrupt(
                        "strategy evaluation time differs from its finalized source candle".into(),
                    ));
                }
                // A stop breached only during catch-up bars still exits here:
                // stale bars are never traded on, but their lows are judged.
                let catch_up_low = checkpoint.catch_up_low.take();
                let worst_low = catch_up_low.map_or(observation.candle.low, |low| {
                    low.min(observation.candle.low)
                });
                let ratcheted = position.protection.map(|base| {
                    backcraft_engine::engine::protection::compute_ratcheted_position_protection(
                        position.actual_qty,
                        base.average_fill_price,
                        base.strategy_reference_price,
                        checkpoint.episode_peak_price,
                        Some(observation.candle.high),
                        record.view.risk.hard_stop_loss_bps,
                        record.view.risk.trailing_stop_bps,
                        record.view.risk.breakeven_trigger_bps,
                        record.view.risk.breakeven_offset_bps,
                        base.estimated_liquidation_price,
                    )
                });
                if let Some(ref result) = ratcheted {
                    checkpoint.episode_peak_price = result.updated_peak;
                }
                let breached_protection = ratcheted.as_ref().and_then(|result| {
                    backcraft_engine::engine::protection::evaluate_protection_breached(
                        &result.state,
                        worst_low,
                        observation.candle.close,
                    )
                    .then_some(result)
                });
                if breached_protection.is_some() {
                    apply_protection_breach(&mut evaluation, &mut checkpoint)?;
                    checkpoint.reentry_cooldown =
                        backcraft_engine::engine::protection::ReentryCooldown::after_hard_stop(
                            record.view.risk.reentry_cooldown_bars,
                        );
                } else {
                    // Outside the window the strategy neither enters nor
                    // exits; only the hard stop above still acts.
                    if !crate::contracts::inside_active_window(
                        record.view.active_from,
                        record.view.active_until,
                        observation.candle.close_time_utc,
                    ) {
                        evaluation.constrained_target_weight = position.actual_weight;
                        evaluation.state_after = evaluation.state_before;
                        evaluation
                            .reasons
                            .push(crate::contracts::ReasonCode::OutsideActiveWindow);
                    }
                    checkpoint
                        .reentry_cooldown
                        .hold_entry(&mut evaluation, position.actual_weight);
                }
                let action = if position.equity_krw.is_none()
                    && breached_protection.is_none()
                    && position.actual_qty.get() > Decimal::ZERO
                    && evaluation.constrained_target_weight.get() > Decimal::ZERO
                {
                    "HOLD"
                } else {
                    action_for_target(evaluation.constrained_target_weight, position.actual_weight)
                };
                let mut evaluation_json =
                    evaluation_to_value(&evaluation, Some(position.actual_weight));
                if let Some(result) = breached_protection {
                    record_protection_breach_in_evaluation_json(
                        &mut evaluation_json,
                        &result.state,
                        &observation.candle,
                    );
                    if let Some(kind) = result.active_trigger_kind {
                        evaluation_json["hard_stop_loss_breached"]["trigger_kind"] =
                            serde_json::json!(kind.reason_code());
                    }
                    if let Some(peak) = result.updated_peak {
                        evaluation_json["hard_stop_loss_breached"]["episode_peak_price"] =
                            serde_json::json!(peak);
                    }
                    if let Some(low) = catch_up_low {
                        evaluation_json["hard_stop_loss_breached"]["catch_up_low"] =
                            serde_json::json!(low);
                    }
                }
                let intent_id = decision_intent_id(&record.view.session_id, &observation);
                self.record_decision(
                    &record.view.session_id,
                    &observation,
                    &checkpoint,
                    &intent_id,
                    action,
                    &evaluation_json,
                    received_at,
                    restart_replay,
                    decision_guard.clone(),
                )
                .await?;
                record.view.last_finalized_candle_at = Some(observation.candle.close_time_utc);
            } else {
                let warmup = serde_json::json!({
                    "kind": "POLICY_WARMUP",
                    "completed_bars_seen": checkpoint.evaluator.completed_bars_seen(),
                    "decision_time": observation.candle.close_time_utc,
                });
                if restart_replay {
                    let intent_id = decision_intent_id(&record.view.session_id, &observation);
                    self.record_decision(
                        &record.view.session_id,
                        &observation,
                        &checkpoint,
                        &intent_id,
                        "HOLD",
                        &warmup,
                        received_at,
                        true,
                        decision_guard.clone(),
                    )
                    .await?;
                } else {
                    self.persist_warmup_candle(record, &observation, &checkpoint, false)
                        .await?;
                }
                record.view.last_finalized_candle_at = Some(observation.candle.close_time_utc);
            }
        }
        if restart_replay {
            let refreshed = self
                .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
                .await?;
            *record = refreshed;
            return Ok(true);
        }
        Ok(true)
    }

    fn preparation_fact(
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        status: crate::contracts::DecisionPreparationStatus,
    ) -> Result<crate::contracts::DecisionPreparation, LabError> {
        Ok(crate::contracts::DecisionPreparation {
            status,
            market: record.view.market.clone(),
            interval: record.view.decision_interval,
            observation_id: observation.id.clone(),
            decision_time: observation.candle.close_time_utc,
            completed_bars_seen: checkpoint.evaluator.completed_bars_seen(),
            required_bars: u64::try_from(checkpoint.evaluator.decision_warmup_bars().max(1))
                .map_err(|_| {
                    LabError::ResourceLimit("decision preparation warmup overflow".into())
                })?,
        })
    }

    async fn record_preparation(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        status: crate::contracts::DecisionPreparationStatus,
    ) -> Result<(), LabError> {
        let preparation = Self::preparation_fact(record, observation, checkpoint, status)?;
        let session_id = record.view.session_id.clone();
        self.inner
            .database
            .call("automation_record_preparation", move |store| {
                store.automation_record_preparation(&session_id, &preparation, UtcTimestamp::now())
            })
            .await?;
        Ok(())
    }

    async fn persist_catchup_decision(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        evaluation: Option<&StrategyEvaluation>,
        reason: &str,
        protective_stop: Option<Value>,
    ) -> Result<(), LabError> {
        let intent_id = decision_intent_id(&record.view.session_id, observation);
        let policy_evaluation = evaluation.map(|evaluation| evaluation_to_value(evaluation, None));
        let mut evaluation_json = serde_json::json!({
            "recovery_disposition": reason,
            "decision_time_utc": observation.candle.close_time_utc,
            "policy_evaluation": policy_evaluation,
        });
        // Not under the protective marker: a HOLD is not an exit decision.
        if let Some(detail) = protective_stop {
            evaluation_json["protective_stop_under_fence"] = detail;
        }
        self.record_decision(
            &record.view.session_id,
            observation,
            checkpoint,
            &intent_id,
            "HOLD",
            &evaluation_json,
            UtcTimestamp::now(),
            record.view.state == AutomationSessionState::NeedsReconciliation,
            None,
        )
        .await?;
        Ok(())
    }

    /// Owner decision 2026-12-16: keep the account-flow fence, keep the hard
    /// stop running under it and under a LIVE pause. On the newest fresh bar
    /// of a session in the protective scope only the hard stop is judged,
    /// against the session's own position from the ledger and the latest
    /// recorded account read, plus one ordinary read only when that read
    /// cannot serve (`protective_stop_facts`). The fence or pause is left as
    /// it is. Any
    /// precondition that is not known to hold leaves the bar a HOLD that says
    /// why.
    fn protective_stop_precondition_block(
        &self,
        record: &AutomationRuntimeRecord,
        decision_guard: Option<&(
            backcraft_upbit::upbit::live_order_control::LiveOrderSendGate,
            u64,
        )>,
    ) -> Option<&'static str> {
        if !decision_guard.is_some_and(|(gate, _)| gate.is_enabled()) {
            return Some("LIVE_ORDER_SENDING_OFF_OR_UNAVAILABLE");
        }
        if !crate::jobs::realtime_runtime::live_private_readiness_is_open(self, record.view.mode) {
            return Some("PRIVATE_ACCOUNT_RECOVERY_REQUIRED");
        }
        if !record.view.account_risk.as_ref().is_some_and(|projection| {
            !projection.risk.emergency_latched && projection.risk.live_grant_active
        }) {
            return Some("EMERGENCY_LATCH_OR_LIVE_GRANT_INACTIVE");
        }
        if !record.view.risk.has_position_protection() {
            return Some("HARD_STOP_NOT_CONFIGURED");
        }
        if record.view.unresolved_order_count != 0 {
            return Some("OWN_ORDER_UNRESOLVED");
        }
        None
    }

    async fn protective_stop_under_fence(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &mut AutomationCheckpoint,
        decision_guard: Option<&(
            backcraft_upbit::upbit::live_order_control::LiveOrderSendGate,
            u64,
        )>,
    ) -> Result<ProtectiveStop, LabError> {
        let not_evaluated = |reason: &str| {
            ProtectiveStop::Hold(serde_json::json!({"evaluated": false, "reason": reason}))
        };
        if let Some(reason) = self.protective_stop_precondition_block(record, decision_guard) {
            return Ok(not_evaluated(reason));
        }
        let close = observation.candle.close;
        let facts = self.protective_stop_facts(record, close).await;
        let facts = match facts {
            Ok(facts) => facts,
            Err(error @ LabError::Cancelled(_)) => return Err(error),
            // A read-only fact failure must not stall the fenced cursor the
            // acknowledgement needs: the bar stays a HOLD that says why.
            Err(error) => {
                return Ok(not_evaluated(&super::bounded_reason(&error.to_string())));
            }
        };
        if facts.session_quantity.get().is_zero() {
            checkpoint.episode_peak_price = None;
            return Ok(not_evaluated("SESSION_HOLDS_NO_POSITION"));
        }
        let ratcheted = backcraft_engine::engine::protection::compute_ratcheted_position_protection(
            facts.session_quantity,
            facts.protection.average_fill_price,
            facts.protection.strategy_reference_price,
            checkpoint.episode_peak_price,
            Some(observation.candle.high),
            record.view.risk.hard_stop_loss_bps,
            record.view.risk.trailing_stop_bps,
            record.view.risk.breakeven_trigger_bps,
            record.view.risk.breakeven_offset_bps,
            facts.protection.estimated_liquidation_price,
        );
        if !ratcheted.state.protection_active {
            return Ok(not_evaluated("HARD_STOP_NOT_ARMED"));
        }
        // As `advance_position_checkpoint`: a bar that closed before the
        // position opened is not judged against it.
        if facts
            .episode_opened_at
            .is_none_or(|opened| opened > observation.candle.close_time_utc)
        {
            return Ok(not_evaluated("POSITION_OPENED_AFTER_THE_BAR"));
        }
        // The catch-up lows saved under the fence count, as on the first
        // fresh bar after any catch-up.
        let worst_low = checkpoint
            .catch_up_low
            .map_or(observation.candle.low, |low| {
                low.min(observation.candle.low)
            });
        let breached = backcraft_engine::engine::protection::evaluate_protection_breached(
            &ratcheted.state,
            worst_low,
            close,
        );
        // The fence label the bar's HOLD would carry: the pause, else the flow.
        let disposition = if record.view.state == AutomationSessionState::Paused {
            "SESSION_PAUSED"
        } else {
            ACCOUNT_FLOW_FENCE_REASON
        };
        let detail = serde_json::json!({
            "evaluated": true,
            "breached": breached,
            "fence_reason": disposition,
            "stop_loss_trigger_price": ratcheted.state.stop_loss_trigger_price,
            "trigger_kind": ratcheted.active_trigger_kind.map(backcraft_engine::engine::protection::RatchetedProtectionKind::reason_code),
            "episode_peak_price": ratcheted.updated_peak,
            "worst_low": worst_low,
            "close": close,
            "session_quantity": facts.session_quantity,
            "sellable_quantity": facts.sellable_quantity,
            "account_observed_at_utc": facts.account_observed_at,
        });
        if !breached {
            checkpoint.episode_peak_price = ratcheted.updated_peak;
            return Ok(ProtectiveStop::Hold(detail));
        }
        checkpoint.episode_peak_price = None;
        let mut evaluation = serde_json::json!({
            "decision_time_utc": observation.candle.close_time_utc,
            "constrained_target_weight": Weight::new(Decimal::ZERO)?,
            "recovery_disposition": disposition,
        });
        evaluation[backcraft_storage::storage::PROTECTIVE_EXIT_MARKER] = detail;
        record_protection_breach_in_evaluation_json(
            &mut evaluation,
            &ratcheted.state,
            &observation.candle,
        );
        if let Some(low) = checkpoint.catch_up_low {
            evaluation["hard_stop_loss_breached"]["catch_up_low"] = serde_json::json!(low);
        }
        Ok(ProtectiveStop::Exit(evaluation))
    }

    /// Evaluate real-time intrabar position protection (hard stop, breakeven
    /// stop, trailing stop) against the cached live WebSocket orderbook's
    /// `best_bid_price` between finalized candle closes.
    ///
    /// Never modifies `last_finalized_candle_at_utc`, `checkpoint.last_observation`,
    /// or `checkpoint.evaluator`. Returns `Ok(true)` only when a new intrabar
    /// protective `SELL` intent was durably persisted for immediate admission.
    fn resolve_intrabar_mark_price(
        &self,
        market: &crate::contracts::MarketId,
        now: UtcTimestamp,
        max_age: i64,
    ) -> Option<(crate::contracts::PriceKrw, UtcTimestamp, &'static str)> {
        if let Some((book, _source)) = self.peek_realtime_orderbook(market) {
            let book_age = now
                .0
                .signed_duration_since(book.observed_at_utc.0)
                .num_seconds();
            if (-5..=max_age).contains(&book_age) {
                return Some((
                    book.best_bid_price,
                    book.observed_at_utc,
                    "ORDERBOOK_BEST_BID",
                ));
            }
        }
        let tick = self.peek_realtime_ws_trade(market)?;
        let observed_age = now
            .0
            .signed_duration_since(tick.observed_at_utc.0)
            .num_seconds();
        let trade_age = now
            .0
            .signed_duration_since(tick.trade_at_utc.0)
            .num_seconds();
        if (-5..=max_age).contains(&observed_age) && (-5..=max_age).contains(&trade_age) {
            return Some((
                tick.trade_price,
                tick.observed_at_utc,
                "WEBSOCKET_LAST_TRADE",
            ));
        }
        None
    }

    #[expect(
        clippy::too_many_lines,
        reason = "intrabar protection checks live orderbook/trade freshness, episode position, ratcheted peak, and atomic interior intent"
    )]
    pub(super) async fn evaluate_intrabar_realtime_protection(
        &self,
        record: &mut AutomationRuntimeRecord,
    ) -> Result<bool, LabError> {
        if record.view.mode != AutomationSessionMode::Live
            || !record.view.risk.has_position_protection()
            || !(record.view.state == AutomationSessionState::Running
                || super::in_protective_scope(&record.view))
            || record.view.unresolved_order_count != 0
            || record
                .view
                .releasable_quantity
                .is_none_or(|qty| qty.get() <= Decimal::ZERO)
        {
            return Ok(false);
        }
        let is_running = record.view.state == AutomationSessionState::Running;
        let decision_guard = self
            .inner
            .automation_live_venue
            .live_order_send_gate()
            .map(|gate| {
                let generation = gate.generation();
                (gate, generation)
            });
        let send_allowed = if is_running {
            self.inner.automation_live_venue.live_trading_enabled()
        } else {
            decision_guard
                .as_ref()
                .is_some_and(|(gate, _)| gate.is_enabled())
        };
        if !send_allowed {
            return Ok(false);
        }
        if !crate::jobs::realtime_runtime::live_private_readiness_is_open(self, record.view.mode) {
            return Ok(false);
        }
        if !record.view.account_risk.as_ref().is_some_and(|projection| {
            !projection.risk.emergency_latched && projection.risk.live_grant_active
        }) {
            return Ok(false);
        }
        if let Some(feed) = &self.inner.public_market_feed {
            feed.watch_microstructure_market(record.view.market.clone());
        }
        let now = UtcTimestamp::now();
        let max_book_age = i64::from(
            record
                .view
                .risk
                .max_orderbook_age_seconds
                .unwrap_or(15)
                .max(1),
        );
        let Some((best_bid, mark_observed_at, price_source)) =
            self.resolve_intrabar_mark_price(&record.view.market, now, max_book_age)
        else {
            return Ok(false);
        };
        let (actual_qty, base_protection, episode_opened_at, sellable_qty, account_observed_at) =
            if is_running {
                let read = match self
                    .read_account_position(&record.view.session_id, best_bid, now)
                    .await
                {
                    Ok(pos)
                        if validate_account_position_freshness(
                            &pos,
                            now,
                            record.view.risk.max_balance_age_seconds,
                        )
                        .is_ok() =>
                    {
                        Ok(pos)
                    }
                    Ok(_) | Err(LabError::BlockedEvidence(_)) => {
                        match self
                            .refresh_account(record.view.mode, &record.account_identity)
                            .await
                        {
                            Err(error @ LabError::Cancelled(_)) => return Err(error),
                            _ => {
                                self.read_account_position(
                                    &record.view.session_id,
                                    best_bid,
                                    UtcTimestamp::now(),
                                )
                                .await
                            }
                        }
                    }
                    Err(error) => Err(error),
                };
                let Ok(position) = read else {
                    return Ok(false);
                };
                let Some(protection) = position.protection else {
                    return Ok(false);
                };
                (
                    position.actual_qty,
                    protection,
                    position.episode_opened_at,
                    record
                        .view
                        .releasable_quantity
                        .unwrap_or(position.actual_qty),
                    position.account_observed_at,
                )
            } else {
                let Ok(facts) = self.protective_stop_facts(record, best_bid).await else {
                    return Ok(false);
                };
                (
                    facts.session_quantity,
                    facts.protection,
                    facts.episode_opened_at,
                    facts.sellable_quantity,
                    facts.account_observed_at,
                )
            };
        if actual_qty.get() <= Decimal::ZERO
            || sellable_qty.get() <= Decimal::ZERO
            || episode_opened_at.is_none_or(|opened| opened > now)
        {
            return Ok(false);
        }
        let mut checkpoint = restore_checkpoint(record)?;
        verify_checkpoint_cursor(&checkpoint, &record.view)?;
        let ratcheted = backcraft_engine::engine::protection::compute_ratcheted_position_protection(
            actual_qty,
            base_protection.average_fill_price,
            base_protection.strategy_reference_price,
            checkpoint.episode_peak_price,
            Some(best_bid),
            record.view.risk.hard_stop_loss_bps,
            record.view.risk.trailing_stop_bps,
            record.view.risk.breakeven_trigger_bps,
            record.view.risk.breakeven_offset_bps,
            base_protection.estimated_liquidation_price,
        );
        if !ratcheted.state.protection_active {
            return Ok(false);
        }
        let breached = backcraft_engine::engine::protection::evaluate_protection_breached(
            &ratcheted.state,
            best_bid,
            best_bid,
        );
        if !breached {
            if ratcheted.updated_peak != checkpoint.episode_peak_price {
                checkpoint.episode_peak_price = ratcheted.updated_peak;
                let checkpoint_json = serde_json::to_string(&checkpoint)?;
                let session_id = record.view.session_id.clone();
                let saved_json = checkpoint_json.clone();
                self.inner
                    .database
                    .call("automation_update_checkpoint_peak", move |store| {
                        store.automation_update_checkpoint_json(&session_id, &saved_json, now)
                    })
                    .await?;
                record.checkpoint_json = checkpoint_json;
            }
            return Ok(false);
        }
        // Breached intrabar: clear peak & arm cooldown without modifying
        // `last_observation`, `evaluator`, or `last_finalized_candle_at_utc`.
        checkpoint.episode_peak_price = None;
        checkpoint.reentry_cooldown =
            backcraft_engine::engine::protection::ReentryCooldown::after_hard_stop(
                record.view.risk.reentry_cooldown_bars,
            );
        let trigger_kind = ratcheted
            .active_trigger_kind
            .unwrap_or(backcraft_engine::engine::protection::RatchetedProtectionKind::HardStopLoss);
        let mut reasons = vec!["HARD_STOP_LOSS_BREACHED".to_owned()];
        if trigger_kind.reason_code() != "HARD_STOP_LOSS_BREACHED" {
            reasons.push(trigger_kind.reason_code().to_owned());
        }
        let mut evaluation_json = serde_json::json!({
            "constrained_target_weight": Weight::new(Decimal::ZERO)?,
            "reasons": reasons,
            "hard_stop_loss_breached": {
                "reason": trigger_kind.reason_code(),
                "trigger_kind": trigger_kind.reason_code(),
                "strategy_reference_price": ratcheted.state.strategy_reference_price,
                "stop_loss_trigger_price": ratcheted.state.stop_loss_trigger_price,
                "episode_peak_price": ratcheted.updated_peak,
                "intrabar_best_bid": best_bid,
            },
            backcraft_storage::storage::INTRABAR_PROTECTION_MARKER: {
                "trigger_kind": trigger_kind.reason_code(),
                "price_source": price_source,
                "best_bid_price_krw": best_bid,
                "stop_trigger_price_krw": ratcheted.state.stop_loss_trigger_price,
                "episode_peak_price_krw": ratcheted.updated_peak,
                "orderbook_observed_at_utc": mark_observed_at,
                "breakeven_armed": ratcheted.breakeven_armed,
            },
        });
        if !is_running {
            let disposition = if record.view.state == AutomationSessionState::Paused {
                "SESSION_PAUSED"
            } else {
                ACCOUNT_FLOW_FENCE_REASON
            };
            evaluation_json["recovery_disposition"] = serde_json::json!(disposition);
            evaluation_json[backcraft_storage::storage::PROTECTIVE_EXIT_MARKER] = serde_json::json!({
                "evaluated": true,
                "breached": true,
                "intrabar": true,
                "fence_reason": disposition,
                "stop_loss_trigger_price": ratcheted.state.stop_loss_trigger_price,
                "trigger_kind": trigger_kind.reason_code(),
                "best_bid": best_bid,
                "session_quantity": actual_qty,
                "sellable_quantity": sellable_qty,
                "account_observed_at_utc": account_observed_at,
            });
        }
        let checkpoint_json = serde_json::to_string(&checkpoint)?;
        let session_id = record.view.session_id.clone();
        let recorded_at = UtcTimestamp::now();
        let intent_id = self
            .inner
            .database
            .call("automation_record_intrabar_decision", move |store| {
                let rejection = send_generation_rejection(decision_guard.as_ref());
                store.automation_record_intrabar_decision(
                    &session_id,
                    best_bid,
                    &checkpoint_json,
                    "SELL",
                    evaluation_json,
                    recorded_at,
                    rejection,
                )
            })
            .await?;
        if let Some(ref intent) = intent_id {
            tracing::warn!(
                target: crate::log_target::AUTOMATION_SERVICE,
                event = "automation_intrabar_protection_breached",
                session_id = %record.view.session_id,
                market = %record.view.market,
                intent_id = %intent,
                trigger_kind = trigger_kind.reason_code(),
                best_bid = %best_bid.get(),
                stop_trigger = ?ratcheted.state.stop_loss_trigger_price.map(backcraft_contracts::PriceKrw::get),
                "intrabar realtime protection breached; protective SELL queued before bar close"
            );
        }
        Ok(intent_id.is_some())
    }

    /// The protective facts for judging the stop. Under the flow fence no
    /// periodic read is taken, so the latest read can lag the ledger: an own
    /// fill traded after it (`BLOCKED_EVIDENCE`) or a read short by an own
    /// fill (`CONFLICT`). Either takes exactly one ordinary account read, the
    /// one admission takes, and the facts are read once more. What still
    /// fails then, a true coin shortfall included, fails closed as a HOLD.
    async fn protective_stop_facts(
        &self,
        record: &AutomationRuntimeRecord,
        close: crate::contracts::PriceKrw,
    ) -> Result<backcraft_storage::storage::AutomationProtectiveExitFacts, LabError> {
        let facts = self
            .read_protective_exit_facts(&record.view.session_id, close)
            .await;
        if !matches!(
            facts,
            Err(LabError::BlockedEvidence(_) | LabError::Conflict(_))
        ) {
            return facts;
        }
        match self
            .refresh_account(record.view.mode, &record.account_identity)
            .await
        {
            Err(error @ LabError::Cancelled(_)) => Err(error),
            _ => {
                self.read_protective_exit_facts(&record.view.session_id, close)
                    .await
            }
        }
    }

    async fn automation_cursor_gap(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
    ) -> Result<AutomationCursorGap, LabError> {
        let session_id = record.view.session_id.clone();
        let candle = observation.clone();
        self.inner
            .database
            .call("automation_cursor_gap_evidence", move |store| {
                store.automation_cursor_gap(&session_id, &candle, UtcTimestamp::now())
            })
            .await
    }

    async fn fail_closed_candle_gap(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        page_exceeded: bool,
    ) -> Result<AutomationCursorGap, LabError> {
        let session_id = record.view.session_id.clone();
        let candle = observation.clone();
        self.inner
            .database
            .call("automation_candle_gap_recovery", move |store| {
                store.automation_fail_closed_candle_gap_after_page(
                    &session_id,
                    &candle,
                    UtcTimestamp::now(),
                    page_exceeded,
                )
            })
            .await
    }

    async fn record_absence_confirmation_wait(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
    ) -> Result<bool, LabError> {
        let session_id = record.view.session_id.clone();
        let candle = observation.clone();
        self.inner
            .database
            .call("automation_absence_confirmation_wait", move |store| {
                store.automation_record_absence_confirmation_wait(
                    &session_id,
                    &candle,
                    UtcTimestamp::now(),
                )
            })
            .await
    }

    /// Fail a RUNNING session closed when an absence proof it already stepped
    /// across no longer stands; storage rejects reserved entries first and
    /// defers recovery while a reserved exit is still to be sent.
    pub(super) async fn fail_closed_withdrawn_absence_proofs(
        &self,
        record: &mut AutomationRuntimeRecord,
    ) -> Result<AutomationProofRecheck, LabError> {
        let session_id = record.view.session_id.clone();
        let outcome = self
            .inner
            .database
            .call("automation_absence_proof_recheck", move |store| {
                store.automation_fail_closed_withdrawn_absence_proofs(
                    &session_id,
                    UtcTimestamp::now(),
                )
            })
            .await?;
        let (reason, outcome_label) = match outcome {
            AutomationProofRecheck::Standing => return Ok(outcome),
            AutomationProofRecheck::ExitsInFlight(reason) => {
                (reason, "RESERVED_EXIT_SENT_BEFORE_RECOVERY")
            }
            AutomationProofRecheck::Recovered(reason) => (reason, "SESSION_ENTERED_RECOVERY"),
        };
        tracing::warn!(
            target: crate::log_target::AUTOMATION_SERVICE,
            event = "automation_provider_absence_proof_withdrawn",
            session_id = %record.view.session_id,
            reason,
            outcome = outcome_label
        );
        *record = self
            .load_runtime_record(&record.view.session_id, UtcTimestamp::now())
            .await?;
        Ok(outcome)
    }

    async fn persist_warmup_candle(
        &self,
        record: &AutomationRuntimeRecord,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        restart_replay: bool,
    ) -> Result<(), LabError> {
        let preparation = Self::preparation_fact(
            record,
            observation,
            checkpoint,
            crate::contracts::DecisionPreparationStatus::PolicyWarmup,
        )?;
        if restart_replay {
            let evaluation = serde_json::json!({
                "phase": "POLICY_WARMUP",
                "decision_time": observation.candle.close_time_utc,
                "completed_bars_seen": checkpoint.evaluator.completed_bars_seen(),
                "preparation": preparation,
            });
            let id = decision_intent_id(&record.view.session_id, observation);
            return self
                .record_decision(
                    &record.view.session_id,
                    observation,
                    checkpoint,
                    &id,
                    "HOLD",
                    &evaluation,
                    UtcTimestamp::now(),
                    true,
                    None,
                )
                .await;
        }
        let session_id = record.view.session_id.clone();
        let observation = observation.clone();
        let close_time = observation.candle.close_time_utc;
        let checkpoint_json = serde_json::to_string(checkpoint)?;
        let received = UtcTimestamp::now();
        let result = self
            .inner
            .database
            .call("automation_record_warmup_candle", move |store| {
                store.automation_record_candle_with_preparation(
                    &session_id,
                    &observation,
                    &checkpoint_json,
                    received,
                    Some(&preparation),
                )
            })
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let session_id = record.view.session_id.clone();
                let live_execution_policy = self.live_execution_policy();
                let restored = self
                    .inner
                    .database
                    .call("automation_warmup_cursor_readback", move |store| {
                        store.automation_runtime_record_with_policy(
                            &session_id,
                            UtcTimestamp::now(),
                            live_execution_policy,
                        )
                    })
                    .await?;
                if restored.view.last_finalized_candle_at == Some(close_time) {
                    Ok(())
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "these exact source, evaluator and recovery facts form one atomic store decision"
    )]
    async fn record_decision(
        &self,
        session_id: &crate::contracts::AutomationSessionId,
        observation: &CandleObservation,
        checkpoint: &AutomationCheckpoint,
        intent_id: &AutomationIntentId,
        action: &str,
        evaluation_json: &Value,
        received_at: UtcTimestamp,
        restart_replay: bool,
        decision_guard: Option<(
            backcraft_upbit::upbit::live_order_control::LiveOrderSendGate,
            u64,
        )>,
    ) -> Result<(), LabError> {
        let replay_guard = decision_guard.clone();
        let session = session_id.clone();
        let candle = observation.clone();
        let checkpoint_json = serde_json::to_string(checkpoint)?;
        let intent = intent_id.clone();
        let action_value = action.to_owned();
        let retry_action = action_value.clone();
        let evaluation = evaluation_json.clone();
        let result = self
            .inner
            .database
            .call("automation_record_decision", move |store| {
                let rejection = send_generation_rejection(decision_guard.as_ref());
                store.automation_record_decision_with_rejection(
                    &session,
                    &candle,
                    &checkpoint_json,
                    &intent,
                    &action_value,
                    &evaluation,
                    received_at,
                    rejection,
                )
            })
            .await;
        match result {
            Ok(_) => Ok(()),
            Err(error @ LabError::OutcomeUnknown(_)) => {
                // The operation is a single immutable (session, observation)
                // transaction; exact replay is a durable no-op if it landed.
                let session = session_id.clone();
                let candle = observation.clone();
                let checkpoint_json = serde_json::to_string(checkpoint)?;
                let intent = intent_id.clone();
                let action = retry_action;
                let evaluation = evaluation_json.clone();
                let replay = self
                    .inner
                    .database
                    .call("automation_record_decision_readback", move |store| {
                        let rejection = send_generation_rejection(replay_guard.as_ref());
                        store.automation_record_decision_with_rejection(
                            &session,
                            &candle,
                            &checkpoint_json,
                            &intent,
                            &action,
                            &evaluation,
                            UtcTimestamp::now(),
                            rejection,
                        )
                    })
                    .await;
                match replay {
                    Ok(_) => Ok(()),
                    Err(replay_error) => {
                        let session = session_id.clone();
                        let live_execution_policy = self.live_execution_policy();
                        let current = self
                            .inner
                            .database
                            .call("automation_decision_cursor_readback", move |store| {
                                store.automation_runtime_record_with_policy(
                                    &session,
                                    UtcTimestamp::now(),
                                    live_execution_policy,
                                )
                            })
                            .await;
                        if current.is_ok_and(|record| {
                            record.view.last_finalized_candle_at
                                == Some(observation.candle.close_time_utc)
                        }) {
                            Ok(())
                        } else if restart_replay {
                            Err(replay_error)
                        } else {
                            Err(error)
                        }
                    }
                }
            }
            Err(error) => Err(error),
        }
    }

    pub(super) async fn hold_automation_source_gap(
        &self,
        record: &AutomationRuntimeRecord,
        error: &LabError,
    ) -> Result<(), LabError> {
        let id = record.view.session_id.clone();
        let expected = record.view.sequence;
        let reason = format!("SOURCE_COVERAGE_GAP: {error}")
            .chars()
            .take(1024)
            .collect::<String>();
        let now = UtcTimestamp::now();
        self.inner
            .database
            .call("automation_hold_source_gap", move |store| {
                store.automation_hold_source_gap(&id, expected, &reason, now)
            })
            .await
    }

    async fn poll_observations(
        &self,
        market: &crate::contracts::MarketId,
        interval: CandleInterval,
        count: u32,
    ) -> Result<Vec<CandleObservation>, LabError> {
        let count = crate::contracts::ProbeCount::try_from(count)?;
        if let Some(feed) = &self.inner.public_market_feed {
            let (_, observations) = feed
                .read_or_bootstrap_observations(market, interval, count)
                .await?;
            feed.ensure_ready(market, interval)?;
            return Ok(observations);
        }
        let (_, observations) = crate::ingest::poll_paper_observations(
            &self.inner.upbit,
            market,
            interval,
            count,
            &self.inner.database,
        )
        .await?;
        Ok(observations)
    }

    pub(super) async fn load_cross_interval_bars(
        &self,
        plan: Vec<(crate::contracts::MarketId, CandleInterval, u32)>,
    ) -> Result<
        BTreeMap<(crate::contracts::MarketId, CandleInterval), Vec<CandleObservation>>,
        LabError,
    > {
        let mut batches = BTreeMap::new();
        for (source_market, interval, count) in plan {
            let batch = self
                .poll_observations(&source_market, interval, count)
                .await?;
            batches.insert((source_market, interval), batch);
        }
        Ok(batches)
    }
}

/// The intent a decision on `observation` records: one per session and source candle.
fn decision_intent_id(
    session_id: &AutomationSessionId,
    observation: &CandleObservation,
) -> AutomationIntentId {
    AutomationIntentId::from_seed(&format!(
        "{}:{}",
        session_id.as_str(),
        observation.id.as_str()
    ))
}

/// The decision's recorded rejection when LIVE order sending was switched
/// off, or switched again, since the pass captured `guard`.
fn send_generation_rejection(
    guard: Option<&(
        backcraft_upbit::upbit::live_order_control::LiveOrderSendGate,
        u64,
    )>,
) -> Option<&'static str> {
    guard
        .filter(|(gate, generation)| !gate.is_enabled() || gate.generation() != *generation)
        .map(|_| "LIVE_ORDER_SEND_GENERATION_CHANGED")
}

/// Bars each policy source must read now. `DATA_GAP` when one needs more
/// than a bounded feed page: no later pass can close that.
pub(super) fn cross_source_fetch_plan(
    checkpoint: &AutomationCheckpoint,
    now: UtcTimestamp,
) -> Result<Vec<(crate::contracts::MarketId, CandleInterval, u32)>, LabError> {
    let requirements = checkpoint.evaluator.cross_source_requirements();
    let cursors = checkpoint.evaluator.cross_last_close();
    let indicators = checkpoint.evaluator.cross_source_indicators();
    let mut plan = Vec::new();
    for (source_market, interval, warmup) in requirements {
        let mut oldest = None;
        let mut missing_cursor = false;
        for (id, candidate_market, candidate_interval, _) in &indicators {
            if *candidate_market != source_market || *candidate_interval != interval {
                continue;
            }
            match cursors.get(id) {
                Some(close) => {
                    oldest = Some(oldest.map_or(*close, |prior: UtcTimestamp| prior.min(*close)));
                }
                None => missing_cursor = true,
            }
        }
        let count = if missing_cursor || oldest.is_none() {
            warmup.max(1)
        } else {
            let age = now.0.signed_duration_since(oldest.unwrap_or(now).0);
            if age < chrono::Duration::zero() {
                return Err(LabError::DataCorrupt(
                    "policy source cursor is later than the runtime clock".into(),
                ));
            }
            let seconds = interval.duration().num_seconds();
            let elapsed = age.num_seconds().div_euclid(seconds);
            if elapsed <= 0 {
                continue;
            }
            usize::try_from(elapsed).map_err(|_| {
                LabError::DataGap("policy source catch-up exceeds platform bounds".into())
            })?
        };
        let count = u32::try_from(count).map_err(|_| {
            LabError::InsufficientWarmup("policy source warmup exceeds supported history".into())
        })?;
        if count > AUTOMATION_MAX_CANDLES {
            return Err(LabError::DataGap(format!(
                "policy source {} {interval:?} needs {count} bars; bounded feed history is {AUTOMATION_MAX_CANDLES}",
                source_market.code()
            )));
        }
        plan.push((source_market, interval, count));
    }
    Ok(plan)
}

pub(super) fn evaluation_to_value(
    evaluation: &StrategyEvaluation,
    actual_weight: Option<Weight>,
) -> Value {
    let mut value = serde_json::json!({
        "decision_time_utc": evaluation.decision_time,
        "state_before": evaluation.state_before,
        "state_after": evaluation.state_after,
        "raw_target_weight": evaluation.raw_target_weight,
        "constrained_target_weight": evaluation.constrained_target_weight,
        "reasons": evaluation.reasons,
        "indicators": evaluation.indicators,
        "policy_ref": evaluation.policy_ref,
        "policy_trace": evaluation.policy_trace,
    });
    if let Some(weight) = actual_weight {
        value["actual_weight_at_decision"] = serde_json::json!(weight);
    }
    value
}

/// What a hard stop judged under the account-flow fence decided on one bar.
enum ProtectiveStop {
    /// Breached: the evaluation of the protective SELL decision.
    Exit(Value),
    /// Saved as the fenced HOLD, with what was judged or why nothing was.
    Hold(Value),
}

pub(super) fn apply_protection_breach(
    evaluation: &mut StrategyEvaluation,
    checkpoint: &mut AutomationCheckpoint,
) -> Result<(), LabError> {
    evaluation.constrained_target_weight = Weight::new(Decimal::ZERO)?;
    evaluation.state_after = crate::contracts::PositionState::Cash;
    checkpoint.episode_opened_at = None;
    checkpoint.held_decision_bars = 0;
    checkpoint.episode_peak_price = None;
    Ok(())
}

fn record_protection_breach_in_evaluation_json(
    evaluation_json: &mut Value,
    protection: &crate::contracts::PositionProtectionState,
    candle: &crate::contracts::CandleRecord,
) {
    if let Some(reasons) = evaluation_json
        .get_mut("reasons")
        .and_then(Value::as_array_mut)
    {
        let code = Value::String("HARD_STOP_LOSS_BREACHED".into());
        if !reasons.contains(&code) {
            reasons.push(code);
        }
    } else {
        evaluation_json["reasons"] = serde_json::json!(["HARD_STOP_LOSS_BREACHED"]);
    }
    evaluation_json["hard_stop_loss_breached"] = serde_json::json!({
        "reason": "HARD_STOP_LOSS_BREACHED",
        "strategy_reference_price": protection.strategy_reference_price,
        "stop_loss_trigger_price": protection.stop_loss_trigger_price,
        "candle_low": candle.low,
        "candle_close": candle.close,
    });
}

pub(super) fn restore_checkpoint(
    record: &AutomationRuntimeRecord,
) -> Result<AutomationCheckpoint, LabError> {
    if record.checkpoint_json.trim().is_empty() || record.checkpoint_json.trim() == "{}" {
        return AutomationCheckpoint::compile(
            &record.frozen_policy,
            record.view.market.clone(),
            record.view.decision_interval,
        );
    }
    serde_json::from_str(&record.checkpoint_json).map_err(|error| {
        LabError::DataCorrupt(format!(
            "automation evaluator checkpoint is invalid: {error}"
        ))
    })
}

fn verify_checkpoint_cursor(
    checkpoint: &AutomationCheckpoint,
    view: &crate::contracts::AutomationSessionView,
) -> Result<(), LabError> {
    match (
        view.last_finalized_candle_at,
        checkpoint.last_observation.as_ref(),
    ) {
        (None, None) => {
            if checkpoint.evaluator.completed_bars_seen() != 0 {
                return Err(LabError::DataCorrupt(
                    "automation evaluator advanced without a durable candle cursor".into(),
                ));
            }
        }
        (Some(close), Some(observation)) if observation.candle.close_time_utc == close => {}
        (Some(_), _) | (None, Some(_)) => {
            return Err(LabError::DataCorrupt(
                "automation evaluator checkpoint differs from the durable candle cursor".into(),
            ));
        }
    }
    Ok(())
}

/// Bars one decision pass requests from the bounded public feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DecisionFetch {
    pub(super) count: u32,
    /// More slots fell due since the cursor than one page holds, so `count`
    /// was clamped to [`AUTOMATION_MAX_CANDLES`].
    backlog_exceeds_page: bool,
}

fn decision_fetch_count(
    record: &AutomationRuntimeRecord,
    checkpoint: &AutomationCheckpoint,
    now: UtcTimestamp,
) -> Result<DecisionFetch, LabError> {
    if let Some(last) = record.view.last_finalized_candle_at {
        return catch_up_fetch(last, record.view.decision_interval, now);
    }
    let required = checkpoint.evaluator.decision_warmup_bars();
    if required > usize::try_from(AUTOMATION_MAX_CANDLES).unwrap_or(usize::MAX) {
        return Err(LabError::InsufficientWarmup(
            "frozen policy warmup exceeds the bounded public feed window".into(),
        ));
    }
    let requested = required.saturating_add(1).max(1);
    let count =
        u32::try_from(requested.min(usize::try_from(AUTOMATION_MAX_CANDLES).unwrap_or(usize::MAX)))
            .map_err(|_| {
                LabError::InsufficientWarmup("automation warmup count is unsupported".into())
            })?;
    Ok(DecisionFetch {
        count,
        backlog_exceeds_page: false,
    })
}

/// Bars due after the durable cursor `last`, clamped to one page.
pub(super) fn catch_up_fetch(
    last: UtcTimestamp,
    interval: CandleInterval,
    now: UtcTimestamp,
) -> Result<DecisionFetch, LabError> {
    let period = interval.duration().num_seconds();
    if period <= 0 {
        return Err(LabError::InvalidConfig(
            "automation decision interval has no positive duration".into(),
        ));
    }
    let age = now.0.signed_duration_since(last.0);
    if age < chrono::Duration::zero() {
        return Err(LabError::DataCorrupt(
            "automation candle cursor is in the future".into(),
        ));
    }
    let due = age.num_seconds().div_euclid(period).max(0);
    // Elapsed slots can exceed the bounded page when the provider confirmed
    // a long absence (exchange maintenance). The newest bounded page is
    // read; a first candidate it cannot connect to the cursor through
    // verified absence evidence still fails closed.
    let count = u32::try_from(due.min(i64::from(AUTOMATION_MAX_CANDLES)))
        .map_err(|_| LabError::DataGap("automation catch-up count is out of range".into()))?;
    Ok(DecisionFetch {
        count,
        backlog_exceeds_page: due > i64::from(AUTOMATION_MAX_CANDLES),
    })
}

/// Whether a reservation carried over unsent has to be released: once the feed
/// is older than the send claim accepts. That age may be up to a day, and the
/// candle cursor stands still while an entry waits, so an entry also goes one
/// catch-up batch before the backlog outgrows a feed page, in bars of the
/// finest interval the policy reads. While an exit waits the candles are
/// saved, so its age grows only when the feed itself is down; a released stop
/// might then never be decided again, so the bar bound does not apply to it.
pub(super) fn reservation_outlived_feed(
    record: &AutomationRuntimeRecord,
    side: AutomationSide,
    now: UtcTimestamp,
) -> bool {
    let Some(last) = record.view.last_finalized_candle_at else {
        return false;
    };
    let age = now.0.signed_duration_since(last.0).num_seconds();
    if age > i64::from(record.view.risk.max_feed_age_seconds) {
        return true;
    }
    let finest = record
        .frozen_policy
        .definition
        .declared_source_intervals()
        .into_iter()
        .fold(record.view.decision_interval, CandleInterval::min);
    let bars = age.div_euclid(finest.duration().num_seconds());
    side == AutomationSide::Bid
        && usize::try_from(bars)
            .is_ok_and(|bars| bars >= AUTOMATION_MAX_CANDLES as usize - AUTOMATION_CATCHUP_LIMIT)
}

/// Whether an unexplained gap before this page's first candidate is the
/// clamped backlog: more slots were due than one page holds, and the full
/// page holds only candles after the cursor. A short backlog never is.
pub(super) fn backlog_page_misses_cursor(
    cursor: Option<UtcTimestamp>,
    fetch: DecisionFetch,
    observations: &[CandleObservation],
) -> bool {
    fetch.backlog_exceeds_page
        && cursor.is_some_and(|cursor| {
            u32::try_from(observations.len()).is_ok_and(|len| len >= fetch.count)
                && observations
                    .iter()
                    .all(|observation| observation.candle.close_time_utc > cursor)
        })
}

pub(super) fn feed_causal_sources(
    checkpoint: &mut AutomationCheckpoint,
    sources: &BTreeMap<(crate::contracts::MarketId, CandleInterval), Vec<CandleObservation>>,
    decision_close: UtcTimestamp,
) -> Result<(), LabError> {
    let indicators = checkpoint.evaluator.cross_source_indicators();
    let prior_closes = checkpoint.evaluator.cross_last_close();
    for (indicator_id, source_market, interval, _) in indicators {
        let bars = sources
            .get(&(source_market, interval))
            .map_or(&[][..], Vec::as_slice);
        let mut last_fed = prior_closes.get(&indicator_id).copied();
        for bar in bars {
            if !bar.candle.completed || bar.candle.close_time_utc > decision_close {
                continue;
            }
            if last_fed.is_some_and(|previous| bar.candle.close_time_utc <= previous) {
                continue;
            }
            if last_fed.is_some_and(|previous| bar.candle.open_time_utc != previous) {
                return Err(LabError::DataGap(format!(
                    "policy source {indicator_id} has a gap before {}",
                    bar.candle.close_time_utc
                )));
            }
            checkpoint.evaluator.observe_source(&indicator_id, bar)?;
            last_fed = Some(bar.candle.close_time_utc);
        }
        if let Some(last) = last_fed {
            let expected =
                backcraft_engine::scheduling::latest_completed_boundary(decision_close, interval)?;
            if last > expected {
                return Err(LabError::DataCorrupt(format!(
                    "policy source {indicator_id} is ahead of the decision's completed boundary"
                )));
            }
            if last < expected {
                return Err(LabError::BlockedEvidence(format!(
                    "AWAITING_POLICY_SOURCE_BOUNDARY: {indicator_id} {interval:?} requires {expected}; last observed {last}"
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn advance_position_checkpoint(
    checkpoint: &mut AutomationCheckpoint,
    position: &AutomationAccountPosition,
    decision_time: UtcTimestamp,
    interval: CandleInterval,
) -> Result<backcraft_engine::strategy::PositionView, LabError> {
    if position.actual_qty.get() == Decimal::ZERO {
        checkpoint.episode_opened_at = None;
        checkpoint.held_decision_bars = 0;
        checkpoint.episode_peak_price = None;
        return Ok(backcraft_engine::strategy::PositionView {
            actual_qty: position.actual_qty,
            actual_weight: position.actual_weight,
            episode_opened_at: None,
            held_decision_bars: None,
            execution: position.execution,
            accounting: position.accounting,
            market: None,
        });
    }
    let opened = position.episode_opened_at.ok_or_else(|| {
        LabError::Conflict("filled account position has no durable fill episode".into())
    })?;
    if opened > decision_time {
        return Err(LabError::Conflict(
            "current account position opened after the causal decision candle".into(),
        ));
    }
    let held = if checkpoint.episode_opened_at == Some(opened) {
        checkpoint
            .held_decision_bars
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("held decision bar count overflow".into()))?
    } else {
        let elapsed = decision_time
            .0
            .signed_duration_since(opened.0)
            .num_seconds();
        let seconds = interval.duration().num_seconds();
        let bars = if elapsed == 0 {
            0
        } else {
            elapsed
                .checked_sub(1)
                .and_then(|elapsed| elapsed.checked_div(seconds))
                .and_then(|bars| bars.checked_add(1))
                .ok_or_else(|| LabError::ResourceLimit("held decision bar count overflow".into()))?
        };
        u64::try_from(bars)
            .map_err(|_| LabError::ResourceLimit("held decision bars exceed u64".into()))?
    };
    checkpoint.episode_opened_at = Some(opened);
    checkpoint.held_decision_bars = held;
    Ok(backcraft_engine::strategy::PositionView {
        actual_qty: position.actual_qty,
        actual_weight: position.actual_weight,
        episode_opened_at: Some(opened),
        held_decision_bars: Some(held),
        execution: position.execution,
        accounting: position.accounting,
        market: None,
    })
}

pub(super) fn action_for_target(target: Weight, actual: Weight) -> &'static str {
    match target.get().cmp(&actual.get()) {
        std::cmp::Ordering::Greater => "BUY",
        std::cmp::Ordering::Less => "SELL",
        std::cmp::Ordering::Equal => "HOLD",
    }
}

fn first_close_after(
    started_at: UtcTimestamp,
    interval: CandleInterval,
) -> Result<UtcTimestamp, LabError> {
    let seconds = interval.duration().num_seconds();
    if seconds <= 0 {
        return Err(LabError::InvalidConfig(
            "automation interval duration must be positive".into(),
        ));
    }
    let timestamp = started_at.0.timestamp();
    let boundary = timestamp
        .div_euclid(seconds)
        .checked_add(1)
        .and_then(|bucket| bucket.checked_mul(seconds))
        .ok_or_else(|| LabError::ResourceLimit("automation start boundary overflow".into()))?;
    let datetime = chrono::DateTime::from_timestamp(boundary, 0)
        .ok_or_else(|| LabError::InvalidConfig("automation boundary is out of range".into()))?;
    Ok(UtcTimestamp(datetime.with_timezone(&chrono::Utc)))
}

#[cfg(test)]
mod breach_tests {
    use super::{
        AutomationAccountPosition, AutomationCheckpoint, StrategyEvaluation,
        advance_position_checkpoint, apply_protection_breach, evaluation_to_value,
        record_protection_breach_in_evaluation_json,
    };
    use crate::contracts::{
        AssetQuantity, AutomationDecisionRecord, AutomationIntentId, AutomationReviewAction,
        AutomationSessionId, CandleInterval, CandleObservation, CandleRecord, ContentHash,
        IndicatorSnapshot, LabError, MarketId, ObservationId, PolicyId, PolicyRevisionId,
        PolicyRevisionRef, PositionState, PriceKrw, QuoteAmount, ReasonCode,
        RecordedDecisionAction, UtcTimestamp, Weight, observation_digest,
    };
    use rust_decimal::Decimal;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one unit test verifies breach JSON recording, explanation projection, and next-bar checkpoint recovery"
    )]
    fn protection_breach_records_reason_compatible_with_explanation_and_resets_checkpoint()
    -> Result<(), LabError> {
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let mut definition =
            backcraft_engine::engine::test_support::always_long_policy("breach-policy").definition;
        definition.name = "breach-test".into();
        let policy_ref = PolicyRevisionRef {
            policy_id: PolicyId::new("breach-policy")?,
            revision_id: PolicyRevisionId::new("breach-rev")?,
            definition_digest: ContentHash::of_value(&definition)?,
        };
        let frozen = crate::contracts::FrozenPolicyRevision {
            reference: policy_ref.clone(),
            revision_number: 1,
            parent_revision_id: None,
            family: crate::contracts::StrategyKind::Other,
            origin: crate::contracts::PolicyOrigin::User,
            definition,
        };
        let mut checkpoint =
            AutomationCheckpoint::compile(&frozen, market.clone(), CandleInterval::M1)?;
        let opened_at = UtcTimestamp::parse_rfc3339("2026-01-01T00:00:30Z")?;
        let bar1_open = UtcTimestamp::parse_rfc3339("2026-01-01T00:00:00Z")?;
        let bar1_close = UtcTimestamp::parse_rfc3339("2026-01-01T00:01:00Z")?;
        let bar2_close = UtcTimestamp::parse_rfc3339("2026-01-01T00:02:00Z")?;

        let entry_price = PriceKrw::new(Decimal::from(100_000))?;
        let protection = backcraft_engine::engine::protection::compute_position_protection(
            AssetQuantity::new(Decimal::ONE)?,
            Some(entry_price),
            Some(entry_price),
            Some(300),
            None,
        );
        let position = AutomationAccountPosition {
            actual_qty: AssetQuantity::new(Decimal::ONE)?,
            actual_weight: Weight::new(Decimal::ONE)?,
            equity_krw: Some(QuoteAmount::new(Decimal::from(100_000))?),
            unreserved_krw: QuoteAmount::new(Decimal::ZERO)?,
            episode_opened_at: Some(opened_at),
            account_observed_at: bar1_close,
            execution: None,
            accounting: None,
            protection: Some(protection),
        };
        let _pos_view = advance_position_checkpoint(
            &mut checkpoint,
            &position,
            bar1_close,
            CandleInterval::M1,
        )?;
        assert_eq!(checkpoint.episode_opened_at, Some(opened_at));
        assert_eq!(checkpoint.held_decision_bars, 1);

        let candle = CandleRecord {
            market: market.code(),
            interval: CandleInterval::M1,
            open_time_utc: bar1_open,
            close_time_utc: bar1_close,
            open: entry_price,
            high: entry_price,
            low: PriceKrw::new(Decimal::from(96_000))?,
            close: PriceKrw::new(Decimal::from(98_000))?,
            volume: AssetQuantity::new(Decimal::ONE)?,
            quote_turnover: QuoteAmount::new(Decimal::from(98_000))?,
            completed: true,
        };
        assert!(
            backcraft_engine::engine::protection::evaluate_protection_breached(
                &protection,
                candle.low,
                candle.close,
            )
        );
        let mut evaluation = StrategyEvaluation {
            decision_time: bar1_close,
            state_before: PositionState::Long,
            state_after: PositionState::Long,
            raw_target_weight: Weight::new(Decimal::ONE)?,
            constrained_target_weight: Weight::new(Decimal::ONE)?,
            reasons: vec![ReasonCode::HoldState, ReasonCode::NoAction],
            indicators: IndicatorSnapshot {
                version: "test".into(),
                ema: None,
                bar_sigma: None,
                annual_vol: None,
                rsi: None,
                entry_high: None,
                exit_low: None,
                completed_bars_seen: 1,
                policy_values: Vec::new(),
            },
            policy_ref: Some(policy_ref.clone()),
            policy_trace: None,
        };
        apply_protection_breach(&mut evaluation, &mut checkpoint)?;
        assert_eq!(evaluation.constrained_target_weight.get(), Decimal::ZERO);
        assert_eq!(evaluation.state_after, PositionState::Cash);
        assert_eq!(checkpoint.episode_opened_at, None);
        assert_eq!(checkpoint.held_decision_bars, 0);

        let mut evaluation_json = evaluation_to_value(&evaluation, Some(position.actual_weight));
        record_protection_breach_in_evaluation_json(&mut evaluation_json, &protection, &candle);

        let digest = observation_digest(&candle)?;
        let observation = CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        };
        let decision = AutomationDecisionRecord {
            session_id: AutomationSessionId::new("breach-session")?,
            intent_id: AutomationIntentId::new("breach-intent")?,
            observation_id: observation.id.clone(),
            decision_time_utc: bar1_close,
            recorded_at_utc: bar1_close,
            action: AutomationReviewAction::Sell,
            state: "PENDING".into(),
            candle: observation,
            evaluation_digest: ContentHash::of_value(&evaluation_json)?,
            evaluation: evaluation_json,
        };
        let explanation =
            backcraft_reporting::reporting::decision_explanation::automation_recorded_decision(
                &policy_ref,
                &decision,
                &[],
                &[],
                &[],
            )?;
        assert_eq!(explanation.constrained_action, RecordedDecisionAction::Sell);
        assert_eq!(
            explanation.constrained_target_weight,
            Some(Weight::new(Decimal::ZERO)?)
        );
        assert!(
            explanation
                .reasons
                .iter()
                .any(|reason| reason.code == "HARD_STOP_LOSS_BREACHED")
        );

        // Next bar when still holding (e.g., exit unfilled): advance_position_checkpoint recomputes 2 held bars.
        let mut unfilled_cp = checkpoint.clone();
        let next_pos_view = advance_position_checkpoint(
            &mut unfilled_cp,
            &position,
            bar2_close,
            CandleInterval::M1,
        )?;
        assert_eq!(next_pos_view.held_decision_bars, Some(2));
        assert_eq!(unfilled_cp.held_decision_bars, 2);

        // Next bar when filled (flat cash): advance_position_checkpoint stays reset.
        let flat_position = AutomationAccountPosition {
            actual_qty: AssetQuantity::new(Decimal::ZERO)?,
            actual_weight: Weight::new(Decimal::ZERO)?,
            equity_krw: Some(QuoteAmount::new(Decimal::from(98_000))?),
            unreserved_krw: QuoteAmount::new(Decimal::ZERO)?,
            episode_opened_at: None,
            account_observed_at: bar2_close,
            execution: None,
            accounting: None,
            protection: None,
        };
        let flat_view = advance_position_checkpoint(
            &mut checkpoint,
            &flat_position,
            bar2_close,
            CandleInterval::M1,
        )?;
        assert_eq!(flat_view.held_decision_bars, None);
        assert_eq!(checkpoint.episode_opened_at, None);
        assert_eq!(checkpoint.held_decision_bars, 0);
        Ok(())
    }
}
