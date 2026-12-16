import type { CandleInterval, ContentHash, DecimalString, StrategyKind, UtcTimestamp } from './common';

export interface PolicyRevisionRef {
  policy_id: string;
  revision_id: string;
  definition_digest: ContentHash;
}

export type PositionState = 'CASH' | 'LONG';

export type PolicyConditionRole =
  | 'UNSPECIFIED'
  | 'ENTRY'
  | 'ENTRY_QUOTA'
  | 'FILTER'
  | 'EXIT'
  | 'CLASSIFICATION';

export type CompareOp = 'GT' | 'GTE' | 'LT' | 'LTE' | 'EQ';

export interface StateParameters {
  ema_length: number;
  vol_length: number;
  k: number;
}

export type BuiltinStrategySpec =
  | { kind: 'S1'; state: StateParameters }
  | { kind: 'S2'; entry_length: number; exit_length: number }
  | {
      kind: 'S3';
      trend_length: number;
      rsi_length: number;
      entry_threshold: number;
      exit_threshold: number;
      max_holding_bars: number;
      signal_expiry_bars: number;
    }
  | {
      kind: 'S4';
      state: StateParameters;
      target_annual_vol: number;
      vol_floor: number;
      rebalance_band: DecimalString;
    }
  | { kind: 'S5'; state: StateParameters }
  | { kind: 'BUY_AND_HOLD' }
  | { kind: 'S1_COVERAGE_CONTROL'; state: StateParameters };

export type PolicyIndicatorKind =
  | { kind: 'OPEN' }
  | { kind: 'HIGH' }
  | { kind: 'LOW' }
  | { kind: 'CLOSE' }
  | { kind: 'VOLUME' }
  | { kind: 'QUOTE_TURNOVER' }
  | { kind: 'SMA'; window: number }
  | { kind: 'EMA'; window: number }
  | { kind: 'RSI'; window: number }
  | { kind: 'SAMPLE_VOL'; window: number }
  | { kind: 'ANNUAL_VOL'; window: number }
  | { kind: 'PRIOR_HIGH'; window: number }
  | { kind: 'PRIOR_LOW'; window: number }
  | { kind: 'ATR'; window: number }
  | { kind: 'BOLLINGER_UPPER'; window: number; multiplier: number }
  | { kind: 'BOLLINGER_LOWER'; window: number; multiplier: number }
  | { kind: 'BOLLINGER_BANDWIDTH'; window: number; multiplier: number }
  | { kind: 'BOLLINGER_PERCENT_B'; window: number; multiplier: number }
  | { kind: 'MACD_LINE'; fast_window: number; slow_window: number }
  | { kind: 'MACD_SIGNAL'; fast_window: number; slow_window: number; signal_window: number }
  | { kind: 'MACD_HISTOGRAM'; fast_window: number; slow_window: number; signal_window: number }
  | { kind: 'Z_SCORE'; window: number }
  | { kind: 'ROC'; window: number }
  | { kind: 'DRAWDOWN_FROM_HIGH'; window: number };

export interface PolicyIndicator {
  id: string;
  indicator: PolicyIndicatorKind;
  source_interval?: CandleInterval;
}

