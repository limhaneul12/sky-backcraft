import type React from 'react';
import { useQuery } from '@tanstack/react-query';
import { classifyControl, type ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import { liveOrderControlStatusQuery, tradingControlStatusQuery } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import { RelativeTime, useNow } from './ui/RelativeTime';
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
  stale: boolean;
  refetch: () => void;
}

/**
 * Shared view of both control gates, backed by the shared query keys.
 * Pass a ticking `nowMs` only where `stale` is rendered.
 */
export function useControlSnapshot(nowMs: number = Date.now()): ControlSnapshot {
  const { client } = useWorkbench();
  const trading = useQuery(tradingControlStatusQuery(client));
  const live = useQuery(liveOrderControlStatusQuery(client));

  const [tradingFreshness, sendFreshness] = [trading, live].map((query) =>
    classifyControl({
      isLoading: query.isLoading,
      isError: query.isError,
      isFetching: query.isFetching,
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
    stale: tradingFreshness.isStale || sendFreshness.isStale,
    refetch: () => {
      void trading.refetch();
      void live.refetch();
    },
  };
}


function Strip({
  tone,
  role,
  glyph,
  message,
  detail,
  action,
}: {
  tone: 'auth' | 'estop' | 'live' | 'stale';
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
      className={`authority-strip-${tone} h-7 shrink-0 px-3 flex items-center gap-3 text-[13px] whitespace-nowrap overflow-hidden`}
    >
      <StatusGlyph kind={glyph} label={message} inherit={solid} className="font-semibold shrink" />
      {detail ? <span className="min-w-0 truncate text-[11px]">{detail}</span> : null}
      {action ? (
        <button
          type="button"
          onClick={action.onClick}
          className="ml-auto shrink-0 h-5 px-2 rounded border border-current text-[11px]"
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
  const control = useControlSnapshot(useNow());

  if (authExpired) {
    return (
      <Strip
        tone="auth"
        role="alert"
        glyph="error"
        message="백엔드 인증 만료 — 긴급 정지 포함 모든 제어 잠김 · 세션 실행 여부 확인 불가"
        detail="재시작하면 재대조 후 재개 · 실주문 전송은 꺼짐으로 초기화"
        action={{ label: '서버 · 시스템으로 이동', onClick: () => setWorkspace('system') }}
      />
    );
  }
  if (!client) return null;

  const confirmed = (
    <>
      제어 확인 <RelativeTime atMs={control.confirmedAtMs} />
    </>
  );

  if (control.emergencyLatched) {
    return (
      <Strip
        tone="estop"
        role="alert"
        glyph="estop"
        message="긴급 정지 걸림 — 모든 세션의 신규 주문 승인을 막고 있습니다"
        detail={<>미체결 취소·보유 자산 청산 없음 · {confirmed}</>}
      />
    );
  }
  if (control.liveSendEnabled === true) {
    return (
      <Strip
        tone="live"
        role="status"
        glyph="live"
        message="실주문 전송 켜짐 — 승인된 LIVE 세션의 신호가 업비트로 실제 주문 전송됩니다"
        detail={<>세션 실행과 별도 스위치 · {confirmed}</>}
      />
    );
  }
  if (control.stale) {
    return (
      <Strip
        tone="stale"
        role="status"
        glyph="unknown"
        message={
          <>
            제어 상태 미갱신 (마지막 확인 <RelativeTime atMs={control.confirmedAtMs} />) — 다른 곳에서 바꾼 설정이
            아직 반영되지 않았을 수 있습니다
          </>
        }
        action={{ label: '지금 재조회', onClick: control.refetch }}
      />
    );
  }
  return null;
}
