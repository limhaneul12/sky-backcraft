//! Pure typed projections over one immutable shared-portfolio ledger.

use backcraft_contracts::checked::{add as checked_add, div as checked_div, sub as checked_sub};
use backcraft_contracts::{
    ExecutionPolicy, LabError, PortfolioAllocationPoint, PortfolioAssetAllocation,
    PortfolioContributions, PortfolioEquityPoint, PortfolioExecutionConstraints, PortfolioLedger,
    PortfolioMarketContribution, PortfolioPolicyContribution, PortfolioPolicySource,
    PortfolioRebalancePoint, PortfolioResultSummary, ResolvedPlan, SignedAmount,
};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

pub(crate) const ATTRIBUTION_TOLERANCE: Decimal = backcraft_contracts::NUMERIC_TOLERANCE;

/// Complete deterministic projection payload persisted in one transaction.
pub struct PortfolioProjectionSet {
    pub summary: PortfolioResultSummary,
    pub equity: Vec<PortfolioEquityPoint>,
    pub allocations: Vec<PortfolioAllocationPoint>,
    pub rebalances: Vec<PortfolioRebalancePoint>,
    pub contributions: PortfolioContributions,
}

/// Build public projections from exact ledger facts and the frozen plan.
///
/// # Errors
/// Propagates ledger-to-plan lookup and checked-arithmetic failures.
pub fn build(
    ledger: &PortfolioLedger,
    plan: &ResolvedPlan,
) -> Result<PortfolioProjectionSet, LabError> {
    let sources = policy_sources(ledger, plan)?;
    let (summary, portfolio_pnl) = result_summary(ledger, plan, &sources)?;
    let equity = equity_points(ledger);
    let source_by_market: BTreeMap<_, _> = sources
        .into_iter()
        .map(|source| (source.market.code(), source))
        .collect();
    let allocations = allocation_points(ledger, &source_by_market)?;
    let rebalances = rebalance_points(ledger);
    let contributions = contributions(ledger, &source_by_market, portfolio_pnl)?;
    Ok(PortfolioProjectionSet {
        summary,
        equity,
        allocations,
        rebalances,
        contributions,
    })
}

fn result_summary(
    ledger: &PortfolioLedger,
    plan: &ResolvedPlan,
    sources: &[PortfolioPolicySource],
) -> Result<(PortfolioResultSummary, Decimal), LabError> {
    let execution_constraints = execution_constraints_for_plan(plan)?;
    let terminal = ledger
        .marks
        .last()
        .ok_or_else(|| LabError::DataCorrupt("portfolio ledger has no terminal mark".into()))?;
    if terminal.equity.get() != ledger.totals.terminal_equity.get() {
        return Err(LabError::AccountingInvariant(
            "portfolio terminal mark differs from totals".into(),
        ));
    }
    let cash_weight = if terminal.equity.get().is_zero() {
        Decimal::ZERO
    } else {
        checked_div(
            terminal.cash.get(),
            terminal.equity.get(),
            "terminal cash weight",
        )?
    };
    let portfolio_pnl = checked_sub(
        ledger.totals.terminal_equity.get(),
        ledger.spec.initial_cash.get(),
        "portfolio pnl",
    )?;
    Ok((
        PortfolioResultSummary {
            run_id: ledger.run_id.clone(),
            initial_cash: ledger.spec.initial_cash,
            terminal_equity: ledger.totals.terminal_equity,
            total_return: ledger.totals.total_return,
            max_drawdown: ledger.totals.max_drawdown,
            cash_weight,
            turnover: ledger.totals.turnover,
            fees: ledger.totals.total_fees,
            embedded_cost: ledger.totals.price_cost_drag,
            portfolio_pnl: SignedAmount::new(portfolio_pnl)?,
            policy_sources: sources.to_vec(),
            execution_constraints,
        },
        portfolio_pnl,
    ))
}

