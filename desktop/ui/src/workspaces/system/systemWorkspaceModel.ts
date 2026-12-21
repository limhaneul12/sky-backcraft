import type { QueryClient } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type { CollectionScheduleRecord } from '@/lib/contracts';
import { formatBytes } from '@/lib/decimal';

export const TRANSPORT_LABEL_KO: Record<string, string> = {
  TAURI_CONNECTED: 'Tauri 호스트 연결됨',
  STANDALONE_CONNECTED: '루프백 직접 연결됨',
  OFFLINE_DISCONNECTED: '연결 안 됨',
};

export const RUNTIME_STATE_LABEL_KO: Record<string, string> = {
  running: '실행 중',
  stopped: '중지됨',
  starting: '시작 중',
  stopping: '중지 중',
  failed: '실패',
  error: '오류',
};

export const SYSTEM_PANEL_ANCHORS: ReadonlyArray<readonly [string, string]> = [
  ['set-upbit', '업비트 키'],
  ['set-data-root', '데이터 루트'],
  ['sys-oauth', 'AI 연결'],
  ['sys-host', '로컬 서버'],
  ['sys-storage', '저장소 · 백업'],
  ['sys-collection', '수집 · 스케줄'],
  ['set-cleanup', '정리'],
];

export type CollectionConfirm =
  | { kind: 'delete-schedule'; schedule: CollectionScheduleRecord }
  | { kind: 'prune-schedules' }
  | { kind: 'prune-datasets' }
  | { kind: 'delete-dataset'; datasetId: string; label: string };

/** An unknown state prints as itself; a missing state is "확인 안 됨", never a guess. */
export function runtimeStateLabel(state: string | null | undefined): string {
  if (!state) return '확인 안 됨';
  return RUNTIME_STATE_LABEL_KO[state.toLowerCase()] ?? state;
}

export function formatCadenceKo(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds <= 0) return '—';
  if (seconds < 60) return `매 ${seconds}초`;
  if (seconds < 3600) return `매 ${Math.round(seconds / 60)}분`;
  return `매 ${(seconds / 3600).toFixed(seconds % 3600 === 0 ? 0 : 1)}시간`;
}

export function buildCollectionConfirmCopy(
  confirm: CollectionConfirm | null,
  unreferencedDatasets: number | null,
  inactiveSchedules: number | null,
) {
  if (!confirm) return null;
  if (confirm.kind === 'delete-schedule') {
    return {
      title: '정기 수집 스케줄 삭제',
      description: `${confirm.schedule.request.markets.join(', ')} · ${confirm.schedule.request.interval}`,
      count: 1,
      countUnit: '건',
      confirmLabel: '스케줄 1건 삭제',
    };
  }
  if (confirm.kind === 'prune-schedules') {
    return {
      title: '비활성 정기 수집 스케줄 정리',
      description: '일시중지되었거나 차단된 스케줄을 삭제합니다. 활성 스케줄은 남습니다.',
      count: inactiveSchedules,
      countUnit: '건',
      confirmLabel: '비활성 스케줄 삭제',
    };
  }
  if (confirm.kind === 'prune-datasets') {
    return {
      title: '미참조 데이터셋 정리',
      description: '어떤 백테스트·세션도 쓰지 않는 수집 데이터셋을 삭제합니다.',
      count: unreferencedDatasets,
      countUnit: '건',
      confirmLabel: '미참조 데이터셋 삭제',
    };
  }
  return {
    title: '데이터셋 삭제',
    description: confirm.label,
    count: 1,
    countUnit: '건',
    confirmLabel: '데이터셋 1건 삭제',
  };
}

export function collectionConfirmErrorFallback(kind: CollectionConfirm['kind']): string {
  if (kind === 'delete-schedule') return '정기 수집 스케줄 삭제 실패';
  if (kind === 'prune-schedules') return '비활성 스케줄 정리 실패';
  if (kind === 'prune-datasets') return '미참조 데이터셋 정리 실패';
  return '데이터셋 삭제 실패';
}

export async function executeCollectionConfirmAction(params: {
  pending: CollectionConfirm;
  client: McpDesktopClient;
  queryClient: QueryClient;
  stillCurrent: () => boolean;
}): Promise<string | null> {
  const { pending, client, queryClient, stillCurrent } = params;
  if (pending.kind === 'delete-schedule') {
    if (pending.schedule.status === 'active') {
      await client.collectionSchedule({ action: 'pause', schedule_id: pending.schedule.id });
      if (!stillCurrent()) return null;
    }
    await client.deleteResource('schedule', pending.schedule.id);
    if (!stillCurrent()) return null;
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['collection-schedules'] }),
      queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
    ]);
    return `정기 수집 스케줄을 삭제했습니다 (${pending.schedule.request.markets.join(', ')})`;
  }
  if (pending.kind === 'prune-schedules') {
    const res = await client.pruneStorage({
      target: 'schedules_inactive',
      keep_recent: 0,
      compact: false,
    });
    if (!stillCurrent()) return null;
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['collection-schedules'] }),
      queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
    ]);
    return `비활성 스케줄 ${res.deleted_schedules}건을 정리했습니다.`;
  }
  if (pending.kind === 'prune-datasets') {
    const res = await client.pruneStorage({
      target: 'datasets',
      keep_recent: 0,
      compact: false,
    });
    if (!stillCurrent()) return null;
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['datasets-catalog'] }),
      queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
    ]);
    return `미참조 데이터셋 ${res.deleted_datasets}건을 정리했습니다 (${formatBytes(res.reclaimed_bytes)} 회수).`;
  }
  await client.deleteResource('dataset', pending.datasetId);
  if (!stillCurrent()) return null;
  await Promise.all([
    queryClient.invalidateQueries({ queryKey: ['datasets-catalog'] }),
    queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
  ]);
  return `데이터셋을 삭제했습니다: ${pending.datasetId.slice(0, 18)}…`;
}
