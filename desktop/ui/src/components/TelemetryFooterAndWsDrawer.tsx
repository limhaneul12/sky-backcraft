import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { ChevronDown, ChevronUp, RefreshCw, Wifi } from 'lucide-react';
import type { RealtimeConnectionState, RealtimeFeedStatus } from '@/lib/contracts';
import { formatBytes, formatUtcShort, ratioPercent } from '@/lib/decimal';
import {
  deriveThroughputSeriesFromStatus,
  isRealtimeChannelDisconnected,
  useWorkbench,
  type StreamHealth,
} from '@/state/workbench';
import { StatusBadge, type BadgeTone } from './ui/Primitives';
import { RelativeTime } from './ui/RelativeTime';
import { StatusGlyph, type StatusGlyphKind } from './ui/StatusGlyph';
import { useControlSnapshot } from './GlobalAuthorityBanner';

const STREAM_STATE: Record<StreamHealth, { glyph: StatusGlyphKind; label: string }> = {
  OPEN: { glyph: 'ok', label: '스트림 수신 중' },
  STALE_STREAM: { glyph: 'warn', label: '스트림 지연' },
  RECONNECTING: { glyph: 'error', label: '스트림 재연결 중' },
  CONNECTING: { glyph: 'unknown', label: '스트림 접속 중' },
  DISCONNECTED: { glyph: 'off', label: '스트림 대기' },
  AUTH_EXPIRED: { glyph: 'error', label: '스트림 인증 만료' },
};

function accountState(state: RealtimeConnectionState | undefined): { glyph: StatusGlyphKind; label: string } {
  if (state === 'READY') return { glyph: 'ok', label: '계좌 실시간 연결됨' };
  if (isRealtimeChannelDisconnected(state)) {
    return { glyph: 'warn', label: '계좌 실시간 끊김 · 주문 반영 지연 가능' };
  }
  if (state === 'CONNECTING') return { glyph: 'unknown', label: '계좌 실시간 접속 중' };
  return { glyph: 'off', label: '계좌 실시간 대기' };
}

function feedStateTone(state: RealtimeConnectionState | undefined): BadgeTone {
  switch (state) {
    case 'READY':
      return 'ok';
    case 'CONNECTING':
    case 'RECOVERING':
    case 'STALE':
      return 'warn';
    case 'ERROR':
      return 'err';
    default:
      return 'muted';
  }
}

function formatDurationMs(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return '—';
  if (ms >= 1000) return `${(ms / 1000).toFixed(2)} s`;
  return `${ms} ms`;
}

function formatAgeFromUtc(iso: string | null | undefined): { text: string; fresh: boolean } {
  if (!iso) return { text: '수신 전', fresh: false };
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return { text: formatUtcShort(iso), fresh: false };
  const diffSec = Math.max(0, (Date.now() - ms) / 1000);
  if (diffSec < 15) return { text: `${diffSec.toFixed(1)}초 전 (실시간 수신 중)`, fresh: true };
  if (diffSec < 60) return { text: `${Math.round(diffSec)}초 전`, fresh: true };
  if (diffSec < 3600) return { text: `${Math.floor(diffSec / 60)}분 ${Math.round(diffSec % 60)}초 전`, fresh: false };
  return { text: formatUtcShort(iso), fresh: false };
}

function stateKoreanLabel(state: RealtimeConnectionState | undefined): string {
  switch (state) {
    case 'READY':
      return '정상 연결 (READY)';
    case 'IDLE':
      return '대기 중 (활성 구독 없음)';
    case 'CONNECTING':
      return '접속 중 (CONNECTING)';
    case 'RECOVERING':
      return '과거 봉 대조·복구 중 (RECOVERING)';
    case 'STALE':
      return '수신 지연 (STALE)';
    case 'ERROR':
      return '오류 (ERROR)';
    default:
      return state ?? '미확인';
  }
}

