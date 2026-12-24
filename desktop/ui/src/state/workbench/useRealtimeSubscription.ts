import { useEffect, useRef, type Dispatch, type SetStateAction } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import type { RealtimeFeedStatus, RealtimeStatus } from '@/lib/contracts';
import type { McpDesktopClient } from '@/lib/api';
import { DesktopRealtimeSseClient, type SseConnectionPhase } from '@/lib/sse';
import { normalizeBaseUrl } from '@/lib/tauri';
import { REALTIME_FALLBACK_POLL_MS } from './realtimeSeries';
import type { ToastNotice } from './useToasts';

interface RealtimeSubscriptionOptions {
  client: McpDesktopClient | null;
  enabled: boolean;
  sseFetchFn: typeof fetch | undefined;
  ssePhase: SseConnectionPhase;
  authExpired: boolean;
  recordRealtimeObservation: (status: RealtimeStatus) => void;
  refreshBootstrap: () => Promise<void>;
  pushToast: (message: string, tone?: ToastNotice['tone']) => void;
  setLastStreamEventAtMs: Dispatch<SetStateAction<number | null>>;
  setSsePhase: Dispatch<SetStateAction<SseConnectionPhase>>;
  setSseDetail: Dispatch<SetStateAction<string | null>>;
  setAuthExpired: Dispatch<SetStateAction<boolean>>;
}

/** The fields of the server's `same_feed_health`; traffic counters and clocks are left out. */
function feedHealthKey(feed: RealtimeFeedStatus) {
  return [
    feed.state,
    feed.failure_code,
    feed.connection_count,
    feed.subscription_count,
    feed.last_reconciled_at_utc,
    feed.reconnect_count,
    feed.dropped_messages,
    feed.ready_for_decisions,
    feed.disconnect_count,
    feed.last_disconnected_at_utc,
    feed.last_reconnect_duration_ms,
    feed.total_downtime_ms,
    feed.recent_reconnects,
    feed.readiness_blockers,
    feed.retry,
    feed.subscription_readiness?.map((sub) => [
      sub.market,
      sub.interval,
      sub.ready,
      sub.blockers,
      sub.pending_rest_confirmation,
      sub.revision_snapshot_count,
      sub.last_revision_open_time_utc,
      sub.confirmed_provider_absence_spans,
      sub.provider_recovery_progress,
    ]),
  ];
}

/** The authenticated SSE stream and its `realtimeStatus()` polling fallback; both stop with the client. */
export function useRealtimeSubscription({
  client,
  enabled,
  sseFetchFn,
  ssePhase,
  authExpired,
  recordRealtimeObservation,
  refreshBootstrap,
  pushToast,
  setLastStreamEventAtMs,
  setSsePhase,
  setSseDetail,
  setAuthExpired,
}: RealtimeSubscriptionOptions): void {
  const queryClient = useQueryClient();
  const retriedExpiredTokensRef = useRef<Set<string>>(new Set());

  // Authenticated SSE Realtime Subscription with 20s/35s watchdog & 1-per-token auth retry
  useEffect(() => {
    if (!client || !enabled) {
      return;
    }
    const baseUrl = normalizeBaseUrl(client.getBaseUrl());
    const token = client.getToken().trim();
    if (!baseUrl) return;

    let cancelled = false;
    let lastHealthKey = '';
    const probeSingleStatus = async () => {
      try {
        const status = await client.realtimeStatus();
        if (!cancelled) {
          recordRealtimeObservation(status);
        }
      } catch {
        // Keep last observed status if one-shot probe fails
      }
    };

    const sse = new DesktopRealtimeSseClient({
      baseUrl,
      token,
      fetchFn: sseFetchFn,
      callbacks: {
        onStatus: (status, eventType) => {
          if (cancelled) return;
          recordRealtimeObservation(status);
          if (eventType === 'status') {
            void queryClient.invalidateQueries({ queryKey: ['realtime-status'] });
          }
          // Session reads re-verify on the single storage thread, so the heartbeat does not refetch
          // them. The server opens every (re)connection with a `snapshot`.
          const healthKey = JSON.stringify([feedHealthKey(status.market), feedHealthKey(status.private)]);
          if (eventType === 'snapshot' || healthKey !== lastHealthKey) {
            void queryClient.invalidateQueries({ queryKey: ['live-ops-bundle'] });
            void queryClient.invalidateQueries({ queryKey: ['paper-sessions'] });
          }
          lastHealthKey = healthKey;
        },
        onActivity: (tsMs) => {
          if (cancelled) return;
          setLastStreamEventAtMs((prev) => (prev === tsMs ? prev : tsMs));
        },
        onWatchdogTimeout: () => {
          if (cancelled) return;
          // > 35s idle abort -> single realtimeStatus() probe alongside RECONNECTING
          void probeSingleStatus();
        },
        onPhaseChange: (phase, detail) => {
          if (cancelled) return;
          const nextDetail = detail ?? null;
          setSsePhase((prev) => (prev === phase ? prev : phase));
          setSseDetail((prev) => (prev === nextDetail ? prev : nextDetail));
          if (phase === 'OPEN') {
            setAuthExpired((prev) => (prev ? false : prev));
          }
        },
        onAuthExpired: () => {
          if (cancelled) return;
          setAuthExpired((prev) => (prev ? prev : true));
          const tokenKey = `${baseUrl}::${token}`;
          // Guard 4: Retry bootstrap at most ONCE per expired token
          if (!retriedExpiredTokensRef.current.has(tokenKey)) {
            retriedExpiredTokensRef.current.add(tokenKey);
            void refreshBootstrap();
          }
          pushToast('실시간 스트림 인증이 만료되었습니다. 런타임 상태를 확인하십시오.', 'err');
        },
      },
    });
    sse.start();
    return () => {
      cancelled = true;
      sse.stop();
    };
  }, [
    client,
    pushToast,
    queryClient,
    enabled,
    recordRealtimeObservation,
    refreshBootstrap,
    sseFetchFn,
  ]);

  // Fallback 10s realtimeStatus polling ONLY when stream is NOT OPEN and NOT AUTH_EXPIRED
  useEffect(() => {
    if (!client || !enabled) {
      return;
    }
    if (ssePhase === 'OPEN' || ssePhase === 'AUTH_EXPIRED' || authExpired) {
      return;
    }
    let cancelled = false;
    const sample = async () => {
      try {
        const status = await client.realtimeStatus();
        if (cancelled) return;
        recordRealtimeObservation(status);
      } catch {
        // Keep last observed status if transient fallback poll fails
      }
    };
    const timer = window.setInterval(() => {
      void sample();
    }, REALTIME_FALLBACK_POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [authExpired, client, enabled, recordRealtimeObservation, ssePhase]);
}
