import { memo, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Clock, Database, Pause, Play, RefreshCw, Trash2 } from 'lucide-react';
import type {
  CollectionScheduleRecord,
  DatasetCatalogEntry,
  DatasetCatalogPage,
} from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { retryStartupRead } from '@/state/startupRead';
import { StatusBadge } from '@/components/ui/Primitives';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { deriveQueryStatus, QueryState, type QueryStateStatus } from '@/components/ui/QueryState';
import {
  buildCollectionConfirmCopy,
  collectionConfirmErrorFallback,
  executeCollectionConfirmAction,
  formatCadenceKo,
  type CollectionConfirm,
} from './systemWorkspaceModel';

interface DatasetsAndSchedulesSectionProps {
  dataRoot: string | null | undefined;
  datasetsCatalog: DatasetCatalogPage | undefined;
  datasetsStatus: QueryStateStatus;
  datasetsError: unknown;
  datasetsDataUpdatedAt: number;
  onRefetchDatasets: () => void;
  onError: (message: string | null) => void;
}

export const DatasetsAndSchedulesSection = memo(function DatasetsAndSchedulesSection({
  dataRoot,
  datasetsCatalog,
  datasetsStatus,
  datasetsError,
  datasetsDataUpdatedAt,
  onRefetchDatasets,
  onError,
}: DatasetsAndSchedulesSectionProps) {
  const { client, pushToast } = useWorkbench();
  const queryClient = useQueryClient();

  const [scheduleBusy, setScheduleBusy] = useState(false);
  const [confirm, setConfirm] = useState<CollectionConfirm | null>(null);

  const activeScope = useRef({ client, dataRoot });
  const stillCurrent = () =>
    client !== null &&
    activeScope.current.client === client &&
    activeScope.current.dataRoot === dataRoot;

  useLayoutEffect(() => {
    activeScope.current = { client, dataRoot };
    setConfirm(null);
    setScheduleBusy(false);
    return () => {
      activeScope.current = { client: null, dataRoot: null };
    };
  }, [client, dataRoot]);

  const schedulesQuery = useQuery({
    queryKey: ['collection-schedules', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) {
        throw new Error('MCP client unavailable');
      }
      return client.collectionSchedule({ action: 'list', offset: 0, limit: 50 }, signal);
    },
    enabled: Boolean(client),
    retry: retryStartupRead,
    retryDelay: 400,
  });

  const schedules: CollectionScheduleRecord[] = useMemo(() => {
    const raw = schedulesQuery.data;
    if (raw && 'items' in raw && Array.isArray(raw.items)) {
      return raw.items as CollectionScheduleRecord[];
    }
    return [];
  }, [schedulesQuery.data]);

  const handleToggleSchedule = async (
    sched: CollectionScheduleRecord,
    action: 'pause' | 'resume',
  ) => {
    if (!client) return;
    setScheduleBusy(true);
    onError(null);
    try {
      await client.collectionSchedule({ action, schedule_id: sched.id });
      if (!stillCurrent()) return;
      await queryClient.invalidateQueries({ queryKey: ['collection-schedules'] });
      if (!stillCurrent()) return;
      pushToast(
        action === 'pause'
          ? '정기 수집 스케줄을 일시중지했습니다.'
          : '정기 수집 스케줄을 재개했습니다.',
        'ok',
      );
    } catch (err) {
      if (stillCurrent()) {
        onError(err instanceof Error ? err.message : '정기 수집 스케줄 상태 변경 실패');
      }
    } finally {
      if (stillCurrent()) setScheduleBusy(false);
    }
  };

  const runConfirmed = async () => {
    const pending = confirm;
    if (!pending || !client || !stillCurrent()) return;
    setScheduleBusy(true);
    onError(null);
    try {
      const toast = await executeCollectionConfirmAction({
        pending,
        client,
        queryClient,
        stillCurrent,
      });
      if (toast && stillCurrent()) pushToast(toast, 'ok');
    } catch (err) {
      if (stillCurrent()) {
        onError(
          err instanceof Error ? err.message : collectionConfirmErrorFallback(pending.kind),
        );
      }
    } finally {
      if (stillCurrent()) {
        setScheduleBusy(false);
        setConfirm(null);
      }
    }
  };

  const datasetItems = datasetsCatalog?.items ?? [];
  const datasetTotalCount = datasetsCatalog?.total_count ?? datasetItems.length;
  const datasetUnreferencedCount =
    datasetsCatalog?.unreferenced_count ?? datasetItems.filter((item) => !item.referenced).length;
  const datasetCountsKnown = datasetsCatalog !== undefined;
  const schedulesKnown = schedulesQuery.data !== undefined;
  const inactiveScheduleCount = schedules.filter((s) => s.status !== 'active').length;

  const schedulesStatus = deriveQueryStatus({
    isPending: schedulesQuery.isPending && Boolean(client),
    isError: schedulesQuery.isError,
    hasData: schedulesQuery.data !== undefined,
    isEmpty: schedules.length === 0,
  });

  const confirmCopy = buildCollectionConfirmCopy(
    confirm,
    datasetCountsKnown ? datasetUnreferencedCount : null,
    schedulesKnown ? inactiveScheduleCount : null,
  );

  return (
    <section
      id="sys-collection"
      aria-label="데이터셋 · 수집 스케줄"
      className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 font-semibold text-section">
          <Database className="w-4 h-4 text-[var(--primary)]" />
          <span>수집 데이터셋 · 정기 수집 현황</span>
        </div>
        <button
          type="button"
          disabled={!client || scheduleBusy}
          onClick={() => {
            onRefetchDatasets();
            void schedulesQuery.refetch();
            pushToast('데이터셋 및 정기 수집 현황을 새로고침했습니다.', 'info');
          }}
          className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-40"
          title="새로고침"
        >
          <RefreshCw className="w-3 h-3" />
        </button>
      </div>

      <DatasetCatalogCard
        connected={Boolean(client)}
        busy={scheduleBusy}
        items={datasetItems}
        totalCount={datasetTotalCount}
        unreferencedCount={datasetUnreferencedCount}
        countsKnown={datasetCountsKnown}
        status={datasetsStatus}
        error={datasetsError}
        dataUpdatedAt={datasetsDataUpdatedAt}
        onRefetch={onRefetchDatasets}
        onRequestPrune={() => setConfirm({ kind: 'prune-datasets' })}
        onRequestDelete={(datasetId, label) =>
          setConfirm({ kind: 'delete-dataset', datasetId, label })
        }
      />

      <CollectionSchedulesPanel
        connected={Boolean(client)}
        busy={scheduleBusy}
        schedules={schedules}
        schedulesKnown={schedulesKnown}
        inactiveCount={inactiveScheduleCount}
        status={schedulesStatus}
        error={schedulesQuery.error}
        onRetry={() => void schedulesQuery.refetch()}
        onToggle={(sched, action) => void handleToggleSchedule(sched, action)}
        onRequestPrune={() => setConfirm({ kind: 'prune-schedules' })}
        onRequestDelete={(schedule) => setConfirm({ kind: 'delete-schedule', schedule })}
      />

      {confirmCopy ? (
        <ConfirmDialog
          open
          title={confirmCopy.title}
          description={confirmCopy.description}
          count={confirmCopy.count}
          countUnit={confirmCopy.countUnit}
          confirmLabel={confirmCopy.confirmLabel}
          busy={scheduleBusy}
          onConfirm={() => void runConfirmed()}
          onClose={() => setConfirm(null)}
        />
      ) : null}
    </section>
  );
});

