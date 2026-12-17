import type { AutomationFillView, AutomationOperationalDashboard, AutomationOrderView, EntryBlockCategory } from './automation-dashboard';
import type { AutomationAccountDayBaselineStatus, AutomationSessionView } from './automation-session';
import type { DecimalString } from './common';
import type { LiveOrderControlResponse, TradingControlStatus } from './control';
import type { LiveStatusProjection } from './live-status';
import type { DecisionAnalysisDecisionDetail, DecisionAnalysisDecisionRow, DecisionAnalysisOverviewResponse, PolicyConditionOutcome, PolicyConditionReason, PolicyConditionTraceRow } from './decision';
import type { PolicyConditionRole, PolicyRevision } from './policy';

export type LiveOpsGlyphDto = 'ok' | 'off' | 'warn' | 'error' | 'estop' | 'live' | 'unknown';

export interface LiveRosterStatusViewDto {
  glyph: LiveOpsGlyphDto | null;
  state_label: string;
  mode_glyph: LiveOpsGlyphDto | null;
  mode_label: string;
  combined_label: string;
  stop_only: boolean;
  has_row_warning: boolean;
  has_error: boolean;
}

export interface LiveRosterRowDto {
  session: AutomationSessionView;
  strategy_name: string;
  sort_rank: 0 | 1 | 2 | 3 | 4;
  status_view: LiveRosterStatusViewDto;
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
  text_with_glyph: string;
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
}

export interface ResolvedConditionOutcomeDto {
  status: PolicyConditionOutcome['status'];
  reason: PolicyConditionReason | null;
  label: string;
  detail_label: string;
  tone: 'ok' | 'err' | 'muted' | 'warn';
  is_short_circuited: boolean;
}

export interface ResolvedConditionEvidenceDto {
  text: string;
  sr_text: string;
  kind_label: string;
}

export interface ResolvedConditionRowDto {
  ast_path: string;
  tier: 1 | 2;
  role: PolicyConditionRole;
  role_label: string;
  display_name: string;
  expression: string;
  outcome: ResolvedConditionOutcomeDto;
  evidence: ResolvedConditionEvidenceDto | null;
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
}
