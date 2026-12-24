import type {
  CompareOp,
  PolicyConditionEvidence,
  PolicyConditionOutcome,
  PolicyConditionReason,
  PolicyConditionRole,
  PolicyConditionTraceRow,
  PositionState,
  ResolvedConditionRowDto,
} from '@/lib/contracts';

export type NormalizedOutcomeTone = 'ok' | 'err' | 'muted' | 'warn';

export interface NormalizedOutcome {
  status: PolicyConditionOutcome['status'];
  reason: PolicyConditionReason | null;
  label: string;
  detailLabel: string;
  tone: NormalizedOutcomeTone;
  isShortCircuited: boolean;
}

export interface FormattedEvidence {
  text: string;
  srText: string;
  kindLabel: string;
}

export interface ConditionRowModel {
  astPath: string;
  tier: 1 | 2;
  role: PolicyConditionRole;
  roleLabel: string;
  displayName: string;
  /** Present only for Tier 1 rows; null for Tier 2 fallback rows. */
  expression: string | null;
  outcome: NormalizedOutcome;
  evidence: FormattedEvidence;
  rawTrace: PolicyConditionTraceRow;
}

const ROLE_LABEL_KO: Record<PolicyConditionRole, string> = {
  ENTRY: '진입',
  ENTRY_QUOTA: '진입 한도',
  FILTER: '필터',
  EXIT: '청산',
  CLASSIFICATION: '분류',
  UNSPECIFIED: '조건',
};

const REASON_LABEL_KO: Record<PolicyConditionReason, string> = {
  CROSS_HISTORY_UNAVAILABLE: '교차 이력 부족',
  AND_SHORT_CIRCUIT: '앞 조건 미충족',
  OR_SHORT_CIRCUIT: '앞 조건 충족',
  IF_BRANCH_NOT_SELECTED: '선택되지 않은 분기',
  PRIOR_RULE_MATCHED: '앞 규칙 먼저 성립',
  RULE_NOT_MATCHED: '규칙 조건 미충족',
  TRACE_NOT_CAPTURED: '판단 근거 미기록',
  RISK_LIMIT_BLOCKED: '위험 한도 차단',
};

const SHORT_CIRCUIT_REASONS: ReadonlySet<PolicyConditionReason> = new Set([
  'AND_SHORT_CIRCUIT',
  'OR_SHORT_CIRCUIT',
  'PRIOR_RULE_MATCHED',
  'IF_BRANCH_NOT_SELECTED',
]);

const EVIDENCE_KIND_LABEL_KO: Record<PolicyConditionEvidence['kind'], string> = {
  COMPARISON: '값 비교',
  CROSSING: '교차 비교',
  POSITION: '보유 상태 비교',
  COUNT_COMPARISON: '횟수 비교',
  WEIGHT_BAND: '비중 편차 비교',
  WEIGHT_COMPARISON: '비중 비교',
};

const POSITION_LABEL_KO: Record<PositionState, string> = {
  CASH: '현금',
  LONG: '보유',
};

interface CompareMeta {
  passSymbol: string;
  failSymbol: string;
  passWord: string;
  failWord: string;
}

const COMPARE_META: Record<CompareOp, CompareMeta> = {
  GT: { passSymbol: '>', failSymbol: '≯', passWord: '초과', failWord: '초과 아님' },
  GTE: { passSymbol: '≥', failSymbol: '≱', passWord: '이상', failWord: '이상 아님' },
  LT: { passSymbol: '<', failSymbol: '≮', passWord: '미만', failWord: '미만 아님' },
  LTE: { passSymbol: '≤', failSymbol: '≰', passWord: '이하', failWord: '이하 아님' },
  EQ: { passSymbol: '=', failSymbol: '≠', passWord: '같음', failWord: '같지 않음' },
};

