import type { ContentHash, DecimalString, UtcTimestamp } from './common';
import type { ExchangeReadMode } from './control';

export interface UpbitBalanceItem {
  currency: string;
  balance: DecimalString;
  locked: DecimalString;
  avg_buy_price: DecimalString;
  avg_buy_price_modified?: boolean;
  unit_currency?: string;
}

export interface UpbitAccountBalancesResponse {
  venue: string;
  mode: 'LIVE_HTTP_READ' | 'HERMETIC_MOCK';
  observed_at_utc: UtcTimestamp;
  accounts_count: number;
  balances: UpbitBalanceItem[];
}

export interface UpbitOrderRecord {
  uuid: string;
  identifier?: string | null;
  side: string;
  ord_type: string;
  price?: DecimalString | null;
  state: string;
  market: string;
  created_at?: string;
  volume?: DecimalString | null;
  remaining_volume?: DecimalString | null;
  executed_volume?: DecimalString | null;
  paid_fee?: DecimalString | null;
  locked?: DecimalString | null;
}

export interface UpbitOrdersPage {
  venue: string;
  exchange_read_mode: ExchangeReadMode;
  order_scope: string;
  observed_at_utc: UtcTimestamp;
  page: number | null;
  limit: number;
  returned_count: number;
  records: UpbitOrderRecord[];
  next_page: number | null;
  truncated_reason: string | null;
  snapshot_end_time_utc: UtcTimestamp | null;
  snapshot_digest: ContentHash | null;
}
