//! 1-call diagnostic digest and Bailey-López de Prado PSR/DSR overfitting guard.
//!
//! Purely derived from immutable `backcraft_contracts::*` ledger facts and exact decimal
//! arithmetic. Never imports `engine`, `strategy`, or `policy_engine`.

use crate::reporting::fill_price_cost_quote;
use backcraft_contracts::{
    AccountMark, AdmissionStatus, ContentHash, EpisodeRecord, EpisodeStatus, FillId, FillRecord,
    LabError, MarketId, MetricValue, ModelId, ModelLedger, ModelStatus, NullReason, OrderId,
    OrderStatus, PolicyRevisionRef, QuoteAmount, ReasonCode, RunBundle, RunId, SignedAmount,
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Schema identifier for [`RunDiagnosticDigest`].
pub const DIAGNOSTIC_DIGEST_SCHEMA_VERSION: &str = "spot-lab-diagnostic-digest-v1";

const MIN_RETURN_SAMPLES: usize = 5;
const MIN_STD_DEV: f64 = 1e-15;
const MIN_VARIANCE_DENOM: f64 = 1e-12;
const EULER_GAMMA: f64 = 0.577_215_664_901_532_9;
const BPS_PER_UNIT: i64 = 10_000;

/// Top-level 1-call diagnostic digest for a completed or partial run bundle.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunDiagnosticDigest {
    pub schema_version: String,
    pub run_id: RunId,
    pub input_digest: ContentHash,
    pub effective_trial_count: u32,
    pub models: Vec<ModelDiagnosticDigest>,
}

/// Complete diagnostic digest for one model ledger.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelDiagnosticDigest {
    pub model_id: ModelId,
    pub market: MarketId,
    pub policy_ref: Option<PolicyRevisionRef>,
    pub status: ModelStatus,
    pub cost_leakage: CostLeakageSummary,
    pub execution_funnel: ExecutionFunnelSummary,
    pub exit_efficiency: ExitEfficiencySummary,
    pub overfitting_guard: OverfittingGuardSummary,
    pub findings: Vec<DiagnosticFinding>,
}

/// Exact-decimal cost leakage and shadow return breakdown.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CostLeakageSummary {
    pub gross_price_pnl: SignedAmount,
    pub explicit_fees: QuoteAmount,
    pub embedded_price_cost_krw: SignedAmount,
    pub net_pnl: SignedAmount,
    pub total_cost_drag_krw: SignedAmount,
    pub cost_to_positive_gross_ratio: MetricValue,
    pub zero_cost_shadow_return: MetricValue,
}

/// Signal-to-fill execution funnel counts and conversion ratio.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecutionFunnelSummary {
    pub total_signals: u64,
    pub actionable_signals: u64,
    pub filled_orders: u64,
    pub volume_capped_orders: u64,
    pub passive_unpenetrated_orders: u64,
    pub passive_would_take_orders: u64,
    pub blocked_orders: u64,
    pub cancelled_or_expired_orders: u64,
    pub fill_conversion_ratio: MetricValue,
}

/// Exit capture and adverse excursion efficiency over non-artificial closed episodes.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExitEfficiencySummary {
    pub closed_strategy_episodes: u64,
    pub artificial_terminal_exits: u64,
    pub median_mfe_capture_ratio: MetricValue,
    pub profit_giveback_episodes: u64,
    pub profit_giveback_ratio: MetricValue,
    pub median_mae_to_initial_equity_bps: MetricValue,
}

/// Risk tier derived from the Deflated Sharpe Ratio (DSR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OverfitRiskLevel {
    InsufficientSample,
    Low,
    Moderate,
    High,
}

/// Bailey & López de Prado (2014) PSR/DSR overfitting guard statistics.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverfittingGuardSummary {
    pub return_sample_count: u64,
    pub effective_trial_count: u32,
    pub step_sharpe: MetricValue,
    pub return_skewness: MetricValue,
    pub return_kurtosis: MetricValue,
    pub expected_max_null_sharpe: MetricValue,
    pub psr: MetricValue,
    pub dsr: MetricValue,
    pub overfit_risk: OverfitRiskLevel,
}

/// Severity level for deterministic diagnostic findings.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Critical,
}

/// Closed vocabulary of deterministic rule-based diagnostic finding codes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiagnosticFindingCode {
    CostDominatesGrossEdge,
    HighPassiveMissRate,
    HighProfitGiveback,
    HighOverfitDeflation,
    NoActionableSignals,
    HighVolumeCapRate,
    HighBlockedOrderRate,
    InsufficientOverfitSample,
}

/// Deterministic rule-based diagnostic finding for a model ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticFinding {
    pub code: DiagnosticFindingCode,
    pub severity: DiagnosticSeverity,
    pub summary: String,
}

/// Build a 1-call diagnostic digest and PSR/DSR overfitting guard from an immutable [`RunBundle`].
///
/// # Errors
/// Returns [`LabError::InvalidConfig`] if `model_filter` names a model absent from `bundle.models`,
/// or an accounting/resource error if exact decimal aggregation overflows.
pub fn build_run_diagnostic_digest(
    bundle: &RunBundle,
    model_filter: Option<&ModelId>,
    trial_count: Option<u32>,
) -> Result<RunDiagnosticDigest, LabError> {
    let eligible_models_in_plan = u32::try_from(
        bundle
            .plan
            .admissions
            .iter()
            .filter(|admission| admission.status == AdmissionStatus::Eligible)
            .count(),
    )
    .unwrap_or(u32::MAX);
    let effective_trial_count = trial_count.unwrap_or(eligible_models_in_plan).max(1);

    let selected_models: Vec<&ModelLedger> = match model_filter {
        Some(id) => {
            let found = bundle
                .models
                .iter()
                .find(|model| &model.model_id == id)
                .ok_or_else(|| {
                    LabError::InvalidConfig(format!("model_filter '{id}' not found in run bundle"))
                })?;
            vec![found]
        }
        None => bundle.models.iter().collect(),
    };

    let models = selected_models
        .into_iter()
        .map(|model| build_model_digest(model, effective_trial_count))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(RunDiagnosticDigest {
        schema_version: DIAGNOSTIC_DIGEST_SCHEMA_VERSION.into(),
        run_id: bundle.manifest.run_id.clone(),
        input_digest: bundle.plan.input_digest.clone(),
        effective_trial_count,
        models,
    })
}

fn build_model_digest(
    model: &ModelLedger,
    effective_trial_count: u32,
) -> Result<ModelDiagnosticDigest, LabError> {
    let ordered_marks = chronological_marks(model);
    let initial_equity = ordered_marks.first().map(|mark| mark.equity.get());
    let cost_leakage = compute_cost_leakage(model, initial_equity)?;
    let execution_funnel = compute_execution_funnel(model);
    let exit_efficiency = compute_exit_efficiency(model);
    let overfitting_guard = compute_overfitting_guard(&ordered_marks, effective_trial_count);
    let findings = derive_findings(
        model.orders.len(),
        &cost_leakage,
        &execution_funnel,
        &exit_efficiency,
        &overfitting_guard,
    );

    Ok(ModelDiagnosticDigest {
        model_id: model.model_id.clone(),
        market: model.market.clone(),
        policy_ref: model.strategy.policy_ref().cloned(),
        status: model.status,
        cost_leakage,
        execution_funnel,
        exit_efficiency,
        overfitting_guard,
        findings,
    })
}

fn chronological_marks(model: &ModelLedger) -> Vec<&AccountMark> {
    let mut marks: Vec<&AccountMark> = model.account_marks.iter().collect();
    marks.sort_by_key(|mark| (mark.context.accounting_event_time, mark.context.event_seq));
    marks
}