function normalizeOutcome(outcome: PolicyConditionOutcome): NormalizedOutcome {
  switch (outcome.status) {
    case 'TRUE':
      return {
        status: 'TRUE',
        reason: null,
        label: '충족',
        detailLabel: '충족',
        tone: 'ok',
        isShortCircuited: false,
      };
    case 'FALSE':
      return {
        status: 'FALSE',
        reason: null,
        label: '미충족',
        detailLabel: '미충족',
        tone: 'err',
        isShortCircuited: false,
      };
    case 'NOT_EVALUATED': {
      const reason = outcome.reason;
      const isShortCircuited = SHORT_CIRCUIT_REASONS.has(reason);
      const reasonKo = REASON_LABEL_KO[reason] ?? reason;
      return {
        status: 'NOT_EVALUATED',
        reason,
        label: '평가 안 함',
        detailLabel: isShortCircuited
          ? '평가 안 함 (앞 조건에서 결정)'
          : `평가 안 함 (${reasonKo})`,
        tone: 'muted',
        isShortCircuited,
      };
    }
    case 'NOT_CAPTURED': {
      const reason = outcome.reason;
      const reasonKo = REASON_LABEL_KO[reason] ?? reason;
      return {
        status: 'NOT_CAPTURED',
        reason,
        label: '기록 없음',
        detailLabel: `기록 없음 (${reasonKo})`,
        tone: 'warn',
        isShortCircuited: false,
      };
    }
    case 'UNKNOWN': {
      const reason = outcome.reason;
      const reasonKo = REASON_LABEL_KO[reason] ?? reason;
      return {
        status: 'UNKNOWN',
        reason,
        label: '확인 불가',
        detailLabel: `확인 불가 (${reasonKo})`,
        tone: 'warn',
        isShortCircuited: false,
      };
    }
  }
}

function isIntegerF64(value: number): boolean {
  return Number.isFinite(value) && Math.abs(value - Math.round(value)) < 1e-9;
}

function groupNumericText(raw: string): string {
  const negative = raw.startsWith('-');
  const body = negative ? raw.slice(1) : raw;
  const dot = body.indexOf('.');
  const intPart = dot === -1 ? body : body.slice(0, dot);
  const fracPart = dot === -1 ? '' : body.slice(dot);
  const grouped = intPart.replace(/\B(?=(\d{3})+(?!\d))/g, ',');
  return `${negative ? '-' : ''}${grouped}${fracPart}`;
}

function formatOperandF64(value: number, forceDecimal: boolean): string {
  if (!Number.isFinite(value)) return '—';
  const normalized = Math.abs(value) < 1e-12 ? 0 : value;
  if (!forceDecimal && isIntegerF64(normalized)) {
    return groupNumericText(String(Math.round(normalized)));
  }
  let text = normalized.toFixed(4);
  if (text.includes('.')) {
    text = text.replace(/0+$/, '');
    if (text.endsWith('.')) text += '0';
  }
  return groupNumericText(text);
}

function formatOperandPair(left: number, right: number): [string, string] {
  const forceDecimal = !(isIntegerF64(left) && isIntegerF64(right));
  return [formatOperandF64(left, forceDecimal), formatOperandF64(right, forceDecimal)];
}

function formatComparison(
  lhs: string,
  rhs: string,
  op: CompareOp,
  outcome: NormalizedOutcome,
): { text: string; srText: string } {
  const meta = COMPARE_META[op];
  const passed = outcome.status !== 'FALSE';
  const sym = passed ? meta.passSymbol : meta.failSymbol;
  const word = passed ? meta.passWord : meta.failWord;
  return {
    text: `${lhs} ${sym} ${rhs}`,
    srText: `${lhs}, ${rhs} ${word}`,
  };
}

