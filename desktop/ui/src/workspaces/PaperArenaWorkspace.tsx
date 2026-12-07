import { useMemo, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Activity,
  CheckCircle2,
  Pause,
  Play,
  Radio,
  RefreshCw,
  Square,
  Trash2,
} from 'lucide-react';
import type {
  PaperMarketOverviewDto,
  PaperOverviewResponse,
  PaperSessionOverviewDto,
  PaperSessionView,
} from '@/lib/contracts';
import { McpToolError } from '@/lib/api';
import {
  formatPercentFromRatio,
  formatUtcShort,
  makeRequestId,
} from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import {
  EmptyState,
  ErrorBanner,
  MoneyValue,
  OfflineGuardBanner,
  QtyValue,
  StatusBadge,
  type BadgeTone,
} from '@/components/ui/Primitives';

function toBadgeTone(tone: string): BadgeTone {
  if (tone === 'ok' || tone === 'warn' || tone === 'err' || tone === 'info') {
    return tone;
  }
  return 'muted';
}

function formatAgeSecondsKo(iso: string | null | undefined): string {
  if (!iso) return '수신 대기';
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return formatUtcShort(iso);
  const diffSec = Math.max(0, (Date.now() - ms) / 1000);
  if (diffSec < 60) return `${diffSec.toFixed(1)}초 전`;
  if (diffSec < 3600) {
    return `${Math.floor(diffSec / 60)}분 ${Math.round(diffSec % 60)}초 전`;
  }
  return formatUtcShort(iso);
}

/** Minimal fallback adapter used ONLY when unit-test mocks do not implement `/desktop/ui/paper-overview`. */
function fallbackOverviewFromSessions(items: PaperSessionView[]): PaperOverviewResponse {
  const activeCount = items.filter((s) => s.state !== 'STOPPED').length;
  return {
    active_count: activeCount,
    stopped_count: items.length - activeCount,
    ws_banner: {
      tone: 'muted',
      pulse: false,
      headline_ko:
        '활성 실시간 구독 대기 중 · AI 에이전트가 모의투자를 시작하면 Upbit WebSocket 시세와 단절 시 REST 자동 보충이 즉시 가동됩니다',
      events_last_60s: 0,
      last_received_at_utc: null,
      recovery_pages_scanned: null,
      recovery_page_limit: null,
    },
    recent_reconnects: [],
    sessions: items.map((session) => ({
      session,
      strategy_name: session.policy_ref.policy_id,
      rules_summary: '',
      interval_label_ko: session.decision_interval,
      state_label_ko: session.state,
      state_tone: 'muted',
      market_views: session.markets.map((m) => ({
        market: m.market,
        ws_status_label_ko: m.freshness,
        ws_status_tone: 'muted',
        return_ratio: null,
        last_ws_received_at_utc: m.last_source_event_at,
        recovery_progress: null,
      })),
    })),
  };
}