function DatasetCatalogCard({
  connected,
  busy,
  items,
  totalCount,
  unreferencedCount,
  countsKnown,
  status,
  error,
  dataUpdatedAt,
  onRefetch,
  onRequestPrune,
  onRequestDelete,
}: {
  connected: boolean;
  busy: boolean;
  items: DatasetCatalogEntry[];
  totalCount: number;
  unreferencedCount: number;
  countsKnown: boolean;
  status: QueryStateStatus;
  error: unknown;
  dataUpdatedAt: number;
  onRefetch: () => void;
  onRequestPrune: () => void;
  onRequestDelete: (datasetId: string, label: string) => void;
}) {
  return (
    <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="space-y-0.5">
          <div className="font-semibold text-[var(--foreground)]">수집 데이터셋</div>
          <div className="text-caption text-[var(--muted-foreground)] num">
            {!connected
              ? 'Desktop 연결 필요'
              : countsKnown
                ? `전체 ${totalCount}건 · 미참조 ${unreferencedCount}건`
                : status === 'loading'
                  ? '조회 중'
                  : '전체 — · 미참조 —'}
          </div>
        </div>
        <button
          type="button"
          disabled={!connected || busy || !countsKnown || unreferencedCount === 0}
          onClick={onRequestPrune}
          className="h-7 px-2.5 rounded badge-warn font-medium inline-flex items-center gap-1 disabled:opacity-40"
        >
          <Trash2 className="w-3 h-3" />
          <span>미참조 데이터셋 정리</span>
        </button>
      </div>

      {status === 'error' ? (
        <QueryState
          status="error"
          hasData={countsKnown}
          subject="데이터셋 목록"
          error={error}
          lastKnownAtMs={dataUpdatedAt || null}
          onRetry={onRefetch}
        />
      ) : null}

      {items.length > 0 ? (
        <div className="max-h-36 overflow-y-auto scroll-thin rounded border border-[var(--border)] bg-[var(--card)] divide-y divide-[var(--border)]">
          {items.slice(0, 8).map((ds) => (
            <div
              key={ds.dataset_id}
              className="px-2.5 py-1.5 flex items-center justify-between gap-2 text-caption"
            >
              <div className="min-w-0">
                <div className="flex items-center gap-1.5">
                  <span className="font-medium num truncate">
                    {ds.markets.join(', ')} · {ds.data_resolution}
                  </span>
                  <StatusBadge tone={ds.referenced ? 'info' : 'muted'} mono={false}>
                    {ds.referenced ? '사용 중' : '미참조'}
                  </StatusBadge>
                </div>
                <div className="text-caption text-[var(--muted-foreground)] num">
                  {ds.row_count.toLocaleString()}행 · {formatClock(ds.range_start)} →{' '}
                  {formatClock(ds.range_end)}
                </div>
              </div>
              {!ds.referenced ? (
                <button
                  type="button"
                  disabled={busy}
                  onClick={() =>
                    onRequestDelete(
                      ds.dataset_id,
                      `${ds.markets.join(', ')} · ${ds.data_resolution} · ${ds.dataset_id}`,
                    )
                  }
                  className="px-2 py-0.5 rounded badge-err shrink-0 disabled:opacity-40"
                >
                  삭제
                </button>
              ) : null}
            </div>
          ))}
        </div>
      ) : null}
    </div>
  );
}

