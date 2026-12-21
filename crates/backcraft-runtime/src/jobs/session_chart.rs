//! Read-only session chart: the candles one LIVE or PAPER session traded on plus every fill.
//!
//! Each kind is read in one owner call. LIVE fills carry no per-fill fee (fees are recorded per
//! order), so their `fee_krw` is null; the order fee is never spread across fills.

use super::JobService;
use crate::contracts::{
    AssetQuantity, AutomationFillView, AutomationSessionId, AutomationSessionMode,
    AutomationSessionState, AutomationSide, CandleInterval, CandleObservation, CandleRecord,
    DEFAULT_SESSION_CHART_CANDLES, FillId, FillRecord, FillTiming, LabError,
    MAX_SESSION_CHART_CANDLES, MAX_SESSION_CHART_MARKERS, MAX_SESSION_CHART_NATIVE_CANDLES,
    MarketId, PaperSessionId, PaperSessionState, PositionProtectionState, PriceKrw,
    SessionChartKind, SessionChartMarker, SessionChartPosition, SessionChartRequest,
    SessionChartResponse, SessionChartSpan, Side, SignedAmount, UtcTimestamp, resample,
};
use backcraft_storage::storage::PaperChartWindow;
use std::collections::BTreeMap;

/// Chart intervals a `SESSION` span may aggregate to, finest first.
const CHART_INTERVALS: [CandleInterval; 6] = [
    CandleInterval::M1,
    CandleInterval::M5,
    CandleInterval::M15,
    CandleInterval::H1,
    CandleInterval::H4,
    CandleInterval::D1,
];

