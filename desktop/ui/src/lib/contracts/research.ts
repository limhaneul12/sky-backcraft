import type { ContentHash, DecimalString, JobStatus, ModelStatus, StrategyKind, UtcTimestamp, ValidationStatus } from './common';
import type { CandleRecord } from './market-data';
import type { PolicyRevisionRef } from './policy';

export interface RunHistoryEntry {
  run_id: string;
  job_id: string;
  attempt_id: string;
  plan_id: string;
  created_at: UtcTimestamp;
  status: JobStatus;
  input_digest: ContentHash;
  semantic_digest: ContentHash | null;
  completed_models: number;
  blocked_models: number;
  failed_models: number;
  model_count: number;
  policy_revisions: PolicyRevisionRef[];
}

export interface ValidationResultSummary {
  check_id: string;
  status: ValidationStatus;
  input_digest: ContentHash;
  checked_models: number;
  checked_fills: number;
  checked_marks: number;
  finding_count: number;
  findings: string[];
  truncated_reason?: string | null;
}

export interface ModelResultSummary {
  model_id: string;
  market: string;
  strategy: StrategyKind;
  policy_ref?: PolicyRevisionRef | null;
  status?: ModelStatus | null;
  status_reason?: string | null;
  last_event_seq: number;
  signal_count: number;
  order_event_count: number;
  fill_count: number;
  account_mark_count: number;
  episode_count: number;
  initial_cash: DecimalString;
  terminal_equity?: DecimalString | null;
  total_fees?: DecimalString | null;
  total_return_ratio?: DecimalString | null;
  embedded_price_cost_quote?: DecimalString | null;
  win_rate?: DecimalString | null;
  payoff_ratio_r?: DecimalString | null;
  breakeven_win_rate?: DecimalString | null;
  closed_positions?: number | null;
  open_positions?: number | null;
  max_consecutive_losses?: number | null;
  financial_null_reason?: string | null;
  fact_digest?: ContentHash | null;
  final_digest?: ContentHash | null;
}

export interface RunResultSummary {
  run_id: string;
  job_id: string;
  attempt_id: string;
  plan_id: string;
  state: JobStatus;
  input_digest: ContentHash;
  semantic_digest?: ContentHash | null;
  policy_revisions: PolicyRevisionRef[];
  last_event_seq: number;
  models: ModelResultSummary[];
  validations: ValidationResultSummary[];
  validation_truncated_reason?: string | null;
  artifact_count: number;
}

export interface ModelCostSummary {
  run_id: string;
  model_id: string;
  policy_ref?: PolicyRevisionRef | null;
  status?: ModelStatus | null;
  fill_count: number;
  buy_notional: DecimalString;
  sell_notional: DecimalString;
  total_fees: DecimalString;
  price_cost_attribution: DecimalString;
  price_cost_attribution_unit: string;
  terminal_equity?: DecimalString | null;
  terminal_mark_seq?: number | null;
}

export interface AccountMarkRecord {
  context?: {
    run_id?: string;
    model_id?: string;
    market?: string;
    event_seq?: number;
    accounting_event_time?: UtcTimestamp;
  };
  kind?: string;
  mark_price?: DecimalString;
  equity: DecimalString;
  peak_equity?: DecimalString;
  drawdown?: DecimalString;
  drawdown_ratio?: DecimalString;
  timestamp?: UtcTimestamp;
  mark_time?: UtcTimestamp;
  cash?: DecimalString;
  position_value?: DecimalString;
}

export type EquityChartPoint = AccountMarkRecord;

export interface ChartOverlayPoint {
  time_utc: UtcTimestamp;
  value: number;
}

export interface ChartMarkerDto {
  time_utc: UtcTimestamp;
  side: 'BUY' | 'SELL' | 'BLOCKED';
  text: string;
}

export interface RunChartBundle {
  summary: RunResultSummary;
  selected_model_id?: string;
  model_costs?: ModelCostSummary | null;
  equity_chart?: {
    run_id?: string;
    model_id?: string;
    total_count?: number;
    sample_count?: number;
    sampled?: boolean;
    records?: AccountMarkRecord[];
    points?: EquityChartPoint[];
    marks?: EquityChartPoint[];
    max_drawdown_ratio?: DecimalString | null;
    total_return_ratio?: DecimalString | null;
    net_pnl?: DecimalString | null;
    candles?: CandleRecord[];
  } | null;
  net_pnl?: DecimalString | null;
  max_drawdown_ratio?: DecimalString | null;
  ema_20?: ChartOverlayPoint[];
  ema_60?: ChartOverlayPoint[];
  markers?: ChartMarkerDto[];
}

export interface RunLedgerCsvResponse {
  filename: string;
  csv: string;
  row_count: number;
}

/** `result_query` action `ledger`: `{ section, page }`. The page may be cut by the response byte budget (`next_cursor`). */
export interface RunLedgerResult {
  section: string;
  page: {
    items: Array<Record<string, unknown>>;
    returned_count: number;
    total_count: number;
    next_cursor: { model_id: string; offset: number } | null;
    truncated_reason: string | null;
  };
}