function FeedKpiCard({
  title,
  feed,
}: {
  title: string;
  feed: RealtimeFeedStatus | null | undefined;
}) {
  const state = feed?.state ?? 'UNAVAILABLE';
  return (
    <div className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] space-y-1.5">
      <div className="flex items-center justify-between gap-2">
        <span className="font-semibold text-[var(--foreground)] truncate">{title}</span>
        <StatusBadge tone={feedStateTone(state)}>{state}</StatusBadge>
      </div>
      <div className="grid grid-cols-2 gap-x-3 gap-y-1 text-[11px]">
        <div className="flex justify-between">
          <span className="text-[var(--muted-foreground)]">누적 이벤트</span>
          <span className="num font-semibold">
            {feed?.received_event_count !== undefined
              ? feed.received_event_count.toLocaleString()
              : '—'}
          </span>
        </div>
        <div className="flex justify-between">
          <span className="text-[var(--muted-foreground)]">최근 60초</span>
          <span className="num text-[var(--primary)]">
            {feed?.events_last_60s !== undefined ? `${feed.events_last_60s} /분` : '—'}
          </span>
        </div>
        <div className="flex justify-between">
          <span className="text-[var(--muted-foreground)]">단절 / 재연결</span>
          <span className="num">
            {feed ? `${feed.disconnect_count ?? 0}회 / ${feed.reconnect_count}회` : '—'}
          </span>
        </div>
        <div className="flex justify-between">
          <span className="text-[var(--muted-foreground)]">최근 재연결</span>
          <span className="num text-[var(--warning)]">
            {formatDurationMs(feed?.last_reconnect_duration_ms)}
          </span>
        </div>
        <div className="flex justify-between">
          <span className="text-[var(--muted-foreground)]">유실 메시지</span>
          <span className="num">{feed ? `${feed.dropped_messages}건` : '—'}</span>
        </div>
        <div className="flex justify-between">
          <span className="text-[var(--muted-foreground)]">누적 단절</span>
          <span className="num">{formatDurationMs(feed?.total_downtime_ms)}</span>
        </div>
        <div className="flex justify-between col-span-2 pt-1 border-t border-[var(--border)] gap-2">
          <span className="text-[var(--muted-foreground)] shrink-0">마지막 데이터 수신</span>
          <span
            className={`num truncate ${
              formatAgeFromUtc(feed?.last_received_at_utc).fresh
                ? 'text-[var(--success)] font-semibold'
                : 'text-[var(--foreground)]'
            }`}
          >
            {formatAgeFromUtc(feed?.last_received_at_utc).text}
          </span>
        </div>
        <div className="flex justify-between col-span-2 text-[10px] text-[var(--muted-foreground)]">
          <span>수신 / REST 대조 (UTC)</span>
          <span className="num">
            {formatUtcShort(feed?.last_received_at_utc)} / {formatUtcShort(feed?.last_reconciled_at_utc)}
          </span>
        </div>
      </div>
    </div>
  );
}

