//! Read-only paper-book P&L waveform for the desktop main screen: one intraday curve per KST day.

use super::JobService;
use crate::contracts::{
    DEFAULT_PNL_WAVEFORM_DAYS, LabError, MAX_PNL_WAVEFORM_DAYS, MAX_PNL_WAVEFORM_FILLS,
    PNL_WAVEFORM_BUCKET_MINUTES, PnlWaveformBook, PnlWaveformRequest, PnlWaveformResponse,
    UtcTimestamp,
};

impl JobService {
    /// Build the waveform for the last `days` KST days ending today without lifecycle effects.
    ///
    /// # Errors
    /// `InvalidConfig` for `days: 0`; storage failures.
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
        let source = self
            .inner
            .database
            .call("desktop_pnl_waveform", move |store| {
                store.paper_pnl_waveform(window_start, MAX_PNL_WAVEFORM_FILLS)
            })
            .await?;
        let mut notes = Vec::new();
        if days > clamped {
            notes.push(format!(
                "요청한 {days}일 대신 최대 {MAX_PNL_WAVEFORM_DAYS}일만 표시합니다."
            ));
        }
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
            note_ko: (!notes.is_empty()).then(|| notes.join(" ")),
            as_of_utc,
        })
    }
}

/// UTC instant of KST midnight `days - 1` days before today in KST.
fn kst_window_start(as_of: UtcTimestamp, days: u32) -> Result<UtcTimestamp, LabError> {
    let kst = chrono::Duration::hours(9);
    let start_day = (as_of.0 + kst)
        .date_naive()
        .checked_sub_days(chrono::Days::new(u64::from(days.saturating_sub(1))))
        .ok_or_else(|| LabError::Internal("waveform window start is out of range".into()))?;
    Ok(UtcTimestamp(
        start_day.and_time(chrono::NaiveTime::MIN).and_utc() - kst,
    ))
}
