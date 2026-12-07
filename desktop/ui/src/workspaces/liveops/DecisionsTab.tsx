import type { DecisionAnalysisDecisionRow } from '@/lib/contracts';
import { formatUtcShort } from '@/lib/decimal';
import { labelOfDecisionAction, labelOfExecutionState } from '@/lib/liveops/labels';
import { BLOTTER_HEAD, BLOTTER_ROW, BLOTTER_TABLE, BlotterEmpty } from './BlotterTabs';
import type { DecisionFlow } from './DecisionDetail';

/** Stable selection key; survives list refreshes, unlike a row index. */
export function decisionKey(row: DecisionAnalysisDecisionRow): string {
  return row.decision_id.family === 'automation' ? row.decision_id.intent_id : row.decision_id.signal_id;
}

function changeFromPrevious(
  row: DecisionAnalysisDecisionRow,
  previous: DecisionAnalysisDecisionRow | undefined,
): string {
  if (!previous) return '—';
  const changes: string[] = [];
  const action = labelOfDecisionAction(row.constrained_action);
  const priorAction = labelOfDecisionAction(previous.constrained_action);
  if (action !== priorAction) changes.push(`결론 ${priorAction} → ${action}`);
  const order = labelOfExecutionState(row.execution_state);
  const priorOrder = labelOfExecutionState(previous.execution_state);
  if (order !== priorOrder) changes.push(`${priorOrder} → ${order}`);
  return changes.join(' · ') || '변화 없음';
}

export function DecisionsTab({
  rows,
  selectedIntentId,
  onSelect,
  recentFlow = null,
  loading = false,
  failed = false,
}: {
  rows: DecisionAnalysisDecisionRow[];
  selectedIntentId: string | null;
  onSelect: (intentId: string) => void;
  recentFlow?: DecisionFlow | null;
  loading?: boolean;
  failed?: boolean;
}) {
  if (rows.length === 0) {
    return (
      <BlotterEmpty>
        {failed
          ? '판단 목록을 불러오지 못했습니다. 저장된 기록은 그대로입니다. 세션을 다시 선택해 조회하세요.'
          : loading
            ? '판단 목록 조회 중'
            : '최근 48시간 내 저장된 판단이 없습니다.'}
      </BlotterEmpty>
    );
  }
  // Newest first, so the row below is the previous decision.
  const ordered = [...rows].sort((a, b) => (b.decision_time ?? '').localeCompare(a.decision_time ?? ''));
  return (
    <>
      <table className={BLOTTER_TABLE}>
        <thead className={BLOTTER_HEAD}>
          <tr className="h-7">
            <th className="px-3 font-medium">확정 봉</th>
            <th className="px-2 font-medium">결론</th>
            <th className="px-2 font-medium">결정 사유</th>
            <th className="px-2 font-medium">주문</th>
            <th className="px-3 font-medium">직전 봉 대비</th>
          </tr>
        </thead>
        <tbody>
          {ordered.map((row, index) => {
            const key = decisionKey(row);
            const selected = key === selectedIntentId;
            const reasons = row.reasons.map((reason) => reason.label_ko);
            const strategy = labelOfDecisionAction(row.strategy_action);
            const constrained = labelOfDecisionAction(row.constrained_action);
            return (
              <tr
                key={key}
                data-selected={selected}
                onClick={() => onSelect(key)}
                className={`${BLOTTER_ROW} cursor-pointer ${selected ? 'row-marked-tint' : 'hover:bg-[var(--card)]'}`}
              >
                <td className="px-3 whitespace-nowrap">
                  <button type="button" aria-pressed={selected} className="num hover:underline">
                    {formatUtcShort(row.decision_time)}
                  </button>
                </td>
                <td className="px-2 whitespace-nowrap font-semibold">
                  {strategy === constrained ? constrained : `${strategy} → ${constrained}`}
                </td>
                <td className="px-2 max-w-0 w-full truncate" title={reasons.join(' ')}>
                  {reasons[0] ?? '—'}
                  {reasons.length > 1 ? ` 외 ${reasons.length - 1}건` : ''}
                </td>
                <td className="px-2 whitespace-nowrap">{labelOfExecutionState(row.execution_state)}</td>
                <td className="px-3 whitespace-nowrap text-[var(--muted-foreground)]">
                  {changeFromPrevious(row, ordered[index + 1])}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
      {recentFlow ? (
        <p className="px-3 py-1 text-[11px] num text-[var(--muted-foreground)]">
          최근 48시간: 판단 {recentFlow.decisions} → 주문 {recentFlow.orders} → 체결 {recentFlow.fills}
        </p>
      ) : null}
    </>
  );
}
