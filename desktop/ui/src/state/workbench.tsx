import React, { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import type {
  DesktopBootstrapDto,
  PolicyConditionEvidence,
  PolicyConditionOutcome,
  PolicyConditionRole,
  PolicyConditionScope,
  PolicyRevision,
  PolicyRevisionRef,
  RealtimeConnectionState,
  RealtimeStatus,
  RealtimeThroughputSample,
  RuntimeStatusDto,
} from '@/lib/contracts';
import { McpDesktopClient } from '@/lib/api';
import {
  DesktopRealtimeSseClient,
  type SseConnectionPhase,
  type StreamHealth,
} from '@/lib/sse';
import {
  getDesktopBootstrap,
  isTauriEnvironment,
  normalizeBaseUrl,
  type TransportMode,
} from '@/lib/tauri';

export type { StreamHealth };
export type RailMode = 'expanded' | 'collapsed';
export type WorkspaceId = 'strategy' | 'paper' | 'live' | 'system';

/**
 * Single source of truth for realtime channel disconnection:
 * ERROR | STALE | RECOVERING are disconnected; IDLE is NOT disconnected.
 */
export function isRealtimeChannelDisconnected(
  state: RealtimeConnectionState | string | null | undefined,
): boolean {
  return state === 'ERROR' || state === 'STALE' || state === 'RECOVERING';
}

export function isRealtimeStatusDisconnected(status: RealtimeStatus | null | undefined): boolean {
  if (!status) return false;
  return (
    isRealtimeChannelDisconnected(status.market.state) ||
    isRealtimeChannelDisconnected(status.private.state)
  );
}

export interface DecisionConditionMappingEntry {
  displayName: string;
  role: PolicyConditionRole;
  roleLabel: string;
  tier: 1 | 2;
  expression: string | null;
  astPath: string;
  scope: PolicyConditionScope;
}

export interface DecisionOutcomeRawEntry {
  astPath: string;
  outcome: PolicyConditionOutcome;
  engineResult?: boolean | null;
}

export interface DecisionEvidenceRawEntry {
  astPath: string;
  evidence: PolicyConditionEvidence | null;
}

export interface DecisionPolicyRevisionSection {
  reference: PolicyRevisionRef | null;
  revision: PolicyRevision | null;
}

export interface DecisionIdentificationSection {
  intent_id: string;
  snapshot_digest: string | null;
  saved_fact_digest?: string | null;
  session_id?: string | null;
  market?: string | null;
  decision_time?: string | null;
}

export interface EvidenceDecisionData {
  /** 1. 표시 이름 ↔ 조건 원문 대응표 */
  conditionMappings: DecisionConditionMappingEntry[];
  /** 2. 판정 원문 */
  rawOutcomes: {
    strategy_action: string;
    constrained_action: string;
    execution_state: string;
    matched_rule_id: string | null;
    condition_trace_capture: string;
    conditions: DecisionOutcomeRawEntry[];
  };
  /** 3. 근거 원문 */
  rawEvidences: {
    conditions: DecisionEvidenceRawEntry[];
    reasons: Array<{ stage: string; code: string; label_ko: string }>;
  };
  /** 4. 정책 리비전 */
  policyRevision: DecisionPolicyRevisionSection;
  /** 5. 판단 식별 (intent_id, snapshot_digest) */
  identification: DecisionIdentificationSection;
}

export type DecisionEvidencePayload = EvidenceDecisionData;

export interface EvidenceRecord {
  kind: string;
  title: string;
  subtitle?: string;
  immutableIds?: Array<{ label: string; value: string }>;
  digests?: Array<{ label: string; value: string }>;
  f08Status?: { status: string; detail?: string } | null;
  costBreakdown?: Array<{ label: string; value: string; masked?: boolean }>;
  decision?: EvidenceDecisionData;
  rawJson: unknown;
}

export interface ThroughputBucket {
  atUtc: string;
  eventsPerMin: number;
  disconnected: boolean;
}

/**
 * Derives up to 30 ordered throughput samples from backend `throughput_history`
 * across market & private feeds (merging events/min and disconnect flags by timestamp).
 * Returns null when backend history is not populated on the status payload.
 */
export function deriveThroughputSeriesFromStatus(
  status: RealtimeStatus | null | undefined,
): ThroughputBucket[] | null {
  if (!status) return null;
  const marketHistory = status.market.throughput_history ?? [];
  const privateHistory = status.private.throughput_history ?? [];
  if (marketHistory.length === 0 && privateHistory.length === 0) {
    return null;
  }
  const byTimestamp = new Map<string, ThroughputBucket>();
  const addSamples = (samples: RealtimeThroughputSample[]) => {
    for (const sample of samples) {
      const existing = byTimestamp.get(sample.at_utc);
      if (existing) {
        existing.eventsPerMin += sample.events_per_min;
        existing.disconnected = existing.disconnected || sample.disconnected;
      } else {
        byTimestamp.set(sample.at_utc, {
          atUtc: sample.at_utc,
          eventsPerMin: sample.events_per_min,
          disconnected: sample.disconnected,
        });
      }
    }
  };
  addSamples(marketHistory);
  addSamples(privateHistory);
  return Array.from(byTimestamp.values())
    .sort((a, b) => a.atUtc.localeCompare(b.atUtc))
    .slice(-30);
}

/**
 * Each feed's own throughput samples, newest 30, with that feed's own `disconnected` flag.
 * Nothing is summed or OR-ed across feeds. Returns null when neither feed reports a history.
 */
export function deriveThroughputBucketsByFeed(
  status: RealtimeStatus | null | undefined,
): { market: ThroughputBucket[]; account: ThroughputBucket[] } | null {
  if (!status) return null;
  const toBuckets = (samples: RealtimeThroughputSample[] | undefined): ThroughputBucket[] =>
    [...(samples ?? [])]
      .sort((a, b) => a.at_utc.localeCompare(b.at_utc))
      .slice(-30)
      .map((sample) => ({
        atUtc: sample.at_utc,
        eventsPerMin: sample.events_per_min,
        disconnected: sample.disconnected,
      }));
  const market = toBuckets(status.market.throughput_history);
  const account = toBuckets(status.private.throughput_history);
  return market.length === 0 && account.length === 0 ? null : { market, account };
}

export interface ToastNotice {
  id: number;
  tone: 'info' | 'ok' | 'warn' | 'err';
  message: string;
}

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
  wsDrawerOpen: boolean;
  setWsDrawerOpen: React.Dispatch<React.SetStateAction<boolean>>;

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

export const WORKSPACE_META: Record<WorkspaceId, { label: string; authorityLabel: string }> = {
  strategy: { label: '전략 · 백테스트', authorityLabel: 'AI 리서치 관제' },
  paper: { label: '모의투자', authorityLabel: '실시간 WS · REST 복구' },
  live: { label: '실투자', authorityLabel: 'UPBIT 실계좌 LIVE' },
  system: { label: '서버 · 시스템', authorityLabel: 'MCP · 연결 · 저장소' },
};

export const RAIL_MODE_STORAGE_KEY = 'sky-backcraft.railMode';
export const REALTIME_FALLBACK_POLL_MS = 10_000;
const STARTING_BOOTSTRAP_POLL_MS = 500;
// Allow the host's 60 s readiness watchdog to report a terminal result.
const STARTING_BOOTSTRAP_LIMIT = 130;
const INITIAL_BOOTSTRAP_LIMIT = 10;

function runtimeIsReady(status: RuntimeStatusDto): boolean {
  return status.state === 'running' || status.state === 'READY';
}

function readStoredRailMode(): RailMode | null {
  if (typeof window === 'undefined') return null;
  try {
    const raw = window.localStorage.getItem(RAIL_MODE_STORAGE_KEY);
    return raw === 'expanded' || raw === 'collapsed' ? raw : null;
  } catch {
    return null;
  }
}

function writeStoredRailMode(mode: RailMode): void {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem(RAIL_MODE_STORAGE_KEY, mode);
  } catch {
    // Ignore storage quota / security errors
  }
}

