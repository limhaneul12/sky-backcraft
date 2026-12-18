import { useCallback, useLayoutEffect, useState } from 'react';
import { HardDrive, KeyRound } from 'lucide-react';
import { useQuery } from '@tanstack/react-query';
import { useWorkbench } from '@/state/workbench';
import { DataRootControl } from '../DataRootControl';
import { UpbitConnection } from '../UpbitConnection';
import { CleanupSection } from './CleanupSection';
import { retryStartupRead } from '@/state/startupRead';
import { ErrorBanner, StatusBadge } from '@/components/ui/Primitives';
import { deriveQueryStatus } from '@/components/ui/QueryState';
import { SYSTEM_PANEL_ANCHORS, TRANSPORT_LABEL_KO } from '../system/systemWorkspaceModel';
import { RuntimeAndLoopbackSection } from '../system/RuntimeAndLoopbackSection';
import { OAuthClientsSection } from '../system/OAuthClientsSection';
import { StorageAndBackupSection } from '../system/StorageAndBackupSection';
import { DatasetsAndSchedulesSection } from '../system/DatasetsAndSchedulesSection';

function SettingCard({ id, title, icon, children }: { id: string; title: string; icon: React.ReactNode; children: React.ReactNode }) {
  return (
    <section id={id} aria-label={title} className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
      <div className="flex items-center gap-2 font-semibold text-section">
        {icon}
        <span>{title}</span>
      </div>
      {children}
    </section>
  );
}

/** Everything here needs the person: keys, locations, grants, storage and deletion. */
export function SettingsWorkspace() {
  const { transportMode, runtimeStatus, client } = useWorkbench();
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  // Shared by the key, data-root and server controls: only one host action runs at a time.
  const [hostBusy, setHostBusy] = useState(false);

  const dataRoot = runtimeStatus?.dataRoot;

  useLayoutEffect(() => {
    setErrorMsg(null);
  }, [client, dataRoot]);

  // Shared read between Storage prune-all count and Datasets/Schedules observer panel.
  const datasetsCatalogQuery = useQuery({
    queryKey: ['datasets-catalog', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) {
        throw new Error('MCP client unavailable');
      }
      return client.fetchDatasetsCatalog(signal);
    },
    enabled: Boolean(client),
    retry: retryStartupRead,
    retryDelay: 400,
  });

  const handleRefetchDatasets = useCallback(() => {
    void datasetsCatalogQuery.refetch();
  }, [datasetsCatalogQuery]);

  const datasetCatalog = datasetsCatalogQuery.data;
  const datasetItems = datasetCatalog?.items ?? [];
  const datasetCountsKnown = datasetCatalog !== undefined;
  const datasetUnreferencedCount =
    datasetCatalog?.unreferenced_count ?? datasetItems.filter((item) => !item.referenced).length;

  const datasetsStatus = deriveQueryStatus({
    isPending: datasetsCatalogQuery.isPending && Boolean(client),
    isError: datasetsCatalogQuery.isError,
    hasData: datasetCountsKnown,
    isEmpty: false,
  });

  const scrollToPanel = (id: string) => {
    document.getElementById(id)?.scrollIntoView?.({ block: 'start', behavior: 'smooth' });
  };

  return (
    <section className="flex-1 flex flex-col min-h-0 overflow-hidden text-body">
      {/* Header */}
      <div className="shrink-0 px-4 py-2 bg-[var(--card)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2.5">
          <h1 className="text-section font-semibold">설정</h1>
          <span title={transportMode}>
            <StatusBadge tone={transportMode === 'OFFLINE_DISCONNECTED' ? 'warn' : 'ok'} mono={false}>
              {TRANSPORT_LABEL_KO[transportMode] ?? transportMode}
            </StatusBadge>
          </span>
        </div>
      </div>

      {errorMsg ? (
        <div className="px-4 pt-3 shrink-0">
          <ErrorBanner message={errorMsg} />
        </div>
      ) : null}

      <nav
        aria-label="이 화면의 구역"
        className="shrink-0 px-4 py-1.5 bg-[var(--card)] border-b border-[var(--border)] flex flex-wrap items-center gap-1.5"
      >
        {SYSTEM_PANEL_ANCHORS.map(([id, label]) => (
          <button
            key={id}
            type="button"
            onClick={() => scrollToPanel(id)}
            className="h-6 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] text-caption"
          >
            {label}
          </button>
        ))}
      </nav>

      <div className="flex-1 overflow-y-auto scroll-thin p-4 grid grid-cols-1 lg:grid-cols-2 gap-4 content-start">
        <SettingCard id="set-upbit" title="업비트 키" icon={<KeyRound className="w-4 h-4 text-[var(--primary)]" />}>
          <UpbitConnection hostBusy={hostBusy} setHostBusy={setHostBusy} />
        </SettingCard>
        <SettingCard id="set-data-root" title="데이터 루트" icon={<HardDrive className="w-4 h-4 text-[var(--primary)]" />}>
          <DataRootControl hostBusy={hostBusy} setHostBusy={setHostBusy} />
        </SettingCard>
        <OAuthClientsSection dataRoot={dataRoot} onError={setErrorMsg} />
        <RuntimeAndLoopbackSection hostBusy={hostBusy} setHostBusy={setHostBusy} onError={setErrorMsg} />
        <StorageAndBackupSection
          dataRoot={dataRoot}
          datasetCountsKnown={datasetCountsKnown}
          datasetUnreferencedCount={datasetUnreferencedCount}
          onError={setErrorMsg}
        />
        <DatasetsAndSchedulesSection
          dataRoot={dataRoot}
          datasetsCatalog={datasetCatalog}
          datasetsStatus={datasetsStatus}
          datasetsError={datasetsCatalogQuery.error}
          datasetsDataUpdatedAt={datasetsCatalogQuery.dataUpdatedAt}
          onRefetchDatasets={handleRefetchDatasets}
          onError={setErrorMsg}
        />
        <CleanupSection onError={setErrorMsg} />
      </div>
    </section>
  );
}
