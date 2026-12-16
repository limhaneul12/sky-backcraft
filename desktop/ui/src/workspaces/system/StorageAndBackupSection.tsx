import { memo, useLayoutEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Archive, HardDrive, Sparkles } from 'lucide-react';
import type {
  StorageGrowthResult,
  StorageGrowthSample,
  StoragePruneOutcome,
} from '@/lib/contracts';
import { formatBytes, formatClock, makeRequestId, ratioPercent } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { retryStartupRead } from '@/state/startupRead';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';

interface StorageAndBackupSectionProps {
  dataRoot: string | null | undefined;
  datasetCountsKnown: boolean;
  datasetUnreferencedCount: number;
  onError: (message: string | null) => void;
}

export const StorageAndBackupSection = memo(function StorageAndBackupSection({
  dataRoot,
  datasetCountsKnown,
  datasetUnreferencedCount,
  onError,
}: StorageAndBackupSectionProps) {
  const { client, inspectEvidence, pushToast } = useWorkbench();
  const queryClient = useQueryClient();

  const [earlierSample, setEarlierSample] = useState<StorageGrowthSample | null>(null);
  const [growthResult, setGrowthResult] = useState<StorageGrowthResult | null>(null);
  const [pruneOutcome, setPruneOutcome] = useState<StoragePruneOutcome | null>(null);
  const [storageBusy, setStorageBusy] = useState(false);
  const [confirmPruneAll, setConfirmPruneAll] = useState(false);

  // Host settings survive a folder change. Data and confirmations belong to the old server.
  const activeScope = useRef({ client, dataRoot });
  const stillCurrent = () =>
    client !== null &&
    activeScope.current.client === client &&
    activeScope.current.dataRoot === dataRoot;

  useLayoutEffect(() => {
    activeScope.current = { client, dataRoot };
    setEarlierSample(null);
    setGrowthResult(null);
    setPruneOutcome(null);
    setConfirmPruneAll(false);
    setStorageBusy(false);
    return () => {
      activeScope.current = { client: null, dataRoot: null };
    };
  }, [client, dataRoot]);

  const storageUsageQuery = useQuery({
    queryKey: ['storage-usage', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) {
        throw new Error('MCP client unavailable');
      }
      return client.storageMaintenanceUsage(signal);
    },
    enabled: Boolean(client),
    retry: retryStartupRead,
    retryDelay: 400,
  });

  const backupsQuery = useQuery({
    queryKey: ['storage-backups', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) {
        throw new Error('MCP client unavailable');
      }
      return client.callTool<Record<string, unknown>>(
        'storage_maintenance',
        { action: 'list_backups' },
        { signal },
      );
    },
    enabled: Boolean(client),
    retry: retryStartupRead,
    retryDelay: 400,
  });

  const handlePruneAllStorage = async () => {
    if (!client || !stillCurrent()) return;
    setStorageBusy(true);
    onError(null);
    try {
      const res = await client.pruneStorage({ target: 'all', keep_recent: 5, compact: true });
      if (!stillCurrent()) return;
      setPruneOutcome(res);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
        queryClient.invalidateQueries({ queryKey: ['datasets-catalog'] }),
        queryClient.invalidateQueries({ queryKey: ['datasets-list'] }),
        queryClient.invalidateQueries({ queryKey: ['collection-schedules'] }),
        queryClient.invalidateQueries({ queryKey: ['policies-list'] }),
        queryClient.invalidateQueries({ queryKey: ['paper-sessions'] }),
        queryClient.invalidateQueries({ queryKey: ['history-runs'] }),
      ]);
      if (!stillCurrent()) return;
      inspectEvidence(
        { kind: 'STORAGE PRUNE ALL', title: 'SQLite 일괄 정리 + VACUUM 완료', rawJson: res },
        true,
      );
      pushToast(
        `SQLite 정리 완료! ${formatBytes(res.reclaimed_bytes)} 회수 (데이터셋 ${res.deleted_datasets}건 · 작업 ${res.deleted_jobs}건 삭제)`,
        'ok',
      );
    } catch (err) {
      if (stillCurrent()) onError(err instanceof Error ? err.message : 'SQLite 일괄 정리 실패');
    } finally {
      if (stillCurrent()) {
        setStorageBusy(false);
        setConfirmPruneAll(false);
      }
    }
  };

  const handleSampleGrowth = async () => {
    if (!client) return;
    setStorageBusy(true);
    onError(null);
    try {
      const res = await client.storageMaintenanceGrowth(earlierSample);
      if (!stillCurrent()) return;
      setGrowthResult(res);
      setEarlierSample(res.sample);
      inspectEvidence({ kind: 'STORAGE GROWTH', title: '저장소 증가율 샘플링', rawJson: res });
      pushToast(
        res.comparison
          ? '이전 샘플과 비교하여 증가율을 계산했습니다.'
          : '기준 샘플을 채집했습니다. 잠시 후 다시 클릭하면 증가율이 계산됩니다.',
        'info',
      );
    } catch (err) {
      if (stillCurrent()) onError(err instanceof Error ? err.message : '저장소 증가율 조회 실패');
    } finally {
      if (stillCurrent()) setStorageBusy(false);
    }
  };

  const handleStorageOp = async (label: string, payload: Record<string, unknown>) => {
    if (!client) return;
    setStorageBusy(true);
    onError(null);
    try {
      const res = await client.storageMaintenanceAction(payload);
      if (!stillCurrent()) return;
      await queryClient.invalidateQueries({ queryKey: ['storage-usage'] });
      await queryClient.invalidateQueries({ queryKey: ['storage-backups'] });
      if (!stillCurrent()) return;
      inspectEvidence({ kind: 'STORAGE MAINTENANCE', title: label, rawJson: res }, true);
      pushToast(`${label} 완료`, 'ok');
    } catch (err) {
      if (stillCurrent()) onError(err instanceof Error ? err.message : `${label} 실패`);
    } finally {
      if (stillCurrent()) setStorageBusy(false);
    }
  };

  const usage = storageUsageQuery.data ?? null;
  const limitBytes = usage?.sqlite?.limit_bytes ?? 8 * 1024 * 1024 * 1024;
  const dbMainPct = ratioPercent(usage?.sqlite?.allocated_bytes ?? 0, limitBytes) ?? 0;
  const walPct = ratioPercent(usage?.sqlite?.wal_bytes ?? 0, limitBytes) ?? 0;
  const rawPct = ratioPercent(usage?.raw_bytes ?? 0, limitBytes) ?? 0;

  const usageStatus = deriveQueryStatus({
    isPending: storageUsageQuery.isPending && Boolean(client),
    isError: storageUsageQuery.isError,
    hasData: storageUsageQuery.data !== undefined,
    isEmpty: false,
  });

  const storageMetrics: Array<[string, string, string]> = [
    ['주 DB', 'Main DB', formatBytes(usage?.sqlite.allocated_bytes)],
    ['쓰기 로그', 'WAL', formatBytes(usage?.sqlite.wal_bytes)],
    ['원본 데이터', 'Raw', formatBytes(usage?.raw_bytes)],
    ['봉인 원장', 'Sealed', formatBytes(usage?.sealed_ledger_bytes)],
    ['내보내기', 'Exports', formatBytes(usage?.exports_bytes)],
    [
      '백업',
      'Backups',
      usage
        ? `${formatBytes(usage.managed_backup_bytes)} (${usage.managed_backup_count}/${usage.managed_backup_limit_count})`
        : '—',
    ],
  ];

  return (
    <section
      id="sys-storage"
      aria-label="저장소"
      className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3"
    >
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 font-semibold text-section">
          <HardDrive className="w-4 h-4 text-[var(--primary)]" />
          <span>SQLite 저장소 헬스 · 쿼터</span>
        </div>
        <span className="num font-medium">
          {usage ? `${formatBytes(usage.sqlite.effective_db_bytes)} / ${formatBytes(limitBytes)}` : '—'}
        </span>
      </div>

      {usageStatus === 'error' ? (
        <QueryState
          status="error"
          hasData={Boolean(usage)}
          subject="저장소 사용량"
          error={storageUsageQuery.error}
          lastKnownAtMs={storageUsageQuery.dataUpdatedAt || null}
          onRetry={() => void storageUsageQuery.refetch()}
        />
      ) : null}

      <div className="h-3 rounded bg-[var(--background)] border border-[var(--border)] overflow-hidden flex">
        <div
          className="h-full bg-[var(--chart-1)]"
          style={{ width: `${dbMainPct}%` }}
          title="주 DB (SQLite Main DB)"
        />
        <div
          className="h-full bg-[var(--chart-4)]"
          style={{ width: `${walPct}%` }}
          title="쓰기 로그 (SQLite WAL)"
        />
        <div
          className="h-full bg-[var(--chart-3)]"
          style={{ width: `${Math.min(100 - dbMainPct - walPct, rawPct)}%` }}
          title="원본 데이터 (Raw)"
        />
      </div>

      <dl className="grid grid-cols-2 sm:grid-cols-3 gap-x-3 gap-y-1.5 text-caption">
        {storageMetrics.map(([label, technical, value]) => (
          <div key={technical} className="min-w-0">
            <dt className="text-[var(--muted-foreground)]">
              {label} <span className="text-[var(--meta)]">{technical}</span>
            </dt>
            <dd className="num text-body">{value}</dd>
          </div>
        ))}
      </dl>

      <button
        type="button"
        disabled={!client || storageBusy}
        onClick={() => setConfirmPruneAll(true)}
        className="h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1.5 disabled:opacity-40"
      >
        <Sparkles className="w-3.5 h-3.5" />
        <span>
          {storageBusy ? 'SQLite 정리·압축 중…' : 'SQLite 일괄 정리 + 물리 압축 (VACUUM)…'}
        </span>
      </button>

      {pruneOutcome ? (
        <div className="p-2.5 rounded badge-ok text-caption num space-y-1">
          <div className="font-sans font-semibold">
            일괄 정리 완료: {formatBytes(pruneOutcome.reclaimed_bytes)} 물리 공간 회수
          </div>
          <div>
            DB 크기: {formatBytes(pruneOutcome.before.effective_db_bytes)} →{' '}
            {formatBytes(pruneOutcome.after.effective_db_bytes)} / 한도{' '}
            {formatBytes(pruneOutcome.after.limit_bytes)}
          </div>
          <div className="font-sans">
            삭제 내역: 데이터셋 {pruneOutcome.deleted_datasets}건 · 수집작업{' '}
            {pruneOutcome.deleted_jobs}건 · 스케줄이력 {pruneOutcome.pruned_schedule_fires}건 ·
            종료세션 {pruneOutcome.deleted_paper_sessions}건
          </div>
        </div>
      ) : null}

      <div className="flex flex-wrap gap-1.5 pt-1">
        <button
          type="button"
          disabled={!client || storageBusy}
          onClick={() => void handleSampleGrowth()}
          className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-40"
        >
          증가율 측정
        </button>
        <button
          type="button"
          disabled={!client || storageBusy}
          onClick={() =>
            void handleStorageOp('온라인 백업 생성', {
              action: 'create_backup',
              request_id: makeRequestId('backup'),
            })
          }
          className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 disabled:opacity-40"
        >
          <Archive className="w-3 h-3" /> 온라인 백업
        </button>
        <button
          type="button"
          disabled={!client || storageBusy}
          onClick={() =>
            void handleStorageOp('WAL 체크포인트 (TRUNCATE)', {
              action: 'checkpoint',
              mode: 'TRUNCATE',
            })
          }
          className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-40"
        >
          쓰기 로그 체크포인트 (WAL)
        </button>
        <button
          type="button"
          disabled={!client || storageBusy}
          onClick={() => void handleStorageOp('물리 압축 (VACUUM)', { action: 'compact' })}
          className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-40"
        >
          물리 압축 (VACUUM)
        </button>
      </div>

      {growthResult ? (
        <div className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] text-caption num space-y-1">
          <div>샘플 시각: {formatClock(growthResult.sample.observed_at_utc)}</div>
          {growthResult.comparison?.total_managed ? (
            <div>
              전체 증가율: {growthResult.comparison.total_managed.bytes_per_second.toFixed(2)} B/s (Δ{' '}
              {growthResult.comparison.total_managed.delta_bytes} B)
            </div>
          ) : (
            <div className="font-sans text-[var(--muted-foreground)]">
              기준 샘플 확보됨 — 다시 클릭하면 경과 시간 대비 증가율을 표시합니다.
            </div>
          )}
        </div>
      ) : null}

      {backupsQuery.isError ? (
        <QueryState
          status="error"
          hasData={backupsQuery.data !== undefined}
          subject="관리 백업 목록"
          error={backupsQuery.error}
          lastKnownAtMs={backupsQuery.dataUpdatedAt || null}
          onRetry={() => void backupsQuery.refetch()}
        />
      ) : null}
      {backupsQuery.data ? (
        <div className="text-caption text-[var(--muted-foreground)] num">
          {Array.isArray(backupsQuery.data.backups)
            ? `관리 백업 목록 조회됨 (${backupsQuery.data.backups.length}건)`
            : '관리 백업 목록 조회됨 (건수 미확인)'}
        </div>
      ) : null}

      {confirmPruneAll ? (
        <ConfirmDialog
          open
          title="SQLite 일괄 정리와 물리 압축(VACUUM)"
          description="미참조 데이터셋·수집 작업·스케줄 이력·종료된 모의투자 세션을 지우고, 최근 5개만 남긴 뒤 데이터베이스 파일을 압축합니다. 압축 중에는 쓰기가 잠시 멈춥니다."
          count={datasetCountsKnown ? datasetUnreferencedCount : null}
          countUnit="건 (미참조 데이터셋)"
          confirmLabel="일괄 정리 + VACUUM 실행"
          busy={storageBusy}
          onConfirm={() => void handlePruneAllStorage()}
          onClose={() => setConfirmPruneAll(false)}
        >
          <p className="text-caption text-[var(--muted-foreground)]">
            작업·세션·스케줄 이력의 정확한 개수는 실행 전에 알 수 없습니다. 결과는 완료 후 표시됩니다.
          </p>
        </ConfirmDialog>
      ) : null}
    </section>
  );
});
