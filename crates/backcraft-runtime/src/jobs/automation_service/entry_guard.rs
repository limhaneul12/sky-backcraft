//! LIVE entry guards: market warning and orderbook liquidity.

use super::admission::PlannedOrder;
use crate::contracts::{
    AssetQuantity, AutomationIntentId, AutomationOrderKind, AutomationSide, LabError, QuoteAmount,
    UtcTimestamp,
};
use crate::jobs::JobService;
use backcraft_engine::automation::{AutomationPendingOrder, AutomationRuntimeRecord};
use serde_json::Value;

impl JobService {
    pub(super) async fn enforce_live_market_entry_guard(
        &self,
        record: &AutomationRuntimeRecord,
        intent_id: &AutomationIntentId,
        plan: &PlannedOrder,
    ) -> Result<bool, LabError> {
        // Never block protective or risk-reducing ASK exits on market warnings.
        if plan.side != AutomationSide::Bid {
            return Ok(true);
        }
        let Err(reason) = self.check_live_entry_market(record).await else {
            return Ok(true);
        };
        self.reject_intent(intent_id, &reason, UtcTimestamp::now())
            .await?;
        Ok(false)
    }

    async fn check_live_entry_market(
        &self,
        record: &AutomationRuntimeRecord,
    ) -> Result<(), String> {
        if !record.view.risk.block_warning_market_entries {
            return Ok(());
        }
        match self.resolve_market_catalog_entry(&record.view.market).await {
            Ok(Some(entry)) if !entry.investment_warning => Ok(()),
            Ok(Some(_)) => Err(format!(
                "MARKET_INVESTMENT_WARNING_ACTIVE: market {} is flagged as investment warning",
                record.view.market
            )),
            Ok(None) => Err(format!(
                "MARKET_NOT_LISTED_IN_KRW_CATALOG: market {} not found in KRW catalog",
                record.view.market
            )),
            Err(err) => Err(format!("MARKET_CATALOG_UNVERIFIED: {err}")),
        }
    }

    /// `held`: the session's base quantity before this order; a guarded
    /// entry must also leave a sellable exit of `held` plus what it buys.
    pub(super) async fn enforce_live_orderbook_liquidity_guard(
        &self,
        record: &AutomationRuntimeRecord,
        intent_id: &AutomationIntentId,
        plan: &PlannedOrder,
        held: AssetQuantity,
    ) -> Result<bool, LabError> {
        match self
            .check_live_orderbook_liquidity(record, plan, held)
            .await
        {
            Ok(Some(telemetry)) => {
                log_orderbook_liquidity(record, intent_id, plan.side, &telemetry);
                Ok(true)
            }
            Ok(None) => Ok(true),
            Err(reason) => {
                self.reject_intent(intent_id, &reason, UtcTimestamp::now())
                    .await?;
                Ok(false)
            }
        }
    }

    /// The expected execution of a protective sell from the cached book, if
    /// any, logged only: nothing here blocks, delays or fetches.
    pub(super) fn log_non_blocking_exit_liquidity(
        &self,
        record: &AutomationRuntimeRecord,
        intent_id: &AutomationIntentId,
        plan: &PlannedOrder,
    ) {
        let Ok(target) = orderbook_execution_target(plan.side, &plan.order) else {
            return;
        };
        let cached = self.peek_realtime_orderbook(&record.view.market);
        if let Some(telemetry) =
            compute_non_blocking_orderbook_telemetry(&record.view.market, cached.as_ref(), target)
        {
            log_orderbook_liquidity(record, intent_id, plan.side, &telemetry);
        }
    }

    pub(super) async fn check_live_orderbook_liquidity(
        &self,
        record: &AutomationRuntimeRecord,
        plan: &PlannedOrder,
        held: AssetQuantity,
    ) -> Result<Option<OrderbookLiquidityTelemetry>, String> {
        let target =
            orderbook_execution_target(plan.side, &plan.order).map_err(|err| err.to_string())?;
        if plan.side == AutomationSide::Bid
            && record.view.risk.orderbook_liquidity_guard().is_active()
        {
            return self
                .check_live_entry_book(record, target, held)
                .await
                .map(Some);
        }

        // Protective/risk-reducing exits (Ask) and unguarded entries never block on
        // spread/slippage limits, mutate WS watch subscriptions, or perform REST fetches;
        // record cached WS telemetry non-blockingly when available.
        let cached = self.peek_realtime_orderbook(&record.view.market);
        Ok(compute_non_blocking_orderbook_telemetry(
            &record.view.market,
            cached.as_ref(),
            target,
        ))
    }

