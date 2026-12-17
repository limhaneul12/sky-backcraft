import type { ReactNode } from 'react';
import type { DecimalString, AutomationExternalAccountFlowProjection, UpbitAccountBalancesResponse, UpbitOrderRecord, UpbitOrdersPage } from '@/lib/contracts';
import { formatClock, formatPrice } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { labelOfOrderSide, labelOfOrderState, labelOfUpbitReadMode } from '@/lib/liveops/labels';
import { MoneyValue, QtyValue } from '@/components/ui/Primitives';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { BLOTTER_HEAD, BLOTTER_ROW, BLOTTER_TABLE, BlotterEmpty } from './BlotterTabs';

function OrderRecords({
  title,
  page,
  onInspect,
}: {
  title: string;
  page: UpbitOrdersPage | null;
  onInspect: (record: UpbitOrderRecord) => void;
}) {
  if (!page) return null;
  return (
    <section aria-label={title}>
      <h3 className="px-3 pt-2 text-section font-semibold">{title}</h3>
      {page.records.length === 0 ? (
        <BlotterEmpty>조회 결과 0건</BlotterEmpty>
      ) : (
        <table className={BLOTTER_TABLE}>
          <thead className={BLOTTER_HEAD}>
            <tr className="h-7">
              <th className="px-3 font-medium">마켓</th>
              <th className="px-2 font-medium">방향</th>
              <th className="px-2 font-medium">상태</th>
              <th className="px-2 font-medium text-right">가격</th>
              <th className="px-3 font-medium text-right">체결량</th>
            </tr>
          </thead>
          <tbody>
            {page.records.map((record) => (
              <tr key={record.uuid} className={BLOTTER_ROW}>
                <td className="px-3 whitespace-nowrap">
                  <button type="button" onClick={() => onInspect(record)} className="num font-semibold hover:underline">
                    {record.market}
                  </button>
                </td>
                <td className="px-2">{labelOfOrderSide(record.side)}</td>
                <td className="px-2">{labelOfOrderState(record.state, record.executed_volume)}</td>
                <td className="px-2 text-right whitespace-nowrap">
                  <MoneyValue value={record.price} />
                </td>
                <td className="px-3 text-right whitespace-nowrap">
                  <QtyValue value={record.executed_volume} />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}

/**
 * The debrief's balance reconciliation for the review date. `balanceReconciled` null means the
 * projection did not say, which is shown as "확인 불가" and never as a match. The time of the
 * last reconciliation is not in the projection (backend request B4).
 */
export interface BalanceReconciliationView {
  kstDate: string;
  balanceReconciled: boolean | null;
  deltaKrw: DecimalString | null;
}

function ReconciliationStatus({ view }: { view: BalanceReconciliationView }) {
  const { balanceMasked } = useWorkbench();
  const { balanceReconciled, deltaKrw, kstDate } = view;
  return (
    <p className="px-3 py-1.5 flex flex-wrap items-center gap-x-3">
      <span className="text-[var(--meta)]">잔고 대조 · {kstDate} 복기 기준</span>
      {balanceReconciled === true ? (
        <StatusGlyph kind="ok" label="장부와 일치" />
      ) : balanceReconciled === false ? (
        <StatusGlyph kind="error" label="장부와 다름" />
      ) : (
        <StatusGlyph kind="unknown" label="확인 불가" />
      )}
      <span className="num">
        <span className="text-[var(--meta)]">차이 </span>
        {formatPrice(deltaKrw, { masked: balanceMasked })}
      </span>
    </p>
  );
}

function ReconciliationLine({
  view,
  accountFlow,
  action,
}: {
  view: BalanceReconciliationView | null;
  accountFlow: AutomationExternalAccountFlowProjection | null;
  action?: ReactNode;
}) {
  const { balanceMasked } = useWorkbench();
  return (
    <div data-testid="balance-reconciliation" className="border-b border-[var(--border)]">
    {view ? <ReconciliationStatus view={view} /> : null}
    {accountFlow ? (
      <dl data-testid="acknowledged-flow" className="px-3 pb-1.5 flex flex-wrap gap-x-5 gap-y-0.5 text-caption">
        <div className="flex gap-1.5">
          <dt className="text-[var(--meta)]">인정한 유입 (입금 + 들어온 코인의 평가액)</dt>
          <dd className="num">{formatPrice(accountFlow.acknowledged_deposits_krw, { masked: balanceMasked })}</dd>
        </div>
        <div className="flex gap-1.5">
          <dt className="text-[var(--meta)]">인정한 유출 (출금 + 나간 코인의 평가액)</dt>
          <dd className="num">{formatPrice(accountFlow.acknowledged_withdrawals_krw, { masked: balanceMasked })}</dd>
        </div>
        <div className="flex gap-1.5">
          <dt className="text-[var(--meta)]">순 인정 변동 (원화 환산)</dt>
          <dd className="num">{formatPrice(accountFlow.acknowledged_flow_krw, { masked: balanceMasked })}</dd>
        </div>
        <div className="flex gap-1.5">
          <dt className="text-[var(--meta)]">인정 횟수</dt>
          <dd className="num">{accountFlow.acknowledgement_count}건</dd>
        </div>
      </dl>
    ) : null}
    {action ? <div className="px-3 pb-1.5">{action}</div> : null}
    </div>
  );
}

export interface AccountReconcileTabProps {
  /** From the daily debrief of the review date; omitted when no debrief was read. */
  reconciliation?: BalanceReconciliationView | null;
  /** Acknowledged deposits and withdrawals; absent when the projection has none. */
  accountFlow?: AutomationExternalAccountFlowProjection | null;
  /** The "acknowledge external flow" entry for an unexplained difference. */
  accountFlowAction?: ReactNode;
  /** Nothing is read until the operator presses [지금 조회]. */
  onQuery: () => void;
  querying: boolean;
  failed: boolean;
  balances: UpbitAccountBalancesResponse | null;
  openOrders: UpbitOrdersPage | null;
  closedOrders: UpbitOrdersPage | null;
  onInspectOrder: (record: UpbitOrderRecord) => void;
  reconcileUuid: string;
  onReconcileUuidChange: (value: string) => void;
  onReconcile: () => void;
  reconciling: boolean;
  /** Result of the last reconcile, already in operator Korean. Raw JSON goes to the evidence panel. */
  reconcileNotice?: string | null;
}

export function AccountReconcileTab({
  onQuery,
  querying,
  failed,
  balances,
  openOrders,
  closedOrders,
  onInspectOrder,
  reconcileUuid,
  onReconcileUuidChange,
  onReconcile,
  reconciling,
  reconcileNotice = null,
  reconciliation = null,
  accountFlow = null,
  accountFlowAction = null,
}: AccountReconcileTabProps) {
  return (
    <div className="text-body">
      <div className="px-3 py-1.5 flex flex-wrap items-center gap-2 border-b border-[var(--border)]">
        <button
          type="button"
          onClick={onQuery}
          disabled={querying}
          className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold disabled:opacity-40"
        >
          {querying ? '조회 중' : '지금 조회'}
        </button>
        <span className="text-[var(--muted-foreground)]">
          {balances
            ? `${labelOfUpbitReadMode(balances.mode)} · ${formatClock(balances.observed_at_utc)} 기준 (KST)`
            : '버튼을 누를 때만 업비트 계좌를 조회합니다.'}
        </span>
        <form
          className="ml-auto flex gap-1.5"
          onSubmit={(event) => {
            event.preventDefault();
            onReconcile();
          }}
        >
          <input
            type="text"
            value={reconcileUuid}
            onChange={(event) => onReconcileUuidChange(event.target.value)}
            aria-label="대조할 업비트 주문 UUID"
            placeholder="업비트 주문 UUID"
            className="control-field h-7 w-64 px-2 num"
          />
          <button
            type="submit"
            disabled={reconciling || !reconcileUuid.trim()}
            className="h-7 px-3 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] disabled:opacity-40"
          >
            주문 대조
          </button>
        </form>
      </div>

      {failed ? (
        <p role="alert" className="px-3 py-1 text-[var(--error)]">
          업비트 계좌 조회에 실패했습니다. 주문이나 잔고는 바뀌지 않았고, 아래 값이 있다면 이전 조회분입니다. 연결을 확인한 뒤 [지금 조회]를 다시 누르십시오.
        </p>
      ) : null}
      {reconciliation || accountFlow ? <ReconciliationLine view={reconciliation} accountFlow={accountFlow} action={accountFlowAction} /> : null}
      {reconcileNotice ? <p role="status" className="px-3 py-1">{reconcileNotice}</p> : null}

      {balances ? (
        <div className="px-3 py-1.5 bg-[var(--content)] border-b border-[var(--border)] flex flex-wrap items-center gap-4 text-caption text-[var(--meta)] num">
          <span>
            보유 자산 <strong className="text-[var(--foreground)]">{balances.balances.length}</strong>종
          </span>
          {openOrders ? (
            <span>
              거래소 미체결 <strong className="text-[var(--foreground)]">{openOrders.records.length}</strong>건
            </span>
          ) : null}
          {closedOrders ? (
            <span>
              최근 종결 <strong className="text-[var(--foreground)]">{closedOrders.records.length}</strong>건
            </span>
          ) : null}
        </div>
      ) : null}

      {balances ? (
        balances.balances.length === 0 ? (
          <BlotterEmpty>보유 자산 0건</BlotterEmpty>
        ) : (
          <table className={BLOTTER_TABLE}>
            <thead className={BLOTTER_HEAD}>
              <tr className="h-7">
                <th className="px-3 font-medium">자산</th>
                <th className="px-2 font-medium text-right">가용</th>
                <th className="px-2 font-medium text-right">잠금</th>
                <th className="px-3 font-medium text-right">평균 매수가</th>
              </tr>
            </thead>
            <tbody>
              {balances.balances.map((item) => (
                <tr key={item.currency} className={BLOTTER_ROW}>
                  <td className="px-3 font-semibold">{item.currency}</td>
                  <td className="px-2 text-right whitespace-nowrap">
                    {item.currency === 'KRW' ? <MoneyValue value={item.balance} /> : <QtyValue value={item.balance} />}
                  </td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <QtyValue value={item.locked} />
                  </td>
                  <td className="px-3 text-right whitespace-nowrap">
                    {item.currency === 'KRW' ? '—' : <MoneyValue value={item.avg_buy_price} />}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )
      ) : null}
      <OrderRecords title="거래소 미체결 주문" page={openOrders} onInspect={onInspectOrder} />
      <OrderRecords title="거래소 종결 주문" page={closedOrders} onInspect={onInspectOrder} />
    </div>
  );
}
