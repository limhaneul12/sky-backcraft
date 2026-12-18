import { useMemo } from 'react';
import { useQuery } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import { formatClock } from '@/lib/decimal';
import { ResearchMultiPaneChart, type ChartFillMarker } from '@/components/ResearchMultiPaneChart';
import { QueryState } from '@/components/ui/QueryState';
import { useWorkbench } from '@/state/workbench';

const CHART_STALE_MS = 15_000;
const CHART_REFRESH_MS = 30_000;
const NOT_LOADED = '차트 데이터를 불러오지 못했습니다';

export function SessionChartPanel({
  client,
  sessionId,
  live,
}: {
  client: McpDesktopClient;
  sessionId: string;
  /** Only a session that is still trading re-reads on a timer. */
  live: boolean;
}) {
  const { theme } = useWorkbench();
  const query = useQuery({
    queryKey: ['session-chart', client.getBaseUrl(), 'LIVE', sessionId],
    queryFn: ({ signal }) => client.fetchSessionChart({ kind: 'LIVE', session_id: sessionId }, signal),
    staleTime: CHART_STALE_MS,
    refetchInterval: live ? CHART_REFRESH_MS : false,
    retry: false,
  });
  const chart = query.data && query.data.session_id === sessionId ? query.data : null;
  const markers = useMemo<ChartFillMarker[]>(
    () =>
      (chart?.markers ?? []).map((marker) => ({
        time_utc: marker.time_utc,
        side: marker.side,
        text: marker.text,
        price: marker.price,
        quantity: marker.quantity,
      })),
    [chart],
  );

  const hasCandles = (chart?.candles.length ?? 0) > 0;
  // A failed read and an empty one both read as "no chart", never as a flat line or zero.
  const status = query.isPending ? 'loading' : hasCandles ? 'ready' : 'empty';
  return (
    <section aria-label="차트" className="rounded-md border border-[var(--border)] bg-[var(--card)]">
      <header className="h-9 px-3 flex items-center justify-between gap-3 border-b border-[var(--border)]">
        <h2 className="text-section font-semibold">차트 · 체결 위치</h2>
        {chart ? (
          <span className="num text-caption text-[var(--meta)]" title={chart.as_of_utc}>
            {chart.market} · {chart.interval} · 기준 {formatClock(chart.as_of_utc)} KST
          </span>
        ) : null}
      </header>
      <div className="p-3 space-y-2">
        <QueryState
          status={status}
          subject="세션 차트"
          skeletonRows={4}
          empty={{
            title: NOT_LOADED,
            description: query.isError
              ? '서버에서 이 세션의 차트를 받지 못했습니다. 차트가 없다는 뜻이 아니라 확인하지 못했다는 뜻입니다.'
              : (chart?.candles_note_ko ?? '이 세션의 캔들을 표시할 수 없습니다.'),
            action: query.isError ? (
              <button
                type="button"
                onClick={() => void query.refetch()}
                className="h-7 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)]"
              >
                다시 조회
              </button>
            ) : undefined,
          }}
        >
          {chart?.candles_note_ko ? (
            <p className="text-caption text-[var(--unknown)]">{chart.candles_note_ko}</p>
          ) : null}
          <ResearchMultiPaneChart
            priceOnly
            candles={chart?.candles ?? []}
            equityPoints={[]}
            markers={markers}
            showEma={false}
            showMarkers
            theme={theme}
          />
        </QueryState>
      </div>
    </section>
  );
}