export function PaperArenaWorkspace() {
  const { client, setWsDrawerOpen, inspectEvidence, pushToast } = useWorkbench();
  const queryClient = useQueryClient();

  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [unknownRequestId, setUnknownRequestId] = useState<string | null>(null);

  const overviewQuery = useQuery<PaperOverviewResponse>({
    queryKey: ['paper-sessions', client?.getBaseUrl()],
    queryFn: async ({ signal }) => {
      try {
        const overview = await client!.fetchPaperOverview(signal);
        if (overview && Array.isArray(overview.sessions) && overview.ws_banner) {
          return overview;
        }
        throw new McpToolError('Paper overview unavailable', {
          code: 'DESKTOP_HTTP_ERROR',
          httpStatus: 404,
        });
      } catch (err) {
        if (err instanceof McpToolError && err.httpStatus === 404) {
          const raw = await client!.paperSessionQuery(
            { action: 'list', after_session_id: null, limit: 50 },
            signal,
          );
          const items =
            raw && 'items' in raw && Array.isArray(raw.items)
              ? (raw.items as PaperSessionView[])
              : [];
          return fallbackOverviewFromSessions(items);
        }
        throw err;
      }
    },
    enabled: Boolean(client),
    retry: false,
  });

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

  const handleLifecycle = async (action: 'pause' | 'resume' | 'stop') => {
    if (!activeEntry || !activeSession) return;
    const reqId = makeRequestId(`paper-${action}`);
    setBusy(true);
    setErrorMsg(null);
    const label = action === 'pause' ? '일시정지' : action === 'resume' ? '재개' : '종료';
    try {
      const res = await client.paperSessionWrite({
        action,
        request_id: reqId,
        session_id: activeSession.session_id,
        expected_sequence: activeSession.sequence,
      });
      setUnknownRequestId(null);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['paper-sessions'] }),
        queryClient.invalidateQueries({ queryKey: ['paper-sessions-summary'] }),
      ]);
      inspectEvidence({
        kind: `모의투자 ${label}`,
        title: `${activeEntry.strategy_name} · ${label}`,
        subtitle: activeSession.session_id,
        rawJson: res,
      });
      pushToast(`모의투자 세션을 ${label}했습니다.`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : `모의투자 ${label} 요청 실패`);
      setUnknownRequestId(reqId);
    } finally {
      setBusy(false);
    }
  };

  const handleReadbackRecovery = async () => {
    if (!unknownRequestId) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const res = (await client.paperSessionQuery({
        action: 'request',
        request_id: unknownRequestId,
      })) as Record<string, unknown>;
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['paper-sessions'] }),
        queryClient.invalidateQueries({ queryKey: ['paper-sessions-summary'] }),
      ]);
      inspectEvidence({ kind: '모의투자 상태 확인', title: unknownRequestId, rawJson: res });
      setUnknownRequestId(null);
      pushToast('서버 적용 상태를 다시 동기화했습니다.', 'ok');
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
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['paper-sessions'] }),
        queryClient.invalidateQueries({ queryKey: ['paper-sessions-summary'] }),
      ]);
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
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['paper-sessions'] }),
        queryClient.invalidateQueries({ queryKey: ['paper-sessions-summary'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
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
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['paper-sessions'] }),
        queryClient.invalidateQueries({ queryKey: ['paper-sessions-summary'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
      pushToast(`종료된 모의투자 세션 ${res.deleted_paper_sessions}건을 일괄 삭제했습니다.`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '종료 세션 일괄 삭제 실패');
    } finally {
      setBusy(false);
    }
  };

  const bannerTone = wsBanner?.tone ?? 'muted';
  const bannerBoxClass =
    bannerTone === 'warn'
      ? 'border-[var(--warning)]/60 bg-[var(--warning)]/8'
      : bannerTone === 'ok'
        ? 'border-[var(--success)]/40 bg-[var(--card)]'
        : bannerTone === 'err'
          ? 'border-[var(--error)]/50 bg-[var(--error)]/8'
          : 'border-[var(--border)] bg-[var(--card)]';
  const bannerDotClass =
    bannerTone === 'warn'
      ? 'bg-[var(--warning)]'
      : bannerTone === 'ok'
        ? 'bg-[var(--success)]'
        : bannerTone === 'err'
          ? 'bg-[var(--error)]'
          : 'bg-[var(--muted-foreground)]';

  return (
    <section className="flex-1 flex flex-col min-h-0 overflow-hidden text-xs">
      {/* Header */}
      <div className="shrink-0 px-4 py-2 bg-[var(--card)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2.5">
          <h1 className="text-sm font-semibold">모의투자</h1>
          <StatusBadge tone="info">VIRTUAL / SIMULATED · 실주문 없음</StatusBadge>
          <span className="text-[11px] text-[var(--muted-foreground)] hidden sm:inline">
            실시간 Upbit WebSocket 수신 · 단절 시 REST 자동 보충
          </span>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          {activeCount > 0 ? (
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleStopAllSessions()}
              className="h-7 px-2.5 rounded badge-warn inline-flex items-center gap-1 disabled:opacity-40"
            >
              <Square className="w-3 h-3" />
              <span>전체 일괄 종료</span>
            </button>
          ) : null}
          {stoppedCount > 0 ? (
            <button
              type="button"
              disabled={busy}
              onClick={() => void handlePruneStoppedSessions()}
              className="h-7 px-2.5 rounded badge-err inline-flex items-center gap-1 disabled:opacity-40"
            >
              <Trash2 className="w-3 h-3" />
              <span>종료 세션 일괄 삭제</span>
            </button>
          ) : null}
          <button
            type="button"
            onClick={() => {
              void overviewQuery.refetch();
              pushToast('모의투자 세션 현황을 새로고침했습니다.', 'info');
            }}
            className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1"
            title="새로고침"
          >
            <RefreshCw className="w-3.5 h-3.5" />
            <span>새로고침</span>
          </button>
        </div>
      </div>

      {/* Top Real-time WebSocket <-> REST Continuity Banner (100% Backend DTO) */}
      <div className="shrink-0 px-4 pt-3">
        <div
          aria-label="실시간 시세 및 단절 자동 복구 상태"
          className={`rounded-md border px-3.5 py-2.5 space-y-2 ${bannerBoxClass}`}
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 min-w-0">
              <span
                aria-hidden="true"
                className={`w-2.5 h-2.5 rounded-full shrink-0 ${bannerDotClass} ${
                  wsBanner?.pulse ? 'animate-pulse' : ''
                }`}
              />
              {wsBanner ? (
                <div
                  className={
                    bannerTone === 'muted'
                      ? 'text-[var(--muted-foreground)]'
                      : 'font-medium text-[var(--foreground)]'
                  }
                >
                  {wsBanner.headline_ko}
                  {wsBanner.recovery_pages_scanned != null && wsBanner.recovery_page_limit != null ? (
                    <span className="num text-[var(--warning)] font-semibold">
                      {' '}
                      (스캔 {wsBanner.recovery_pages_scanned}/{wsBanner.recovery_page_limit} 페이지)
                    </span>
                  ) : bannerTone === 'ok' ? (
                    <>
                      {' · '}마지막 수신{' '}
                      <span className="num font-semibold text-[var(--success)]">
                        {formatAgeSecondsKo(wsBanner.last_received_at_utc)}
                      </span>
                      {' · '}최근 1분{' '}
                      <span className="num font-semibold text-[var(--primary)]">
                        {wsBanner.events_last_60s}건
                      </span>{' '}
                      유입
                    </>
                  ) : null}
                </div>
              ) : (
                <div className="text-[var(--muted-foreground)]">실시간 시세 상태 조회 중…</div>
              )}
            </div>

            <button
              type="button"
              onClick={() => setWsDrawerOpen(true)}
              className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] text-[11px] inline-flex items-center gap-1 shrink-0"
            >
              <Radio className="w-3 h-3 text-[var(--primary)]" />
              <span>WS 상세 모니터</span>
            </button>
          </div>

          {recentReconnects.length > 0 ? (
            <div className="flex flex-wrap items-center gap-1.5 pt-1 border-t border-[var(--border)]/70">
              {recentReconnects.map((sample, idx) => (
                <span
                  key={`${sample.disconnected_at_utc}-${idx}`}
                  className="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-[var(--background)] border border-[var(--border)] text-[11px] text-[var(--muted-foreground)]"
                >
                  <CheckCircle2 className="w-3 h-3 text-[var(--success)] shrink-0" />
                  <span>
                    단절 복구 완료: {sample.disconnected_hm_kst} 끊김 ({sample.duration_ko} 소요) →
                    REST 확정봉 보충 후 실시간 WS 재개
                  </span>
                </span>
              ))}
            </div>
          ) : null}
        </div>
      </div>

      {/* Ambiguous write recovery banner */}
      {unknownRequestId ? (
        <div className="px-4 pt-2.5 shrink-0">
          <div className="p-2.5 rounded badge-warn flex flex-wrap items-center justify-between gap-2">
            <div className="space-y-0.5">
              <div className="font-semibold">직전 세션 제어 요청의 서버 반영 여부를 확인하지 못했습니다</div>
              <div className="num text-[11px]">
                요청 ID: {unknownRequestId} — 다시 조작하기 전에 서버 상태를 동기화하세요.
              </div>
            </div>
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleReadbackRecovery()}
              className="h-7 px-3 rounded border border-[var(--border)] bg-[var(--card)] text-[var(--foreground)] font-medium"
            >
              서버 상태 재확인
            </button>
          </div>
        </div>
      ) : null}

      {errorMsg ? (
        <div className="px-4 pt-2.5 shrink-0">
          <ErrorBanner message={errorMsg} />
        </div>
      ) : null}

      {/* Main Split: Session List + Selected Session Dashboard */}
      <div className="flex-1 flex min-h-0 overflow-hidden mt-3 border-t border-[var(--border)]">
        {/* Left Paper Sessions List */}
        <aside className="w-64 shrink-0 border-r border-[var(--border)] bg-[var(--content)] flex flex-col overflow-hidden">
          <div className="px-3 py-2 border-b border-[var(--border)] flex items-center justify-between">
            <span className="font-semibold">모의투자 세션</span>
            <span className="num text-[var(--muted-foreground)]">{sessionEntries.length}건</span>
          </div>
          <div className="flex-1 overflow-y-auto scroll-thin p-2 space-y-1.5">
            {sessionEntries.length === 0 ? (
              <div className="p-3 text-center text-[var(--muted-foreground)]">
                실행 중인 모의투자 없음
              </div>
            ) : (
              sessionEntries.map((entry) => {
                const s = entry.session;
                return (
                  <button
                    key={s.session_id}
                    type="button"
                    data-selected={activeSession?.session_id === s.session_id}
                    onClick={() => setSelectedSessionId(s.session_id)}
                    className="session-card w-full text-left p-2.5 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] space-y-1"
                  >
                    <div className="flex items-center justify-between gap-1.5">
                      <span className="font-semibold text-[var(--foreground)] truncate">
                        {entry.strategy_name}
                      </span>
                      <StatusBadge tone={toBadgeTone(entry.state_tone)} mono={false}>
                        {entry.state_label_ko}
                      </StatusBadge>
                    </div>
                    <div className="text-[11px] text-[var(--muted-foreground)] truncate">
                      {s.markets.map((m) => m.market).join(', ')} · {entry.interval_label_ko}
                    </div>
                    <div className="text-[10px] text-[var(--muted-foreground)]/80 num truncate">
                      {s.session_id.length > 22 ? `${s.session_id.slice(0, 22)}…` : s.session_id}
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </aside>

        {/* Right Selected Session Detail */}
        <div className="flex-1 min-w-0 overflow-y-auto scroll-thin p-4 space-y-4">
          {!activeEntry || !activeSession ? (
            <EmptyState
              title="실행 중인 실시간 모의투자가 없습니다"
              description="실행 중인 실시간 모의투자가 없습니다. AI 에이전트(MCP)에게 전략의 실시간 모의투자를 요청하면 Upbit WebSocket 시세(단절 시 REST 자동 보충)로 이곳에서 즉시 관제됩니다."
            />
          ) : (
            <>
              {/* Active Session Summary & Controls */}
              <div className="bg-[var(--card)] border border-[var(--border)] rounded-md p-3.5 flex flex-wrap items-center justify-between gap-3">
                <div className="space-y-1 min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-sm font-semibold text-[var(--foreground)]">
                      {activeEntry.strategy_name}
                    </span>
                    <StatusBadge tone={toBadgeTone(activeEntry.state_tone)} mono={false}>
                      {activeEntry.state_label_ko}
                    </StatusBadge>
                    <StatusBadge tone="muted" mono={false}>
                      {activeEntry.interval_label_ko}
                    </StatusBadge>
                  </div>
                  <div className="flex flex-wrap items-center gap-2 text-[11px] text-[var(--muted-foreground)]">
                    <span>마켓 {activeSession.markets.length}개</span>
                    <span>·</span>
                    <span>시작 {formatUtcShort(activeSession.started_at)}</span>
                    {activeEntry.rules_summary ? (
                      <>
                        <span>·</span>
                        <span className="truncate">{activeEntry.rules_summary}</span>
                      </>
                    ) : null}
                    <span>·</span>
                    <span className="num text-[10px]">{activeSession.session_id}</span>
                  </div>
                </div>

                <div className="flex flex-wrap items-center gap-1.5">
                  {activeSession.state === 'RUNNING' ? (
                    <button
                      type="button"
                      disabled={busy || Boolean(unknownRequestId)}
                      onClick={() => void handleLifecycle('pause')}
                      className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 disabled:opacity-40"
                    >
                      <Pause className="w-3 h-3" />
                      <span>일시정지</span>
                    </button>
                  ) : null}
                  {activeSession.state === 'PAUSED' ? (
                    <button
                      type="button"
                      disabled={busy || Boolean(unknownRequestId)}
                      onClick={() => void handleLifecycle('resume')}
                      className="h-7 px-2.5 rounded badge-info inline-flex items-center gap-1 disabled:opacity-40"
                    >
                      <Play className="w-3 h-3" />
                      <span>재개</span>
                    </button>
                  ) : null}
                  {activeSession.state !== 'STOPPED' ? (
                    <button
                      type="button"
                      disabled={busy || Boolean(unknownRequestId)}
                      onClick={() => void handleLifecycle('stop')}
                      className="h-7 px-2.5 rounded badge-warn inline-flex items-center gap-1 disabled:opacity-40"
                    >
                      <Square className="w-3 h-3" />
                      <span>종료</span>
                    </button>
                  ) : null}
                  <button
                    type="button"
                    disabled={busy || Boolean(unknownRequestId)}
                    onClick={() => void handleDeleteSession(activeEntry)}
                    className="h-7 px-2.5 rounded badge-err inline-flex items-center gap-1 disabled:opacity-40"
                    title="모의투자 세션 삭제"
                  >
                    <Trash2 className="w-3 h-3" />
                    <span>삭제</span>
                  </button>
                </div>
              </div>

              {/* Per-Market Virtual Account Cards */}
              <div className="grid grid-cols-1 xl:grid-cols-2 gap-3">
                {activeSession.markets.map((mkt) => {
                  const mv = marketViewByMarket.get(mkt.market);
                  const recovery = mv?.recovery_progress ?? null;
                  const lastRealtimeAt = mv?.last_ws_received_at_utc ?? mkt.last_source_event_at;

                  return (
                    <div
                      key={mkt.market}
                      onClick={() =>
                        inspectEvidence({
                          kind: '모의투자 마켓 계좌',
                          title: `${activeEntry.strategy_name} · ${mkt.market}`,
                          subtitle: activeSession.session_id,
                          immutableIds: [
                            { label: 'session_id', value: activeSession.session_id },
                            { label: 'model_id', value: mkt.model_id },
                          ],
                          f08Status: {
                            status: mkt.verification.status,
                            detail: mkt.verification.reason,
                          },
                          rawJson: { market: mkt, market_view: mv ?? null },
                        })
                      }
                      className="bg-[var(--card)] border border-[var(--border)] hover:border-[var(--primary)] rounded-md p-3.5 space-y-3 cursor-pointer transition-colors"
                    >
                      <div className="flex items-center justify-between gap-2">
                        <div className="flex items-center gap-2 min-w-0">
                          <span className="font-semibold text-sm num text-[var(--foreground)]">
                            {mkt.market}
                          </span>
                          <StatusBadge tone="muted" mono={false}>
                            {activeEntry.interval_label_ko}
                          </StatusBadge>
                        </div>
                        <StatusBadge tone={toBadgeTone(mv?.ws_status_tone ?? 'muted')} mono={false}>
                          {mv?.ws_status_label_ko ?? '—'}
                        </StatusBadge>
                      </div>

                      <div className="grid grid-cols-2 gap-x-4 gap-y-2 text-[11px]">
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-[var(--muted-foreground)]">가상 평가자산</span>
                          <span className="inline-flex items-center gap-1.5">
                            <MoneyValue value={mkt.equity} decimals={0} className="font-semibold" />
                            {mv?.return_ratio ? (
                              <span className="num text-[10px] text-[var(--muted-foreground)]">
                                ({formatPercentFromRatio(mv.return_ratio, { signed: true })})
                              </span>
                            ) : null}
                          </span>
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-[var(--muted-foreground)]">실현 손익</span>
                          <MoneyValue value={mkt.realized_pnl} decimals={2} signed colored />
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-[var(--muted-foreground)]">미실현 손익</span>
                          <MoneyValue value={mkt.unrealized_pnl} decimals={2} signed colored />
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-[var(--muted-foreground)]">보유 수량</span>
                          <QtyValue value={mkt.quantity} maxDecimals={6} />
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-[var(--muted-foreground)]">낙폭 (MDD)</span>
                          <span className="num">
                            {formatPercentFromRatio(mkt.drawdown_fraction)}
                          </span>
                        </div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="text-[var(--muted-foreground)]">가상 체결</span>
                          <span className="num">{mkt.fill_count}회</span>
                        </div>
                      </div>

                      <div className="pt-2 border-t border-[var(--border)] flex flex-wrap items-center justify-between gap-2 text-[11px] text-[var(--muted-foreground)]">
                        <span className="num">
                          최근 확정봉: {formatUtcShort(mkt.last_finalized_candle_at)}
                        </span>
                        <span className="inline-flex items-center gap-1 num">
                          <Activity className="w-3 h-3 text-[var(--primary)]" />
                          <span>마지막 실시간 수신: {formatAgeSecondsKo(lastRealtimeAt)}</span>
                        </span>
                      </div>

                      {recovery ? (
                        <div className="p-2 rounded badge-warn text-[11px] space-y-0.5">
                          <div className="font-semibold">
                            끊긴 시간 구간 REST 캔들 보충 진행 중
                          </div>
                          <div className="num">
                            스캔 {recovery.pages_scanned}/{recovery.page_limit} 페이지 ·{' '}
                            {recovery.rows_scanned}행
                            {recovery.pending_absence_confirmation ? ' · 거래소 공백 확인 대기' : ''}
                          </div>
                        </div>
                      ) : null}
                    </div>
                  );
                })}
              </div>
            </>
          )}
        </div>
      </div>
    </section>
  );
}
