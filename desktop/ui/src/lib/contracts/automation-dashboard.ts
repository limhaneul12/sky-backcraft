import type { AlexandriaDebriefReceipt, AutomationDailyDebrief } from './automation-debrief';
import type { AutomationSessionState, AutomationSessionView } from './automation-session';
import type { ContentHash, DecimalString, UtcTimestamp } from './common';
import type { AutomationReviewPositionRelease } from './control';
import type { RealtimeSubscriptionReadiness } from './realtime';

export type EntryBlockCategory =
  | 'EXECUTION_NOT_RUNNING'
  | 'TRADING_CONTROL_PAUSED'
  | 'TRANSMISSION_BLOCKED'
  | { POLICY_ENTRY_LIMIT_EXHAUSTED: { used: number; limit: number } }
  | 'MARKET_CONDITION_UNMET'
  | 'ENTRY_EVIDENCE_UNAVAILABLE'
  | 'NO_RECORDED_ENTRY_REQUEST'
  | { ADMISSION_BLOCKED: { reason: string } }
  | { DATA_BLOCKED_OR_STALE: { detail: string } }
  | { INSUFFICIENT_RISK_BUDGET: { reason: string } }
  | 'RECONCILIATION_REQUIRED';

export interface TradableReadinessBreakdown {
  execution_state: AutomationSessionState;
  data_ready: boolean;
  trading_control_active: boolean;
  transmission_permitted: boolean;
  order_capable: boolean;
  active_holding_risk_krw: DecimalString | null;
  can_enter_new_position: boolean;
  market_condition_satisfied?: boolean | null;
  recorded_decision_at_utc?: UtcTimestamp | null;
  entry_block_reasons: EntryBlockCategory[];
  cumulative_entries_used: number | null;
  cumulative_entry_limit: number | null;
}

export type AutomationProtectionBlocker =
  | 'POSITION_UNKNOWN'
  | 'HARD_STOP_NOT_CONFIGURED'
  | 'TRIGGER_UNAVAILABLE'
  | 'SESSION_NOT_RUNNING'
  | 'RECONCILIATION_REQUIRED'
  | 'UNRESOLVED_ORDERS'
  | 'ACCOUNT_UNAVAILABLE'
  | 'BALANCE_NOT_FRESH'
  | 'INSUFFICIENT_FREE_BALANCE'
  | 'FEED_NOT_FRESH'
  | 'MARKET_NOT_READY'
  | 'PRIVATE_NOT_READY'
  | 'EMERGENCY_STOP'
  | 'ADMISSION_BLOCKED'
  | 'LIVE_SEND_DISABLED'
  | 'ORDER_LIMIT'
  | 'ORDER_BOUNDS'
  | 'ORDER_RULES_UNKNOWN'
  | 'ADMISSION_UNKNOWN';

export interface AutomationProtectionAvailability {
  status: 'NO_POSITION' | 'UNKNOWN' | 'BLOCKED' | 'READY';
  strategy_quantity: DecimalString | null;
  hard_stop_configured: boolean;
  blockers: AutomationProtectionBlocker[];
}

export interface AutomationOperationalDashboard {
  session: AutomationSessionView;
  observed_at_utc: UtcTimestamp;
  feed_observed_at_utc: UtcTimestamp;
  market_readiness: RealtimeSubscriptionReadiness | null;
  market_regime?: {
    status: 'READY' | 'STALE' | 'INSUFFICIENT_HISTORY' | 'DATA_GAP' | 'UNAVAILABLE';
    source_cutoff_utc: UtcTimestamp | null;
    observation: {
      label?: string;
      regime?: string;
      classifier_revision?: string;
      vol_state?: string;
    } | null;
  } | null;
  entry_readiness?: TradableReadinessBreakdown | null;
  /** LIVE only. Prerequisites observed at observed_at_utc, never a standing exchange order. */
  protection_availability?: AutomationProtectionAvailability | null;
  daily_debrief?: AutomationDailyDebrief | null;
  latest_alexandria_receipt?: AlexandriaDebriefReceipt | null;
  review: {
    snapshot_digest: ContentHash;
    snapshot_at_utc: UtcTimestamp;
    mark_at_utc: UtcTimestamp | null;
    strategy_quantity: DecimalString | null;
    strategy_cost_krw: DecimalString | null;
    cumulative_net_pnl_krw: { value: DecimalString | null; unit: string; unavailable_reason: string | null };
    /** Omitted when there is none. */
    position_releases?: AutomationReviewPositionRelease[];
    max_drawdown_ratio: { value: DecimalString | null; unit: string; unavailable_reason: string | null };
  } | null;
  review_limit_reached: boolean;
}

export type AutomationSide = 'BID' | 'ASK';

export type AutomationOrderState =
  | 'RESERVED'
  | 'SUBMITTED_UNKNOWN'
  | 'OPEN'
  | 'PARTIALLY_FILLED'
  | 'FILLED'
  | 'CANCELLED'
  | 'REJECTED'
  | 'NEEDS_RECONCILIATION';

export interface AutomationOrderView {
  client_identifier: string;
  intent_id: string;
  market: string;
  side: AutomationSide | 'BUY' | 'SELL';
  state: AutomationOrderState;
  venue_order_uuid: string | null;
  requested_notional_krw: DecimalString;
  reserved_fee_krw: DecimalString;
  executed_volume: DecimalString;
  paid_fee_krw: DecimalString;
  locked_quote_krw: DecimalString | null;
  locked_base: DecimalString | null;
  trade_count: number;
  created_at_utc: UtcTimestamp;
  updated_at_utc: UtcTimestamp;
}

export interface AutomationFillView {
  trade_uuid: string;
  client_identifier: string;
  market: string;
  side: AutomationSide | 'BUY' | 'SELL';
  price_krw: DecimalString;
  volume: DecimalString;
  funds_krw: DecimalString;
  observed_at_utc: UtcTimestamp;
}
