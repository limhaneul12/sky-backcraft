import { useEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { QueryState } from './ui/QueryState';
import { ChevronDown, ChevronUp, RefreshCw, Wifi } from 'lucide-react';
import { McpToolError } from '@/lib/api';
import type { RealtimeFeedStatus, RealtimeStatus } from '@/lib/contracts';
import {
  accountFeedView,
  feedStateGlyph,
  feedStateLabel,
  feedStateTone,
  realtimeChip,
  serverStreamView,
  type FeedKind,
} from '@/lib/connection';
import { formatBytes, formatClock, formatUtcDetail, ratioPercent } from '@/lib/decimal';
import { deriveThroughputBucketsByFeed, useWorkbench, type ThroughputBucket } from '@/state/workbench';
import { StatusBadge } from './ui/StatusBadge';
import { RelativeTime } from './ui/RelativeTime';
import { StatusGlyph } from './ui/StatusGlyph';
import { useControlSnapshot } from './GlobalAuthorityBanner';

function formatDurationMs(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return '—';
  if (ms >= 1000) return `${(ms / 1000).toFixed(2)}초`;
  return `${ms}ms`;
}

function formatAgeFromUtc(iso: string | null | undefined): { text: string; fresh: boolean } {
  if (!iso) return { text: '수신 전', fresh: false };
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return { text: formatClock(iso), fresh: false };
  const diffSec = Math.max(0, (Date.now() - ms) / 1000);
  if (diffSec < 15) return { text: `${diffSec.toFixed(1)}초 전`, fresh: true };
  if (diffSec < 60) return { text: `${Math.round(diffSec)}초 전`, fresh: true };
  if (diffSec < 3600) return { text: `${Math.floor(diffSec / 60)}분 ${Math.round(diffSec % 60)}초 전`, fresh: false };
  return { text: formatClock(iso), fresh: false };
}

function FeedKpiCard({
  title,
  kind,
  feed,
}: {
  title: string;
  kind: FeedKind;
  feed: RealtimeFeedStatus | null | undefined;
}) {
  const state = feed?.state;
  const received = formatAgeFromUtc(feed?.last_received_at_utc);
  return (
    <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
      <div className="flex items-center justify-between gap-2">
        <span className="text-section font-semibold text-[var(--foreground)] truncate">{title}</span>
        <StatusBadge tone={feedStateTone(state)} glyph={feedStateGlyph(state)} mono={false}>
          {feedStateLabel(state, kind, feed?.failure_code)}
        </StatusBadge>
      </div>
      {kind === 'market' && state === 'IDLE' && feed?.subscription_count === 0 ? (
        <p className="text-caption text-[var(--muted-foreground)]">
          구독 중인 시세가 없어 정상 대기 중입니다. 모의투자나 실투자 세션이 시세를 요청하면 자동으로 연결됩니다.
        </p>
      ) : null}
      <dl className="grid grid-cols-2 gap-x-4 gap-y-1 text-caption">
        <FeedRow label="누적 이벤트" value={feed?.received_event_count !== undefined ? feed.received_event_count.toLocaleString() : '—'} />
        <FeedRow label="최근 60초" value={feed?.events_last_60s !== undefined ? `${feed.events_last_60s}건` : '—'} />
        <FeedRow label="단절 / 재연결" value={feed ? `${feed.disconnect_count ?? 0}회 / ${feed.reconnect_count}회` : '—'} />
        <FeedRow label="최근 재연결" value={formatDurationMs(feed?.last_reconnect_duration_ms)} />
        <FeedRow label="유실 메시지" value={feed ? `${feed.dropped_messages}건` : '—'} />
        <FeedRow label="누적 단절" value={formatDurationMs(feed?.total_downtime_ms)} />
        <div className="col-span-2 flex justify-between gap-2 pt-1 border-t border-[var(--border)]">
          <dt className="text-[var(--muted-foreground)] shrink-0">마지막 수신</dt>
          <dd
            className={`num truncate ${received.fresh ? 'text-[var(--ok)] font-semibold' : 'text-[var(--foreground)]'}`}
            title={feed?.last_received_at_utc ? formatUtcDetail(feed.last_received_at_utc) : '미수신'}
          >
            {received.text}
          </dd>
        </div>
        <div className="col-span-2 flex justify-between gap-2 text-[var(--meta)]">
          <dt className="shrink-0">수신 / REST 대조 (KST)</dt>
          <dd className="num truncate">
            {formatClock(feed?.last_received_at_utc)} / {formatClock(feed?.last_reconciled_at_utc)}
          </dd>
        </div>
      </dl>
    </div>
  );
}

function FeedRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex justify-between gap-2">
      <dt className="text-[var(--muted-foreground)]">{label}</dt>
      <dd className="num">{value}</dd>
    </div>
  );
}

