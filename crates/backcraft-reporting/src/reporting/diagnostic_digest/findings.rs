//! Deterministic rule-based diagnostic findings for cost, execution, exit, and overfit summaries.

use super::math::{u64_f64, usize_f64};
use super::overfit::MIN_RETURN_SAMPLES;
use super::{
    CostLeakageSummary, DiagnosticFinding, DiagnosticFindingCode, DiagnosticSeverity,
    ExecutionFunnelSummary, ExitEfficiencySummary, OverfitRiskLevel, OverfittingGuardSummary,
};

pub(super) fn derive_findings(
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
