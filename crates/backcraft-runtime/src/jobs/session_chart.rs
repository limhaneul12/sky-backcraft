//! Read-only session chart: the candles one LIVE or PAPER session traded on plus every fill.
//!
//! Each kind is read in one owner call. LIVE fills carry no per-fill fee (fees are recorded per
//! order), so their `fee_krw` is null; the order fee is never spread across fills.

use super::JobService;
use crate::contracts::{
    AutomationFillView, AutomationSessionId, AutomationSessionMode, AutomationSide,
    DEFAULT_SESSION_CHART_CANDLES, FillRecord, FillTiming, LabError, MAX_SESSION_CHART_CANDLES,
    MAX_SESSION_CHART_MARKERS, PaperSessionId, SessionChartKind, SessionChartMarker,
    SessionChartRequest, SessionChartResponse, Side, UtcTimestamp,
};

impl JobService {
    /// Build the chart for one session without venue or lifecycle effects.
    ///
    /// # Errors
    /// `InvalidConfig` for a malformed id, an unknown session, `max_candles: 0` or a LIVE request
    /// naming a non-LIVE session; `ResourceLimit` past the marker bound; storage failures.
    pub async fn session_chart(
        &self,
        request: SessionChartRequest,
    ) -> Result<SessionChartResponse, LabError> {
        let max_candles = match request.max_candles {
            Some(0) => {
                return Err(LabError::InvalidConfig(
                    "max_candles must be at least 1".into(),
                ));
            }
            Some(count) => count.min(MAX_SESSION_CHART_CANDLES),
            None => DEFAULT_SESSION_CHART_CANDLES,
        };
        let as_of_utc = UtcTimestamp::now();
        match request.kind {
            SessionChartKind::Live => {
                let session_id = AutomationSessionId::new(request.session_id)?;
                let policy = self.live_execution_policy();
                let (view, candles, fills) = self
                    .inner
                    .database
                    .call("desktop_session_chart_live", move |store| {
                        if store.automation_session_mode(&session_id)?
                            != Some(AutomationSessionMode::Live)
                        {
                            return Err(LabError::InvalidConfig(format!(
                                "not a LIVE automation session: {session_id}"
                            )));
                        }
                        let view = store.automation_get_session_with_policy(
                            &session_id,
                            as_of_utc,
                            policy,
                        )?;
                        let (candles, fills) = store.automation_session_chart(
                            &view,
                            max_candles,
                            MAX_SESSION_CHART_MARKERS,
                        )?;
                        Ok((view, candles, fills))
                    })
                    .await?;
                let candles_note_ko = candles
                    .is_empty()
                    .then(|| "이 세션에 저장된 캔들이 아직 없습니다.".to_owned());
                Ok(SessionChartResponse {
                    kind: SessionChartKind::Live,
                    session_id: view.session_id.to_string(),
                    market: view.market.code(),
                    interval: view.decision_interval,
                    candles: candles
                        .into_iter()
                        .map(|observation| observation.candle)
                        .collect(),
                    markers: live_markers(&fills),
                    candles_note_ko,
                    as_of_utc,
                })
            }
            SessionChartKind::Paper => {
                let session_id = PaperSessionId::new(request.session_id)?;
                let read_id = session_id.clone();
                let source = self
                    .inner
                    .database
                    .call("desktop_session_chart_paper", move |store| {
                        store.paper_session_chart_source(
                            &read_id,
                            max_candles,
                            MAX_SESSION_CHART_MARKERS,
                        )
                    })
                    .await?;
                let mut notes = Vec::new();
                if source.candles.is_empty() && source.missing_candles == 0 {
                    notes.push("이 세션이 처리한 캔들이 아직 없습니다.".to_owned());
                }
                if source.missing_candles > 0 {
                    notes.push(format!(
                        "세션이 참조한 캔들 {}개의 원본이 저장소에 없어 표시하지 않습니다.",
                        source.missing_candles
                    ));
                }
                if source.market_count > 1 {
                    notes.push(format!(
                        "이 세션은 마켓 {}개를 거래합니다. 첫 마켓 {}만 표시합니다.",
                        source.market_count,
                        source.market.code()
                    ));
                }
                Ok(SessionChartResponse {
                    kind: SessionChartKind::Paper,
                    session_id: session_id.as_str().to_owned(),
                    market: source.market.code(),
                    interval: source.interval,
                    candles: source.candles,
                    markers: paper_markers(&source.fills),
                    candles_note_ko: (!notes.is_empty()).then(|| notes.join(" ")),
                    as_of_utc,
                })
            }
        }
    }
}

