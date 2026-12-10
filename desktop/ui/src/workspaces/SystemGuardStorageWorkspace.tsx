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
  formatClock,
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
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';

/** Keep the head flexible and the tail (the distinguishing leaf) rigid so the middle is what gets cut. */
const DATA_ROOT_TAIL_CHARS = 28;

function splitMiddleTruncation(value: string): { head: string; tail: string } {
  if (value.length <= DATA_ROOT_TAIL_CHARS * 2) return { head: '', tail: value };
  return {
    head: value.slice(0, value.length - DATA_ROOT_TAIL_CHARS),
    tail: value.slice(-DATA_ROOT_TAIL_CHARS),
  };
}

const TRANSPORT_LABEL_KO: Record<string, string> = {
  TAURI_CONNECTED: 'Tauri 호스트 연결됨',
  STANDALONE_CONNECTED: '루프백 직접 연결됨',
  OFFLINE_DISCONNECTED: '연결 안 됨',
};

const RUNTIME_STATE_LABEL_KO: Record<string, string> = {
  running: '실행 중',
  stopped: '중지됨',
  starting: '시작 중',
  stopping: '중지 중',
  failed: '실패',
  error: '오류',
};

/** An unknown state prints as itself; a missing state is "확인 안 됨", never a guess. */
function runtimeStateLabel(state: string | null | undefined): string {
  if (!state) return '확인 안 됨';
  return RUNTIME_STATE_LABEL_KO[state.toLowerCase()] ?? state;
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

  // Tier T2: each irreversible action on this machine states what and how many before it runs.
  type SystemConfirm =
    | { kind: 'prune-all' }
    | { kind: 'revoke-all' }
    | { kind: 'revoke-client'; clientId: string; label: string; pinned: boolean }
    | { kind: 'delete-schedule'; schedule: CollectionScheduleRecord }
    | { kind: 'prune-schedules' }
    | { kind: 'prune-datasets' }
    | { kind: 'delete-dataset'; datasetId: string; label: string };
  const [confirm, setConfirm] = useState<SystemConfirm | null>(null);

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

  const oauthClients = oauthGrantsQuery.data?.clients ?? [];
  const oauthStatus = deriveQueryStatus({
    isPending: oauthGrantsQuery.isPending && Boolean(client),
    isError: oauthGrantsQuery.isError,
    hasData: oauthGrantsQuery.data !== undefined,
    isEmpty: oauthClients.length === 0,
  });
  const usageStatus = deriveQueryStatus({
    isPending: storageUsageQuery.isPending && Boolean(client),
    isError: storageUsageQuery.isError,
    hasData: storageUsageQuery.data !== undefined,
    isEmpty: false,
  });
  const datasetsStatus = deriveQueryStatus({
    isPending: datasetsCatalogQuery.isPending && Boolean(client),
    isError: datasetsCatalogQuery.isError,
    hasData: datasetsCatalogQuery.data !== undefined,
    isEmpty: false,
  });
  const schedulesStatus = deriveQueryStatus({
    isPending: schedulesQuery.isPending && Boolean(client),
    isError: schedulesQuery.isError,
    hasData: schedulesQuery.data !== undefined,
    isEmpty: schedules.length === 0,
  });
  // A count is unknown, not zero, until its list has loaded.
  const datasetCountsKnown = datasetsCatalogQuery.data !== undefined;
  const schedulesKnown = schedulesQuery.data !== undefined;

  const scrollToPanel = (id: string) => {
    document.getElementById(id)?.scrollIntoView?.({ block: 'start', behavior: 'smooth' });
  };

  const confirmCopy = (() => {
    if (!confirm) return null;
    switch (confirm.kind) {
      case 'prune-all':
        return {
          title: 'SQLite 일괄 정리와 물리 압축(VACUUM)',
          description:
            '미참조 데이터셋·수집 작업·스케줄 이력·종료된 모의투자 세션을 지우고, 최근 5개만 남긴 뒤 데이터베이스 파일을 압축합니다. 압축 중에는 쓰기가 잠시 멈춥니다.',
          count: datasetCountsKnown ? datasetUnreferencedCount : null,
          countUnit: '건 (미참조 데이터셋)',
          confirmLabel: '일괄 정리 + VACUUM 실행',
          note: '작업·세션·스케줄 이력의 정확한 개수는 실행 전에 알 수 없습니다. 결과는 완료 후 표시됩니다.',
        };
      case 'revoke-all':
        return {
          title: '모든 OAuth 토큰 회수와 클라이언트 목록 비우기',
          description:
            '발급된 모든 토큰을 폐기하고 동적 등록된 클라이언트(Codex, Probe 등)를 메모리와 SQLite에서 삭제합니다. 연결된 AI 에이전트는 다시 인증해야 합니다.',
          count: oauthGrantsQuery.data ? oauthClients.length : null,
          countUnit: '개 클라이언트',
          confirmLabel: '전체 회수 · 목록 비우기',
        };
      case 'revoke-client':
        return {
          title: confirm.pinned ? '클라이언트 토큰 회수' : '클라이언트 회수와 삭제',
          description: confirm.label,
          count: 1,
          countUnit: '개 클라이언트',
          confirmLabel: confirm.pinned ? '토큰 회수' : '클라이언트 회수 · 삭제',
        };
      case 'delete-schedule':
        return {
          title: '정기 수집 스케줄 삭제',
          description: `${confirm.schedule.request.markets.join(', ')} · ${confirm.schedule.request.interval}`,
          count: 1,
          countUnit: '건',
          confirmLabel: '스케줄 1건 삭제',
        };
      case 'prune-schedules':
        return {
          title: '비활성 정기 수집 스케줄 정리',
          description: '일시중지되었거나 차단된 스케줄을 삭제합니다. 활성 스케줄은 남습니다.',
          count: schedulesKnown ? inactiveScheduleCount : null,
          countUnit: '건',
          confirmLabel: '비활성 스케줄 삭제',
        };
      case 'prune-datasets':
        return {
          title: '미참조 데이터셋 정리',
          description: '어떤 백테스트·세션도 쓰지 않는 수집 데이터셋을 삭제합니다.',
          count: datasetCountsKnown ? datasetUnreferencedCount : null,
          countUnit: '건',
          confirmLabel: '미참조 데이터셋 삭제',
        };
      default:
        return {
          title: '데이터셋 삭제',
          description: confirm.label,
          count: 1,
          countUnit: '건',
          confirmLabel: '데이터셋 1건 삭제',
        };
    }
  })();
  const runConfirmed = async () => {
    const pending = confirm;
    if (!pending) return;
    switch (pending.kind) {
      case 'prune-all':
        await handlePruneAllStorage();
        break;
      case 'revoke-all':
        await handleRevokeOAuth(undefined, true);
        break;
      case 'revoke-client':
        await handleRevokeOAuth(pending.clientId, true);
        break;
      case 'delete-schedule':
        await handleDeleteSchedule(pending.schedule);
        break;
      case 'prune-schedules':
        await handlePruneInactiveSchedules();
        break;
      case 'prune-datasets':
        await handlePruneDatasets();
        break;
      case 'delete-dataset':
        await handleDeleteDataset(pending.datasetId);
        break;
    }
    setConfirm(null);
  };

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
      return { tone: 'ok', label: 'Upbit API 연결됨 (실계좌 조회 전용)' };
    }
    if (upbitCredsConfigured === false) {
      return { tone: 'warn', label: 'Upbit API 미연결 (.env 0600 확인)' };
    }
    if (client && tradingControlQuery.isLoading) {
      return { tone: 'muted', label: 'Upbit API 상태 확인 중' };
    }
    // A failed control read says nothing about the credentials; never report it as "not connected".
    if (client && tradingControlQuery.isError) {
      return { tone: 'warn', label: 'Upbit API 상태를 확인하지 못했습니다 (제어 조회 실패)' };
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
        ? 'backcraft CLI가 이 경로를 자동으로 사용합니다 (BACKCRAFT_DATA_ROOT로 바꿀 수 있음)'
        : null;

  return (
    <section className="flex-1 flex flex-col min-h-0 overflow-hidden text-body">
      {/* Header */}
      <div className="shrink-0 px-4 py-2 bg-[var(--card)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2.5">
          <h1 className="text-section font-semibold">서버 · 시스템</h1>
          <span title={transportMode}>
            <StatusBadge tone={transportMode === 'OFFLINE_DISCONNECTED' ? 'warn' : 'ok'} mono={false}>
              {TRANSPORT_LABEL_KO[transportMode] ?? transportMode}
            </StatusBadge>
          </span>
        </div>
        <button
          type="button"
          onClick={() => setWsDrawerOpen(true)}
          className="h-7 px-2.5 rounded badge-info font-medium"
        >
          실시간 연결 상태 보기
        </button>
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
        {(
          [
            ['sys-host', '서버 · 터널'],
            ['sys-oauth', 'OAuth 클라이언트'],
            ['sys-storage', '저장소'],
            ['sys-collection', '데이터셋 · 수집 스케줄'],
          ] as Array<[string, string]>
        ).map(([id, label]) => (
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
        {/* Panel 1: Tauri Runtime / Standalone Loopback Config */}
        <section id="sys-host" aria-label="서버 · 터널" className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
          <div className="flex items-center justify-between">
            <div className="flex items-center gap-2 font-semibold text-section">
              <Server className="w-4 h-4 text-[var(--primary)]" />
              <span>로컬 MCP 서버 · Tauri 호스트 · 터널</span>
            </div>
            <span title={inTauri ? (runtimeStatus?.state ?? undefined) : 'STANDALONE BROWSER'}>
              <StatusBadge tone={runtimeStatus?.state?.toLowerCase() === 'running' ? 'ok' : 'muted'} mono={false}>
                {inTauri ? runtimeStateLabel(runtimeStatus?.state) : '브라우저 단독 진단'}
              </StatusBadge>
            </span>
          </div>

          <div
            data-testid="system-connectivity-strip"
            className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] divide-y divide-[var(--border)] text-caption"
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
                    className="num text-caption text-[var(--muted-foreground)] truncate max-w-[240px]"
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
                <span className="num text-caption text-[var(--foreground)] break-all text-right">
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
                    className="num text-caption text-[var(--foreground)] min-w-0 flex"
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
                  className="basis-full text-caption text-[var(--muted-foreground)]"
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
                  className="control-field h-8 px-2.5 num"
                />
                <input
                  type="password"
                  value={standaloneToken}
                  onChange={(e) => setStandaloneToken(e.target.value)}
                  placeholder="SERVICE_DESKTOP_ACCESS_TOKEN (64-hex)"
                  className="control-field h-8 px-2.5 num"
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
                    className="control-field w-full h-8 px-2 num"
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
                    className="control-field w-full h-8 px-2 num"
                  />
                </div>
                <div>
                  <label className="block text-[var(--muted-foreground)] mb-1">인증 모드</label>
                  <select
                    value={authMode}
                    onChange={(e) => setAuthMode(e.target.value)}
                    className="control-field w-full h-8 px-2 num"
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
                  <div className="num text-caption text-[var(--muted-foreground)]">{logPath}</div>
                  <pre className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] num text-caption max-h-48 overflow-auto scroll-thin whitespace-pre-wrap">
                    {logsText}
                  </pre>
                </div>
              ) : null}
            </>
          )}
        </section>

        {/* Panel 2: Active OAuth Clients & Immediate Revoke */}
        <section id="sys-oauth" aria-label="OAuth 클라이언트" className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 font-semibold text-section">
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
                onClick={() => setConfirm({ kind: 'revoke-all' })}
                className="h-6 px-2.5 rounded badge-err font-semibold disabled:opacity-40"
                title="모든 토큰을 폐기하고 동적 등록된(비고정) 클라이언트를 SQLite/메모리에서 완전히 삭제합니다"
              >
                {oauthBusy ? '정리 중…' : '전체 회수 · 목록 비우기'}
              </button>
            </div>
          </div>

          <p className="text-caption text-[var(--muted-foreground)] leading-relaxed">
            &ldquo;전체 회수 · 목록 비우기&rdquo;를 누르면 발급된 토큰을 폐기하고 동적 등록된 클라이언트(Codex, Probe 등)를 메모리와 SQLite에서 완전히 삭제합니다.
          </p>

          {oauthStatus === 'error' && oauthGrantsQuery.data ? (
            <QueryState
              status="error"
              hasData
              subject="OAuth 클라이언트 목록"
              error={oauthGrantsQuery.error}
              lastKnownAtMs={oauthGrantsQuery.dataUpdatedAt || null}
              onRetry={() => void oauthGrantsQuery.refetch()}
            />
          ) : null}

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
                {!client ? (
                  <tr>
                    <td colSpan={3} className="px-3 py-4 text-center font-sans text-[var(--muted-foreground)]">
                      Desktop 연결 필요
                    </td>
                  </tr>
                ) : oauthStatus === 'loading' || (oauthStatus === 'error' && !oauthGrantsQuery.data) ? (
                  <tr>
                    <td colSpan={3} className="p-2 font-sans">
                      <QueryState
                        status={oauthStatus}
                        subject="OAuth 클라이언트 목록"
                        error={oauthGrantsQuery.error}
                        onRetry={() => void oauthGrantsQuery.refetch()}
                        skeletonRows={2}
                      />
                    </td>
                  </tr>
                ) : oauthClients.length === 0 ? (
                  <tr>
                    <td colSpan={3} className="px-3 py-4 text-center font-sans text-[var(--muted-foreground)]">
                      등록된 OAuth 클라이언트가 없습니다.
                    </td>
                  </tr>
                ) : (
                  oauthClients.map((c) => {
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
                          <div className="text-caption text-[var(--muted-foreground)] break-words">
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
                            onClick={() =>
                              setConfirm({
                                kind: 'revoke-client',
                                clientId: c.client_id,
                                label: c.client_name ?? c.client_id,
                                pinned: Boolean(c.pinned),
                              })
                            }
                            className="px-2 py-0.5 rounded badge-err whitespace-nowrap disabled:opacity-40"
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
        </section>

        {/* Panel 3: Storage Maintenance (8 GiB Quota, Growth, Backup, WAL Checkpoint, Compact) */}
        <section id="sys-storage" aria-label="저장소" className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2 font-semibold text-section">
              <HardDrive className="w-4 h-4 text-[var(--primary)]" />
              <span>SQLite 저장소 헬스 · 쿼터</span>
            </div>
            <span className="num font-medium">
              {usage
                ? `${formatBytes(usage.sqlite.effective_db_bytes)} / ${formatBytes(limitBytes)}`
                : '—'}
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
            <div className="h-full bg-[var(--chart-1)]" style={{ width: `${dbMainPct}%` }} title="주 DB (SQLite Main DB)" />
            <div className="h-full bg-[var(--chart-4)]" style={{ width: `${walPct}%` }} title="쓰기 로그 (SQLite WAL)" />
            <div className="h-full bg-[var(--chart-3)]" style={{ width: `${Math.min(100 - dbMainPct - walPct, rawPct)}%` }} title="원본 데이터 (Raw)" />
          </div>

          <dl className="grid grid-cols-2 sm:grid-cols-3 gap-x-3 gap-y-1.5 text-caption">
            {(
              [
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
              ] as Array<[string, string, string]>
            ).map(([label, technical, value]) => (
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
            onClick={() => setConfirm({ kind: 'prune-all' })}
            className="h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1.5 disabled:opacity-40"
          >
            <Sparkles className="w-3.5 h-3.5" />
            <span>
              {storageBusy
                ? 'SQLite 정리·압축 중…'
                : 'SQLite 일괄 정리 + 물리 압축 (VACUUM)…'}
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
        </section>

        {/* Panel 4: Collected Datasets & Periodic Collection Schedules (Observer + 1-Click Cleanup) */}
        <section id="sys-collection" aria-label="데이터셋 · 수집 스케줄" className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2 font-semibold text-section">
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
                <div className="text-caption text-[var(--muted-foreground)] num">
                  {!client
                    ? 'Desktop 연결 필요'
                    : datasetCountsKnown
                      ? `전체 ${datasetTotalCount}건 · 미참조 ${datasetUnreferencedCount}건`
                      : datasetsStatus === 'loading'
                        ? '조회 중'
                        : '전체 — · 미참조 —'}
                </div>
              </div>
              <button
                type="button"
                disabled={!client || scheduleBusy || !datasetCountsKnown || datasetUnreferencedCount === 0}
                onClick={() => setConfirm({ kind: 'prune-datasets' })}
                className="h-7 px-2.5 rounded badge-warn font-medium inline-flex items-center gap-1 disabled:opacity-40"
              >
                <Trash2 className="w-3 h-3" />
                <span>미참조 데이터셋 정리</span>
              </button>
            </div>

            {datasetsStatus === 'error' ? (
              <QueryState
                status="error"
                hasData={datasetCountsKnown}
                subject="데이터셋 목록"
                error={datasetsCatalogQuery.error}
                lastKnownAtMs={datasetsCatalogQuery.dataUpdatedAt || null}
                onRetry={() => void datasetsCatalogQuery.refetch()}
              />
            ) : null}

            {datasetItems.length > 0 ? (
              <div className="max-h-36 overflow-y-auto scroll-thin rounded border border-[var(--border)] bg-[var(--card)] divide-y divide-[var(--border)]">
                {datasetItems.slice(0, 8).map((ds) => (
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
                        disabled={scheduleBusy}
                        onClick={() =>
                          setConfirm({
                            kind: 'delete-dataset',
                            datasetId: ds.dataset_id,
                            label: `${ds.markets.join(', ')} · ${ds.data_resolution} · ${ds.dataset_id}`,
                          })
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

          {/* Periodic Collection Schedules */}
          <div className="space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 font-semibold text-[var(--foreground)]">
                <Clock className="w-3.5 h-3.5 text-[var(--primary)]" />
                <span>정기 수집 스케줄 ({schedulesKnown ? `${schedules.length}건` : '—'})</span>
              </div>
              <button
                type="button"
                disabled={!client || scheduleBusy || !schedulesKnown || inactiveScheduleCount === 0}
                onClick={() => setConfirm({ kind: 'prune-schedules' })}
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
                  {!client ? (
                    <tr>
                      <td colSpan={3} className="px-3 py-4 text-center text-[var(--muted-foreground)]">
                        Desktop 연결 필요
                      </td>
                    </tr>
                  ) : schedulesStatus === 'loading' || (schedulesStatus === 'error' && !schedulesQuery.data) ? (
                    <tr>
                      <td colSpan={3} className="p-2">
                        <QueryState
                          status={schedulesStatus}
                          subject="정기 수집 스케줄"
                          error={schedulesQuery.error}
                          onRetry={() => void schedulesQuery.refetch()}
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
                              onClick={() => setConfirm({ kind: 'delete-schedule', schedule: sched })}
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
        </section>
      </div>

      {confirmCopy ? (
        <ConfirmDialog
          open
          title={confirmCopy.title}
          description={confirmCopy.description}
          count={confirmCopy.count}
          countUnit={confirmCopy.countUnit}
          confirmLabel={confirmCopy.confirmLabel}
          busy={oauthBusy || storageBusy || scheduleBusy}
          onConfirm={() => void runConfirmed()}
          onClose={() => setConfirm(null)}
        >
          {'note' in confirmCopy && confirmCopy.note ? (
            <p className="text-caption text-[var(--muted-foreground)]">{confirmCopy.note}</p>
          ) : null}
        </ConfirmDialog>
      ) : null}
    </section>
  );
}
