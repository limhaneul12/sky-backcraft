import { useMemo, useState } from 'react';
import type {
  AutomationFillView,
  AutomationOrderView,
  DecisionAnalysisDecisionRow,
} from '@/lib/contracts';
import { formatClock, formatPrice } from '@/lib/decimal';
import { describeOrderRefusal } from '@/lib/liveops/causes';
import { labelOfDecisionAction, labelOfExecutionState, labelOfOrderSide, labelOfOrderState } from '@/lib/liveops/labels';
import { QtyValue } from '@/components/ui/Primitives';
import { QueryState } from '@/components/ui/QueryState';
import { useWorkbench } from '@/state/workbench';
import { decisionKey } from '../liveops/liveWorkspaceHelpers';
import { buildTimeline, formatHm, type TimelineEntry } from './timeline';

const PAGE = 100;
const ROW =
  'w-full text-left px-3 py-2 grid grid-cols-[7.5rem_minmax(0,1fr)] gap-x-3 border-b border-[var(--border)] hover:bg-[var(--elevated)]';

function DecisionRow({
  entry,
  selected,
  onInspect,
}: {
  entry: Extract<TimelineEntry, { kind: 'decision' }>;
  selected: boolean;
  onInspect: (row: DecisionAnalysisDecisionRow, count: number) => void;
}) {
  const { row, count } = entry;
  const strategy = labelOfDecisionAction(row.strategy_action);
  const constrained = labelOfDecisionAction(row.constrained_action);
  const conclusion = strategy === constrained ? constrained : `${strategy} → ${constrained}`;
  const reasons = row.reasons.map((reason) => reason.label_ko);
  const side = row.constrained_action === 'SELL' ? 'ASK' : row.constrained_action === 'BUY' ? 'BID' : null;
  // A waiting reserved sell is a HOLD, not a refusal, and is explained the same way.
  const refusal = row.reasons
    .filter((reason) => row.execution_state === 'REJECTED' || reason.code === 'RESERVED_EXIT_AWAITING_SEND')
    .map((reason) => describeOrderRefusal(reason.code, side))
    .find((found) => found !== null);
  return (
    <button type="button" aria-pressed={selected} onClick={() => onInspect(row, count)} className={ROW}>
      <span className="num text-caption text-[var(--meta)] pt-0.5">{formatClock(entry.toIso)}</span>
      <span className="min-w-0">
        <span className="font-semibold">
          {count > 1 ? `판단 유지 × ${count}` : `판단 · ${conclusion}`}
          {count > 1 ? (
            <span className="num font-normal text-[var(--muted-foreground)]">
              {' '}
              · {formatHm(entry.fromIso)}–{formatHm(entry.toIso)}
            </span>
          ) : null}
        </span>
        <span className="block text-caption text-[var(--muted-foreground)] truncate" title={reasons.join(' · ')}>
          {count > 1 ? `${conclusion} · ` : ''}
          {reasons[0] ?? '사유 없음'}
          {reasons.length > 1 ? ` 외 ${reasons.length - 1}건` : ''} · {labelOfExecutionState(row.execution_state)}
        </span>
        {refusal ? <Refusal refusal={refusal} /> : null}
      </span>
    </button>
  );
}

function Refusal({ refusal }: { refusal: NonNullable<ReturnType<typeof describeOrderRefusal>> }) {
  return (
    <span className="block text-caption" data-testid="order-refusal">
      <span className="block text-[var(--warn)]">
        {refusal.label}
        {refusal.venueError !== null ? (
          <>
            {' '}
            · <code>{refusal.venueError}</code>
          </>
        ) : null}
      </span>
      <span className="block text-[var(--muted-foreground)]">{refusal.action}</span>
    </span>
  );
}

function OrderRow({ order, onInspect }: { order: AutomationOrderView; onInspect: (order: AutomationOrderView) => void }) {
  const { balanceMasked } = useWorkbench();
  // The order view carries no reason. CANCELLED with no venue UUID is only the server's own release
  // of an order the exchange never had (`locally_released` in reconciliation.rs).
  const released =
    order.state === 'CANCELLED' && order.venue_order_uuid === null
      ? describeOrderRefusal('VENUE_ORDER_NOT_FOUND_RELEASED', order.side === 'ASK' || order.side === 'SELL' ? 'ASK' : 'BID')
      : null;
  return (
    <button type="button" onClick={() => onInspect(order)} className={ROW}>
      <span className="num text-caption text-[var(--meta)] pt-0.5">{formatClock(order.created_at_utc)}</span>
      <span className="min-w-0">
        <span className="font-semibold">주문 · {labelOfOrderSide(order.side)}</span>
        <span className="block text-caption text-[var(--muted-foreground)] truncate">
          {labelOfOrderState(order.state, order.executed_volume)} · 요청{' '}
          <span className="num">{formatPrice(order.requested_notional_krw, { masked: balanceMasked })}</span>
        </span>
        {released ? <Refusal refusal={released} /> : null}
      </span>
    </button>
  );
}

