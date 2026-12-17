import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { KeyRound, ShieldCheck } from 'lucide-react';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { tradingControlStatusQuery } from '@/lib/liveops/queries';
import { isTauriEnvironment, manageUpbitCredentials } from '@/lib/tauri';
import { useWorkbench } from '@/state/workbench';

function ExchangeReadStatus() {
  const { client } = useWorkbench();
  const control = useQuery(tradingControlStatusQuery(client));
  if (client && control.isError) {
    return <StatusBadge tone="warn" mono={false}>Upbit API 상태를 확인하지 못했습니다 (제어 조회 실패)</StatusBadge>;
  }
  if (client && control.isLoading) {
    return <StatusBadge tone="muted" mono={false}>Upbit API 상태 확인 중</StatusBadge>;
  }
  if (client && control.data?.exchange_read_mode === 'LIVE_READ') {
    return <StatusBadge tone="ok" mono={false}>실계좌 조회 모드</StatusBadge>;
  }
  if (client && control.data?.exchange_read_mode === 'MOCK') {
    return <StatusBadge tone="warn" mono={false}>실계좌 조회 꺼짐</StatusBadge>;
  }
  return <StatusBadge tone="muted" mono={false}>실계좌 조회 미확인</StatusBadge>;
}

interface UpbitConnectionProps {
  hostBusy: boolean;
  setHostBusy: (busy: boolean) => void;
}

/** Only the macOS dialog handles credentials. A stored key is not proof of exchange connectivity. */
export function UpbitConnection({ hostBusy, setHostBusy }: UpbitConnectionProps) {
  const { bootstrap, runtimeStatus, refreshBootstrap } = useWorkbench();
  const [failed, setFailed] = useState(false);
  const state = isTauriEnvironment() ? runtimeStatus?.upbitCredentialState : undefined;
  const known = state === 'stored' || state === 'missing';
  const stored = state === 'stored';
  const stopped = runtimeStatus?.pid == null &&
    (runtimeStatus?.state === 'stopped' || runtimeStatus?.state === 'failed');

  const manage = async (action: 'save' | 'delete') => {
    if (hostBusy || !known || !stopped || (action === 'delete' && !stored)) return;
    setHostBusy(true);
    setFailed(false);
    try {
      // Cancel and a successful replacement can have identical status. The host confirms the outcome.
      await manageUpbitCredentials(action);
      await refreshBootstrap();
    } catch {
      setFailed(true);
    } finally {
      setHostBusy(false);
    }
  };

  return (
    <div className="py-2 space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 text-[var(--muted-foreground)] font-medium">
          <ShieldCheck className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
          <span>Upbit 실계좌 API</span>
        </div>
        <ExchangeReadStatus />
      </div>
      {known ? (
        <div role="group" aria-label="업비트 API 키 관리" className="space-y-1.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span aria-live="polite" className="font-medium">
              {stored ? 'macOS 키체인에 저장됨' : 'API 키 미등록'}
            </span>
            <div className="flex items-center gap-1.5">
              <button
                type="button"
                disabled={hostBusy || !stopped}
                onClick={() => void manage('save')}
                className="h-7 px-2.5 rounded badge-info font-medium inline-flex items-center gap-1 disabled:opacity-50"
              >
                <KeyRound className="w-3.5 h-3.5" aria-hidden="true" />
                {stored ? 'API 키 교체' : 'API 키 등록'}
              </button>
              {stored ? (
                <button
                  type="button"
                  disabled={hostBusy || !stopped}
                  onClick={() => void manage('delete')}
                  className="h-7 px-2.5 rounded border border-[var(--border-control)] text-[var(--error-text)] disabled:opacity-50"
                >
                  API 키 삭제
                </button>
              ) : null}
            </div>
          </div>
          <div className="text-[var(--muted-foreground)] space-y-1">
            {!stopped ? <p>키를 관리하려면 서버를 중지하십시오. 서버가 멈추면 자동매매와 손절도 멈춥니다.</p> : null}
            {stopped && !stored ? <p>macOS 보안 창에서 입력한 키는 이 Mac의 키체인에 저장됩니다.</p> : null}
            {stopped || bootstrap?.authMode !== 'oauth' ? <p>등록한 키는 OAuth 모드로 서버를 시작할 때 사용합니다.</p> : null}
            {stored ? <p>이 Mac에서 삭제해도 업비트에서 발급한 키는 유지됩니다.</p> : null}
          </div>
        </div>
      ) : state === 'unavailable' ? (
        <p role="status" className="text-[var(--warning)]">
          macOS 키체인을 확인할 수 없습니다. 키체인 잠금을 해제한 뒤 앱을 완전히 종료하고 다시 여십시오.
        </p>
      ) : null}
      {failed ? (
        <p role="alert" className="text-[var(--error-text)]">키 관리 요청을 완료하지 못했습니다. 서버 상태와 키체인 접근 권한을 확인하십시오.</p>
      ) : null}
    </div>
  );
}
