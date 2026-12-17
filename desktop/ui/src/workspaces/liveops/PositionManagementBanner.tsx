import { StatusGlyph, type StatusGlyphKind } from '@/components/ui/StatusGlyph';
import {
  PROTECT_NOW,
  STOP_LOSS_LINE,
  copyForNote,
  copyForReason,
  unevaluatedHeldRemedy,
  type ManagementStatus,
  type PositionManagement,
} from '@/lib/liveops/positionManagement';
import { renderRemedyShort } from '@/lib/liveops/remedy';
import type { ProtectionView } from '@/lib/liveops/protection';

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

/**
 * A held position while the session is paused or needs reconciliation: such a session makes no
 * strategy decisions. Whether the server's hard stop still runs is the server's rule
 * (`management.protectiveStop`, a port of `protective_stop_active`), and the line says only what
 * that rule says: the stop works, or it does not. It stays in the Fault register (error tint, bar
 * and glyph, announced as an alert).
 */
const UNEVALUATED_STATE_WORD: Record<string, string> = {
  PAUSED: '일시정지',
  NEEDS_RECONCILIATION: '대조 필요',
};

export function unevaluatedHeldCopy(management: PositionManagement): string | null {
  const word = UNEVALUATED_STATE_WORD[management.sessionState];
  if (!word || management.position !== 'held') return null;
  // The step depends on why the session is held (restart, order read-back, an account-flow
  // fence, a candle gap) and is rendered from its typed remedy; the position itself is the
  // exchange step printed under it.
  const step = unevaluatedHeldRemedy(management);
  const action = step ? renderRemedyShort(step) : null;
  const tail = action ? ` · ${action}` : '';
  // The server's own answer: the stop is said to work only where it is still sent.
  return management.protectiveStop
    ? `포지션 보유 중 · ${word} 상태에서도 강제 손절은 작동합니다. 손절 가격에 닿으면 이 세션이 산 수량만 시장가로 팝니다${tail}`
    : `포지션 보유 중 · ${word} 상태에서는 손절이 작동하지 않습니다${tail}`;
}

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
  availability,
}: {
  management: PositionManagement;
  availability?: ProtectionView | null;
}) {
  const { status } = management;
  const warning = status === 'unmanaged' || status === 'at-risk';
  const held = management.position !== 'none';
  const stopLossLine = held && !availability ? STOP_LOSS_LINE[management.stopLoss] : null;
  // Account balance may differ from this session's position. Leave dispatch
  // and configuration claims to the matching server assessment below.
  const accountOnly = availability && availability.status !== 'READY' && !warning;
  const headline = accountOnly
    ? status === 'flat' ? '계좌 보유량 없음' : '계좌에 보유 수량이 있습니다'
    : HEADLINE[status];
  const rawCode = management.recoveryReason ? `복구 사유 코드: ${management.recoveryReason}` : undefined;

  const unevaluated = unevaluatedHeldCopy(management);
  // Entry-block causes belong to the cause ladder; a flat position line states the position only.
  const notes =
    status === 'flat'
      ? management.notes.filter((note) => note.code !== 'SESSION_RECOVERY' && note.code !== 'ENTRIES_BLOCKED_BY_LOSS_LIMIT')
      : management.notes;

  const liveProps =
    status === 'unmanaged' || unevaluated
      ? { role: 'alert' }
      : status === 'at-risk'
        ? { role: 'status' }
        : {};

  return (
    <section
      aria-label="포지션 관리 상태"
      data-testid="position-management"
      data-status={status}
      className={`shrink-0 min-h-11 px-3 py-[3px] flex items-start justify-between gap-3 border-b border-[var(--border)] ${
        unevaluated ? 'bg-[var(--err-tint)] shadow-[inset_3px_0_0_0_var(--error)]' : SURFACE[status]
      }`}
    >
      <div key={`${status}${unevaluated ? '-unevaluated' : ''}`} {...liveProps} className="min-w-0 flex-1 flex flex-col justify-center self-center">
        {unevaluated ? (
          <p data-testid="position-unevaluated" className="text-body font-semibold text-[var(--foreground)]">
            <StatusGlyph kind="error" label={unevaluated} className="items-start [&>span:last-child]:whitespace-normal" />
          </p>
        ) : (
          <p className={`text-body font-semibold ${HEADLINE_TONE[status]}`}>
            <StatusGlyph kind={accountOnly ? 'off' : GLYPH[status]} label={headline} className="items-start [&>span:last-child]:whitespace-normal" />
          </p>
        )}
        {warning ? (
          <>
            <p className="text-caption font-semibold" title={rawCode}>
              {PROTECT_NOW}
            </p>
            <ul className="text-caption space-y-0.5">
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
            className={`text-caption ${management.stopLoss === 'armed' ? '' : 'text-[var(--warning)]'}`}
          >
            <StatusGlyph kind="warn" label={stopLossLine} className="items-start [&>span:last-child]:whitespace-normal" />
          </p>
        ) : null}
        {notes.map((note) => (
          <p key={`${note.code}|${note.detail ?? ''}`} className="text-caption text-[var(--muted-foreground)]" title={rawCode}>
            {copyForNote(note, management)}
          </p>
        ))}
      </div>
    </section>
  );
}
