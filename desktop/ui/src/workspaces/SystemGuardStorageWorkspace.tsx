import { useEffect, useMemo, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Archive,
  Check,
  Clock,
  Copy,
  Database,
  Globe,
  HardDrive,
  KeyRound,
  Pause,
  Play,
  Radio,
  RefreshCw,
  RotateCw,
  Server,
  ShieldCheck,
  Sparkles,
  Square,
  Trash2,
} from 'lucide-react';
import type {
  CollectionScheduleRecord,
  StorageGrowthResult,
  StorageGrowthSample,
  StoragePruneOutcome,
} from '@/lib/contracts';
import {
  formatBytes,
  formatUtcShort,
  makeRequestId,
  ratioPercent,
} from '@/lib/decimal';
import {
  controlRuntime,
  copyOAuthOwnerCode,
  isTauriEnvironment,
  readRuntimeLogs,
  updateRuntimeConfig,
} from '@/lib/tauri';
import { tradingControlStatusQuery } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import { ErrorBanner, StatusBadge } from '@/components/ui/Primitives';

/** Keep the head flexible and the tail (the distinguishing leaf) rigid so the middle is what gets cut. */
const DATA_ROOT_TAIL_CHARS = 28;

function splitMiddleTruncation(value: string): { head: string; tail: string } {
  if (value.length <= DATA_ROOT_TAIL_CHARS * 2) return { head: '', tail: value };
  return {
    head: value.slice(0, value.length - DATA_ROOT_TAIL_CHARS),
    tail: value.slice(-DATA_ROOT_TAIL_CHARS),
  };
}

function formatCadenceKo(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return '—';
  if (seconds < 60) return `매 ${seconds}초`;
  if (seconds < 3600) return `매 ${Math.round(seconds / 60)}분`;
  return `매 ${(seconds / 3600).toFixed(seconds % 3600 === 0 ? 0 : 1)}시간`;
}

