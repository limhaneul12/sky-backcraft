import { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { RefreshCw } from 'lucide-react';
import { formatClock, formatQty, makeRequestId } from '@/lib/decimal';
import { labelOfSessionState, labelOfTradingControlState } from '@/lib/liveops/labels';
import { derivePositionHolding } from '@/lib/liveops/positionManagement';
import { sessionListQuery, tradingControlStatusQuery } from '@/lib/liveops/queries';
import type { AutomationSessionView } from '@/lib/contracts';
import { useWorkbench } from '@/state/workbench';
import { ErrorBanner, ModalShell, StatusBadge } from './ui/Primitives';
import { StatusGlyph } from './ui/StatusGlyph';

const SNAPSHOT_TTL_SECONDS = 30;
const MAX_LISTED_POSITIONS = 6;

interface HeldRow {
  key: string;
  market: string;
  quantity: string | null | undefined;
  state: string;
  holding: 'held' | 'unknown';
}

/**
 * The LIVE positions the session list shows, one row per account and market. A held position
 * is listed with its quantity; one that cannot be told (the balance is late or missing) is listed
 * as unknown rather than left out, because an emergency stop leaves it unmanaged either way.
 */
function heldRows(items: readonly AutomationSessionView[]): HeldRow[] {
  const rows = new Map<string, HeldRow>();
  for (const session of items) {
    if (session.mode !== 'LIVE') continue;
    const holding = derivePositionHolding(session);
    if (holding === 'none') continue;
    // A closed session with no readable balance says nothing about the account.
    if (holding === 'unknown' && session.state === 'STOPPED') continue;
    const key = `${session.account_identity}|${session.market}`;
    const existing = rows.get(key);
    if (existing && (existing.holding === 'held' || holding === 'unknown')) continue;
    rows.set(key, {
      key,
      market: session.market,
      quantity: session.account_risk?.balance.base_total,
      state: session.state,
      holding,
    });
  }
  return [...rows.values()];
}

export function EmergencyStopModal() {
  const { estopModalOpen, setEstopModalOpen, client, pushToast, inspectEvidence, authExpired, balanceMasked } =
    useWorkbench();
  const queryClient = useQueryClient();

  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());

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

  // An answer without a session array is as unreadable as a failed read: never "no positions".
  const sessionItems = sessionsQuery.data?.items;
  const positions = useMemo(
    () => (Array.isArray(sessionItems) ? heldRows(sessionItems) : null),
    [sessionItems],
  );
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
      await queryClient.invalidateQueries({ queryKey: ['trading-control-status'] });
      await queryClient.invalidateQueries({ queryKey: ['live-order-control-status'] });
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
      subtitle="되돌릴 수 없습니다 · 30초 이내 서버 스냅샷이 필요합니다"
      initialFocusRef={cancelRef}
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
          {alreadyLatched ? (
            <p role="status" className="authority-strip-estop px-3 py-1.5 font-semibold">
              <StatusGlyph kind="estop" label="긴급 정지 걸림" inherit />
            </p>
          ) : null}

          {/* The consequence is the first thing read, before any control. */}
          <div
            data-testid="estop-consequences"
            className="p-3 rounded border border-[var(--error)] bg-[var(--err-tint)] space-y-1.5"
          >
            <p className="text-body font-semibold text-[var(--foreground)]">
              <StatusGlyph kind="error" label="되돌릴 수 없습니다 · 이 버전에는 긴급 정지를 해제하는 방법이 없습니다" />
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
                  ? '세션 목록을 읽지 못했습니다. 보유 포지션은 업비트에서 직접 확인하세요.'
                  : '세션 목록을 읽는 중입니다…'}
              </p>
            ) : positions.length === 0 ? (
              <p className="text-caption text-[var(--muted-foreground)]">세션 목록에서 확인된 보유 포지션이 없습니다.</p>
            ) : (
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
  );
}