function formatEvidence(
  evidence: PolicyConditionEvidence | null | undefined,
  outcome: NormalizedOutcome,
): FormattedEvidence {
  if (!evidence) {
    return {
      text: '—',
      srText: outcome.isShortCircuited ? '평가 안 함, 앞 조건에서 결정' : '근거 값 없음',
      kindLabel: '근거 없음',
    };
  }
  const kindLabel = EVIDENCE_KIND_LABEL_KO[evidence.kind];
  switch (evidence.kind) {
    case 'COMPARISON': {
      const [lhs, rhs] = formatOperandPair(evidence.left, evidence.right);
      const { text, srText } = formatComparison(lhs, rhs, evidence.comparison, outcome);
      return { text, srText, kindLabel };
    }
    case 'COUNT_COMPARISON': {
      const [lhsRaw, rhsRaw] = formatOperandPair(evidence.left, evidence.right);
      const { text, srText } = formatComparison(
        `${lhsRaw}회`,
        `${rhsRaw}회`,
        evidence.comparison,
        outcome,
      );
      return { text, srText, kindLabel };
    }
    case 'CROSSING': {
      const [curLhs, curRhs] = formatOperandPair(evidence.current.left, evidence.current.right);
      if (evidence.previous) {
        const [prevLhs, prevRhs] = formatOperandPair(
          evidence.previous.left,
          evidence.previous.right,
        );
        return {
          text: `직전 ${prevLhs} / ${prevRhs} → 현재 ${curLhs} / ${curRhs}`,
          srText: `직전 ${prevLhs} 대 ${prevRhs}에서 현재 ${curLhs} 대 ${curRhs}`,
          kindLabel,
        };
      }
      return {
        text: `현재 ${curLhs} / ${curRhs} (직전 없음)`,
        srText: `현재 ${curLhs} 대 ${curRhs}, 직전 이력 없음`,
        kindLabel,
      };
    }
    case 'POSITION': {
      const actual = POSITION_LABEL_KO[evidence.actual];
      const expected = POSITION_LABEL_KO[evidence.expected];
      const failed = outcome.status === 'FALSE';
      const sym = failed ? '≠' : '=';
      const word = failed ? '불일치' : '일치';
      return {
        text: `실제 ${actual} ${sym} 요구 ${expected}`,
        srText: `실제 보유 상태 ${actual}, 요구 상태 ${expected}, ${word}`,
        kindLabel,
      };
    }
    case 'WEIGHT_BAND': {
      const failed = outcome.status === 'FALSE';
      const sym = failed ? '≯' : '>';
      const word = failed ? '초과 아님' : '초과';
      return {
        text: `편차 ${evidence.difference} ${sym} 허용 ${evidence.band} (목표 ${evidence.target} · 현재 ${evidence.actual})`,
        srText: `비중 편차 ${evidence.difference}, 허용 범위 ${evidence.band} ${word}, 목표 ${evidence.target}, 현재 ${evidence.actual}`,
        kindLabel,
      };
    }
    case 'WEIGHT_COMPARISON': {
      const { text, srText } = formatComparison(
        evidence.left,
        evidence.right,
        evidence.comparison,
        outcome,
      );
      return { text, srText, kindLabel };
    }
  }
}

/**
 * UI presentation adapter for a backend-resolved condition row (`POST /desktop/ui/live-ops-bundle`).
 * Rust resolves the AST expression, role, tier, and ordinal; UI owns Korean labels, badge tones,
 * evidence formatting, and screen-reader strings.
 */
function adaptResolvedConditionRow(dto: ResolvedConditionRowDto): ConditionRowModel {
  const roleLabel = ROLE_LABEL_KO[dto.role] ?? '조건';
  const outcome = normalizeOutcome(dto.raw_trace.outcome);
  const evidence = formatEvidence(dto.raw_trace.evidence, outcome);
  const expression = dto.tier === 1 && dto.expression ? dto.expression : null;

  let displayName: string;
  if (expression) {
    if (dto.role === 'ENTRY_QUOTA') {
      displayName = `진입 한도 (${expression})`;
    } else if (dto.builtin_name) {
      displayName = `${dto.builtin_name} (${expression})`;
    } else {
      displayName = expression;
    }
  } else if (dto.builtin_name) {
    displayName = dto.builtin_name;
  } else if (dto.raw_trace.evidence) {
    displayName = `${roleLabel} ${dto.role_ordinal} · ${evidence.kindLabel}`;
  } else {
    displayName = `${roleLabel} ${dto.role_ordinal}`;
  }

  return {
    astPath: dto.ast_path,
    tier: dto.tier,
    role: dto.role,
    roleLabel,
    displayName,
    expression,
    outcome,
    evidence,
    rawTrace: dto.raw_trace,
  };
}

export function adaptResolvedConditions(
  rows: readonly ResolvedConditionRowDto[] | null | undefined,
): ConditionRowModel[] {
  if (!rows || rows.length === 0) {
    return [];
  }
  return rows.map(adaptResolvedConditionRow);
}