export function SystemGuardStorageWorkspace() {
  const {
    transportMode,
    bootstrap,
    runtimeStatus,
    client,
    refreshBootstrap,
    connectStandalone,
    disconnectStandalone,
    setWsDrawerOpen,
    inspectEvidence,
    pushToast,
  } = useWorkbench();
  const queryClient = useQueryClient();

  const inTauri = isTauriEnvironment();

  // Standalone loopback connection form (for browser dev/diagnostics outside Tauri)
  const [standaloneUrl, setStandaloneUrl] = useState('http://127.0.0.1:8130');
  const [standaloneToken, setStandaloneToken] = useState('');

  // Tauri runtime config state
  const [domain, setDomain] = useState(bootstrap?.domain ?? 'skybackcraft.store');
  const [publicPort, setPublicPort] = useState(bootstrap?.publicPort ?? 8130);
  const [authMode, setAuthMode] = useState(bootstrap?.authMode ?? 'oauth');
  const [tradingMcpEnabled, setTradingMcpEnabled] = useState(bootstrap?.tradingMcpEnabled ?? false);
  const [logsText, setLogsText] = useState('');
  const [logPath, setLogPath] = useState('');
  const [hostBusy, setHostBusy] = useState(false);

  // Storage maintenance state
  const [earlierSample, setEarlierSample] = useState<StorageGrowthSample | null>(null);
  const [growthResult, setGrowthResult] = useState<StorageGrowthResult | null>(null);
  const [pruneOutcome, setPruneOutcome] = useState<StoragePruneOutcome | null>(null);
  const [storageBusy, setStorageBusy] = useState(false);
  const [oauthBusy, setOauthBusy] = useState(false);
  const [dataRootCopied, setDataRootCopied] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  useEffect(() => {
    if (!bootstrap) return;
    setDomain(bootstrap.domain);
    setPublicPort(bootstrap.publicPort);
    setAuthMode(bootstrap.authMode);
    setTradingMcpEnabled(bootstrap.tradingMcpEnabled);
  }, [bootstrap]);

  const [scheduleBusy, setScheduleBusy] = useState(false);

  const tradingControlQuery = useQuery(tradingControlStatusQuery(client));
  const tradingControl = tradingControlQuery.data ?? null;

  const storageUsageQuery = useQuery({
    queryKey: ['storage-usage', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.storageMaintenanceUsage(signal),
    enabled: Boolean(client),
    retry: false,
  });

  const backupsQuery = useQuery({
    queryKey: ['storage-backups', client?.getBaseUrl()],
    queryFn: ({ signal }) =>
      client!.callTool<Record<string, unknown>>('storage_maintenance', { action: 'list_backups' }, { signal }),
    enabled: Boolean(client),
    retry: false,
  });

  const oauthGrantsQuery = useQuery({
    queryKey: ['oauth-grants', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.fetchOAuthGrants(signal),
    enabled: Boolean(client),
    retry: false,
  });

  const datasetsCatalogQuery = useQuery({
    queryKey: ['datasets-catalog', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.fetchDatasetsCatalog(signal),
    enabled: Boolean(client),
    retry: false,
  });

  const schedulesQuery = useQuery({
    queryKey: ['collection-schedules', client?.getBaseUrl()],
    queryFn: ({ signal }) =>
      client!.collectionSchedule({ action: 'list', offset: 0, limit: 50 }, signal),
    enabled: Boolean(client),
    retry: false,
  });

  const schedules: CollectionScheduleRecord[] = useMemo(() => {
    const raw = schedulesQuery.data;
    if (raw && 'items' in raw && Array.isArray(raw.items)) {
      return raw.items as CollectionScheduleRecord[];
    }
    return [];
  }, [schedulesQuery.data]);

  const handleHostControl = async (action: 'start' | 'stop' | 'restart') => {
    setHostBusy(true);
    setErrorMsg(null);
    try {
      await controlRuntime(action);
      await refreshBootstrap();
      pushToast(`런타임 ${action} 명령을 실행했습니다.`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : `런타임 ${action} 실패`);
    } finally {
      setHostBusy(false);
    }
  };

  const handleSaveHostConfig = async () => {
    setHostBusy(true);
    setErrorMsg(null);
    try {
      await updateRuntimeConfig({
        domain: domain.trim(),
        publicPort: Number(publicPort),
        authMode,
        tradingMcpEnabled,
        balancePrivacyMasked: true,
      });
      await refreshBootstrap();
      pushToast('런타임 구성을 저장했습니다. 네트워크/인증 변경 시 자동 재시작됩니다.', 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '런타임 구성 저장 실패');
    } finally {
      setHostBusy(false);
    }
  };

  const handleCopyOwnerCode = async () => {
    try {
      const res = await copyOAuthOwnerCode();
      pushToast(res.copied ? 'OAuth 오너 승인 코드를 클립보드에 복사했습니다.' : '복사할 코드가 없습니다.', res.copied ? 'ok' : 'warn');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'OAuth 코드 복사 실패');
    }
  };

  const handleCopyDataRoot = async (path: string) => {
    try {
      await navigator.clipboard.writeText(path);
      setDataRootCopied(true);
      window.setTimeout(() => setDataRootCopied(false), 1400);
    } catch {
      pushToast('데이터 루트를 클립보드에 복사하지 못했습니다.', 'warn');
    }
  };

  const handleReadLogs = async () => {
    setHostBusy(true);
    setErrorMsg(null);
    try {
      const res = await readRuntimeLogs(65536);
      setLogsText(res.content);
      setLogPath(res.logPath);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '런타임 로그 조회 실패');
    } finally {
      setHostBusy(false);
    }
  };

  const handleRevokeOAuth = async (clientId?: string, purgeClients = true) => {
    if (!client) return;
    setOauthBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.revokeOAuthGrants(clientId, purgeClients);
      await queryClient.invalidateQueries({ queryKey: ['oauth-grants'] });
      await oauthGrantsQuery.refetch();
      inspectEvidence({
        kind: 'OAUTH REVOKE',
        title: clientId
          ? `클라이언트 ${purgeClients ? '삭제 및 ' : ''}회수: ${clientId}`
          : purgeClients
            ? '전체 OAuth 클라이언트 목록 비우기 및 토큰 회수'
            : '전체 OAuth 토큰 회수 (클라이언트 유지)',
        rawJson: res,
      });
      const revokedTokens =
        (res.revoked_access_tokens ?? 0) +
        (res.revoked_refresh_tokens ?? 0) +
        (res.revoked_persisted_refresh_grants ?? 0);
      const removedClients = res.removed_clients ?? 0;
      pushToast(
        clientId
          ? `클라이언트 ${removedClients > 0 ? '목록 삭제 완료' : '토큰 회수 완료'} (토큰 ${revokedTokens}개 폐기)`
          : purgeClients
            ? `OAuth 전체 정리 완료 — 클라이언트 ${removedClients}개 삭제 · 토큰 ${revokedTokens}개 폐기`
            : `모든 OAuth 토큰(${revokedTokens}개)을 즉시 회수했습니다.`,
        'ok',
      );
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'OAuth 회수 실패');
    } finally {
      setOauthBusy(false);
    }
  };

  const handlePruneAllStorage = async () => {
    if (!client) return;
    setStorageBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.pruneStorage({ target: 'all', keep_recent: 5, compact: true });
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
      inspectEvidence({ kind: 'STORAGE PRUNE ALL', title: 'SQLite 일괄 정리 + VACUUM 완료', rawJson: res }, true);
      pushToast(
        `SQLite 정리 완료! ${formatBytes(res.reclaimed_bytes)} 회수 (데이터셋 ${res.deleted_datasets}건 · 작업 ${res.deleted_jobs}건 삭제)`,
        'ok',
      );
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : 'SQLite 일괄 정리 실패');
    } finally {
      setStorageBusy(false);
    }
  };

  const handleSampleGrowth = async () => {
    if (!client) return;
    setStorageBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.storageMaintenanceGrowth(earlierSample);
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
      setErrorMsg(err instanceof Error ? err.message : '저장소 증가율 조회 실패');
    } finally {
      setStorageBusy(false);
    }
  };

  const handleStorageOp = async (
    label: string,
    payload: Record<string, unknown>,
  ) => {
    if (!client) return;
    setStorageBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.storageMaintenanceAction(payload);
      await queryClient.invalidateQueries({ queryKey: ['storage-usage'] });
      await queryClient.invalidateQueries({ queryKey: ['storage-backups'] });
      inspectEvidence({ kind: 'STORAGE MAINTENANCE', title: label, rawJson: res }, true);
      pushToast(`${label} 완료`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : `${label} 실패`);
    } finally {
      setStorageBusy(false);
    }
  };

  const handleToggleSchedule = async (sched: CollectionScheduleRecord, action: 'pause' | 'resume') => {
    if (!client) return;
    setScheduleBusy(true);
    setErrorMsg(null);
    try {
      await client.collectionSchedule({ action, schedule_id: sched.id });
      await queryClient.invalidateQueries({ queryKey: ['collection-schedules'] });
      pushToast(
        action === 'pause' ? '정기 수집 스케줄을 일시중지했습니다.' : '정기 수집 스케줄을 재개했습니다.',
        'ok',
      );
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '정기 수집 스케줄 상태 변경 실패');
    } finally {
      setScheduleBusy(false);
    }
  };

  const handleDeleteSchedule = async (sched: CollectionScheduleRecord) => {
    if (!client) return;
    setScheduleBusy(true);
    setErrorMsg(null);
    try {
      if (sched.status === 'active') {
        await client.collectionSchedule({ action: 'pause', schedule_id: sched.id });
      }
      await client.deleteResource('schedule', sched.id);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['collection-schedules'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
      pushToast(`정기 수집 스케줄을 삭제했습니다 (${sched.request.markets.join(', ')})`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '정기 수집 스케줄 삭제 실패');
    } finally {
      setScheduleBusy(false);
    }
  };

  const handlePruneInactiveSchedules = async () => {
    if (!client) return;
    setScheduleBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.pruneStorage({
        target: 'schedules_inactive',
        keep_recent: 0,
        compact: false,
      });
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['collection-schedules'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
      pushToast(`비활성 스케줄 ${res.deleted_schedules}건을 정리했습니다.`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '비활성 스케줄 정리 실패');
    } finally {
      setScheduleBusy(false);
    }
  };

  const handlePruneDatasets = async () => {
    if (!client) return;
    setScheduleBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.pruneStorage({
        target: 'datasets',
        keep_recent: 0,
        compact: false,
      });
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['datasets-catalog'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
      pushToast(
        `미참조 데이터셋 ${res.deleted_datasets}건을 정리했습니다 (${formatBytes(res.reclaimed_bytes)} 회수).`,
        'ok',
      );
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '미참조 데이터셋 정리 실패');
    } finally {
      setScheduleBusy(false);
    }
  };

  const handleDeleteDataset = async (datasetId: string) => {
    if (!client) return;
    setScheduleBusy(true);
    setErrorMsg(null);
    try {
      await client.deleteResource('dataset', datasetId);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['datasets-catalog'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
      pushToast(`데이터셋을 삭제했습니다: ${datasetId.slice(0, 18)}…`, 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '데이터셋 삭제 실패');
    } finally {
      setScheduleBusy(false);
    }
  };

  const usage = storageUsageQuery.data ?? null;
  const limitBytes = usage?.sqlite?.limit_bytes ?? 8 * 1024 * 1024 * 1024;
  const dbMainPct = ratioPercent(usage?.sqlite?.allocated_bytes ?? 0, limitBytes) ?? 0;
  const walPct = ratioPercent(usage?.sqlite?.wal_bytes ?? 0, limitBytes) ?? 0;
  const rawPct = ratioPercent(usage?.raw_bytes ?? 0, limitBytes) ?? 0;

  const datasetCatalog = datasetsCatalogQuery.data;
  const datasetItems = datasetCatalog?.items ?? [];
  const datasetTotalCount = datasetCatalog?.total_count ?? datasetItems.length;
  const datasetUnreferencedCount =
    datasetCatalog?.unreferenced_count ?? datasetItems.filter((item) => !item.referenced).length;
  const inactiveScheduleCount = schedules.filter((s) => s.status !== 'active').length;

  const tunnelStatus: { tone: 'ok' | 'muted'; label: string } = !inTauri
    ? { tone: 'muted', label: '루프백 진단 모드' }
    : runtimeStatus?.externalTunnelDetected
      ? { tone: 'ok', label: '터널 연결됨 (외부 데몬)' }
      : runtimeStatus?.tunnelRunning
        ? { tone: 'ok', label: '터널 실행 중' }
        : { tone: 'muted', label: '터널 미감지' };

  const exchangeReadMode = tradingControl?.exchange_read_mode;
  const upbitCredsConfigured = runtimeStatus?.upbitCredentialsConfigured;
  const upbitStatus: { tone: 'ok' | 'warn' | 'muted'; label: string } = (() => {
    if (inTauri && upbitCredsConfigured === true && exchangeReadMode === 'LIVE_READ') {
      return { tone: 'ok', label: 'Upbit API 연결됨 · .env 0600 · 실계좌 조회' };
    }
    if (exchangeReadMode === 'MOCK') {
      return { tone: 'warn', label: 'Upbit API 미연결 (.env 0600 확인)' };
    }
    if (exchangeReadMode === 'LIVE_READ' || upbitCredsConfigured === true) {
      return { tone: 'ok', label: 'Upbit API 연결됨 (LIVE_READ)' };
    }
    if (upbitCredsConfigured === false) {
      return { tone: 'warn', label: 'Upbit API 미연결 (.env 0600 확인)' };
    }
    if (client && tradingControlQuery.isLoading) {
      return { tone: 'muted', label: 'Upbit API 상태 확인 중' };
    }
    return { tone: 'warn', label: 'Upbit API 미연결 (.env 0600 확인)' };
  })();

  const desktopPort =
    typeof runtimeStatus?.desktopPort === 'number' && runtimeStatus.desktopPort > 0
      ? runtimeStatus.desktopPort
      : null;
  const controlChannelLabel = desktopPort
    ? `Desktop 루프백 127.0.0.1:${desktopPort}`
    : client?.getBaseUrl() || null;

  // The host reports the root it passes to the backend; absent means unknown, not empty.
  const dataRoot =
    typeof runtimeStatus?.dataRoot === 'string' && runtimeStatus.dataRoot.length > 0
      ? runtimeStatus.dataRoot
      : null;
  const dataRootParts = dataRoot ? splitMiddleTruncation(dataRoot) : null;
  // Mode comes from the host's saved configuration, not from the unsaved form selection.
  const dataRootHelper =
    bootstrap?.authMode === 'none'
      ? '공개(no-auth) 모드에서는 CLI 통로가 열리지 않습니다'
      : bootstrap?.authMode === 'oauth'
        ? 'spot-lab CLI가 이 경로를 자동으로 사용합니다 (SPOT_LAB_DATA_ROOT로 바꿀 수 있음)'
        : null;

  return (
    <section className="flex-1 flex flex-col min-h-0 overflow-hidden text-xs">
      {/* Header */}
      <div className="shrink-0 px-4 py-2 bg-[var(--card)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2.5">
          <h1 className="text-sm font-semibold">서버 · 시스템</h1>
          <StatusBadge tone={transportMode === 'OFFLINE_DISCONNECTED' ? 'warn' : 'ok'}>
            {transportMode}
          </StatusBadge>
        </div>
        <button
          type="button"
          onClick={() => setWsDrawerOpen(true)}
          className="h-7 px-2.5 rounded badge-info font-medium"
        >
          WebSocket 헬스 모니터 열기
        </button>
      </div>

      {errorMsg ? (
        <div className="px-4 pt-3 shrink-0">
          <ErrorBanner message={errorMsg} />
        </div>
      ) : null}

      <div className="flex-1 overflow-y-auto scroll-thin p-4 grid grid-cols-1 lg:grid-cols-2 gap-4 content-start">
        {/* Panel 1: Tauri Runtime / Standalone Loopback Config */}
        <div className="bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 font-semibold text-sm">
              <Server className="w-4 h-4 text-[var(--primary)]" />
              <span>로컬 MCP 서버 · Tauri 호스트 · 터널</span>
            </div>
            <StatusBadge tone={runtimeStatus?.state?.toLowerCase() === 'running' ? 'ok' : 'muted'}>
              {inTauri ? (runtimeStatus?.state ?? 'UNKNOWN').toUpperCase() : 'STANDALONE BROWSER'}
            </StatusBadge>
          </div>

          <div
            data-testid="system-connectivity-strip"
            className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] divide-y divide-[var(--border)] text-[11px]"
          >
            <div className="pb-2 flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 text-[var(--muted-foreground)] font-medium">
                <Globe className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
                <span>Cloudflare 터널</span>
              </div>
              <div className="flex flex-wrap items-center justify-end gap-1.5 min-w-0">
                <StatusBadge tone={tunnelStatus.tone} mono={false}>
                  {tunnelStatus.label}
                </StatusBadge>
                {inTauri && runtimeStatus?.publicUrl ? (
                  <span
                    className="num text-[11px] text-[var(--muted-foreground)] truncate max-w-[240px]"
                    title={runtimeStatus.publicUrl}
                  >
                    {runtimeStatus.publicUrl}
                  </span>
                ) : null}
              </div>
            </div>

            <div className="py-2 flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 text-[var(--muted-foreground)] font-medium">
                <ShieldCheck className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
                <span>Upbit 실계좌 API</span>
              </div>
              <StatusBadge tone={upbitStatus.tone} mono={false}>
                {upbitStatus.label}
              </StatusBadge>
            </div>

            <div className="py-2 flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 text-[var(--muted-foreground)] font-medium">
                <Radio className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
                <span>전용 제어 채널</span>
              </div>
              {controlChannelLabel ? (
                <span className="num text-[11px] text-[var(--foreground)] break-all text-right">
                  {controlChannelLabel}
                </span>
              ) : (
                <StatusBadge tone="muted" mono={false}>
                  미연결
                </StatusBadge>
              )}
            </div>

            <div data-testid="system-data-root-row" className="pt-2 flex flex-wrap items-center justify-between gap-x-2 gap-y-1">
              <div className="flex items-center gap-1.5 text-[var(--muted-foreground)] font-medium">
                <HardDrive className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
                <span>데이터 루트</span>
              </div>
              {dataRoot && dataRootParts ? (
                <div className="flex items-center justify-end gap-1.5 min-w-0 flex-1">
                  <span
                    data-testid="system-data-root-value"
                    className="num text-[11px] text-[var(--foreground)] min-w-0 flex"
                    title={dataRoot}
                  >
                    {dataRootParts.head ? (
                      <span className="truncate min-w-0">{dataRootParts.head}</span>
                    ) : null}
                    <span className={dataRootParts.head ? 'shrink-0 whitespace-pre' : 'truncate min-w-0'}>
                      {dataRootParts.tail}
                    </span>
                  </span>
                  <button
                    type="button"
                    onClick={() => void handleCopyDataRoot(dataRoot)}
                    title="데이터 루트 경로 복사"
                    aria-label="데이터 루트 경로 복사"
                    className="h-5 w-5 shrink-0 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] inline-flex items-center justify-center"
                  >
                    {dataRootCopied ? (
                      <Check className="w-3 h-3 text-[var(--success)]" strokeWidth={1.75} />
                    ) : (
                      <Copy className="w-3 h-3 text-[var(--muted-foreground)]" strokeWidth={1.5} />
                    )}
                  </button>
                </div>
              ) : (
                <StatusBadge tone="muted" mono={false}>
                  미확인
                </StatusBadge>
              )}
              {dataRoot && dataRootHelper ? (
                <div
                  data-testid="system-data-root-helper"
                  className="basis-full text-[10px] text-[var(--muted-foreground)]"
                >
                  {dataRootHelper}
                </div>
              ) : null}
            </div>
          </div>

          {!inTauri ? (
            <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
              <div className="font-semibold text-[var(--warning)]">
                Tauri 데스크톱 호스트 외부에서 실행 중 (Standalone 진단 연결)
              </div>
              <div className="grid grid-cols-1 gap-2">
                <input
                  type="text"
                  value={standaloneUrl}
                  onChange={(e) => setStandaloneUrl(e.target.value)}
                  placeholder="http://127.0.0.1:8130"
                  className="h-8 px-2.5 rounded border border-[var(--border)] bg-[var(--card)] num"
                />
                <input
                  type="password"
                  value={standaloneToken}
                  onChange={(e) => setStandaloneToken(e.target.value)}
                  placeholder="SERVICE_DESKTOP_ACCESS_TOKEN (64-hex)"
                  className="h-8 px-2.5 rounded border border-[var(--border)] bg-[var(--card)] num"
                />
              </div>
              <div className="flex gap-2">
                <button
                  type="button"
                  onClick={() => connectStandalone(standaloneUrl, standaloneToken)}
                  className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold"
                >
                  로컬 루프백 연결
                </button>
                {client ? (
                  <button
                    type="button"
                    onClick={disconnectStandalone}
                    className="h-7 px-3 rounded border border-[var(--border)] bg-[var(--card)]"
                  >
                    연결 해제
                  </button>
                ) : null}
              </div>
            </div>
          ) : (
            <>
              <div className="grid grid-cols-2 gap-2.5">
                <div>
                  <label className="block text-[var(--muted-foreground)] mb-1">공개 도메인</label>
                  <input
                    type="text"
                    value={domain}
                    onChange={(e) => setDomain(e.target.value)}
                    className="w-full h-8 px-2 rounded border border-[var(--border)] bg-[var(--background)] num"
                  />
                </div>
                <div>
                  <label className="block text-[var(--muted-foreground)] mb-1">공개 리스너 포트</label>
                  <input
                    type="number"
                    min={1}
                    max={65535}
                    value={publicPort}
                    onChange={(e) => setPublicPort(Number(e.target.value))}
                    className="w-full h-8 px-2 rounded border border-[var(--border)] bg-[var(--background)] num"
                  />
                </div>
                <div>
                  <label className="block text-[var(--muted-foreground)] mb-1">인증 모드</label>
                  <select
                    value={authMode}
                    onChange={(e) => setAuthMode(e.target.value)}
                    className="w-full h-8 px-2 rounded border border-[var(--border)] bg-[var(--background)] num"
                  >
                    <option value="oauth">OAuth 2.1 + S256 PKCE</option>
                    <option value="none">Local None (루프백 전용)</option>
                  </select>
                </div>
                <div className="flex items-end pb-1">
                  <label className="inline-flex items-center gap-1.5 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={tradingMcpEnabled}
                      onChange={(e) => setTradingMcpEnabled(e.target.checked)}
                      className="accent-[var(--primary)]"
                    />
                    <span>Trading MCP 노출 (스위치는 항상 OFF 기동)</span>
                  </label>
                </div>
              </div>

              <div className="flex flex-wrap gap-1.5 pt-1">
                <button
                  type="button"
                  disabled={hostBusy}
                  onClick={() => void handleSaveHostConfig()}
                  className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-medium"
                >
                  설정 저장
                </button>
                <button
                  type="button"
                  disabled={hostBusy}
                  onClick={() => void handleHostControl('start')}
                  className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] inline-flex items-center gap-1"
                >
                  <Play className="w-3 h-3" /> 시작
                </button>
                <button
                  type="button"
                  disabled={hostBusy}
                  onClick={() => void handleHostControl('restart')}
                  className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] inline-flex items-center gap-1"
                >
                  <RotateCw className="w-3 h-3" /> 재시작
                </button>
                <button
                  type="button"
                  disabled={hostBusy}
                  onClick={() => void handleHostControl('stop')}
                  className="h-7 px-2.5 rounded badge-err inline-flex items-center gap-1"
                >
                  <Square className="w-3 h-3" /> 중지
                </button>
                <button
                  type="button"
                  onClick={() => void handleCopyOwnerCode()}
                  className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] inline-flex items-center gap-1"
                >
                  <Copy className="w-3 h-3" /> OAuth 코드 복사
                </button>
                <button
                  type="button"
                  disabled={hostBusy}
                  onClick={() => void handleReadLogs()}
                  className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)]"
                >
                  로그 불러오기
                </button>
              </div>

              {logsText ? (
                <div className="space-y-1">
                  <div className="num text-[11px] text-[var(--muted-foreground)]">{logPath}</div>
                  <pre className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] num text-[11px] max-h-48 overflow-auto scroll-thin whitespace-pre-wrap">
                    {logsText}
                  </pre>
                </div>
              ) : null}
            </>
          )}
        </div>

        {/* Panel 2: Active OAuth Clients & Immediate Revoke */}
        <div className="bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 font-semibold text-sm">
              <KeyRound className="w-4 h-4 text-[var(--primary)]" />
              <span>OAuth 클라이언트 · 회수 및 목록 정리</span>
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              <button
                type="button"
                disabled={!client || oauthBusy}
                onClick={() => {
                  void oauthGrantsQuery.refetch();
                  pushToast('OAuth 클라이언트 목록을 새로고침했습니다.', 'info');
                }}
                className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)]"
                title="새로고침"
              >
                <RefreshCw className="w-3 h-3" />
              </button>
              <button
                type="button"
                disabled={!client || oauthBusy}
                onClick={() => void handleRevokeOAuth(undefined, false)}
                className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-40"
                title="등록된 클라이언트는 유지하고 발급된 토큰만 폐기합니다"
              >
                토큰만 끊기
              </button>
              <button
                type="button"
                disabled={!client || oauthBusy}
                onClick={() => void handleRevokeOAuth(undefined, true)}
                className="h-6 px-2.5 rounded badge-err font-semibold disabled:opacity-40"
                title="모든 토큰을 폐기하고 동적 등록된(비고정) 클라이언트를 SQLite/메모리에서 완전히 삭제합니다"
              >
                {oauthBusy ? '정리 중…' : '전체 회수 · 목록 비우기'}
              </button>
            </div>
          </div>

          <p className="text-[11px] text-[var(--muted-foreground)] leading-relaxed">
            &ldquo;전체 회수 · 목록 비우기&rdquo;를 누르면 발급된 토큰을 폐기하고 동적 등록된 클라이언트(Codex, Probe 등)를 메모리와 SQLite에서 완전히 삭제합니다.
          </p>

          <div className="rounded border border-[var(--border)] overflow-hidden max-h-96 overflow-y-auto scroll-thin">
            <table className="w-full text-left border-collapse">
              <thead className="bg-[var(--content)] border-b border-[var(--border)] text-[var(--muted-foreground)] sticky top-0">
                <tr>
                  <th className="px-2.5 py-1.5 font-medium">클라이언트</th>
                  <th className="px-2.5 py-1.5 font-medium">권한 (Scope)</th>
                  <th className="px-2.5 py-1.5 text-right font-medium">회수 · 삭제</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-[var(--border)] num">
                {(oauthGrantsQuery.data?.clients ?? []).length === 0 ? (
                  <tr>
                    <td colSpan={3} className="px-3 py-4 text-center font-sans text-[var(--muted-foreground)]">
                      {client ? '등록된 OAuth 클라이언트가 없습니다 (깨끗함).' : 'Desktop 연결 필요'}
                    </td>
                  </tr>
                ) : (
                  oauthGrantsQuery.data!.clients.map((c) => {
                    const scopeStr =
                      c.active_scopes && c.active_scopes.length > 0
                        ? c.active_scopes.join(' ')
                        : c.scope || (c.scopes && c.scopes.length > 0 ? c.scopes.join(' ') : '토큰 없음');
                    const hasControl = scopeStr.includes('trading:control');
                    return (
                      <tr key={c.client_id}>
                        <td className="px-2.5 py-1.5 min-w-0">
                          <div className="flex items-center gap-1.5">
                            <span className="font-semibold text-[var(--foreground)] break-all">
                              {c.client_name ?? c.client_id}
                            </span>
                            {c.pinned ? <StatusBadge tone="muted">고정</StatusBadge> : null}
                          </div>
                          <div className="text-[10px] text-[var(--muted-foreground)] break-all">
                            {c.client_id} · access {c.active_access_tokens ?? 0} · refresh{' '}
                            {c.active_refresh_tokens ?? 0}
                          </div>
                        </td>
                        <td className="px-2.5 py-1.5">
                          <StatusBadge
                            tone={hasControl ? 'err' : scopeStr === '토큰 없음' ? 'muted' : 'info'}
                          >
                            {scopeStr}
                          </StatusBadge>
                        </td>
                        <td className="px-2.5 py-1.5 text-right font-sans shrink-0">
                          <button
                            type="button"
                            disabled={oauthBusy}
                            onClick={() => void handleRevokeOAuth(c.client_id, true)}
                            className="px-2 py-0.5 rounded badge-err disabled:opacity-40"
                          >
                            {c.pinned ? '토큰 회수' : '회수 · 삭제'}
                          </button>
                        </td>
                      </tr>
                    );
                  })
                )}
              </tbody>
            </table>
          </div>
        </div>

        {/* Panel 3: Storage Maintenance (8 GiB Quota, Growth, Backup, WAL Checkpoint, Compact) */}
        <div className="bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2 font-semibold text-sm">
              <HardDrive className="w-4 h-4 text-[var(--primary)]" />
              <span>SQLite 저장소 헬스 · 쿼터</span>
            </div>
            <span className="num font-medium">
              {usage
                ? `${formatBytes(usage.sqlite.effective_db_bytes)} / ${formatBytes(limitBytes)}`
                : '—'}
            </span>
          </div>

          <div className="h-3 rounded bg-[var(--background)] border border-[var(--border)] overflow-hidden flex">
            <div className="h-full bg-[var(--chart-1)]" style={{ width: `${dbMainPct}%` }} title="SQLite Main DB" />
            <div className="h-full bg-[var(--chart-4)]" style={{ width: `${walPct}%` }} title="SQLite WAL" />
            <div className="h-full bg-[var(--chart-3)]" style={{ width: `${Math.min(100 - dbMainPct - walPct, rawPct)}%` }} title="Raw Objects" />
          </div>

          <div className="grid grid-cols-2 sm:grid-cols-3 gap-2 text-[11px] num">
            <div>Main DB: {formatBytes(usage?.sqlite.allocated_bytes)}</div>
            <div>WAL: {formatBytes(usage?.sqlite.wal_bytes)}</div>
            <div>Raw: {formatBytes(usage?.raw_bytes)}</div>
            <div>Sealed: {formatBytes(usage?.sealed_ledger_bytes)}</div>
            <div>Exports: {formatBytes(usage?.exports_bytes)}</div>
            <div>
              Backups: {formatBytes(usage?.managed_backup_bytes)} ({usage?.managed_backup_count ?? 0}/
              {usage?.managed_backup_limit_count ?? 8})
            </div>
          </div>

          <button
            type="button"
            disabled={!client || storageBusy}
            onClick={() => void handlePruneAllStorage()}
            className="w-full h-8 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold inline-flex items-center justify-center gap-1.5 disabled:opacity-40"
          >
            <Sparkles className="w-3.5 h-3.5" />
            <span>
              {storageBusy
                ? 'SQLite 일괄 정리 및 VACUUM 압축 중…'
                : '원클릭 SQLite 일괄 정리 + VACUUM 압축 (미참조 데이터셋·작업 정리)'}
            </span>
          </button>

          {pruneOutcome ? (
            <div className="p-2.5 rounded badge-ok text-[11px] num space-y-1">
              <div className="font-sans font-semibold">
                일괄 정리 완료: {formatBytes(pruneOutcome.reclaimed_bytes)} 물리 공간 회수
              </div>
              <div>
                DB 크기: {formatBytes(pruneOutcome.before.effective_db_bytes)} →{' '}
                {formatBytes(pruneOutcome.after.effective_db_bytes)} / 한도{' '}
                {formatBytes(pruneOutcome.after.limit_bytes)}
              </div>
              <div className="font-sans">
                삭제 내역: 데이터셋 {pruneOutcome.deleted_datasets}건 · 수집작업 {pruneOutcome.deleted_jobs}건 ·
                스케줄이력 {pruneOutcome.pruned_schedule_fires}건 · 종료세션{' '}
                {pruneOutcome.deleted_paper_sessions}건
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
              WAL 체크포인트
            </button>
            <button
              type="button"
              disabled={!client || storageBusy}
              onClick={() => void handleStorageOp('물리 압축 (VACUUM)', { action: 'compact' })}
              className="h-7 px-2.5 rounded badge-warn disabled:opacity-40"
            >
              Compact (VACUUM)
            </button>
          </div>

          {growthResult ? (
            <div className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] text-[11px] num space-y-1">
              <div>샘플 시각: {formatUtcShort(growthResult.sample.observed_at_utc)}</div>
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

          {backupsQuery.data ? (
            <div className="text-[11px] text-[var(--muted-foreground)] num">
              관리 백업 목록 조회됨 ({Array.isArray(backupsQuery.data.backups) ? backupsQuery.data.backups.length : 0}건)
            </div>
          ) : null}
        </div>

        {/* Panel 4: Collected Datasets & Periodic Collection Schedules (Observer + 1-Click Cleanup) */}
        <div className="bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 font-semibold text-sm">
              <Database className="w-4 h-4 text-[var(--primary)]" />
              <span>수집 데이터셋 · 정기 수집 현황</span>
            </div>
            <button
              type="button"
              disabled={!client || scheduleBusy}
              onClick={() => {
                void datasetsCatalogQuery.refetch();
                void schedulesQuery.refetch();
                pushToast('데이터셋 및 정기 수집 현황을 새로고침했습니다.', 'info');
              }}
              className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-40"
              title="새로고침"
            >
              <RefreshCw className="w-3 h-3" />
            </button>
          </div>

          {/* Dataset Summary + 1-Click Unreferenced Prune */}
          <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="space-y-0.5">
                <div className="font-semibold text-[var(--foreground)]">수집 데이터셋</div>
                <div className="text-[11px] text-[var(--muted-foreground)] num">
                  {client
                    ? `전체 ${datasetTotalCount}건 · 미참조 ${datasetUnreferencedCount}건`
                    : 'Desktop 연결 필요'}
                </div>
              </div>
              <button
                type="button"
                disabled={!client || scheduleBusy || datasetUnreferencedCount === 0}
                onClick={() => void handlePruneDatasets()}
                className="h-7 px-2.5 rounded badge-warn font-medium inline-flex items-center gap-1 disabled:opacity-40"
              >
                <Trash2 className="w-3 h-3" />
                <span>미참조 데이터셋 정리</span>
              </button>
            </div>

            {datasetItems.length > 0 ? (
              <div className="max-h-36 overflow-y-auto scroll-thin rounded border border-[var(--border)] bg-[var(--card)] divide-y divide-[var(--border)]">
                {datasetItems.slice(0, 8).map((ds) => (
                  <div
                    key={ds.dataset_id}
                    className="px-2.5 py-1.5 flex items-center justify-between gap-2 text-[11px]"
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
                      <div className="text-[10px] text-[var(--muted-foreground)] num">
                        {ds.row_count.toLocaleString()}행 · {formatUtcShort(ds.range_start)} →{' '}
                        {formatUtcShort(ds.range_end)}
                      </div>
                    </div>
                    {!ds.referenced ? (
                      <button
                        type="button"
                        disabled={scheduleBusy}
                        onClick={() => void handleDeleteDataset(ds.dataset_id)}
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

          {/* Periodic Collection Schedules */}
          <div className="space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 font-semibold text-[var(--foreground)]">
                <Clock className="w-3.5 h-3.5 text-[var(--primary)]" />
                <span>정기 수집 스케줄 ({schedules.length}건)</span>
              </div>
              <button
                type="button"
                disabled={!client || scheduleBusy || inactiveScheduleCount === 0}
                onClick={() => void handlePruneInactiveSchedules()}
                className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] text-[11px] disabled:opacity-40"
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
                <tbody className="divide-y divide-[var(--border)] text-[11px]">
                  {schedules.length === 0 ? (
                    <tr>
                      <td colSpan={3} className="px-3 py-4 text-center text-[var(--muted-foreground)]">
                        {client
                          ? '등록된 정기 수집 스케줄이 없습니다. AI 에이전트(MCP)가 캔들 정기 수집을 등록하면 여기에 표시됩니다.'
                          : 'Desktop 연결 필요'}
                      </td>
                    </tr>
                  ) : (
                    schedules.map((sched) => (
                      <tr key={sched.id}>
                        <td className="px-2.5 py-1.5 min-w-0">
                          <div className="font-medium num truncate">
                            {sched.request.markets.join(', ')} · {sched.request.interval}
                          </div>
                          <div className="text-[10px] text-[var(--muted-foreground)] num">
                            {formatCadenceKo(sched.request.cadence_seconds)} · 최근 완료{' '}
                            {formatUtcShort(sched.last_success_boundary)}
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
                                disabled={scheduleBusy}
                                onClick={() => void handleToggleSchedule(sched, 'pause')}
                                className="px-2 py-0.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-0.5 disabled:opacity-40"
                              >
                                <Pause className="w-2.5 h-2.5" />
                                <span>일시중지</span>
                              </button>
                            ) : (
                              <button
                                type="button"
                                disabled={scheduleBusy}
                                onClick={() => void handleToggleSchedule(sched, 'resume')}
                                className="px-2 py-0.5 rounded badge-info inline-flex items-center gap-0.5 disabled:opacity-40"
                              >
                                <Play className="w-2.5 h-2.5" />
                                <span>재개</span>
                              </button>
                            )}
                            <button
                              type="button"
                              disabled={scheduleBusy}
                              onClick={() => void handleDeleteSchedule(sched)}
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
        </div>
      </div>
    </section>
  );
}
