import type { AutomationFillView, AutomationOperationalDashboard, AutomationOrderView, EntryBlockCategory } from './automation-dashboard';
import type {
  AutomationAccountCapitalSummaryView,
  AutomationAccountDayBaselineStatus,
  AutomationRejectedAdoptionRequestPage,
  AutomationSessionView,
} from './automation-session';
import type { DecimalString } from './common';
import type { LiveOrderControlResponse, TradingControlStatus } from './control';
import type { LiveStatusProjection } from './live-status';
import type { DecisionAnalysisDecisionDetail, DecisionAnalysisDecisionRow, DecisionAnalysisOverviewResponse, PolicyConditionTraceRow } from './decision';
import type { PolicyConditionRole, PolicyRevision } from './policy';

export type LiveOpsGlyphDto = 'ok' | 'off' | 'warn' | 'error' | 'estop' | 'live' | 'unknown';

export type PositionManagementStatusDto = 'managed' | 'unmanaged' | 'at-risk' | 'flat';
export type PositionHoldingDto = 'held' | 'none' | 'unknown';
export type PositionReasonSeverityDto = 'unmanaged' | 'at-risk';
export type StopLossStateDto = 'armed' | 'none' | 'inactive' | 'unknown';
export type HardStopRunsDto = 'runs' | 'does-not-run' | 'unknown';

export interface PositionManagementReasonDto {
  code: string;
  severity: PositionReasonSeverityDto;
  detail?: string | null;
}

export interface PositionManagementDto {
  status: PositionManagementStatusDto;
  position: PositionHoldingDto;
  reasons: PositionManagementReasonDto[];
  stop_loss: StopLossStateDto;
  protective_stop: boolean;
  max_feed_age_seconds: number;
  last_finalized_age_seconds?: number | null;
  last_finalized_candle_at?: string | null;
  recovery_reason?: string | null;
  session_state: AutomationSessionView['state'] | string;
  can_resume?: boolean | null;
  order_control_available?: boolean | null;
}

export type TradingControlPermitDeniedDto =
  | 'EMERGENCY_LATCHED'
  | 'POLICY_OFF'
  | 'SEND_OFF'
  | 'STATE_REFUSED';

export interface TradingControlActionPermitDto {
  allowed: boolean;
  denied_code?: TradingControlPermitDeniedDto | null;
}

export interface TradingControlPermitsDto {
  start: TradingControlActionPermitDto;
  resume: TradingControlActionPermitDto;
  pause: TradingControlActionPermitDto;
}

export interface LiveRosterStatusViewDto {
  stop_only: boolean;
  has_row_warning: boolean;
  has_error: boolean;
}

export interface LiveRosterRowDto {
  session: AutomationSessionView;
  strategy_name: string;
  sort_rank: 0 | 1 | 2 | 3 | 4;
  status_view: LiveRosterStatusViewDto;
  holding?: PositionHoldingDto;
  hard_stop_runs?: HardStopRunsDto;
}

export type GateCellIdDto =
  | 'control_transmission'
  | 'realtime_market'
  | 'order_reconciliation'
  | 'daily_loss'
  | 'daily_notional_open_orders'
  | 'entry_quota';

export interface GateHeadlineDto {
  glyph: LiveOpsGlyphDto;
  text: string;
  reason_count: number;
  reasons: string[];
  raw_reasons: Array<EntryBlockCategory | string>;
  can_enter: boolean;
}

export interface GateCellDto {
  id: GateCellIdDto;
  title: string;
  glyph: LiveOpsGlyphDto | null;
  headline: string;
  detail: string;
  masked_sensitive: boolean;
  raw_value_krw: DecimalString | null;
  raw_limit_krw: DecimalString | null;
  ratio_pct: number | null;
}

export interface GateModelDto {
  headline: GateHeadlineDto;
  cells: GateCellDto[];
  raw_reasons: Array<EntryBlockCategory | string>;
  buy_refusals?: string[];
}

