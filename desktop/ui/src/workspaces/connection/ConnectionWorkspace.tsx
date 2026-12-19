import { useCallback } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { RefreshCw } from 'lucide-react';
import { QueryState } from '@/components/ui/QueryState';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { accountFeedView, serverStreamView } from '@/lib/connection';
import type { RealtimeFeedStatus } from '@/lib/contracts';
import { LIVE_OPS_BUNDLE_QUERY_PREFIX, sessionListQuery } from '@/lib/liveops/queries';
import { deriveThroughputBucketsByFeed, useWorkbench } from '@/state/workbench';
import { useAccountRead } from '../liveops/useAccountRead';
import { FeedKpiCard } from './FeedKpiCard';
import { ReconnectHistory, type StreamReconnect } from './ReconnectHistory';
import { RestartButton } from './RestartButton';
import { SubscriptionReadinessTable } from './SubscriptionReadinessTable';
import { ThroughputLane } from './ThroughputLane';
import { useRestartPrivateFeed } from './useRestartPrivateFeed';

const actionButton =
  'h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-50 inline-flex items-center gap-1 text-caption';

/** The public feed has no restart route on the server, so this states what it does by itself. */
function AutoReconnectNote({ feed }: { feed: RealtimeFeedStatus | null }) {
  const label = !feed
    ? '확인 안 됨'
    : feed.retry
      ? `재시도 ${feed.retry.attempt}번째`
      : feed.state === 'ERROR'
        ? '자동 재연결 안 함'
        : '켜져 있음';
  return (
    <div className="pt-2 border-t border-[var(--border)] space-y-1 text-caption">
      <div className="flex items-center justify-between gap-2">
        <span className="text-[var(--muted-foreground)]">자동 재연결</span>
        <StatusBadge tone={!feed ? 'unknown' : feed.state === 'ERROR' && !feed.retry ? 'err' : 'muted'} mono={false}>
          {label}
        </StatusBadge>
      </div>
      <p className="text-[var(--meta)]">시세 연결은 수동으로 다시 시작하는 기능이 없습니다. 끊기면 서버가 스스로 다시 연결합니다.</p>
    </div>
  );
}

function syncDisabledReason(input: {
  hasClient: boolean;
  authExpired: boolean;
  pending: boolean;
  failed: boolean;
  hasSession: boolean;
}): string | null {
  if (!input.hasClient) return '서버에 연결되어 있지 않습니다.';
  if (input.authExpired) return '인증이 만료되어 동기화할 수 없습니다.';
  if (input.pending) return '진행 중인 실거래 세션을 확인하는 중입니다.';
  if (input.failed) return '세션 목록을 읽지 못해 동기화할 수 없습니다.';
  if (!input.hasSession) return '진행 중인 실거래 세션이 없어 동기화할 대상이 없습니다.';
  return null;
}

