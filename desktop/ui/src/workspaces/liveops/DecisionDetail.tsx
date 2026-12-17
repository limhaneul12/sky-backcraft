import type { DecisionAnalysisDecisionDetail } from '@/lib/contracts';
import { labelOfDecisionAction, labelOfExecutionState } from '@/lib/liveops/labels';
import type { ConditionRowModel, NormalizedOutcomeTone } from '@/lib/liveops/trace';
import { StatusGlyph, type StatusGlyphKind } from '@/components/ui/StatusGlyph';

export interface DecisionFlow {
  decisions: number;
  orders: number;
  fills: number;
}

export interface DecisionDetailProps {
  /** Keep passing the previous detail while the next one loads. */
  detail: DecisionAnalysisDecisionDetail | null;
  /** Adapted from backend `selected_decision.resolved_conditions`. */
  rows: ConditionRowModel[];
  loading?: boolean;
  failed?: boolean;
  policyLoading?: boolean;
  /** The frozen policy revision could not be read. */
  policyUnavailable?: boolean;
  /** Last 48 hours, shown when no per-condition record exists. */
  recentFlow?: DecisionFlow | null;
}

/**
 * The condition that settled the result: the one that short-circuited its siblings,
 * or the only unmet condition of a hold. Returns -1 when no single row is provably decisive.
 */
export function findDecisiveRowIndex(rows: ConditionRowModel[], strategyAction: string): number {
  const shortIndex = rows.findIndex((row) => row.outcome.isShortCircuited);
  const short = rows[shortIndex];
  if (short) {
    const wanted = short.outcome.reason === 'AND_SHORT_CIRCUIT' ? 'FALSE' : 'TRUE';
    const scope = JSON.stringify(short.rawTrace.scope);
    for (let index = shortIndex - 1; index >= 0; index -= 1) {
      const row = rows[index];
      if (row && row.outcome.status === wanted && row.rawTrace.evidence && JSON.stringify(row.rawTrace.scope) === scope) {
        return index;
      }
    }
  }
  if (strategyAction !== 'HOLD') return -1;
  const unmet = rows.flatMap((row, index) =>
    row.outcome.status === 'FALSE' && row.rawTrace.evidence ? [index] : [],
  );
  const onlyUnmet = unmet.length === 1 ? unmet[0] : undefined;
  return onlyUnmet ?? -1;
}

function conclusionText(explanation: DecisionAnalysisDecisionDetail['explanation']): string {
  const strategy = labelOfDecisionAction(explanation.strategy_action);
  const constrained = labelOfDecisionAction(explanation.constrained_action);
  const action = strategy === constrained ? constrained : `전략 ${strategy} → 제약 적용 ${constrained}`;
  return `${action} · ${labelOfExecutionState(explanation.execution_state)}`;
}

const NOTE = 'px-3 py-1 text-caption text-[var(--meta)]';

/** The tone is the backend's; an unmet rule is ordinary, so it never turns red here. */
const VERDICT_GLYPH: Record<NormalizedOutcomeTone, StatusGlyphKind> = {
  ok: 'ok',
  muted: 'off',
  warn: 'warn',
  err: 'error',
};