fn compute_cost_leakage(
    model: &ModelLedger,
    initial_equity: Option<Decimal>,
) -> Result<CostLeakageSummary, LabError> {
    let explicit_fees_dec = checked_decimal_sum(model.fills.iter().map(|fill| fill.fee.get()))
        .ok_or_else(|| LabError::AccountingInvariant("explicit fee sum overflow".into()))?;
    let gross_price_pnl_dec = model
        .episodes
        .iter()
        .try_fold(Decimal::ZERO, |sum, episode| {
            episode
                .realized_price_pnl
                .get()
                .checked_add(episode.marked_unrealized.get())
                .and_then(|component| sum.checked_add(component))
        })
        .ok_or_else(|| LabError::AccountingInvariant("gross price PnL sum overflow".into()))?;
    let net_pnl_dec = gross_price_pnl_dec
        .checked_sub(explicit_fees_dec)
        .ok_or_else(|| LabError::AccountingInvariant("net PnL subtraction overflow".into()))?;
    let embedded_price_cost_dec = model.fills.iter().try_fold(Decimal::ZERO, |sum, fill| {
        fill_price_cost_quote(fill)?
            .get()
            .checked_add(sum)
            .ok_or_else(|| LabError::ResourceLimit("embedded price cost sum overflow".into()))
    })?;
    let total_cost_drag_dec = explicit_fees_dec
        .checked_add(embedded_price_cost_dec)
        .ok_or_else(|| LabError::AccountingInvariant("total cost drag sum overflow".into()))?;

    // Pre-cost gross edge restores embedded price costs that were already baked into fill prices.
    let pre_cost_gross_dec = gross_price_pnl_dec
        .checked_add(embedded_price_cost_dec)
        .ok_or_else(|| LabError::AccountingInvariant("pre-cost gross PnL sum overflow".into()))?;

    let cost_to_positive_gross_ratio = if pre_cost_gross_dec > Decimal::ZERO {
        ratio_decimal(total_cost_drag_dec, pre_cost_gross_dec)
    } else {
        MetricValue::null(NullReason::NoPositiveProfit)
    };

    let zero_cost_shadow_return = match initial_equity {
        None => MetricValue::null(NullReason::NoAccountMarks),
        Some(equity) if equity <= Decimal::ZERO => MetricValue::null(NullReason::ZeroDenominator),
        Some(equity) => ratio_decimal(pre_cost_gross_dec, equity),
    };

    Ok(CostLeakageSummary {
        gross_price_pnl: SignedAmount::new(gross_price_pnl_dec)?,
        explicit_fees: QuoteAmount::new(explicit_fees_dec)?,
        embedded_price_cost_krw: SignedAmount::new(embedded_price_cost_dec)?,
        net_pnl: SignedAmount::new(net_pnl_dec)?,
        total_cost_drag_krw: SignedAmount::new(total_cost_drag_dec)?,
        cost_to_positive_gross_ratio,
        zero_cost_shadow_return,
    })
}

fn compute_execution_funnel(model: &ModelLedger) -> ExecutionFunnelSummary {
    let total_signals = usize_u64(model.signals.len());
    let actionable_signals = usize_u64(
        model
            .signals
            .iter()
            .filter(|signal| signal.intended_side.is_some())
            .count(),
    );

    let volume_capped_event_ids: BTreeSet<&OrderId> = model
        .order_events
        .iter()
        .filter(|event| event.reason == ReasonCode::VolumeCap)
        .map(|event| &event.order_id)
        .collect();

    let mut filled_orders = 0_u64;
    let mut volume_capped_orders = 0_u64;
    let mut passive_unpenetrated_orders = 0_u64;
    let mut passive_would_take_orders = 0_u64;
    let mut blocked_orders = 0_u64;
    let mut cancelled_or_expired_orders = 0_u64;

    for order in &model.orders {
        if matches!(
            order.status,
            OrderStatus::Filled | OrderStatus::PartiallyFilled
        ) || order.cumulative_filled_qty.get() > Decimal::ZERO
        {
            filled_orders = filled_orders.saturating_add(1);
        }
        if order.reason == ReasonCode::VolumeCap
            || volume_capped_event_ids.contains(&order.order_id)
        {
            volume_capped_orders = volume_capped_orders.saturating_add(1);
        }
        if order.reason == ReasonCode::PassiveNotPenetrated {
            passive_unpenetrated_orders = passive_unpenetrated_orders.saturating_add(1);
        }
        if order.reason == ReasonCode::WouldTakeOrUnknown {
            passive_would_take_orders = passive_would_take_orders.saturating_add(1);
        }
        if matches!(
            order.reason,
            ReasonCode::CapitalBlocked
                | ReasonCode::RuleBlocked
                | ReasonCode::QuantityRoundedToZero
        ) {
            blocked_orders = blocked_orders.saturating_add(1);
        }
        if matches!(order.status, OrderStatus::Cancelled | OrderStatus::Expired) {
            cancelled_or_expired_orders = cancelled_or_expired_orders.saturating_add(1);
        }
    }

    let fill_conversion_ratio = if actionable_signals == 0 {
        MetricValue::null(NullReason::ZeroDenominator)
    } else {
        MetricValue::value(u64_f64(filled_orders) / u64_f64(actionable_signals))
    };

    ExecutionFunnelSummary {
        total_signals,
        actionable_signals,
        filled_orders,
        volume_capped_orders,
        passive_unpenetrated_orders,
        passive_would_take_orders,
        blocked_orders,
        cancelled_or_expired_orders,
        fill_conversion_ratio,
    }
}

fn compute_exit_efficiency(model: &ModelLedger) -> ExitEfficiencySummary {
    let fills_by_id: BTreeMap<&FillId, &FillRecord> = model
        .fills
        .iter()
        .map(|fill| (&fill.fill_id, fill))
        .collect();

    let mut closed_strategy_episodes = 0_u64;
    let mut artificial_terminal_exits = 0_u64;
    let mut profit_giveback_episodes = 0_u64;
    let mut mfe_capture_ratios: Vec<f64> = Vec::new();
    let mut mae_bps_samples: Vec<f64> = Vec::new();
    let bps_scale = Decimal::from(BPS_PER_UNIT);

    for episode in &model.episodes {
        if episode.status != EpisodeStatus::Closed {
            continue;
        }
        if is_artificial_terminal_exit(episode, &fills_by_id) {
            artificial_terminal_exits = artificial_terminal_exits.saturating_add(1);
            continue;
        }

        closed_strategy_episodes = closed_strategy_episodes.saturating_add(1);

        if episode.mfe_amount.get() > Decimal::ZERO
            && let Some(capture) = episode
                .net_realized
                .get()
                .checked_div(episode.mfe_amount.get())
                .and_then(decimal_f64)
        {
            mfe_capture_ratios.push(capture);
        }

        if episode.mfe_amount.get() > episode.fees.get()
            && episode.net_realized.get() < Decimal::ZERO
        {
            profit_giveback_episodes = profit_giveback_episodes.saturating_add(1);
        }

        if episode.start_equity.get() > Decimal::ZERO
            && let Some(mae_bps) = episode
                .mae_amount
                .get()
                .checked_div(episode.start_equity.get())
                .and_then(|fraction| fraction.checked_mul(bps_scale))
                .and_then(decimal_f64)
        {
            mae_bps_samples.push(mae_bps);
        }
    }

    let median_mfe_capture_ratio = median(&mfe_capture_ratios, NullReason::InsufficientSamples);
    let profit_giveback_ratio = if closed_strategy_episodes == 0 {
        MetricValue::null(NullReason::NoClosedEpisodes)
    } else {
        MetricValue::value(u64_f64(profit_giveback_episodes) / u64_f64(closed_strategy_episodes))
    };
    let median_mae_to_initial_equity_bps = if closed_strategy_episodes == 0 {
        MetricValue::null(NullReason::NoClosedEpisodes)
    } else {
        median(&mae_bps_samples, NullReason::InsufficientSamples)
    };

    ExitEfficiencySummary {
        closed_strategy_episodes,
        artificial_terminal_exits,
        median_mfe_capture_ratio,
        profit_giveback_episodes,
        profit_giveback_ratio,
        median_mae_to_initial_equity_bps,
    }
}

fn is_artificial_terminal_exit(
    episode: &EpisodeRecord,
    fills_by_id: &BTreeMap<&FillId, &FillRecord>,
) -> bool {
    episode
        .fill_ids
        .last()
        .and_then(|fill_id| fills_by_id.get(fill_id))
        .map_or(
            episode.exit_reason == Some(ReasonCode::ArtificialTerminalExit),
            |fill| fill.artificial_terminal_exit,
        )
}