impl JobService {
    /// Build the chart for one session without venue or lifecycle effects.
    ///
    /// # Errors
    /// `InvalidConfig` for a malformed id, an unknown session, `max_candles: 0`, a LIVE request
    /// naming a non-LIVE session, a `market` the session does not trade, `end_utc` with a
    /// `SESSION` span or a `SESSION` span on a LIVE session; `ResourceLimit` past the marker
    /// bound; when a session's bars cannot be aggregated, `DataGap` for misaligned or
    /// overlapping bars and `InvalidConfig` for an incomplete or indivisible one; storage
    /// failures.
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
        let span = request.span.unwrap_or_default();
        if span == SessionChartSpan::Session && request.end_utc.is_some() {
            return Err(LabError::InvalidConfig(
                "end_utc pages a RECENT chart; a SESSION span always ends at the newest bar".into(),
            ));
        }
        let as_of_utc = UtcTimestamp::now();
        match request.kind {
            SessionChartKind::Live => {
                if span == SessionChartSpan::Session {
                    return Err(LabError::InvalidConfig(
                        "a SESSION span is available for PAPER sessions only".into(),
                    ));
                }
                self.live_session_chart(request, max_candles, as_of_utc)
                    .await
            }
            SessionChartKind::Paper => {
                self.paper_session_chart(request, span, max_candles, as_of_utc)
                    .await
            }
        }
    }

    /// The LIVE half of [`Self::session_chart`]; always a `RECENT` span.
    async fn live_session_chart(
        &self,
        request: SessionChartRequest,
        max_candles: u32,
        as_of_utc: UtcTimestamp,
    ) -> Result<SessionChartResponse, LabError> {
        let session_id = AutomationSessionId::new(request.session_id)?;
        let requested_market = request.market;
        let end = request.end_utc;
        let policy = self.live_execution_policy();
        let (view, chart, verified) = self
            .inner
            .database
            .call("desktop_session_chart_live", move |store| {
                if store.automation_session_mode(&session_id)? != Some(AutomationSessionMode::Live)
                {
                    return Err(LabError::InvalidConfig(format!(
                        "not a LIVE automation session: {session_id}"
                    )));
                }
                let view =
                    store.automation_get_session_with_policy(&session_id, as_of_utc, policy)?;
                if let Some(requested) = requested_market
                    && requested != view.market.code()
                {
                    return Err(LabError::InvalidConfig(format!(
                        "market {requested} is not traded by this LIVE session; allowed: {}",
                        view.market.code()
                    )));
                }
                let chart = store.automation_session_chart(
                    &view,
                    max_candles,
                    end,
                    MAX_SESSION_CHART_MARKERS,
                )?;
                let verified = store.automation_verified_session_position(&view)?;
                Ok((view, chart, verified))
            })
            .await?;
        let candles_note_ko = chart
            .candles
            .is_empty()
            .then(|| "이 세션에 저장된 캔들이 아직 없습니다.".to_owned());
        let candles = chart
            .candles
            .into_iter()
            .map(|observation| observation.candle)
            .collect::<Vec<_>>();
        let forming_candle = (end.is_none() && view.state == AutomationSessionState::Running)
            .then(|| self.forming_candle(&view.market, view.decision_interval, &candles, as_of_utc))
            .flatten();
        let (open_position, position_note_ko) = live_position(
            &view.market,
            view.releasable_quantity,
            view.protection,
            verified,
        );
        Ok(SessionChartResponse {
            kind: SessionChartKind::Live,
            session_id: view.session_id.to_string(),
            market: view.market.code(),
            markets: vec![view.market.code()],
            interval: view.decision_interval,
            span: SessionChartSpan::Recent,
            candle_interval: view.decision_interval,
            candles,
            has_older: chart.has_older,
            markers: live_markers(&chart.fills),
            candles_note_ko,
            open_position,
            position_note_ko,
            forming_candle,
            as_of_utc,
        })
    }

    /// The PAPER half of [`Self::session_chart`].
    async fn paper_session_chart(
        &self,
        request: SessionChartRequest,
        span: SessionChartSpan,
        max_candles: u32,
        as_of_utc: UtcTimestamp,
    ) -> Result<SessionChartResponse, LabError> {
        let session_id = PaperSessionId::new(request.session_id)?;
        let read_id = session_id.clone();
        let requested_market = request.market;
        let first_market_by_default = requested_market.is_none();
        let end = request.end_utc;
        let window = match span {
            SessionChartSpan::Recent => PaperChartWindow::Recent { max_candles, end },
            SessionChartSpan::Session => PaperChartWindow::Session,
        };
        let source = self
            .inner
            .database
            .call("desktop_session_chart_paper", move |store| {
                store.paper_session_chart_source(
                    &read_id,
                    requested_market.as_deref(),
                    window,
                    MAX_SESSION_CHART_MARKERS,
                )
            })
            .await?;
        let mut notes = Vec::new();
        if source.observations.is_empty() && source.missing_candles == 0 {
            notes.push("이 세션이 처리한 캔들이 아직 없습니다.".to_owned());
        }
        if source.missing_candles > 0 {
            notes.push(format!(
                "세션이 참조한 캔들 {}개의 원본이 저장소에 없어 표시하지 않습니다.",
                source.missing_candles
            ));
        }
        if first_market_by_default && source.markets.len() > 1 {
            notes.push(format!(
                "이 세션은 마켓 {}개를 거래합니다. 첫 마켓 {}만 표시합니다.",
                source.markets.len(),
                source.market.code()
            ));
        }
        let (candle_interval, candles, has_older) = match span {
            SessionChartSpan::Recent => (
                source.interval,
                source
                    .observations
                    .into_iter()
                    .map(|observation| observation.candle)
                    .collect(),
                source.has_older,
            ),
            SessionChartSpan::Session => {
                if source.has_older {
                    notes.push(format!(
                        "세션이 길어 최근 원본 봉 {MAX_SESSION_CHART_NATIVE_CANDLES}개만 묶어 표시합니다."
                    ));
                }
                let (interval, candles, dropped) =
                    aggregate_session(&source.observations, source.interval, max_candles)?;
                (interval, candles, source.has_older || dropped)
            }
        };
        let mut markers = paper_markers(&source.fills, &source.closing_fills);
        if span == SessionChartSpan::Session
            && let Some(first) = candles.first()
        {
            markers.retain(|marker| marker.time_utc >= first.open_time_utc);
        }
        let forming_candle = (span == SessionChartSpan::Recent
            && end.is_none()
            && source.state == PaperSessionState::Running)
            .then(|| self.forming_candle(&source.market, source.interval, &candles, as_of_utc))
            .flatten();
        Ok(SessionChartResponse {
            kind: SessionChartKind::Paper,
            session_id: session_id.as_str().to_owned(),
            market: source.market.code(),
            markets: source.markets.iter().map(MarketId::code).collect(),
            interval: source.interval,
            span,
            candle_interval,
            candles,
            has_older,
            markers,
            candles_note_ko: (!notes.is_empty()).then(|| notes.join(" ")),
            // shortcut: paper keeps no average entry price in any projection; add one there first.
            open_position: None,
            position_note_ko: None,
            forming_candle,
            as_of_utc,
        })
    }

    /// The feed's in-progress bar for one market and interval, only while it is still open and
    /// newer than every returned bar.
    fn forming_candle(
        &self,
        market: &MarketId,
        interval: CandleInterval,
        candles: &[CandleRecord],
        now: UtcTimestamp,
    ) -> Option<CandleRecord> {
        let candle = self
            .inner
            .public_market_feed
            .as_ref()?
            .forming_candle(market, interval)?;
        let newer = candles
            .last()
            .is_none_or(|last| candle.open_time_utc > last.open_time_utc);
        (newer && candle.close_time_utc > now).then_some(candle)
    }
}

