import { useRef, useState } from 'react';
import type { CandleInterval } from '@/lib/contracts';
import type { SessionStatusViewModel } from '@/lib/liveops/roster';
import { ModalShell } from '@/components/ui/Primitives';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

const INTERVAL_LABELS: Record<CandleInterval, string> = {
  m1: '1분봉',
  m5: '5분봉',
  m15: '15분봉',
  h1: '1시간봉',
  h4: '4시간봉',
  d1: '일봉',
};

/** The one interval notation of every session list, header and chart: "15분봉". */
export function intervalLabel(interval: CandleInterval | string | null | undefined): string {
  return (interval && INTERVAL_LABELS[interval as CandleInterval]) || '주기 미상';
}

/** Mode is told apart by words, weight and border style, never by color. */
export function ModeBadge({ status }: { status: SessionStatusViewModel }) {
  const dashed = status.modeLabel === 'MOCK';
  return (
    <span
      className={`inline-flex items-center px-1 rounded border text-caption whitespace-nowrap ${
        dashed ? 'border-dashed' : ''
      } ${status.modeGlyph === 'live' ? 'border-[var(--foreground)] font-semibold' : 'border-[var(--border-strong)]'}`}
    >
      {status.modeGlyph === 'live' ? <StatusGlyph kind="live" label={status.modeLabel} inherit /> : status.modeLabel}
    </span>
  );
}

export function SessionStateLabel({ status }: { status: SessionStatusViewModel }) {
  return status.glyph ? (
    <StatusGlyph kind={status.glyph} label={status.stateLabel} />
  ) : (
    <span className="truncate text-[var(--muted-foreground)]">{status.stateLabel}</span>
  );
}

export interface SessionHeaderProps {
  market: string;
  interval: CandleInterval;
  strategyName?: string | null;
  status: SessionStatusViewModel;
  /** Server-owned lifecycle capabilities. */
  allowed: { pause: boolean; resume: boolean; stop: boolean };
  busy?: boolean;
  onPause: () => void;
  /** Called only after the confirmation step. */
  onResume: () => void;
  /** Called only after the confirmation step. */
  onStop: () => void;
  onInspect?: () => void;
  /**
   * The confirmation step may be driven from outside (the status band's 재개 button opens this
   * same dialog, so the live-send warning is shown once and in one place). Uncontrolled when absent.
   */
  pending?: 'resume' | 'stop' | null;
  onPendingChange?: (pending: 'resume' | 'stop' | null) => void;
}

const BUTTON =
  'h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--background)] text-body whitespace-nowrap hover:border-[var(--primary)] disabled:opacity-40';

export function SessionHeader({
  market,
  interval,
  strategyName,
  status,
  allowed,
  busy = false,
  onPause,
  onResume,
  onStop,
  onInspect,
  pending: controlledPending,
  onPendingChange,
}: SessionHeaderProps) {
  const [ownPending, setOwnPending] = useState<'resume' | 'stop' | null>(null);
  const pending = controlledPending !== undefined ? controlledPending : ownPending;
  const setPending = onPendingChange ?? setOwnPending;
  const cancelRef = useRef<HTMLButtonElement>(null);
  const liveSending = status.modeGlyph === 'live';
  // A switch that is unknown, being re-read or disputed is not "off": a resumed session may send.
  const sendUnsettled =
    status.sendState === 'unknown' || status.sendState === 'disagree' || status.sendState === 'settling';

  const confirm = () => {
    if (pending === 'resume') onResume();
    if (pending === 'stop') onStop();
    setPending(null);
  };

  return (
    <header className="h-11 shrink-0 px-3 flex items-center justify-between gap-3 border-b border-[var(--border)] bg-[var(--card)]">
      <div className="flex items-center gap-2 min-w-0 text-body">
        <h2 className="text-section font-semibold num whitespace-nowrap">{market}</h2>
        <span className="text-[var(--muted-foreground)] whitespace-nowrap">{intervalLabel(interval)}</span>
        {strategyName ? (
          <span className="truncate text-caption text-[var(--muted-foreground)]" title={strategyName}>
            · {strategyName}
          </span>
        ) : null}
        <ModeBadge status={status} />
        <SessionStateLabel status={status} />
      </div>

      <div className="flex items-center gap-1.5 shrink-0">
        {onInspect ? (
          <button type="button" onClick={onInspect} className={BUTTON}>
            근거 보기
          </button>
        ) : null}
        {allowed.pause && !status.stopOnly ? (
          <button type="button" disabled={busy} onClick={onPause} className={BUTTON}>
            일시정지
          </button>
        ) : null}
        {allowed.resume && !status.stopOnly ? (
          <button type="button" disabled={busy} onClick={() => setPending('resume')} className={BUTTON}>
            재개…
          </button>
        ) : null}
        {allowed.stop ? (
          <button type="button" disabled={busy} onClick={() => setPending('stop')} className={BUTTON}>
            종료…
          </button>
        ) : null}
      </div>

      <ModalShell
        open={pending !== null}
        onClose={() => setPending(null)}
        title={pending === 'resume' ? `${market} 세션 재개` : `${market} 세션 종료`}
        initialFocusRef={cancelRef}
      >
        <div className="space-y-3 text-body">
          <p className="leading-relaxed">
            {pending === 'resume'
              ? liveSending
                ? '판단과 신규 주문 승인을 다시 시작합니다. 실주문 전송이 켜져 있어 신호가 업비트로 실제 주문 전송될 수 있습니다.'
                : sendUnsettled
                  ? '판단과 신규 주문 승인을 다시 시작합니다. 실주문 전송이 켜져 있는지 확인하지 못했습니다. 켜져 있다면 신호가 업비트로 실제 주문 전송될 수 있습니다.'
                  : '판단과 신규 주문 승인을 다시 시작합니다.'
              : '이 세션의 신규 주문 승인을 멈추고 세션을 끝냅니다. 미체결 주문과 보유 자산은 그대로 남습니다.'}
          </p>
          <div className="flex justify-end gap-2">
            <button ref={cancelRef} type="button" onClick={() => setPending(null)} className={BUTTON}>
              돌아가기
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={confirm}
              className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold disabled:opacity-40"
            >
              {pending === 'resume' ? '세션 재개' : '세션 종료'}
            </button>
          </div>
        </div>
      </ModalShell>
    </header>
  );
}
