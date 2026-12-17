import { useEffect, useRef, type Dispatch, type SetStateAction } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import type { RealtimeStatus } from '@/lib/contracts';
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
            void queryClient.invalidateQueries({ queryKey: ['automation-dashboard'] });
            void queryClient.invalidateQueries({ queryKey: ['live-ops-bundle'] });
            void queryClient.invalidateQueries({ queryKey: ['paper-sessions'] });
          }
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
