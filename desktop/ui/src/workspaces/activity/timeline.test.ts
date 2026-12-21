import { describe, expect, it } from 'vitest';
import type { AutomationOrderView, DecisionAnalysisDecisionRow } from '@/lib/contracts';
import { buildTimeline } from './timeline';

const decision = (id: string, time: string | null, action = 'HOLD'): DecisionAnalysisDecisionRow =>
  ({
    decision_id: { family: 'automation', intent_id: id },
    market: 'KRW-BTC',
    decision_time: time,
    strategy_action: action,
    constrained_action: action,
    execution_state: 'NO_ORDER',
    reasons: [{ stage: 'rule', code: 'NOT_MET', label_ko: '조건 미충족' }],
  }) as unknown as DecisionAnalysisDecisionRow;

const order = (time: string) => ({ client_identifier: 'o1', created_at_utc: time }) as unknown as AutomationOrderView;

describe('buildTimeline', () => {
  it('folds neighbouring identical decisions, but an order between them keeps them apart', () => {
    const rows = [
      decision('a', '2026-12-18T10:00:00Z'),
      decision('b', '2026-12-18T10:01:00Z'),
      decision('c', '2026-12-18T10:03:00Z'),
      decision('d', '2026-12-18T10:04:00Z'),
    ];
    const entries = buildTimeline(rows, [order('2026-12-18T10:02:00Z')], []);
    expect(entries.map((e) => (e.kind === 'decision' ? `d×${e.count}` : e.kind))).toEqual(['d×2', 'order', 'd×2']);
    expect(entries.map((e) => (e.kind === 'decision' ? e.fromIso : null))).toEqual(['2026-12-18T10:03:00Z', null, '2026-12-18T10:00:00Z']);
  });

  it('does not fold a different conclusion and puts an unknown time last', () => {
    const entries = buildTimeline(
      [decision('a', '2026-12-18T10:00:00Z'), decision('b', '2026-12-18T10:01:00Z', 'BUY'), decision('c', null)],
      [],
      [],
    );
    expect(entries).toHaveLength(3);
    expect(entries.map((e) => (e.kind === 'decision' ? e.fromIso : 'x'))).toEqual(['2026-12-18T10:01:00Z', '2026-12-18T10:00:00Z', null]);
  });
});
