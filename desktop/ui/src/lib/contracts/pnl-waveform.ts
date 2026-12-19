import type { DecimalString, UtcTimestamp } from './common';

/**
 * `POST /desktop/ui/pnl-waveform`: the paper book's intraday profit and loss, one curve per KST day.
 * Read only. Mirrors the Rust projection that serves it; both sides must change together.
 */
export interface PnlWaveformRequest {
  /** KST days ending today; the server defaults to 14 and caps at 31. */
  days?: number;
}

export interface PnlWaveformPoint {
  /** Minute of the KST day at the start of the bucket. */
  minute: number;
  /** Equity less the day's opening equity. */
  pnl_krw: DecimalString;
}

export interface PnlWaveformFill {
  /** Exact minute of the KST day (0..1439), not a bucket start. */
  minute: number;
  time_utc: UtcTimestamp;
  session_id: string;
  market: string;
  side: 'BUY' | 'SELL';
  price: DecimalString;
  quantity: DecimalString;
}

export interface PnlWaveformDay {
  /** `YYYY-MM-DD` in KST. */
  day_kst: string;
  pnl_krw: DecimalString;
  points: PnlWaveformPoint[];
  fills: PnlWaveformFill[];
}

export interface PnlWaveformResponse {
  book: 'PAPER';
  bucket_minutes: number;
  /** Oldest first. Only days that have data: a missing day is absent, never a flat line. */
  days: PnlWaveformDay[];
  session_count: number;
  latest_equity_krw: DecimalString | null;
  /** What was capped or skipped, in 합니다체; null when nothing was. */
  note_ko: string | null;
  as_of_utc: UtcTimestamp;
}