export function TelemetryFooterAndWsDrawer() {
  const {
    client,
    bootstrap,
    wsDrawerOpen,
    setWsDrawerOpen,
    setWorkspace,
    realtimeStatus,
    streamHealth,
    lastStreamEventAtMs,
    authExpired,
    throughputSeries,
    pushToast,
  } = useWorkbench();
  const control = useControlSnapshot();

  const [restartingPrivate, setRestartingPrivate] = useState(false);

  const pollRealtimeQuery = useQuery({
    queryKey: ['realtime-status', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.realtimeStatus(signal),
    // One read when the drawer opens or on demand; the provider owns realtime polling.
    enabled: Boolean(client) && wsDrawerOpen && !authExpired,
    retry: false,
  });

  const storageQuery = useQuery({
    queryKey: ['storage-usage', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.storageMaintenanceUsage(signal),
    enabled: Boolean(client),
    refetchInterval: 60_000,
    retry: false,
  });

  const jobsQuery = useQuery({
    queryKey: ['history-jobs-footer', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.historyQueryJobs(20, signal),
    enabled: Boolean(client),
    refetchInterval: 30_000,
    retry: false,
  });

  const polled = pollRealtimeQuery.data ?? null;
  const status =
    polled && (!realtimeStatus || polled.observed_at_utc > realtimeStatus.observed_at_utc)
      ? polled
      : realtimeStatus;
  const market = status?.market ?? null;
  const priv = status?.private ?? null;

  const activeJobs = (jobsQuery.data?.items ?? []).filter(
    (j) => j.status === 'RUNNING' || j.status === 'QUEUED',
  ).length;

  const effectiveBytes = storageQuery.data?.sqlite?.effective_db_bytes;
  const limitBytes = storageQuery.data?.sqlite?.limit_bytes ?? 8 * 1024 * 1024 * 1024;
  const storagePct = ratioPercent(effectiveBytes ?? null, limitBytes);

  const recentReconnects = [
    ...(market?.recent_reconnects ?? []).map((item) => ({ ...item, stream: 'PUBLIC' as const })),
    ...(priv?.recent_reconnects ?? []).map((item) => ({ ...item, stream: 'PRIVATE' as const })),
  ].sort((a, b) => b.reconnected_at_utc.localeCompare(a.reconnected_at_utc));

  const subscriptions = market?.subscription_readiness ?? [];
  const effectiveThroughputSeries =
    deriveThroughputSeriesFromStatus(status) ?? throughputSeries;
  const maxBar = Math.max(1, ...effectiveThroughputSeries.map((b) => b.eventsPerMin));

  const handleRestartPrivate = async () => {
    if (!client) return;
    setRestartingPrivate(true);
    try {
      await client.realtimePrivateRestart();
      pushToast('Private WebSocket 재시작을 요청했습니다.', 'ok');
      void pollRealtimeQuery.refetch();
    } catch (err) {
      pushToast(
        err instanceof Error ? err.message : 'Private WebSocket 재시작에 실패했습니다.',
        'err',
      );
    } finally {
      setRestartingPrivate(false);
    }
  };

  return (
    <>
      {wsDrawerOpen ? (
        <section
          aria-label="전역 WebSocket 실시간 헬스 모니터"
          className="h-[clamp(160px,26vh,320px)] shrink-0 bg-[var(--card)] border-t border-[var(--border-strong)] flex flex-col overflow-hidden text-xs"
        >
          <div className="shrink-0 px-3.5 py-1.5 bg-[var(--content)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <Wifi className="w-3.5 h-3.5 text-[var(--primary)]" strokeWidth={1.6} />
              <span className="font-semibold text-[var(--foreground)]">
                WebSocket 실시간 헬스 모니터
              </span>
              <StatusBadge tone="muted" mono={false}>
                <StatusGlyph kind={STREAM_STATE[streamHealth].glyph} label={STREAM_STATE[streamHealth].label} />
              </StatusBadge>
              <StatusBadge tone={feedStateTone(market?.state)}>
                시세 WS: {stateKoreanLabel(market?.state)}
              </StatusBadge>
              <StatusBadge tone={feedStateTone(priv?.state)}>
                계좌 WS: {stateKoreanLabel(priv?.state)}
              </StatusBadge>
            </div>
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                disabled={!client}
                onClick={() => {
                  void pollRealtimeQuery.refetch();
                  pushToast('웹소켓 텔레메트리를 즉시 새로고침했습니다.', 'info');
                }}
                className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-50 inline-flex items-center gap-1 text-[11px]"
              >
                <RefreshCw className="w-3 h-3" strokeWidth={1.6} />
                <span>즉시 갱신</span>
              </button>
              <button
                type="button"
                disabled={!client || restartingPrivate}
                onClick={() => void handleRestartPrivate()}
                className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-50 inline-flex items-center gap-1 text-[11px]"
              >
                <RefreshCw
                  className={`w-3 h-3 ${restartingPrivate ? 'animate-spin' : ''}`}
                  strokeWidth={1.6}
                />
                <span>계좌 WS 재연결</span>
              </button>
              <button
                type="button"
                onClick={() => setWsDrawerOpen(false)}
                className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] text-[var(--muted-foreground)] hover:text-[var(--foreground)] inline-flex items-center gap-1 text-[11px]"
              >
                <ChevronDown className="w-3 h-3" strokeWidth={1.6} />
                <span>접기</span>
              </button>
            </div>
          </div>

          {/* Plain-Korean Live Diagnostic Strip: "How do I know WS data is arriving properly?" */}
          <div className="shrink-0 px-3.5 py-1.5 bg-[var(--background)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2 text-[11px]">
            <div className="flex flex-wrap items-center gap-3 min-w-0">
              <span className="inline-flex items-center gap-1.5">
                <span
                  className={`w-2 h-2 rounded-full ${
                    formatAgeFromUtc(market?.last_received_at_utc).fresh
                      ? 'bg-[var(--success)] animate-ping'
                      : market?.state === 'IDLE'
                        ? 'bg-[var(--muted-foreground)]'
                        : 'bg-[var(--warning)]'
                  }`}
                />
                <strong>시세 데이터 유입 확인:</strong>
                <span className="num">
                  마지막 수신 <strong>{formatAgeFromUtc(market?.last_received_at_utc).text}</strong> · 최근 1분{' '}
                  <strong className="text-[var(--primary)]">{market?.events_last_60s ?? 0}건</strong> · 누적{' '}
                  <strong>{(market?.received_event_count ?? 0).toLocaleString()}건</strong>
                </span>
              </span>
              <span className="text-[var(--border-strong)]">|</span>
              <span>
                <strong>실계좌 WS:</strong>{' '}
                <span className="num">
                  {priv?.state === 'READY'
                    ? `연결 정상 (구독 ${priv.subscription_count}개 · 누적 ${(priv.received_event_count ?? 0).toLocaleString()}건)`
                    : stateKoreanLabel(priv?.state)}
                </span>
              </span>
            </div>
            {subscriptions.some((s) => !s.ready) ? (
              <button
                type="button"
                onClick={() => {
                  setWorkspace('live');
                  setWsDrawerOpen(false);
                }}
                className="px-2 py-0.5 rounded badge-warn font-medium hover:opacity-90 shrink-0"
              >
                일부 마켓 복구 대기 중 → 실투자에서 세션 점검
              </button>
            ) : null}
          </div>

          <div className="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-3 divide-y lg:divide-y-0 lg:divide-x divide-[var(--border)] overflow-auto lg:overflow-hidden">
            {/* Col 1: Public & Private Feed KPIs */}
            <div className="p-2.5 overflow-y-auto scroll-thin space-y-2">
              <FeedKpiCard title="Public Market WS (시세 · 확정봉)" feed={market} />
              <FeedKpiCard title="Private Account WS (myOrder · myAsset)" feed={priv} />
            </div>

            {/* Col 2: Throughput Bar Chart + Subscription Readiness */}
            <div className="p-2.5 flex flex-col gap-2 min-h-0 overflow-hidden">
              <div className="shrink-0">
                <div className="flex items-center justify-between mb-1 text-[11px]">
                  <span className="font-semibold">분당 이벤트 유입 추이 (최근 {effectiveThroughputSeries.length}/30)</span>
                  <span className="text-[var(--muted-foreground)] num">빨간 막대 = 단절/복구</span>
                </div>
                <div className="h-20 rounded bg-[var(--background)] border border-[var(--border)] px-1.5 py-1.5 flex items-end gap-0.5">
                  {effectiveThroughputSeries.length === 0 ? (
                    <div className="w-full h-full flex items-center justify-center text-[11px] text-[var(--muted-foreground)]">
                      SSE 스냅샷 수신 대기 중…
                    </div>
                  ) : (
                    effectiveThroughputSeries.map((bucket, idx) => {
                      const heightPct = bucket.disconnected
                        ? 100
                        : Math.max(8, Math.round((bucket.eventsPerMin / maxBar) * 100));
                      return (
                        <div
                          key={`${bucket.atUtc}-${idx}`}
                          title={`${formatUtcShort(bucket.atUtc)} · ${bucket.eventsPerMin}/분${bucket.disconnected ? ' (단절)' : ''}`}
                          className={`flex-1 rounded-t-xs ${
                            bucket.disconnected ? 'bg-[var(--error)]/70' : 'bg-[var(--primary)]/80'
                          }`}
                          style={{ height: `${heightPct}%` }}
                        />
                      );
                    })
                  )}
                </div>
              </div>

              <div className="flex-1 min-h-0 flex flex-col overflow-hidden">
                <div className="text-[11px] font-semibold mb-1 shrink-0">
                  구독 준비도 ({subscriptions.length}개)
                </div>
                <div className="flex-1 overflow-auto scroll-thin rounded border border-[var(--border)] bg-[var(--background)]">
                  <table className="w-full text-left border-collapse text-[11px]">
                    <thead className="sticky top-0 bg-[var(--content)] border-b border-[var(--border)] text-[var(--muted-foreground)]">
                      <tr>
                        <th className="px-2 py-1 font-medium">마켓/주기</th>
                        <th className="px-2 py-1 font-medium">상태</th>
                        <th className="px-2 py-1 font-medium">마지막 WS 수신</th>
                        <th className="px-2 py-1 font-medium">진단 / 복구</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-[var(--border)] num">
                      {subscriptions.length === 0 ? (
                        <tr>
                          <td colSpan={4} className="px-2 py-2 text-center font-sans text-[var(--muted-foreground)]">
                            활성 구독 없음 (실행 중인 모의·자동화 세션이 있을 때 구독됩니다)
                          </td>
                        </tr>
                      ) : (
                        subscriptions.map((sub) => (
                          <tr key={`${sub.market}-${sub.interval}`}>
                            <td className="px-2 py-1 font-medium whitespace-nowrap">
                              {sub.market} · {sub.interval}
                            </td>
                            <td className="px-2 py-1 whitespace-nowrap">
                              <StatusBadge tone={sub.ready ? 'ok' : 'warn'}>
                                {sub.ready ? '정상 수신' : '복구 대기'}
                              </StatusBadge>
                            </td>
                            <td
                              className={`px-2 py-1 whitespace-nowrap ${
                                formatAgeFromUtc(sub.last_received_at_utc).fresh
                                  ? 'text-[var(--success)] font-semibold'
                                  : 'text-[var(--muted-foreground)]'
                              }`}
                            >
                              {formatAgeFromUtc(sub.last_received_at_utc).text}
                            </td>
                            <td className="px-2 py-1 text-[var(--muted-foreground)] break-all">
                              {sub.blockers?.length
                                ? sub.blockers.join(', ')
                                : sub.pending_rest_confirmation
                                  ? 'REST 확정봉 교차검증 대기'
                                  : sub.provider_recovery_progress &&
                                      (sub.provider_recovery_progress.next_page_to_utc != null ||
                                        sub.provider_recovery_progress.pending_absence_confirmation)
                                    ? `복구 ${sub.provider_recovery_progress.pages_scanned}/${sub.provider_recovery_progress.page_limit}p`
                                    : `최신 봉 ${formatUtcShort(sub.latest_websocket_open_time_utc ?? sub.latest_rest_close_time_utc)}`}
                            </td>
                          </tr>
                        ))
                      )}
                    </tbody>
                  </table>
                </div>
              </div>
            </div>

            {/* Col 3: Recent Reconnect Timeline */}
            <div className="p-2.5 overflow-y-auto scroll-thin space-y-1.5">
              <div className="flex items-center justify-between text-[11px]">
                <span className="font-semibold">최근 단절 · 재연결 이력</span>
                <span className="text-[var(--muted-foreground)]">최대 8건 링버퍼</span>
              </div>
              {recentReconnects.length === 0 ? (
                <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] text-[11px] text-[var(--muted-foreground)]">
                  기록된 재연결 이력이 없습니다.
                </div>
              ) : (
                recentReconnects.map((sample, idx) => (
                  <div
                    key={`${sample.stream}-${sample.disconnected_at_utc}-${idx}`}
                    className="p-2 rounded bg-[var(--background)] border border-[var(--border)] space-y-1 text-[11px]"
                  >
                    <div className="flex items-center justify-between">
                      <StatusBadge tone={sample.stream === 'PRIVATE' ? 'info' : 'muted'}>
                        {sample.stream}
                      </StatusBadge>
                      <span className="num text-[var(--warning)]">
                        {formatDurationMs(sample.duration_ms)}
                      </span>
                    </div>
                    <div className="text-[var(--foreground)] break-words">{sample.reason}</div>
                    <div className="num text-[var(--muted-foreground)]">
                      {formatUtcShort(sample.disconnected_at_utc)} →{' '}
                      {formatUtcShort(sample.reconnected_at_utc)}
                    </div>
                  </div>
                ))
              )}
            </div>
          </div>
        </section>
      ) : null}

      {/* ZONE 5: TELEMETRY FOOTER */}
      <footer className="h-7 shrink-0 bg-[var(--sidebar)] border-t border-[var(--border)] px-3 flex items-center justify-between gap-3 text-[11px] text-[var(--muted-foreground)] select-none whitespace-nowrap">
        <div className="flex items-center gap-3 overflow-hidden">
          <button
            type="button"
            onClick={() => setWsDrawerOpen((prev) => !prev)}
            className="flex items-center gap-1.5 shrink-0 text-[var(--foreground)] hover:text-[var(--primary)] transition-colors"
            title="WebSocket 실시간 헬스 모니터 토글"
          >
            <StatusGlyph kind={STREAM_STATE[streamHealth].glyph} label={STREAM_STATE[streamHealth].label} />
            {lastStreamEventAtMs !== null ? <RelativeTime atMs={lastStreamEventAtMs} /> : null}
            {wsDrawerOpen ? (
              <ChevronDown className="w-3 h-3" strokeWidth={1.6} />
            ) : (
              <ChevronUp className="w-3 h-3" strokeWidth={1.6} />
            )}
          </button>

          <StatusGlyph kind={accountState(priv?.state).glyph} label={accountState(priv?.state).label} />
          <span>
            제어 확인 <RelativeTime atMs={control.confirmedAtMs} />
          </span>
          <span className="hidden xl:inline shrink-0 num">
            작업 {client ? `${activeJobs}건 진행` : '—'}
          </span>
        </div>

        <div className="flex items-center gap-3 shrink-0">
          <button
            type="button"
            onClick={() => setWorkspace('system')}
            className="hover:text-[var(--foreground)] transition-colors"
          >
            DB{' '}
            {effectiveBytes !== undefined
              ? `${formatBytes(effectiveBytes)} (${storagePct !== null ? `${storagePct.toFixed(1)}%` : '—'})`
              : '—'}
          </button>
          <span className="hidden sm:inline">
            {bootstrap
              ? `MCP :${bootstrap.publicPort} · ${bootstrap.authMode}`
              : client
                ? client.getBaseUrl()
                : '미연결'}
          </span>
        </div>
      </footer>
    </>
  );
}
