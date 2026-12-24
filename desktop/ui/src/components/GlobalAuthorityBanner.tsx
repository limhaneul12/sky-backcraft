import { useEffect, useState } from 'react';
import type React from 'react';
import { useQuery } from '@tanstack/react-query';
import { CONTROL_STALE_MS, classifyControl, type ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import { liveOrderControlStatusQuery, tradingControlStatusQuery } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import { RelativeTime, sinceRefresh, useNow } from './ui/RelativeTime';
import { StatusGlyph, type StatusGlyphKind } from './ui/StatusGlyph';

export interface ControlSnapshot {
  /** Either control reports the latch. Last known value is kept while reads fail. */
  emergencyLatched: boolean;
  /** `null` until the switch has been read at least once. Never defaulted to off. */
  liveSendEnabled: boolean | null;
  /** Older of the two successful reads, epoch ms. */
  confirmedAtMs: number | null;
  /** Freshness of the live-order switch read, which drives the transmission chip. */
  sendFreshness: ControlFreshnessView;
  /** When the live-order switch was last read successfully, epoch ms. */
  sendConfirmedAtMs: number | null;
  /** The control's own observation clock for that read, epoch ms; `null` when it gave none. */
  sendObservedAtMs: number | null;
  /**
   * The switch has a last known value but the latest read failed or went stale. The value is then
   * unverified: if it was on, the screen must still say on.
   */
  sendUnverified: boolean;
  stale: boolean;
  refetch: () => void;
}

/**
 * Shared view of both control gates, backed by the shared query keys.
 * Pass a ticking `nowMs` only where `stale` is rendered.
 */
function observedMs(iso: string | null | undefined): number | null {
  const ms = iso ? Date.parse(iso) : Number.NaN;
  return Number.isFinite(ms) ? ms : null;
}

export function useControlSnapshot(nowMs: number = Date.now()): ControlSnapshot {
  const { client } = useWorkbench();
  const trading = useQuery(tradingControlStatusQuery(client));
  const live = useQuery(liveOrderControlStatusQuery(client));

  const [tradingFreshness, sendFreshness] = [trading, live].map((query) =>
    classifyControl({
      isLoading: query.isLoading,
      isError: query.isError,
      // Same bound as the activity bundle: a read in flight past it does not vouch for the last one.
      isFetching: query.isFetching && (!query.dataUpdatedAt || nowMs - query.dataUpdatedAt <= CONTROL_STALE_MS),
      hasData: query.data !== undefined,
      observedAtMs: query.dataUpdatedAt || null,
      nowMs: Math.max(nowMs, query.dataUpdatedAt),
    }),
  ) as [ControlFreshnessView, ControlFreshnessView];

  const reads = [trading.dataUpdatedAt, live.dataUpdatedAt].filter((value) => value > 0);

  return {
    emergencyLatched: Boolean(trading.data?.emergency_latched || live.data?.emergency_latched),
    liveSendEnabled: live.data ? live.data.live_trading_enabled : null,
    confirmedAtMs: reads.length ? Math.min(...reads) : null,
    sendFreshness,
    sendConfirmedAtMs: live.dataUpdatedAt || null,
    sendObservedAtMs: observedMs(live.data?.observed_at_utc),
    sendUnverified: live.data !== undefined && (sendFreshness.kind === 'FAILED' || sendFreshness.isStale),
    stale: tradingFreshness.isStale || sendFreshness.isStale,
    refetch: () => {
      void trading.refetch();
      void live.refetch();
    },
  };
}


/** How long the live-sending strip stays up after sending is seen turning on. */
export const LIVE_STRIP_WINDOW_MS = 60_000;

/**
 * The first moment this session saw live sending on. Sending that is already on when the app
 * starts counts as a change the operator has not yet seen, so the strip shows once; it never
 * comes back for as long as sending stays on. An unknown read keeps the earlier value.
 */
function useLiveSendOnSince(liveSendEnabled: boolean | null): number | null {
  const [onSince, setOnSince] = useState<number | null>(null);
  useEffect(() => {
    if (liveSendEnabled === true) setOnSince((prev) => prev ?? Date.now());
    else if (liveSendEnabled === false) setOnSince(null);
  }, [liveSendEnabled]);
  return onSince;
}

export function liveStripVisible(onSinceMs: number | null, nowMs: number): boolean {
  return onSinceMs === null || nowMs - onSinceMs < LIVE_STRIP_WINDOW_MS;
}

function Strip({
  tone,
  role,
  glyph,
  message,
  detail,
  action,
}: {
  tone: 'auth' | 'estop' | 'live' | 'stale' | 'fault';
  role: 'alert' | 'status';
  glyph: StatusGlyphKind;
  message: React.ReactNode;
  detail?: React.ReactNode;
  action?: { label: string; onClick: () => void };
}) {
  const solid = tone === 'estop' || tone === 'live';
  return (
    <div
      role={role}
      data-strip={tone}
      className={`authority-strip-${tone} strip-enter h-7 shrink-0 px-3 flex items-center gap-3 text-body whitespace-nowrap overflow-hidden`}
    >
      <StatusGlyph kind={glyph} label={message} inherit={solid} className="font-semibold shrink" />
      {detail ? <span className="min-w-0 truncate text-caption">{detail}</span> : null}
      {action ? (
        <button
          type="button"
          onClick={action.onClick}
          className="ml-auto shrink-0 h-5 px-2 rounded border border-current text-caption"
        >
          {action.label}
        </button>
      ) : null}
    </div>
  );
}

/** One strip at most. Priority: auth expired > emergency stop > live sending > stale control. */
export function GlobalAuthorityBanner() {
  const { client, authExpired, setWorkspace } = useWorkbench();
  const now = useNow();
  const control = useControlSnapshot(now);
  const liveOnSince = useLiveSendOnSince(control.liveSendEnabled);

  if (authExpired) {
    return (
      <Strip
        tone="auth"
        role="alert"
        glyph="error"
        message="백엔드 인증 만료 — 긴급 정지 포함 모든 제어 잠김 · 세션 실행 여부 확인 불가"
        detail="재시작하면 실행 중이던 세션은 계좌·주문 재대조 전까지 멈추고 · 거래 제어는 실행 중으로 남지 않아 시작·재개가 필요하며(인증을 되살린 뒤 실투자 화면의 &quot;거래 제어&quot; 블록) · 실주문 전송은 꺼짐으로 초기화"
        action={{ label: '서버 · 시스템으로 이동', onClick: () => setWorkspace('settings') }}
      />
    );
  }
  if (!client) return null;

  const confirmed = (
    <>
      제어 갱신 <RelativeTime atMs={control.confirmedAtMs} />
    </>
  );

  if (control.emergencyLatched) {
    return (
      <Strip
        tone="estop"
        role="alert"
        glyph="estop"
        message="긴급 정지 걸림 — 이 서버는 청산·손절을 포함해 어떤 주문도 보내지 않습니다"
        detail={
          <>
            긴급 정지 창에서 해제할 수 있습니다 · 미체결 주문은 취소되지 않습니다 · 보유 포지션은 업비트에서 직접 처리해야 합니다 ·{' '}
            {confirmed}
          </>
        }
      />
    );
  }
  // Sending was last known ON and the read has failed or gone stale: nothing can say it is off.
  // That is a fault, not a quiet armed state, and it stays until a read succeeds.
  if (control.liveSendEnabled === true && control.sendUnverified) {
    return (
      <Strip
        tone="fault"
        role="alert"
        glyph="error"
        message={
          <>
            실주문 전송 상태 미확인 — 마지막으로 확인된 상태는 켜짐 (갱신 <RelativeTime atMs={control.sendConfirmedAtMs} />)
          </>
        }
        detail={
          control.sendFreshness.kind === 'FAILED'
            ? '지금도 켜져 있을 수 있습니다 · 제어 조회가 실패했습니다'
            : '지금도 켜져 있을 수 있습니다 · 새로 읽은 값이 아닙니다'
        }
        action={{ label: '지금 재조회', onClick: control.refetch }}
      />
    );
  }
  // Sending on is the armed state, not a fault: the rail chip carries it. The strip only
  // announces the change for a minute.
  if (control.liveSendEnabled === true && liveStripVisible(liveOnSince, now)) {
    return (
      <Strip
        tone="live"
        role="status"
        glyph="live"
        message="실주문 전송 켜짐 — 승인된 LIVE 세션의 신호가 업비트로 실제 주문 전송됩니다"
        detail={<>방금 켜짐 · 이후에는 상단 칩으로만 표시됩니다 · {confirmed}</>}
      />
    );
  }
  if (control.stale) {
    return (
      <Strip
        tone="stale"
        role="status"
        glyph="stale"
        message={
          <>
            제어 상태를 {sinceRefresh(control.confirmedAtMs === null ? null : now - control.confirmedAtMs)} — 다른 곳에서
            바꾼 설정이 아직 반영되지 않았을 수 있습니다
          </>
        }
        action={{ label: '지금 재조회', onClick: control.refetch }}
      />
    );
  }
  return null;
}
