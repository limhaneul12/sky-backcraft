import type { CandleInterval, ContentHash, UtcTimestamp } from './common';

export type RealtimeConnectionState =
  | 'UNAVAILABLE'
  | 'IDLE'
  | 'CONNECTING'
  | 'RECOVERING'
  | 'READY'
  | 'STALE'
  | 'STOPPED'
  | 'ERROR';

export interface RealtimeReconnectSample {
  disconnected_at_utc: UtcTimestamp;
  reconnected_at_utc: UtcTimestamp;
  duration_ms: number;
  reason: string;
}

export interface RealtimeThroughputSample {
  at_utc: UtcTimestamp;
  events_per_min: number;
  disconnected: boolean;
}

export interface ProviderAbsenceSummary {
  proof_id: ContentHash;
  start_utc: UtcTimestamp;
  end_utc: UtcTimestamp;
}

export interface ProviderRecoveryProgressSummary {
  next_page_to_utc: UtcTimestamp | null;
  pages_scanned: number;
  rows_scanned: number;
  page_limit: number;
  row_limit: number;
  pending_absence_confirmation: boolean;
}

export interface RealtimeSubscriptionReadiness {
  market: string;
  interval: CandleInterval;
  ready: boolean;
  blockers?: string[];
  pending_rest_confirmation?: boolean;
  revision_snapshot_count?: number;
  last_revision_open_time_utc?: UtcTimestamp | null;
  last_revision_detected_at_utc?: UtcTimestamp | null;
  last_received_at_utc?: UtcTimestamp | null;
  provider_at_utc?: UtcTimestamp | null;
  latest_websocket_open_time_utc?: UtcTimestamp | null;
  latest_rest_close_time_utc?: UtcTimestamp | null;
  last_rest_fetched_at_utc?: UtcTimestamp | null;
  confirmed_provider_absence_spans?: ProviderAbsenceSummary[];
  provider_recovery_progress?: ProviderRecoveryProgressSummary | null;
}

/** Present only while the owner waits for its next automatic attempt. There is no attempt cap. */
export interface RealtimeRetryView {
  attempt: number;
  /** Jittered delay before the next attempt. */
  backoff_ms: number;
  next_retry_at_utc: UtcTimestamp;
}

export interface RealtimeFeedStatus {
  state: RealtimeConnectionState;
  /** Current sanitized failure category. Never display unknown codes or infer a cause from history. */
  failure_code?: string | null;
  connection_count: number;
  subscription_count: number;
  last_received_at_utc: UtcTimestamp | null;
  last_reconciled_at_utc: UtcTimestamp | null;
  reconnect_count: number;
  dropped_messages: number;
  ready_for_decisions: boolean;
  readiness_blockers?: string[];
  subscription_readiness?: RealtimeSubscriptionReadiness[];
  // Phase 4 additive telemetry fields from rt-core
  received_event_count?: number;
  events_last_60s?: number;
  disconnect_count?: number;
  last_disconnected_at_utc?: UtcTimestamp | null;
  last_reconnect_duration_ms?: number | null;
  total_downtime_ms?: number;
  recent_reconnects?: RealtimeReconnectSample[];
  throughput_history?: RealtimeThroughputSample[];
  retry?: RealtimeRetryView;
}

export interface RealtimeStatus {
  observed_at_utc: UtcTimestamp;
  market: RealtimeFeedStatus;
  private: RealtimeFeedStatus;
}
