//! Read-side regime projection over the automation session's finalized candle window.

use backcraft_contracts::{
    AutomationMarketRegime, AutomationMarketRegimeStatus, CandleInterval, CandleObservation,
    ContentHash, LabError, MarketId, RegimeClassifierSpec, UtcTimestamp,
};
use backcraft_engine::regime::RegimeClassifier;

const LONG_WINDOW: usize = 30;
const SLOPE_WINDOW: usize = 3;
pub const OBSERVATION_BARS: usize = LONG_WINDOW + SLOPE_WINDOW;

fn dashboard_classifier() -> RegimeClassifierSpec {
    RegimeClassifierSpec {
        revision: "operational-market-regime-v1".to_owned(),
        sma_long: LONG_WINDOW,
        sma_mid: 10,
        sma_short: 20,
        slope_lookback: SLOPE_WINDOW,
        vol_lookback: 20,
        atr_lookback: 14,
        high_vol_annualized: None,
        low_vol_annualized: None,
    }
}

/// Classify a market's operational regime from its recent completed candles.
///
/// # Errors
/// Propagates regime classifier construction and observation failures.
pub fn project(
    market: &MarketId,
    interval: CandleInterval,
    candles: &[CandleObservation],
    finalized_at: Option<UtcTimestamp>,
    observed_at: UtcTimestamp,
    max_age_seconds: u32,
) -> Result<AutomationMarketRegime, LabError> {
    use AutomationMarketRegimeStatus::{DataGap, InsufficientHistory, Ready, Stale, Unavailable};

    let unavailable = |status| AutomationMarketRegime {
        status,
        source_cutoff_utc: finalized_at.filter(|cutoff| *cutoff <= observed_at),
        observation: None,
    };
    let Some(cutoff) = finalized_at.filter(|cutoff| *cutoff <= observed_at) else {
        return Ok(unavailable(Unavailable));
    };
    let Some(last) = candles.last() else {
        return Ok(unavailable(DataGap));
    };
    if last.candle.close_time_utc != cutoff
        || candles
            .windows(2)
            .any(|pair| pair[0].candle.close_time_utc != pair[1].candle.open_time_utc)
    {
        return Ok(unavailable(DataGap));
    }
    let spec = dashboard_classifier();
    if candles.len() < spec.warmup_bars() {
        return Ok(unavailable(InsufficientHistory));
    }

    let input_digest = ContentHash::of_value(
        &candles
            .iter()
            .map(|candle| (&candle.id, &candle.content_digest))
            .collect::<Vec<_>>(),
    )?;
    let mut classifier = RegimeClassifier::new(spec, market.clone(), input_digest);
    let mut observation = None;
    for candle in candles {
        observation = classifier.observe(candle, interval)?;
    }
    let age = observed_at.0 - cutoff.0;
    let status = if age > chrono::Duration::seconds(i64::from(max_age_seconds)) {
        Stale
    } else {
        Ready
    };
    Ok(AutomationMarketRegime {
        status,
        source_cutoff_utc: Some(cutoff),
        observation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        AssetQuantity, CandleRecord, ObservationId, PriceKrw, QuoteAmount, RegimeLabel,
        observation_digest,
    };
    use rust_decimal::Decimal;

    fn candle(minute: u32, price: u32) -> CandleObservation {
        let start = UtcTimestamp::parse_rfc3339("2026-11-10T00:00:00Z").expect("start");
        let open_time = start.0 + chrono::Duration::minutes(i64::from(minute));
        let price = PriceKrw::new(Decimal::from(price)).expect("price");
        let candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::M1,
            open_time_utc: UtcTimestamp(open_time),
            close_time_utc: UtcTimestamp(open_time + chrono::Duration::minutes(1)),
            open: price,
            high: price,
            low: price,
            close: price,
            volume: AssetQuantity::new(Decimal::ONE).expect("volume"),
            quote_turnover: QuoteAmount::new(price.get()).expect("turnover"),
            completed: true,
        };
        let content_digest = observation_digest(&candle).expect("digest");
        CandleObservation {
            id: ObservationId::from_seed(content_digest.as_str()),
            candle,
            content_digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        }
    }

    #[test]
    fn finalized_regime_binds_window_and_distinguishes_stale_and_gapped_data() {
        use AutomationMarketRegimeStatus::{
            DataGap, InsufficientHistory, Ready, Stale, Unavailable,
        };

        let market = MarketId::parse_upbit("KRW-BTC").expect("market");
        let count = u32::try_from(OBSERVATION_BARS).expect("fixed window");
        let mut candles = (0..count)
            .map(|minute| candle(minute, 100 + minute))
            .collect::<Vec<_>>();
        let cutoff = candles.last().expect("fixed window").candle.close_time_utc;
        let observe = |input: &[CandleObservation], now, cutoff| {
            project(&market, CandleInterval::M1, input, cutoff, now, 60)
                .expect("classifiable input")
        };
        let baseline = observe(&candles, cutoff, Some(cutoff));
        assert_eq!(baseline.status, Ready);
        assert_eq!(
            baseline.observation.as_ref().expect("regime").regime,
            RegimeLabel::TrendUp
        );
        candles[0] = candle(0, 101);
        let changed = observe(&candles, cutoff, Some(cutoff));
        assert_ne!(
            baseline.observation.expect("baseline").causal_input_digest,
            changed.observation.expect("changed").causal_input_digest
        );
        let later = UtcTimestamp(cutoff.0 + chrono::Duration::seconds(61));
        assert_eq!(observe(&candles, later, Some(cutoff)).status, Stale);
        assert_eq!(
            observe(&candles[1..], cutoff, Some(cutoff)).status,
            InsufficientHistory
        );
        candles.remove(1);
        assert_eq!(observe(&candles, cutoff, Some(cutoff)).status, DataGap);
        assert_eq!(observe(&candles, cutoff, Some(later)).status, Unavailable);
    }
}
