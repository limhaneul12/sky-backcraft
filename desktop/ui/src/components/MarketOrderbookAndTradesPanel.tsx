import { useMemo, useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { RefreshCw } from 'lucide-react';
import type { MarketCatalogSnapshotDto, MarketMicrostructureSnapshotDto } from '@/lib/api';
import { useWorkbench } from '@/state/workbench';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { KrwMarketDirectory, MarketSelectorControls } from './microstructure/KrwMarketDirectory';
import { OrderbookLadderSection } from './microstructure/OrderbookLadderSection';
import { TradeTapeSection } from './microstructure/TradeTapeSection';
import {
  buildMicrostructureQueryParams,
  CATALOG_FETCH_LIMIT,
  computeOrderbookStaleness,
  DEFAULT_MARKETS,
  DEFAULT_MAX_ORDERBOOK_AGE_SECONDS,
  formatKstHms,
  formatObservedClockTitle,
  formatQueryErrorMessage,
  isMarketCatalogSnapshot,
  isMarketMicrostructureSnapshot,
  parsePositiveNotional,
  sourceBadgeMeta,
  type MarketOrderbookRiskGuard,
} from './microstructure/microstructureModel';

export type { MarketOrderbookRiskGuard } from './microstructure/microstructureModel';

export interface MarketOrderbookAndTradesPanelProps {
  /** Pinned market from the selected session (e.g. "KRW-BTC"). When set, hides the market switcher buttons. */
  pinnedMarket?: string | null;
  /** Optional selectable markets list when unpinned (e.g. multi-market paper session). */
  availableMarkets?: readonly string[];
  /** Optional BID order notional in KRW (e.g. session's max_order_notional_krw) for VWAP/slippage preview. */
  estimateNotionalKrw?: string | null;
  /** Optional session risk guard limits for spread / slippage / staleness display. */
  riskGuard?: MarketOrderbookRiskGuard | null;
  /** Short badge next to a pinned market (e.g. "선택 세션 연동"). */
  syncLabel?: string;
  /** Pause automatic polling when false (defaults to true). */
  active?: boolean;
  className?: string;
}

function MicrostructureSkeleton() {
  return (
    <div role="status" aria-busy="true" aria-label="호가 및 체결 조회 중" className="p-3 space-y-2">
      <StatusGlyph kind="progress" label="호가 및 체결 조회 중" className="text-caption text-[var(--muted-foreground)]" />
      <div aria-hidden="true" className="grid grid-cols-1 min-[960px]:grid-cols-2 gap-3">
        {[0, 1].map((col) => (
          <div key={col} className="space-y-2">
            {Array.from({ length: 6 }, (_, idx) => (
              <div key={idx} className="flex items-center gap-2 h-6">
                <div className="h-3 w-12 rounded bg-[var(--elevated)]" />
                <div className="h-3 flex-1 rounded bg-[var(--elevated)]" />
                <div className="h-3 w-20 rounded bg-[var(--elevated)]" />
              </div>
            ))}
          </div>
        ))}
      </div>
    </div>
  );
}

function MicrostructureHeaderControls(props: {
  narrowTab: 'orderbook' | 'trades';
  levelDepth: 10 | 15;
  canFetch: boolean;
  isFetching: boolean;
  onChangeNarrowTab: (tab: 'orderbook' | 'trades') => void;
  onChangeLevelDepth: (depth: 10 | 15) => void;
  onRefresh: () => void;
}) {
  return (
    <div className="flex items-center gap-1.5 shrink-0">
      <div role="group" aria-label="호가 및 체결 보기 전환" className="inline-flex min-[960px]:hidden items-center rounded border border-[var(--border-control)] bg-[var(--background)] p-0.5 gap-0.5">
        {(['orderbook', 'trades'] as const).map((tab) => (
          <button
            key={tab}
            type="button"
            aria-pressed={props.narrowTab === tab}
            onClick={() => props.onChangeNarrowTab(tab)}
            className={`h-6 px-2 rounded text-caption ${props.narrowTab === tab ? 'bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold' : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'}`}
          >
            {tab === 'orderbook' ? '호가' : '체결'}
          </button>
        ))}
      </div>
      <div role="group" aria-label="호가 깊이 선택" className="inline-flex items-center rounded border border-[var(--border-control)] bg-[var(--background)] p-0.5 gap-0.5">
        {([10, 15] as const).map((depth) => (
          <button
            key={depth}
            type="button"
            aria-pressed={props.levelDepth === depth}
            onClick={() => props.onChangeLevelDepth(depth)}
            className={`h-6 px-2 rounded text-caption num ${props.levelDepth === depth ? 'bg-[var(--elevated)] text-[var(--foreground)] font-semibold' : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'}`}
          >
            {depth}호가
          </button>
        ))}
      </div>
      <button
        type="button"
        disabled={!props.canFetch || props.isFetching}
        onClick={props.onRefresh}
        title="호가 및 체결 즉시 새로고침"
        className="h-7 px-2 rounded border border-[var(--border-control)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption text-[var(--foreground)] disabled:opacity-45"
      >
        <RefreshCw className="w-3 h-3" strokeWidth={1.75} />
        <span>새로고침</span>
      </button>
    </div>
  );
}

function MicrostructureErrorBanner({ errorMessage, onRetry }: { errorMessage: string | null; onRetry: () => void }) {
  return (
    <div role="status" data-testid="microstructure-error" className="p-3 bg-[var(--err-tint)] space-y-1.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <StatusGlyph kind="error" label="실시간 호가 · 체결을 불러오지 못했습니다" className="text-body font-semibold text-[var(--foreground)]" />
        <button type="button" onClick={onRetry} className="h-7 px-2.5 rounded border border-[var(--border-control)] bg-[var(--card)] text-caption hover:border-[var(--primary)]">
          재조회
        </button>
      </div>
      <p className="text-caption text-[var(--muted-foreground)]">시세 스냅샷 조회에 실패해 현재 호가와 체결을 표시할 수 없습니다.</p>
      {errorMessage ? <code className="block num text-caption text-[var(--muted-foreground)] break-all select-text">{errorMessage}</code> : null}
    </div>
  );
}

export function MarketOrderbookAndTradesPanel({
  pinnedMarket = null,
  availableMarkets,
  estimateNotionalKrw = null,
  riskGuard = null,
  syncLabel,
  active = true,
  className = '',
}: MarketOrderbookAndTradesPanelProps) {
  const { client } = useWorkbench();
  const hasExplicitSessionMarkets = Boolean(availableMarkets && availableMarkets.length > 0);
  const canSearchCatalog = !pinnedMarket && !hasExplicitSessionMarkets;
  const marketOptions = useMemo(
    () => (availableMarkets && availableMarkets.length > 0 ? Array.from(new Set(availableMarkets)) : [...DEFAULT_MARKETS]),
    [availableMarkets],
  );

  const [selectedMarket, setSelectedMarket] = useState<string>(marketOptions[0] ?? 'KRW-BTC');
  const [levelDepth, setLevelDepth] = useState<10 | 15>(15);
  const [narrowTab, setNarrowTab] = useState<'orderbook' | 'trades'>('orderbook');
  const [pickerOpen, setPickerOpen] = useState(false);
  const pickerToggleRef = useRef<HTMLButtonElement>(null);

  const activeMarket = pinnedMarket
    ? pinnedMarket
    : hasExplicitSessionMarkets
      ? marketOptions.includes(selectedMarket) ? selectedMarket : (marketOptions[0] ?? 'KRW-BTC')
      : selectedMarket;

  const displayedMarketButtons = useMemo(
    () => (hasExplicitSessionMarkets || marketOptions.includes(activeMarket) ? marketOptions : [...marketOptions, activeMarket]),
    [activeMarket, hasExplicitSessionMarkets, marketOptions],
  );

  const canFetch = Boolean(active && client && typeof client.fetchMarketMicrostructure === 'function');
  const canFetchCatalog = Boolean(active && client && typeof client.fetchMarketCatalog === 'function');
  const baseUrl = client?.getBaseUrl() ?? null;

  const catalogQuery = useQuery<MarketCatalogSnapshotDto>({
    queryKey: ['market-catalog', baseUrl],
    queryFn: async ({ signal }) => {
      if (!client) throw new Error('마켓 카탈로그 클라이언트가 연결되어 있지 않습니다.');
      const result: unknown = await client.fetchMarketCatalog({ limit: CATALOG_FETCH_LIMIT }, signal);
      if (!isMarketCatalogSnapshot(result)) throw new Error('마켓 카탈로그 응답 형식이 예상 계약과 일치하지 않습니다.');
      return result;
    },
    enabled: canFetchCatalog,
    staleTime: 60_000,
    retry: false,
    refetchOnWindowFocus: false,
  });

  const catalog = catalogQuery.data ?? null;
  const activeMarketEntry = useMemo(
    () => catalog?.items.find((entry) => entry.market === activeMarket) ?? null,
    [catalog, activeMarket],
  );
  const normalizedEstimateNotional = useMemo(() => parsePositiveNotional(estimateNotionalKrw), [estimateNotionalKrw]);

  const query = useQuery<MarketMicrostructureSnapshotDto>({
    queryKey: ['market-microstructure', baseUrl, activeMarket, levelDepth, normalizedEstimateNotional ?? null],
    queryFn: async ({ signal }) => {
      if (!client) throw new Error('호가·체결 클라이언트가 연결되어 있지 않습니다.');
      const params = buildMicrostructureQueryParams(activeMarket, levelDepth, normalizedEstimateNotional);
      const result: unknown = await client.fetchMarketMicrostructure(params, signal);
      if (!isMarketMicrostructureSnapshot(result)) throw new Error('호가·체결 응답 형식이 예상 계약과 일치하지 않습니다.');
      return result;
    },
    enabled: canFetch,
    staleTime: 1000,
    retry: false,
    refetchInterval: () => (typeof document !== 'undefined' && document.visibilityState === 'hidden' ? false : 2000),
    placeholderData: (previousData, previousQuery) =>
      previousQuery?.queryKey[2] === activeMarket ? previousData : undefined,
  });

  const snapshot = query.data ?? null;
  const maxOrderbookAgeSec =
    riskGuard?.maxOrderbookAgeSeconds && riskGuard.maxOrderbookAgeSeconds > 0
      ? riskGuard.maxOrderbookAgeSeconds
      : DEFAULT_MAX_ORDERBOOK_AGE_SECONDS;
  const staleness = computeOrderbookStaleness(snapshot?.evaluated_at_utc, snapshot?.orderbook?.provider_at_utc, maxOrderbookAgeSec);
  const sourceMeta = sourceBadgeMeta(snapshot?.orderbook_source ?? snapshot?.trades_source ?? null);
  const observedIso = snapshot?.orderbook?.observed_at_utc ?? snapshot?.evaluated_at_utc ?? null;
  const errorMessage = formatQueryErrorMessage(query.error);

  const closePicker = (restoreFocus = false) => {
    setPickerOpen(false);
    if (restoreFocus) pickerToggleRef.current?.focus();
  };

  return (
    <section
      aria-label="실시간 호가창 및 체결창"
      data-testid="market-microstructure-panel"
      className={`rounded-md border border-[var(--border)] bg-[var(--card)] overflow-hidden ${className}`}
    >
      <div className="px-3 py-2 bg-[var(--content)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          <h2 className="text-section font-semibold text-[var(--foreground)] whitespace-nowrap">실시간 호가 · 체결</h2>
          <MarketSelectorControls
            pinnedMarket={pinnedMarket}
            activeMarket={activeMarket}
            displayedMarketButtons={displayedMarketButtons}
            activeMarketEntry={activeMarketEntry}
            syncLabel={syncLabel}
            canSearchCatalog={canSearchCatalog}
            pickerOpen={pickerOpen}
            pickerToggleRef={pickerToggleRef}
            onSelectMarket={setSelectedMarket}
            onTogglePicker={() => setPickerOpen((open) => !open)}
          />
          <StatusBadge tone={sourceMeta.tone} glyph={sourceMeta.glyph} mono={false} title={sourceMeta.title}>
            {sourceMeta.label}
          </StatusBadge>
          {observedIso ? (
            <span data-testid="microstructure-observed-clock" className="num text-caption text-[var(--meta)] whitespace-nowrap" title={formatObservedClockTitle(observedIso)}>
              {formatKstHms(observedIso)} KST
            </span>
          ) : null}
          {staleness.isStale ? (
            <StatusBadge tone="warn" glyph="stale" mono={false} title={`호가 기준 시각 대비 ${staleness.ageSeconds ?? '?'}초 경과 (임계치 ${maxOrderbookAgeSec}초)`}>
              호가 지연{staleness.ageSeconds !== null ? ` · ${staleness.ageSeconds}초` : ''}
            </StatusBadge>
          ) : null}
        </div>
        <MicrostructureHeaderControls
          narrowTab={narrowTab}
          levelDepth={levelDepth}
          canFetch={canFetch}
          isFetching={query.isFetching}
          onChangeNarrowTab={setNarrowTab}
          onChangeLevelDepth={setLevelDepth}
          onRefresh={() => void query.refetch()}
        />
      </div>

      {pickerOpen && canSearchCatalog ? (
        <KrwMarketDirectory
          activeMarket={activeMarket}
          catalog={catalog}
          catalogPending={catalogQuery.isPending}
          catalogError={catalogQuery.isError}
          canFetchCatalog={canFetchCatalog}
          onSelectMarket={(market) => {
            setSelectedMarket(market);
            closePicker(true);
          }}
          onClose={closePicker}
          onRetryCatalog={() => void catalogQuery.refetch()}
        />
      ) : null}

      {!canFetch ? (
        <div role="status" className="p-3 text-caption text-[var(--muted-foreground)]">
          호가·체결 엔드포인트에 연결되어 있지 않습니다.
        </div>
      ) : query.isPending && !snapshot ? (
        <MicrostructureSkeleton />
      ) : query.isError && !snapshot ? (
        <MicrostructureErrorBanner errorMessage={errorMessage} onRetry={() => void query.refetch()} />
      ) : snapshot ? (
        <>
          {query.isError ? (
            <div role="status" data-testid="microstructure-refresh-stale" className="px-3 py-1.5 bg-[var(--warn-tint)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2 text-caption">
              <StatusGlyph kind="stale" label="최신 호가·체결 갱신에 실패해 직전 스냅샷을 유지하고 있습니다" className="font-medium text-[var(--foreground)]" />
              <button type="button" onClick={() => void query.refetch()} className="h-6 px-2 rounded border border-[var(--border-control)] bg-[var(--card)] text-caption hover:border-[var(--primary)]">
                재조회
              </button>
            </div>
          ) : null}
          <div className="grid grid-cols-1 min-[960px]:grid-cols-2 divide-y min-[960px]:divide-y-0 min-[960px]:divide-x divide-[var(--border)]">
            <div className={narrowTab === 'orderbook' ? 'block min-w-0' : 'hidden min-[960px]:block min-w-0'}>
              <OrderbookLadderSection orderbook={snapshot.orderbook} liquidityEstimate={snapshot.liquidity_estimate} riskGuard={riskGuard} levelDepth={levelDepth} />
            </div>
            <div className={narrowTab === 'trades' ? 'block min-w-0' : 'hidden min-[960px]:block min-w-0'}>
              <TradeTapeSection trades={snapshot.recent_trades} summary={snapshot.trade_summary} />
            </div>
          </div>
        </>
      ) : null}
    </section>
  );
}
