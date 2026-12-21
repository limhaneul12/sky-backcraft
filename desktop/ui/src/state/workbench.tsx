import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import type { DesktopBootstrapDto, RealtimeStatus, RuntimeStatusDto } from '@/lib/contracts';
import { McpDesktopClient } from '@/lib/api';
import type { SseConnectionPhase, StreamHealth } from '@/lib/sse';
import {
  getDesktopBootstrap,
  isTauriEnvironment,
  normalizeBaseUrl,
  type TransportMode,
} from '@/lib/tauri';
import type { EvidenceRecord } from './workbench/evidence';
import {
  RAIL_MODE_STORAGE_KEY,
  WORKSPACE_META,
  readStoredRailMode,
  writeStoredRailMode,
  type RailMode,
  type WorkspaceId,
} from './workbench/layout';
import {
  REALTIME_FALLBACK_POLL_MS,
  areThroughputBucketsEqual,
  deriveThroughputBucketsByFeed,
  deriveThroughputSeriesFromStatus,
  isRealtimeChannelDisconnected,
  isRealtimeStatusDisconnected,
  type ThroughputBucket,
} from './workbench/realtimeSeries';
import { useRealtimeSubscription } from './workbench/useRealtimeSubscription';
import { useToasts, type ToastNotice } from './workbench/useToasts';

export type { StreamHealth, WorkspaceId, ThroughputBucket };
export type { EvidenceDecisionData, EvidenceRecord } from './workbench/evidence';
export {
  RAIL_MODE_STORAGE_KEY,
  REALTIME_FALLBACK_POLL_MS,
  WORKSPACE_META,
  deriveThroughputBucketsByFeed,
  deriveThroughputSeriesFromStatus,
  isRealtimeChannelDisconnected,
  isRealtimeStatusDisconnected,
};

export interface WorkbenchContextValue {
  // Transport & host
  transportMode: TransportMode;
  bootstrap: DesktopBootstrapDto | null;
  runtimeStatus: RuntimeStatusDto | null;
  bootstrapError: string | null;
  client: McpDesktopClient | null;
  refreshBootstrap: () => Promise<void>;
  connectStandalone: (baseUrl: string, token: string) => void;
  disconnectStandalone: () => void;

  // Navigation & layout
  workspace: WorkspaceId;
  setWorkspace: (id: WorkspaceId) => void;
  theme: 'dark' | 'light';
  toggleTheme: () => void;
  balanceMasked: boolean;
  toggleBalanceMasked: () => void;
  railMode: RailMode;
  toggleRail: () => void;
  inspectorOpen: boolean;
  setInspectorOpen: React.Dispatch<React.SetStateAction<boolean>>;

  // Modals
  commandPaletteOpen: boolean;
  setCommandPaletteOpen: React.Dispatch<React.SetStateAction<boolean>>;
  liveSendModalOpen: boolean;
  setLiveSendModalOpen: React.Dispatch<React.SetStateAction<boolean>>;
  estopModalOpen: boolean;
  setEstopModalOpen: React.Dispatch<React.SetStateAction<boolean>>;

  // Evidence Inspector
  evidence: EvidenceRecord | null;
  inspectEvidence: (record: EvidenceRecord, openInspector?: boolean) => void;

  // Realtime SSE health
  ssePhase: SseConnectionPhase;
  streamHealth: StreamHealth;
  lastStreamEventAtMs: number | null;
  authExpired: boolean;
  sseDetail: string | null;
  realtimeStatus: RealtimeStatus | null;
  throughputSeries: ThroughputBucket[];

  // Cross-workspace deep link selection
  focusedRunId: string | null;
  setFocusedRunId: (runId: string | null) => void;
  focusedPolicyId: string | null;
  setFocusedPolicyId: (policyId: string | null) => void;
  focusedSessionId: string | null;
  setFocusedSessionId: (sessionId: string | null) => void;

  // Toast
  toasts: ToastNotice[];
  pushToast: (message: string, tone?: ToastNotice['tone']) => void;
  dismissToast: (id: number) => void;
}

const WorkbenchContext = createContext<WorkbenchContextValue | null>(null);

const STARTING_BOOTSTRAP_POLL_MS = 500;
// Allow the host's 60 s readiness watchdog to report a terminal result.
const STARTING_BOOTSTRAP_LIMIT = 130;
const INITIAL_BOOTSTRAP_LIMIT = 10;