export interface WorkbenchProviderProps {
  children: React.ReactNode;
  initialClient?: McpDesktopClient | null;
  initialTransportMode?: TransportMode;
  initialWorkspace?: WorkspaceId;
  initialRealtimeStatus?: RealtimeStatus | null;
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
  initialWorkspace = 'strategy',
  initialRealtimeStatus = null,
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
  const [theme, setTheme] = useState<'dark' | 'light'>('dark');
  // Strict Privacy Invariant: balance privacy masking defaults to ON.
  const [balanceMasked, setBalanceMasked] = useState<boolean>(true);

  // The rail starts expanded at every window width; only an explicit toggle changes it, and
  // that choice is remembered.
  const [railMode, setRailMode] = useState<RailMode>(() => readStoredRailMode() ?? 'expanded');

  const [inspectorOpen, setInspectorOpen] = useState<boolean>(false);
  const [wsDrawerOpen, setWsDrawerOpen] = useState<boolean>(false);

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

  const [toasts, setToasts] = useState<ToastNotice[]>([]);
  const toastIdRef = useRef(1);

  // 4-guard bootstrap lifecycle refs:
  // 1) single-flight promise, 2) monotonic sequence counter, 3) credential value equality, 4) 1 retry per expired token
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
  const retriedExpiredTokensRef = useRef<Set<string>>(new Set());

