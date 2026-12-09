import { StatusGlyph, type StatusGlyphKind } from '@/components/ui/StatusGlyph';
import { formatAge } from '@/components/ui/RelativeTime';
import { formatUtcShort } from '@/lib/decimal';
import {
  PROTECT_NOW,
  STOP_LOSS_LINE,
  copyForNote,
  copyForReason,
  type ManagementStatus,
  type PositionManagement,
} from '@/lib/liveops/positionManagement';

const HEADLINE: Record<ManagementStatus, string> = {
  unmanaged: '포지션이 관리되지 않고 있습니다 · 손절이 평가되지 않습니다',
  'at-risk': '포지션 관리를 확신할 수 없습니다 · 손절 평가를 보장하지 못합니다',
  managed: '포지션 보유 · 세션이 확정 봉마다 판단하고 있습니다',
  flat: '보유 포지션 없음',
};

const GLYPH: Record<ManagementStatus, StatusGlyphKind> = {
  unmanaged: 'error',
  'at-risk': 'warn',
  managed: 'ok',
  flat: 'off',
};

/** Existing warn/danger tones only; the tint follows the theme tokens. */
const SURFACE: Record<ManagementStatus, string> = {
  unmanaged: 'bg-[color-mix(in_srgb,var(--error)_14%,transparent)]',
  'at-risk': 'bg-[color-mix(in_srgb,var(--warning)_16%,transparent)]',
  managed: '',
  flat: '',
};

const HEADLINE_TONE: Record<ManagementStatus, string> = {
  unmanaged: 'text-[var(--error)]',
  'at-risk': 'text-[var(--warning)]',
  managed: 'text-[var(--foreground)]',
  flat: 'text-[var(--muted-foreground)]',
};

/**
 * Whether the open position is being managed right now.
 *
 * Every reason and its restore step is printed in place and wraps; nothing
 * is truncated or hover-only. A calm row reserves one minimum height, and a
 * warning with several reasons grows past it: that one shift, at the moment
 * management is lost, is accepted because hiding a reason inside an alert is
 * worse than moving the rows below. Warnings are not dismissable.
 *
 * The live region is a separate element per severity (keyed), so a change from
 * status to alert is a new node and is announced. Its text is stable between
 * ticks; the ticking age sits beside it.
 */
export function PositionManagementBanner({
  management,
  nowMs,
}: {
  management: PositionManagement;
  nowMs: number;
}) {
  const { status } = management;
  const warning = status === 'unmanaged' || status === 'at-risk';
  const held = management.position !== 'none';
  const stopLossLine = held ? STOP_LOSS_LINE[management.stopLoss] : null;
  const rawCode = management.recoveryReason ? `복구 사유 코드: ${management.recoveryReason}` : undefined;

  // Recomputed from the clock tick; the derivation stays pure.
  const candleMs = management.lastFinalizedCandleAt ? Date.parse(management.lastFinalizedCandleAt) : NaN;
  const ageSeconds = Number.isNaN(candleMs) ? null : Math.max(0, Math.floor((nowMs - candleMs) / 1000));
  const candleClock =
    ageSeconds === null
      ? '확정 봉 기록 없음'
      : `마지막 확정 봉 ${formatUtcShort(management.lastFinalizedCandleAt)} · ${formatAge(ageSeconds)}`;

  const liveProps =
    status === 'unmanaged' ? { role: 'alert' } : status === 'at-risk' ? { role: 'status' } : {};

  return (
    <section
      aria-label="포지션 관리 상태"
      data-testid="position-management"
      data-status={status}
      className={`shrink-0 min-h-14 px-3 py-[3px] flex items-start justify-between gap-3 border-b border-[var(--border)] ${SURFACE[status]}`}
    >
      <div key={status} {...liveProps} className="min-w-0 flex-1 flex flex-col justify-center self-center">
        <p className={`text-[13px] leading-[18px] font-semibold ${HEADLINE_TONE[status]}`}>
          <StatusGlyph kind={GLYPH[status]} label={HEADLINE[status]} className="items-start [&>span:last-child]:whitespace-normal" />
        </p>
        {warning ? (
          <>
            <p className="text-[12px] leading-4 font-semibold" title={rawCode}>
              {PROTECT_NOW}
            </p>
            <ul className="text-[12px] leading-4 space-y-0.5">
              {management.reasons.map((reason) => {
                const copy = copyForReason(reason, management);
                return (
                  <li key={`${reason.code}|${reason.detail ?? ''}`} data-reason={reason.code} data-severity={reason.severity}>
                    <span>{copy.sentence}</span>
                    <span className="text-[var(--muted-foreground)]"> · 복구: {copy.restore}</span>
                  </li>
                );
              })}
            </ul>
          </>
        ) : null}
        {stopLossLine ? (
          <p
            data-testid="position-management-stop-loss"
            data-stop-loss={management.stopLoss}
            className={`text-[12px] leading-4 ${management.stopLoss === 'armed' ? '' : 'text-[var(--warning)]'}`}
          >
            <StatusGlyph kind="warn" label={stopLossLine} className="items-start [&>span:last-child]:whitespace-normal" />
          </p>
        ) : null}
        {management.notes.map((note) => (
          <p key={`${note.code}|${note.detail ?? ''}`} className="text-[12px] leading-4 text-[var(--muted-foreground)]" title={rawCode}>
            {copyForNote(note, management)}
          </p>
        ))}
      </div>
      {status === 'flat' ? null : (
        <span
          className="shrink-0 pt-0.5 text-[11px] num text-[var(--muted-foreground)] whitespace-nowrap"
          data-testid="position-management-clock"
        >
          {candleClock}
        </span>
      )}
    </section>
  );
}
