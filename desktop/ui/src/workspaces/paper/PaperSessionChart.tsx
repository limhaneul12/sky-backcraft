import { useMemo } from 'react';
import { useQuery } from '@tanstack/react-query';
import type { ChartMarkerDto, SessionChartResponse } from '@/lib/contracts';
import type { McpDesktopClient } from '@/lib/api';
import { formatClock, formatPrice } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { EmptyState, MoneyValue, QtyValue } from '@/components/ui/Primitives';
import { ResearchMultiPaneChart } from '@/components/ResearchMultiPaneChart';

const CHART_FAILED_KO = '차트 데이터를 불러오지 못했습니다';
/** A running session redraws on this cadence; a stopped one is read once. */
const RUNNING_REFRESH_MS = 30_000;
const MAX_CANDLES = 500;
/** The fills table lists the newest fills only; the chart carries every marker. */
const FILL_ROWS = 20;

interface PaperSessionChartProps {
  client: McpDesktopClient;
  sessionId: string;
  running: boolean;
}

/** Candles the paper session traded on and every virtual fill as a BUY / SELL marker. Read only. */
export function PaperSessionChart({ client, sessionId, running }: PaperSessionChartProps) {
  const { theme } = useWorkbench();
  const query = useQuery<SessionChartResponse>({
    queryKey: ['session-chart', 'PAPER', client.getBaseUrl(), sessionId],
    queryFn: ({ signal }) =>
      client.fetchSessionChart({ kind: 'PAPER', session_id: sessionId, max_candles: MAX_CANDLES }, signal),
    staleTime: 15_000,
    refetchInterval: running ? RUNNING_REFRESH_MS : false,
    retry: false,
  });
  const chart = query.data ?? null;

  const markers = useMemo<ChartMarkerDto[]>(
    () => (chart?.markers ?? []).map((m) => ({ time_utc: m.time_utc, side: m.side, text: m.text })),
    [chart?.markers],
  );

  let body: React.ReactNode;
  if (query.isPending) {
    body = (
      <p role="status" aria-label="차트 조회 중" className="text-caption text-[var(--muted-foreground)]">
        차트 조회 중…
      </p>
    );
  } else if (chart === null || (chart.candles.length === 0 && chart.markers.length === 0)) {
    body = (
      <EmptyState
        title="표시할 차트가 없습니다"
        description={chart?.candles_note_ko || CHART_FAILED_KO}
      />
    );
  } else {
    const fills = chart.markers.slice(-FILL_ROWS).reverse();
    body = (
      <div className="space-y-2">
        {chart.candles.length > 0 ? (
          <ResearchMultiPaneChart
            priceOnly
            candles={chart.candles}
            equityPoints={[]}
            markers={markers}
            showEma={false}
            showMarkers
            theme={theme}
          />
        ) : (
          <EmptyState title="캔들 없음" description={chart.candles_note_ko || CHART_FAILED_KO} />
        )}
        {chart.candles.length > 0 && chart.candles_note_ko ? (
          <p className="text-caption text-[var(--muted-foreground)]">{chart.candles_note_ko}</p>
        ) : null}
        {fills.length > 0 ? (
          <table aria-label="가상 체결 내역" className="w-full border-collapse text-left text-caption">
            <thead className="text-[var(--meta)] whitespace-nowrap">
              <tr className="h-7 border-b border-[var(--border)]">
                <th className="px-2 font-medium">시각 (KST)</th>
                <th className="px-2 font-medium">구분</th>
                <th className="px-2 font-medium text-right">체결 가격</th>
                <th className="px-2 font-medium text-right">수량</th>
                <th className="px-2 font-medium text-right">수수료</th>
              </tr>
            </thead>
            <tbody>
              {fills.map((m, idx) => (
                <tr key={`${m.time_utc}-${m.order_id ?? idx}`} className="h-7 border-b border-[var(--border)] last:border-0">
                  <td className="px-2 num whitespace-nowrap">{formatClock(m.time_utc)}</td>
                  <td className="px-2 whitespace-nowrap">{m.side === 'BUY' ? '매수' : '매도'}</td>
                  <td className="px-2 text-right num whitespace-nowrap">{formatPrice(m.price)}</td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <QtyValue value={m.quantity} maxDecimals={8} />
                  </td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <MoneyValue value={m.fee_krw} decimals={2} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : null}
      </div>
    );
  }

  return (
    <section aria-label="세션 차트" className="rounded-md border border-[var(--border)] bg-[var(--card)] p-3 space-y-2">
      <div className="flex flex-wrap items-baseline justify-between gap-x-3">
        <h2 className="text-section font-semibold">
          세션 차트{chart ? <span className="num text-caption font-normal text-[var(--muted-foreground)]"> · {chart.market} · {chart.interval}</span> : null}
        </h2>
        {chart ? (
          <span className="text-caption text-[var(--meta)] num">
            기준 {formatClock(chart.as_of_utc)} KST{query.isError ? ' · 새로 불러오지 못해 마지막 값입니다' : ''}
          </span>
        ) : null}
      </div>
      {body}
    </section>
  );
}
