import type { DecimalString, UtcTimestamp } from './common';

/**
 * `POST /desktop/ui/pnl-waveform`: one book's intraday profit and loss, one curve per KST day.
 * PAPER is equity-based. LIVE is realized P&L only (net of fees, app trades only) as a step curve.
 * Read only. Mirrors the Rust projection that serves it; both sides must change together.
 */
export type PnlWaveformBook = 'PAPER' | 'LIVE';

export interface PnlWaveformRequest {
  /** KST days ending today; the server defaults to 14 and caps at 31. */
  days?: number;
  /** The server defaults to `PAPER`. */
  book?: PnlWaveformBook;
}

export interface PnlWaveformPoint {
  /** Minute of the KST day at the start of the bucket. */
  minute: number;
  /**
   * PAPER: equity less the day's opening equity. LIVE: realized P&L since the day's open; the held
   * level is repeated at the bucket before each change, so straight segments draw steps.
   */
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
  book: PnlWaveformBook;
  bucket_minutes: number;
  /** Oldest first. Only days that have data: a missing day is absent, never a flat line. Empty when `unavailable`. */
  days: PnlWaveformDay[];
  session_count: number;
  /** Always null for LIVE. */
  latest_equity_krw: DecimalString | null;
  /** What was capped or skipped and, for LIVE, what the curve covers and why it is unavailable, in 합니다체. */
  note_ko: string | null;
  /** Present and true when the book has no trustworthy number; show `note_ko`, never an empty chart as zero. */
  unavailable?: boolean;
  as_of_utc: UtcTimestamp;
}
