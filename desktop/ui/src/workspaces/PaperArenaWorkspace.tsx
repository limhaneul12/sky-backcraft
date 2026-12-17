import { useMemo, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { RefreshCw } from 'lucide-react';
import type { PaperMarketOverviewDto, PaperSessionOverviewDto } from '@/lib/contracts';
import { makeRequestId } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { ErrorBanner, OfflineGuardBanner, StatusBadge } from '@/components/ui/Primitives';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import type { OverflowMenuItem } from '@/components/ui/OverflowMenu';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { MarketOrderbookAndTradesPanel } from '@/components/MarketOrderbookAndTradesPanel';
import { PaperFeedLine } from './paper/PaperFeedLine';
import { PaperMarketsTable } from './paper/PaperMarketsTable';
import { PaperRoster } from './paper/PaperRoster';
import { PaperSessionSummary } from './paper/PaperSessionSummary';
import { PaperUnknownRequestBanner } from './paper/PaperUnknownRequestBanner';
import {
  confirmCopyFor,
  isRecord,
  paperErrorCode,
  resumeRefusalMessage,
  resumeState,
  type PaperConfirm,
  type PaperControl,
} from './paper/paperModel';
import { usePaperOverview } from './paper/usePaperOverview';

export function PaperArenaWorkspace() {
  const { client, authExpired, setWorkspace, inspectEvidence, pushToast } = useWorkbench();
  const queryClient = useQueryClient();

  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [unknownRequest, setUnknownRequest] = useState<PaperControl | null>(null);
  const [readbackNotFound, setReadbackNotFound] = useState(false);
  const [checkingSession, setCheckingSession] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<PaperConfirm | null>(null);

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
  const activeCount = overview?.active_count ?? 0;
  const stoppedCount = overview?.stopped_count ?? 0;
  const feedGap = activeSession?.state === 'RECOVERY_REQUIRED' && activeSession.recovery_cause === 'FEED_GAP';
  const canResume = activeSession?.state === 'PAUSED' || feedGap;
  const checking = checkingSession !== null && checkingSession === activeSession?.session_id;
  const controlsLocked = busy || Boolean(unknownRequest);
  const resumeLocked = controlsLocked || authExpired || overviewQuery.isError;

  /** Every paper write refreshes the roster; deletes also refresh the storage figures. */
  const refreshPaperQueries = (extraKeys: readonly string[] = []) =>
    Promise.all(
      ['paper-sessions', 'paper-sessions-summary', ...extraKeys].map((key) =>
        queryClient.invalidateQueries({ queryKey: [key] }),
      ),
    );

  const reportResume = (res: unknown, request: PaperControl) => {
    const state = resumeState(res, request);
    if (!state) throw new Error('재개 요청과 일치하는 응답을 확인하지 못했습니다.');
    if (state === 'RUNNING') {
      pushToast('모의투자 세션이 실행 중입니다.', 'ok');
    } else {
      pushToast(state === 'RECOVERY_REQUIRED'
        ? '아직 누락 구간이 남아 모의투자를 재개하지 못했습니다.'
        : '현재 모의투자 세션이 실행 중이 아닙니다.', 'warn');
    }
  };

  const submitLifecycle = async (
    request: PaperControl,
    strategyName: string,
    isFeedGapResume: boolean,
  ) => {
    setBusy(true);
    if (isFeedGapResume) setCheckingSession(request.session_id);
    setErrorMsg(null);
    const label = request.action === 'pause' ? '일시정지' : request.action === 'resume' ? '재개' : '종료';
    try {
      const res = await client.paperSessionWrite(request);
      if (request.action === 'resume') reportResume(res, request);
      setUnknownRequest(null);
      setReadbackNotFound(false);
      await refreshPaperQueries();
      inspectEvidence({
        kind: `모의투자 ${label}`,
        title: `${strategyName} · ${label}`,
        subtitle: request.session_id,
        rawJson: res,
      });
      if (request.action !== 'resume') pushToast(`모의투자 세션을 ${label}했습니다.`, 'ok');
    } catch (err) {
      const refusal = request.action === 'resume' ? resumeRefusalMessage(paperErrorCode(err)) : null;
      if (refusal !== null) {
        setUnknownRequest(null);
        setReadbackNotFound(false);
        setErrorMsg(refusal);
        await overviewQuery.refetch();
        return;
      }
      setErrorMsg(err instanceof Error ? err.message : `모의투자 ${label} 요청 실패`);
      setUnknownRequest(request);
      setReadbackNotFound(false);
    } finally {
      setCheckingSession(null);
      setBusy(false);
    }
  };

  const handleLifecycle = async (action: 'pause' | 'resume' | 'stop') => {
    if (!activeEntry || !activeSession || controlsLocked) return;
    if (action === 'resume' && (!canResume || resumeLocked)) return;
    const request: PaperControl = {
      action,
      request_id: makeRequestId(`paper-${action}`),
      session_id: activeSession.session_id,
      expected_sequence: activeSession.sequence,
    };
    await submitLifecycle(request, activeEntry.strategy_name, action === 'resume' && feedGap);
  };

  const handleRetryUnknownRequest = async () => {
    if (!unknownRequest || busy || authExpired) return;
    const entry = sessionEntries.find((item) => item.session.session_id === unknownRequest.session_id);
    const isFeedGap =
      unknownRequest.action === 'resume' &&
      entry?.session.state === 'RECOVERY_REQUIRED' &&
      entry.session.recovery_cause === 'FEED_GAP';
    await submitLifecycle(
      unknownRequest,
      entry?.strategy_name ?? unknownRequest.session_id,
      isFeedGap,
    );
  };

  const handleReadbackRecovery = async () => {
    if (!unknownRequest || busy) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const res: unknown = await client.paperSessionQuery({
        action: 'request',
        request_id: unknownRequest.request_id,
      });
      if (unknownRequest.action === 'resume') {
        if (!isRecord(res) || res.request_id !== unknownRequest.request_id) {
          throw new Error('재개 영수증을 아직 확인하지 못했습니다. 잠시 후 다시 확인하십시오.');
        }
        if (res.found !== true) {
          if (res.found === false) setReadbackNotFound(true);
          throw new Error('재개 영수증을 아직 확인하지 못했습니다. 잠시 후 다시 확인하거나 동일 요청 ID로 재시도하십시오.');
        }
        reportResume(res, unknownRequest);
      }
      await refreshPaperQueries();
      inspectEvidence({ kind: '모의투자 상태 확인', title: unknownRequest.request_id, rawJson: res });
      setUnknownRequest(null);
      setReadbackNotFound(false);
      if (unknownRequest.action !== 'resume') pushToast('서버 적용 상태를 다시 동기화했습니다.', 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '서버 상태 재확인 실패');
    } finally {
      setBusy(false);
    }
  };

  const handleStopAllSessions = async () => {
    if (activeCount === 0) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.stopAllPaperSessions();
      await refreshPaperQueries();
      pushToast(`진행 중인 모의투자 세션 ${res.stopped_count}건을 일괄 종료했습니다.`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '모의투자 일괄 종료 실패');
    } finally {
      setBusy(false);
    }
  };

  const handleDeleteSession = async (entry: PaperSessionOverviewDto) => {
    setBusy(true);
    setErrorMsg(null);
    try {
      await client.deleteResource('paper_session', entry.session.session_id);
      setSelectedSessionId(null);
      await refreshPaperQueries(['storage-usage']);
      pushToast(`모의투자 세션을 삭제했습니다: ${entry.strategy_name}`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '모의투자 세션 삭제 실패');
    } finally {
      setBusy(false);
    }
  };

  const handlePruneStoppedSessions = async () => {
    setBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.pruneStorage({
        target: 'paper_stopped',
        keep_recent: 0,
        compact: false,
      });
      setSelectedSessionId(null);
      await refreshPaperQueries(['storage-usage']);
      pushToast(`종료된 모의투자 세션 ${res.deleted_paper_sessions}건을 일괄 삭제했습니다.`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '종료 세션 일괄 삭제 실패');
    } finally {
      setBusy(false);
    }
  };

  const overviewStatus = deriveQueryStatus({
    isPending: overviewQuery.isPending,
    isError: overviewQuery.isError,
    hasData: overview !== null,
    isEmpty: overview !== null && sessionEntries.length === 0,
  });
  const retryOverview = () => void overviewQuery.refetch();

  const runConfirmed = async () => {
    const pending = confirm;
    if (!pending) return;
    if (pending.kind === 'stop-all') await handleStopAllSessions();
    else if (pending.kind === 'prune-stopped') await handlePruneStoppedSessions();
    else if (pending.kind === 'stop-one') await handleLifecycle('stop');
    else await handleDeleteSession(pending.entry);
    setConfirm(null);
  };

  const confirmCopy = confirmCopyFor(confirm, { activeCount, stoppedCount });

  const rosterMenu: OverflowMenuItem[] = [
    {
      label: `진행 중 세션 전체 종료 (${activeCount}건)`,
      onSelect: () => setConfirm({ kind: 'stop-all' }),
      disabled: controlsLocked || activeCount === 0,
    },
    {
      label: `종료된 세션 전체 삭제 (${stoppedCount}건)`,
      onSelect: () => setConfirm({ kind: 'prune-stopped' }),
      disabled: controlsLocked || stoppedCount === 0,
      danger: true,
    },
  ];

  return (
    <section className="flex-1 flex flex-col min-h-0 overflow-hidden text-body">
      {/* Header: identity and refresh only. Destructive actions live in the roster and session menus. */}
      <div className="shrink-0 h-11 px-4 bg-[var(--card)] border-b border-[var(--border)] flex items-center justify-between gap-2">
        <div className="flex items-center gap-2.5 min-w-0">
          <h1 className="text-section font-semibold">모의투자</h1>
          <StatusBadge tone="info">VIRTUAL / SIMULATED · 실주문 없음</StatusBadge>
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
        isError={overviewQuery.isError}
        dataUpdatedAt={overviewQuery.dataUpdatedAt}
        onOpenConnectionDrawer={() => setWorkspace('websocket')}
      />

      {unknownRequest ? (
        <PaperUnknownRequestBanner
          request={unknownRequest}
          busy={busy}
          authExpired={authExpired}
          readbackNotFound={readbackNotFound}
          onReadback={() => void handleReadbackRecovery()}
          onRetry={() => void handleRetryUnknownRequest()}
        />
      ) : null}

      {errorMsg ? (
        <div className="px-4 pt-2.5 shrink-0">
          <ErrorBanner message={errorMsg} />
        </div>
      ) : null}

      <div className="flex-1 flex min-h-0 overflow-hidden">
        <PaperRoster
          entries={sessionEntries}
          loaded={overview !== null}
          status={overviewStatus}
          activeSessionId={activeSession?.session_id ?? null}
          activeCount={activeCount}
          stoppedCount={stoppedCount}
          menu={rosterMenu}
          onSelect={setSelectedSessionId}
          onRetry={retryOverview}
        />

        {/* Selected session */}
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
                entry={activeEntry}
                controlsLocked={controlsLocked}
                resumeLocked={resumeLocked}
                canResume={canResume}
                feedGap={feedGap}
                checking={checking}
                stale={overviewQuery.isError}
                dataUpdatedAt={overviewQuery.dataUpdatedAt}
                onLifecycle={(action) => void handleLifecycle(action)}
                onRequestConfirm={setConfirm}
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
                          label={`단절 복구 완료: ${sample.disconnected_hm_kst} 끊김 (${sample.duration_ko} 소요) → REST 확정봉 보충 후 실시간 WS 재개`}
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

      {confirmCopy ? (
        <ConfirmDialog
          open
          title={confirmCopy.title}
          description={confirmCopy.description}
          count={confirmCopy.count}
          confirmLabel={confirmCopy.confirmLabel}
          irreversible={confirmCopy.irreversible}
          busy={busy}
          onConfirm={() => void runConfirmed()}
          onClose={() => setConfirm(null)}
        />
      ) : null}
    </section>
  );
}