function CollectionSchedulesPanel({
  connected,
  busy,
  schedules,
  schedulesKnown,
  inactiveCount,
  status,
  error,
  onRetry,
  onToggle,
  onRequestPrune,
  onRequestDelete,
}: {
  connected: boolean;
  busy: boolean;
  schedules: CollectionScheduleRecord[];
  schedulesKnown: boolean;
  inactiveCount: number;
  status: QueryStateStatus;
  error: unknown;
  onRetry: () => void;
  onToggle: (sched: CollectionScheduleRecord, action: 'pause' | 'resume') => void;
  onRequestPrune: () => void;
  onRequestDelete: (sched: CollectionScheduleRecord) => void;
}) {
  return (
    <div className="space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 font-semibold text-[var(--foreground)]">
          <Clock className="w-3.5 h-3.5 text-[var(--primary)]" />
          <span>정기 수집 스케줄 ({schedulesKnown ? `${schedules.length}건` : '—'})</span>
        </div>
        <button
          type="button"
          disabled={!connected || busy || !schedulesKnown || inactiveCount === 0}
          onClick={onRequestPrune}
          className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] text-caption disabled:opacity-40"
        >
          비활성 스케줄 정리
        </button>
      </div>

      <div className="rounded border border-[var(--border)] overflow-hidden max-h-52 overflow-y-auto scroll-thin">
        <table className="w-full text-left border-collapse">
          <thead className="bg-[var(--content)] border-b border-[var(--border)] text-[var(--muted-foreground)] sticky top-0">
            <tr>
              <th className="px-2.5 py-1.5 font-medium">대상 · 주기</th>
              <th className="px-2.5 py-1.5 font-medium">상태</th>
              <th className="px-2.5 py-1.5 text-right font-medium">제어</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-[var(--border)] text-caption">
            {!connected ? (
              <tr>
                <td colSpan={3} className="px-3 py-4 text-center text-[var(--muted-foreground)]">
                  Desktop 연결 필요
                </td>
              </tr>
            ) : status === 'loading' || (status === 'error' && !schedulesKnown) ? (
              <tr>
                <td colSpan={3} className="p-2">
                  <QueryState
                    status={status}
                    subject="정기 수집 스케줄"
                    error={error}
                    onRetry={onRetry}
                    skeletonRows={2}
                  />
                </td>
              </tr>
            ) : schedules.length === 0 ? (
              <tr>
                <td colSpan={3} className="px-3 py-4 text-center text-[var(--muted-foreground)]">
                  등록된 정기 수집 스케줄이 없습니다. AI 에이전트(MCP)가 캔들 정기 수집을 등록하면 여기에 표시됩니다.
                </td>
              </tr>
            ) : (
              schedules.map((sched) => (
                <tr key={sched.id}>
                  <td className="px-2.5 py-1.5 min-w-0">
                    <div className="font-medium num truncate">
                      {sched.request.markets.join(', ')} · {sched.request.interval}
                    </div>
                    <div className="text-caption text-[var(--muted-foreground)] num">
                      {formatCadenceKo(sched.request.cadence_seconds)} · 최근 완료{' '}
                      {formatClock(sched.last_success_boundary)}
                    </div>
                  </td>
                  <td className="px-2.5 py-1.5 whitespace-nowrap">
                    <StatusBadge
                      tone={
                        sched.status === 'active'
                          ? 'ok'
                          : sched.status === 'paused'
                            ? 'warn'
                            : 'err'
                      }
                      mono={false}
                    >
                      {sched.status === 'active'
                        ? '활성'
                        : sched.status === 'paused'
                          ? '일시중지'
                          : '차단됨'}
                    </StatusBadge>
                  </td>
                  <td className="px-2.5 py-1.5 text-right whitespace-nowrap">
                    <div className="inline-flex items-center gap-1">
                      {sched.status === 'active' ? (
                        <button
                          type="button"
                          disabled={busy}
                          onClick={() => onToggle(sched, 'pause')}
                          className="px-2 py-0.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-0.5 disabled:opacity-40"
                        >
                          <Pause className="w-2.5 h-2.5" />
                          <span>일시중지</span>
                        </button>
                      ) : (
                        <button
                          type="button"
                          disabled={busy}
                          onClick={() => onToggle(sched, 'resume')}
                          className="px-2 py-0.5 rounded badge-info inline-flex items-center gap-0.5 disabled:opacity-40"
                        >
                          <Play className="w-2.5 h-2.5" />
                          <span>재개</span>
                        </button>
                      )}
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => onRequestDelete(sched)}
                        className="px-2 py-0.5 rounded badge-err disabled:opacity-40"
                      >
                        삭제
                      </button>
                    </div>
                  </td>
                </tr>
              ))
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
