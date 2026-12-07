import type {
  AutomationCapabilities,
  AutomationOrderState,
  AutomationOrderView,
  AutomationSessionMode,
  RealtimeStatus,
} from '@/lib/contracts';
import { formatUtcShort } from '@/lib/decimal';
import { cancelCellView } from '@/lib/liveops/cancelCopy';
import { labelOfOrderSide, labelOfOrderState } from '@/lib/liveops/labels';
import { QtyValue } from '@/components/ui/Primitives';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { BLOTTER_HEAD, BLOTTER_ROW, BLOTTER_TABLE, BlotterEmpty } from './BlotterTabs';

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
}) {
  return (
    <>
      {orders.length === 0 ? (
        <BlotterEmpty>
          {failed
            ? '세션 주문을 불러오지 못했습니다. 기존 주문에는 영향이 없습니다. 세션을 다시 선택해 조회하세요.'
            : loading
              ? '세션 주문 조회 중'
              : '이 세션에 기록된 주문이 없습니다.'}
        </BlotterEmpty>
      ) : (
        <table className={BLOTTER_TABLE}>
          <thead className={BLOTTER_HEAD}>
            <tr className="h-7">
              <th className="px-3 font-medium">시각</th>
              <th className="px-2 font-medium">방향</th>
              <th className="px-2 font-medium">상태</th>
              <th className="px-2 font-medium text-right">체결 수량</th>
              <th className="px-3 font-medium text-right">취소</th>
            </tr>
          </thead>
          <tbody>
            {orders.map((order) => {
              const cell = cancelCellView({ mode, capabilities, orderState: order.state, realtimeStatus });
              const stateLabel = labelOfOrderState(order.state);
              return (
                <tr key={order.client_identifier} className={BLOTTER_ROW}>
                  <td className="px-3 whitespace-nowrap">
                    {onInspect ? (
                      <button type="button" onClick={() => onInspect(order)} className="num hover:underline">
                        {formatUtcShort(order.created_at_utc)}
                      </button>
                    ) : (
                      <span className="num">{formatUtcShort(order.created_at_utc)}</span>
                    )}
                  </td>
                  <td className="px-2 whitespace-nowrap font-semibold">{labelOfOrderSide(order.side)}</td>
                  <td className="px-2 whitespace-nowrap">
                    {NEEDS_ATTENTION.has(order.state) ? <StatusGlyph kind="error" label={stateLabel} /> : stateLabel}
                  </td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <QtyValue value={order.executed_volume} maxDecimals={8} />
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
                      <span className="text-[11px]">
                        <span className="font-semibold">{cell.primaryCopy}</span>
                        <span className="text-[var(--muted-foreground)]"> · {cell.secondaryCopy}</span>
                      </span>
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
      <p className="px-3 py-1 text-[11px] text-[var(--muted-foreground)]">
        서버에서 취소가 허용된 미체결·부분 체결 주문에만 취소 버튼이 표시되며, 실투자(LIVE) 주문은 업비트 앱에서 취소 시 자동 반영됩니다.
      </p>
    </>
  );
}
