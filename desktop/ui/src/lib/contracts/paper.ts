import type { CandleInterval, DecimalString, UtcTimestamp } from './common';
import type { PolicyRevisionRef } from './policy';
import type { ProviderRecoveryProgressSummary } from './realtime';

export interface PaperMarketSnapshot {
  market: string;
  model_id: string;
  initial_cash: DecimalString;
  cash_total: DecimalString;
  cash_free: DecimalString;
  cash_reserved: DecimalString;
  quantity: DecimalString;
  mark_price: DecimalString | null;
  equity: DecimalString | null;
  realized_pnl: DecimalString;
  unrealized_pnl: DecimalString | null;
  total_fees: DecimalString;
  drawdown_amount: DecimalString | null;
  drawdown_fraction: DecimalString | null;
  signal_count: number;
  fill_count: number;
  event_count: number;
  last_source_event_at: UtcTimestamp | null;
  last_finalized_candle_at: UtcTimestamp | null;
  last_account_mark_at: UtcTimestamp | null;
  last_heartbeat_at: UtcTimestamp | null;
  freshness: 'LIVE' | 'DELAYED' | 'STALE' | 'OFFLINE';
  verification: {
    status: 'PASS' | 'FAIL' | 'NOT_AVAILABLE';
    reason: string;
  };
}

export interface PaperSessionView {
  session_id: string;
  origin_request_id: string;
  state: 'RUNNING' | 'PAUSED' | 'STOPPED' | 'RECOVERY_REQUIRED';
  sequence: number;
  policy_ref: PolicyRevisionRef;
  decision_interval: CandleInterval;
  execution_resolution: CandleInterval;
  mode: 'SIMULATED';
  created_at: UtcTimestamp;
  started_at: UtcTimestamp;
  paused_at: UtcTimestamp | null;
  stopped_at: UtcTimestamp | null;
  last_evaluated_at: UtcTimestamp | null;
  event_count: number;
  markets: PaperMarketSnapshot[];
  recovery_cause?: 'FEED_GAP' | 'PROVIDER_GAP' | null;
  recovery_detail?: string | null;
}

export type PaperOverviewTone = 'ok' | 'warn' | 'err' | 'muted' | 'info';

export interface PaperWsBannerDto {
  tone: PaperOverviewTone | string;
  pulse: boolean;
  headline_ko: string;
  events_last_60s: number;
  last_received_at_utc: UtcTimestamp | null;
  recovery_pages_scanned: number | null;
  recovery_page_limit: number | null;
}

export interface PaperReconnectItemDto {
  disconnected_at_utc: UtcTimestamp;
  reconnected_at_utc: UtcTimestamp;
  duration_ms: number;
  reason: string;
  disconnected_hm_kst: string;
  duration_ko: string;
}

export interface PaperMarketOverviewDto {
  market: string;
  ws_status_label_ko: string;
  ws_status_tone: PaperOverviewTone | string;
  return_ratio: DecimalString | null;
  last_ws_received_at_utc: UtcTimestamp | null;
  recovery_progress: ProviderRecoveryProgressSummary | null;
}

export interface PaperSessionOverviewDto {
  session: PaperSessionView;
  strategy_name: string;
  rules_summary: string;
  interval_label_ko: string;
  state_label_ko: string;
  state_tone: PaperOverviewTone | string;
  market_views: PaperMarketOverviewDto[];
}

export interface PaperOverviewResponse {
  active_count: number;
  stopped_count: number;
  ws_banner: PaperWsBannerDto;
  recent_reconnects: PaperReconnectItemDto[];
  sessions: PaperSessionOverviewDto[];
}
