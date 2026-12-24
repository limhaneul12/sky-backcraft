//! Pure-Rust statistical math and bounded numeric helpers for diagnostic digests.

use backcraft_contracts::{MetricValue, NullReason};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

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

pub(super) fn median(values: &[f64], empty: NullReason) -> MetricValue {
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

pub(super) fn ratio_decimal(numerator: Decimal, denominator: Decimal) -> MetricValue {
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

pub(super) fn checked_decimal_sum(values: impl IntoIterator<Item = Decimal>) -> Option<Decimal> {
    values
        .into_iter()
        .try_fold(Decimal::ZERO, Decimal::checked_add)
}

pub(super) fn decimal_f64(value: Decimal) -> Option<f64> {
    value.to_f64().filter(|number| number.is_finite())
}

pub(super) fn usize_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[allow(
    clippy::cast_precision_loss,
    reason = "bounded diagnostic sample counts convert safely to f64"
)]
pub(super) const fn usize_f64(value: usize) -> f64 {
    value as f64
}

#[allow(
    clippy::cast_precision_loss,
    reason = "bounded diagnostic order and signal counts convert safely to f64"
)]
pub(super) const fn u64_f64(value: u64) -> f64 {
    value as f64
}
