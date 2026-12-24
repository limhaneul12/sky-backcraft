//! Bailey & López de Prado (2014) Probabilistic and Deflated Sharpe Ratio overfitting guard.

use super::math::{decimal_f64, normal_cdf, normal_inv_cdf, usize_f64, usize_u64};
use super::{OverfitRiskLevel, OverfittingGuardSummary};
use backcraft_contracts::{AccountMark, MetricValue, NullReason};

pub(super) const MIN_RETURN_SAMPLES: usize = 5;
const MIN_STD_DEV: f64 = 1e-15;
const MIN_VARIANCE_DENOM: f64 = 1e-12;
const EULER_GAMMA: f64 = 0.577_215_664_901_532_9;

pub(super) fn compute_overfitting_guard(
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
