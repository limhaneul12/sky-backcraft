import type { AutomationSessionView } from '@/lib/contracts';

export type ManagementStatus = 'managed' | 'unmanaged' | 'at-risk' | 'flat';

/** Whether the account holds the session's base asset. `unknown` is its own answer. */
export type PositionHolding = 'held' | 'none' | 'unknown';

export type ReasonSeverity = 'unmanaged' | 'at-risk';

export type ManagementReasonCode =
  | 'SESSION_RECOVERY'
  | 'SESSION_PAUSED'
  | 'SESSION_STOPPED'
  | 'SESSION_BLOCKED_APPROVAL'
  | 'SESSION_FAULTED'
  | 'SESSION_STATE_UNRECOGNISED'
  | 'LIVE_POLICY_OFF'
  | 'SEND_SWITCH_OFF'
  | 'SEND_SWITCH_UNKNOWN'
  | 'ADMISSION_PAUSED'
  | 'ADMISSION_UNKNOWN'
  | 'EMERGENCY_LATCHED'
  | 'LIVE_GRANT_INACTIVE'
  | 'EXIT_ORDERS_BLOCKED'
  | 'UNRESOLVED_ORDER'
  | 'OPEN_ORDER_LIMIT'
  | 'INTERVAL_ORDER_LIMIT'
  | 'BALANCE_NOT_FRESH'
  | 'FEED_NOT_FRESH'
  | 'ADMISSION_UNRECOGNISED'
  | 'CANDLE_STALE'
  | 'NO_FINALIZED_CANDLE'
  | 'POSITION_UNKNOWN'
  | 'VIEW_STALE'
  | 'STOP_LOSS_NOT_ARMED';

export interface ManagementReason {
  code: ManagementReasonCode;
  severity: ReasonSeverity;
  /** Raw wire value or freshness level the sentence should show as given. */
  detail: string | null;
}

/** Quiet context that never changes the status by itself. */
export type ManagementNoteCode =
  | 'SESSION_RECOVERY'
  | 'ENTRIES_BLOCKED_BY_LOSS_LIMIT'
  | 'ASSET_EXPOSURE_UNKNOWN'
  | 'SESSION_OPEN_ORDERS'
  | 'CLOCK_SKEW_CANDLE_IN_FUTURE';

export interface ManagementNote {
  code: ManagementNoteCode;
  detail: string | null;
}

/**
 * Hard stop-loss, shown beside the status for any held position.
 * `none` is a legitimate configuration; `unknown` is never read as armed.
 */
export type StopLossState = 'armed' | 'none' | 'inactive' | 'unknown';

export interface PositionManagement {
  status: ManagementStatus;
  position: PositionHolding;
  /** Most severe first. Empty for `managed` and `flat`. */
  reasons: ManagementReason[];
  notes: ManagementNote[];
  stopLoss: StopLossState;
  /** Seconds since the last finalized candle closed; null when none was recorded or the clock is unparseable. */
  lastFinalizedAgeSeconds: number | null;
  maxFeedAgeSeconds: number;
  maxFeedAgeSource: 'session' | 'fallback';
  lastFinalizedCandleAt: string | null;
  /** Raw wire value of `recovery_reason`, shown as given. */
  recoveryReason: string | null;
  /** The wire `state`, raw. */
  sessionState: string;
  /** `capabilities.can_resume`; null when the projection is absent. */
  canResume: boolean | null;
  /** `live_order_control_available`: a shared send gate exists, so a disabled code means it is off. */
  orderControlAvailable?: boolean | null;
  /**
   * The server still sends this session's hard stop although the session is not RUNNING (a port of
   * `protective_stop_active` in `live_status_builder/management.rs`; fail closed).
   */
  protectiveStop: boolean;
}

export interface ManagementInputs {
  session: AutomationSessionView;
  nowMs: number;
  /** The shared send switch. null = the control projection did not say. */
  liveSendEnabled: boolean | null;
  /** Account-wide order admission paused. null = the control projection did not say. */
  orderAdmissionBlocked: boolean | null;
  emergencyLatched?: boolean;
  /** `live_order_control_available`; null = the control projection did not say. */
  orderControlAvailable?: boolean | null;
  /** The screen's own snapshot is old or failed to refresh, so state may have moved on. */
  viewStale?: boolean;
}