/// The finest chart interval at or above `native` whose bar count fits `max_candles`, built
/// from the native bars that exist; past `D1` the newest `max_candles` bars are kept.
/// A bar whose bucket closes after the newest native bar is still forming: `completed: false`.
///
/// # Errors
/// From `resample`: `DataGap` for misaligned or overlapping bars, `InvalidConfig` for an
/// incomplete or indivisible one.
fn aggregate_session(
    observations: &[CandleObservation],
    native: CandleInterval,
    max_candles: u32,
) -> Result<(CandleInterval, Vec<CandleRecord>, bool), LabError> {
    let wanted = usize::try_from(max_candles)
        .map_err(|_| LabError::InvalidConfig("session chart candle count is too large".into()))?;
    let Some(newest_close) = observations
        .last()
        .map(|observation| observation.candle.close_time_utc)
    else {
        return Ok((native, Vec::new(), false));
    };
    let mut chosen = (native, Vec::new());
    for target in CHART_INTERVALS
        .into_iter()
        .filter(|target| target.duration() >= native.duration())
    {
        let bars = if target == native {
            observations
                .iter()
                .map(|observation| observation.candle.clone())
                .collect::<Vec<_>>()
        } else {
            resample(observations, target)?
                .into_iter()
                .map(|observation| {
                    let mut candle = observation.candle;
                    candle.completed = candle.close_time_utc <= newest_close;
                    candle
                })
                .collect()
        };
        let fits = bars.len() <= wanted;
        chosen = (target, bars);
        if fits {
            break;
        }
    }
    let (interval, mut bars) = chosen;
    let dropped = bars.len().saturating_sub(wanted);
    bars.drain(..dropped);
    Ok((interval, bars, dropped > 0))
}

/// The LIVE session's own open position; the stop only while active. The view's quantity is the
/// session's, its average and stop the account episode's: shown only when both agree with the
/// session's own verified fold (`verified`), never a pooled average under a session quantity.
/// A held quantity that cannot be shown gets a note instead, so it never reads as flat.
fn live_position(
    market: &MarketId,
    releasable: Option<AssetQuantity>,
    protection: Option<PositionProtectionState>,
    verified: Option<(AssetQuantity, PriceKrw)>,
) -> (Option<SessionChartPosition>, Option<String>) {
    let position = verified
        .zip(protection)
        .and_then(|((quantity, average), protection)| {
            (releasable == Some(quantity) && protection.average_fill_price == Some(average)).then(
                || SessionChartPosition {
                    market: market.clone(),
                    quantity,
                    avg_entry_price: average,
                    hard_stop_price: protection
                        .protection_active
                        .then_some(protection.stop_loss_trigger_price)
                        .flatten(),
                },
            )
        });
    let note = releasable
        .filter(|held| position.is_none() && held.get() > rust_decimal::Decimal::ZERO)
        .map(|held| {
            format!(
                "이 세션의 기록상 보유 수량은 {} {}이지만 계좌 기록과 이 세션의 체결 기록이 일치하는지 확인되지 않아 평균 진입가와 손절가를 표시하지 않습니다.",
                held.get().normalize(),
                market.base
            )
        });
    (position, note)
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
                realized_pnl_krw: None,
            }
        })
        .collect::<Vec<_>>();
    markers.sort_by_key(|marker| marker.time_utc);
    markers
}

