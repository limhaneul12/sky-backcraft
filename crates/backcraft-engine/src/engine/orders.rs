//! Pending-order lifecycle: plan and create an order for a signal, fill it at
//! the market open or passive close, cancel, expire or reject it, and record
//! each execution decision into the ledger.

use super::accounting::checked_sub;
use super::execution::{
    ExecutionDecision, plan_market_arrival, plan_market_request, plan_orderbook_arrival,
    plan_passive_arrival, plan_passive_buy_request, plan_passive_sell_arrival,
    plan_passive_sell_request,
};
use super::{
    EXECUTION_POLICY_VERSION, EngineState, ExecutionMoment, PASSIVE_LIMIT_POLICY_VERSION,
    PASSIVE_POLICY_VERSION, PendingExecution, effective_costs, is_passive_order_type, slippage_bps,
};
use backcraft_contracts::{
    AssetQuantity, CandleObservation, CostPolicy, ENGINE_VERSION, ExecutionPolicy, FillId,
    FillRecord, FillTiming, LabError, MarkKind, OrderId, OrderRecord, OrderStatus,
    OrderbookSnapshot, PaperOrderbookExecutionPolicy, PriceKrw, QuoteAmount, ReasonCode,
    ResolvedPlan, Side, SignalOutcome, SimulatedOrderType, UtcTimestamp, Weight,
};
use rust_decimal::Decimal;

impl EngineState {
    #[allow(clippy::too_many_arguments)]
    fn plan_order_request(
        &self,
        is_terminal_liquidation: bool,
        execution: &ExecutionPolicy,
        intended_side: Option<Side>,
        target: Weight,
        decision_close: PriceKrw,
        costs: &CostPolicy,
        rules: &backcraft_contracts::MarketRuleSnapshot,
    ) -> Result<(ExecutionDecision, SimulatedOrderType, &'static str), LabError> {
        match (is_terminal_liquidation, execution, intended_side) {
            (false, ExecutionPolicy::PassiveBuy { offset_bps, .. }, Some(Side::Buy)) => Ok((
                plan_passive_buy_request(
                    &self.account,
                    target,
                    decision_close,
                    *offset_bps,
                    costs.maker_fee_bps,
                    rules,
                )?,
                SimulatedOrderType::PassiveBuyLimit,
                PASSIVE_POLICY_VERSION,
            )),
            (false, ExecutionPolicy::PassiveLimit { buy_offset_bps, .. }, Some(Side::Buy)) => Ok((
                plan_passive_buy_request(
                    &self.account,
                    target,
                    decision_close,
                    *buy_offset_bps,
                    costs.maker_fee_bps,
                    rules,
                )?,
                SimulatedOrderType::PassiveBuyLimit,
                PASSIVE_LIMIT_POLICY_VERSION,
            )),
            (
                false,
                ExecutionPolicy::PassiveLimit {
                    sell_offset_bps, ..
                },
                Some(Side::Sell),
            ) => Ok((
                plan_passive_sell_request(
                    &self.account,
                    target,
                    decision_close,
                    *sell_offset_bps,
                    costs.maker_fee_bps,
                    rules,
                )?,
                SimulatedOrderType::PassiveSellLimit,
                PASSIVE_LIMIT_POLICY_VERSION,
            )),
            _ => Ok((
                plan_market_request(&self.account, target, decision_close, costs, rules)?,
                SimulatedOrderType::Market,
                EXECUTION_POLICY_VERSION,
            )),
        }
    }