export interface ResolvedConditionRowDto {
  ast_path: string;
  tier: 1 | 2;
  role: PolicyConditionRole;
  role_ordinal: number;
  builtin_name?: string | null;
  expression?: string | null;
  raw_trace: PolicyConditionTraceRow;
}

export interface SelectedDecisionBundleDto {
  row: DecisionAnalysisDecisionRow;
  detail: DecisionAnalysisDecisionDetail;
  policy_revision: PolicyRevision | null;
  resolved_conditions: ResolvedConditionRowDto[];
}

/** Whether live orders are being sent. `UNKNOWN` is neither ON nor OFF. */
export type LiveSendStateName = 'ON' | 'OFF' | 'UNKNOWN';

/** The bundle's one live-send answer, with the read it came from. */
export interface LiveSendStatus {
  state: LiveSendStateName;
  /** Why the state is `UNKNOWN` (a code, then text). */
  reason?: string | null;
  /** `LIVE_ORDER_CONTROL`, `TRADING_CONTROL`, or `SESSION_READINESS` (inferred from the session). */
  source?: string | null;
  observed_at_utc?: string | null;
}

export interface DirectUpbitAssetHoldingDto {
  currency: string;
  total: DecimalString;
  free: DecimalString;
  locked: DecimalString;
  avg_buy_price_krw: DecimalString;
}

export interface DirectUpbitAccountReadDto {
  observed_at_utc: string;
  quote_total_krw: DecimalString;
  quote_free_krw: DecimalString;
  quote_locked_krw: DecimalString;
  assets: DirectUpbitAssetHoldingDto[];
}

export interface LiveOpsBundleResponse {
  server_kst_date: string;
  server_utc_date: string;
  /** True only when `live_send_state` is ON; also false when it is unknown. */
  live_send_enabled: boolean;
  /**
   * Optional only at this boundary: a server older than the UI does not send it, and that reads
   * as unknown, never as off.
   */
  live_send_state?: LiveSendStatus | null;
  /** Optional for the same reason: absent reads as "not known whether the roster is complete". */
  roster_truncated?: boolean | null;
  emergency_latched: boolean;
  trading_control: TradingControlStatus | null;
  live_order_control: LiveOrderControlResponse | null;
  roster: LiveRosterRowDto[];
  active_session: AutomationSessionView | null;
  active_strategy_name: string | null;
  dashboard: AutomationOperationalDashboard | null;
  gate_model: GateModelDto | null;
  orders: AutomationOrderView[];
  fills: AutomationFillView[];
  baseline: AutomationAccountDayBaselineStatus | null;
  decision_totals: DecisionAnalysisOverviewResponse['totals'] | null;
  decisions: DecisionAnalysisDecisionRow[];
  selected_decision: SelectedDecisionBundleDto | null;
  /** The server's one status answer; the desktop renders it and derives no status of its own. */
  live_status: LiveStatusProjection;
  /** Authoritative position-management assessment computed in Rust (`live_status_builder::management`). */
  position_management?: PositionManagementDto | null;
  /** Authoritative trading-control transition permits computed in Rust (`upbit::control::decide_transition`). */
  trading_control_permits?: TradingControlPermitsDto | null;
  /** Configured LIVE Upbit account identity (present even when zero LIVE sessions exist). */
  live_account_identity?: string | null;
  /** Account-wide LIVE capital cap and segregation summary. */
  account_capital_summary?: AutomationAccountCapitalSummaryView | null;
  /** Pending rejected `register_approval` requests (`DESKTOP_APPROVAL_REQUIRED`) awaiting owner confirmation. */
  rejected_adoption_requests?: AutomationRejectedAdoptionRequestPage | null;
  /** Direct live Upbit balance read shown on the Account tab when zero LIVE sessions exist. */
  direct_account_read?: DirectUpbitAccountReadDto | null;
}