export function ConnectionWorkspace() {
  const {
    client,
    setWorkspace,
    realtimeStatus,
    streamHealth,
    authExpired,
    throughputSeries,
    pushToast,
  } = useWorkbench();
  const queryClient = useQueryClient();

  // The workspace is mounted only while active, so this is "one read when opened or on demand";
  // the provider owns realtime polling.
  const pollRealtimeQuery = useQuery({
    queryKey: ['realtime-status', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.realtimeStatus(signal);
    },
    enabled: Boolean(client) && !authExpired,
    retry: false,
  });

  const polled = pollRealtimeQuery.data ?? null;
  const status =
    polled && (!realtimeStatus || Date.parse(polled.observed_at_utc) > Date.parse(realtimeStatus.observed_at_utc))
      ? polled
      : realtimeStatus;
  // A failed read with nothing held is unknown; every panel below says so instead of claiming it is empty.
  const unreadable = pollRealtimeQuery.isError && status === null;
  const market = status?.market ?? null;
  const priv = status?.private ?? null;

  const { restart, restartProgress, restarting, cooldownUntilMs } = useRestartPrivateFeed({
    client,
    authExpired,
    status,
    pushToast,
  });

  // Account sync targets the live session that is still open. The list is the shared cached read.
  const sessionsQuery = useQuery(sessionListQuery(client));
  const liveSession = sessionsQuery.data?.items.find((s) => s.mode === 'LIVE' && s.state !== 'STOPPED') ?? null;
  const refetchBundle = useCallback(
    () => queryClient.invalidateQueries({ queryKey: LIVE_OPS_BUNDLE_QUERY_PREFIX }),
    [queryClient],
  );
  const accountRead = useAccountRead(client, liveSession?.session_id ?? null, refetchBundle);
  const syncReason = syncDisabledReason({
    hasClient: Boolean(client),
    authExpired,
    pending: sessionsQuery.isPending && Boolean(client),
    failed: sessionsQuery.isError && !sessionsQuery.data,
    hasSession: liveSession !== null,
  });

  const recentReconnects: StreamReconnect[] = [
    ...(market?.recent_reconnects ?? []).map((item) => ({ ...item, stream: 'market' as const })),
    ...(priv?.recent_reconnects ?? []).map((item) => ({ ...item, stream: 'account' as const })),
  ].sort((a, b) => b.reconnected_at_utc.localeCompare(a.reconnected_at_utc));

  const subscriptions = market?.subscription_readiness ?? [];
  // Each feed reports its own history. Only when neither does is the client-sampled merged
  // series shown, and it is labelled as merged (per-feed buckets for it are backend request B2).
  const perFeed = deriveThroughputBucketsByFeed(status);

  const server = serverStreamView(streamHealth);
  const account = accountFeedView(priv?.state, priv?.failure_code);

  return (
    <section
      aria-label="전역 WebSocket 실시간 헬스 모니터"
      className="flex-1 min-h-0 flex flex-col overflow-hidden bg-[var(--card)] text-body"
    >
      <div className="shrink-0 px-4 py-2 bg-[var(--content)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <h1 className="text-section font-semibold text-[var(--foreground)]">연결</h1>
          <StatusBadge tone="muted" mono={false}>
            <StatusGlyph kind={server.glyph} label={server.label} />
          </StatusBadge>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={!client || authExpired || restarting || pollRealtimeQuery.isFetching}
            onClick={() => void pollRealtimeQuery.refetch()}
            className={actionButton}
          >
            <RefreshCw className="w-3 h-3" strokeWidth={1.6} />
            <span>즉시 갱신</span>
          </button>
          <button
            type="button"
            disabled={syncReason !== null || accountRead.state.phase === 'reading'}
            onClick={() => void accountRead.run()}
            className={actionButton}
          >
            <RefreshCw className={`w-3 h-3 ${accountRead.state.phase === 'reading' ? 'animate-spin' : ''}`} strokeWidth={1.6} />
            <span>계좌 동기화</span>
          </button>
        </div>
      </div>

      {syncReason ? (
        <p className="shrink-0 px-4 pt-2 text-caption text-[var(--muted-foreground)]">계좌 동기화 · {syncReason}</p>
      ) : accountRead.state.phase === 'ok' || accountRead.state.phase === 'failed' ? (
        <p
          role="status"
          className={`shrink-0 px-4 pt-2 text-caption ${accountRead.state.phase === 'failed' ? 'text-[var(--error-text)]' : 'text-[var(--muted-foreground)]'}`}
        >
          {accountRead.state.text}
        </p>
      ) : null}

      {account.hint ? (
        <p role="status" className="shrink-0 mx-4 mt-2 px-2 py-1.5 rounded text-caption bg-[var(--err-tint)] text-[var(--error-text)]">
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

      <div className="flex-1 min-h-0 overflow-y-auto scroll-thin p-3 space-y-3">
        {perFeed ? null : (
          <ThroughputLane label="시세·계좌 합산 (연결별 구분 불가)" samples={throughputSeries} merged unavailable={unreadable} />
        )}
        <div className="grid grid-cols-1 lg:grid-cols-2 gap-3 items-start">
          <div className="space-y-3 min-w-0">
            <FeedKpiCard title="시세 (공개 연결)" kind="market" feed={market}>
              {perFeed ? <ThroughputLane label="시세" samples={perFeed.market} unavailable={unreadable} /> : null}
              <AutoReconnectNote feed={market} />
            </FeedKpiCard>
            <SubscriptionReadinessTable subscriptions={subscriptions} unavailable={unreadable} />
            {subscriptions.some((s) => !s.ready) ? (
              <button
                type="button"
                onClick={() => setWorkspace('activity')}
                className="self-start px-2 py-1 rounded badge-warn text-caption font-medium hover:opacity-90"
              >
                일부 마켓 복구 대기 중 → 실거래에서 세션 확인
              </button>
            ) : null}
          </div>
          <div className="space-y-3 min-w-0">
            <FeedKpiCard title="계좌 (비공개 연결)" kind="account" feed={priv}>
              {perFeed ? <ThroughputLane label="계좌" samples={perFeed.account} unavailable={unreadable} /> : null}
              <div className="pt-2 border-t border-[var(--border)] space-y-1.5">
                <RestartButton
                  disabled={!client || authExpired || restarting || priv?.state === 'UNAVAILABLE'}
                  restarting={restarting}
                  cooldownUntilMs={cooldownUntilMs}
                  onClick={() => void restart()}
                  className={actionButton}
                />
                {restartProgress ? (
                  <p role="status" className="text-caption text-[var(--primary)]">{restartProgress}</p>
                ) : null}
              </div>
            </FeedKpiCard>
            <ReconnectHistory reconnects={recentReconnects} unavailable={unreadable} />
          </div>
        </div>
      </div>
    </section>
  );
}
