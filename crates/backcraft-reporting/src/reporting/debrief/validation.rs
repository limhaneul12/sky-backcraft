//! Debrief equity observation and asset evidence validation.

use super::push_reason;
use backcraft_contracts::{
    AutomationDailyDebriefUnavailableReason as Unavailable, AutomationSessionMode,
    DebriefEquityAssetEvidence, DebriefEquityMarkBasis, DebriefEquityObservation,
    DebriefEquityUnavailableReason, UtcTimestamp,
};
use rust_decimal::Decimal;
use std::collections::BTreeSet;

/// Validate one equity observation against the debrief boundary contract without mutating state.
#[must_use]
pub fn is_valid_debrief_equity_observation(
    observation: &DebriefEquityObservation,
    account_identity: &str,
    mode: AutomationSessionMode,
    cutoff_utc: UtcTimestamp,
    exact_at: Option<UtcTimestamp>,
    min_observed_at: Option<UtcTimestamp>,
) -> bool {
    validate_equity_observation(observation, account_identity, mode, cutoff_utc, exact_at).is_ok()
        && min_observed_at.is_none_or(|min_time| observation.observed_at_utc >= min_time)
}

#[expect(
    clippy::too_many_arguments,
    reason = "validating both KST boundary observations shares exact clock, identity, and mode checks"
)]
pub(super) fn validate_debrief_equity_pair<'a>(
    account_identity: &str,
    mode: AutomationSessionMode,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    observed_at_utc: UtcTimestamp,
    historical_day: bool,
    opening_equity: Option<&'a DebriefEquityObservation>,
    current_equity: Option<&'a DebriefEquityObservation>,
) -> (
    Option<&'a DebriefEquityObservation>,
    Option<&'a DebriefEquityObservation>,
    Vec<Unavailable>,
) {
    let mut unavailable_reasons = Vec::new();
    let opening_valid = if let Some(observation) = opening_equity {
        match validate_equity_observation(
            observation,
            account_identity,
            mode,
            observed_at_utc,
            Some(kst_day_start_utc),
        ) {
            Ok(()) => Some(observation),
            Err(reason) => {
                push_reason(&mut unavailable_reasons, reason);
                None
            }
        }
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::MissingOpeningEquityObservation,
        );
        None
    };
    let current_valid = if let Some(observation) = current_equity {
        match validate_equity_observation(
            observation,
            account_identity,
            mode,
            observed_at_utc,
            historical_day.then_some(kst_day_end_utc),
        ) {
            Ok(())
                if observation.observed_at_utc >= kst_day_start_utc
                    && opening_valid.is_none_or(|open| {
                        observation.snapshot_sequence >= open.snapshot_sequence
                    }) =>
            {
                Some(observation)
            }
            Ok(()) => {
                push_reason(
                    &mut unavailable_reasons,
                    Unavailable::EquityObservationUnverified,
                );
                None
            }
            Err(reason) => {
                push_reason(&mut unavailable_reasons, reason);
                None
            }
        }
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::MissingCurrentEquityObservation,
        );
        None
    };
    (opening_valid, current_valid, unavailable_reasons)
}

fn validate_equity_observation(
    observation: &DebriefEquityObservation,
    account_identity: &str,
    mode: AutomationSessionMode,
    cutoff_utc: UtcTimestamp,
    exact_at: Option<UtcTimestamp>,
) -> Result<(), Unavailable> {
    if observation.account_identity != account_identity {
        return Err(Unavailable::EquityObservationIdentityMismatch);
    }
    if observation.mode != mode {
        return Err(Unavailable::EquityObservationModeMismatch);
    }
    if observation.observed_at_utc > cutoff_utc || observation.recorded_at_utc > cutoff_utc {
        return Err(Unavailable::EquityObservationAfterCutoff);
    }
    if observation.recorded_at_utc < observation.observed_at_utc
        || observation.snapshot_sequence == 0
    {
        return Err(Unavailable::EquityObservationUnverified);
    }
    if exact_at.is_some_and(|boundary| observation.observed_at_utc != boundary) {
        return Err(Unavailable::OpeningEquityObservationNotAtKstBoundary);
    }
    let Some(equity) = observation.equity_krw else {
        return Err(observation
            .unavailable_reason
            .map_or(Unavailable::EquityObservationUnverified, map_equity_reason));
    };
    if observation.unavailable_reason.is_some() {
        return Err(observation
            .unavailable_reason
            .map_or(Unavailable::EquityObservationUnverified, map_equity_reason));
    }

    let mut seen = BTreeSet::new();
    let mut total = Decimal::ZERO;
    for asset in &observation.assets {
        if asset.currency.trim().is_empty()
            || asset.currency.trim() != asset.currency
            || !seen.insert(asset.currency.as_str())
        {
            return Err(Unavailable::EquityObservationUnverified);
        }
        validate_asset_evidence(asset, observation.observed_at_utc, exact_at)
            .map_err(map_equity_reason)?;
        let Some(value) = asset.value_krw else {
            return Err(Unavailable::EquityObservationUnverified);
        };
        total = total
            .checked_add(value.get())
            .ok_or(Unavailable::AssetValuationMismatch)?;
    }
    if total != equity.get() {
        return Err(Unavailable::AssetValuationMismatch);
    }
    Ok(())
}