function FillRow({ fill, onInspect }: { fill: AutomationFillView; onInspect: (fill: AutomationFillView) => void }) {
  const { balanceMasked } = useWorkbench();
  return (
    <button type="button" onClick={() => onInspect(fill)} className={ROW}>
      <span className="num text-caption text-[var(--meta)] pt-0.5">{formatClock(fill.observed_at_utc)}</span>
      <span className="min-w-0">
        <span className="font-semibold">체결 · {labelOfOrderSide(fill.side)}</span>
        <span className="block text-caption text-[var(--muted-foreground)] truncate">
          <span className="num">{formatPrice(fill.price_krw)}</span> ×{' '}
          <QtyValue value={fill.volume} maxDecimals={8} /> · 금액{' '}
          <span className="num">{formatPrice(fill.funds_krw, { masked: balanceMasked })}</span>
        </span>
      </span>
    </button>
  );
}

export function ActivityTimeline({
  decisions,
  orders,
  fills,
  selectedIntentId,
  loading,
  failed,
  onRetry,
  onInspectDecision,
  onInspectOrder,
  onInspectFill,
}: {
  decisions: readonly DecisionAnalysisDecisionRow[];
  orders: readonly AutomationOrderView[];
  fills: readonly AutomationFillView[];
  selectedIntentId: string | null;
  loading: boolean;
  failed: boolean;
  onRetry: () => void;
  onInspectDecision: (row: DecisionAnalysisDecisionRow, count: number) => void;
  onInspectOrder: (order: AutomationOrderView) => void;
  onInspectFill: (fill: AutomationFillView) => void;
}) {
  const [limit, setLimit] = useState(PAGE);
  const entries = useMemo(() => buildTimeline(decisions, orders, fills), [decisions, orders, fills]);
  const shown = entries.slice(0, limit);
  return (
    <section aria-label="타임라인" className="rounded-md border border-[var(--border)] bg-[var(--card)]">
      <header className="h-9 px-3 flex items-center justify-between gap-3 border-b border-[var(--border)]">
        <h2 className="text-section font-semibold">AI가 한 일</h2>
        <span className="text-caption text-[var(--meta)]">같은 판단은 한 줄로 묶습니다 · 행을 누르면 근거를 엽니다</span>
      </header>
      {entries.length === 0 ? (
        <div className="p-3">
          <QueryState
            status={failed ? 'error' : loading ? 'loading' : 'empty'}
            subject="활동 타임라인"
            onRetry={onRetry}
            empty={{
              title: '기록된 활동 없음',
              description: '이 세션에 저장된 판단, 주문, 체결이 아직 없습니다.',
            }}
          />
        </div>
      ) : (
        <ol>
          {shown.map((entry) => (
            <li
              key={
                entry.kind === 'decision'
                  ? `d:${decisionKey(entry.row)}`
                  : entry.kind === 'order'
                    ? `o:${entry.order.client_identifier}`
                    : `f:${entry.fill.trade_uuid}`
              }
            >
              {entry.kind === 'decision' ? (
                <DecisionRow
                  entry={entry}
                  selected={decisionKey(entry.row) === selectedIntentId}
                  onInspect={onInspectDecision}
                />
              ) : entry.kind === 'order' ? (
                <OrderRow order={entry.order} onInspect={onInspectOrder} />
              ) : (
                <FillRow fill={entry.fill} onInspect={onInspectFill} />
              )}
            </li>
          ))}
        </ol>
      )}
      {entries.length > shown.length ? (
        <div className="px-3 py-2 flex items-center justify-between text-caption text-[var(--meta)]">
          <span className="num">
            {shown.length} / {entries.length}
          </span>
          <button
            type="button"
            onClick={() => setLimit((current) => current + PAGE)}
            className="h-7 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] text-[var(--foreground)]"
          >
            더 보기
          </button>
        </div>
      ) : null}
    </section>
  );
}