function runtimeIsReady(status: RuntimeStatusDto): boolean {
  return status.state === 'running' || status.state === 'READY';
}


export interface WorkbenchProviderProps {
  children: React.ReactNode;
  initialClient?: McpDesktopClient | null;
  initialTransportMode?: TransportMode;
  initialWorkspace?: WorkspaceId;
  initialRealtimeStatus?: RealtimeStatus | null;
  /** Start with KRW amounts hidden. Off by default (owner decision 2026-12-19). */
  initialBalanceMasked?: boolean;
  disableAutoBootstrap?: boolean;
  /** Optional dependency injection hooks for deterministic lifecycle unit tests. */
  bootstrapLoader?: () => Promise<DesktopBootstrapDto>;
  sseFetchFn?: typeof fetch;
  clientFetchFn?: typeof fetch;
}

export function WorkbenchProvider({
  children,
  initialClient = null,
  initialTransportMode,
  initialWorkspace = 'now',
  initialRealtimeStatus = null,
  initialBalanceMasked = false,
  disableAutoBootstrap = false,
  bootstrapLoader,
  sseFetchFn,
  clientFetchFn,
}: WorkbenchProviderProps) {
  const queryClient = useQueryClient();

  const [transportMode, setTransportMode] = useState<TransportMode>(
    initialTransportMode ?? (initialClient ? 'STANDALONE_CONNECTED' : 'OFFLINE_DISCONNECTED'),
  );
  const [bootstrap, setBootstrap] = useState<DesktopBootstrapDto | null>(null);
  const [runtimeStatus, setRuntimeStatus] = useState<RuntimeStatusDto | null>(null);
  const [bootstrapError, setBootstrapError] = useState<string | null>(null);
  const [hostEventsUnavailable, setHostEventsUnavailable] = useState(false);
  const [client, setClient] = useState<McpDesktopClient | null>(initialClient);

  const [workspace, setWorkspace] = useState<WorkspaceId>(initialWorkspace);
  // Dark unless the host page already asked for light (the fixtures page does, for captures).
  const [theme, setTheme] = useState<'dark' | 'light'>(() =>
    typeof document !== 'undefined' && document.documentElement.dataset.theme === 'light' ? 'light' : 'dark',
  );
  // Owner decision 2026-12-19: amounts are visible on open; the rail toggle still masks them.
  const [balanceMasked, setBalanceMasked] = useState<boolean>(initialBalanceMasked);

  // The rail starts expanded at every window width; only an explicit toggle changes it, and
  // that choice is remembered.
  const [railMode, setRailMode] = useState<RailMode>(() => readStoredRailMode() ?? 'expanded');

  const [inspectorOpen, setInspectorOpen] = useState<boolean>(false);

  const [commandPaletteOpen, setCommandPaletteOpen] = useState<boolean>(false);
  const [liveSendModalOpen, setLiveSendModalOpen] = useState<boolean>(false);
  const [estopModalOpen, setEstopModalOpen] = useState<boolean>(false);

  const [evidence, setEvidence] = useState<EvidenceRecord | null>(null);
  const [ssePhase, setSsePhase] = useState<SseConnectionPhase>('DISCONNECTED');
  const [lastStreamEventAtMs, setLastStreamEventAtMs] = useState<number | null>(null);
  const [authExpired, setAuthExpired] = useState<boolean>(false);
  const [sseDetail, setSseDetail] = useState<string | null>(null);
  const [realtimeStatus, setRealtimeStatus] = useState<RealtimeStatus | null>(initialRealtimeStatus);
  const [throughputSeries, setThroughputSeries] = useState<ThroughputBucket[]>(() =>
    deriveThroughputSeriesFromStatus(initialRealtimeStatus) ?? [],
  );

  const [focusedRunId, setFocusedRunId] = useState<string | null>(null);
  const [focusedPolicyId, setFocusedPolicyId] = useState<string | null>(null);
  const [focusedSessionId, setFocusedSessionId] = useState<string | null>(null);

  const { toasts, pushToast, dismissToast } = useToasts();
  const lastRealtimeStatusRef = useRef<RealtimeStatus | null>(initialRealtimeStatus);

  // Bootstrap lifecycle refs: 1) single-flight promise, 2) monotonic sequence counter, 3) credential value
  // equality. Guard 4 (one retry per expired token) lives in useRealtimeSubscription.
  const inFlightBootstrapRef = useRef<Promise<void> | null>(null);
  const bootstrapSeqRef = useRef<number>(0);
  const runtimeRevisionRef = useRef(0);
  const activeCredentialsRef = useRef<{ baseUrl: string; token: string; dataRoot?: string | null } | null>(
    initialClient
      ? {
          baseUrl: normalizeBaseUrl(initialClient.getBaseUrl()),
          token: initialClient.getToken().trim(),
        }
      : null,
  );

  const toggleTheme = useCallback(() => {
    setTheme((prev) => (prev === 'dark' ? 'light' : 'dark'));
  }, []);

  useEffect(() => {
    if (typeof document !== 'undefined') {
      document.documentElement.setAttribute('data-theme', theme);
    }
  }, [theme]);

  const toggleBalanceMasked = useCallback(() => {
    setBalanceMasked((prev) => !prev);
  }, []);

  const toggleRail = useCallback(() => {
    setRailMode((prev) => {
      const next: RailMode = prev === 'expanded' ? 'collapsed' : 'expanded';
      writeStoredRailMode(next);
      return next;
    });
  }, []);

  const inspectEvidence = useCallback((record: EvidenceRecord, openInspector = false) => {
    setEvidence(record);
    if (openInspector) {
      setInspectorOpen(true);
    }
  }, []);

  const recordRealtimeObservation = useCallback((status: RealtimeStatus) => {
    const prevStatus = lastRealtimeStatusRef.current;
    const sameObservation =
      prevStatus !== null &&
      prevStatus.observed_at_utc === status.observed_at_utc &&
      prevStatus.market.state === status.market.state &&
      prevStatus.private.state === status.private.state;
    lastRealtimeStatusRef.current = status;

    setRealtimeStatus((prev) =>
      sameObservation && prev !== null && JSON.stringify(prev) === JSON.stringify(status)
        ? prev
        : status,
    );

    const backendSeries = deriveThroughputSeriesFromStatus(status);
    if (backendSeries) {
      setThroughputSeries((prev) =>
        areThroughputBucketsEqual(prev, backendSeries) ? prev : backendSeries,
      );
      return;
    }
    if (sameObservation) {
      return;
    }
    const marketEvents60s = status.market.events_last_60s ?? 0;
    const privateEvents60s = status.private.events_last_60s ?? 0;
    const disconnected = isRealtimeStatusDisconnected(status);
    setThroughputSeries((prev) => [
      ...prev.slice(-29),
      {
        atUtc: status.observed_at_utc,
        eventsPerMin: marketEvents60s + privateEvents60s,
        disconnected,
      },
    ]);
  }, []);

  const retireDesktopClient = useCallback(() => {
    if (activeCredentialsRef.current) {
      // Query keys can share an old port even when the host token or database changed.
      // Removing the reads aborts their signals without replaying or dropping mutations.
      queryClient.removeQueries();
      activeCredentialsRef.current = null;
      lastRealtimeStatusRef.current = null;
      setClient(null);
      setAuthExpired(false);
      setRealtimeStatus(null);
      setThroughputSeries([]);
      setLastStreamEventAtMs(null);
      setSsePhase('DISCONNECTED');
      setSseDetail(null);
      setEvidence(null);
      setFocusedPolicyId(null);
      setFocusedRunId(null);
      setFocusedSessionId(null);
    }
    setTransportMode('OFFLINE_DISCONNECTED');
  }, [queryClient]);

  const refreshBootstrap = useCallback((): Promise<void> => {
    // Guard 1: Single-flight coalescing
    if (inFlightBootstrapRef.current) {
      return inFlightBootstrapRef.current;
    }

    const loader = bootstrapLoader ?? (isTauriEnvironment() ? getDesktopBootstrap : null);
    if (!loader) {
      setTransportMode((prev) => (prev === 'STANDALONE_CONNECTED' ? prev : 'OFFLINE_DISCONNECTED'));
      setBootstrapError(null);
      return Promise.resolve();
    }

    // Guard 2: Monotonic sequence number so late responses are discarded
    const seq = ++bootstrapSeqRef.current;

    let runPromise: Promise<void> | null = null;
    runPromise = (async () => {
      try {
        // A ready/stop event may arrive while an earlier snapshot is in flight.
        // Coalesce the events, then load once more instead of publishing stale state.
        let dto: DesktopBootstrapDto;
        while (true) {
          const revision = runtimeRevisionRef.current;
          try {
            dto = await loader();
          } catch (error) {
            if (seq === bootstrapSeqRef.current && revision !== runtimeRevisionRef.current) continue;
            throw error;
          }
          if (seq !== bootstrapSeqRef.current) return;
          if (revision === runtimeRevisionRef.current) break;
        }
        setBootstrap(dto);
        setRuntimeStatus(dto.runtime);
        // The stored host flag is always true (settings save hard-codes it), so it
        // must not override the visible-by-default decision of 2026-12-19.
        setBootstrapError(null);

        const nextBaseUrl = dto.desktopBaseUrl ? normalizeBaseUrl(dto.desktopBaseUrl) : '';
        const nextToken = dto.desktopToken ? dto.desktopToken.trim() : '';

        if (runtimeIsReady(dto.runtime) && nextBaseUrl && nextToken) {
          const current = activeCredentialsRef.current;
          const dataRoot = dto.runtime.dataRoot;
          if (
            !current ||
            current.baseUrl !== nextBaseUrl ||
            current.token !== nextToken ||
            current.dataRoot !== dataRoot
          ) {
            if (current) retireDesktopClient();
            activeCredentialsRef.current = { baseUrl: nextBaseUrl, token: nextToken, dataRoot };
            setAuthExpired(false);
            setClient(
              new McpDesktopClient({
                baseUrl: nextBaseUrl,
                token: nextToken,
                fetchFn: clientFetchFn,
              }),
            );
          }
          setTransportMode('TAURI_CONNECTED');
        } else {
          retireDesktopClient();
        }
      } catch (err) {
        if (seq !== bootstrapSeqRef.current) {
          return;
        }
        const msg = err instanceof Error ? err.message : 'Tauri bootstrap failed';
        setBootstrapError(msg);
        retireDesktopClient();
      } finally {
        if (inFlightBootstrapRef.current === runPromise) {
          inFlightBootstrapRef.current = null;
        }
      }
    })();

    inFlightBootstrapRef.current = runPromise;
    return runPromise;
  }, [bootstrapLoader, clientFetchFn, retireDesktopClient]);

  const connectStandalone = useCallback(
    (baseUrl: string, token: string) => {
      const normalized = normalizeBaseUrl(baseUrl);
      if (!normalized) {
        pushToast('유효한 로컬 Desktop URL을 입력하십시오.', 'err');
        return;
      }
      const trimmedToken = token.trim();
      bootstrapSeqRef.current += 1;
      inFlightBootstrapRef.current = null;
      const current = activeCredentialsRef.current;
      if (!current || current.baseUrl !== normalized || current.token !== trimmedToken) {
        activeCredentialsRef.current = { baseUrl: normalized, token: trimmedToken };
        setClient(
          new McpDesktopClient({
            baseUrl: normalized,
            token: trimmedToken,
            fetchFn: clientFetchFn,
          }),
        );
      }
      setAuthExpired(false);
      setTransportMode('STANDALONE_CONNECTED');
      setBootstrapError(null);
      pushToast(`Standalone Desktop 루프백 연결됨: ${normalized}`, 'ok');
    },
    [clientFetchFn, pushToast],
  );

  const disconnectStandalone = useCallback(() => {
    bootstrapSeqRef.current += 1;
    inFlightBootstrapRef.current = null;
    activeCredentialsRef.current = null;
    lastRealtimeStatusRef.current = null;
    setClient(null);
    setAuthExpired(false);
    setLastStreamEventAtMs(null);
    setTransportMode('OFFLINE_DISCONNECTED');
    setRealtimeStatus(null);
    setThroughputSeries([]);
    setSsePhase('DISCONNECTED');
    queryClient.clear();
    pushToast('Desktop 연결이 해제되었습니다.', 'info');
  }, [pushToast, queryClient]);


  useEffect(() => {
    return () => {
      bootstrapSeqRef.current += 1;
      inFlightBootstrapRef.current = null;
    };
  }, []);

  // A host without event delivery can still report Stopped before the autostart
  // thread runs. Retry metadata for a short grace period, including IPC failures.
  // A Starting snapshot keeps its original watchdog budget across failed reads.
  const bootstrapPollLimit = bootstrap?.runtime.state === 'starting'
    ? STARTING_BOOTSTRAP_LIMIT
    : bootstrapError !== null || (hostEventsUnavailable && bootstrap?.runtime.state === 'stopped')
      ? INITIAL_BOOTSTRAP_LIMIT
      : 0;
  useEffect(() => {
    if (disableAutoBootstrap || !bootstrapPollLimit || transportMode === 'STANDALONE_CONNECTED') return;
    let remaining = bootstrapPollLimit;
    const timer = window.setInterval(() => {
      if (--remaining === 0) window.clearInterval(timer);
      void refreshBootstrap();
    }, STARTING_BOOTSTRAP_POLL_MS);
    return () => window.clearInterval(timer);
  }, [bootstrapPollLimit, disableAutoBootstrap, refreshBootstrap, transportMode]);

  // Subscribe before the first snapshot so no host transition can fall between them.
  useEffect(() => {
    if (disableAutoBootstrap) return;
    if (!isTauriEnvironment()) {
      if (!initialClient) void refreshBootstrap();
      return;
    }
    let unlisten: (() => void) | null = null;
    let disposed = false;
    void (async () => {
      try {
        const events = await import('@tauri-apps/api/event');
        const stop = await events.listen<RuntimeStatusDto>('runtime-status-changed', (evt) => {
          if (disposed) return;
          runtimeRevisionRef.current += 1;
          if (!runtimeIsReady(evt.payload)) retireDesktopClient();
          setRuntimeStatus(evt.payload);
          void refreshBootstrap();
        });
        if (disposed) {
          stop();
        } else {
          unlisten = stop;
          setHostEventsUnavailable(false);
        }
      } catch {
        if (!disposed) setHostEventsUnavailable(true);
      }
      if (!disposed && !initialClient) void refreshBootstrap();
    })();
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [disableAutoBootstrap, initialClient, refreshBootstrap, retireDesktopClient]);

  useRealtimeSubscription({
    client,
    enabled: Boolean(client) && (!disableAutoBootstrap || Boolean(sseFetchFn)),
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
  });

  // Global keyboard shortcuts: ⌘K Command Palette, ⌘I Inspector Toggle, Escape closes modals
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.repeat) return;
      const meta = event.metaKey || event.ctrlKey;
      if (meta && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        setCommandPaletteOpen((prev) => !prev);
      } else if (meta && event.key.toLowerCase() === 'i') {
        event.preventDefault();
        setInspectorOpen((prev) => !prev);
      } else if (event.key === 'Escape') {
        setCommandPaletteOpen(false);
        setLiveSendModalOpen(false);
        setEstopModalOpen(false);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, []);

  const value = useMemo<WorkbenchContextValue>(
    () => ({
      transportMode,
      bootstrap,
      runtimeStatus,
      bootstrapError,
      client,
      refreshBootstrap,
      connectStandalone,
      disconnectStandalone,
      workspace,
      setWorkspace,
      theme,
      toggleTheme,
      balanceMasked,
      toggleBalanceMasked,
      railMode,
      toggleRail,
      inspectorOpen,
      setInspectorOpen,
      commandPaletteOpen,
      setCommandPaletteOpen,
      liveSendModalOpen,
      setLiveSendModalOpen,
      estopModalOpen,
      setEstopModalOpen,
      evidence,
      inspectEvidence,
      ssePhase,
      streamHealth: ssePhase,
      lastStreamEventAtMs,
      authExpired,
      sseDetail,
      realtimeStatus,
      throughputSeries,
      focusedRunId,
      setFocusedRunId,
      focusedPolicyId,
      setFocusedPolicyId,
      focusedSessionId,
      setFocusedSessionId,
      toasts,
      pushToast,
      dismissToast,
    }),
    [
      transportMode,
      bootstrap,
      runtimeStatus,
      bootstrapError,
      client,
      refreshBootstrap,
      connectStandalone,
      disconnectStandalone,
      workspace,
      theme,
      toggleTheme,
      balanceMasked,
      toggleBalanceMasked,
      railMode,
      toggleRail,
      inspectorOpen,
      commandPaletteOpen,
      liveSendModalOpen,
      estopModalOpen,
      evidence,
      inspectEvidence,
      ssePhase,
      lastStreamEventAtMs,
      authExpired,
      sseDetail,
      realtimeStatus,
      throughputSeries,
      focusedRunId,
      focusedPolicyId,
      focusedSessionId,
      toasts,
      pushToast,
      dismissToast,
    ],
  );

  return <WorkbenchContext.Provider value={value}>{children}</WorkbenchContext.Provider>;
}

export function useWorkbench(): WorkbenchContextValue {
  const ctx = useContext(WorkbenchContext);
  if (!ctx) {
    throw new Error('useWorkbench must be used inside WorkbenchProvider');
  }
  return ctx;
}

