import type { CandleInterval, DecimalString, UtcTimestamp } from './common';
import type { CandleRecord } from './market-data';

/**
 * `POST /desktop/ui/session-chart`: the candles a session traded on plus every fill as a marker.
 * Read only. Mirrors the Rust projection that serves it; both sides must change together.
 */
export type SessionChartKind = 'LIVE' | 'PAPER';

export interface SessionChartRequest {
  kind: SessionChartKind;
  session_id: string;
  /** Newest candles kept when the session is longer than this; the server caps it. */
  max_candles?: number;
}

export interface SessionChartMarker {
  time_utc: UtcTimestamp;
  side: 'BUY' | 'SELL';
  price: DecimalString;
  quantity: DecimalString;
  /** KRW fee; null when the source did not record one (never 0 for unknown). */
  fee_krw: DecimalString | null;
  order_id: string | null;
  /** Plain-language label for the marker, 합니다체 not required (short noun phrase). */
  text: string;
}

export interface SessionChartResponse {
  kind: SessionChartKind;
  session_id: string;
  market: string;
  interval: CandleInterval;
  candles: CandleRecord[];
  markers: SessionChartMarker[];
  /** Why candles are missing or partial, in 합니다체; null when complete. */
  candles_note_ko: string | null;
  as_of_utc: UtcTimestamp;
}