    /// Plan an order for the latest signal and reserve its cash.
    ///
    /// # Errors
    /// Propagates execution-planning, cash-reservation, capacity and accounting failures.
    #[expect(
        clippy::too_many_arguments,
        reason = "one ordered request-planning phase needs signal, liquidity, sizing and timing inputs"
    )]
    pub fn create_pending(
        &mut self,
        signal_index: usize,
        target: Weight,
        decision_bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        requested_notional: Decimal,
        effective_at: UtcTimestamp,
        expires_at: UtcTimestamp,
        plan: &ResolvedPlan,
    ) -> Result<Option<PendingExecution>, LabError> {
        let decision_at = decision_bar.candle.close_time_utc;
        let (costs, provenance) =
            effective_costs(plan, decision_at, liquidity_source, requested_notional)?;
        let rules = plan.spec.rules_at(decision_at)?;
        let is_terminal_liquidation = self.signals[signal_index]
            .reasons
            .contains(&ReasonCode::ArtificialTerminalExit);
        let intended_side = self.signals[signal_index].intended_side;
        let (mut decision, order_type, policy_version) = self.plan_order_request(
            is_terminal_liquidation,
            &plan.spec.execution,
            intended_side,
            target,
            decision_bar.candle.close,
            &costs,
            rules,
        )?;
        let is_passive = is_passive_order_type(order_type);
        if let Some(fill) = decision.fill.as_mut() {
            fill.cost_provenance = provenance;
        }
        let Some(request) = decision.fill else {
            if decision.target_met {
                // The held position already meets the target within the
                // market's quantity resolution: nothing to order, nothing
                // rejected.
                self.signals[signal_index].outcome = SignalOutcome::NoAction;
                return Ok(None);
            }
            if decision.reason == ReasonCode::CapitalBlocked {
                // No cash for even the minimum order: nothing was ordered, so
                // no order is recorded or rejected.
                let signal = &mut self.signals[signal_index];
                signal.outcome = SignalOutcome::CapitalBlocked;
                signal.reasons.push(ReasonCode::CapitalBlocked);
                return Ok(None);
            }
            self.push_rejected_order(
                signal_index,
                decision_bar.candle.close_time_utc,
                effective_at,
                expires_at,
                decision.reason,
                plan,
            )?;
            self.signals[signal_index].outcome = SignalOutcome::RuleBlocked;
            return Ok(None);
        };
        if request.side == Side::Buy {
            self.account.reserve(request.reserved_cash)?;
        }
        self.ensure_capacity(1)?;
        let context = self.next_context(decision_bar.candle.close_time_utc)?;
        let order = OrderRecord {
            order_id: OrderId::from_seed(&format!(
                "model:{}:order:event:{}",
                self.model_id, context.event_seq
            )),
            context,
            parent_signal_id: self.signals[signal_index].signal_id.clone(),
            episode_id: self
                .active_episode
                .as_ref()
                .map(|episode| episode.id.clone()),
            side: request.side,
            order_type,
            requested_price: is_passive.then_some(request.price),
            requested_qty: request.qty,
            created_at: decision_bar.candle.close_time_utc,
            effective_at,
            expires_at,
            rule_snapshot_id: rules.id.clone(),
            policy_version: policy_version.into(),
            reserved_cash: request.reserved_cash,
            cumulative_filled_qty: AssetQuantity::new(Decimal::ZERO)?,
            status: OrderStatus::Created,
            reason: self.signals[signal_index]
                .reasons
                .iter()
                .copied()
                .find(|reason| *reason != ReasonCode::NoAction)
                .unwrap_or(ReasonCode::HoldState),
            order_origin: "SIMULATED".into(),
        };
        self.order_events.push(order.clone());
        Ok(Some(PendingExecution {
            signal_index,
            target,
            request,
            order,
            decision_reference: decision_bar.candle.close,
        }))
    }

    /// Fill or reject a pending order at an execution bar.
    ///
    /// # Errors
    /// Propagates execution, accounting and capacity failures; [`LabError::Internal`] on a broken pending-order invariant.
    #[allow(clippy::too_many_arguments)]
    pub fn process_pending_at(
        &mut self,
        pending: &mut Option<PendingExecution>,
        execution_bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        participation_cap: Weight,
        plan: &ResolvedPlan,
        allow_created_now: bool,
    ) -> Result<(), LabError> {
        let Some(order) = pending.as_ref() else {
            return Ok(());
        };
        if is_passive_order_type(order.order.order_type) {
            return Ok(());
        }
        let now = execution_bar.candle.open_time_utc;
        if now >= order.order.expires_at {
            let order = pending
                .take()
                .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
            return self.expire_pending(&order, now);
        }
        if now < order.order.effective_at || (!allow_created_now && order.order.created_at == now) {
            return Ok(());
        }
        let order = pending
            .take()
            .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
        if order.request.side == Side::Buy {
            self.account.release(order.request.reserved_cash)?;
        }
        let rules = plan.spec.rules_at(now)?;
        let decision = if rules.tradable_at(now) {
            let (arrival_costs, arrival_provenance) =
                effective_costs(plan, now, liquidity_source, order.request.notional.get())?;
            let mut arrival = plan_market_arrival(
                &self.account,
                &order.request,
                execution_bar.candle.open,
                &arrival_costs,
                rules,
                liquidity_source.candle.volume,
                participation_cap,
            )?;
            if let Some(fill) = arrival.fill.as_mut() {
                fill.cost_provenance = arrival_provenance;
            }
            arrival
        } else {
            ExecutionDecision {
                fill: None,
                reason: ReasonCode::RuleBlocked,
                target_met: false,
            }
        };
        self.record_execution(
            &order,
            decision,
            execution_bar,
            liquidity_source,
            ExecutionMoment::MarketOpen,
        )
    }

    /// Fill or reject a pending simulated paper order immediately at a finalized
    /// bar's close using a live [`OrderbookSnapshot`] VWAP.
    ///
    /// # Errors
    /// Propagates execution, accounting, and capacity failures.
    pub fn process_pending_at_orderbook(
        &mut self,
        pending: &mut Option<PendingExecution>,
        bar: &CandleObservation,
        orderbook: &OrderbookSnapshot,
        policy: &PaperOrderbookExecutionPolicy,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        let Some(order) = pending.as_ref() else {
            return Ok(());
        };
        if is_passive_order_type(order.order.order_type) {
            return Ok(());
        }
        let now = bar.candle.close_time_utc;
        if now >= order.order.expires_at {
            let order = pending
                .take()
                .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
            return self.expire_pending(&order, now);
        }
        if now < order.order.effective_at {
            return Ok(());
        }
        let order = pending
            .take()
            .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
        if order.request.side == Side::Buy {
            self.account.release(order.request.reserved_cash)?;
        }
        let rules = plan.spec.rules_at(now)?;
        let decision = if rules.tradable_at(now) {
            plan_orderbook_arrival(&self.account, &order.request, orderbook, policy, rules)?
        } else {
            ExecutionDecision {
                fill: None,
                reason: ReasonCode::RuleBlocked,
                target_met: false,
            }
        };
        self.record_execution(&order, decision, bar, bar, ExecutionMoment::OrderbookClose)
    }

    /// Settle a resting passive order against one closed execution bar.
    ///
    /// # Errors
    /// Propagates execution, accounting and capacity failures; [`LabError::Internal`] on a broken pending-order invariant.
    pub fn process_passive_close(
        &mut self,
        pending: &mut Option<PendingExecution>,
        completed_bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        participation_cap: Weight,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        let Some(order) = pending.as_ref() else {
            return Ok(());
        };
        if !is_passive_order_type(order.order.order_type)
            || completed_bar.candle.open_time_utc < order.order.effective_at
        {
            return Ok(());
        }
        if completed_bar.candle.close_time_utc > order.order.expires_at {
            let expires_at = order.order.expires_at;
            let expired = pending
                .take()
                .ok_or_else(|| LabError::Internal("pending passive order disappeared".into()))?;
            return self.expire_pending(&expired, expires_at);
        }
        let rules = plan.spec.rules_at(completed_bar.candle.close_time_utc)?;
        if !rules.tradable_at(completed_bar.candle.close_time_utc) {
            // A suspended or maintained market leaves the passive order pending;
            // the bounded TTL still expires it deterministically.
            return Ok(());
        }
        let order = pending
            .take()
            .ok_or_else(|| LabError::Internal("pending passive order disappeared".into()))?;
        if order.request.side == Side::Buy {
            self.account.release(order.request.reserved_cash)?;
        }
        let (penetration_ticks, fill_fraction) = match &plan.spec.execution {
            ExecutionPolicy::PassiveBuy {
                penetration_ticks,
                fill_fraction,
                ..
            }
            | ExecutionPolicy::PassiveLimit {
                penetration_ticks,
                fill_fraction,
                ..
            } => (*penetration_ticks, *fill_fraction),
            ExecutionPolicy::NextBarOpen { .. } => {
                return Err(LabError::Internal(
                    "passive execution policy disappeared".into(),
                ));
            }
        };
        let decision = match order.order.order_type {
            SimulatedOrderType::PassiveBuyLimit => plan_passive_arrival(
                &order.request,
                completed_bar.candle.open,
                completed_bar.candle.low,
                liquidity_source.candle.volume,
                participation_cap,
                fill_fraction,
                penetration_ticks,
                rules,
            )?,
            SimulatedOrderType::PassiveSellLimit => plan_passive_sell_arrival(
                &self.account,
                &order.request,
                completed_bar.candle.open,
                completed_bar.candle.high,
                liquidity_source.candle.volume,
                participation_cap,
                fill_fraction,
                penetration_ticks,
                rules,
            )?,
            SimulatedOrderType::Market => {
                return Err(LabError::Internal(
                    "market order reached passive close handler".into(),
                ));
            }
        };
        self.record_execution(
            &order,
            decision,
            completed_bar,
            liquidity_source,
            ExecutionMoment::PassiveClose,
        )
    }

    /// Cancel a pending order and release its reserved cash.
    ///
    /// # Errors
    /// Propagates cash-release, projection and capacity failures.
    pub fn cancel_pending(
        &mut self,
        pending: &PendingExecution,
        at: UtcTimestamp,
        reason: ReasonCode,
    ) -> Result<(), LabError> {
        if pending.request.side == Side::Buy {
            self.account.release(pending.request.reserved_cash)?;
        }
        let projection = self.transition_order(
            &pending.order,
            at,
            OrderStatus::Cancelled,
            AssetQuantity::new(Decimal::ZERO)?,
            reason,
            None,
        )?;
        self.push_order_projection(projection)?;
        if let Some(signal) = self
            .signals
            .get_mut(pending.signal_index)
            .filter(|signal| signal.signal_id == pending.order.parent_signal_id)
        {
            signal.outcome = SignalOutcome::OrderUnfilled;
            signal.reasons.push(reason);
        }
        Ok(())
    }

    /// Expire a pending order and release its reserved cash.
    ///
    /// # Errors
    /// Propagates cash-release, projection and capacity failures.
    pub fn expire_pending(
        &mut self,
        pending: &PendingExecution,
        at: UtcTimestamp,
    ) -> Result<(), LabError> {
        if pending.request.side == Side::Buy {
            self.account.release(pending.request.reserved_cash)?;
        }
        let projection = self.transition_order(
            &pending.order,
            at.min(pending.order.expires_at),
            OrderStatus::Expired,
            AssetQuantity::new(Decimal::ZERO)?,
            ReasonCode::SignalExpired,
            None,
        )?;
        self.push_order_projection(projection)?;
        if let Some(signal) = self
            .signals
            .get_mut(pending.signal_index)
            .filter(|signal| signal.signal_id == pending.order.parent_signal_id)
        {
            signal.outcome = SignalOutcome::SignalExpired;
            signal.reasons.push(ReasonCode::SignalExpired);
        }
        Ok(())
    }

    /// Record an order the engine rejected before execution.
    ///
    /// # Errors
    /// [`LabError::AccountingInvariant`] on an inconsistent rejection, and capacity failures.
    pub fn push_rejected_order(
        &mut self,
        signal_index: usize,
        created_at: UtcTimestamp,
        effective_at: UtcTimestamp,
        expires_at: UtcTimestamp,
        reason: ReasonCode,
        plan: &ResolvedPlan,
    ) -> Result<(), LabError> {
        self.ensure_capacity(3)?;
        let rule_snapshot_id = plan.spec.rules_at(created_at)?.id.clone();
        let created_context = self.next_context(created_at)?;
        let side = self.signals[signal_index].intended_side.ok_or_else(|| {
            LabError::AccountingInvariant("rejected order has no intended side".into())
        })?;
        let created = OrderRecord {
            order_id: OrderId::from_seed(&format!(
                "model:{}:order:event:{}",
                self.model_id, created_context.event_seq
            )),
            context: created_context,
            parent_signal_id: self.signals[signal_index].signal_id.clone(),
            episode_id: self
                .active_episode
                .as_ref()
                .map(|episode| episode.id.clone()),
            side,
            order_type: SimulatedOrderType::Market,
            requested_price: None,
            requested_qty: AssetQuantity::new(Decimal::ZERO)?,
            created_at,
            effective_at,
            expires_at,
            rule_snapshot_id,
            policy_version: EXECUTION_POLICY_VERSION.into(),
            reserved_cash: QuoteAmount::new(Decimal::ZERO)?,
            cumulative_filled_qty: AssetQuantity::new(Decimal::ZERO)?,
            status: OrderStatus::Created,
            reason: self.signals[signal_index]
                .reasons
                .iter()
                .copied()
                .find(|candidate| *candidate != ReasonCode::NoAction)
                .unwrap_or(ReasonCode::HoldState),
            order_origin: "SIMULATED".into(),
        };
        self.order_events.push(created.clone());
        let mut rejected = created;
        rejected.context = self.next_context(created_at)?;
        rejected.status = OrderStatus::Rejected;
        rejected.reason = reason;
        self.order_events.push(rejected.clone());
        self.push_order_projection(rejected)?;
        Ok(())
    }

    #[allow(
        clippy::too_many_lines,
        reason = "fill, accounting mark, episode, and terminal order transition are one atomic phase"
    )]
    pub(super) fn record_execution(
        &mut self,
        pending: &PendingExecution,
        decision: ExecutionDecision,
        bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        moment: ExecutionMoment,
    ) -> Result<(), LabError> {
        let execution_at = match moment {
            ExecutionMoment::MarketOpen => bar.candle.open_time_utc,
            ExecutionMoment::OrderbookClose
            | ExecutionMoment::PassiveClose
            | ExecutionMoment::ProtectionExit
            | ExecutionMoment::TerminalClose => bar.candle.close_time_utc,
        };
        let artificial_terminal_exit = moment == ExecutionMoment::TerminalClose;
        let Some(fill) = decision.fill else {
            let status = if moment == ExecutionMoment::PassiveClose {
                OrderStatus::Expired
            } else if decision.reason == ReasonCode::VolumeCap {
                OrderStatus::Cancelled
            } else {
                OrderStatus::Rejected
            };
            let projection = self.transition_order(
                &pending.order,
                execution_at,
                status,
                AssetQuantity::new(Decimal::ZERO)?,
                decision.reason,
                None,
            )?;
            self.push_order_projection(projection)?;
            if let Some(signal) = self
                .signals
                .get_mut(pending.signal_index)
                .filter(|signal| signal.signal_id == pending.order.parent_signal_id)
            {
                signal.outcome = match decision.reason {
                    ReasonCode::CapitalBlocked => SignalOutcome::CapitalBlocked,
                    ReasonCode::RuleBlocked | ReasonCode::QuantityRoundedToZero => {
                        SignalOutcome::RuleBlocked
                    }
                    _ => SignalOutcome::OrderUnfilled,
                };
                signal.reasons.push(decision.reason);
            }
            return Ok(());
        };
        if fill.side == Side::Buy {
            self.account.reserve(fill.reserved_cash)?;
        }
        let episode_id = self.ensure_episode(&fill, bar, execution_at)?;
        let partial = fill.qty < pending.order.requested_qty;
        let transition = self.transition_order(
            &pending.order,
            execution_at,
            if partial {
                OrderStatus::PartiallyFilled
            } else {
                OrderStatus::Filled
            },
            fill.qty,
            fill.reason,
            Some(episode_id.clone()),
        )?;
        let fill_context = self.next_context(execution_at)?;
        let accounting_mark_seq = self.seq;
        let fill_id = FillId::from_seed(&format!(
            "model:{}:fill:event:{}",
            self.model_id, fill_context.event_seq
        ));
        let before_qty = self.account.qty();
        let applied = self.account.apply_fill(
            fill.side,
            fill.price,
            fill.qty,
            fill.fee,
            fill.reserved_cash,
        )?;
        let remaining_reservation = if partial && fill.side == Side::Buy {
            QuoteAmount::new(checked_sub(
                pending.order.reserved_cash.get(),
                fill.reserved_cash.get(),
                "partial-fill remaining reservation",
            )?)?
        } else {
            QuoteAmount::new(Decimal::ZERO)?
        };
        if !remaining_reservation.get().is_zero() {
            self.account.reserve(remaining_reservation)?;
        }
        self.fills.push(FillRecord {
            context: fill_context,
            fill_id: fill_id.clone(),
            order_id: pending.order.order_id.clone(),
            episode_id: episode_id.clone(),
            side: fill.side,
            price: fill.price,
            qty: fill.qty,
            notional: fill.notional,
            fee: fill.fee,
            fee_bps: fill.fee_bps,
            fee_currency: "KRW".into(),
            timing: if matches!(
                moment,
                ExecutionMoment::PassiveClose | ExecutionMoment::ProtectionExit
            ) {
                FillTiming::Interval {
                    start: bar.candle.open_time_utc,
                    end: bar.candle.close_time_utc,
                    accounting_at: execution_at,
                }
            } else {
                FillTiming::Exact { at: execution_at }
            },
            source_bar_id: bar.id.clone(),
            decision_reference: pending.decision_reference,
            bar_open_proxy: bar.candle.open,
            liquidity_source_bar_id: liquidity_source.id.clone(),
            liquidity_source_close_time: liquidity_source.candle.close_time_utc,
            arrival_mid: None,
            arrival_mid_null_reason: "DATA_NOT_CAPTURED".into(),
            adverse_slippage_bps: backcraft_contracts::SignedAmount::new(slippage_bps(
                fill.side,
                fill.price.get(),
                pending.decision_reference.get(),
            )?)?,
            price_cost_attribution: backcraft_contracts::SignedAmount::new(
                fill.price_cost_attribution,
            )?,
            liquidity_role_assumption: match moment {
                ExecutionMoment::PassiveClose => "MAKER_SCENARIO_STRICT_PENETRATION".into(),
                ExecutionMoment::ProtectionExit => "TAKER_SCENARIO_OCO_PROTECTION".into(),
                ExecutionMoment::OrderbookClose => "TAKER_REALTIME_ORDERBOOK_VWAP".into(),
                ExecutionMoment::MarketOpen | ExecutionMoment::TerminalClose => {
                    "TAKER_SCENARIO_PRIOR_COMPLETED_VOLUME".into()
                }
            },
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            model_version: ENGINE_VERSION.into(),
            artificial_terminal_exit,
            cost_provenance: fill.cost_provenance.clone(),
            accounting_mark_seq,
        });
        self.update_episode(
            &fill,
            fill_id,
            pending.order.order_id.clone(),
            applied.removed_basis,
            applied.realized_price_pnl,
            before_qty,
            if artificial_terminal_exit {
                ReasonCode::ArtificialTerminalExit
            } else {
                ReasonCode::MarketFilled
            },
            execution_at,
        )?;
        self.push_mark(
            MarkKind::AfterFill,
            fill.price,
            bar.id.clone(),
            if artificial_terminal_exit {
                Weight::new(Decimal::ZERO)?
            } else {
                self.last_target
            },
            execution_at,
        )?;
        if partial {
            if !remaining_reservation.get().is_zero() {
                self.account.release(remaining_reservation)?;
            }
            let cancelled = self.transition_order(
                &transition,
                execution_at,
                OrderStatus::Cancelled,
                fill.qty,
                ReasonCode::Cancelled,
                Some(episode_id),
            )?;
            self.push_order_projection(cancelled)?;
        } else {
            self.push_order_projection(transition)?;
        }
        if let Some(signal) = self
            .signals
            .get_mut(pending.signal_index)
            .filter(|signal| signal.signal_id == pending.order.parent_signal_id)
        {
            signal.outcome = SignalOutcome::Executed;
        }
        Ok(())
    }
}