fn compute_overfitting_guard(
    ordered_marks: &[&AccountMark],
    effective_trial_count: u32,
) -> OverfittingGuardSummary {
    let returns: Vec<f64> = ordered_marks
        .windows(2)
        .filter_map(|pair| {
            let prev = decimal_f64(pair[0].equity.get())?;
            let curr = decimal_f64(pair[1].equity.get())?;
            (prev > 0.0).then_some((curr - prev) / prev)
        })
        .collect();

    let n_usize = returns.len();
    let return_sample_count = usize_u64(n_usize);

    if n_usize < MIN_RETURN_SAMPLES {
        return insufficient_overfit_summary(return_sample_count, effective_trial_count);
    }

    let n = usize_f64(n_usize);
    let mean = returns.iter().sum::<f64>() / n;
    let sum_sq = returns
        .iter()
        .map(|value| {
            let diff = *value - mean;
            diff * diff
        })
        .sum::<f64>();
    let sample_var = sum_sq / (n - 1.0);
    let sample_std = sample_var.sqrt();

    if !sample_std.is_finite() || sample_std <= MIN_STD_DEV {
        return insufficient_overfit_summary(return_sample_count, effective_trial_count);
    }

    let m2 = sum_sq / n;
    let m3 = returns
        .iter()
        .map(|value| (*value - mean).powi(3))
        .sum::<f64>()
        / n;
    let m4 = returns
        .iter()
        .map(|value| (*value - mean).powi(4))
        .sum::<f64>()
        / n;

    let sr = mean / sample_std;
    let gamma_3 = m3 / m2.powf(1.5);
    let gamma_4 = m4 / (m2 * m2);

    let sr_0 = expected_max_null_sharpe(effective_trial_count, n);
    let denom_sq = 1.0 - gamma_3 * sr + ((gamma_4 - 1.0) / 4.0) * sr * sr;

    let (psr, dsr) = if !denom_sq.is_finite() || denom_sq <= MIN_VARIANCE_DENOM {
        (
            MetricValue::null(NullReason::NonFiniteResult),
            MetricValue::null(NullReason::NonFiniteResult),
        )
    } else {
        let scale = (n - 1.0).sqrt() / denom_sq.sqrt();
        let psr_z = sr * scale;
        let deflated_z = (sr - sr_0) * scale;
        (
            MetricValue::value(normal_cdf(psr_z)),
            MetricValue::value(normal_cdf(deflated_z)),
        )
    };

    let overfit_risk = match dsr.value {
        None => OverfitRiskLevel::InsufficientSample,
        Some(value) if value >= 0.95 => OverfitRiskLevel::Low,
        Some(value) if value >= 0.50 => OverfitRiskLevel::Moderate,
        Some(_) => OverfitRiskLevel::High,
    };

    OverfittingGuardSummary {
        return_sample_count,
        effective_trial_count,
        step_sharpe: MetricValue::value(sr),
        return_skewness: MetricValue::value(gamma_3),
        return_kurtosis: MetricValue::value(gamma_4),
        expected_max_null_sharpe: MetricValue::value(sr_0),
        psr,
        dsr,
        overfit_risk,
    }
}

const fn insufficient_overfit_summary(
    return_sample_count: u64,
    effective_trial_count: u32,
) -> OverfittingGuardSummary {
    OverfittingGuardSummary {
        return_sample_count,
        effective_trial_count,
        step_sharpe: MetricValue::null(NullReason::InsufficientSamples),
        return_skewness: MetricValue::null(NullReason::InsufficientSamples),
        return_kurtosis: MetricValue::null(NullReason::InsufficientSamples),
        expected_max_null_sharpe: MetricValue::null(NullReason::InsufficientSamples),
        psr: MetricValue::null(NullReason::InsufficientSamples),
        dsr: MetricValue::null(NullReason::InsufficientSamples),
        overfit_risk: OverfitRiskLevel::InsufficientSample,
    }
}

fn expected_max_null_sharpe(effective_trial_count: u32, n: f64) -> f64 {
    if effective_trial_count <= 1 {
        return 0.0;
    }
    let trials = f64::from(effective_trial_count);
    let p1 = 1.0 - 1.0 / trials;
    let p2 = 1.0 - 1.0 / (trials * std::f64::consts::E);
    let z1 = normal_inv_cdf(p1);
    let z2 = normal_inv_cdf(p2);
    (1.0 / (n - 1.0)).sqrt() * ((1.0 - EULER_GAMMA) * z1 + EULER_GAMMA * z2)
}

fn derive_findings(
    total_orders: usize,
    cost: &CostLeakageSummary,
    funnel: &ExecutionFunnelSummary,
    exit: &ExitEfficiencySummary,
    overfit: &OverfittingGuardSummary,
) -> Vec<DiagnosticFinding> {
    let mut findings = Vec::new();
    push_cost_and_exit_findings(&mut findings, cost, exit);
    push_execution_findings(&mut findings, total_orders, funnel);
    push_overfit_findings(&mut findings, overfit);
    findings
}

fn push_cost_and_exit_findings(
    findings: &mut Vec<DiagnosticFinding>,
    cost: &CostLeakageSummary,
    exit: &ExitEfficiencySummary,
) {
    if let Some(ratio) = cost.cost_to_positive_gross_ratio.value
        && ratio >= 0.50
    {
        let severity = if ratio >= 1.0 {
            DiagnosticSeverity::Critical
        } else {
            DiagnosticSeverity::Warning
        };
        findings.push(DiagnosticFinding {
            code: DiagnosticFindingCode::CostDominatesGrossEdge,
            severity,
            summary: format!(
                "Total cost drag ({} KRW) consumed {:.1}% of positive pre-cost gross edge.",
                cost.total_cost_drag_krw.get(),
                ratio * 100.0
            ),
        });
    }

    if exit.profit_giveback_episodes > 0
        && let Some(ratio) = exit.profit_giveback_ratio.value
        && ratio >= 0.30
    {
        let severity = if ratio >= 0.50 {
            DiagnosticSeverity::Critical
        } else {
            DiagnosticSeverity::Warning
        };
        findings.push(DiagnosticFinding {
            code: DiagnosticFindingCode::HighProfitGiveback,
            severity,
            summary: format!(
                "{}/{} closed strategy episodes ({:.1}%) had MFE exceeding fees but closed negative.",
                exit.profit_giveback_episodes,
                exit.closed_strategy_episodes,
                ratio * 100.0
            ),
        });
    }
}

fn push_execution_findings(
    findings: &mut Vec<DiagnosticFinding>,
    total_orders: usize,
    funnel: &ExecutionFunnelSummary,
) {
    if funnel.actionable_signals == 0 {
        findings.push(DiagnosticFinding {
            code: DiagnosticFindingCode::NoActionableSignals,
            severity: DiagnosticSeverity::Warning,
            summary: format!(
                "Zero actionable signals out of {} total signals.",
                funnel.total_signals
            ),
        });
    }

    if total_orders == 0 {
        return;
    }

    let total_orders_f = usize_f64(total_orders);
    let passive_misses = funnel
        .passive_unpenetrated_orders
        .saturating_add(funnel.passive_would_take_orders);
    let passive_miss_rate = u64_f64(passive_misses) / total_orders_f;
    if passive_misses > 0 && passive_miss_rate >= 0.50 {
        findings.push(DiagnosticFinding {
            code: DiagnosticFindingCode::HighPassiveMissRate,
            severity: DiagnosticSeverity::Warning,
            summary: format!(
                "Passive order miss rate is {:.1}% ({passive_misses}/{total_orders} orders unpenetrated or would-take).",
                passive_miss_rate * 100.0
            ),
        });
    }

    let volume_cap_rate = u64_f64(funnel.volume_capped_orders) / total_orders_f;
    if funnel.volume_capped_orders > 0 && volume_cap_rate >= 0.25 {
        findings.push(DiagnosticFinding {
            code: DiagnosticFindingCode::HighVolumeCapRate,
            severity: DiagnosticSeverity::Warning,
            summary: format!(
                "Volume cap affected {:.1}% ({}/{total_orders}) of orders.",
                volume_cap_rate * 100.0,
                funnel.volume_capped_orders
            ),
        });
    }

    let blocked_rate = u64_f64(funnel.blocked_orders) / total_orders_f;
    if funnel.blocked_orders > 0 && blocked_rate >= 0.25 {
        findings.push(DiagnosticFinding {
            code: DiagnosticFindingCode::HighBlockedOrderRate,
            severity: DiagnosticSeverity::Warning,
            summary: format!(
                "Blocked orders represent {:.1}% ({}/{total_orders}) of orders.",
                blocked_rate * 100.0,
                funnel.blocked_orders
            ),
        });
    }
}

