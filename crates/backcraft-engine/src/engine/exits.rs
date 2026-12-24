//! Engine-initiated exits: OCO protection triggered on a completed bar and the
//! artificial terminal liquidation at the end of the run.

use super::accounting::{checked_div, checked_mul};
use super::execution::{
    ExecutionDecision, PlannedFill, bps_rate, market_price, plan_market_arrival,
};
use super::protection::{ProtectionTriggerKind, ReentryCooldown, evaluate_bar_oco_protection};
use super::{
    EngineState, ExecutionMoment, PROTECTION_POLICY_VERSION, PendingExecution, STRATEGY_VERSION,
    add_millis, effective_costs,
};
use backcraft_contracts::{
    AssetQuantity, CandleObservation, LabError, OrderId, OrderRecord, OrderStatus, PriceKrw,
    QuoteAmount, ReasonCode, ResolvedPlan, Side, SignalId, SignalOutcome, SignalRecord,
    SimulatedOrderType, Weight,
};
use rust_decimal::Decimal;

impl EngineState {
    /// Evaluate OCO position protection (hard stop-loss, trailing stop,
    /// take-profit) on `completed_bar` and execute a full-quantity protective
    /// market sell when breached.
    ///
    /// # Errors
    /// Propagates market-rule, pricing, arithmetic, and capacity failures.
    #[allow(
        clippy::too_many_lines,
        reason = "OCO protection evaluation, pending cancellation, and ledger emission form one atomic phase"
    )]
    pub fn process_protection_on_bar(
        &mut self,
        pending: &mut Option<PendingExecution>,
        completed_bar: &CandleObservation,
        prior_liquidity: &CandleObservation,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        let Some(policy) = &plan.spec.protection else {
            return Ok(());
        };
        if self.account.qty() <= Decimal::ZERO
            || completed_bar.candle.open_time_utc < plan.spec.range.start()
        {
            return Ok(());
        }
        let execution_at = completed_bar.candle.close_time_utc;
        let rules = plan.spec.rules_at(execution_at)?;
        let qty = self.account.qty();
        let account_state = self.account.state()?;
        let avg_entry = PriceKrw::new(checked_div(
            account_state.price_basis.get(),
            qty,
            "protection avg entry price",
        )?)?;
        let prior_peak = self
            .active_episode
            .as_ref()
            .and_then(|episode| episode.running_peak_price)
            .unwrap_or(avg_entry)
            .max(avg_entry);

        let outcome = evaluate_bar_oco_protection(
            policy,
            avg_entry,
            prior_peak,
            completed_bar.candle.open,
            completed_bar.candle.high,
            completed_bar.candle.low,
            completed_bar.candle.close,
            rules,
        )?;
        let Some(breach) = outcome.breach else {
            if let Some(episode) = self.active_episode.as_mut() {
                episode.running_peak_price = Some(outcome.updated_peak);
            }
            return Ok(());
        };
        if !rules.tradable_at(execution_at) {
            if let Some(episode) = self.active_episode.as_mut() {
                episode.running_peak_price = Some(outcome.updated_peak);
            }
            return Ok(());
        }
        if let Some(cancelled) = pending.take() {
            self.cancel_pending(&cancelled, execution_at, ReasonCode::Cancelled)?;
        }

        let estimated_notional = checked_mul(
            qty,
            breach.execution_reference.get(),
            "protection estimated notional",
        )?;
        let (costs, provenance) =
            effective_costs(plan, execution_at, prior_liquidity, estimated_notional)?;
        let (fill_price, price_cost_attribution) =
            market_price(breach.execution_reference, Side::Sell, &costs, rules)?;
        let notional = checked_mul(qty, fill_price.get(), "protection exit notional")?;
        let fee_rate = bps_rate(costs.sell_fee_bps)?;
        let fee = checked_mul(notional, fee_rate, "protection exit fee")?;
        let fill = PlannedFill {
            side: Side::Sell,
            price: fill_price,
            qty: AssetQuantity::new(qty)?,
            notional: QuoteAmount::new(notional)?,
            fee: QuoteAmount::new(fee)?,
            fee_bps: costs.sell_fee_bps,
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            price_cost_attribution,
            reason: ReasonCode::MarketFilled,
            cost_provenance: provenance,
        };

        if breach.kind == ProtectionTriggerKind::HardStopLoss {
            self.reentry_cooldown = ReentryCooldown::after_hard_stop(policy.reentry_cooldown_bars);
        }
        let zero = Weight::new(Decimal::ZERO)?;
        let trigger_reason = breach.kind.reason_code();
        let signal_index = self.push_protection_signal(completed_bar, zero, trigger_reason)?;
        self.ensure_capacity(1)?;
        let order_context = self.next_context(execution_at)?;
        let order = OrderRecord {
            order_id: OrderId::from_seed(&format!(
                "model:{}:order:event:{}",
                self.model_id, order_context.event_seq
            )),
            context: order_context,
            parent_signal_id: self.signals[signal_index].signal_id.clone(),
            episode_id: self
                .active_episode
                .as_ref()
                .map(|episode| episode.id.clone()),
            side: Side::Sell,
            order_type: SimulatedOrderType::Market,
            requested_price: Some(breach.trigger_price),
            requested_qty: fill.qty,
            created_at: execution_at,
            effective_at: execution_at,
            expires_at: execution_at,
            rule_snapshot_id: rules.id.clone(),
            policy_version: PROTECTION_POLICY_VERSION.into(),
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            cumulative_filled_qty: AssetQuantity::new(Decimal::ZERO)?,
            status: OrderStatus::Created,
            reason: trigger_reason,
            order_origin: "SIMULATED".into(),
        };
        self.order_events.push(order.clone());
        let protection_pending = PendingExecution {
            signal_index,
            target: zero,
            request: fill.clone(),
            order,
            decision_reference: completed_bar.candle.close,
        };
        let decision = ExecutionDecision {
            fill: Some(fill),
            reason: ReasonCode::MarketFilled,
            target_met: false,
        };
        self.last_target = zero;
        self.record_execution(
            &protection_pending,
            decision,
            completed_bar,
            prior_liquidity,
            ExecutionMoment::ProtectionExit,
        )
    }

    fn push_protection_signal(
        &mut self,
        bar: &CandleObservation,
        zero: Weight,
        reason: ReasonCode,
    ) -> Result<usize, LabError> {
        self.ensure_capacity(1)?;
        let (indicators, mut policy_trace) = self
            .signals
            .last()
            .map(|signal| (signal.indicators.clone(), signal.policy_trace.clone()))
            .or_else(|| {
                self.last_strategy_decision
                    .as_ref()
                    .map(|decision| (decision.indicators.clone(), decision.policy_trace.clone()))
            })
            .ok_or_else(|| {
                LabError::AccountingInvariant(
                    "protection exit has no prior strategy decision".into(),
                )
            })?;
        if let Some(trace) = policy_trace.as_mut() {
            trace.state_before = trace.state_after.clone();
            trace.matched_rule_id = None;
            trace.condition_trace = None;
        }
        let context = self.next_context(bar.candle.close_time_utc)?;
        self.signals.push(SignalRecord {
            signal_id: SignalId::from_seed(&format!(
                "model:{}:protection-signal:bar:{}",
                self.model_id, bar.id
            )),
            context,
            strategy: self.strategy.kind(),
            strategy_version: STRATEGY_VERSION.into(),
            policy_ref: self.strategy.policy_ref().cloned(),
            policy_trace,
            decision_trace: None,
            actual_weight_at_decision: None,
            source_bar_ids: vec![bar.id.clone()],
            signal_time: bar.candle.close_time_utc,
            decision_available_at: bar.candle.close_time_utc,
            valid_until: bar.candle.close_time_utc,
            state_before: backcraft_contracts::PositionState::Long,
            state_after: backcraft_contracts::PositionState::Cash,
            raw_target_weight: zero,
            constrained_target_weight: zero,
            intended_side: Some(Side::Sell),
            reasons: vec![reason],
            indicators,
            outcome: SignalOutcome::OrderUnfilled,
        });
        Ok(self.signals.len() - 1)
    }

    pub(super) fn execute_terminal_liquidation(
        &mut self,
        bar: &CandleObservation,
        participation_cap: Weight,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        if plan.spec.latency_ms != 0 {
            return Err(LabError::InvalidConfig(
                backcraft_contracts::TERMINAL_LIQUIDATION_LATENCY_MESSAGE.into(),
            ));
        }
        let zero = Weight::new(Decimal::ZERO)?;
        let signal_index = self.push_terminal_signal(bar, zero)?;
        let expiry = add_millis(bar.candle.close_time_utc, 1)?;
        let pending = self
            .create_pending(
                signal_index,
                zero,
                bar,
                bar,
                Decimal::ZERO,
                bar.candle.close_time_utc,
                expiry,
                plan,
            )?
            .ok_or_else(|| {
                LabError::AccountingInvariant("terminal liquidation request was rejected".into())
            })?;
        if pending.request.side == Side::Buy {
            return Err(LabError::AccountingInvariant(
                "terminal liquidation produced a buy request".into(),
            ));
        }
        let terminal_at = bar.candle.close_time_utc;
        let (terminal_costs, provenance) =
            effective_costs(plan, terminal_at, bar, pending.request.notional.get())?;
        let rules = plan.spec.rules_at(terminal_at)?;
        let mut decision = plan_market_arrival(
            &self.account,
            &pending.request,
            bar.candle.close,
            &terminal_costs,
            rules,
            bar.candle.volume,
            participation_cap,
        )?;
        if let Some(fill) = decision.fill.as_mut() {
            fill.cost_provenance = provenance;
        }
        self.last_target = zero;
        self.record_execution(&pending, decision, bar, bar, ExecutionMoment::TerminalClose)
    }

    fn push_terminal_signal(
        &mut self,
        bar: &CandleObservation,
        zero: Weight,
    ) -> Result<usize, LabError> {
        self.ensure_capacity(1)?;
        let (indicators, policy_trace) = self
            .signals
            .last()
            .map(|signal| (signal.indicators.clone(), signal.policy_trace.clone()))
            .ok_or_else(|| {
                LabError::AccountingInvariant(
                    "terminal liquidation has no strategy decision".into(),
                )
            })?;
        let context = self.next_context(bar.candle.close_time_utc)?;
        self.signals.push(SignalRecord {
            signal_id: SignalId::from_seed(&format!(
                "model:{}:terminal-signal:bar:{}",
                self.model_id, bar.id
            )),
            context,
            strategy: self.strategy.kind(),
            strategy_version: STRATEGY_VERSION.into(),
            policy_ref: self.strategy.policy_ref().cloned(),
            policy_trace,
            decision_trace: None,
            actual_weight_at_decision: None,
            source_bar_ids: vec![bar.id.clone()],
            signal_time: bar.candle.close_time_utc,
            decision_available_at: bar.candle.close_time_utc,
            valid_until: bar.candle.close_time_utc,
            state_before: backcraft_contracts::PositionState::Long,
            state_after: backcraft_contracts::PositionState::Cash,
            raw_target_weight: zero,
            constrained_target_weight: zero,
            intended_side: Some(Side::Sell),
            reasons: vec![ReasonCode::ArtificialTerminalExit],
            indicators,
            outcome: SignalOutcome::OrderUnfilled,
        });
        Ok(self.signals.len() - 1)
    }
}
