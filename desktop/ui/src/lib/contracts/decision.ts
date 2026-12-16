import type { ContentHash, DecimalString, StrategyKind, UtcTimestamp } from './common';
import type { CompareOp, PolicyConditionRole, PolicyRevisionRef, PositionState } from './policy';

export type PolicyConditionReason =
  | 'CROSS_HISTORY_UNAVAILABLE'
  | 'AND_SHORT_CIRCUIT'
  | 'OR_SHORT_CIRCUIT'
  | 'IF_BRANCH_NOT_SELECTED'
  | 'PRIOR_RULE_MATCHED'
  | 'RULE_NOT_MATCHED'
  | 'TRACE_NOT_CAPTURED'
  | 'RISK_LIMIT_BLOCKED';

export type PolicyConditionOutcome =
  | { status: 'TRUE' }
  | { status: 'FALSE' }
  | { status: 'UNKNOWN'; reason: PolicyConditionReason }
  | { status: 'NOT_EVALUATED'; reason: PolicyConditionReason }
  | { status: 'NOT_CAPTURED'; reason: PolicyConditionReason };

export type PolicyConditionScope =
  | { kind: 'RULE_CONDITION'; rule_id: string }
  | { kind: 'STATE_TRANSITION'; state_id: string }
  | { kind: 'RULE_TARGET'; rule_id: string }
  | { kind: 'FALLBACK_TARGET' }
  | { kind: 'BUILTIN_STRATEGY'; strategy: StrategyKind };

export interface PolicyOperandPair {
  left: number;
  right: number;
}

export type PolicyConditionEvidence =
  | { kind: 'COMPARISON'; left: number; comparison: CompareOp; right: number }
  | { kind: 'CROSSING'; previous?: PolicyOperandPair | null; current: PolicyOperandPair }
  | { kind: 'POSITION'; expected: PositionState; actual: PositionState }
  | { kind: 'COUNT_COMPARISON'; left: number; comparison: CompareOp; right: number }
  | {
      kind: 'WEIGHT_BAND';
      target: DecimalString;
      actual: DecimalString;
      difference: DecimalString;
      band: DecimalString;
    }
  | {
      kind: 'WEIGHT_COMPARISON';
      left: DecimalString;
      comparison: CompareOp;
      right: DecimalString;
    };

export interface PolicyConditionTraceRow {
  scope: PolicyConditionScope;
  ast_path: string;
  role: PolicyConditionRole;
  outcome: PolicyConditionOutcome;
  engine_result?: boolean | null;
  evidence?: PolicyConditionEvidence | null;
}

export interface DecisionAnalysisOverviewResponse {
  action: 'overview';
  schema_version: string;
  source_snapshot: {
    selection: {
      population: {
        source: { family: 'paper' | 'automation'; session_id: string };
        period: { start: UtcTimestamp; end: UtcTimestamp };
        market?: string | null;
      };
      fence: { family: 'paper'; as_of_sequence: number } | { family: 'automation'; snapshot_digest: ContentHash };
    };
    mode: 'SIMULATED' | 'MOCK' | 'LIVE';
    policy_ref: PolicyRevisionRef;
  };
  population_complete: boolean;
  totals: {
    decisions: number;
    decisions_with_time: number;
    unplaced_decisions: number;
    strategy: { buy: number; sell: number; hold: number; not_evaluated: number; not_captured: number };
    constrained: { buy: number; sell: number; hold: number; not_evaluated: number; not_captured: number };
    execution: {
      not_evaluated: number;
      no_order: number;
      rejected: number;
      pending: number;
      filled: number;
      partially_filled: number;
      cancelled: number;
      expired: number;
      not_captured: number;
    };
    orders: number;
    fills: number;
    reasons: Array<{ stage: string; code: string; distinct_decisions: number; occurrences: number }>;
  };
}

export interface DecisionAnalysisDecisionRow {
  decision_id:
    | { family: 'paper'; event_sequence: number; signal_id: string }
    | { family: 'automation'; intent_id: string };
  market: string;
  decision_time: UtcTimestamp | null;
  period_placement: 'in_period' | 'unplaced';
  policy_ref: PolicyRevisionRef;
  saved_fact_digest: ContentHash;
  strategy_action: string;
  constrained_action: string;
  execution_state: string;
  reasons: Array<{ stage: string; code: string; label_ko: string }>;
}

export interface DecisionAnalysisDecisionDetail {
  row: DecisionAnalysisDecisionRow;
  explanation: {
    schema_version: string;
    policy_ref: PolicyRevisionRef | null;
    decision_time: UtcTimestamp | null;
    strategy_action: string;
    constrained_action: string;
    execution_state: string;
    actual_weight_at_decision?: DecimalString | null;
    raw_target_weight?: DecimalString | null;
    constrained_target_weight?: DecimalString | null;
    matched_rule_id: string | null;
    condition_trace_capture: string;
    condition_trace: PolicyConditionTraceRow[];
    reasons: Array<{ stage: string; code: string; label_ko: string }>;
    orders: Array<{ order_id: string; state: string; reason: string | null }>;
    fills: Array<{ fill_id: string; order_id: string }>;
  };
  unified_rationale?: {
    satisfied_conditions: string[];
    failed_conditions: string[];
    short_circuited_conditions: string[];
    not_captured_conditions: string[];
    unknown_conditions: string[];
    risk_limit_reasons: Array<{ stage: string; code: string; label_ko: string }>;
    all_reasons?: Array<{ stage: string; code: string; label_ko: string }>;
  } | null;
}
