//! Deterministic intrabar OHLC 4-point path generation.
//!
//! Backtest OCO protection walks the four ordered OHLC price points of a completed
//! execution bar without peeking at any future bar.

use backcraft_contracts::{IntrabarPathPolicy, PriceKrw};

/// Which OHLC point of an execution bar is being visited along the intrabar path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntrabarPointKind {
    Open,
    Low,
    High,
    Close,
}

/// One ordered price point along a bar's deterministic intrabar path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IntrabarPoint {
    pub(crate) kind: IntrabarPointKind,
    pub(crate) price: PriceKrw,
}

/// Generate the deterministic 4-point intrabar price sequence for one OHLC bar.
///
/// - [`IntrabarPathPolicy::PessimisticFirst`]: visits `Open -> Low -> High -> Close`
///   so adverse stops trigger before optimistic take-profits on ambiguous bars.
/// - [`IntrabarPathPolicy::AdaptiveOpenProximity`]: visits whichever of `High` or `Low`
///   is closer to `Open` first, breaking exact ties conservatively toward `Low` first.
#[must_use]
pub(crate) fn intrabar_ohlc_path(
    open: PriceKrw,
    high: PriceKrw,
    low: PriceKrw,
    close: PriceKrw,
    policy: IntrabarPathPolicy,
) -> [IntrabarPoint; 4] {
    let open_pt = IntrabarPoint {
        kind: IntrabarPointKind::Open,
        price: open,
    };
    let low_pt = IntrabarPoint {
        kind: IntrabarPointKind::Low,
        price: low,
    };
    let high_pt = IntrabarPoint {
        kind: IntrabarPointKind::High,
        price: high,
    };
    let close_pt = IntrabarPoint {
        kind: IntrabarPointKind::Close,
        price: close,
    };

    match policy {
        IntrabarPathPolicy::PessimisticFirst => [open_pt, low_pt, high_pt, close_pt],
        IntrabarPathPolicy::AdaptiveOpenProximity => {
            let dist_high = (high.get() - open.get()).abs();
            let dist_low = (open.get() - low.get()).abs();
            if dist_high < dist_low {
                [open_pt, high_pt, low_pt, close_pt]
            } else {
                [open_pt, low_pt, high_pt, close_pt]
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn price(value: &str) -> PriceKrw {
        PriceKrw::new(Decimal::from_str_exact(value).unwrap()).unwrap()
    }

    #[test]
    fn pessimistic_first_always_visits_low_before_high() {
        let path = intrabar_ohlc_path(
            price("109"),
            price("110"),
            price("90"),
            price("100"),
            IntrabarPathPolicy::PessimisticFirst,
        );
        assert_eq!(
            path.map(|pt| pt.kind),
            [
                IntrabarPointKind::Open,
                IntrabarPointKind::Low,
                IntrabarPointKind::High,
                IntrabarPointKind::Close,
            ]
        );
    }

    #[test]
    fn adaptive_open_proximity_visits_closer_extreme_first_and_breaks_ties_to_low() {
        let near_high = intrabar_ohlc_path(
            price("109"),
            price("110"),
            price("90"),
            price("100"),
            IntrabarPathPolicy::AdaptiveOpenProximity,
        );
        assert_eq!(
            near_high.map(|pt| pt.kind),
            [
                IntrabarPointKind::Open,
                IntrabarPointKind::High,
                IntrabarPointKind::Low,
                IntrabarPointKind::Close,
            ]
        );

        let near_low = intrabar_ohlc_path(
            price("91"),
            price("110"),
            price("90"),
            price("100"),
            IntrabarPathPolicy::AdaptiveOpenProximity,
        );
        assert_eq!(
            near_low.map(|pt| pt.kind),
            [
                IntrabarPointKind::Open,
                IntrabarPointKind::Low,
                IntrabarPointKind::High,
                IntrabarPointKind::Close,
            ]
        );

        let exact_tie = intrabar_ohlc_path(
            price("100"),
            price("110"),
            price("90"),
            price("100"),
            IntrabarPathPolicy::AdaptiveOpenProximity,
        );
        assert_eq!(
            exact_tie.map(|pt| pt.kind),
            [
                IntrabarPointKind::Open,
                IntrabarPointKind::Low,
                IntrabarPointKind::High,
                IntrabarPointKind::Close,
            ]
        );
    }
}
