import type { CandleInterval, ContentHash, DecimalString, UtcTimestamp } from './common';

export interface CandleRecord {
  market: string;
  interval: CandleInterval;
  open_time_utc: UtcTimestamp;
  close_time_utc: UtcTimestamp;
  open: DecimalString;
  high: DecimalString;
  low: DecimalString;
  close: DecimalString;
  volume: DecimalString;
  quote_turnover: DecimalString;
  completed: boolean;
}

export interface DatasetCatalogEntry {
  dataset_id: string;
  markets: string[];
  data_resolution: CandleInterval;
  row_count: number;
  status: string;
  range_start: UtcTimestamp;
  range_end: UtcTimestamp;
  quality_issue_count: number;
  referenced: boolean;
}

export interface DatasetCatalogPage {
  total_count: number;
  unreferenced_count: number;
  items: DatasetCatalogEntry[];
}

export interface CollectionScheduleRecord {
  id: string;
  request: {
    request_id: string;
    markets: string[];
    interval: CandleInterval;
    lookback_bars: number;
    cadence_seconds: number;
    retry: { max_retries: number; backoff_seconds: number };
  };
  input_digest: ContentHash;
  status: 'active' | 'paused' | 'blocked';
  created_at: UtcTimestamp;
  next_action_at: UtcTimestamp;
  last_success_dataset_id: string | null;
  last_success_boundary: UtcTimestamp | null;
  recovery_state: string;
  recovery_attempt_count: number;
  pending_gap: { start: UtcTimestamp; end: UtcTimestamp } | null;
}

export interface CollectionFreshness {
  schedule_id: string;
  observed_at: UtcTimestamp;
  interval: CandleInterval;
  recovery_state: string;
  markets: Array<{
    market: string;
    expected_end: UtcTimestamp;
    latest_completed_end: UtcTimestamp | null;
    age_seconds: number | null;
    gap_count: number;
    consecutive_missing: number;
    state: string;
    state_reason: string;
    source_probe?: {
      attempted: boolean;
      source_has_boundary: boolean | null;
      note: string;
    } | null;
  }>;
}
