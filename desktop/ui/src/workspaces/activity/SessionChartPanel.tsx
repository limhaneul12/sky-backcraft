import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type { EquityChartPoint } from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { ChartAttribution, outsideCounts, ResearchMultiPaneChart } from '@/components/ResearchMultiPaneChart';
import { QueryState } from '@/components/ui/QueryState';
import { RelativeTime } from '@/components/ui/RelativeTime';
import { useLastTradePrice } from '../paper/liveChartFeed';
import { CHART_BARS, ChartRangeBar, drawnLabel } from '../paper/PaperSessionChart';
import { baseAsset } from '../paper/paperModel';
import { intervalLabel } from '@/lib/liveops/labels';
import { useWorkbench } from '@/state/workbench';

const CHART_STALE_MS = 15_000;
/** Completed candles are re-read this often while the window is visible. */
const CHART_REFRESH_MS = 5_000;
/** The price line needs less than the order book panel's 2 s poll. */
const PRICE_REFRESH_MS = 5_000;
/** A paused session places no orders; its chart and price are re-read slowly. */
const PAUSED_REFRESH_MS = 30_000;
const EMPTY_EQUITY_POINTS: EquityChartPoint[] = [];

export function SessionChartPanel({
  client,
  sessionId,
  live,
  paused = false,
}: {
  client: McpDesktopClient;
  sessionId: string;
  /** Only a session that is still trading re-reads on a timer. */
  live: boolean;
  /** A paused session re-reads at the slow cadence. */
  paused?: boolean;
}) {
  const { theme } = useWorkbench();
  // A LIVE chart has no whole-session view; it pages back through its own bars.
  const [paging, setPaging] = useState<{ sessionId: string; endUtc: string } | null>(null);
  const endUtc = paging?.sessionId === sessionId ? paging.endUtc : null;
  const query = useQuery({
    queryKey: ['session-chart', client.getBaseUrl(), 'LIVE', sessionId, endUtc],
    queryFn: ({ signal }) =>
      client.fetchSessionChart({ kind: 'LIVE', session_id: sessionId, max_candles: CHART_BARS, end_utc: endUtc }, signal),
    staleTime: CHART_STALE_MS,
    refetchInterval: live && endUtc === null ? (paused ? PAUSED_REFRESH_MS : CHART_REFRESH_MS) : false,
    retry: false,
    // Paging keeps the same session's last range on screen; another session's is never shown.
    placeholderData: (previous) => (previous?.session_id === sessionId ? previous : undefined),
  });
  const chart = query.data && query.data.session_id === sessionId ? query.data : null;
  const lastTrade = useLastTradePrice(chart?.market ?? null, live, paused ? PAUSED_REFRESH_MS : PRICE_REFRESH_MS);
  const unit = chart ? baseAsset(chart.market) : '';
  const paged = endUtc !== null;

  const hasCandles = (chart?.candles.length ?? 0) > 0;
  const status = query.isPending ? 'loading' : hasCandles ? 'ready' : query.isError && !chart ? 'error' : 'empty';
  const position = chart?.open_position ?? null;
  return (
    <section aria-label="차트" className="rounded-md border border-[var(--border)] bg-[var(--card)]">
      <header className="min-h-9 px-3 py-1 flex flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b border-[var(--border)]">
        <h2 className="text-section font-semibold">
          차트 · 체결 위치
          {chart ? (
            <span className="num text-caption font-normal text-[var(--muted-foreground)]">
              {' '}· {chart.market} · 세션 주기 {intervalLabel(chart.interval)}
            </span>
          ) : null}
        </h2>
        {chart ? (
          <span className="num text-caption text-[var(--meta)]" title={chart.as_of_utc}>
            완료된 봉 기준 {formatClock(chart.as_of_utc)} KST · 갱신 <RelativeTime atMs={query.dataUpdatedAt || null} warnAfterMs={60_000} />
            {query.isError ? ' · 새로 불러오지 못했습니다' : ''}
          </span>
        ) : null}
      </header>
      <div className="p-3 space-y-2">
        {chart && (hasCandles || paged) ? (
          <ChartRangeBar
            span="RECENT"
            canPageBack={chart.has_older && hasCandles}
            paged={paged}
            onOlder={() => chart.candles[0] && setPaging({ sessionId, endUtc: chart.candles[0].open_time_utc })}
            onNewest={() => setPaging(null)}
          />
        ) : null}
        <QueryState
          status={status}
          subject="세션 차트"
          error={query.error}
          onRetry={() => void query.refetch()}
          skeletonRows={4}
          empty={{
            // The server answered and there are no bars: an expected state (a session that ended
            // before its first bar closed), not a failure.
            title: '표시할 봉이 없습니다',
            description: chart?.candles_note_ko ?? '이 세션의 봉이 아직 저장되지 않았습니다.',
          }}
        >
          {chart?.candles_note_ko ? <p className="text-caption text-[var(--muted-foreground)]">{chart.candles_note_ko}</p> : null}
          {query.isPlaceholderData ? (
            <p role="status" className="text-caption text-[var(--muted-foreground)]">
              차트 조회 중…
            </p>
          ) : (
            <ResearchMultiPaneChart
              priceOnly
              candles={chart?.candles ?? []}
              formingCandle={chart?.forming_candle ?? null}
              equityPoints={EMPTY_EQUITY_POINTS}
              markers={chart?.markers ?? []}
              showEma={false}
              showMarkers
              theme={theme}
              lastPrice={lastTrade.price}
              lastPriceAtMs={lastTrade.tradeAtMs}
              quantityUnit={unit}
              position={
                position && position.market === chart?.market
                  ? { quantity: position.quantity, avgEntryPrice: position.avg_entry_price, stopPrice: position.hard_stop_price ?? null }
                  : null
              }
              positionNote={position ? null : (chart?.position_note_ko ?? null)}
              paneTitle={chart ? drawnLabel(chart, paged) : undefined}
              outOfRangeWhere={(counts) =>
                `차트에 그리지 않은 체결: ${outsideCounts(counts)}. ${
                  counts.earlier > 0 && chart?.has_older ? "'이전 봉'으로 넘겨 보십시오. " : ''
                }${counts.later > 0 && paged ? "'최신 봉으로'에서 보입니다. " : ''}체결 목록은 아래 활동에 있습니다.`
              }
              attribution={false}
            />
          )}
          {live && hasCandles && lastTrade.note ? (
            <p className="text-caption text-[var(--muted-foreground)]">{lastTrade.note}</p>
          ) : null}
        </QueryState>
      </div>
      {hasCandles ? (
        <div className="px-3 pb-2">
          <ChartAttribution />
        </div>
      ) : null}
    </section>
  );
}
