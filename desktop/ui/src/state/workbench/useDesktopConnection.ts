import { useCallback, useEffect, useRef, useState, type Dispatch, type MutableRefObject, type SetStateAction } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import type { DesktopBootstrapDto, RuntimeStatusDto } from '@/lib/contracts';
import { McpDesktopClient } from '@/lib/api';
import { getDesktopBootstrap, isTauriEnvironment, normalizeBaseUrl, type TransportMode } from '@/lib/tauri';
import { runtimeIsReady } from './useRuntimeReadiness';
import type { ToastNotice } from './useToasts';

interface DesktopConnectionOptions {
  initialClient: McpDesktopClient | null;
  initialTransportMode: TransportMode | undefined;
  bootstrapLoader: (() => Promise<DesktopBootstrapDto>) | undefined;
  clientFetchFn: typeof fetch | undefined;
  pushToast: (message: string, tone?: ToastNotice['tone']) => void;
  setAuthExpired: Dispatch<SetStateAction<boolean>>;
  /** Clears what belonged to a retired client. Must be stable: the bootstrap callbacks depend on it. */
  onClientRetired: () => void;
  /** Clears the stream state when the operator disconnects. Must be stable. */
  onStandaloneDisconnected: () => void;
}

interface Credentials {
  baseUrl: string;
  token: string;
  dataRoot?: string | null;
}

/**
 * Loads the bootstrap. A ready/stop event may arrive while an earlier snapshot is in flight: the
 * events are coalesced and it loads once more instead of publishing stale state. `null` when a
 * newer refresh has taken over.
 */
async function loadLatestBootstrap(
  loader: () => Promise<DesktopBootstrapDto>,
  seq: number,
  seqRef: MutableRefObject<number>,
  revisionRef: MutableRefObject<number>,
): Promise<DesktopBootstrapDto | null> {
  while (true) {
    const revision = revisionRef.current;
    let dto: DesktopBootstrapDto;
    try {
      dto = await loader();
    } catch (error) {
      if (seq === seqRef.current && revision !== revisionRef.current) continue;
      throw error;
    }
    if (seq !== seqRef.current) return null;
    if (revision === revisionRef.current) return dto;
  }
}

/** The credentials a ready runtime publishes, or null when it is not ready or publishes none. */
function readyCredentials(dto: DesktopBootstrapDto): Credentials | null {
  const baseUrl = dto.desktopBaseUrl ? normalizeBaseUrl(dto.desktopBaseUrl) : '';
  const token = dto.desktopToken ? dto.desktopToken.trim() : '';
  return runtimeIsReady(dto.runtime) && baseUrl && token ? { baseUrl, token, dataRoot: dto.runtime.dataRoot } : null;
}

function sameCredentials(current: Credentials | null, next: Credentials): boolean {
  return current !== null && current.baseUrl === next.baseUrl && current.token === next.token && current.dataRoot === next.dataRoot;
}

/**
 * The desktop client and where it comes from: the host bootstrap (single-flight, sequenced, keyed
 * by credential value) or a standalone loopback connection, and its retirement when either ends.
 */
export function useDesktopConnection({
  initialClient,
  initialTransportMode,
  bootstrapLoader,
  clientFetchFn,
  pushToast,
  setAuthExpired,
  onClientRetired,
  onStandaloneDisconnected,
}: DesktopConnectionOptions) {
  const queryClient = useQueryClient();

  const [transportMode, setTransportMode] = useState<TransportMode>(
    initialTransportMode ?? (initialClient ? 'STANDALONE_CONNECTED' : 'OFFLINE_DISCONNECTED'),
  );
  const [bootstrap, setBootstrap] = useState<DesktopBootstrapDto | null>(null);
  const [runtimeStatus, setRuntimeStatus] = useState<RuntimeStatusDto | null>(null);
  const [bootstrapError, setBootstrapError] = useState<string | null>(null);
  const [client, setClient] = useState<McpDesktopClient | null>(initialClient);

  // Bootstrap lifecycle refs: 1) single-flight promise, 2) monotonic sequence counter, 3) credential value
  // equality. Guard 4 (one retry per expired token) lives in useRealtimeSubscription.
  const inFlightBootstrapRef = useRef<Promise<void> | null>(null);
  const bootstrapSeqRef = useRef<number>(0);
  const runtimeRevisionRef = useRef(0);
  const activeCredentialsRef = useRef<Credentials | null>(
    initialClient
      ? {
          baseUrl: normalizeBaseUrl(initialClient.getBaseUrl()),
          token: initialClient.getToken().trim(),
        }
      : null,
  );
  const retireDesktopClient = useCallback(() => {
    if (activeCredentialsRef.current) {
      // Query keys can share an old port even when the host token or database changed.
      // Removing the reads aborts their signals without replaying or dropping mutations.
      queryClient.removeQueries();
      activeCredentialsRef.current = null;
      setClient(null);
      onClientRetired();
    }
    setTransportMode('OFFLINE_DISCONNECTED');
  }, [onClientRetired, queryClient]);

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
        const dto = await loadLatestBootstrap(loader, seq, bootstrapSeqRef, runtimeRevisionRef);
        if (dto === null) return;
        setBootstrap(dto);
        setRuntimeStatus(dto.runtime);
        // The stored host flag is always true (settings save hard-codes it), so it
        // must not override the visible-by-default decision of 2026-12-19.
        setBootstrapError(null);

        const next = readyCredentials(dto);
        if (next) {
          const current = activeCredentialsRef.current;
          if (!sameCredentials(current, next)) {
            if (current) retireDesktopClient();
            activeCredentialsRef.current = next;
            setAuthExpired(false);
            setClient(new McpDesktopClient({ baseUrl: next.baseUrl, token: next.token, fetchFn: clientFetchFn }));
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
    setClient(null);
    onStandaloneDisconnected();
    setTransportMode('OFFLINE_DISCONNECTED');
    queryClient.clear();
    pushToast('Desktop 연결이 해제되었습니다.', 'info');
  }, [onStandaloneDisconnected, pushToast, queryClient]);

  useEffect(() => {
    return () => {
      bootstrapSeqRef.current += 1;
      inFlightBootstrapRef.current = null;
    };
  }, []);

  return {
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
  };
}