fn paper_markers(
    fills: &[FillRecord],
    closing_fills: &BTreeMap<FillId, SignedAmount>,
) -> Vec<SessionChartMarker> {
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
            realized_pnl_krw: closing_fills.get(&fill.fill_id).copied(),
        })
        .collect::<Vec<_>>();
    markers.sort_by_key(|marker| marker.time_utc);
    markers
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{AutomationOrderIdentifier, QuoteAmount};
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

    fn minute_bar(minute: i64) -> Result<CandleObservation, LabError> {
        let open = UtcTimestamp::parse_rfc3339("2026-12-01T00:00:00Z")?;
        let open = UtcTimestamp(open.0 + chrono::Duration::minutes(minute));
        let price = PriceKrw::new(Decimal::from(100 + minute))?;
        let candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::M1,
            open_time_utc: open,
            close_time_utc: UtcTimestamp(open.0 + chrono::Duration::minutes(1)),
            open: price,
            high: price,
            low: price,
            close: price,
            volume: AssetQuantity::new(Decimal::ONE)?,
            quote_turnover: QuoteAmount::new(Decimal::from(100 + minute))?,
            completed: true,
        };
        let content_digest = crate::contracts::observation_digest(&candle)?;
        Ok(CandleObservation {
            id: crate::contracts::ObservationId::from_seed(content_digest.as_str()),
            candle,
            content_digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        })
    }

    #[test]
    fn session_span_picks_the_finest_fitting_interval_without_filling_gaps()
    -> Result<(), Box<dyn std::error::Error>> {
        // Minutes 0..=22 with 5..=9 missing: five-minute buckets 0, 10, 15 and a forming 20.
        let bars = (0..=22)
            .filter(|minute| !(5..=9).contains(minute))
            .map(minute_bar)
            .collect::<Result<Vec<_>, _>>()?;

        let (interval, candles, dropped) = aggregate_session(&bars, CandleInterval::M1, 4)?;

        assert_eq!(interval, CandleInterval::M5);
        assert!(!dropped);
        let opens = candles
            .iter()
            .map(|candle| candle.open_time_utc.0.format("%M").to_string())
            .collect::<Vec<_>>();
        assert_eq!(opens, ["00", "10", "15", "20"]);
        assert_eq!(candles[1].open.get(), Decimal::from(110));
        assert_eq!(candles[1].close.get(), Decimal::from(114));
        assert!(candles[2].completed);
        // Minutes 20..=22 of the 20..25 bucket exist; the bucket has not closed yet.
        assert!(!candles[3].completed);

        let (interval, candles, dropped) = aggregate_session(&bars, CandleInterval::M1, 1)?;
        // Every bar falls in one hour, so the hour is the finest interval that fits one bar.
        assert_eq!(interval, CandleInterval::H1);
        assert_eq!(candles.len(), 1);
        assert!(!dropped);
        Ok(())
    }

    #[test]
    fn live_position_shows_only_an_agreed_position_and_only_an_active_stop() -> Result<(), LabError>
    {
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let qty = |raw: i64| AssetQuantity::new(Decimal::from(raw));
        let price = |raw: i64| PriceKrw::new(Decimal::from(raw));
        let protection = |active: bool| -> Result<PositionProtectionState, LabError> {
            Ok(PositionProtectionState {
                average_fill_price: Some(price(110)?),
                strategy_reference_price: Some(price(120)?),
                stop_loss_trigger_price: Some(price(108)?),
                estimated_liquidation_price: None,
                protection_active: active,
            })
        };
        let verified = Some((qty(2)?, price(110)?));
        let shown = |releasable: i64, active: bool, verified| -> Result<_, LabError> {
            let (position, note) = live_position(
                &market,
                Some(qty(releasable)?),
                Some(protection(active)?),
                verified,
            );
            assert_eq!(
                position.is_none(),
                note.is_some(),
                "a held quantity is shown or noted"
            );
            Ok(position)
        };

        let active = shown(2, true, verified)?.ok_or_else(|| LabError::Internal("shown".into()))?;
        assert_eq!(
            (
                active.quantity,
                active.avg_entry_price,
                active.hard_stop_price
            ),
            (qty(2)?, price(110)?, Some(price(108)?))
        );
        // A stop that is not judged is never drawn; the position still is.
        let inactive =
            shown(2, false, verified)?.ok_or_else(|| LabError::Internal("shown".into()))?;
        assert_eq!(inactive.hard_stop_price, None);
        // The session's quantity or the account average disagrees with the verified fold.
        assert_eq!(shown(3, true, verified)?, None);
        assert_eq!(shown(2, true, Some((qty(2)?, price(150)?)))?, None);
        assert_eq!(shown(2, true, None)?, None);

        // A bought 1 at 100, B 1 at 200 and B sold its 1: A still holds 1, but the account's
        // pooled average is 150, so nothing is verified. Unknown, not flat: the note says so.
        let (position, note) = live_position(&market, Some(qty(1)?), Some(protection(true)?), None);
        assert_eq!(position, None);
        assert_eq!(
            note.as_deref(),
            Some(
                "이 세션의 기록상 보유 수량은 1 BTC이지만 계좌 기록과 이 세션의 체결 기록이 일치하는지 확인되지 않아 평균 진입가와 손절가를 표시하지 않습니다."
            )
        );
        // Flat is flat: no position and no note.
        assert_eq!(
            live_position(&market, Some(qty(0)?), Some(protection(true)?), None),
            (None, None)
        );
        assert_eq!(live_position(&market, None, None, None), (None, None));
        Ok(())
    }
}
