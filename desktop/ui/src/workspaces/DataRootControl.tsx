import { useState } from 'react';
import { Copy, FolderOpen } from 'lucide-react';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { isTauriEnvironment, manageDataRoot } from '@/lib/tauri';
import { useWorkbench } from '@/state/workbench';

interface DataRootControlProps {
  hostBusy: boolean;
  setHostBusy: (busy: boolean) => void;
}

function cliGuide(authMode: string | undefined, custom: boolean) {
  if (authMode !== 'oauth' && authMode !== 'none') return null;
  // The CLI looks only under the default support folder: research first, then public-research
  // when research has no CLI descriptor. A custom folder is never discovered.
  if (custom) return 'CLI에서 BACKCRAFT_DATA_ROOT 또는 --data-root에 위 데이터 루트 전체 경로를 지정하십시오.';
  return authMode === 'none'
    ? 'CLI는 이 데이터 루트를 자동으로 찾습니다. 찾지 못하면 BACKCRAFT_DATA_ROOT 또는 --data-root에 위 전체 경로를 지정하십시오.'
    : 'backcraft CLI가 이 경로를 자동으로 사용합니다 (BACKCRAFT_DATA_ROOT로 바꿀 수 있음)';
}

export function DataRootControl({ hostBusy, setHostBusy }: DataRootControlProps) {
  const { bootstrap, runtimeStatus, refreshBootstrap, pushToast } = useWorkbench();
  const [failed, setFailed] = useState(false);
  // Both paths and the mode come from the host, independent of any unsaved settings.
  const root = runtimeStatus?.dataRoot;
  const base = runtimeStatus?.dataRootBase;
  const custom = typeof base === 'string' && base.length > 0;
  const supportsPicker = isTauriEnvironment() && (base === null || custom);
  const stopped = runtimeStatus?.pid == null &&
    (runtimeStatus?.state === 'stopped' || runtimeStatus?.state === 'failed');
  const helper = cliGuide(bootstrap?.authMode, custom);

  const manage = async (action: 'choose' | 'reset') => {
    if (!supportsPicker || !stopped || hostBusy || (action === 'reset' && !custom)) return;
    setHostBusy(true);
    setFailed(false);
    try {
      await manageDataRoot(action);
      await refreshBootstrap();
    } catch {
      setFailed(true);
    } finally {
      setHostBusy(false);
    }
  };

  const copyRoot = async (path: string) => {
    try {
      await navigator.clipboard.writeText(path);
      pushToast('데이터 루트 경로를 복사했습니다.', 'ok');
    } catch {
      pushToast('데이터 루트를 클립보드에 복사하지 못했습니다.', 'warn');
    }
  };

  return (
    <div data-testid="system-data-root-row" className="space-y-1.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        {supportsPicker ? (
          <div className="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              disabled={hostBusy || !stopped}
              onClick={() => void manage('choose')}
              className="h-7 px-2.5 rounded badge-info font-medium inline-flex items-center gap-1 disabled:opacity-50"
            >
              <FolderOpen className="w-3.5 h-3.5" aria-hidden="true" />
              폴더 선택
            </button>
            {custom ? (
              <button
                type="button"
                disabled={hostBusy || !stopped}
                onClick={() => void manage('reset')}
                className="h-7 px-2.5 rounded border border-[var(--border-control)] disabled:opacity-50"
              >
                기본 위치로 복원
              </button>
            ) : null}
          </div>
        ) : null}
      </div>
      {custom ? (
        <div className="text-[var(--muted-foreground)]">
          선택한 상위 폴더 <bdi className="num whitespace-pre-wrap [overflow-wrap:anywhere]">{base}</bdi>
        </div>
      ) : null}
      {root ? (
        <div className="flex items-center justify-between gap-1.5">
          <bdi
            data-testid="system-data-root-value"
            className="num text-caption min-w-0 whitespace-pre-wrap [overflow-wrap:anywhere] select-text"
            title={root}
          >
            {root}
          </bdi>
          <button
            type="button"
            onClick={() => void copyRoot(root)}
            title="데이터 루트 경로 복사"
            aria-label="데이터 루트 경로 복사"
            className="h-6 w-6 shrink-0 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] inline-flex items-center justify-center"
          >
            <Copy className="w-3.5 h-3.5" aria-hidden="true" />
          </button>
        </div>
      ) : (
        <StatusBadge tone="muted" mono={false}>미확인</StatusBadge>
      )}
      <div className="text-[var(--muted-foreground)] space-y-1">
        {supportsPicker && !stopped ? <p>위치를 변경하려면 서버를 중지하십시오.</p> : null}
        {supportsPicker && stopped ? (
          <p>다음 서버 시작부터 선택한 폴더 아래의 research(OAuth) 또는 public-research(Local)를 사용합니다. 기존 데이터는 이동하지 않습니다.</p>
        ) : null}
        {root && helper ? <p data-testid="system-data-root-helper">{helper}</p> : null}
      </div>
      {failed ? <p role="alert" className="text-[var(--error-text)]">데이터 위치를 변경하지 못했습니다. 서버 상태와 폴더 접근 권한을 확인하십시오.</p> : null}
    </div>
  );
}
