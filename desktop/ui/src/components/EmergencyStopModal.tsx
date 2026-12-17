import { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { RefreshCw } from 'lucide-react';
import { formatClock, formatQty, makeRequestId } from '@/lib/decimal';
import { labelOfSessionState, labelOfTradingControlState } from '@/lib/liveops/labels';
import { liveHeldPositions } from '@/lib/liveops/positionManagement';
import { invalidateControlReads, sessionListQuery, tradingControlStatusQuery } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import type { EmergencyStopClearResponse } from '@/lib/contracts';
import { clearOffered, EMERGENCY_CLEAR_REFUSALS } from '@/lib/liveops/operatorCommands';
import { OperatorCommandDialog } from './OperatorCommandDialog';
import { useControlSnapshot } from './GlobalAuthorityBanner';
import { ErrorBanner, ModalShell, StatusBadge } from './ui/Primitives';
import { StatusGlyph } from './ui/StatusGlyph';

const SNAPSHOT_TTL_SECONDS = 30;
const MAX_LISTED_POSITIONS = 6;

export function EmergencyStopModal() {
  const { estopModalOpen, setEstopModalOpen, client, pushToast, inspectEvidence, authExpired, balanceMasked } =
    useWorkbench();
  const queryClient = useQueryClient();

  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [clearOpen, setClearOpen] = useState(false);
  // The receipt of a clear made from this window; the state shown after it is the re-read, not the receipt.
  const [cleared, setCleared] = useState<EmergencyStopClearResponse | null>(null);
  const control = useControlSnapshot();

  const statusQuery = useQuery(tradingControlStatusQuery(client, { enabled: estopModalOpen }));
  const sessionsQuery = useQuery(sessionListQuery(client, { enabled: estopModalOpen }));
  const { refetch } = statusQuery;
  const cancelRef = useRef<HTMLButtonElement>(null);

  // Opening always re-reads the server, even if a shared snapshot is still cached.
  useEffect(() => {
    if (estopModalOpen && client) void refetch();
  }, [estopModalOpen, client, refetch]);

  useEffect(() => {
    if (!estopModalOpen) {
      setErrorMsg(null);
      setCleared(null);
      setClearOpen(false);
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
  const alreadyLatched = status?.emergency_latched === true;
  const canClear = clearOffered(status) && !authExpired;

  // Re-read at the moment of sending: the dialog may have been open for a while, and the clear is
  // a compare-and-set on the trading-control sequence.
  const prepareClear = async () => {
    if (!client) {
      return { ok: false as const, text: '서버 연결이 준비되지 않아 긴급 정지 상태를 확인할 수 없습니다.' };
    }
    const fresh = await client.tradingControl({ action: 'status' });
    void refetch();
    if (!clearOffered(fresh)) {
      return { ok: false as const, text: '방금 읽은 상태에서 긴급 정지가 걸려 있지 않아 보내지 않았습니다. 서버에는 아무것도 보내지 않았습니다' };
    }
    return { ok: true as const, body: { expected_sequence: fresh.sequence } };
  };
  const finishClear = async (response: EmergencyStopClearResponse) => {
    setClearOpen(false);
    setCleared(response);
    await invalidateControlReads(queryClient);
    void refetch();
    pushToast('긴급 정지 해제가 기록되었습니다. 아래 패널에 다시 읽은 상태를 보여 줍니다.', 'ok');
  };

  // An answer without a session array is as unreadable as a failed read: never "no positions".
  const sessionItems = sessionsQuery.data?.items;
  const positions = useMemo(
    () => (Array.isArray(sessionItems) ? liveHeldPositions(sessionItems) : null),
    [sessionItems],
  );
  // "None" needs the whole list. A list the server says is cut short, or does not say is whole, can
  // only report the positions it contains.
  const listTotal = sessionsQuery.data?.total_count;
  const listReturned = sessionsQuery.data?.returned_count;
  const listComplete =
    typeof listTotal === 'number' && typeof listReturned === 'number' && listTotal <= listReturned;
  const positionsUnreadable = sessionsQuery.isError || (sessionsQuery.data !== undefined && !Array.isArray(sessionItems));

  const handleEmergencyStop = async () => {
    if (!client || !status || !snapshotFresh || alreadyLatched) return;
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
      await invalidateControlReads(queryClient);
      inspectEvidence({
        kind: 'TRADING CONTROL EMERGENCY STOP',
        title: `긴급 정지 실행: ${labelOfTradingControlState(result.state)}`,
        subtitle: `seq=#${result.sequence}`,
        immutableIds: [{ label: 'request_id', value: requestId }],
        rawJson: result,
      });
      pushToast(
        '긴급 정지가 걸렸습니다. 이 서버는 이제 어떤 주문도 보내지 않습니다. 보유 포지션은 업비트에서 직접 처리해야 합니다.',
        'warn',
      );
    } catch (err) {
      setErrorMsg(
        '긴급 정지 요청의 결과를 확인하지 못했습니다. 상태를 다시 조회했습니다. 걸리지 않았다면 다시 실행하십시오.',
      );
      // The raw failure stays in the evidence panel, not in the body copy.
      inspectEvidence({
        kind: 'EMERGENCY STOP FAILURE',
        title: '긴급 정지 요청 실패',
        immutableIds: [{ label: 'request_id', value: requestId }],
        rawJson: { message: err instanceof Error ? err.message : String(err) },
      });
      void refetch();
      void invalidateControlReads(queryClient);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
    <ModalShell
      open={estopModalOpen}
      onClose={() => setEstopModalOpen(false)}
      title="긴급 정지"
      subtitle="되돌릴 수 없습니다 · 30초 이내 서버 스냅샷이 필요합니다"
      initialFocusRef={cancelRef}
      busy={busy}
    >
      {!client ? (
        <ErrorBanner message="데스크톱 루프백에 연결되어 있지 않아 긴급 정지를 보낼 수 없습니다. 시스템 · 저장소에서 연결을 확인하십시오." />
      ) : (
        <div className="space-y-3">
          {errorMsg ? <ErrorBanner message={errorMsg} /> : null}
          {authExpired ? (
            <ErrorBanner message="백엔드 인증이 만료되어 긴급 정지가 잠겼습니다. 시스템 · 저장소에서 연결을 다시 확인하십시오." />
          ) : null}
          {alreadyLatched ? (
            <p role="status" className="authority-strip-estop px-3 py-1.5 font-semibold">
              <StatusGlyph kind="estop" label="긴급 정지 걸림" inherit />
            </p>
          ) : null}

          {cleared && !alreadyLatched ? (
            <div data-testid="estop-cleared" className="p-3 rounded border border-[var(--border)] bg-[var(--background)] space-y-1">
              <StatusGlyph kind="ok" label="긴급 정지를 해제했습니다 · 서버를 다시 읽은 값" className="font-semibold" />
              <dl className="text-caption num space-y-0.5">
                <div className="flex justify-between gap-3">
                  <dt className="font-sans text-[var(--muted-foreground)]">거래 제어</dt>
                  <dd>{status ? labelOfTradingControlState(status.state) : '—'}</dd>
                </div>
                <div className="flex justify-between gap-3">
                  <dt className="font-sans text-[var(--muted-foreground)]">실주문 전송</dt>
                  <dd>{control.liveSendEnabled === null ? '확인하지 못함' : control.liveSendEnabled ? '켜짐' : '꺼짐'}</dd>
                </div>
              </dl>
              <p className="text-caption text-[var(--muted-foreground)]">
                거래 제어를 시작·재개하는 것과 실주문 전송을 켜는 것은 각각 따로 해야 합니다.
              </p>
            </div>
          ) : null}

          {/* The consequence is the first thing read, before any control. */}
          <div
            data-testid="estop-consequences"
            className="p-3 rounded border border-[var(--error)] bg-[var(--err-tint)] space-y-1.5"
          >
            <p className="text-body font-semibold text-[var(--foreground)]">
              <StatusGlyph kind="error" label="되돌릴 수 없습니다 · 걸린 뒤에는 이 창에서 사유를 적어야만 해제할 수 있습니다" />
            </p>
            <ul className="text-body leading-relaxed list-disc pl-5 space-y-1 break-keep">
              <li>
                이 서버 데이터를 쓰는 <strong>모든 LIVE 거래가 멈춘 채로 남습니다.</strong> 걸려 있는 동안 청산·손절을
                포함해 어떤 주문도 나가지 않습니다.
              </li>
              <li>
                앱은 보유 포지션을 정리하지 않습니다. <strong>포지션은 업비트에서 직접 처리해야 합니다.</strong>
              </li>
              <li>이미 나가 있는 미체결 주문도 취소되지 않습니다.</li>
            </ul>
          </div>

          <div data-testid="estop-positions" className="p-3 rounded border border-[var(--border)] bg-[var(--background)] space-y-1">
            <div className="font-semibold">지금 보유 중인 LIVE 포지션</div>
            {positions === null ? (
              <p className="text-caption text-[var(--muted-foreground)]">
                {positionsUnreadable
                  ? '세션 목록을 읽지 못했습니다. 보유 포지션은 업비트에서 직접 확인하십시오.'
                  : '세션 목록을 읽는 중입니다…'}
              </p>
            ) : positions.length === 0 ? (
              <p data-testid="estop-positions-none" className="text-caption text-[var(--muted-foreground)]">
                {listComplete
                  ? '세션 목록에서 확인된 보유 포지션이 없습니다.'
                  : '읽은 세션 목록에는 보유 포지션이 없지만, 목록이 전부인지 확인되지 않았습니다. 보유 포지션은 업비트에서 직접 확인하십시오.'}
              </p>
            ) : (
              <>
              <ul className="text-caption num space-y-0.5">
                {positions.slice(0, MAX_LISTED_POSITIONS).map((row) => (
                  <li key={row.key} className="flex justify-between gap-3">
                    <span>
                      {row.market} · {labelOfSessionState(row.state)}
                    </span>
                    <span>
                      {row.holding === 'held'
                        ? `보유 ${formatQty(row.quantity, { masked: balanceMasked, maxDecimals: 8 })}`
                        : '보유 여부 미확인'}
                    </span>
                  </li>
                ))}
                {positions.length > MAX_LISTED_POSITIONS ? (
                  <li className="text-[var(--muted-foreground)]">외 {positions.length - MAX_LISTED_POSITIONS}개</li>
                ) : null}
              </ul>
              {listComplete ? null : (
                <p data-testid="estop-positions-incomplete" className="text-caption text-[var(--warn)]">
                  세션 목록이 전부인지 확인되지 않았습니다. 여기에 없는 보유 포지션이 있을 수 있습니다.
                </p>
              )}
              </>
            )}
          </div>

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
                  className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--card)] inline-flex items-center gap-1 text-caption"
                >
                  <RefreshCw className={`w-3 h-3 ${statusQuery.isFetching ? 'animate-spin' : ''}`} />
                  <span>갱신</span>
                </button>
              </div>
            </div>

            <div className="grid grid-cols-2 gap-1.5 text-caption num">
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
                <span>{formatClock(status?.observed_at_utc)}</span>
              </div>
            </div>
          </div>

          {canClear ? (
            <div data-testid="estop-clear" className="p-3 rounded border border-[var(--border)] space-y-1.5">
              <p className="text-caption text-[var(--muted-foreground)]">
                긴급 정지는 사유를 적고 확인하면 해제할 수 있습니다. 해제해도 거래 제어는 일시정지, 실주문 전송은 꺼진 채로 남습니다.
              </p>
              <button
                type="button"
                disabled={busy}
                onClick={() => setClearOpen(true)}
                className="h-8 px-4 rounded border border-[var(--border-strong)] bg-[var(--card)] font-semibold hover:border-[var(--primary)] disabled:opacity-40"
              >
                긴급 정지 해제…
              </button>
            </div>
          ) : null}

          <div className="flex items-center gap-2">
            <button
              ref={cancelRef}
              type="button"
              disabled={busy}
              onClick={() => setEstopModalOpen(false)}
              className="h-8 px-4 rounded border border-[var(--border)] bg-[var(--card)] font-semibold disabled:opacity-40"
            >
              취소
            </button>
            <button
              type="button"
              disabled={busy || authExpired || !snapshotFresh || alreadyLatched}
              onClick={() => void handleEmergencyStop()}
              className="flex-1 h-8 rounded authority-fill-estop font-semibold disabled:opacity-40 hover:opacity-90"
            >
              {busy ? '긴급 정지 적용 중' : alreadyLatched ? '이미 걸려 있음' : '긴급 정지 실행 (되돌릴 수 없음)'}
            </button>
          </div>
        </div>
      )}
    </ModalShell>
      {clearOpen && client ? (
        <OperatorCommandDialog
          title="긴급 정지 해제"
          description="걸려 있는 긴급 정지를 해제합니다."
          irreversible="해제 뒤 거래 제어는 일시정지, 실주문 전송은 꺼진 상태입니다. 거래 제어 시작·재개와 실주문 전송 켜기는 각각 따로 해야 합니다."
          confirmLabel="긴급 정지 해제"
          idPrefix="estop-clear"
          refusals={EMERGENCY_CLEAR_REFUSALS}
          facts={
            <ul className="text-body list-disc pl-5 space-y-1 break-keep">
              <li>긴급 정지가 해제됩니다.</li>
              <li>거래 제어는 <strong>일시정지</strong> 상태가 됩니다. 시작·재개는 따로 해야 합니다.</li>
              <li>실주문 전송은 <strong>꺼진</strong> 상태가 됩니다. 켜는 것도 따로 해야 합니다.</li>
              <li>미체결·예약된 주문이 있으면 서버가 해제를 거절합니다.</li>
            </ul>
          }
          prepare={prepareClear}
          send={(body) => client.clearEmergencyStop(body)}
          onDone={(response) => void finishClear(response)}
          onClose={() => setClearOpen(false)}
        />
      ) : null}
    </>
  );
}