export type NumericExpr =
  | { op: 'CONSTANT'; value: number }
  | { op: 'INDICATOR'; id: string }
  | { op: 'STATE'; id: string }
  | { op: 'ACTUAL_WEIGHT' }
  | { op: 'ACTUAL_QTY' }
  | { op: 'HELD_BARS' }
  | { op: 'HELD_SECONDS' }
  | { op: 'ENTRY_PRICE' }
  | { op: 'UNREALIZED_RETURN_BPS' }
  | { op: 'TRAILING_DRAWDOWN_BPS' }
  | { op: 'AVG_ENTRY_PRICE' }
  | { op: 'AVG_COST_PRICE' }
  | { op: 'COST_BASIS_KRW' }
  | { op: 'ALLOCATED_ENTRY_FEE_KRW' }
  | { op: 'TOTAL_COST_BASIS_KRW' }
  | { op: 'COST_RETURN_BPS' }
  | { op: 'GROSS_UNREALIZED_PNL_KRW' }
  | { op: 'NET_UNREALIZED_PNL_KRW' }
  | { op: 'NET_UNREALIZED_RETURN_BPS' }
  | { op: 'LIQUIDATION_NET_PNL_KRW' }
  | { op: 'LIQUIDATION_NET_RETURN_BPS' }
  | { op: 'ROUND_TRIP_COST_KRW' }
  | { op: 'ROUND_TRIP_COST_BPS' }
  | { op: 'EPISODE_PEAK_CLOSE' }
  | { op: 'EPISODE_TROUGH_CLOSE' }
  | { op: 'PEAK_COST_RETURN_BPS' }
  | { op: 'COST_TRAILING_DRAWDOWN_BPS' }
  | { op: 'PEAK_LIQUIDATION_NET_PNL_KRW' }
  | { op: 'PEAK_LIQUIDATION_RETURN_BPS' }
  | { op: 'BAR_RANGE_BPS' }
  | { op: 'BAR_BODY_BPS' }
  | { op: 'CLOSE_LOCATION' }
  | { op: 'EPISODE_FILL_COUNT' }
  | { op: 'LAST_FILL_PRICE' }
  | { op: 'SECONDS_SINCE_LAST_FILL' }
  | { op: 'MOVE_SINCE_LAST_FILL_BPS' }
  | { op: 'UTC_HOUR' }
  | { op: 'UTC_MINUTE' }
  | { op: 'EVIDENCE_MULTIPLIER' }
  | { op: 'EVIDENCE_COVERAGE' }
  | { op: 'ADD'; left: NumericExpr; right: NumericExpr }
  | { op: 'SUB'; left: NumericExpr; right: NumericExpr }
  | { op: 'MUL'; left: NumericExpr; right: NumericExpr }
  | { op: 'DIV'; left: NumericExpr; right: NumericExpr }
  | { op: 'MIN'; left: NumericExpr; right: NumericExpr }
  | { op: 'MAX'; left: NumericExpr; right: NumericExpr }
  | { op: 'ABS'; value: NumericExpr }
  | { op: 'CLAMP'; value: NumericExpr; min: NumericExpr; max: NumericExpr }
  | { op: 'IF'; condition: BoolExpr; then_value: NumericExpr; else_value: NumericExpr };

export type BoolExpr =
  | { op: 'COMPARE'; comparison: CompareOp; left: NumericExpr; right: NumericExpr }
  | { op: 'AND'; conditions: BoolExpr[] }
  | { op: 'OR'; conditions: BoolExpr[] }
  | { op: 'NOT'; condition: BoolExpr }
  | { op: 'CROSSES_ABOVE'; left: NumericExpr; right: NumericExpr }
  | { op: 'CROSSES_BELOW'; left: NumericExpr; right: NumericExpr }
  | { op: 'POSITION_IS'; state: PositionState };

export type PolicyTarget =
  | { kind: 'HOLD' }
  | { kind: 'WEIGHT'; value: NumericExpr };

export interface PolicyStateDef {
  id: string;
  initial: number;
  scope?: 'GLOBAL' | 'EPISODE';
  next: NumericExpr;
}

export interface PolicyRule {
  id: string;
  condition: BoolExpr;
  target: PolicyTarget;
}

export interface PolicyConditionRoleDeclaration {
  ast_path: string;
  role: PolicyConditionRole;
}

export interface RulesProgram {
  indicators: PolicyIndicator[];
  states: PolicyStateDef[];
  rules: PolicyRule[];
  fallback: PolicyTarget;
  signal_expiry: { kind: 'END_OF_RANGE' } | { kind: 'DECISION_BARS'; bars: number };
  condition_roles?: PolicyConditionRoleDeclaration[];
}

export type PolicyProgram =
  | { kind: 'BUILTIN'; strategy: BuiltinStrategySpec | Record<string, unknown> }
  | { kind: 'RULES'; program: RulesProgram };

export interface PolicyDefinition {
  schema_version: string;
  name: string;
  description: string;
  program: PolicyProgram;
}

export interface PolicyHeader {
  policy_id: string;
  family: StrategyKind;
  origin: 'BUILTIN' | 'USER';
  created_at: UtcTimestamp;
  name: string;
  head: PolicyRevisionRef;
  revision_count: number;
}

export interface PolicyRevision {
  snapshot: {
    reference: PolicyRevisionRef;
    revision_number: number;
    parent_revision_id: string | null;
    family: StrategyKind;
    origin: 'BUILTIN' | 'USER';
    definition: PolicyDefinition;
  };
  request_id: string;
  created_at: UtcTimestamp;
}

export interface PolicyOverviewEntry {
  policy_id: string;
  name: string;
  description: string;
  origin: 'USER' | 'BUILTIN';
  family: string;
  head_revision_id: string;
  revision_count: number;
  created_at: UtcTimestamp;
  indicators_summary: string[];
  rules_summary: string;
  run_count: number;
  active_paper_count: number;
  active_live_count: number;
  referenced: boolean;
}

export interface PolicyOverviewPage {
  total_count: number;
  unreferenced_user_count: number;
  items: PolicyOverviewEntry[];
}

export interface DirectResourceDeleteOutcome {
  deleted: boolean;
  kind: string;
  id: string;
  reclaimed_bytes?: number | null;
}
