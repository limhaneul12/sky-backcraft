//! Read-only book P&L waveform for the desktop main screen: one intraday curve per KST day.
//! PAPER is equity-based; LIVE is realized P&L only, from each LIVE session's review.

use super::JobService;
use super::portfolio_overview::{LIVE_ROSTER_LIMIT, REVIEW_CAPACITY_BUSY};
use crate::contracts::{
    DEFAULT_PNL_WAVEFORM_DAYS, LabError, MAX_PNL_WAVEFORM_DAYS, MAX_PNL_WAVEFORM_FILLS,
    PNL_WAVEFORM_BUCKET_MINUTES, PnlWaveformBook, PnlWaveformRequest, PnlWaveformResponse,
    UtcTimestamp,
};

const LIVE_SCOPE_NOTE: &str = "실거래 곡선은 앱이 체결한 매도의 실현 손익(수수료 차감)만 \
    표시합니다. 보유 중인 포지션의 평가 손익 변화는 포함하지 않습니다. 앱 밖에서 한 거래는 \
    포함하지 않습니다.";

impl JobService {
    /// Build the waveform for the last `days` KST days ending today without lifecycle effects.
    ///
    /// # Errors
    /// `InvalidConfig` for `days: 0`; storage failures; cancellation.
    pub async fn pnl_waveform(
        &self,
        request: PnlWaveformRequest,
    ) -> Result<PnlWaveformResponse, LabError> {
        let days = match request.days {
            Some(0) => return Err(LabError::InvalidConfig("days must be at least 1".into())),
            Some(days) => days,
            None => DEFAULT_PNL_WAVEFORM_DAYS,
        };
        let clamped = days.min(MAX_PNL_WAVEFORM_DAYS);
        let as_of_utc = UtcTimestamp::now();
        let window_start = kst_window_start(as_of_utc, clamped)?;
        let mut notes = Vec::new();
        if days > clamped {
            notes.push(format!(
                "요청한 {days}일 대신 최대 {MAX_PNL_WAVEFORM_DAYS}일만 표시합니다."
            ));
        }
        let mut response = match request.book {
            PnlWaveformBook::Paper => {
                self.paper_pnl_waveform(window_start, as_of_utc, &mut notes)
                    .await?
            }
            PnlWaveformBook::Live => self.live_pnl_waveform(window_start, &mut notes).await?,
        };
        response.note_ko = (!notes.is_empty()).then(|| notes.join(" "));
        Ok(response)
    }

    async fn paper_pnl_waveform(
        &self,
        window_start: UtcTimestamp,
        as_of_utc: UtcTimestamp,
        notes: &mut Vec<String>,
    ) -> Result<PnlWaveformResponse, LabError> {
        let source = self
            .inner
            .database
            .call("desktop_pnl_waveform", move |store| {
                store.paper_pnl_waveform(window_start, MAX_PNL_WAVEFORM_FILLS)
            })
            .await?;
        if source.fills_capped {
            notes.push(format!(
                "체결이 많아 최근 {MAX_PNL_WAVEFORM_FILLS}건만 표시합니다."
            ));
        }
        if source.skipped_rows > 0 {
            notes.push(format!(
                "필요한 값이 없거나 해석할 수 없는 기록 {}건을 제외했습니다.",
                source.skipped_rows
            ));
        }
        Ok(PnlWaveformResponse {
            book: PnlWaveformBook::Paper,
            bucket_minutes: PNL_WAVEFORM_BUCKET_MINUTES,
            days: source.days,
            session_count: source.session_count,
            latest_equity_krw: source.latest_equity,
            note_ko: None,
            unavailable: false,
            as_of_utc,
        })
    }

    /// The LIVE reviews of the home screen's cumulative realized P&L, from the overview's cached
    /// pass: no review of its own, so both figures come from one read and cannot disagree.
    async fn live_pnl_waveform(
        &self,
        window_start: UtcTimestamp,
        notes: &mut Vec<String>,
    ) -> Result<PnlWaveformResponse, LabError> {
        notes.push(LIVE_SCOPE_NOTE.to_owned());
        let pass = self.live_review_pass().await?;
        let truncated = pass.truncated;
        let source = backcraft_storage::storage::live_pnl_waveform(
            if truncated { &[] } else { &pass.sessions },
            window_start,
            MAX_PNL_WAVEFORM_FILLS,
            if truncated {
                None
            } else {
                pass.beyond_kept_fills
            },
        )?;
        let unavailable = truncated || !source.unavailable.is_empty();
        if truncated {
            notes.push(format!(
                "실거래 세션이 {LIVE_ROSTER_LIMIT}개를 넘어 모두 읽을 수 없으므로 곡선을 \
                 표시하지 않습니다."
            ));
        } else if source
            .unavailable
            .keys()
            .all(|reason| reason == REVIEW_CAPACITY_BUSY)
            && unavailable
        {
            notes.push(
                "다른 검토가 진행 중이어서 지금은 곡선을 표시할 수 없습니다. 잠시 후 다시 \
                 시도해 주십시오."
                    .to_owned(),
            );
        } else if unavailable {
            let reasons = source
                .unavailable
                .iter()
                .map(|(reason, count)| format!("{reason} {count}개"))
                .collect::<Vec<_>>()
                .join(", ");
            notes.push(format!(
                "실현 손익을 확정할 수 없는 실거래 세션이 있어 곡선을 표시하지 않습니다 \
                 (사유: {reasons})."
            ));
        } else if source.fills_capped {
            notes.push(format!(
                "체결이 많아 최근 {MAX_PNL_WAVEFORM_FILLS}건만 표시합니다. 실현 손익은 모든 \
                 체결을 반영합니다."
            ));
        }
        Ok(PnlWaveformResponse {
            book: PnlWaveformBook::Live,
            bucket_minutes: PNL_WAVEFORM_BUCKET_MINUTES,
            days: source.days,
            session_count: source.session_count,
            latest_equity_krw: None,
            note_ko: None,
            unavailable,
            // The data is as of the shared review pass, up to the overview's cache TTL old.
            as_of_utc: pass.as_of_utc,
        })
    }
}

/// UTC instant of KST midnight `days - 1` days before today in KST.
pub(super) fn kst_window_start(as_of: UtcTimestamp, days: u32) -> Result<UtcTimestamp, LabError> {
    let kst = chrono::Duration::hours(9);
    let start_day = (as_of.0 + kst)
        .date_naive()
        .checked_sub_days(chrono::Days::new(u64::from(days.saturating_sub(1))))
        .ok_or_else(|| LabError::Internal("waveform window start is out of range".into()))?;
    Ok(UtcTimestamp(
        start_day.and_time(chrono::NaiveTime::MIN).and_utc() - kst,
    ))
}
