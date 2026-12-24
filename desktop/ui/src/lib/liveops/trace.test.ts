import { describe, expect, it } from 'vitest';
import type { ResolvedConditionRowDto } from '@/lib/contracts';
import { adaptResolvedConditions } from './trace';

describe('trace.ts — condition outcome, evidence & ARIA presentation formatter', () => {
  it('formats Tier 1 expressions, negated comparisons, short-circuit outcomes, and Tier 2 ordinals', () => {
    const dtos: ResolvedConditionRowDto[] = [
      {
        ast_path: 'rule:r1:when:and:0',
        tier: 1,
        role: 'ENTRY',
        role_ordinal: 1,
        builtin_name: null,
        expression: 'RSI(14) < 68',
        raw_trace: {
          scope: { kind: 'RULE_CONDITION', rule_id: 'r1' },
          ast_path: 'rule:r1:when:and:0',
          role: 'ENTRY',
          outcome: { status: 'FALSE' },
          evidence: { kind: 'COMPARISON', left: 71.2, comparison: 'LT', right: 68.0 },
        },
      },
      {
        ast_path: 'rule:r1:when:and:1',
        tier: 1,
        role: 'FILTER',
        role_ordinal: 1,
        builtin_name: '현금 보유 상태',
        expression: '보유 상태 = 현금',
        raw_trace: {
          scope: { kind: 'RULE_CONDITION', rule_id: 'r1' },
          ast_path: 'rule:r1:when:and:1',
          role: 'FILTER',
          outcome: { status: 'NOT_EVALUATED', reason: 'AND_SHORT_CIRCUIT' },
          evidence: null,
        },
      },
      {
        ast_path: 'rule:unknown:0',
        tier: 2,
        role: 'ENTRY',
        role_ordinal: 2,
        builtin_name: null,
        expression: null,
        raw_trace: {
          scope: { kind: 'RULE_CONDITION', rule_id: 'unknown' },
          ast_path: 'rule:unknown:0',
          role: 'ENTRY',
          outcome: { status: 'TRUE' },
          evidence: { kind: 'COMPARISON', left: 10, comparison: 'GT', right: 5 },
        },
      },
    ];

    const adapted = adaptResolvedConditions(dtos);
    expect(adapted[0]!.displayName).toBe('RSI(14) < 68');
    expect(adapted[0]!.outcome).toMatchObject({ status: 'FALSE', tone: 'err', label: '미충족' });
    expect(adapted[0]!.evidence).toEqual({
      text: '71.2 ≮ 68.0',
      srText: '71.2, 68.0 미만 아님',
      kindLabel: '값 비교',
    });

    expect(adapted[1]!.displayName).toBe('현금 보유 상태 (보유 상태 = 현금)');
    expect(adapted[1]!.outcome).toMatchObject({
      status: 'NOT_EVALUATED',
      tone: 'muted',
      isShortCircuited: true,
      detailLabel: '평가 안 함 (앞 조건에서 결정)',
    });
    expect(adapted[1]!.evidence).toEqual({
      text: '—',
      srText: '평가 안 함, 앞 조건에서 결정',
      kindLabel: '근거 없음',
    });

    expect(adapted[2]!.expression).toBeNull();
    expect(adapted[2]!.displayName).toBe('진입 2 · 값 비교');
    expect(adapted[2]!.evidence).toEqual({
      text: '10 > 5',
      srText: '10, 5 초과',
      kindLabel: '값 비교',
    });
    expect(adaptResolvedConditions(null)).toEqual([]);
  });
});