export function DecisionDetail({
  detail,
  rows,
  loading = false,
  failed = false,
  policyLoading = false,
  policyUnavailable = false,
  recentFlow = null,
}: DecisionDetailProps) {
  if (!detail) {
    return (
      <section aria-label="판단 상세" className="max-h-full overflow-auto border-b border-[var(--border)]">
        <p className="p-3 text-body text-[var(--muted-foreground)]">
          {failed
            ? '판단 상세를 불러오지 못했습니다. 저장된 기록은 그대로입니다. 판단 탭에서 다시 선택하십시오.'
            : loading
              ? '판단 상세 조회 중'
              : '표시할 판단이 없습니다. 최근 48시간 판단이 생기면 여기에 결론과 조건이 나타납니다.'}
        </p>
      </section>
    );
  }

  const { explanation } = detail;
  const reasons = explanation.reasons.map((reason) => reason.label_ko);
  const decisiveIndex = findDecisiveRowIndex(rows, explanation.strategy_action);
  const decisive = rows[decisiveIndex];
  const hasUnnamed = rows.some((row) => row.tier === 2);

  return (
    <section
      aria-label="판단 상세"
      aria-busy={loading}
      className="flex flex-col min-h-0 max-h-[inherit] border-b border-[var(--border)]"
    >
      <p className="shrink-0 px-3 pt-1 text-body truncate" title={reasons.join(' ')}>
        <strong>{conclusionText(explanation)}</strong>
        {reasons[0] ? <span className="text-[var(--muted-foreground)]"> — {reasons[0]}</span> : null}
        {failed ? <span className="text-[var(--warning)]"> · 갱신 실패, 이전 판단 표시</span> : null}
      </p>
      {decisive ? (
        <p className="shrink-0 px-3 text-body truncate">
          결정 조건: {decisive.displayName} · {decisive.outcome.label}
        </p>
      ) : null}

      {rows.length === 0 ? (
        <div className="flex-1 min-h-0 overflow-auto scroll-thin">
          <ul className="px-3 py-1 text-body space-y-0.5">
            {(reasons.length ? reasons : ['저장된 사유가 없습니다.']).map((reason, index) => (
              <li key={`${index}-${reason}`}>{reason}</li>
            ))}
          </ul>
          {recentFlow ? (
            <p className="px-3 text-body num">
              최근 48시간: 판단 {recentFlow.decisions} → 주문 {recentFlow.orders} → 체결 {recentFlow.fills}
            </p>
          ) : null}
          <p className={NOTE}>위 문장은 저장된 사유이며 조건별 수치는 없습니다</p>
        </div>
      ) : (
        <div className="min-h-0 overflow-auto scroll-thin mt-1 pb-1">
          <table className="w-full border-collapse text-body text-left">
            <thead className="sticky top-0 bg-[var(--content)] text-caption text-[var(--meta)] whitespace-nowrap">
              <tr className="h-7 border-b border-[var(--border)]">
                <th className="px-3 font-medium w-20">역할</th>
                <th className="px-2 font-medium">정책 조건</th>
                <th className="px-2 font-medium">판정</th>
                {/* Backend request B7: structured current value and distance to trigger.
                    Until the rule row carries them, this one column prints the backend's own text. */}
                <th className="px-3 font-medium text-right">비교 값</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((row, index) => {
                const isDecisive = index === decisiveIndex;
                return (
                  <tr
                    key={`${row.astPath}-${index}`}
                    data-decisive={isDecisive || undefined}
                    className={`h-7 border-b border-[var(--border)] ${isDecisive ? 'row-marked-tint' : ''}`}
                  >
                    <td className="px-3 whitespace-nowrap">{row.roleLabel}</td>
                    <td className="px-2 max-w-0 w-full truncate" title={row.displayName}>
                      {row.displayName}
                      {isDecisive ? <span className="font-semibold"> · 결정 조건</span> : null}
                    </td>
                    <td className="px-2 whitespace-nowrap">
                      <StatusGlyph kind={VERDICT_GLYPH[row.outcome.tone] ?? 'unknown'} label={row.outcome.detailLabel} />
                    </td>
                    <td className="px-3 text-right num whitespace-nowrap">
                      <span aria-hidden="true">{row.evidence.text}</span>
                      <span className="sr-only">{row.evidence.srText}</span>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
          {hasUnnamed && !policyLoading ? (
            <p className={NOTE}>
              {policyUnavailable
                ? '정책 정의를 불러오지 못해 조건 이름 없이 표시합니다'
                : '이름을 풀 수 없는 조건은 역할 순서로 표시합니다'}
            </p>
          ) : null}
        </div>
      )}
    </section>
  );
}
