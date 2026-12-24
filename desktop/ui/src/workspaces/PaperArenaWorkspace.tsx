import { useEffect, useMemo, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import type { PaperMarketOverviewDto, PaperSessionOverviewDto } from '@/lib/contracts';
import { useWorkbench } from '@/state/workbench';
import { OfflineGuardBanner, StatusBadge } from '@/components/ui/Primitives';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { MarketOrderbookAndTradesPanel } from '@/components/MarketOrderbookAndTradesPanel';
import { PaperFeedLine } from './paper/PaperFeedLine';
import { PaperMarketsTable } from './paper/PaperMarketsTable';
import { PaperRoster } from './paper/PaperRoster';
import { PaperSessionChart } from './paper/PaperSessionChart';
import { PaperSessionSummary } from './paper/PaperSessionSummary';
import { PaperTradeStats } from './paper/PaperTradeStats';
import { formatDurationKo, formatKstHm } from './paper/paperModel';
import { usePaperOverview } from './paper/usePaperOverview';

/** 모의투자: what the simulated sessions did. The AI starts sessions; the selected one can be paused, resumed or stopped here. */
export function PaperArenaWorkspace() {
  const { client, realtimeStatus, setWorkspace, inspectEvidence, pushToast, focusedSessionId, setFocusedSessionId } = useWorkbench();
  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  // 홈 sends the session of the newest paper fill here; take it once, as 활동 does for live sessions.
  useEffect(() => {
    if (focusedSessionId) {
      setSelectedSessionId(focusedSessionId);
      setFocusedSessionId(null);
    }
  }, [focusedSessionId, setFocusedSessionId]);

  const overviewQuery = usePaperOverview(client);

  const overview = overviewQuery.data ?? null;
  const sessionEntries = useMemo<PaperSessionOverviewDto[]>(
    () => overview?.sessions ?? [],
    [overview?.sessions],
  );

  const activeEntry =
    sessionEntries.find((entry) => entry.session.session_id === selectedSessionId) ??
    sessionEntries[0] ??
    null;
  const activeSession = activeEntry?.session ?? null;
  const soleMarket =
    activeSession && activeSession.markets.length === 1
      ? (activeSession.markets[0]?.market ?? null)
      : null;

  const marketViewByMarket = useMemo(() => {
    const map = new Map<string, PaperMarketOverviewDto>();
    for (const mv of activeEntry?.market_views ?? []) {
      map.set(mv.market, mv);
    }
    return map;
  }, [activeEntry?.market_views]);

  if (!client) {
    return <OfflineGuardBanner workspaceTitle="모의투자" />;
  }

  const wsBanner = overview?.ws_banner ?? null;
  const recentReconnects = overview?.recent_reconnects ?? [];
  const overviewStatus = deriveQueryStatus({
    isPending: overviewQuery.isPending,
    isError: overviewQuery.isError,
    hasData: overview !== null,
    isEmpty: overview !== null && sessionEntries.length === 0,
  });
  const retryOverview = () => void overviewQuery.refetch();

  return (
    <section className="flex-1 flex flex-col min-h-0 overflow-hidden text-body">
      <div className="shrink-0 min-h-11 px-4 py-1 bg-[var(--card)] border-b border-[var(--border)] flex items-center justify-between gap-x-4 gap-y-1">
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 min-w-0">
          <div className="flex items-center gap-2.5">
            <h1 className="text-section font-semibold">모의투자</h1>
            <StatusBadge tone="info">VIRTUAL / SIMULATED · 실주문 없음</StatusBadge>
          </div>
          <PaperTradeStats client={client} />
        </div>
        <button
          type="button"
          onClick={() => {
            void overviewQuery.refetch();
            pushToast('모의투자 세션 현황을 새로고침했습니다.', 'info');
          }}
          className="h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption"
          title="새로고침"
        >
          <RefreshCw className="w-3.5 h-3.5" />
          <span>새로고침</span>
        </button>
      </div>

      <PaperFeedLine
        status={overviewStatus}
        wsBanner={wsBanner}
        marketFeed={realtimeStatus?.market ?? null}
        isError={overviewQuery.isError}
        dataUpdatedAt={overviewQuery.dataUpdatedAt}
        onOpenConnectionDrawer={() => setWorkspace('connection')}
      />

      <div className="flex-1 flex min-h-0 overflow-hidden">
        <PaperRoster
          entries={sessionEntries}
          loaded={overview !== null}
          status={overviewStatus}
          activeSessionId={activeSession?.session_id ?? null}
          onSelect={setSelectedSessionId}
          onRetry={retryOverview}
        />

        <div className="flex-1 min-w-0 overflow-y-auto scroll-thin p-4 space-y-3">
          {!activeEntry || !activeSession ? (
            <>
              <QueryState
                status={overviewStatus === 'ready' || overviewStatus === 'empty' ? 'empty' : overviewStatus}
                subject="모의투자 세션"
                onRetry={retryOverview}
                empty={{
                  title: '실행 중인 실시간 모의투자가 없습니다',
                  description:
                    'AI 에이전트(MCP)에게 전략의 실시간 모의투자를 요청하면 Upbit WebSocket 시세(단절 시 REST 자동 보충)로 이곳에서 관제됩니다.',
                }}
              />
              {overviewStatus === 'empty' ? <MarketOrderbookAndTradesPanel /> : null}
            </>
          ) : (
            <>
              {overviewQuery.isError ? (
                <QueryState
                  status="error"
                  hasData
                  subject="모의투자 세션"
                  error={overviewQuery.error}
                  lastKnownAtMs={overviewQuery.dataUpdatedAt || null}
                  onRetry={retryOverview}
                />
              ) : null}
              <PaperSessionSummary
                key={`summary-${activeSession.session_id}`}
                client={client}
                entry={activeEntry}
                stale={overviewQuery.isError}
                dataUpdatedAt={overviewQuery.dataUpdatedAt}
                onReread={async () => {
                  // Stay on this session: the overview reorders once it is stopped.
                  setSelectedSessionId(activeSession.session_id);
                  const read = await overviewQuery.refetch();
                  return read.isError ? null : (read.data?.sessions ?? null);
                }}
              />

              <PaperSessionChart
                key={activeSession.session_id}
                client={client}
                sessionId={activeSession.session_id}
                running={activeSession.state === 'RUNNING'}
                fillCountByMarket={new Map(activeSession.markets.map((m) => [m.market, m.fill_count]))}
              />

              <PaperMarketsTable
                entry={activeEntry}
                marketViewByMarket={marketViewByMarket}
                inspectEvidence={inspectEvidence}
              />

              <MarketOrderbookAndTradesPanel
                pinnedMarket={soleMarket}
                availableMarkets={
                  activeSession.markets.length > 1
                    ? activeSession.markets.map((m) => m.market)
                    : undefined
                }
                syncLabel={activeSession.markets.length === 1 ? '선택 세션 연동' : undefined}
              />

              {recentReconnects.length > 0 ? (
                <section aria-label="최근 단절 복구" className="space-y-1">
                  <h2 className="text-section font-semibold">최근 단절 복구</h2>
                  <ul className="space-y-1 text-caption text-[var(--muted-foreground)]">
                    {recentReconnects.map((sample, idx) => (
                      <li key={`${sample.disconnected_at_utc}-${idx}`}>
                        <StatusGlyph
                          kind="ok"
                          label={`단절 복구 완료: ${formatKstHm(sample.disconnected_at_utc)} 끊김 (${formatDurationKo(sample.duration_ms)} 소요) → REST 확정봉 보충 후 실시간 WS 재개`}
                        />
                      </li>
                    ))}
                  </ul>
                </section>
              ) : null}
            </>
          )}
        </div>
      </div>
    </section>
  );
}
