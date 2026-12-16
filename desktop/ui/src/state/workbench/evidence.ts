import type {
  PolicyConditionEvidence,
  PolicyConditionOutcome,
  PolicyConditionRole,
  PolicyConditionScope,
  PolicyRevision,
  PolicyRevisionRef,
} from '@/lib/contracts';

interface DecisionConditionMappingEntry {
  displayName: string;
  role: PolicyConditionRole;
  roleLabel: string;
  tier: 1 | 2;
  expression: string | null;
  astPath: string;
  scope: PolicyConditionScope;
}

interface DecisionOutcomeRawEntry {
  astPath: string;
  outcome: PolicyConditionOutcome;
  engineResult?: boolean | null;
}

interface DecisionEvidenceRawEntry {
  astPath: string;
  evidence: PolicyConditionEvidence | null;
}

interface DecisionPolicyRevisionSection {
  reference: PolicyRevisionRef | null;
  revision: PolicyRevision | null;
}

interface DecisionIdentificationSection {
  intent_id: string;
  snapshot_digest: string | null;
  saved_fact_digest?: string | null;
  session_id?: string | null;
  market?: string | null;
  decision_time?: string | null;
}

export interface EvidenceDecisionData {
  /** 1. 표시 이름 ↔ 조건 원문 대응표 */
  conditionMappings: DecisionConditionMappingEntry[];
  /** 2. 판정 원문 */
  rawOutcomes: {
    strategy_action: string;
    constrained_action: string;
    execution_state: string;
    matched_rule_id: string | null;
    condition_trace_capture: string;
    conditions: DecisionOutcomeRawEntry[];
  };
  /** 3. 근거 원문 */
  rawEvidences: {
    conditions: DecisionEvidenceRawEntry[];
    reasons: Array<{ stage: string; code: string; label_ko: string }>;
  };
  /** 4. 정책 리비전 */
  policyRevision: DecisionPolicyRevisionSection;
  /** 5. 판단 식별 (intent_id, snapshot_digest) */
  identification: DecisionIdentificationSection;
}

export interface EvidenceRecord {
  kind: string;
  title: string;
  subtitle?: string;
  immutableIds?: Array<{ label: string; value: string }>;
  digests?: Array<{ label: string; value: string }>;
  f08Status?: { status: string; detail?: string } | null;
  costBreakdown?: Array<{ label: string; value: string; masked?: boolean }>;
  decision?: EvidenceDecisionData;
  rawJson: unknown;
}