fn push_overfit_findings(findings: &mut Vec<DiagnosticFinding>, overfit: &OverfittingGuardSummary) {
    match overfit.overfit_risk {
        OverfitRiskLevel::High => {
            findings.push(DiagnosticFinding {
                code: DiagnosticFindingCode::HighOverfitDeflation,
                severity: DiagnosticSeverity::Critical,
                summary: format!(
                    "Deflated Sharpe Ratio ({:.3}) indicates high multiple-testing overfitting risk across {} trial(s).",
                    overfit.dsr.value.unwrap_or(0.0),
                    overfit.effective_trial_count
                ),
            });
        }
        OverfitRiskLevel::Moderate => {
            if let (Some(psr), Some(dsr)) = (overfit.psr.value, overfit.dsr.value)
                && overfit.effective_trial_count > 1
                && (psr - dsr) >= 0.15
            {
                findings.push(DiagnosticFinding {
                    code: DiagnosticFindingCode::HighOverfitDeflation,
                    severity: DiagnosticSeverity::Warning,
                    summary: format!(
                        "Multi-trial deflation lowered Sharpe confidence from PSR={psr:.3} to DSR={dsr:.3} across {} trials.",
                        overfit.effective_trial_count
                    ),
                });
            }
        }
        OverfitRiskLevel::InsufficientSample => {
            findings.push(DiagnosticFinding {
                code: DiagnosticFindingCode::InsufficientOverfitSample,
                severity: DiagnosticSeverity::Info,
                summary: format!(
                    "Overfitting guard requires at least {MIN_RETURN_SAMPLES} non-constant return steps (observed {}).",
                    overfit.return_sample_count
                ),
            });
        }
        OverfitRiskLevel::Low => {}
    }
}

/// Standard normal cumulative distribution function `Phi(x)` in pure Rust.
///
/// Uses the positive-term confluent series for `erf` on `|x| / sqrt(2) <= 2.5`
/// and Laplace's continued fraction for `erfc` in the tails, achieving `< 1e-14`
/// accuracy across the finite `f64` domain without external dependencies.
#[must_use]
pub fn normal_cdf(x: f64) -> f64 {
    if x.is_nan() {
        return f64::NAN;
    }
    if x == f64::INFINITY {
        return 1.0;
    }
    if x == f64::NEG_INFINITY {
        return 0.0;
    }
    let z = x.abs() * std::f64::consts::FRAC_1_SQRT_2;
    if z <= 2.5 {
        let erf_z = erf_positive_series(z);
        if x >= 0.0 {
            f64::midpoint(1.0, erf_z)
        } else {
            0.5 * (1.0 - erf_z)
        }
    } else {
        let erfc_z = erfc_continued_fraction(z);
        if x >= 0.0 {
            1.0 - 0.5 * erfc_z
        } else {
            0.5 * erfc_z
        }
    }
}

fn erf_positive_series(z: f64) -> f64 {
    // erf(z) = (2 / sqrt(pi)) * exp(-z^2) * sum_{k=0..} (2^k * z^(2k+1)) / (2k+1)!!
    // All terms are strictly positive for z >= 0, eliminating catastrophic cancellation.
    let two_z2 = 2.0 * z * z;
    let mut term = z;
    let mut sum = z;
    for k in 1_u32..=80 {
        term *= two_z2 / f64::from(2 * k + 1);
        sum += term;
        if term <= sum * f64::EPSILON {
            break;
        }
    }
    (std::f64::consts::FRAC_2_SQRT_PI * (-z * z).exp() * sum).min(1.0)
}

fn erfc_continued_fraction(z: f64) -> f64 {
    // Laplace continued fraction for erfc(z) valid for z > 2.5.
    let mut cf = 0.0_f64;
    for m in (1_u32..=64).rev() {
        cf = (0.5 * f64::from(m)) / (z + cf);
    }
    let factor = (-z * z).exp();
    if factor == 0.0 {
        0.0
    } else {
        factor / (std::f64::consts::PI.sqrt() * (z + cf))
    }
}

/// Inverse standard normal CDF (`Phi^{-1}(p)`) using Acklam's rational approximation
/// refined by one Newton-Raphson step (accuracy `< 1e-12`, pure Rust).
#[must_use]
pub fn normal_inv_cdf(p: f64) -> f64 {
    const A: [f64; 6] = [
        -3.969_683_028_665_376e+01,
        2.209_460_984_245_205e+02,
        -2.759_285_104_469_687e+02,
        1.383_577_518_672_69e+02,
        -3.066_479_806_614_716e+01,
        2.506_628_277_459_239e+00,
    ];
    const B: [f64; 5] = [
        -5.447_609_879_822_406e+01,
        1.615_858_368_580_409e+02,
        -1.556_989_798_598_866e+02,
        6.680_131_188_771_972e+01,
        -1.328_068_155_288_572e+01,
    ];
    const C: [f64; 6] = [
        -7.784_894_002_430_293e-03,
        -3.223_964_580_411_365e-01,
        -2.400_758_277_161_838e+00,
        -2.549_732_539_343_734e+00,
        4.374_664_141_464_968e+00,
        2.938_163_982_698_783e+00,
    ];
    const D: [f64; 4] = [
        7.784_695_709_041_462e-03,
        3.224_671_290_700_398e-01,
        2.445_134_137_142_996e+00,
        3.754_408_661_907_416e+00,
    ];
    const P_LOW: f64 = 0.02425;
    const P_HIGH: f64 = 1.0 - P_LOW;

    if p.is_nan() {
        return f64::NAN;
    }
    if p <= 0.0 {
        return f64::NEG_INFINITY;
    }
    if p >= 1.0 {
        return f64::INFINITY;
    }

    let x0 = if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        let num = (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q) + C[5];
        let den = ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q) + 1.0;
        num / den
    } else if p <= P_HIGH {
        let q = p - 0.5;
        let r = q * q;
        let num = ((((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r) + A[5]) * q;
        let den = (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r) + 1.0;
        num / den
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        let num = (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q) + C[5];
        let den = ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q) + 1.0;
        -(num / den)
    };

    // One Newton refinement step upgrades Acklam's ~1.15e-9 error to machine precision.
    let pdf = (-0.5 * x0 * x0).exp() / (2.0 * std::f64::consts::PI).sqrt();
    if pdf > 0.0 {
        let err = normal_cdf(x0) - p;
        x0 - err / pdf
    } else {
        x0
    }
}

fn median(values: &[f64], empty: NullReason) -> MetricValue {
    if values.is_empty() {
        return MetricValue::null(empty);
    }
    let mut ordered = values.to_vec();
    ordered.sort_by(f64::total_cmp);
    let mid = ordered.len() / 2;
    let value = if ordered.len() % 2 == 1 {
        ordered[mid]
    } else {
        f64::midpoint(ordered[mid - 1], ordered[mid])
    };
    MetricValue::value(value)
}

fn ratio_decimal(numerator: Decimal, denominator: Decimal) -> MetricValue {
    if denominator == Decimal::ZERO {
        return MetricValue::null(NullReason::ZeroDenominator);
    }
    let Some(ratio) = numerator.checked_div(denominator) else {
        return MetricValue::null(NullReason::NonFiniteResult);
    };
    decimal_f64(ratio).map_or_else(
        || MetricValue::null(NullReason::NonFiniteResult),
        MetricValue::value,
    )
}

fn checked_decimal_sum(values: impl IntoIterator<Item = Decimal>) -> Option<Decimal> {
    values
        .into_iter()
        .try_fold(Decimal::ZERO, Decimal::checked_add)
}

fn decimal_f64(value: Decimal) -> Option<f64> {
    value.to_f64().filter(|number| number.is_finite())
}

fn usize_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[allow(
    clippy::cast_precision_loss,
    reason = "bounded diagnostic sample counts convert safely to f64"
)]
const fn usize_f64(value: usize) -> f64 {
    value as f64
}

