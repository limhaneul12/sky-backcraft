import React, { createContext, useCallback, useContext, useEffect, useMemo, useState } from 'react';
import type { DesktopBootstrapDto, RealtimeStatus, RuntimeStatusDto } from '@/lib/contracts';
import type { McpDesktopClient } from '@/lib/api';
import type { SseConnectionPhase, StreamHealth } from '@/lib/sse';
import type { TransportMode } from '@/lib/tauri';
import type { EvidenceRecord } from './workbench/evidence';
import {
  WORKSPACE_META,
  readStoredRailMode,
  writeStoredRailMode,
  type RailMode,
  type WorkspaceId,
} from './workbench/layout';
import {
  deriveThroughputBucketsByFeed,
  isRealtimeChannelDisconnected,
  isRealtimeStatusDisconnected,
  type ThroughputBucket,
} from './workbench/realtimeSeries';
import { useDesktopConnection } from './workbench/useDesktopConnection';
import { useRealtimeObservation } from './workbench/useRealtimeObservation';
import { useRealtimeSubscription } from './workbench/useRealtimeSubscription';
import { useRuntimeReadiness } from './workbench/useRuntimeReadiness';
import { useToasts, type ToastNotice } from './workbench/useToasts';

export type { StreamHealth, WorkspaceId, ThroughputBucket };
export type { EvidenceDecisionData, EvidenceRecord } from './workbench/evidence';
export {
  WORKSPACE_META,
  deriveThroughputBucketsByFeed,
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

  const [focusedRunId, setFocusedRunId] = useState<string | null>(null);
  const [focusedPolicyId, setFocusedPolicyId] = useState<string | null>(null);
  const [focusedSessionId, setFocusedSessionId] = useState<string | null>(null);

  const { toasts, pushToast, dismissToast } = useToasts();
  const { realtimeStatus, throughputSeries, recordRealtimeObservation, clearRealtimeObservation } =
    useRealtimeObservation(initialRealtimeStatus);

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

  // A retired client takes its stream, its observations and the selection made on its data with it.
  const resetForRetiredClient = useCallback(() => {
    clearRealtimeObservation();
    setAuthExpired(false);
    setLastStreamEventAtMs(null);
    setSsePhase('DISCONNECTED');
    setSseDetail(null);
    setEvidence(null);
    setFocusedPolicyId(null);
    setFocusedRunId(null);
    setFocusedSessionId(null);
  }, [clearRealtimeObservation]);

  const resetForDisconnect = useCallback(() => {
    clearRealtimeObservation();
    setAuthExpired(false);
    setLastStreamEventAtMs(null);
    setSsePhase('DISCONNECTED');
  }, [clearRealtimeObservation]);

  const {
    transportMode,
    bootstrap,
    runtimeStatus,
    setRuntimeStatus,
    bootstrapError,
    client,
    runtimeRevisionRef,
    retireDesktopClient,
    refreshBootstrap,
    connectStandalone,
    disconnectStandalone,
  } = useDesktopConnection({
    initialClient,
    initialTransportMode,
    bootstrapLoader,
    clientFetchFn,
    pushToast,
    setAuthExpired,
    onClientRetired: resetForRetiredClient,
    onStandaloneDisconnected: resetForDisconnect,
  });

  useRuntimeReadiness({
    bootstrap,
    bootstrapError,
    transportMode,
    disableAutoBootstrap,
    initialClient,
    refreshBootstrap,
    retireDesktopClient,
    runtimeRevisionRef,
    setRuntimeStatus,
  });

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
