import { useQuery } from '@tanstack/react-query';
import { RefreshCw, Wifi } from 'lucide-react';
import { QueryState } from '@/components/ui/QueryState';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import {
  accountFeedView,
  feedStateGlyph,
  feedStateLabel,
  feedStateTone,
  serverStreamView,
} from '@/lib/connection';
import { deriveThroughputBucketsByFeed, useWorkbench } from '@/state/workbench';
import { FeedKpiCard } from './FeedKpiCard';
import { ReconnectHistory, type StreamReconnect } from './ReconnectHistory';
import { SubscriptionReadinessTable } from './SubscriptionReadinessTable';
import { ThroughputLane } from './ThroughputLane';
import { RestartButton } from './RestartButton';
import { useRestartPrivateFeed } from './useRestartPrivateFeed';

const headerButton =
  'h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-50 inline-flex items-center gap-1 text-caption';

export function WebsocketWorkspace() {
  const {
    client,
    setWorkspace,
    realtimeStatus,
    streamHealth,
    authExpired,
    throughputSeries,
    pushToast,
  } = useWorkbench();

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
  const market = status?.market ?? null;
  const priv = status?.private ?? null;

  const { restart, restartProgress, restarting, cooldownUntilMs } = useRestartPrivateFeed({
    client,
    authExpired,
    status,
    pushToast,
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
          <Wifi className="w-3.5 h-3.5 text-[var(--primary)]" strokeWidth={1.6} />
          <h1 className="text-section font-semibold text-[var(--foreground)]">웹소켓</h1>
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
            disabled={!client || authExpired || restarting || pollRealtimeQuery.isFetching}
            onClick={() => void pollRealtimeQuery.refetch()}
            className={headerButton}
          >
            <RefreshCw className="w-3 h-3" strokeWidth={1.6} />
            <span>즉시 갱신</span>
          </button>
          <RestartButton
            disabled={!client || authExpired || restarting || priv?.state === 'UNAVAILABLE'}
            restarting={restarting}
            cooldownUntilMs={cooldownUntilMs}
            onClick={() => void restart()}
            className={headerButton}
          />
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
              <ThroughputLane label="시세·계좌 합산 (연결별 구분 불가)" samples={throughputSeries} merged />
            )}
          </div>

          <SubscriptionReadinessTable subscriptions={subscriptions} />
          {subscriptions.some((s) => !s.ready) ? (
            <button
              type="button"
              onClick={() => setWorkspace('live')}
              className="shrink-0 self-start px-2 py-1 rounded badge-warn text-caption font-medium hover:opacity-90"
            >
              일부 마켓 복구 대기 중 → 실투자에서 세션 점검
            </button>
          ) : null}
        </div>

        {/* Col 3: recent reconnects */}
        <ReconnectHistory reconnects={recentReconnects} />
      </div>
    </section>
  );
}
