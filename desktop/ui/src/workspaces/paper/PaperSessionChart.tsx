import { useEffect, useRef, useState } from 'react';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { ChevronLeft, ChevronRight } from 'lucide-react';
import type { EquityChartPoint, SessionChartResponse, SessionChartSpan } from '@/lib/contracts';
import type { McpDesktopClient } from '@/lib/api';
import { formatClock, formatPrice } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { EmptyState, MoneyValue, QtyValue } from '@/components/ui/Primitives';
import { barsOfCandles, ChartAttribution, outsideCounts, placeFills, ResearchMultiPaneChart } from '@/components/ResearchMultiPaneChart';
import { RelativeTime } from '@/components/ui/RelativeTime';
import { intervalLabel } from '@/lib/liveops/labels';
import { useLastTradePrice } from './liveChartFeed';
import { baseAsset } from './paperModel';

const CHART_FAILED_KO = '차트 데이터를 불러오지 못했습니다';
const EMPTY_EQUITY_POINTS: EquityChartPoint[] = [];
/** A running session re-reads its newest bars on this cadence while the window is visible; a stopped one is read once. */
const RUNNING_REFRESH_MS = 5_000;
/** The whole-session read aggregates up to 10,080 stored bars on the server, so it is re-read less often. */
const SESSION_REFRESH_MS = 30_000;
/**
 * Bars per read. About 3 px a bar at the owner's window width, so bodies stay readable; the
 * server picks the finest interval that fits this count for the whole-session view.
 */
export const CHART_BARS = 300;
/** About eight rows show at once (28 px each, plus the header); older fills scroll. */
const FILLS_MAX_HEIGHT = 'max-h-[252px]';

/**
 * Which range a session chart opens on, from its first newest-bars read: the whole session when
 * older bars exist and some fills fall before the newest bars (the newest-bars read carries every fill
 * of the market). Otherwise the newest bars, which then hold every fill and keep the forming bar.
 */
export function defaultSpan(
  recent: Pick<SessionChartResponse, 'candles' | 'markers' | 'has_older' | 'forming_candle'>,
): SessionChartSpan {
  if (!recent.has_older) return 'RECENT';
  const bars = barsOfCandles([...recent.candles, ...(recent.forming_candle ? [recent.forming_candle] : [])]);
  return placeFills(recent.markers, bars).earlier.length > 0 ? 'SESSION' : 'RECENT';
}

/** Segmented control: 최근 / 세션 전체, and the pager of the newest-bars view. */
export function ChartRangeBar({
  span,
  onSpan,
  sessionDisabledReason,
  canPageBack,
  paged,
  onOlder,
  onNewest,
}: {
  span: SessionChartSpan;
  /** Absent for LIVE, which has no whole-session view. */
  onSpan?: (span: SessionChartSpan) => void;
  sessionDisabledReason?: string | null;
  canPageBack: boolean;
  paged: boolean;
  onOlder: () => void;
  onNewest: () => void;
}) {
  const button = 'h-6 px-2 text-caption whitespace-nowrap';
  const segment = (value: SessionChartSpan, label: string, disabledReason?: string | null) => {
    const on = span === value;
    return (
      <button
        type="button"
        aria-pressed={on}
        disabled={Boolean(disabledReason)}
        title={disabledReason ?? undefined}
        data-span={value}
        onClick={() => onSpan?.(value)}
        className={`${button} ${on ? 'bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold' : 'bg-[var(--card)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] disabled:opacity-50 disabled:hover:text-[var(--muted-foreground)]'}`}
      >
        {label}
      </button>
    );
  };
  const pagerButton = `${button} inline-flex items-center gap-0.5 rounded border border-[var(--border-strong)] bg-[var(--card)] hover:border-[var(--primary)] disabled:opacity-50 disabled:hover:border-[var(--border-strong)]`;
  return (
    <div className="flex flex-wrap items-center gap-2">
      {onSpan ? (
        <div role="group" aria-label="차트 범위" className="inline-flex gap-px rounded border border-[var(--border-strong)] bg-[var(--border)] overflow-hidden">
          {segment('RECENT', '최근')}
          {segment('SESSION', '세션 전체', sessionDisabledReason)}
        </div>
      ) : null}
      {span === 'RECENT' ? (
        <>
          <button
            type="button"
            disabled={!canPageBack}
            title={canPageBack ? `이 범위 앞의 ${CHART_BARS}봉으로 바꿔 봅니다` : '이 범위보다 앞선 봉이 없습니다'}
            onClick={onOlder}
            className={pagerButton}
          >
            <ChevronLeft className="inline w-3.5 h-3.5 -ml-0.5" aria-hidden="true" />
            이전 봉
          </button>
          {paged ? (
            <button type="button" onClick={onNewest} className={pagerButton}>
              최신 봉으로
              <ChevronRight className="inline w-3.5 h-3.5 -mr-0.5" aria-hidden="true" />
            </button>
          ) : null}
        </>
      ) : null}
    </div>
  );
}