    /// The admission guards again, in admission's order, for a reserved LIVE
    /// entry carried over from an earlier cycle. `Err` is the reason it may no
    /// longer be sent.
    pub(super) async fn recheck_reserved_live_entry(
        &self,
        order: &AutomationPendingOrder,
    ) -> Result<(), String> {
        let target = orderbook_execution_target(order.request.side, &order.request.order)
            .map_err(|err| err.to_string())?;
        let record = self
            .load_runtime_record(&order.session_id, UtcTimestamp::now())
            .await
            .map_err(|err| err.to_string())?;
        self.check_live_entry_market(&record).await?;
        if !record.view.risk.orderbook_liquidity_guard().is_active() {
            return Ok(());
        }
        let position = self
            .read_account_position(&order.session_id, order.decision_mark, UtcTimestamp::now())
            .await
            .map_err(|err| err.to_string())?;
        if position.equity_krw.is_none() {
            return Err(
                "ACCOUNT_EQUITY_UNKNOWN: non-session account asset lacks a fresh market mark"
                    .to_owned(),
            );
        }
        self.check_live_entry_book(&record, target, position.actual_qty)
            .await
            .map(|_| ())
    }

    async fn check_live_entry_book(
        &self,
        record: &AutomationRuntimeRecord,
        target: crate::contracts::OrderbookExecutionTarget,
        held: AssetQuantity,
    ) -> Result<OrderbookLiquidityTelemetry, String> {
        let guard = record.view.risk.orderbook_liquidity_guard();
        let resolved = self
            .resolve_orderbook_snapshot(
                &record.view.market,
                crate::contracts::MicrostructureSourcePreference::RealtimeOrRest,
                guard.effective_max_orderbook_age_seconds(),
            )
            .await
            .map_err(|err| format!("ORDERBOOK_UNAVAILABLE: {err}"))?;
        let evaluated_at = UtcTimestamp::now();
        let telemetry = evaluate_live_buy_orderbook_guard(
            &record.view.market,
            resolved.as_ref(),
            target,
            &guard,
            evaluated_at,
        )?;
        // Sized for exit (owner decision 2026-12-16): the hard stop sells
        // into the bids with no guard, so the entry is refused when the
        // whole position after it could not leave within the same bounds.
        let exit_volume = held
            .get()
            .checked_add(telemetry.estimate.filled_base_volume.get())
            .ok_or_else(|| "EXIT_ESTIMATE_VOLUME_OVERFLOW".to_owned())
            .and_then(|volume| AssetQuantity::new(volume).map_err(|err| err.to_string()))?;
        evaluate_live_buy_orderbook_guard(
            &record.view.market,
            resolved.as_ref(),
            crate::contracts::OrderbookExecutionTarget::SellBaseVolume {
                volume: exit_volume,
            },
            &guard,
            evaluated_at,
        )
        .map_err(|reason| format!("EXIT_ESTIMATE_{reason}"))?;
        Ok(telemetry)
    }
}

