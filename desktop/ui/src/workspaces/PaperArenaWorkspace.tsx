import { Fragment, useMemo, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Pause, Play, Radio, RefreshCw, Square } from 'lucide-react';
import type {
  PaperMarketOverviewDto,
  PaperOverviewResponse,
  PaperSessionOverviewDto,
  PaperSessionView,
} from '@/lib/contracts';
import { McpToolError } from '@/lib/api';
import { formatClock, formatPercentFromRatio, makeRequestId } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import {
  ErrorBanner,
  dialogReturnFocus,
  MoneyValue,
  OfflineGuardBanner,
  QtyValue,
  StatusBadge,
  type BadgeTone,
} from '@/components/ui/Primitives';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { DirectionValue } from '@/components/ui/DirectionValue';
import { EvidenceLine } from '@/components/ui/EvidenceLine';
import { OverflowMenu, type OverflowMenuItem } from '@/components/ui/OverflowMenu';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { RelativeTime } from '@/components/ui/RelativeTime';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

function toBadgeTone(tone: string): BadgeTone {
  if (tone === 'ok' || tone === 'warn' || tone === 'err' || tone === 'info') {
    return tone;
  }
  return 'muted';
}

function formatAgeSecondsKo(iso: string | null | undefined): string {
  if (!iso) return '수신 대기';
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return formatClock(iso);
  const diffSec = Math.max(0, (Date.now() - ms) / 1000);
  if (diffSec < 60) return `${diffSec.toFixed(1)}초 전`;
  if (diffSec < 3600) {
    return `${Math.floor(diffSec / 60)}분 ${Math.round(diffSec % 60)}초 전`;
  }
  return formatClock(iso);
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
  // Tier T2: each destructive action names what it will do and to how many before it runs.
  const [confirm, setConfirm] = useState<
    { kind: 'stop-all' }
    | { kind: 'prune-stopped' }
    | { kind: 'delete'; entry: PaperSessionOverviewDto }
    | { kind: 'stop-one'; entry: PaperSessionOverviewDto }
    | null
  >(null);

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

  const overviewStatus = deriveQueryStatus({
    isPending: overviewQuery.isPending,
    isError: overviewQuery.isError,
    hasData: overview !== null,
    isEmpty: overview !== null && sessionEntries.length === 0,
  });
  const retryOverview = () => void overviewQuery.refetch();

  const closeConfirm = () => setConfirm(null);
  const rosterMenuTrigger = () => document.querySelector<HTMLElement>('button[aria-label="세션 목록 정리"]');
  const runConfirmed = async () => {
    const pending = confirm;
    if (!pending) return;
    if (pending.kind === 'stop-all') await handleStopAllSessions();
    else if (pending.kind === 'prune-stopped') await handlePruneStoppedSessions();
    else if (pending.kind === 'stop-one') await handleLifecycle('stop');
    else await handleDeleteSession(pending.entry);
    setConfirm(null);
  };

  // One feed line, read from the same banner projection as before. It never says "조회 중"
  // once the read has failed.
  const feed = (() => {
    if (overviewStatus === 'error' && !wsBanner) {
      return { glyph: 'unknown' as const, text: '시세 연결 상태를 확인하지 못했습니다', tone: 'text-[var(--muted-foreground)]' };
    }
    if (!wsBanner) {
      return { glyph: 'progress' as const, text: '시세 연결 상태 조회 중', tone: 'text-[var(--muted-foreground)]' };
    }
    // The overview read failed after an earlier success: the banner is the last known value, so it
    // is labelled as such with its age and never keeps the green "수신 중" glyph.
    if (overviewQuery.isError) {
      return {
        glyph: 'stale' as const,
        text: (
          <>
            마지막 값 ({<RelativeTime atMs={overviewQuery.dataUpdatedAt || null} />}) · {wsBanner.headline_ko} · 새로
            불러오지 못했습니다
          </>
        ),
        tone: 'text-[var(--foreground)]',
      };
    }
    const glyph =
      wsBanner.tone === 'ok' ? 'ok' : wsBanner.tone === 'warn' ? 'stale' : wsBanner.tone === 'err' ? 'error' : 'off';
    return { glyph: glyph as 'ok' | 'stale' | 'error' | 'off', text: wsBanner.headline_ko, tone: 'text-[var(--foreground)]' };
  })();

  const confirmCopy = (() => {
    if (!confirm) return null;
    if (confirm.kind === 'stop-all') {
      return {
        title: '진행 중인 모의투자 세션을 모두 종료',
        description: '종료한 모의투자 세션은 다시 시작할 수 없습니다. 기록은 남습니다.',
        count: activeCount,
        confirmLabel: `세션 ${activeCount}건 종료`,
        irreversible: '종료한 세션은 재개할 수 없습니다.',
      };
    }
    if (confirm.kind === 'prune-stopped') {
      return {
        title: '종료된 모의투자 세션을 모두 삭제',
        description: '종료된 모의투자 세션과 그 기록을 이 기기에서 지웁니다. 실주문과 실계좌에는 영향이 없습니다.',
        count: stoppedCount,
        confirmLabel: `세션 ${stoppedCount}건 삭제`,
        irreversible: '삭제한 세션과 기록은 되돌릴 수 없습니다.',
      };
    }
    if (confirm.kind === 'stop-one') {
      return {
        title: '모의투자 세션 종료',
        description: `${confirm.entry.strategy_name} · ${confirm.entry.session.session_id}`,
        count: 1,
        confirmLabel: '세션 1건 종료',
        irreversible: '종료한 모의투자 세션은 다시 시작할 수 없습니다. 기록은 남습니다.',
      };
    }
    return {
      title: '모의투자 세션 삭제',
      description: `${confirm.entry.strategy_name} · ${confirm.entry.session.session_id}`,
      count: 1,
      confirmLabel: '세션 1건 삭제',
      irreversible: '삭제한 세션과 기록은 되돌릴 수 없습니다.',
    };
  })();

  const rosterMenu: OverflowMenuItem[] = [
    {
      label: `진행 중 세션 전체 종료 (${activeCount}건)`,
      onSelect: () => setConfirm({ kind: 'stop-all' }),
      disabled: busy || activeCount === 0,
    },
    {
      label: `종료된 세션 전체 삭제 (${stoppedCount}건)`,
      onSelect: () => setConfirm({ kind: 'prune-stopped' }),
      disabled: busy || stoppedCount === 0,
      danger: true,
    },
  ];

  const controlsLocked = busy || Boolean(unknownRequestId);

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

      {/* The single feed line. */}
      <div
        aria-label="실시간 시세 및 단절 자동 복구 상태"
        data-testid="paper-feed-line"
        className="shrink-0 px-4 py-1.5 border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-x-3 gap-y-1"
      >
        <p className={`min-w-0 text-body ${feed.tone}`}>
          <StatusGlyph kind={feed.glyph} label={feed.text} className="items-start [&>span:last-child]:whitespace-normal" />
          {wsBanner && wsBanner.recovery_pages_scanned != null && wsBanner.recovery_page_limit != null ? (
            <span className="num text-[var(--warn)] font-semibold">
              {' '}
              (스캔 {wsBanner.recovery_pages_scanned}/{wsBanner.recovery_page_limit} 페이지)
            </span>
          ) : wsBanner && wsBanner.tone === 'ok' && !overviewQuery.isError ? (
            <span className="text-[var(--muted-foreground)]">
              {' · '}마지막 수신 <span className="num">{formatAgeSecondsKo(wsBanner.last_received_at_utc)}</span>
              {' · '}최근 1분 <span className="num">{wsBanner.events_last_60s}건</span> 유입
            </span>
          ) : null}
        </p>
        <button
          type="button"
          onClick={() => setWsDrawerOpen(true)}
          className="h-6 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] text-caption inline-flex items-center gap-1 shrink-0"
        >
          <Radio className="w-3 h-3 text-[var(--primary)]" />
          <span>연결 상태 보기</span>
        </button>
      </div>

      {/* Ambiguous write recovery */}
      {unknownRequestId ? (
        <div className="px-4 pt-2.5 shrink-0">
          <div className="p-2.5 rounded badge-warn flex flex-wrap items-center justify-between gap-2">
            <div className="space-y-0.5">
              <div className="font-semibold">직전 세션 제어 요청의 서버 반영 여부를 확인하지 못했습니다</div>
              <div className="num text-caption">
                요청 ID: {unknownRequestId} — 다시 조작하기 전에 서버 상태를 동기화하세요.
              </div>
            </div>
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleReadbackRecovery()}
              className="h-7 px-3 rounded border border-[var(--border-strong)] bg-[var(--card)] text-[var(--foreground)] font-medium"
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

      <div className="flex-1 flex min-h-0 overflow-hidden">
        {/* Roster */}
        <aside className="w-64 shrink-0 border-r border-[var(--border)] bg-[var(--content)] flex flex-col overflow-hidden">
          <div className="h-9 px-3 border-b border-[var(--border)] flex items-center justify-between">
            <span className="font-semibold">모의투자 세션</span>
            <span className="num text-[var(--muted-foreground)]">
              {overview ? `${sessionEntries.length}건` : '—'}
            </span>
          </div>
          <div className="flex-1 overflow-y-auto scroll-thin p-2 space-y-1.5">
            {sessionEntries.length === 0 ? (
              <QueryState
                status={overviewStatus === 'ready' ? 'empty' : overviewStatus}
                subject="세션 목록"
                onRetry={retryOverview}
                skeletonRows={2}
                empty={{ title: '모의투자 세션 없음', description: '실행 중이거나 종료된 모의투자가 없습니다.' }}
              />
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
                      <span className="font-semibold text-[var(--foreground)] truncate">{entry.strategy_name}</span>
                      <StatusBadge tone={toBadgeTone(entry.state_tone)} mono={false}>
                        {entry.state_label_ko}
                      </StatusBadge>
                    </div>
                    <div className="text-caption text-[var(--meta)] truncate">
                      {s.markets.map((m) => m.market).join(', ')} · {entry.interval_label_ko}
                    </div>
                    <div className="text-caption text-[var(--meta)] num truncate">
                      {s.session_id.length > 22 ? `${s.session_id.slice(0, 22)}…` : s.session_id}
                    </div>
                  </button>
                );
              })
            )}
          </div>
          {overview ? (
            <div className="shrink-0 h-10 px-2 border-t border-[var(--border)] flex items-center justify-between gap-2">
              <span className="text-caption text-[var(--meta)] num">
                진행 중 {activeCount} · 종료 {stoppedCount}
              </span>
              <OverflowMenu label="세션 목록 정리" items={rosterMenu} placement="up" />
            </div>
          ) : null}
        </aside>

        {/* Selected session */}
        <div className="flex-1 min-w-0 overflow-y-auto scroll-thin p-4 space-y-3">
          {!activeEntry || !activeSession ? (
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
              {/* Session summary and controls */}
              <div className="bg-[var(--card)] border border-[var(--border)] rounded-md px-3.5 py-3 space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <div className="flex flex-wrap items-center gap-2 min-w-0">
                    <span className="text-section font-semibold text-[var(--foreground)]">{activeEntry.strategy_name}</span>
                    <StatusBadge tone={toBadgeTone(activeEntry.state_tone)} mono={false}>
                      {activeEntry.state_label_ko}
                    </StatusBadge>
                    <StatusBadge tone="muted" mono={false}>
                      {activeEntry.interval_label_ko}
                    </StatusBadge>
                  </div>

                  <div className="flex flex-wrap items-center gap-1.5">
                    {activeSession.state === 'RUNNING' ? (
                      <button
                        type="button"
                        disabled={controlsLocked}
                        onClick={() => void handleLifecycle('pause')}
                        className="h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 disabled:opacity-40"
                      >
                        <Pause className="w-3 h-3" />
                        <span>일시정지</span>
                      </button>
                    ) : null}
                    {activeSession.state === 'PAUSED' ? (
                      <button
                        type="button"
                        disabled={controlsLocked}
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
                        disabled={controlsLocked}
                        onClick={(event) => {
                          // Stopping is final for a paper session: it goes through the T2 dialog, and focus
                          // returns to this button (or the roster menu once the session is stopped).
                          dialogReturnFocus.target = event.currentTarget;
                          dialogReturnFocus.fallback = rosterMenuTrigger;
                          setConfirm({ kind: 'stop-one', entry: activeEntry });
                        }}
                        className="h-7 px-2.5 rounded badge-warn inline-flex items-center gap-1 disabled:opacity-40"
                      >
                        <Square className="w-3 h-3" />
                        <span>종료</span>
                      </button>
                    ) : null}
                    <OverflowMenu
                      returnFocusFallback={rosterMenuTrigger}
                      label="세션 관리"
                      items={[
                        {
                          label: '세션 삭제…',
                          onSelect: () => setConfirm({ kind: 'delete', entry: activeEntry }),
                          disabled: controlsLocked,
                          danger: true,
                        },
                      ]}
                    />
                  </div>
                </div>
                <EvidenceLine
                  fields={[
                    { label: '세션', value: activeSession.session_id, mono: true },
                    {
                      label: '정책',
                      value: `${activeSession.policy_ref.policy_id}@${activeSession.policy_ref.revision_id}`,
                      mono: true,
                    },
                    { label: '시작', at: activeSession.started_at },
                    { label: '마지막 판단', at: activeSession.last_evaluated_at },
                  ]}
                  receivedAt={overviewQuery.dataUpdatedAt > 0 ? new Date(overviewQuery.dataUpdatedAt).toISOString() : null}
                  stale={overviewQuery.isError}
                />
                {activeEntry.rules_summary ? (
                  <p className="text-caption text-[var(--muted-foreground)]" title={activeEntry.rules_summary}>
                    규칙 · {activeEntry.rules_summary}
                  </p>
                ) : null}
              </div>

              {/* Virtual account per market: one row each, so figures line up. */}
              <section aria-label="마켓별 가상 계좌" className="rounded-md border border-[var(--border)] bg-[var(--card)] overflow-x-auto scroll-thin">
                <table className="w-full border-collapse text-left text-body">
                  <thead className="text-caption text-[var(--meta)] whitespace-nowrap">
                    <tr className="h-8 border-b border-[var(--border)]">
                      <th className="px-3 font-medium">마켓</th>
                      <th className="px-2 font-medium text-right">가상 평가자산</th>
                      <th className="px-2 font-medium text-right">실현 손익</th>
                      <th className="px-2 font-medium text-right">미실현 손익</th>
                      <th className="px-2 font-medium text-right">보유 수량</th>
                      <th className="px-2 font-medium text-right">낙폭</th>
                      <th className="px-2 font-medium text-right">가상 체결</th>
                      <th className="px-3 font-medium">확정봉 · 수신 (KST)</th>
                    </tr>
                  </thead>
                  <tbody>
                    {activeSession.markets.map((mkt) => {
                      const mv = marketViewByMarket.get(mkt.market);
                      const recovery = mv?.recovery_progress ?? null;
                      const lastRealtimeAt = mv?.last_ws_received_at_utc ?? mkt.last_source_event_at;
                      const inspect = () =>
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
                        });
                      return (
                        <Fragment key={mkt.market}>
                          <tr className="h-14 border-b border-[var(--border)] align-middle">
                            <td className="px-3 whitespace-nowrap">
                              <button type="button" onClick={inspect} title="근거 보기" className="num font-semibold hover:underline">
                                {mkt.market}
                              </button>
                              <div className="mt-0.5">
                                <StatusBadge tone={toBadgeTone(mv?.ws_status_tone ?? 'muted')} mono={false}>
                                  {mv?.ws_status_label_ko ?? '—'}
                                </StatusBadge>
                              </div>
                            </td>
                            <td className="px-2 text-right whitespace-nowrap">
                              <MoneyValue value={mkt.equity} decimals={0} className="font-semibold" />
                              <div>
                                {mv?.return_ratio ? <DirectionValue ratio={mv.return_ratio} className="text-caption" /> : null}
                              </div>
                            </td>
                            <td className="px-2 text-right whitespace-nowrap">
                              <MoneyValue value={mkt.realized_pnl} decimals={2} signed colored />
                            </td>
                            <td className="px-2 text-right whitespace-nowrap">
                              <MoneyValue value={mkt.unrealized_pnl} decimals={2} signed colored />
                            </td>
                            <td className="px-2 text-right whitespace-nowrap">
                              <QtyValue value={mkt.quantity} maxDecimals={6} />
                            </td>
                            <td className="px-2 text-right whitespace-nowrap num">
                              {formatPercentFromRatio(mkt.drawdown_fraction)}
                            </td>
                            <td className="px-2 text-right whitespace-nowrap num">{mkt.fill_count}회</td>
                            <td className="px-3 whitespace-nowrap num">
                              <div>{formatClock(mkt.last_finalized_candle_at)}</div>
                              <div className="text-caption text-[var(--muted-foreground)]">{formatAgeSecondsKo(lastRealtimeAt)}</div>
                            </td>
                          </tr>
                          {recovery ? (
                            <tr className="border-b border-[var(--border)]">
                              <td colSpan={8} className="px-3 py-1.5 bg-[var(--warn-tint)] shadow-[inset_3px_0_0_0_var(--warn)]">
                                <StatusGlyph kind="stale" label="끊긴 시간 구간 REST 캔들 보충 진행 중" className="font-semibold" />
                                <span className="num text-caption text-[var(--muted-foreground)]">
                                  {' · '}스캔 {recovery.pages_scanned}/{recovery.page_limit} 페이지 · {recovery.rows_scanned}행
                                  {recovery.pending_absence_confirmation ? ' · 거래소 공백 확인 대기' : ''}
                                </span>
                              </td>
                            </tr>
                          ) : null}
                        </Fragment>
                      );
                    })}
                  </tbody>
                </table>
              </section>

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
          onClose={closeConfirm}
        />
      ) : null}
    </section>
  );
}
