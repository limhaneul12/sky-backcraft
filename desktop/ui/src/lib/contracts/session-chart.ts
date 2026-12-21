import type { CandleInterval, DecimalString, UtcTimestamp } from './common';
import type { CandleRecord } from './market-data';

/**
 * `POST /desktop/ui/session-chart`: the candles a session traded on plus every fill as a marker.
 * Read only. Mirrors the Rust projection that serves it; both sides must change together.
 */
export type SessionChartKind = 'LIVE' | 'PAPER';

/**
 * `RECENT`: the newest `max_candles` native bars (optionally ending at `end_utc`).
 * `SESSION` (PAPER only): the whole session aggregated to the finest interval that fits.
 */
export type SessionChartSpan = 'RECENT' | 'SESSION';

export interface SessionChartRequest {
  kind: SessionChartKind;
  session_id: string;
  /** Newest candles kept when the session is longer than this; the server caps it. */
  max_candles?: number;
  /** One of the session's markets (exact code); omitted charts the first market. */
  market?: string | null;
  /** Omitted means `RECENT`. */
  span?: SessionChartSpan | null;
  /** `RECENT` only: newest bars whose close is at or before this instant (paging back). */
  end_utc?: UtcTimestamp | null;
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
  /**
   * Only on the last fill of a closed round trip (PAPER), and it is the whole round trip's net
   * realized P&L, not this fill's: every exit's proceeds less the cost basis they removed, less
   * every entry and exit fee of the round trip. Absent on every other fill, earlier partial
   * exits included.
   */
  realized_pnl_krw?: DecimalString;
}

/** The session's open position on the charted market (LIVE only today). */
export interface SessionChartPosition {
  market: string;
  quantity: DecimalString;
  avg_entry_price: DecimalString;
  /** The session's evaluated hard-stop trigger; absent when no active stop exists. */
  hard_stop_price?: DecimalString;
}

export interface SessionChartResponse {
  kind: SessionChartKind;
  session_id: string;
  /** The charted market. */
  market: string;
  /** Every market the session trades, in session order; `market` is one of them. */
  markets: string[];
  /** The session's own decision interval. */
  interval: CandleInterval;
  span: SessionChartSpan;
  /** Interval of `candles`; coarser than `interval` when a `SESSION` span was aggregated. */
  candle_interval: CandleInterval;
  candles: CandleRecord[];
  /** Bars exist before the first returned one. */
  has_older: boolean;
  markers: SessionChartMarker[];
  /** Why candles are missing or partial, in 합니다체; null when complete. */
  candles_note_ko: string | null;
  /** Null when the session holds nothing on `market` or no projection reports an entry price. */
  open_position: SessionChartPosition | null;
  /**
   * Present only when the session's own records show a holding whose average entry and stop could
   * not be verified against the account record, so `open_position` is null. Server Korean sentence.
   */
  position_note_ko?: string;
  /** The bar still forming on the live feed (`completed: false`); null unless RECENT, unpaged and running. */
  forming_candle: CandleRecord | null;
  as_of_utc: UtcTimestamp;
}