/**
 * One feed's own throughput. A bar turns red only when that feed's own bucket was
 * disconnected, so healthy market throughput is never painted as a fault by the account feed.
 */
function ThroughputLane({
  label,
  samples,
  merged = false,
}: {
  label: string;
  samples: ThroughputBucket[];
  merged?: boolean;
}) {
  const max = Math.max(1, ...samples.map((bucket) => bucket.eventsPerMin));
  const outage = merged ? 'bg-[var(--warn)]/80' : 'bg-[var(--error)]/70';
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between text-caption">
        <span className="font-semibold">{label}</span>
        {samples.length > 0 ? (
          <span className="text-[var(--muted-foreground)] num">최대 {max}건/분</span>
        ) : null}
      </div>
      <div className="h-9 rounded bg-[var(--background)] border border-[var(--border)] px-1.5 py-1 flex items-end gap-0.5">
        {samples.length === 0 ? (
          <div className="w-full h-full flex items-center justify-center text-caption text-[var(--meta)]">
            이 연결의 수신 이력 없음
          </div>
        ) : (
          samples.map((bucket, index) => {
            const heightPct = bucket.disconnected
              ? 100
              : Math.max(8, Math.round((bucket.eventsPerMin / max) * 100));
            return (
              <div
                key={`${bucket.atUtc}-${index}`}
                title={`${formatClock(bucket.atUtc)} KST · ${bucket.eventsPerMin}건/분${bucket.disconnected ? ' · 이 연결 단절 구간' : ''}`}
                className={`flex-1 rounded-t-xs ${bucket.disconnected ? outage : 'bg-[var(--primary)]/80'}`}
                style={{ height: `${heightPct}%` }}
              />
            );
          })
        )}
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

  const queryClient = useQueryClient();
  const restartRef = useRef<AbortController | null>(null);
  const [restartProgress, setRestartProgress] = useState<string | null>(null);
  const restartingPrivate = restartProgress !== null;

  useEffect(() => {
    setRestartProgress(null);
    return () => {
      restartRef.current?.abort();
      restartRef.current = null;
    };
  }, [client, authExpired]);

  const pollRealtimeQuery = useQuery({
    queryKey: ['realtime-status', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.realtimeStatus(signal);
    },
    // One read when the drawer opens or on demand; the provider owns realtime polling.
    enabled: Boolean(client) && wsDrawerOpen && !authExpired,
    retry: false,
  });

  const storageQuery = useQuery({
    queryKey: ['storage-usage', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.storageMaintenanceUsage(signal);
    },
    enabled: Boolean(client),
    refetchInterval: 60_000,
    retry: false,
  });

  const jobsQuery = useQuery({
    queryKey: ['history-jobs-footer', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.historyQueryJobs(20, signal);
    },
    enabled: Boolean(client),
    refetchInterval: 30_000,
    retry: false,
  });

  const polled = pollRealtimeQuery.data ?? null;
  const status =
    polled && (!realtimeStatus || Date.parse(polled.observed_at_utc) > Date.parse(realtimeStatus.observed_at_utc))
      ? polled
      : realtimeStatus;
  const latestStatus = useRef(status);
  useEffect(() => { latestStatus.current = status; }, [status]);
  const market = status?.market ?? null;
  const priv = status?.private ?? null;

  const activeJobs = (jobsQuery.data?.items ?? []).filter(
    (j) => j.status === 'RUNNING' || j.status === 'QUEUED',
  ).length;

  const effectiveBytes = storageQuery.data?.sqlite?.effective_db_bytes;
  // No limit in the projection means no percentage, not a guessed 8 GiB.
  const limitBytes = storageQuery.data?.sqlite?.limit_bytes;
  const storagePct = limitBytes ? ratioPercent(effectiveBytes ?? null, limitBytes) : null;

  const recentReconnects = [
    ...(market?.recent_reconnects ?? []).map((item) => ({ ...item, stream: 'market' as const })),
    ...(priv?.recent_reconnects ?? []).map((item) => ({ ...item, stream: 'account' as const })),
  ].sort((a, b) => b.reconnected_at_utc.localeCompare(a.reconnected_at_utc));

  const subscriptions = market?.subscription_readiness ?? [];
  // Each feed reports its own history. Only when neither does is the client-sampled merged
  // series shown, and it is labelled as merged (per-feed buckets for it are backend request B2).
  const perFeed = deriveThroughputBucketsByFeed(status);

  const rail = realtimeChip({ hasClient: Boolean(client), authExpired, streamHealth, status });
  const server = serverStreamView(streamHealth);
  const account = accountFeedView(priv?.state, priv?.failure_code);

  const handleRestartPrivate = async () => {
    if (!client || authExpired || restartRef.current) return;
    const controller = new AbortController();
    restartRef.current = controller;
    const { signal } = controller;
    setRestartProgress('계좌 연결 재시작을 요청하고 있습니다.');
    const finish = (message: string, tone: 'warn' | 'err' | 'ok') => {
      if (signal.aborted) return;
      controller.abort();
      restartRef.current = null;
      setRestartProgress(null);
      pushToast(message, tone);
    };
    const timeout = window.setTimeout(() => {
      finish('계좌 연결 재시작 결과를 확인하지 못했습니다. 즉시 갱신으로 상태를 확인하세요.', 'warn');
    }, 15_000);
    let nextRead: number | undefined;
    signal.addEventListener('abort', () => {
      window.clearTimeout(timeout);
      window.clearTimeout(nextRead);
    }, { once: true });

    // Acknowledgement means a new generation has started, not that it is ready.
    // Only poll the read endpoint while it is still connecting. Never replay the command.
    const verify = async () => {
      try {
        const fresh = await client.realtimeStatus(signal);
        if (signal.aborted) return;
        const observed = Date.parse(fresh.observed_at_utc);
        const latest = latestStatus.current;
        if (
          Number.isFinite(observed) &&
          (!status || observed > Date.parse(status.observed_at_utc)) &&
          (!latest || observed >= Date.parse(latest.observed_at_utc))
        ) {
          const displayed = queryClient.setQueryData<RealtimeStatus>(['realtime-status', client.getBaseUrl()], (old) =>
            old && Date.parse(old.observed_at_utc) > observed ? old : fresh,
          );
          if (displayed && Date.parse(displayed.observed_at_utc) > observed) {
            nextRead = window.setTimeout(() => void verify(), 1_000);
            return;
          }
          const current = fresh.private;
          if (current.state === 'READY') {
            finish('계좌 연결이 정상입니다.', 'ok');
            return;
          }
          if (current.state === 'ERROR') {
            finish(accountFeedView(current.state, current.failure_code).hint ? '업비트 계좌 인증에 실패했습니다.' : '계좌 연결에 실패했습니다.', 'err');
            return;
          }
          if (current.state !== 'CONNECTING' && current.state !== 'RECOVERING') {
            finish('계좌 연결이 준비되지 않았습니다. 연결 상태를 확인하세요.', 'warn');
            return;
          }
          setRestartProgress('재시작 요청 접수 · 계좌 연결을 확인하고 있습니다.');
        }
        nextRead = window.setTimeout(() => void verify(), 1_000);
      } catch {
        finish('재시작 요청은 접수됐지만 계좌 연결 상태를 확인하지 못했습니다.', 'warn');
      }
    };
    try {
      const receipt = await client.realtimePrivateRestart(signal);
      if (signal.aborted) return;
      if (receipt?.accepted !== true) {
        finish(receipt?.accepted === false ? '계좌 연결 재시작이 거절됐습니다.' : '계좌 연결 재시작 접수 여부를 확인하지 못했습니다.', 'err');
        return;
      }
      setRestartProgress('재시작 요청 접수 · 계좌 연결 상태 조회 중');
      await verify();
    } catch (err) {
      if (err instanceof McpToolError && err.code === 'TOOL_ERROR') {
        finish('계좌 연결 재시작이 거절됐습니다. 계좌 설정과 서버 상태를 확인하세요.', 'err');
      } else {
        finish('계좌 연결 재시작 접수 여부를 확인하지 못했습니다. 즉시 갱신으로 상태를 확인하세요.', 'warn');
      }
    }
  };

  const drawerButton =
    'h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-50 inline-flex items-center gap-1 text-caption';

  return (
    <>
      {wsDrawerOpen ? (
        <section
          aria-label="전역 WebSocket 실시간 헬스 모니터"
          className="h-[clamp(160px,26vh,320px)] shrink-0 bg-[var(--card)] border-t border-[var(--border-strong)] flex flex-col overflow-hidden text-body"
        >
          <div className="shrink-0 px-4 py-2 bg-[var(--content)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <Wifi className="w-3.5 h-3.5 text-[var(--primary)]" strokeWidth={1.6} />
              <span className="text-section font-semibold text-[var(--foreground)]">연결 상태</span>
              <StatusBadge tone="muted" mono={false}>
                <StatusGlyph kind={server.glyph} label={server.label} />
              </StatusBadge>
              <StatusBadge tone={feedStateTone(market?.state)} glyph={feedStateGlyph(market?.state)} mono={false}>
                시세 · {feedStateLabel(market?.state, 'market')}
              </StatusBadge>
              <StatusBadge tone={feedStateTone(priv?.state)} glyph={feedStateGlyph(priv?.state)} mono={false}>
                계좌 · {feedStateLabel(priv?.state, 'account', priv?.failure_code)}
              </StatusBadge>
            </div>
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                disabled={!client || authExpired || restartingPrivate || pollRealtimeQuery.isFetching}
                onClick={() => void pollRealtimeQuery.refetch()}
                className={drawerButton}
              >
                <RefreshCw className="w-3 h-3" strokeWidth={1.6} />
                <span>즉시 갱신</span>
              </button>
              <button
                type="button"
                disabled={!client || authExpired || restartingPrivate || priv?.state === 'UNAVAILABLE'}
                onClick={() => void handleRestartPrivate()}
                className={drawerButton}
              >
                <RefreshCw
                  className={`w-3 h-3 ${restartingPrivate ? 'animate-spin' : ''}`}
                  strokeWidth={1.6}
                />
                <span>계좌 연결 재시작</span>
              </button>
              <button
                type="button"
                onClick={() => setWsDrawerOpen(false)}
                className={`${drawerButton} text-[var(--muted-foreground)] hover:text-[var(--foreground)]`}
              >
                <ChevronDown className="w-3 h-3" strokeWidth={1.6} />
                <span>접기</span>
              </button>
            </div>
          </div>

          {restartProgress ? (
            <p role="status" className="shrink-0 px-4 py-2 text-caption text-[var(--primary)]">{restartProgress}</p>
          ) : account.hint ? (
            <p role="status" className="shrink-0 px-4 py-2 text-caption bg-[var(--err-tint)] text-[var(--error-text)]">
              {account.hint}
            </p>
          ) : null}

          {pollRealtimeQuery.isError ? (
            <div className="shrink-0">
              <QueryState
                status="error"
                hasData={polled !== null}
                subject="연결 상태"
                error={pollRealtimeQuery.error}
                lastKnownAtMs={pollRealtimeQuery.dataUpdatedAt || null}
                onRetry={() => void pollRealtimeQuery.refetch()}
              />
            </div>
          ) : null}

          <div className="flex-1 min-h-0 grid grid-cols-1 lg:grid-cols-3 divide-y lg:divide-y-0 lg:divide-x divide-[var(--border)] overflow-auto lg:overflow-hidden">
            {/* Col 1: the two Upbit feeds */}
            <div className="p-3 overflow-y-auto scroll-thin space-y-2">
              <FeedKpiCard title="시세 (공개 WebSocket)" kind="market" feed={market} />
              <FeedKpiCard title="계좌 (비공개 WebSocket)" kind="account" feed={priv} />
            </div>

            {/* Col 2: throughput per feed + subscription readiness */}
            <div className="p-3 flex flex-col gap-3 min-h-0 overflow-y-auto scroll-thin">
              <div className="shrink-0 space-y-2">
                <div className="flex items-center justify-between text-caption">
                  <span className="text-section font-semibold">분당 이벤트 유입</span>
                  <span className="text-[var(--muted-foreground)]">빨간 막대 = 그 연결이 끊겼던 구간</span>
                </div>
                {perFeed ? (
                  <>
                    <ThroughputLane label="시세" samples={perFeed.market} />
                    <ThroughputLane label="계좌" samples={perFeed.account} />
                  </>
                ) : (
                  <ThroughputLane
                    label="시세·계좌 합산 (연결별 구분 불가)"
                    samples={throughputSeries}
                    merged
                  />
                )}
              </div>

              <div className="min-h-0 flex flex-col">
                <div className="text-section font-semibold mb-1 shrink-0">
                  구독 준비도 ({subscriptions.length}개)
                </div>
                <div className="overflow-auto scroll-thin rounded border border-[var(--border)] bg-[var(--background)]">
                  <table className="w-full text-left border-collapse text-caption">
                    <thead className="sticky top-0 bg-[var(--content)] border-b border-[var(--border)] text-[var(--muted-foreground)]">
                      <tr>
                        <th className="px-2 py-1 font-medium">마켓 · 주기</th>
                        <th className="px-2 py-1 font-medium">상태</th>
                        <th className="px-2 py-1 font-medium">마지막 수신</th>
                        <th className="px-2 py-1 font-medium">진단 · 복구</th>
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
                              <StatusBadge
                                tone={sub.ready ? 'ok' : 'warn'}
                                glyph={sub.ready ? 'ok' : 'stale'}
                                mono={false}
                              >
                                {sub.ready ? '정상 수신' : '복구 대기'}
                              </StatusBadge>
                            </td>
                            <td
                              className={`px-2 py-1 whitespace-nowrap ${
                                formatAgeFromUtc(sub.last_received_at_utc).fresh
                                  ? 'text-[var(--ok)] font-semibold'
                                  : 'text-[var(--muted-foreground)]'
                              }`}
                              title={sub.last_received_at_utc ? formatUtcDetail(sub.last_received_at_utc) : '미수신'}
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
                                    ? `복구 ${sub.provider_recovery_progress.pages_scanned}/${sub.provider_recovery_progress.page_limit}쪽`
                                    : `최신 봉 ${formatClock(sub.latest_websocket_open_time_utc ?? sub.latest_rest_close_time_utc)}`}
                            </td>
                          </tr>
                        ))
                      )}
                    </tbody>
                  </table>
                </div>
              </div>
              {subscriptions.some((s) => !s.ready) ? (
                <button
                  type="button"
                  onClick={() => {
                    setWorkspace('live');
                    setWsDrawerOpen(false);
                  }}
                  className="shrink-0 self-start px-2 py-1 rounded badge-warn text-caption font-medium hover:opacity-90"
                >
                  일부 마켓 복구 대기 중 → 실투자에서 세션 점검
                </button>
              ) : null}
            </div>

            {/* Col 3: recent reconnects */}
            <div className="p-3 overflow-y-auto scroll-thin space-y-2">
              <div className="flex items-center justify-between text-caption">
                <span className="text-section font-semibold">최근 단절 · 재연결</span>
                <span className="text-[var(--muted-foreground)]">최대 8건 · 시각은 KST</span>
              </div>
              {recentReconnects.length === 0 ? (
                <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] text-caption text-[var(--muted-foreground)]">
                  기록된 재연결 이력이 없습니다.
                </div>
              ) : (
                recentReconnects.map((sample, idx) => (
                  <div
                    key={`${sample.stream}-${sample.disconnected_at_utc}-${idx}`}
                    className="p-2 rounded bg-[var(--background)] border border-[var(--border)] space-y-1 text-caption"
                  >
                    <div className="flex items-center justify-between">
                      <StatusBadge tone={sample.stream === 'account' ? 'info' : 'muted'} mono={false}>
                        {sample.stream === 'account' ? '계좌' : '시세'}
                      </StatusBadge>
                      <span className="num text-[var(--warn)]">{formatDurationMs(sample.duration_ms)}</span>
                    </div>
                    <div className="text-[var(--foreground)] break-words">{sample.reason}</div>
                    <div
                      className="num text-[var(--muted-foreground)]"
                      title={`${formatUtcDetail(sample.disconnected_at_utc)} → ${formatUtcDetail(sample.reconnected_at_utc)}`}
                    >
                      {formatClock(sample.disconnected_at_utc)} → {formatClock(sample.reconnected_at_utc)}
                    </div>
                  </div>
                ))
              )}
            </div>
          </div>
        </section>
      ) : null}

      {/* ZONE 5: TELEMETRY FOOTER */}
      <footer className="h-7 shrink-0 bg-[var(--sidebar)] border-t border-[var(--border)] px-3 flex items-center justify-between gap-3 text-caption text-[var(--muted-foreground)] select-none whitespace-nowrap">
        <div className="flex items-center gap-4 overflow-hidden">
          <button
            type="button"
            onClick={() => setWsDrawerOpen((prev) => !prev)}
            aria-expanded={wsDrawerOpen}
            className="flex items-center gap-1.5 shrink-0 text-[var(--foreground)] hover:text-[var(--primary)] transition-colors"
            title="연결 상태 보기"
          >
            <StatusGlyph kind={rail.glyph} label={rail.label} />
            {lastStreamEventAtMs !== null ? <RelativeTime atMs={lastStreamEventAtMs} /> : null}
            {wsDrawerOpen ? (
              <ChevronDown className="w-3 h-3" strokeWidth={1.6} />
            ) : (
              <ChevronUp className="w-3 h-3" strokeWidth={1.6} />
            )}
          </button>

          <StatusGlyph kind={account.glyph} label={account.label} />
          {control.sendUnverified ? (
            <span className="text-[var(--foreground)]" data-testid="footer-control-read">
              <StatusGlyph
                kind="error"
                label={
                  <>
                    제어 조회 실패 · 마지막 확인 <RelativeTime atMs={control.sendConfirmedAtMs} />
                  </>
                }
              />
            </span>
          ) : (
            <span>
              제어 확인 <RelativeTime atMs={control.confirmedAtMs} />
            </span>
          )}
          <span className="hidden xl:inline shrink-0 num" data-testid="footer-jobs-read">
            {!client ? (
              '작업 —'
            ) : jobsQuery.isError && jobsQuery.data === undefined ? (
              <StatusGlyph kind="error" label="작업 조회 실패" />
            ) : jobsQuery.isError ? (
              <>
                작업 {activeJobs}건 진행 ·{' '}
                <StatusGlyph kind="stale" label={<>마지막 값 <RelativeTime atMs={jobsQuery.dataUpdatedAt || null} /></>} />
              </>
            ) : (
              `작업 ${jobsQuery.data ? `${activeJobs}건 진행` : '—'}`
            )}
          </span>
        </div>

        <div className="flex items-center gap-3 shrink-0">
          <button
            type="button"
            data-testid="footer-storage-read"
            onClick={() => setWorkspace('system')}
            className="hover:text-[var(--foreground)] transition-colors"
          >
            {storageQuery.isError && effectiveBytes === undefined ? (
              <StatusGlyph kind="error" label="DB 조회 실패" />
            ) : (
              <>
                DB{' '}
                {effectiveBytes !== undefined
                  ? `${formatBytes(effectiveBytes)} (${storagePct !== null ? `${storagePct.toFixed(1)}%` : '—'})`
                  : '—'}
                {storageQuery.isError ? (
                  <>
                    {' · '}
                    <StatusGlyph kind="stale" label={<>마지막 값 <RelativeTime atMs={storageQuery.dataUpdatedAt || null} /></>} />
                  </>
                ) : null}
              </>
            )}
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