fn execution_constraints_for_plan(
    plan: &ResolvedPlan,
) -> Result<PortfolioExecutionConstraints, LabError> {
    if plan.spec.latency_ms != 0 {
        return Err(LabError::DataCorrupt(
            "shared-capital portfolio projection requires zero configured latency".into(),
        ));
    }
    if !matches!(plan.spec.execution, ExecutionPolicy::NextBarOpen { .. }) {
        return Err(LabError::DataCorrupt(
            "shared-capital portfolio projection requires NEXT_BAR_OPEN execution".into(),
        ));
    }
    Ok(PortfolioExecutionConstraints::current_v1())
}

fn equity_points(ledger: &PortfolioLedger) -> Vec<PortfolioEquityPoint> {
    ledger
        .marks
        .iter()
        .map(|mark| PortfolioEquityPoint {
            timestamp: mark.time,
            equity: mark.equity,
            cash: mark.cash,
            position_value: mark.position_value,
            drawdown: mark.drawdown,
        })
        .collect()
}

fn allocation_points(
    ledger: &PortfolioLedger,
    source_by_market: &BTreeMap<String, PortfolioPolicySource>,
) -> Result<Vec<PortfolioAllocationPoint>, LabError> {
    let mut allocations = Vec::with_capacity(ledger.marks.len());
    for mark in &ledger.marks {
        let mut assets = Vec::with_capacity(ledger.spec.assets.len());
        for asset in &ledger.spec.assets {
            let code = asset.market.code();
            let source = source_by_market.get(&code).cloned().ok_or_else(|| {
                LabError::DataCorrupt(format!("portfolio source missing for {code}"))
            })?;
            assets.push(PortfolioAssetAllocation {
                market: asset.market.clone(),
                weight: mark.weights.get(&code).copied().ok_or_else(|| {
                    LabError::DataCorrupt(format!("allocation mark lacks weight for {code}"))
                })?,
                source,
            });
        }
        let cash_weight = if mark.equity.get().is_zero() {
            Decimal::ZERO
        } else {
            checked_div(mark.cash.get(), mark.equity.get(), "allocation cash weight")?
        };
        let asset_weight = assets.iter().map(|asset| asset.weight).sum::<Decimal>();
        let weight_total = checked_add(asset_weight, cash_weight, "allocation weight total")?;
        if cash_weight < Decimal::ZERO
            || assets.iter().any(|asset| asset.weight < Decimal::ZERO)
            || asset_weight > Decimal::ONE + ATTRIBUTION_TOLERANCE
            || (weight_total - Decimal::ONE).abs() > ATTRIBUTION_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(format!(
                "portfolio allocation violates long-only shared-pool weights at {}: assets={asset_weight}, cash={cash_weight}",
                mark.time
            )));
        }
        allocations.push(PortfolioAllocationPoint {
            timestamp: mark.time,
            cash_weight,
            assets,
        });
    }
    Ok(allocations)
}

fn rebalance_points(ledger: &PortfolioLedger) -> Vec<PortfolioRebalancePoint> {
    ledger
        .fills
        .iter()
        .map(|fill| {
            let target_weight = ledger
                .intents
                .iter()
                .find(|intent| {
                    intent.market == fill.market
                        && intent.side == fill.side
                        && intent.decision_time == fill.decision_time
                })
                .map(|intent| intent.target_weight);
            PortfolioRebalancePoint {
                decision_time: fill.decision_time,
                execution_time: fill.execution_time,
                market: fill.market.clone(),
                side: fill.side,
                target_weight,
                notional: fill.notional,
                fee: fill.fee,
                embedded_cost: fill.price_cost,
                price_difference_per_unit: fill.price_difference_per_unit,
                cash_after: fill.cash_after,
            }
        })
        .collect()
}

