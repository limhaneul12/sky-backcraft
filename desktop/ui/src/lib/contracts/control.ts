import type { DecimalString, UtcTimestamp } from './common';

export type ExchangeReadMode = 'LIVE_READ' | 'MOCK';

export type TradingControlState =
  | 'DISABLED_BY_CONFIG'
  | 'STANDBY'
  | 'RUNNING'
  | 'PAUSED'
  | 'EMERGENCY_STOP_ACTIVE';

export interface TradingControlReceipt {
  request_id: string;
  action: 'status' | 'start' | 'resume' | 'pause' | 'emergency_stop';
  outcome: 'ACKNOWLEDGED' | 'DENIED';
  sequence: number;
  observed_at_utc: UtcTimestamp;
  denied_code?: string | null;
}

/** Response of `POST /desktop/ui/emergency-stop-clear`. */
/** `AutomationAccountReadSource` in Rust: the one value, a read taken from the venue. */
export type AutomationAccountReadSource = 'VENUE';

/** Answer of `POST /desktop/ui/account-read-refresh`: one fresh venue account read for a session. */
export interface AutomationAccountReadRefresh {
  observed_at_utc: string;
  source: AutomationAccountReadSource;
}

export interface EmergencyStopClearResponse {
  status: TradingControlStatus;
  receipt: {
    request_id: string;
    expected_sequence: number;
    sequence: number;
    reason: string;
    approval_evidence: string;
    live_order_sequence: number;
    cleared_at_utc: UtcTimestamp;
  };
  replayed: boolean;
}

/** Response of `POST /desktop/ui/position-release`. */
export interface AutomationPositionRelease {
  request_id: string;
  session_id: string;
  market: string;
  quantity: DecimalString;
  reason: string;
  approval_evidence: string;
  released_at_utc: UtcTimestamp;
  /** The server's fixed sentence on what a release means for the coins. */
  note: string;
  replayed: boolean;
}

/** Quantity the operator released after a sale outside the app: no fill, no price. */
export interface AutomationReviewPositionRelease {
  request_id: string;
  quantity: DecimalString;
  released_at_utc: UtcTimestamp;
  reason: string;
}

export interface TradingControlStatus {
  exchange_read_mode: ExchangeReadMode;
  live_trading_enabled: boolean;
  state: TradingControlState;
  sequence: number;
  observed_at_utc: UtcTimestamp;
  order_admission_blocked: boolean;
  emergency_latched: boolean;
  denied_code?: string | null;
  receipt?: TradingControlReceipt | null;
}

export interface LiveOrderControlReceipt {
  request_id: string;
  action: 'status' | 'enable' | 'disable' | 'request';
  outcome: 'ACKNOWLEDGED' | 'DENIED';
  sequence: number;
  boot_epoch: string;
  observed_at_utc: UtcTimestamp;
  denied_code?: string | null;
}

export interface LiveOrderControlResponse {
  boot_epoch: string;
  live_order_control_available: boolean;
  live_trading_enabled: boolean;
  sequence: number;
  observed_at_utc: UtcTimestamp;
  exchange_read_mode: ExchangeReadMode;
  order_admission_blocked: boolean;
  emergency_latched: boolean;
  confirmation_required: boolean;
  receipt?: LiveOrderControlReceipt | null;
}
