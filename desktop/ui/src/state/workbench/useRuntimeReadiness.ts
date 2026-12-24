import { useEffect, useState, type Dispatch, type MutableRefObject, type SetStateAction } from 'react';
import type { McpDesktopClient } from '@/lib/api';
import type { DesktopBootstrapDto, RuntimeStatusDto } from '@/lib/contracts';
import { isTauriEnvironment, type TransportMode } from '@/lib/tauri';

const STARTING_BOOTSTRAP_POLL_MS = 500;
// Allow the host's 60 s readiness watchdog to report a terminal result.
const STARTING_BOOTSTRAP_LIMIT = 130;
const INITIAL_BOOTSTRAP_LIMIT = 10;

export function runtimeIsReady(status: RuntimeStatusDto): boolean {
  return status.state === 'running' || status.state === 'READY';
}

interface RuntimeReadinessOptions {
  bootstrap: DesktopBootstrapDto | null;
  bootstrapError: string | null;
  transportMode: TransportMode;
  disableAutoBootstrap: boolean;
  initialClient: McpDesktopClient | null;
  refreshBootstrap: () => Promise<void>;
  retireDesktopClient: () => void;
  runtimeRevisionRef: MutableRefObject<number>;
  setRuntimeStatus: Dispatch<SetStateAction<RuntimeStatusDto | null>>;
}

/** Re-reads the host bootstrap while the runtime starts, and follows the host's runtime-status events. */
export function useRuntimeReadiness({
  bootstrap,
  bootstrapError,
  transportMode,
  disableAutoBootstrap,
  initialClient,
  refreshBootstrap,
  retireDesktopClient,
  runtimeRevisionRef,
  setRuntimeStatus,
}: RuntimeReadinessOptions): void {
  const [hostEventsUnavailable, setHostEventsUnavailable] = useState(false);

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
}