  const pushToast = useCallback((message: string, tone: ToastNotice['tone'] = 'info') => {
    const id = toastIdRef.current++;
    setToasts((prev) => [...prev.slice(-4), { id, tone, message }]);
    setTimeout(() => {
      setToasts((prev) => prev.filter((item) => item.id !== id));
    }, 5000);
  }, []);

  const dismissToast = useCallback((id: number) => {
    setToasts((prev) => prev.filter((item) => item.id !== id));
  }, []);

  const toggleTheme = useCallback(() => {
    setTheme((prev) => {
      const next = prev === 'dark' ? 'light' : 'dark';
      if (typeof document !== 'undefined') {
        document.documentElement.setAttribute('data-theme', next);
      }
      return next;
    });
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
    setRealtimeStatus(status);
    const backendSeries = deriveThroughputSeriesFromStatus(status);
    if (backendSeries) {
      setThroughputSeries(backendSeries);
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
        setBalanceMasked(dto.balancePrivacyMasked ?? true);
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
        pushToast('유효한 로컬 Desktop URL을 입력하세요.', 'err');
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

  const realtimeEnabled = Boolean(client) && (!disableAutoBootstrap || Boolean(sseFetchFn));

  // Authenticated SSE Realtime Subscription with 20s/35s watchdog & 1-per-token auth retry
  useEffect(() => {
    if (!client || !realtimeEnabled) {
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
          setLastStreamEventAtMs(tsMs);
        },
        onWatchdogTimeout: () => {
          if (cancelled) return;
          // > 35s idle abort -> single realtimeStatus() probe alongside RECONNECTING
          void probeSingleStatus();
        },
        onPhaseChange: (phase, detail) => {
          if (cancelled) return;
          setSsePhase(phase);
          setSseDetail(detail ?? null);
          if (phase === 'OPEN') {
            setAuthExpired(false);
          }
        },
        onAuthExpired: () => {
          if (cancelled) return;
          setAuthExpired(true);
          const tokenKey = `${baseUrl}::${token}`;
          // Guard 4: Retry bootstrap at most ONCE per expired token
          if (!retriedExpiredTokensRef.current.has(tokenKey)) {
            retriedExpiredTokensRef.current.add(tokenKey);
            void refreshBootstrap();
          }
          pushToast('실시간 스트림 인증이 만료되었습니다. 런타임 상태를 확인하세요.', 'err');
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
    realtimeEnabled,
    recordRealtimeObservation,
    refreshBootstrap,
    sseFetchFn,
  ]);

  // Fallback 10s realtimeStatus polling ONLY when stream is NOT OPEN and NOT AUTH_EXPIRED
  useEffect(() => {
    if (!client || !realtimeEnabled) {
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
  }, [authExpired, client, realtimeEnabled, recordRealtimeObservation, ssePhase]);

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
      wsDrawerOpen,
      setWsDrawerOpen,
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
      wsDrawerOpen,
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