/** What the price pane draws, in words: "1시간봉 144개 · 1분봉을 묶어 표시". */
export function drawnLabel(chart: Pick<SessionChartResponse, 'candles' | 'candle_interval' | 'interval'>, paged: boolean): string {
  // A reply from a server that predates `candle_interval` draws the session's own interval.
  const drawnInterval = chart.candle_interval ?? chart.interval;
  const drawn = `${intervalLabel(drawnInterval)} ${chart.candles.length}개`;
  const grouped = drawnInterval !== chart.interval ? ` · ${intervalLabel(chart.interval)}을 ${intervalLabel(drawnInterval)}으로 묶어 표시` : '';
  const first = chart.candles[0];
  const last = chart.candles[chart.candles.length - 1];
  const range = paged && first && last ? ` · ${formatClock(first.open_time_utc)} ~ ${formatClock(last.close_time_utc)}` : '';
  return `${drawn}${grouped}${range}`;
}

interface PaperSessionChartProps {
  client: McpDesktopClient;
  sessionId: string;
  running: boolean;
  /** Fills per market from the overview, to count what the whole-session view leaves out. */
  fillCountByMarket?: ReadonlyMap<string, number>;
}

/** Candles the paper session traded on and every virtual fill on the bar that holds it. Read only. */
export function PaperSessionChart({ client, sessionId, running, fillCountByMarket }: PaperSessionChartProps) {
  const { theme } = useWorkbench();
  // null charts the session's first market; the parent keys this component by session, so a new session starts there.
  const [picked, setPicked] = useState<string | null>(null);
  // null until the first newest-bars read decides (see defaultSpan); the person's choice wins after that.
  const [span, setSpan] = useState<SessionChartSpan | null>(null);
  const [endUtc, setEndUtc] = useState<string | null>(null);
  const requested: SessionChartSpan = span ?? 'RECENT';
  const query = useQuery<SessionChartResponse>({
    queryKey: ['session-chart', 'PAPER', client.getBaseUrl(), sessionId, picked, requested, endUtc],
    queryFn: ({ signal }) =>
      client.fetchSessionChart(
        { kind: 'PAPER', session_id: sessionId, max_candles: CHART_BARS, market: picked, span: requested, end_utc: endUtc },
        signal,
      ),
    staleTime: 15_000,
    // A past window does not change; only the newest bars and the whole session move.
    refetchInterval: running && endUtc === null ? requested === 'SESSION' ? SESSION_REFRESH_MS : RUNNING_REFRESH_MS : false,
    retry: false,
    // The controls stay on screen while the next range loads; the body shows the loading line instead of the old range.
    placeholderData: keepPreviousData,
  });
  const switching = query.isPlaceholderData;
  const fresh = switching ? null : (query.data ?? null);
  // Whether the newest bars already reach back to the session start, from the last unpaged newest-bars read.
  const [recentIsWhole, setRecentIsWhole] = useState<boolean | null>(null);
  useEffect(() => {
    if (!fresh || (fresh.span ?? 'RECENT') !== 'RECENT' || endUtc !== null) return;
    setRecentIsWhole(!fresh.has_older);
    if (span === null) setSpan(defaultSpan(fresh));
  }, [fresh, endUtc, span]);
  const chart = span === null ? null : fresh;
  // Kept so a failed read of one market does not take the selector away.
  const marketsRef = useRef<string[]>([]);
  if (query.data) marketsRef.current = query.data.markets ?? [];
  const markets = marketsRef.current;
  const shownMarket = picked ?? query.data?.market ?? markets[0] ?? null;
  const lastTrade = useLastTradePrice(chart?.market ?? null, running);
  const unit = chart ? baseAsset(chart.market) : '';

  const choose = (next: { market?: string; span?: SessionChartSpan; end?: string | null }) => {
    if (next.market !== undefined) {
      setPicked(next.market);
      setRecentIsWhole(null);
    }
    if (next.span !== undefined) setSpan(next.span);
    setEndUtc(next.end ?? null);
  };

  let body: React.ReactNode;
  if (query.isError && !query.data) {
    body = <EmptyState title={CHART_FAILED_KO} description="차트가 없다는 뜻이 아니라 확인하지 못했다는 뜻입니다. 새로고침으로 다시 읽습니다." />;
  } else if (query.isPending || switching || chart === null) {
    body = (
      <p role="status" aria-label="차트 조회 중" className="text-caption text-[var(--muted-foreground)]">
        차트 조회 중…
      </p>
    );
  } else if (chart.candles.length === 0 && chart.markers.length === 0) {
    body = <EmptyState title="표시할 차트가 없습니다" description={chart.candles_note_ko || '이 세션이 처리한 봉과 체결이 아직 없습니다.'} />;
  } else {
    const fills = [...chart.markers].reverse();
    const paged = endUtc !== null;
    // Only the whole-session read drops fills (those before its first bar); the overview's per-market
    // count says how many. The newest-bars read carries every fill.
    const dropped = chart.span === 'SESSION' ? Math.max(0, (fillCountByMarket?.get(chart.market) ?? 0) - chart.markers.length) : 0;
    const where = ({ earlier, later, gap }: { earlier: number; later: number; gap: number }) => {
      const hints = [
        earlier > 0 && chart.span === 'RECENT' ? (chart.has_older ? "'세션 전체'로 보거나 '이전 봉'으로 넘겨 보십시오" : '그 구간의 봉은 저장소에 없습니다') : '',
        later > 0 && paged ? "'최신 봉으로'에서 보입니다" : '',
      ].filter(Boolean);
      return `차트에 그리지 않은 체결: ${outsideCounts({ earlier, later, gap })}. ${hints.length > 0 ? `${hints.join(' · ')}. ` : ''}모두 아래 체결 표에 있습니다.`;
    };
    body = (
      <div className="space-y-2">
        {chart.candles.length > 0 ? (
          <ResearchMultiPaneChart
            priceOnly
            candles={chart.candles}
            formingCandle={chart.forming_candle}
            equityPoints={EMPTY_EQUITY_POINTS}
            markers={chart.markers}
            showEma={false}
            showMarkers
            theme={theme}
            lastPrice={lastTrade.price}
            lastPriceAtMs={lastTrade.tradeAtMs}
            outOfRangeWhere={where}
            quantityUnit={unit}
            paneTitle={drawnLabel(chart, paged)}
            attribution={false}
          />
        ) : (
          <EmptyState title="이 범위에 봉이 없습니다" description={chart.candles_note_ko || '체결은 아래 표에 있습니다.'} />
        )}
        {running && chart.candles.length > 0 && lastTrade.note ? (
          <p className="text-caption text-[var(--muted-foreground)]">{lastTrade.note}</p>
        ) : null}
        {chart.candles.length > 0 && chart.candles_note_ko ? (
          <p className="text-caption text-[var(--muted-foreground)]">{chart.candles_note_ko}</p>
        ) : null}
        {dropped > 0 ? (
          <p className="text-caption text-[var(--muted-foreground)]">
            이 마켓의 체결 {chart.markers.length + dropped}건 중 {dropped}건은 세션 전체 봉보다 앞서 있어 차트와 아래 표에 없습니다.
            '최근'에서 '이전 봉'으로 넘겨 보십시오.
          </p>
        ) : null}
        {fills.length > 0 ? (
          <div>
            <p className="px-2 pb-1 text-caption text-[var(--muted-foreground)]">
              {markets.length > 1 ? `${chart.market} ` : ''}체결 {fills.length}건 · 최신순
            </p>
            <div className={`${FILLS_MAX_HEIGHT} overflow-y-auto scroll-thin`}>
              <table aria-label="모의 체결 내역" className="w-full border-collapse text-left text-caption">
                <thead className="text-[var(--meta)] whitespace-nowrap">
                  <tr className="h-7">
                    {[
                      ['시각 (KST)', ''],
                      ['구분', ''],
                      ['체결 가격', 'text-right'],
                      ['수량', 'text-right'],
                      ['수수료', 'text-right'],
                      ['거래 실현 손익', 'text-right'],
                    ].map(([label, align]) => (
                      <th
                        key={label}
                        className={`sticky top-0 z-10 bg-[var(--card)] px-2 font-medium shadow-[inset_0_-1px_0_var(--border)] ${align}`}
                      >
                        {label}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {fills.map((m, idx) => (
                    <tr key={`${m.time_utc}-${m.order_id ?? idx}`} className="h-7 border-b border-[var(--border)] last:border-0">
                      <td className="px-2 num whitespace-nowrap">{formatClock(m.time_utc)}</td>
                      <td className="px-2 whitespace-nowrap">{m.side === 'BUY' ? '매수' : '매도'}</td>
                      <td className="px-2 text-right num whitespace-nowrap">{formatPrice(m.price)}</td>
                      <td className="px-2 text-right whitespace-nowrap">
                        <QtyValue value={m.quantity} maxDecimals={8} /> <span className="text-[var(--muted-foreground)]">{unit}</span>
                      </td>
                      <td className="px-2 text-right whitespace-nowrap">
                        <MoneyValue value={m.fee_krw} decimals={2} unavailableText="기록 없음" />
                      </td>
                      <td className="px-2 text-right whitespace-nowrap">
                        {m.realized_pnl_krw ? <MoneyValue value={m.realized_pnl_krw} decimals={0} signed colored /> : <span className="text-[var(--meta)]">—</span>}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>
        ) : null}
      </div>
    );
  }

  const shown = fresh ?? query.data ?? null;
  return (
    <section aria-label="세션 차트" className="rounded-md border border-[var(--border)] bg-[var(--card)] p-3 space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1.5">
        <h2 className="text-section font-semibold">
          세션 차트
          {shown ? (
            <span className="num text-caption font-normal text-[var(--muted-foreground)]">
              {' '}· {markets.length > 1 ? '' : `${shown.market} · `}세션 주기 {intervalLabel(shown.interval)}
            </span>
          ) : null}
        </h2>
        {shown ? (
          <span className="text-caption text-[var(--meta)] num" title={shown.as_of_utc}>
            완료된 봉 기준 {formatClock(shown.as_of_utc)} KST · 갱신 <RelativeTime atMs={query.dataUpdatedAt || null} warnAfterMs={60_000} />
            {query.isError ? ' · 새로 불러오지 못했습니다' : ''}
          </span>
        ) : null}
      </div>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
        {markets.length > 1 ? (
          <div role="group" aria-label="차트 마켓" className="inline-flex flex-wrap gap-px rounded border border-[var(--border-strong)] bg-[var(--border)] overflow-hidden">
            {markets.map((market) => {
              const on = market === shownMarket;
              return (
                <button
                  key={market}
                  type="button"
                  aria-pressed={on}
                  data-market={market}
                  onClick={() => choose({ market })}
                  className={`h-6 px-2 text-caption num whitespace-nowrap ${on ? 'bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold' : 'bg-[var(--card)] text-[var(--muted-foreground)] hover:text-[var(--foreground)]'}`}
                >
                  {market}
                </button>
              );
            })}
          </div>
        ) : null}
        {span !== null ? (
          <ChartRangeBar
            span={span}
            onSpan={(next) => choose({ span: next })}
            sessionDisabledReason={span === 'RECENT' && recentIsWhole ? '최근 봉이 이미 세션 전체를 담고 있습니다' : null}
            canPageBack={Boolean(chart?.has_older && chart.candles.length > 0)}
            paged={endUtc !== null}
            onOlder={() => chart?.candles[0] && setEndUtc(chart.candles[0].open_time_utc)}
            onNewest={() => setEndUtc(null)}
          />
        ) : null}
      </div>
      {body}
      {chart && chart.candles.length > 0 ? <ChartAttribution /> : null}
    </section>
  );
}