#[allow(
    clippy::cast_precision_loss,
    reason = "bounded diagnostic order and signal counts convert safely to f64"
)]
const fn u64_f64(value: u64) -> f64 {
    value as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        AccountState, AssetQuantity, BasisPoints, CandleInterval, CostPolicy, EventContext,
        EvidenceUnavailablePolicy, ExecutionPolicy, ExperimentSpec, FillTiming, INDICATOR_VERSION,
        IndicatorSnapshot, JobId, MarkKind, MarketDataOrigin, MarketRuleSnapshot, ModelAdmission,
        ObservationId, OrderRecord, PitPolicy, PlanId, PositionState, PriceKrw, ReportClock,
        ResolvedPlan, RuleProvenance, RuleSnapshotId, RunManifest, SCHEMA_VERSION, Side, SignalId,
        SignalOutcome, SignalRecord, SimulatedOrderType, StrategyKind, StrategySpec,
        TerminalPolicy, TickBand, UtcRange, UtcTimestamp, Weight,
    };

    fn dec(value: &str) -> Result<Decimal, LabError> {
        value
            .parse::<Decimal>()
            .map_err(|err| LabError::ContractParse(err.to_string()))
    }

    fn quote(value: &str) -> Result<QuoteAmount, LabError> {
        QuoteAmount::new(dec(value)?)
    }

    fn signed(value: &str) -> Result<SignedAmount, LabError> {
        SignedAmount::new(dec(value)?)
    }

    fn qty(value: &str) -> Result<AssetQuantity, LabError> {
        AssetQuantity::new(dec(value)?)
    }

    fn price(value: &str) -> Result<PriceKrw, LabError> {
        PriceKrw::new(dec(value)?)
    }

    fn bps(value: &str) -> Result<BasisPoints, LabError> {
        BasisPoints::new(dec(value)?)
    }

    fn weight(value: &str) -> Result<Weight, LabError> {
        Weight::new(dec(value)?)
    }

    fn ts(value: &str) -> Result<UtcTimestamp, LabError> {
        UtcTimestamp::parse_rfc3339(value)
    }

    struct TestScope {
        run_id: RunId,
        model_id: ModelId,
        market: MarketId,
    }

    impl TestScope {
        fn new(model: &str) -> Result<Self, LabError> {
            Ok(Self {
                run_id: RunId::new("run-diag-001")?,
                model_id: ModelId::new(model)?,
                market: MarketId::parse_upbit("KRW-BTC")?,
            })
        }

        fn context(&self, event_seq: u64, at: &str) -> Result<EventContext, LabError> {
            Ok(EventContext {
                run_id: self.run_id.clone(),
                model_id: self.model_id.clone(),
                market: self.market.clone(),
                event_seq,
                accounting_event_time: ts(at)?,
            })
        }

        fn empty_ledger(&self) -> ModelLedger {
            ModelLedger {
                model_id: self.model_id.clone(),
                market: self.market.clone(),
                strategy: StrategySpec::BuyAndHold.into(),
                status: ModelStatus::Completed,
                status_reason: None,
                signals: Vec::new(),
                orders: Vec::new(),
                order_events: Vec::new(),
                fills: Vec::new(),
                episodes: Vec::new(),
                account_marks: Vec::new(),
                last_event_seq: 0,
            }
        }
    }

    fn make_mark(
        scope: &TestScope,
        event_seq: u64,
        at: &str,
        equity_str: &str,
    ) -> Result<AccountMark, LabError> {
        let eq = quote(equity_str)?;
        Ok(AccountMark {
            context: scope.context(event_seq, at)?,
            kind: MarkKind::ExecutionClose,
            state: AccountState {
                cash_total: eq,
                cash_free: eq,
                cash_reserved: quote("0")?,
                qty: qty("0")?,
                price_basis: quote("0")?,
                gross_realized: signed("0")?,
                cumulative_fees: quote("0")?,
            },
            mark_price: price("100")?,
            source_bar_id: ObservationId::from_seed(&format!("bar-{event_seq}")),
            position_value: quote("0")?,
            gross_unrealized: signed("0")?,
            equity: eq,
            target_weight: weight("0")?,
            actual_weight: weight("0")?,
            peak_equity: eq,
            drawdown: weight("0")?,
        })
    }

    fn make_signal(
        scope: &TestScope,
        event_seq: u64,
        id: &str,
        at: &str,
        intended_side: Option<Side>,
        outcome: SignalOutcome,
    ) -> Result<SignalRecord, LabError> {
        let when = ts(at)?;
        Ok(SignalRecord {
            context: scope.context(event_seq, at)?,
            signal_id: SignalId::new(id)?,
            strategy: StrategyKind::BuyAndHold,
            strategy_version: "bh-v1".into(),
            policy_ref: None,
            policy_trace: None,
            decision_trace: None,
            actual_weight_at_decision: None,
            source_bar_ids: vec![ObservationId::from_seed(id)],
            signal_time: when,
            decision_available_at: when,
            valid_until: when,
            state_before: PositionState::Cash,
            state_after: PositionState::Long,
            raw_target_weight: weight("1")?,
            constrained_target_weight: weight("1")?,
            intended_side,
            reasons: vec![ReasonCode::BandEntry],
            indicators: IndicatorSnapshot {
                version: INDICATOR_VERSION.into(),
                ema: None,
                bar_sigma: None,
                annual_vol: None,
                rsi: None,
                entry_high: None,
                exit_low: None,
                completed_bars_seen: 1,
                policy_values: Vec::new(),
            },
            evidence_effect: None,
            outcome,
        })
    }

    struct OrderSpec<'a> {
        seq: u64,
        order_id: &'a str,
        signal_id: &'a str,
        at: &'a str,
        filled_qty: &'a str,
        status: OrderStatus,
        reason: ReasonCode,
    }

    fn make_order(scope: &TestScope, order: &OrderSpec<'_>) -> Result<OrderRecord, LabError> {
        let when = ts(order.at)?;
        Ok(OrderRecord {
            context: scope.context(order.seq, order.at)?,
            order_id: OrderId::new(order.order_id)?,
            parent_signal_id: SignalId::new(order.signal_id)?,
            episode_id: None,
            side: Side::Buy,
            order_type: SimulatedOrderType::Market,
            requested_price: None,
            requested_qty: qty("10")?,
            created_at: when,
            effective_at: when,
            expires_at: when,
            rule_snapshot_id: RuleSnapshotId::new("rule-diag")?,
            policy_version: "next-open-v1".into(),
            reserved_cash: quote("0")?,
            cumulative_filled_qty: qty(order.filled_qty)?,
            status: order.status,
            reason: order.reason,
            order_origin: "SIMULATED".into(),
        })
    }

    struct FillSpec<'a> {
        seq: u64,
        fill_id: &'a str,
        order_id: &'a str,
        episode_id: &'a str,
        side: Side,
        fill_price: &'a str,
        fill_qty: &'a str,
        fee_krw: &'a str,
        price_cost_per_unit: &'a str,
        artificial_terminal_exit: bool,
    }

    fn make_fill(scope: &TestScope, fill: &FillSpec<'_>) -> Result<FillRecord, LabError> {
        let when = ts("2025-01-01T02:00:00Z")?;
        let p = price(fill.fill_price)?;
        let q = qty(fill.fill_qty)?;
        let notional = QuoteAmount::new(p.get() * q.get())?;
        Ok(FillRecord {
            context: scope.context(fill.seq, "2025-01-01T02:00:00Z")?,
            fill_id: FillId::new(fill.fill_id)?,
            order_id: OrderId::new(fill.order_id)?,
            episode_id: backcraft_contracts::EpisodeId::new(fill.episode_id)?,
            side: fill.side,
            price: p,
            qty: q,
            notional,
            fee: quote(fill.fee_krw)?,
            fee_bps: bps("10")?,
            fee_currency: "KRW".into(),
            timing: FillTiming::Exact { at: when },
            source_bar_id: ObservationId::from_seed("exec-bar"),
            liquidity_source_bar_id: ObservationId::from_seed("liq-bar"),
            liquidity_source_close_time: when,
            decision_reference: p,
            bar_open_proxy: p,
            arrival_mid: None,
            arrival_mid_null_reason: "DATA_NOT_CAPTURED".into(),
            adverse_slippage_bps: signed("0")?,
            price_cost_attribution: signed(fill.price_cost_per_unit)?,
            liquidity_role_assumption: "TAKER_SCENARIO".into(),
            execution_origin: "SIMULATED_ONLY".into(),
            fill_observed: false,
            model_version: "execution-v1".into(),
            artificial_terminal_exit: fill.artificial_terminal_exit,
            cost_provenance: None,
            accounting_mark_seq: fill.seq + 1,
        })
    }

    struct EpisodeSpec<'a> {
        episode_id: &'a str,
        fill_ids: &'a [&'a str],
        realized_price_pnl: &'a str,
        fees: &'a str,
        net_realized: &'a str,
        start_equity: &'a str,
        adverse_excursion: &'a str,
        favorable_excursion: &'a str,
        exit_reason: Option<ReasonCode>,
    }

    fn make_episode(scope: &TestScope, spec: &EpisodeSpec<'_>) -> Result<EpisodeRecord, LabError> {
        let fills = spec
            .fill_ids
            .iter()
            .map(|id| FillId::new(*id))
            .collect::<Result<Vec<_>, _>>()?;
        let start_eq = quote(spec.start_equity)?;
        let adverse = signed(spec.adverse_excursion)?;
        let favorable = signed(spec.favorable_excursion)?;
        Ok(EpisodeRecord {
            episode_id: backcraft_contracts::EpisodeId::new(spec.episode_id)?,
            run_id: scope.run_id.clone(),
            model_id: scope.model_id.clone(),
            market: scope.market.clone(),
            status: EpisodeStatus::Closed,
            opened_at: ts("2025-01-01T01:00:00Z")?,
            closed_at: Some(ts("2025-01-01T02:00:00Z")?),
            fill_ids: fills,
            order_ids: Vec::new(),
            buy_vwap: price("100")?,
            sell_vwap: Some(price("108")?),
            max_qty: qty("10")?,
            time_weighted_avg_qty: qty("10")?,
            holding_seconds: 3600,
            realized_price_pnl: signed(spec.realized_price_pnl)?,
            fees: quote(spec.fees)?,
            net_realized: signed(spec.net_realized)?,
            residual_basis: quote("0")?,
            residual_qty: qty("0")?,
            marked_unrealized: signed("0")?,
            exit_reason: spec.exit_reason,
            start_equity: start_eq,
            mae_amount: adverse,
            mfe_amount: favorable,
            mae_pct_of_start_equity: SignedAmount::new(adverse.get() / start_eq.get())?,
            mfe_pct_of_start_equity: SignedAmount::new(favorable.get() / start_eq.get())?,
            time_to_mae_seconds: 600,
            time_to_mfe_seconds: 1800,
            sampling_definition: "test".into(),
            exit_peak_giveback: quote("0")?,
        })
    }

    fn make_spec(market: &MarketId) -> Result<ExperimentSpec, LabError> {
        let range = UtcRange::new(ts("2025-01-01T00:00:00Z")?, ts("2025-01-02T00:00:00Z")?)?;
        Ok(ExperimentSpec {
            schema_version: SCHEMA_VERSION.into(),
            dataset_ids: vec![backcraft_contracts::DatasetId::from_seed("diag-ds")],
            markets: vec![market.clone()],
            range,
            strategies: vec![StrategySpec::BuyAndHold],
            policy_selections: Vec::new(),
            causal_execution: None,
            capital_mode: None,
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            initial_cash: quote("10000")?,
            costs: CostPolicy {
                buy_fee_bps: bps("10")?,
                sell_fee_bps: bps("10")?,
                maker_fee_bps: bps("5")?,
                half_spread_bps: bps("0")?,
                slippage_bps: bps("0")?,
                impact_bps: bps("0")?,
                assumption_label: "diag-test".into(),
                dynamic: None,
            },
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: weight("1")?,
            },
            protection: None,
            market_rules: MarketRuleSnapshot {
                id: RuleSnapshotId::new("rule-diag")?,
                provenance: RuleProvenance::ExplicitScenario,
                valid_range: range,
                observed_at: ts("2025-01-01T00:00:00Z")?,
                source_refs: vec!["synthetic://diag".into()],
                assumption_label: "diag-test".into(),
                min_notional: quote("1")?,
                quantity_step: qty("0.01")?,
                ticks: vec![TickBand {
                    lower_bound: quote("0")?,
                    tick: price("1")?,
                }],
                fee_schedule: None,
                trading_state: None,
                maintenance_windows: Vec::new(),
            },
            market_rules_history: Vec::new(),
            terminal_policy: TerminalPolicy::MarkToMarket,
            evidence_snapshot_id: None,
            pit_policy: PitPolicy::StrictPit,
            evidence_unavailable: EvidenceUnavailablePolicy::CashWithMatchedControl,
            report_clock: ReportClock {
                timezone: "UTC".into(),
                min_annualization_days: 1,
                risk_free_annual: 0.0,
            },
            seed: 42,
        })
    }

    fn make_bundle(models: Vec<ModelLedger>, eligible_count: usize) -> Result<RunBundle, LabError> {
        let run_id = RunId::new("run-diag-001")?;
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let spec = make_spec(&market)?;
        let digest = ContentHash::of_bytes(b"diag-fixture");
        let admissions = (0..eligible_count)
            .map(|idx| {
                Ok(ModelAdmission {
                    model_id: ModelId::new(format!("model-{idx}"))?,
                    market: market.clone(),
                    strategy: StrategyKind::BuyAndHold,
                    policy_ref: None,
                    status: AdmissionStatus::Eligible,
                    reasons: Vec::new(),
                })
            })
            .collect::<Result<Vec<_>, LabError>>()?;

        Ok(RunBundle {
            manifest: RunManifest {
                schema_version: "1.0".into(),
                run_id,
                job_id: JobId::new("job-diag")?,
                attempt_id: backcraft_contracts::AttemptId::new("attempt-diag")?,
                created_at: ts("2025-01-02T00:00:00Z")?,
                code_revision: None,
                source_digest: digest.clone(),
                lockfile_digest: digest.clone(),
                toolchain: "1.98.0".into(),
                engine_version: "engine-v2".into(),
                indicator_version: INDICATOR_VERSION.into(),
                rounding_version: "rounding-v2".into(),
                mode: "BACKTEST".into(),
                historical_availability_model: "STRICT_PIT".into(),
                execution_origin: "SIMULATED_ONLY".into(),
                fill_observed: false,
                origin: MarketDataOrigin::SyntheticTestOnly,
                numeric_tolerance: "0.00000001".into(),
                metric_tolerance: 1e-9,
                start_policy: "CASH".into(),
                account_mode: "INDEPENDENT_MODELS".into(),
                assumptions: Vec::new(),
            },
            plan: ResolvedPlan {
                id: PlanId::new("plan-diag")?,
                spec,
                config_digest: digest.clone(),
                input_digest: digest.clone(),
                dataset_digests: Vec::new(),
                evidence_digest: None,
                admissions,
                policy_revisions: Vec::new(),
                warnings: Vec::new(),
                estimated_events: 100,
            },
            datasets: Vec::new(),
            evidence: None,
            models,
            semantic_digest: digest,
        })
    }

    #[test]
    fn exact_decimal_cost_leakage_reconciliation() -> Result<(), LabError> {
        let scope = TestScope::new("model-0")?;
        // Hand-computed exact decimals:
        // Buy: qty=12.5, price_cost_attribution=3.20 -> embedded=40.00 KRW, fee=1.25 KRW
        // Sell: qty=12.5, price_cost_attribution=4.80 -> embedded=60.00 KRW, fee=1.75 KRW
        // Total embedded=100.00, fees=3.00, cost_drag=103.00, gross=200.00, net=197.00
        // Pre-cost gross=300.00 -> ratio=103/300, shadow_return=300/10000=0.03
        let mut ledger = scope.empty_ledger();
        ledger.fills = vec![
            make_fill(
                &scope,
                &FillSpec {
                    seq: 2,
                    fill_id: "fill-b",
                    order_id: "ord-b",
                    episode_id: "ep-1",
                    side: Side::Buy,
                    fill_price: "100",
                    fill_qty: "12.5",
                    fee_krw: "1.25",
                    price_cost_per_unit: "3.20",
                    artificial_terminal_exit: false,
                },
            )?,
            make_fill(
                &scope,
                &FillSpec {
                    seq: 4,
                    fill_id: "fill-s",
                    order_id: "ord-s",
                    episode_id: "ep-1",
                    side: Side::Sell,
                    fill_price: "116",
                    fill_qty: "12.5",
                    fee_krw: "1.75",
                    price_cost_per_unit: "4.80",
                    artificial_terminal_exit: false,
                },
            )?,
        ];
        ledger.episodes = vec![make_episode(
            &scope,
            &EpisodeSpec {
                episode_id: "ep-1",
                fill_ids: &["fill-b", "fill-s"],
                realized_price_pnl: "200",
                fees: "3.00",
                net_realized: "197.00",
                start_equity: "10000",
                adverse_excursion: "-25",
                favorable_excursion: "250",
                exit_reason: Some(ReasonCode::MarketFilled),
            },
        )?];
        ledger.account_marks = vec![
            make_mark(&scope, 1, "2025-01-01T00:00:00Z", "10000")?,
            make_mark(&scope, 5, "2025-01-01T02:00:00Z", "10197")?,
        ];
        let bundle = make_bundle(vec![ledger], 1)?;

        let digest = build_run_diagnostic_digest(&bundle, Some(&scope.model_id), None)?;
        assert_eq!(digest.schema_version, DIAGNOSTIC_DIGEST_SCHEMA_VERSION);
        assert_eq!(digest.effective_trial_count, 1);

        let cost = &digest.models[0].cost_leakage;
        assert_eq!(cost.gross_price_pnl.get(), dec("200")?);
        assert_eq!(cost.explicit_fees.get(), dec("3.00")?);
        assert_eq!(cost.net_pnl.get(), dec("197.00")?);
        assert_eq!(
            cost.gross_price_pnl.get() - cost.explicit_fees.get(),
            cost.net_pnl.get()
        );
        assert_eq!(cost.embedded_price_cost_krw.get(), dec("100.00")?);
        assert_eq!(cost.total_cost_drag_krw.get(), dec("103.00")?);
        let ratio = cost
            .cost_to_positive_gross_ratio
            .value
            .ok_or_else(|| LabError::Internal("expected ratio".into()))?;
        assert!((ratio - (103.0 / 300.0)).abs() < 1e-12);
        let shadow = cost
            .zero_cost_shadow_return
            .value
            .ok_or_else(|| LabError::Internal("expected shadow return".into()))?;
        assert!((shadow - 0.03).abs() < 1e-12);

        let encoded = serde_json::to_string(&digest)?;
        let decoded: RunDiagnosticDigest = serde_json::from_str(&encoded)?;
        assert_eq!(decoded.models[0].cost_leakage.net_pnl, cost.net_pnl);
        Ok(())
    }

    fn exit_efficiency_ledger(scope: &TestScope) -> Result<ModelLedger, LabError> {
        let mut ledger = scope.empty_ledger();
        // ep-1: giveback (mfe=100 > fees=5 && net=-20 < 0), capture=-0.20, mae=-50 bps
        // ep-2: winner (mfe=200, net=120), capture=+0.60, mae=-10 bps
        // ep-3: artificial terminal exit -> excluded from strategy exit efficiency
        ledger.fills = [
            (1, "f1", "o1", "ep-1", "98", "5", false),
            (2, "f2", "o2", "ep-2", "112", "5", false),
            (3, "f3", "o3", "ep-3", "99", "2", true),
        ]
        .iter()
        .map(
            |&(seq, fill_id, order_id, episode_id, fill_price, fee_krw, artificial)| {
                make_fill(
                    scope,
                    &FillSpec {
                        seq,
                        fill_id,
                        order_id,
                        episode_id,
                        side: Side::Sell,
                        fill_price,
                        fill_qty: "10",
                        fee_krw,
                        price_cost_per_unit: "0",
                        artificial_terminal_exit: artificial,
                    },
                )
            },
        )
        .collect::<Result<Vec<_>, _>>()?;
        ledger.episodes = [
            (
                "ep-1",
                "f1",
                "-15",
                "5",
                "-20",
                "-50",
                "100",
                ReasonCode::MarketFilled,
            ),
            (
                "ep-2",
                "f2",
                "125",
                "5",
                "120",
                "-10",
                "200",
                ReasonCode::MarketFilled,
            ),
            (
                "ep-3",
                "f3",
                "-8",
                "2",
                "-10",
                "-300",
                "50",
                ReasonCode::ArtificialTerminalExit,
            ),
        ]
        .iter()
        .map(|&(ep, fid, gross, fees, net, adv, fav, reason)| {
            make_episode(
                scope,
                &EpisodeSpec {
                    episode_id: ep,
                    fill_ids: &[fid],
                    realized_price_pnl: gross,
                    fees,
                    net_realized: net,
                    start_equity: "10000",
                    adverse_excursion: adv,
                    favorable_excursion: fav,
                    exit_reason: Some(reason),
                },
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
        Ok(ledger)
    }

    #[test]
    fn profit_giveback_and_artificial_exit_exclusion() -> Result<(), LabError> {
        let scope = TestScope::new("model-0")?;
        let bundle = make_bundle(vec![exit_efficiency_ledger(&scope)?], 1)?;
        let digest = build_run_diagnostic_digest(&bundle, None, None)?;
        let model = &digest.models[0];

        assert_eq!(model.exit_efficiency.closed_strategy_episodes, 2);
        assert_eq!(model.exit_efficiency.artificial_terminal_exits, 1);
        assert_eq!(model.exit_efficiency.profit_giveback_episodes, 1);
        let giveback_ratio = model
            .exit_efficiency
            .profit_giveback_ratio
            .value
            .ok_or_else(|| LabError::Internal("expected giveback ratio".into()))?;
        assert!((giveback_ratio - 0.5).abs() < 1e-12);
        let med_capture = model
            .exit_efficiency
            .median_mfe_capture_ratio
            .value
            .ok_or_else(|| LabError::Internal("expected median capture".into()))?;
        assert!((med_capture - 0.20).abs() < 1e-12);
        let med_mae = model
            .exit_efficiency
            .median_mae_to_initial_equity_bps
            .value
            .ok_or_else(|| LabError::Internal("expected median mae".into()))?;
        assert!((med_mae - (-30.0)).abs() < 1e-12);
        assert!(
            model
                .findings
                .iter()
                .any(|f| f.code == DiagnosticFindingCode::HighProfitGiveback
                    && f.severity == DiagnosticSeverity::Critical)
        );
        Ok(())
    }

    fn funnel_signals(scope: &TestScope) -> Result<Vec<SignalRecord>, LabError> {
        [
            (
                10,
                "s1",
                "2025-01-01T01:00:00Z",
                None,
                SignalOutcome::NoAction,
            ),
            (
                11,
                "s2",
                "2025-01-01T02:00:00Z",
                Some(Side::Buy),
                SignalOutcome::Executed,
            ),
            (
                12,
                "s3",
                "2025-01-01T03:00:00Z",
                Some(Side::Buy),
                SignalOutcome::OrderUnfilled,
            ),
            (
                13,
                "s4",
                "2025-01-01T04:00:00Z",
                Some(Side::Buy),
                SignalOutcome::OrderUnfilled,
            ),
            (
                14,
                "s5",
                "2025-01-01T05:00:00Z",
                Some(Side::Buy),
                SignalOutcome::CapitalBlocked,
            ),
        ]
        .iter()
        .map(|&(seq, id, at, side, outcome)| make_signal(scope, seq, id, at, side, outcome))
        .collect()
    }

    fn funnel_orders(scope: &TestScope) -> Result<Vec<OrderRecord>, LabError> {
        [
            (
                20,
                "o1",
                "s2",
                "2025-01-01T02:00:00Z",
                "10",
                OrderStatus::Filled,
                ReasonCode::MarketFilled,
            ),
            (
                21,
                "o2",
                "s3",
                "2025-01-01T03:00:00Z",
                "0",
                OrderStatus::Expired,
                ReasonCode::PassiveNotPenetrated,
            ),
            (
                22,
                "o3",
                "s4",
                "2025-01-01T04:00:00Z",
                "0",
                OrderStatus::Cancelled,
                ReasonCode::WouldTakeOrUnknown,
            ),
            (
                23,
                "o4",
                "s5",
                "2025-01-01T05:00:00Z",
                "0",
                OrderStatus::Rejected,
                ReasonCode::CapitalBlocked,
            ),
            (
                24,
                "o5",
                "s5",
                "2025-01-01T05:00:00Z",
                "0",
                OrderStatus::Rejected,
                ReasonCode::VolumeCap,
            ),
        ]
        .iter()
        .map(
            |&(seq, order_id, signal_id, at, filled_qty, status, reason)| {
                make_order(
                    scope,
                    &OrderSpec {
                        seq,
                        order_id,
                        signal_id,
                        at,
                        filled_qty,
                        status,
                        reason,
                    },
                )
            },
        )
        .collect()
    }

    #[test]
    fn execution_funnel_counts_and_conversion_ratio() -> Result<(), LabError> {
        let scope = TestScope::new("model-0")?;
        let mut ledger = scope.empty_ledger();
        ledger.signals = funnel_signals(&scope)?;
        ledger.orders = funnel_orders(&scope)?;

        let bundle = make_bundle(vec![ledger], 1)?;
        let digest = build_run_diagnostic_digest(&bundle, None, None)?;
        let funnel = &digest.models[0].execution_funnel;

        assert_eq!(funnel.total_signals, 5);
        assert_eq!(funnel.actionable_signals, 4);
        assert_eq!(funnel.filled_orders, 1);
        assert_eq!(funnel.volume_capped_orders, 1);
        assert_eq!(funnel.passive_unpenetrated_orders, 1);
        assert_eq!(funnel.passive_would_take_orders, 1);
        assert_eq!(funnel.blocked_orders, 1);
        assert_eq!(funnel.cancelled_or_expired_orders, 2);
        let conversion = funnel
            .fill_conversion_ratio
            .value
            .ok_or_else(|| LabError::Internal("expected conversion ratio".into()))?;
        assert!((conversion - 0.25).abs() < 1e-12);
        Ok(())
    }

    #[test]
    fn normal_cdf_and_inv_cdf_roundtrip_accuracy() {
        assert!((normal_cdf(0.0) - 0.5).abs() < 1e-15);
        assert!((normal_cdf(1.0) - 0.841_344_746_068_542_9).abs() < 1e-12);
        assert!((normal_cdf(-1.0) - 0.158_655_253_931_457_07).abs() < 1e-12);
        assert!((normal_cdf(1.959_963_984_540_054) - 0.975).abs() < 1e-12);
        assert!((normal_cdf(3.0) - 0.998_650_101_968_369_9).abs() < 1e-12);
        assert!((normal_cdf(-4.0) - 3.167_124_183_311_998e-5).abs() < 1e-12);

        for p in [
            1e-9,
            1e-6,
            1e-3,
            0.01,
            0.02425,
            0.1,
            0.25,
            0.5,
            0.75,
            0.9,
            0.97575,
            0.99,
            1.0 - 1e-3,
            1.0 - 1e-6,
            1.0 - 1e-9,
        ] {
            let z = normal_inv_cdf(p);
            let p_back = normal_cdf(z);
            assert!(
                (p_back - p).abs() < 1e-12,
                "round-trip failed for p={p}: z={z}, p_back={p_back}"
            );
        }
        for z in [-5.0, -3.5, -2.0, -1.0, 0.0, 1.0, 2.0, 3.5, 5.0] {
            let p = normal_cdf(z);
            let z_back = normal_inv_cdf(p);
            assert!(
                (z_back - z).abs() < 1e-7,
                "inverse round-trip failed for z={z}: p={p}, z_back={z_back}"
            );
        }
    }

    #[test]
    fn psr_dsr_monotonicity_across_trial_counts() -> Result<(), LabError> {
        let scope = TestScope::new("model-0")?;
        let equities = [
            ("2025-01-01T00:00:00Z", "10000"),
            ("2025-01-01T01:00:00Z", "10120"),
            ("2025-01-01T02:00:00Z", "10090"),
            ("2025-01-01T03:00:00Z", "10250"),
            ("2025-01-01T04:00:00Z", "10310"),
            ("2025-01-01T05:00:00Z", "10290"),
            ("2025-01-01T06:00:00Z", "10460"),
            ("2025-01-01T07:00:00Z", "10520"),
            ("2025-01-01T08:00:00Z", "10480"),
            ("2025-01-01T09:00:00Z", "10650"),
            ("2025-01-01T10:00:00Z", "10720"),
        ];
        let mut ledger = scope.empty_ledger();
        ledger.account_marks = equities
            .iter()
            .enumerate()
            .map(|(idx, (at, eq))| make_mark(&scope, usize_u64(idx + 1), at, eq))
            .collect::<Result<Vec<_>, _>>()?;
        let bundle = make_bundle(vec![ledger], 1)?;

        let g1 = &build_run_diagnostic_digest(&bundle, None, Some(1))?.models[0].overfitting_guard;
        let g4 = &build_run_diagnostic_digest(&bundle, None, Some(4))?.models[0].overfitting_guard;
        let g32 =
            &build_run_diagnostic_digest(&bundle, None, Some(32))?.models[0].overfitting_guard;

        assert_eq!(g1.return_sample_count, 10);
        let psr1 = g1
            .psr
            .value
            .ok_or_else(|| LabError::Internal("expected psr".into()))?;
        let dsr1 = g1
            .dsr
            .value
            .ok_or_else(|| LabError::Internal("expected dsr1".into()))?;
        let dsr4 = g4
            .dsr
            .value
            .ok_or_else(|| LabError::Internal("expected dsr4".into()))?;
        let dsr32 = g32
            .dsr
            .value
            .ok_or_else(|| LabError::Internal("expected dsr32".into()))?;

        assert!((psr1 - dsr1).abs() < 1e-12);
        assert!(dsr1 > dsr4, "expected dsr(1)={dsr1} > dsr(4)={dsr4}");
        assert!(dsr4 > dsr32, "expected dsr(4)={dsr4} > dsr(32)={dsr32}");
        assert!(
            g32.expected_max_null_sharpe.value.unwrap_or(0.0)
                > g4.expected_max_null_sharpe.value.unwrap_or(0.0)
        );
        Ok(())
    }

    #[test]
    fn fail_closed_insufficient_sample_flat_cash_and_unknown_model_filter() -> Result<(), LabError>
    {
        let short_scope = TestScope::new("model-short")?;
        let flat_scope = TestScope::new("model-flat")?;

        let mut short_ledger = short_scope.empty_ledger();
        short_ledger.account_marks = [
            ("2025-01-01T00:00:00Z", "10000"),
            ("2025-01-01T01:00:00Z", "10100"),
            ("2025-01-01T02:00:00Z", "10200"),
            ("2025-01-01T03:00:00Z", "10150"),
        ]
        .iter()
        .enumerate()
        .map(|(idx, (at, eq))| make_mark(&short_scope, usize_u64(idx + 1), at, eq))
        .collect::<Result<Vec<_>, _>>()?;

        let mut flat_ledger = flat_scope.empty_ledger();
        flat_ledger.account_marks = (0..7)
            .map(|idx| {
                make_mark(
                    &flat_scope,
                    usize_u64(idx + 1),
                    &format!("2025-01-01T0{idx}:00:00Z"),
                    "10000",
                )
            })
            .collect::<Result<Vec<_>, _>>()?;

        let bundle = make_bundle(vec![short_ledger, flat_ledger], 2)?;
        let digest = build_run_diagnostic_digest(&bundle, None, None)?;
        assert_eq!(digest.effective_trial_count, 2);

        for model in &digest.models {
            let guard = &model.overfitting_guard;
            assert_eq!(guard.overfit_risk, OverfitRiskLevel::InsufficientSample);
            assert_eq!(guard.step_sharpe.value, None);
            assert_eq!(
                guard.step_sharpe.null_reason,
                Some(NullReason::InsufficientSamples)
            );
            assert_eq!(guard.psr.value, None);
            assert_eq!(guard.psr.null_reason, Some(NullReason::InsufficientSamples));
            assert_eq!(guard.dsr.value, None);
            assert_eq!(guard.dsr.null_reason, Some(NullReason::InsufficientSamples));
            assert!(
                model
                    .findings
                    .iter()
                    .any(|f| f.code == DiagnosticFindingCode::InsufficientOverfitSample)
            );
            assert!(
                model
                    .findings
                    .iter()
                    .any(|f| f.code == DiagnosticFindingCode::NoActionableSignals)
            );
        }

        let unknown = ModelId::new("model-does-not-exist")?;
        let err = build_run_diagnostic_digest(&bundle, Some(&unknown), None);
        assert!(matches!(err, Err(LabError::InvalidConfig(_))));
        Ok(())
    }
}