fn policy_sources(
    ledger: &PortfolioLedger,
    plan: &ResolvedPlan,
) -> Result<Vec<PortfolioPolicySource>, LabError> {
    if ledger.spec.assets.len() != ledger.model_ids.len() {
        return Err(LabError::DataCorrupt(
            "portfolio asset/model cardinality mismatch".into(),
        ));
    }
    ledger
        .spec
        .assets
        .iter()
        .zip(&ledger.model_ids)
        .map(|(asset, model_id)| {
            let admissions: Vec<_> = plan
                .admissions
                .iter()
                .filter(|admission| admission.market == asset.market)
                .collect();
            let [admission] = admissions.as_slice() else {
                return Err(LabError::DataCorrupt(format!(
                    "portfolio market {} must have exactly one frozen admission",
                    asset.market
                )));
            };
            Ok(PortfolioPolicySource {
                market: asset.market.clone(),
                model_id: model_id.clone(),
                strategy: admission.strategy,
                policy_ref: admission.policy_ref.clone(),
            })
        })
        .collect()
}

fn contributions(
    ledger: &PortfolioLedger,
    source_by_market: &BTreeMap<String, PortfolioPolicySource>,
    portfolio_pnl: Decimal,
) -> Result<PortfolioContributions, LabError> {
    let attribution_markets = ledger
        .attribution
        .iter()
        .map(|item| item.market.code())
        .collect::<std::collections::BTreeSet<_>>();
    let source_markets = source_by_market
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    if attribution_markets != source_markets || ledger.attribution.len() != source_by_market.len() {
        return Err(LabError::DataCorrupt(
            "portfolio attribution markets differ from frozen assets".into(),
        ));
    }
    let mut market = Vec::with_capacity(ledger.attribution.len());
    let mut policy = Vec::with_capacity(ledger.attribution.len());
    let mut explained = Decimal::ZERO;
    for attribution in &ledger.attribution {
        let gross = checked_add(
            attribution.realized_pnl.get(),
            attribution.unrealized_pnl.get(),
            "market gross pnl",
        )?;
        let net = checked_sub(gross, attribution.fees.get(), "market net pnl")?;
        explained = checked_add(explained, net, "attribution explained pnl")?;
        market.push(PortfolioMarketContribution {
            market: attribution.market.clone(),
            strategy: attribution.strategy,
            gross_pnl: SignedAmount::new(gross)?,
            fees: attribution.fees,
            net_pnl: SignedAmount::new(net)?,
        });
        let source = source_by_market
            .get(&attribution.market.code())
            .cloned()
            .ok_or_else(|| LabError::DataCorrupt("attribution policy source missing".into()))?;
        if source.strategy != attribution.strategy {
            return Err(LabError::DataCorrupt(format!(
                "attribution strategy differs from frozen source for {}",
                attribution.market
            )));
        }
        policy.push(PortfolioPolicyContribution {
            source,
            gross_pnl: SignedAmount::new(gross)?,
            fees: attribution.fees,
            net_pnl: SignedAmount::new(net)?,
        });
    }
    let residual = checked_sub(portfolio_pnl, explained, "portfolio attribution residual")?;
    if residual.abs() > ATTRIBUTION_TOLERANCE {
        return Err(LabError::AccountingInvariant(format!(
            "portfolio projection does not reconcile: pnl={portfolio_pnl}, explained={explained}, residual={residual}, tolerance={ATTRIBUTION_TOLERANCE}"
        )));
    }
    Ok(PortfolioContributions {
        run_id: ledger.run_id.clone(),
        market,
        policy,
        fees: SignedAmount::new(-ledger.totals.total_fees.get())?,
        embedded_cost: ledger.totals.price_cost_drag,
        cash_drag: SignedAmount::new(Decimal::ZERO)?,
        portfolio_pnl: SignedAmount::new(portfolio_pnl)?,
        residual: SignedAmount::new(residual)?,
        tolerance: ATTRIBUTION_TOLERANCE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        ArbitrationPolicy, AssetQuantity, BasisPoints, CandleInterval, CapitalMode,
        CausalExecutionPolicy, ContentHash, CostPolicy, DatasetId, ExperimentSpec, MarketId,
        MarketRuleSnapshot, ModelAdmission, ModelId, PlanId, PolicyId, PolicyRevisionId,
        PolicyRevisionRef, PortfolioAssetSpec, PortfolioAttribution, PortfolioFillModel,
        PortfolioMarkRecord, PortfolioRiskPolicy, PortfolioSpec, PortfolioStatus, PortfolioTotals,
        PriceKrw, QuoteAmount, ReportClock, RuleProvenance, RuleSnapshotId, StrategyKind,
        TerminalPolicy, TickBand, UtcRange, UtcTimestamp, Weight,
    };

    fn test_plan() -> ResolvedPlan {
        let range = UtcRange::new(
            UtcTimestamp::parse_rfc3339("2025-01-01T00:00:00Z").expect("start"),
            UtcTimestamp::parse_rfc3339("2025-01-01T02:00:00Z").expect("end"),
        )
        .expect("range");
        let zero = BasisPoints::new(Decimal::ZERO).expect("bps");
        let market = MarketId::parse_upbit("KRW-BTC").expect("market");
        let policy_ref = PolicyRevisionRef {
            policy_id: PolicyId::new("policy-proj").expect("policy"),
            revision_id: PolicyRevisionId::new("rev-proj").expect("rev"),
            definition_digest: ContentHash::of_bytes(b"proj-policy"),
        };
        ResolvedPlan {
            id: PlanId::new("plan-proj-constraints").expect("plan id"),
            spec: ExperimentSpec {
                schema_version: "3.0".into(),
                dataset_ids: vec![DatasetId::new("ds-proj").expect("ds")],
                markets: vec![market.clone()],
                range,
                policy_selections: vec![policy_ref.clone()],
                causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
                capital_mode: Some(CapitalMode::SharedPortfolio),
                decision_interval: CandleInterval::H1,
                execution_resolution: CandleInterval::H1,
                latency_ms: 0,
                initial_cash: QuoteAmount::new(Decimal::from(100_000)).expect("cash"),
                costs: CostPolicy {
                    buy_fee_bps: zero,
                    sell_fee_bps: zero,
                    maker_fee_bps: zero,
                    half_spread_bps: zero,
                    slippage_bps: zero,
                    impact_bps: zero,
                    assumption_label: "zero-cost fixture".into(),
                    dynamic: None,
                },
                execution: ExecutionPolicy::NextBarOpen {
                    participation_cap: Weight::new(Decimal::ONE).expect("cap"),
                },
                protection: None,
                market_rules: MarketRuleSnapshot {
                    id: RuleSnapshotId::new("rules-proj").expect("rules"),
                    provenance: RuleProvenance::ExplicitScenario,
                    valid_range: range,
                    observed_at: range.start(),
                    source_refs: vec!["synthetic".into()],
                    assumption_label: "synthetic".into(),
                    min_notional: QuoteAmount::new(Decimal::from(5_000)).expect("min"),
                    quantity_step: AssetQuantity::new(Decimal::new(1, 4)).expect("step"),
                    ticks: vec![TickBand {
                        lower_bound: QuoteAmount::new(Decimal::ZERO).expect("lb"),
                        tick: PriceKrw::new(Decimal::ONE).expect("tick"),
                    }],
                    fee_schedule: None,
                    trading_state: None,
                    maintenance_windows: Vec::new(),
                },
                market_rules_history: Vec::new(),
                terminal_policy: TerminalPolicy::MarkToMarket,
                report_clock: ReportClock {
                    timezone: "UTC".into(),
                    min_annualization_days: 1,
                    risk_free_annual: 0.0,
                },
                seed: 0,
            },
            config_digest: ContentHash::of_bytes(b"cfg"),
            input_digest: ContentHash::of_bytes(b"inp"),
            dataset_digests: Vec::new(),
            admissions: vec![ModelAdmission {
                model_id: ModelId::new("model-proj-btc").expect("model"),
                market,
                strategy: StrategyKind::Other,
                policy_ref: Some(policy_ref),
                status: backcraft_contracts::AdmissionStatus::Eligible,
                reasons: Vec::new(),
            }],
            policy_revisions: Vec::new(),
            warnings: Vec::new(),
            estimated_events: 10,
        }
    }

    fn test_ledger(plan: &ResolvedPlan) -> PortfolioLedger {
        let market = plan.spec.markets[0].clone();
        let cash = QuoteAmount::new(Decimal::from(100_000)).expect("cash");
        let zero_quote = QuoteAmount::new(Decimal::ZERO).expect("zero");
        let zero_signed = SignedAmount::new(Decimal::ZERO).expect("zero");
        let zero_weight = Weight::new(Decimal::ZERO).expect("zero");
        let mut weights = BTreeMap::new();
        weights.insert(market.code(), Decimal::ZERO);
        PortfolioLedger {
            run_id: backcraft_contracts::RunId::new("run-proj-constraints").expect("run"),
            model_ids: vec![plan.admissions[0].model_id.clone()],
            spec: PortfolioSpec {
                initial_cash: cash,
                assets: vec![PortfolioAssetSpec {
                    market: market.clone(),
                    max_weight: Weight::new(Decimal::ONE).expect("max"),
                }],
                risk: PortfolioRiskPolicy {
                    max_gross_exposure: Weight::new(Decimal::ONE).expect("gross"),
                    min_cash_weight: zero_weight,
                    drawdown_stop: zero_weight,
                },
                arbitration: ArbitrationPolicy::Priority,
            },
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            status: PortfolioStatus::Completed,
            status_reason: None,
            intents: Vec::new(),
            fills: Vec::new(),
            rejections: Vec::new(),
            marks: vec![PortfolioMarkRecord {
                event_seq: 1,
                time: plan.spec.range.end(),
                cash,
                position_value: zero_quote,
                gross_exposure_weight: zero_weight,
                equity: cash,
                peak_equity: cash,
                drawdown: zero_weight,
                stopped: false,
                weights,
            }],
            attribution: vec![PortfolioAttribution {
                market,
                strategy: StrategyKind::Other,
                realized_pnl: zero_signed,
                unrealized_pnl: zero_signed,
                fees: zero_quote,
                buy_notional: zero_quote,
                sell_notional: zero_quote,
                closed_trades: 0,
                max_weight_seen: zero_weight,
                exposure_seconds: 0,
            }],
            totals: PortfolioTotals {
                terminal_equity: cash,
                total_return: Decimal::ZERO,
                max_drawdown: zero_weight,
                turnover: Decimal::ZERO,
                total_fees: zero_quote,
                price_cost_drag: zero_signed,
                exposure_seconds: 0,
                rejected_signals: 0,
                rejection_reasons: BTreeMap::new(),
            },
            regime_observations: Vec::new(),
            last_event_seq: 1,
        }
    }

    #[test]
    fn summary_exposes_execution_constraints_and_deserializes_legacy_json() {
        let plan = test_plan();
        let ledger = test_ledger(&plan);
        let projected = build(&ledger, &plan).expect("build projection");
        assert_eq!(
            projected.summary.execution_constraints.fill_model,
            PortfolioFillModel::NextBarOpen
        );
        assert_eq!(
            projected
                .summary
                .execution_constraints
                .configured_latency_bars,
            0
        );
        assert!(
            !projected
                .summary
                .execution_constraints
                .passive_limit_supported
        );

        let mut legacy_json = serde_json::to_value(&projected.summary).expect("serialize");
        legacy_json
            .as_object_mut()
            .expect("object")
            .remove("execution_constraints");
        let legacy: PortfolioResultSummary =
            serde_json::from_value(legacy_json).expect("legacy summary must deserialize");
        assert_eq!(
            legacy.execution_constraints,
            PortfolioExecutionConstraints::current_v1()
        );
    }

    #[test]
    fn projection_rejects_plan_violating_shared_capital_constraints() {
        let mut plan = test_plan();
        let ledger = test_ledger(&plan);
        plan.spec.latency_ms = 500;
        assert!(matches!(
            build(&ledger, &plan),
            Err(LabError::DataCorrupt(msg)) if msg.contains("zero configured latency")
        ));
    }
}
