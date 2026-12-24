import type {
  AutomationCapabilities,
  AutomationOrderState,
  AutomationOrderView,
  AutomationSessionMode,
  RealtimeStatus,
} from '@/lib/contracts';
import { formatClock, formatPrice } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { cancelCellView } from '@/lib/liveops/cancelCopy';
import { labelOfOrderSide, labelOfOrderState } from '@/lib/liveops/labels';
import { QtyValue } from '@/components/ui/Primitives';
import { QueryState } from '@/components/ui/QueryState';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

const BLOTTER_TABLE = 'w-full border-collapse text-left text-body';
const BLOTTER_HEAD = 'sticky top-0 bg-[var(--content)] text-caption text-[var(--meta)] whitespace-nowrap';
const BLOTTER_ROW = 'h-8 border-b border-[var(--border)]';

/** States the server accepts for cancellation; it narrows rows, never widens the capability. */
const CANCELLABLE: ReadonlySet<AutomationOrderState> = new Set(['OPEN', 'PARTIALLY_FILLED']);
const TERMINAL: ReadonlySet<AutomationOrderState> = new Set(['FILLED', 'CANCELLED', 'REJECTED']);
const NEEDS_ATTENTION: ReadonlySet<AutomationOrderState> = new Set(['SUBMITTED_UNKNOWN', 'NEEDS_RECONCILIATION']);

export function OrdersTab({
  mode,
  orders,
  capabilities,
  realtimeStatus,
  onCancel,
  onInspect,
  busy = false,
  loading = false,
  failed = false,
  onRetry,
}: {
  mode: AutomationSessionMode;
  orders: AutomationOrderView[];
  capabilities: AutomationCapabilities | null | undefined;
  realtimeStatus: RealtimeStatus | null;
  onCancel: (clientIdentifier: string) => void;
  onInspect?: (order: AutomationOrderView) => void;
  busy?: boolean;
  loading?: boolean;
  failed?: boolean;
  onRetry?: () => void;
}) {
  const { balanceMasked } = useWorkbench();
  // The one sentence on cancelling, read from the same view model the rows use.
  const cancelNote = cancelCellView({ mode, capabilities, orderState: 'OPEN', realtimeStatus });
  return (
    <>
      <p data-testid="cancel-explanation" className="px-3 py-1.5 text-body border-b border-[var(--border)]">
        {cancelNote.showCancelButton ? (
          <span>취소 버튼은 서버가 허용한 미체결·부분 체결 주문에만 나타납니다.</span>
        ) : (
          <>
            <span className="font-semibold">{cancelNote.primaryCopy}</span>
            {cancelNote.secondaryCopy ? <span className="text-[var(--muted-foreground)]"> · {cancelNote.secondaryCopy}</span> : null}
          </>
        )}
      </p>
      {orders.length === 0 ? (
        <QueryState
          status={failed ? 'error' : loading ? 'loading' : 'empty'}
          subject="세션 주문"
          onRetry={onRetry}
          skeletonRows={3}
          empty={{ title: '세션 주문 없음', description: '이 세션에 기록된 주문이 없습니다.' }}
        />
      ) : (
        <table className={BLOTTER_TABLE}>
          <thead className={BLOTTER_HEAD}>
            <tr className="h-7">
              <th className="px-3 font-medium">시각 (KST)</th>
              <th className="px-2 font-medium">방향</th>
              <th className="px-2 font-medium">상태</th>
              {/* The order's limit price and average fill price are not in this projection
                  (reported to Main); the fills ledger carries per-trade prices only. */}
              <th className="px-2 font-medium text-right">주문 금액</th>
              <th className="px-2 font-medium text-right">체결 수량</th>
              <th className="px-2 font-medium text-right">수수료</th>
              <th className="px-2 font-medium">주문 ID</th>
              <th className="px-3 font-medium text-right">취소</th>
            </tr>
          </thead>
          <tbody>
            {orders.map((order) => {
              const cell = cancelCellView({ mode, capabilities, orderState: order.state, realtimeStatus });
              const stateLabel = labelOfOrderState(order.state, order.executed_volume);
              return (
                <tr key={order.client_identifier} className={BLOTTER_ROW}>
                  <td className="px-3 whitespace-nowrap">
                    {onInspect ? (
                      <button type="button" onClick={() => onInspect(order)} className="num hover:underline">
                        {formatClock(order.created_at_utc)}
                      </button>
                    ) : (
                      <span className="num">{formatClock(order.created_at_utc)}</span>
                    )}
                  </td>
                  <td className="px-2 whitespace-nowrap font-semibold">{labelOfOrderSide(order.side)}</td>
                  <td className="px-2 whitespace-nowrap">
                    {NEEDS_ATTENTION.has(order.state) ? <StatusGlyph kind="error" label={stateLabel} /> : stateLabel}
                  </td>
                  <td className="px-2 text-right whitespace-nowrap num" title={`요청 금액 · 수수료 예약 ${formatPrice(order.reserved_fee_krw, { masked: balanceMasked })}`}>
                    {formatPrice(order.requested_notional_krw, { masked: balanceMasked })}
                  </td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <QtyValue value={order.executed_volume} maxDecimals={8} />
                    <span className="text-caption text-[var(--meta)]"> · {order.trade_count}건</span>
                  </td>
                  <td className="px-2 text-right whitespace-nowrap num" title="실제 낸 수수료">
                    {formatPrice(order.paid_fee_krw, { masked: balanceMasked })}
                  </td>
                  <td className="px-2 whitespace-nowrap">
                    <code
                      className="num text-caption text-[var(--meta)] select-all"
                      title={order.venue_order_uuid ? `업비트 주문 UUID ${order.venue_order_uuid}` : '업비트 주문 UUID 미수신'}
                    >
                      {order.client_identifier.length > 14 ? `${order.client_identifier.slice(0, 14)}…` : order.client_identifier}
                    </code>
                  </td>
                  <td className="px-3 text-right whitespace-nowrap">
                    {cell.showCancelButton && CANCELLABLE.has(order.state) ? (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => onCancel(order.client_identifier)}
                        className="h-6 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] disabled:opacity-40"
                      >
                        {cell.buttonLabel}
                      </button>
                    ) : mode === 'LIVE' && !TERMINAL.has(order.state) && cell.primaryCopy ? (
                      // The full sentence sits once above the table; a row only says it cannot be cancelled here.
                      <span className="text-caption text-[var(--meta)]">취소 불가</span>
                    ) : (
                      <span className="text-[var(--muted-foreground)]">—</span>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </>
  );
}
