import { memo, useEffect } from 'react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { TopAuthorityRail } from '@/components/TopAuthorityRail';
import { GlobalAuthorityBanner } from '@/components/GlobalAuthorityBanner';
import { LeftActivityBar } from '@/components/LeftActivityBar';
import { EvidenceInspector } from '@/components/EvidenceInspector';
import { TelemetryFooter } from '@/components/TelemetryFooter';
import { CommandPaletteModal } from '@/components/CommandPaletteModal';
import { LiveSendModal } from '@/components/LiveSendModal';
import { EmergencyStopModal } from '@/components/EmergencyStopModal';
import { WorkspaceErrorBoundary } from '@/components/WorkspaceErrorBoundary';
import { NowWorkspace } from '@/workspaces/now/NowWorkspace';
import { AccountWorkspace } from '@/workspaces/account/AccountWorkspace';
import { ResearchWorkspace } from '@/workspaces/research/ResearchWorkspace';
import { ActivityWorkspace } from '@/workspaces/activity/ActivityWorkspace';
import { PaperArenaWorkspace } from '@/workspaces/PaperArenaWorkspace';
import { SettingsWorkspace } from '@/workspaces/settings/SettingsWorkspace';
import { ConnectionWorkspace } from '@/workspaces/connection/ConnectionWorkspace';
import {
  WorkbenchProvider,
  useWorkbench,
  type WorkbenchProviderProps,
  type WorkspaceId,
} from '@/state/workbench';

const defaultQueryClient = new QueryClient({
  defaultOptions: {
    queries: {
      staleTime: 8_000,
      refetchOnWindowFocus: false,
      retry: 1,
      retryDelay: 600,
    },
  },
});

/** ⇧⌘. emergency stop and ⌘\ rail. ⌘K and ⌘I live in the workbench provider. */
function useShellShortcuts() {
  const { setEstopModalOpen, toggleRail, authExpired, pushToast } = useWorkbench();
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.repeat || !(event.metaKey || event.ctrlKey)) return;
      // `code` is layout independent; Shift turns "." into ">" in `key`.
      if (event.shiftKey && (event.code === 'Period' || event.key === '.' || event.key === '>')) {
        event.preventDefault();
        if (authExpired) {
          pushToast('백엔드 인증이 만료되어 긴급 정지를 포함한 제어가 잠겨 있습니다.', 'err');
        } else {
          setEstopModalOpen(true);
        }
      } else if (!event.shiftKey && (event.code === 'Backslash' || event.key === '\\')) {
        event.preventDefault();
        toggleRail();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [setEstopModalOpen, toggleRail, authExpired, pushToast]);
}

function ShellShortcuts() {
  useShellShortcuts();
  return null;
}

const WorkspaceViewport = memo(function WorkspaceViewport({ workspace }: { workspace: WorkspaceId }) {
  return (
    <main className="flex-1 min-h-0 flex flex-col overflow-hidden">
      {/* Keyed by workspace: leaving the failed screen clears the error. */}
      <WorkspaceErrorBoundary key={workspace}>
        {workspace === 'now' ? <NowWorkspace /> : null}
        {workspace === 'activity' ? <ActivityWorkspace /> : null}
        {workspace === 'paper' ? <PaperArenaWorkspace /> : null}
        {workspace === 'research' ? <ResearchWorkspace /> : null}
        {workspace === 'account' ? <AccountWorkspace /> : null}
        {workspace === 'connection' ? <ConnectionWorkspace /> : null}
        {workspace === 'settings' ? <SettingsWorkspace /> : null}
      </WorkspaceErrorBoundary>
    </main>
  );
});

function ToastStack() {
  const { toasts, dismissToast } = useWorkbench();
  if (toasts.length === 0) return null;

  return (
    <div
      aria-live="polite"
      className="fixed top-13 right-4 z-50 flex flex-col gap-2 max-w-md pointer-events-none"
    >
      {toasts.map((t) => (
        <div
          key={t.id}
          className={`px-3.5 py-2.5 rounded-md border shadow-xl text-caption pointer-events-auto flex items-start justify-between gap-3 bg-[var(--card)] ${
            t.tone === 'ok'
              ? 'border-[var(--success)]/70 text-[var(--foreground)]'
              : t.tone === 'warn'
                ? 'border-[var(--warning)]/70 text-[var(--foreground)]'
                : t.tone === 'err'
                  ? 'border-[var(--error)]/80 text-[var(--foreground)]'
                  : 'border-[var(--primary)]/60 text-[var(--foreground)]'
          }`}
        >
          <span className="font-medium leading-snug break-words">{t.message}</span>
          <button
            type="button"
            onClick={() => dismissToast(t.id)}
            className="shrink-0 text-[var(--muted-foreground)] hover:text-[var(--foreground)] px-1"
            aria-label="알림 닫기"
          >
            ×
          </button>
        </div>
      ))}
    </div>
  );
}

function WorkbenchShell() {
  const { workspace } = useWorkbench();

  return (
    <div className="flex flex-col h-full w-full overflow-hidden bg-[var(--background)] text-[var(--foreground)]">
      <ShellShortcuts />

      {/* ZONE 1: Global Command & Authority Rail */}
      <TopAuthorityRail />
      <GlobalAuthorityBanner />

      {/* MIDDLE: ZONE 2 (Activity Bar) + ZONE 3 (Workspace) + ZONE 4 (Evidence panel pushes, never overlays) */}
      <div className="flex-1 flex min-h-0 overflow-hidden">
        <LeftActivityBar />

        <div className="flex-1 min-w-0 flex flex-col overflow-hidden bg-[var(--background)]">
          <WorkspaceViewport workspace={workspace} />
        </div>

        <EvidenceInspector />
      </div>

      {/* ZONE 5: Telemetry Footer */}
      <TelemetryFooter />

      {/* Global Protected Modals */}
      <CommandPaletteModal />
      <LiveSendModal />
      <EmergencyStopModal />

      {/* Toast Notification Stack */}
      <ToastStack />
    </div>
  );
}

export function App({
  queryClient = defaultQueryClient,
  workbenchProps,
}: {
  queryClient?: QueryClient;
  workbenchProps?: Omit<WorkbenchProviderProps, 'children'>;
}) {
  return (
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider {...workbenchProps}>
        <WorkbenchShell />
      </WorkbenchProvider>
    </QueryClientProvider>
  );
}

export default App;