fn log_orderbook_liquidity(
    record: &AutomationRuntimeRecord,
    intent_id: &AutomationIntentId,
    side: AutomationSide,
    telemetry: &OrderbookLiquidityTelemetry,
) {
    let orderbook_liquidity = telemetry.as_json();
    tracing::info!(
        target: crate::log_target::AUTOMATION_SERVICE,
        event = "automation_live_orderbook_liquidity",
        session_id = %record.view.session_id,
        intent_id = %intent_id,
        market = %record.view.market,
        side = ?side,
        %orderbook_liquidity,
        "observed orderbook liquidity for LIVE automation admission"
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OrderbookLiquidityTelemetry {
    pub(super) source: crate::contracts::MicrostructureDataSource,
    pub(super) spread_bps: QuoteAmount,
    pub(super) estimate: crate::contracts::OrderbookLiquidityEstimate,
}

impl OrderbookLiquidityTelemetry {
    pub(super) fn as_json(&self) -> Value {
        serde_json::json!({
            "source": self.source,
            "spread_bps": self.spread_bps,
            "estimated_vwap_krw": self.estimate.estimated_vwap_krw,
            "estimated_slippage_vs_top_bps": self.estimate.estimated_slippage_vs_top_bps,
            "levels_consumed": self.estimate.levels_consumed,
        })
    }
}

fn orderbook_execution_target(
    side: AutomationSide,
    order: &AutomationOrderKind,
) -> Result<crate::contracts::OrderbookExecutionTarget, LabError> {
    match (side, order) {
        (AutomationSide::Bid, AutomationOrderKind::MarketBuy { budget }) => {
            Ok(crate::contracts::OrderbookExecutionTarget::BuyQuoteBudget {
                budget_krw: *budget,
            })
        }
        (AutomationSide::Bid, AutomationOrderKind::Limit { volume, .. }) => {
            Ok(crate::contracts::OrderbookExecutionTarget::BuyBaseVolume { volume: *volume })
        }
        (
            AutomationSide::Ask,
            AutomationOrderKind::MarketSell { volume } | AutomationOrderKind::Limit { volume, .. },
        ) => Ok(crate::contracts::OrderbookExecutionTarget::SellBaseVolume { volume: *volume }),
        (AutomationSide::Bid, AutomationOrderKind::MarketSell { .. })
        | (AutomationSide::Ask, AutomationOrderKind::MarketBuy { .. }) => Err(LabError::Conflict(
            "order plan side and order kind disagree".into(),
        )),
    }
}

const fn orderbook_violation_prefix(
    code: crate::contracts::OrderbookGuardViolationCode,
) -> &'static str {
    use crate::contracts::OrderbookGuardViolationCode;
    match code {
        OrderbookGuardViolationCode::OrderbookUnavailable => "ORDERBOOK_UNAVAILABLE",
        OrderbookGuardViolationCode::OrderbookStale => "ORDERBOOK_STALE",
        OrderbookGuardViolationCode::OrderbookInvalidOrCrossed => "ORDERBOOK_INVALID_OR_CROSSED",
        OrderbookGuardViolationCode::InsufficientOrderbookDepth => "INSUFFICIENT_ORDERBOOK_DEPTH",
        OrderbookGuardViolationCode::OrderbookSpreadExceeded => "ORDERBOOK_SPREAD_EXCEEDED",
        OrderbookGuardViolationCode::OrderbookSlippageExceeded => "ORDERBOOK_SLIPPAGE_EXCEEDED",
    }
}

pub(super) fn evaluate_live_buy_orderbook_guard(
    market: &crate::contracts::MarketId,
    resolved: Option<&(
        crate::contracts::OrderbookSnapshot,
        crate::contracts::MicrostructureDataSource,
    )>,
    target: crate::contracts::OrderbookExecutionTarget,
    guard: &crate::contracts::OrderbookLiquidityGuard,
    evaluated_at: UtcTimestamp,
) -> Result<OrderbookLiquidityTelemetry, String> {
    if let Some((book, _)) = resolved
        && book.market != *market
    {
        return Err(format!(
            "ORDERBOOK_INVALID_OR_CROSSED: orderbook market {} does not match session market {}",
            book.market, market
        ));
    }
    match crate::contracts::evaluate_orderbook_liquidity_guard(
        resolved.map(|(book, _)| book),
        target,
        guard,
        evaluated_at,
    ) {
        Ok(estimate) => {
            let Some((book, source)) = resolved else {
                return Err("ORDERBOOK_UNAVAILABLE: orderbook snapshot is unavailable".into());
            };
            Ok(OrderbookLiquidityTelemetry {
                source: *source,
                spread_bps: book.spread_bps,
                estimate,
            })
        }
        Err(failure) => Err(format!(
            "{}: {}",
            orderbook_violation_prefix(failure.code),
            failure.detail
        )),
    }
}

pub(super) fn compute_non_blocking_orderbook_telemetry(
    market: &crate::contracts::MarketId,
    resolved: Option<&(
        crate::contracts::OrderbookSnapshot,
        crate::contracts::MicrostructureDataSource,
    )>,
    target: crate::contracts::OrderbookExecutionTarget,
) -> Option<OrderbookLiquidityTelemetry> {
    let (book, source) = resolved?;
    if book.market != *market || book.validate().is_err() {
        return None;
    }
    let estimate = crate::contracts::estimate_orderbook_execution(book, target).ok()?;
    Some(OrderbookLiquidityTelemetry {
        source: *source,
        spread_bps: book.spread_bps,
        estimate,
    })
}
