import { useEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { RefreshCw } from 'lucide-react';
import { formatUtcShort, makeRequestId } from '@/lib/decimal';
import { labelOfTradingControlState } from '@/lib/liveops/labels';
import { tradingControlStatusQuery } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import { ErrorBanner, ModalShell, StatusBadge } from './ui/Primitives';
import { StatusGlyph } from './ui/StatusGlyph';

const SNAPSHOT_TTL_SECONDS = 30;

export function EmergencyStopModal() {
  const { estopModalOpen, setEstopModalOpen, client, pushToast, inspectEvidence, authExpired } = useWorkbench();
  const queryClient = useQueryClient();

  const [acknowledged, setAcknowledged] = useState(false);
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const statusQuery = useQuery(tradingControlStatusQuery(client, { enabled: estopModalOpen }));
  const { refetch } = statusQuery;
  const acknowledgeRef = useRef<HTMLInputElement>(null);

  // Opening always re-reads the server, even if a shared snapshot is still cached.
  useEffect(() => {
    if (estopModalOpen && client) void refetch();
  }, [estopModalOpen, client, refetch]);

  useEffect(() => {
    if (!estopModalOpen) {
      setAcknowledged(false);
      setErrorMsg(null);
      return;
    }
    const timer = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [estopModalOpen]);

  const status = statusQuery.data ?? null;
  const observedMs = status?.observed_at_utc ? Date.parse(status.observed_at_utc) : Number.NaN;
  const elapsedSec = Number.isFinite(observedMs) ? Math.max(0, Math.floor((nowMs - observedMs) / 1000)) : 999;
  const remainingSec = Math.max(0, SNAPSHOT_TTL_SECONDS - elapsedSec);
  const snapshotFresh = Boolean(status) && remainingSec > 0;

  const handleEmergencyStop = async () => {
    if (!client || !status || !snapshotFresh || !acknowledged) return;
    const requestId = makeRequestId('estop');
    setBusy(true);
    setErrorMsg(null);
    try {
      const result = await client.tradingControl({
        action: 'emergency_stop',
        request_id: requestId,
        expected_sequence: status.sequence,
        approval_token: null,
      });
      await queryClient.invalidateQueries({ queryKey: ['trading-control-status'] });
      await queryClient.invalidateQueries({ queryKey: ['live-order-control-status'] });
      inspectEvidence({
        kind: 'TRADING CONTROL EMERGENCY STOP',
        title: `긴급 정지 실행: ${labelOfTradingControlState(result.state)}`,
        subtitle: `seq=#${result.sequence}`,
        immutableIds: [{ label: 'request_id', value: requestId }],
        rawJson: result,
      });
      pushToast('긴급 정지가 걸렸습니다. 신규 주문 승인이 차단됩니다.', 'warn');
      setAcknowledged(false);
    } catch (err) {
      setErrorMsg(
        '긴급 정지 요청의 결과를 확인하지 못했습니다. 상태를 다시 조회했습니다. 걸리지 않았다면 다시 실행하세요.',
      );
      // The raw failure stays in the evidence panel, not in the body copy.
      inspectEvidence({
        kind: 'EMERGENCY STOP FAILURE',
        title: '긴급 정지 요청 실패',
        immutableIds: [{ label: 'request_id', value: requestId }],
        rawJson: { message: err instanceof Error ? err.message : String(err) },
      });
      void refetch();
    } finally {
      setBusy(false);
    }
  };

  return (
    <ModalShell
      open={estopModalOpen}
      onClose={() => setEstopModalOpen(false)}
      title="긴급 정지"
      subtitle="30초 이내 서버 스냅샷과 효과 확인이 필요합니다"
      initialFocusRef={acknowledgeRef}
      busy={busy}
    >
      {!client ? (
        <ErrorBanner message="데스크톱 루프백에 연결되어 있지 않아 긴급 정지를 보낼 수 없습니다. 시스템 · 저장소에서 연결을 확인하세요." />
      ) : (
        <div className="space-y-3">
          {errorMsg ? <ErrorBanner message={errorMsg} /> : null}
          {authExpired ? (
            <ErrorBanner message="백엔드 인증이 만료되어 긴급 정지가 잠겼습니다. 시스템 · 저장소에서 연결을 다시 확인하세요." />
          ) : null}
          {status?.emergency_latched ? (
            <p role="status" className="authority-strip-estop px-3 py-1.5 font-semibold">
              <StatusGlyph kind="estop" label="긴급 정지 걸림" inherit />
            </p>
          ) : null}

          <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
            <div className="flex items-center justify-between">
              <span className="font-semibold">서버 스냅샷</span>
              <div className="flex items-center gap-1.5">
                <StatusBadge tone={snapshotFresh ? 'ok' : 'err'}>
                  {snapshotFresh ? `유효 ${remainingSec}초 남음` : '스냅샷 만료 (갱신 필요)'}
                </StatusBadge>
                <button
                  type="button"
                  onClick={() => void refetch()}
                  className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--card)] inline-flex items-center gap-1 text-[11px]"
                >
                  <RefreshCw className={`w-3 h-3 ${statusQuery.isFetching ? 'animate-spin' : ''}`} />
                  <span>갱신</span>
                </button>
              </div>
            </div>

            <div className="grid grid-cols-2 gap-1.5 text-[11px] num">
              <div className="flex justify-between">
                <span className="font-sans text-[var(--muted-foreground)]">제어 상태</span>
                <span>{status ? labelOfTradingControlState(status.state) : '—'}</span>
              </div>
              <div className="flex justify-between">
                <span className="font-sans text-[var(--muted-foreground)]">제어 순번</span>
                <span>{status ? `#${status.sequence}` : '—'}</span>
              </div>
              <div className="flex justify-between">
                <span className="font-sans text-[var(--muted-foreground)]">신규 주문 승인</span>
                <span>{status ? (status.order_admission_blocked ? '차단됨' : '허용') : '—'}</span>
              </div>
              <div className="flex justify-between">
                <span className="font-sans text-[var(--muted-foreground)]">관측 시각</span>
                <span>{formatUtcShort(status?.observed_at_utc)}</span>
              </div>
            </div>
          </div>

          <p className="text-[13px] leading-relaxed">
            긴급 정지의 효과는 <strong>신규 주문 승인 차단뿐</strong>입니다. 이미 제출된 미체결 주문을 취소하지
            않고, 보유 자산을 청산하지 않습니다.
          </p>

          <label className="flex items-start gap-2 cursor-pointer select-none p-2 rounded border border-[var(--border)] bg-[var(--background)]">
            <input
              ref={acknowledgeRef}
              type="checkbox"
              checked={acknowledged}
              onChange={(e) => setAcknowledged(e.target.checked)}
              className="mt-0.5 accent-[var(--authority-estop-bg)]"
            />
            <span className="text-[11px] leading-snug text-[var(--foreground)]">
              긴급 정지가 신규 주문 승인만 차단하며 기존 주문 취소나 보유 자산 청산을 하지 않음을 확인했습니다.
            </span>
          </label>

          <button
            type="button"
            disabled={busy || authExpired || !snapshotFresh || !acknowledged}
            onClick={() => void handleEmergencyStop()}
            className="w-full h-8 rounded authority-fill-estop font-semibold disabled:opacity-40 hover:opacity-90"
          >
            {busy ? '긴급 정지 적용 중' : '긴급 정지 실행'}
          </button>
        </div>
      )}
    </ModalShell>
  );
}