fn validate_asset_evidence(
    asset: &DebriefEquityAssetEvidence,
    observed_at_utc: UtcTimestamp,
    exact_boundary: Option<UtcTimestamp>,
) -> Result<(), DebriefEquityUnavailableReason> {
    let Some(basis) = asset.mark_basis else {
        return Err(DebriefEquityUnavailableReason::MissingMark);
    };
    let Some(value) = asset.value_krw else {
        return Err(asset
            .unavailable_reason
            .unwrap_or(DebriefEquityUnavailableReason::MissingMark));
    };
    if asset.unavailable_reason.is_some() {
        return Err(asset
            .unavailable_reason
            .unwrap_or(DebriefEquityUnavailableReason::AssetValuationMismatch));
    }
    let expected = match basis {
        DebriefEquityMarkBasis::QuoteCurrencyParity => {
            if asset.currency != "KRW"
                || asset
                    .mark_price_krw
                    .is_none_or(|price| price.get() != Decimal::ONE)
                || asset.mark_close_at_utc.is_some()
                || asset.mark_observation_id.is_some()
                || asset.mark_content_digest.is_some()
            {
                return Err(DebriefEquityUnavailableReason::UnsupportedCurrencyUnit);
            }
            asset.quantity.get()
        }
        DebriefEquityMarkBasis::ZeroBalance => {
            if !asset.quantity.get().is_zero()
                || asset.mark_price_krw.is_some()
                || asset.mark_close_at_utc.is_some()
                || asset.mark_observation_id.is_some()
                || asset.mark_content_digest.is_some()
            {
                return Err(DebriefEquityUnavailableReason::AssetValuationMismatch);
            }
            Decimal::ZERO
        }
        DebriefEquityMarkBasis::FinalizedCandleClose => {
            let (Some(price), Some(mark_at), Some(observation_id), Some(content_digest)) = (
                asset.mark_price_krw,
                asset.mark_close_at_utc,
                asset.mark_observation_id.as_ref(),
                asset.mark_content_digest.as_ref(),
            ) else {
                return Err(DebriefEquityUnavailableReason::MissingMark);
            };
            if mark_at > observed_at_utc {
                return Err(DebriefEquityUnavailableReason::StaleMark);
            }
            if exact_boundary.is_some_and(|boundary| mark_at != boundary) {
                return Err(DebriefEquityUnavailableReason::NonBoundaryMark);
            }
            let _ = (observation_id, content_digest);
            asset
                .quantity
                .get()
                .checked_mul(price.get())
                .ok_or(DebriefEquityUnavailableReason::AssetValuationMismatch)?
        }
    };
    if expected != value.get() {
        return Err(DebriefEquityUnavailableReason::AssetValuationMismatch);
    }
    Ok(())
}

fn map_equity_reason(reason: DebriefEquityUnavailableReason) -> Unavailable {
    match reason {
        DebriefEquityUnavailableReason::NoExactBoundaryObservation => {
            Unavailable::OpeningEquityObservationNotAtKstBoundary
        }
        DebriefEquityUnavailableReason::StaleBalanceObservation => {
            Unavailable::EquityObservationUnverified
        }
        DebriefEquityUnavailableReason::UnreconciledBalanceSnapshot => {
            Unavailable::SessionAttributionHasUnresolvedOrdersOrFees
        }
        DebriefEquityUnavailableReason::UnsupportedCurrencyUnit
        | DebriefEquityUnavailableReason::AssetValuationMismatch => {
            Unavailable::AssetValuationMismatch
        }
        DebriefEquityUnavailableReason::MissingMark | DebriefEquityUnavailableReason::StaleMark => {
            Unavailable::SessionBoundaryMarkMissing
        }
        DebriefEquityUnavailableReason::NonBoundaryMark => Unavailable::SessionBoundaryMarkMismatch,
    }
}
