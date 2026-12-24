import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { RefreshCw, ShieldAlert } from 'lucide-react';
import { formatClock, makeRequestId } from '@/lib/decimal';
import { invalidateControlReads } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import { ErrorBanner, ModalShell, StatusBadge } from './ui/Primitives';
import { RelativeTime } from './ui/RelativeTime';

const REQUIRED_CONFIRMATION = 'ENABLE_LIVE_ORDER_SENDING';

export function LiveSendModal() {
  const { liveSendModalOpen, setLiveSendModalOpen, client, pushToast, inspectEvidence } =
    useWorkbench();
  const queryClient = useQueryClient();

  const [confirmationInput, setConfirmationInput] = useState('');
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [uncertainRequestId, setUncertainRequestId] = useState<string | null>(null);

  const statusQuery = useQuery({
    queryKey: ['live-order-control-status', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.liveOrderControl({ action: 'status' }, signal);
    },
    enabled: Boolean(client) && liveSendModalOpen,
    retry: false,
  });

  const status = statusQuery.data ?? null;

  const handleToggle = async (target: 'enable' | 'disable') => {
    if (!client || !status) return;
    if (target === 'enable' && confirmationInput.trim() !== REQUIRED_CONFIRMATION) {
      setErrorMsg(`정확히 "${REQUIRED_CONFIRMATION}" 문자열을 입력해야 활성화할 수 있습니다.`);
      return;
    }

    const requestId = makeRequestId(`live-send-${target}`);
    setBusy(true);
    setErrorMsg(null);
    try {
      const response = await client.liveOrderControl({
        action: target,
        request_id: requestId,
        expected_sequence: status.sequence,
        expected_epoch: status.boot_epoch,
        confirmation: target === 'enable' ? confirmationInput.trim() : undefined,
      });
      setUncertainRequestId(null);
      setConfirmationInput('');
      await invalidateControlReads(queryClient);
      inspectEvidence({
        kind: 'LIVE ORDER CONTROL',
        title: `live_order_control: ${target.toUpperCase()}`,
        subtitle: `epoch=${response.boot_epoch} · seq=#${response.sequence}`,
        immutableIds: [
          { label: 'request_id', value: requestId },
          { label: 'boot_epoch', value: response.boot_epoch },
        ],
        rawJson: response,
      });
      pushToast(
        target === 'enable'
          ? '실주문 전송 스위치가 ON으로 전환되었습니다.'
          : '실주문 전송 스위치가 OFF로 차단되었습니다.',
        target === 'enable' ? 'warn' : 'ok',
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'live_order_control 요청 실패';
      setErrorMsg(msg);
      setUncertainRequestId(requestId);
      // The outcome is unknown: every screen re-reads rather than keeping the older answer.
      void invalidateControlReads(queryClient);
    } finally {
      setBusy(false);
    }
  };

  const handleReadback = async () => {
    if (!client || !uncertainRequestId) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      const response = await client.liveOrderControl({
        action: 'request',
        request_id: uncertainRequestId,
      });
      await invalidateControlReads(queryClient);
      inspectEvidence({
        kind: 'LIVE CONTROL READBACK',
        title: `요청 영수증 재조회: ${uncertainRequestId}`,
        rawJson: response,
      }, true);
      setUncertainRequestId(null);
      pushToast('요청 영수증 상태를 서버에서 확인했습니다.', 'ok');
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : '영수증 재조회 실패');
    } finally {
      setBusy(false);
    }
  };

  return (
    <ModalShell
      open={liveSendModalOpen}
      onClose={() => setLiveSendModalOpen(false)}
      title="실주문 전송 스위치 (live_order_control)"
      subtitle="프로세스 재시작 시 항상 OFF로 초기화됩니다 · 자동화 세션 시작/재개와 분리됨"
    >
      {!client ? (
        <ErrorBanner message="Desktop 루프백 연결이 비활성 상태입니다. 시스템 · 저장소에서 연결을 확인하십시오." />
      ) : (
        <div className="space-y-3">
          {errorMsg ? <ErrorBanner message={errorMsg} /> : null}

          <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
            <div className="flex items-center justify-between">
              <span className="font-semibold">현재 전송 게이트 상태</span>
              <div className="flex items-center gap-1.5">
                <StatusBadge tone={status ? (status.live_trading_enabled ? 'err' : 'muted') : 'unknown'}>
                  {status ? (
                    <>
                      LIVE ORDER SENDING: {status.live_trading_enabled ? 'ON' : 'OFF'}
                      {statusQuery.isError ? <> (갱신 <RelativeTime atMs={statusQuery.dataUpdatedAt || null} /> · 조회 실패)</> : null}
                    </>
                  ) : statusQuery.isError
                      ? 'LIVE ORDER SENDING: 조회 실패'
                      : 'LIVE ORDER SENDING: 확인 중'}
                </StatusBadge>
                <button
                  type="button"
                  onClick={() => void statusQuery.refetch()}
                  className="h-6 w-6 rounded border border-[var(--border)] bg-[var(--card)] flex items-center justify-center"
                  title="상태 새로고침"
                >
                  <RefreshCw className={`w-3 h-3 ${statusQuery.isFetching ? 'animate-spin' : ''}`} />
                </button>
              </div>
            </div>

            <div className="grid grid-cols-2 gap-2 text-caption num">
              <div className="flex justify-between">
                <span className="font-sans text-[var(--muted-foreground)]">게이트 가용</span>
                <span>{status ? (status.live_order_control_available ? 'AVAILABLE' : 'DISABLED') : '—'}</span>
              </div>
              <div className="flex justify-between">
                <span className="font-sans text-[var(--muted-foreground)]">CAS 시퀀스</span>
                <span>{status ? `#${status.sequence}` : '—'}</span>
              </div>
              <div className="flex justify-between col-span-2">
                <span className="font-sans text-[var(--muted-foreground)]">Boot Epoch</span>
                <span className="truncate max-w-[260px]">{status?.boot_epoch ?? '—'}</span>
              </div>
              <div className="flex justify-between">
                <span className="font-sans text-[var(--muted-foreground)]">긴급 정지 래치</span>
                <span className={status?.emergency_latched ? 'text-[var(--error)]' : ''}>
                  {status ? (status.emergency_latched ? 'LATCHED' : 'CLEAR') : '—'}
                </span>
              </div>
              <div className="flex justify-between">
                <span className="font-sans text-[var(--muted-foreground)]">관측 시각</span>
                <span>{formatClock(status?.observed_at_utc)}</span>
              </div>
            </div>
          </div>

          <div className="p-2.5 rounded border border-[var(--warning)]/40 bg-[var(--warning)]/10 text-caption space-y-1">
            <div className="flex items-center gap-1.5 font-semibold text-[var(--warning)]">
              <ShieldAlert className="w-3.5 h-3.5" strokeWidth={1.75} />
              <span>안전 계약 고지</span>
            </div>
            <p className="text-[var(--foreground)] leading-relaxed">
              ON 전환은 전략을 시작·재개하지 않습니다. 긴급 정지가 걸려 있으면 켜져 있어도 주문은 나가지 않습니다.
              OFF 전환은 신규 실주문 전송을 차단하고 진행 중 전송을 드레인하지만, 거래소 미체결 주문 취소나 보유 자산 청산을 수행하지 않습니다.
            </p>
          </div>

          {uncertainRequestId ? (
            <div className="p-2.5 rounded badge-warn space-y-1.5 text-caption">
              <div className="font-semibold">미확인 응답 영수증 재조회 필요</div>
              <div className="num">request_id: {uncertainRequestId}</div>
              <button
                type="button"
                disabled={busy}
                onClick={() => void handleReadback()}
                className="px-2.5 py-1 rounded border border-[var(--border)] bg-[var(--card)] text-[var(--foreground)]"
              >
                영수증 상태 서버 재조회
              </button>
            </div>
          ) : null}

          {!status ? (
            <p data-testid="send-switch-unread" className="text-caption text-[var(--muted-foreground)] pt-1">
              전송 스위치 상태를 읽기 전에는 켜거나 끌 수 없습니다. 지금 상태를 알 수 없으며 꺼져 있다는 뜻이 아닙니다.
            </p>
          ) : !status.live_trading_enabled ? (
            <div className="space-y-2 pt-1">
              <label className="block text-caption text-[var(--muted-foreground)]">
                활성화하려면 정확히{' '}
                <code className="num text-[var(--error)] font-semibold">{REQUIRED_CONFIRMATION}</code>
                를 입력하십시오:
              </label>
              <input
                type="text"
                value={confirmationInput}
                onChange={(e) => setConfirmationInput(e.target.value)}
                placeholder={REQUIRED_CONFIRMATION}
                className="control-field w-full h-8 px-2.5 num text-caption"
              />
              <button
                type="button"
                disabled={
                  busy ||
                  !status ||
                  !status.live_order_control_available ||
                  confirmationInput.trim() !== REQUIRED_CONFIRMATION
                }
                onClick={() => void handleToggle('enable')}
                className="w-full h-8 rounded bg-[var(--authority-live-bg)] text-white font-semibold disabled:opacity-40 hover:opacity-90"
              >
                실주문 전송 스위치 ON 활성화 (CAS #{status?.sequence ?? '—'})
              </button>
            </div>
          ) : (
            <button
              type="button"
              disabled={busy || !status}
              onClick={() => void handleToggle('disable')}
              className="w-full h-8 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold disabled:opacity-40 hover:opacity-90"
            >
              즉시 실주문 전송 스위치 OFF 차단 (CAS #{status?.sequence ?? '—'})
            </button>
          )}
        </div>
      )}
    </ModalShell>
  );
}