fn marker_text(side: Side) -> &'static str {
    match side {
        Side::Buy => "매수 체결",
        Side::Sell => "매도 체결",
    }
}

fn live_markers(fills: &[AutomationFillView]) -> Vec<SessionChartMarker> {
    let mut markers = fills
        .iter()
        .map(|fill| {
            let side = match fill.side {
                AutomationSide::Bid => Side::Buy,
                AutomationSide::Ask => Side::Sell,
            };
            SessionChartMarker {
                time_utc: fill.observed_at_utc,
                side,
                price: fill.price_krw,
                quantity: fill.volume,
                // Upbit fees are recorded per order, not per trade.
                fee_krw: None,
                order_id: Some(fill.client_identifier.as_str().to_owned()),
                text: marker_text(side).to_owned(),
            }
        })
        .collect::<Vec<_>>();
    markers.sort_by_key(|marker| marker.time_utc);
    markers
}

fn paper_markers(fills: &[FillRecord]) -> Vec<SessionChartMarker> {
    let mut markers = fills
        .iter()
        .map(|fill| SessionChartMarker {
            // Same placement as the backtest chart markers.
            time_utc: match fill.timing {
                FillTiming::Exact { at } => at,
                FillTiming::Interval { accounting_at, .. } => accounting_at,
            },
            side: fill.side,
            price: fill.price,
            quantity: fill.qty,
            fee_krw: (fill.fee_currency == "KRW").then_some(fill.fee),
            order_id: Some(fill.order_id.as_str().to_owned()),
            text: marker_text(fill.side).to_owned(),
        })
        .collect::<Vec<_>>();
    markers.sort_by_key(|marker| marker.time_utc);
    markers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{
        AssetQuantity, AutomationOrderIdentifier, MarketId, PriceKrw, QuoteAmount,
    };
    use rust_decimal::Decimal;

    fn fill(side: AutomationSide, at: &str) -> Result<AutomationFillView, LabError> {
        Ok(AutomationFillView {
            trade_uuid: format!("trade-{at}"),
            client_identifier: AutomationOrderIdentifier::new(at.replace([':', '.'], "-"))?,
            market: MarketId::parse_upbit("KRW-BTC")?,
            side,
            price_krw: PriceKrw::new(Decimal::new(1_005, 1))?,
            volume: AssetQuantity::new(Decimal::new(25, 3))?,
            funds_krw: QuoteAmount::new(Decimal::new(25_125, 4))?,
            observed_at_utc: UtcTimestamp::parse_rfc3339(at)?,
        })
    }

    #[test]
    fn live_markers_map_bid_ask_sort_by_time_and_keep_unknown_fee_null()
    -> Result<(), Box<dyn std::error::Error>> {
        let fills = [
            fill(AutomationSide::Ask, "2026-12-01T00:05:00Z")?,
            fill(AutomationSide::Bid, "2026-12-01T00:01:00Z")?,
        ];

        let json = serde_json::to_value(live_markers(&fills))?;

        assert_eq!(json[0]["side"], "BUY");
        assert_eq!(json[0]["time_utc"], "2026-12-01T00:01:00Z");
        assert_eq!(json[1]["side"], "SELL");
        assert_eq!(json[0]["price"], "100.5");
        assert_eq!(json[0]["quantity"], "0.025");
        assert!(json[0]["fee_krw"].is_null());
        assert!(json[1]["fee_krw"].is_null());
        Ok(())
    }
}
