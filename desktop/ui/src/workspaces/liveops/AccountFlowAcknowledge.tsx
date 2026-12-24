import { useEffect, useRef } from 'react';
import type { AutomationAccountAssetDelta, AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import { formatPrice } from '@/lib/decimal';
import { describeStaleCause, type AckDirection, type AckOffer } from '@/lib/liveops/accountFlowAck';
import { labelOfSessionState } from '@/lib/liveops/labels';
import type { AccountReadState } from './useAccountRead';
import { DialogCloseButtons } from './DialogCloseButtons';
import { DonePanel, RefusedPanel, ReviewPanel, flowWord, type AckSessionRow } from './AccountFlowAckPanels';
import { useAccountFlowAck, type AccountFlowAckInput } from './useAccountFlowAck';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { ModalShell } from '@/components/ui/Primitives';
import { sinceRefresh } from '@/components/ui/RelativeTime';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

/** What the 계좌 screen's unexplained-flow row shows instead of a bare button. */
export function AccountFlowAckEntry({
  offer,
  onOpen,
  onRefresh,
  refreshing = false,
  accountRead,
  shortfallSessions = [],
}: {
  offer: AckOffer;
  onOpen: () => void;
  onRefresh: () => void;
  refreshing?: boolean;
  /** The state of the fresh account read the stale button takes; absent means only a refetch. */
  accountRead?: AccountReadState;
  /** LIVE sessions on this account that trade a coin which differs, for the shortfall remedy. */
  shortfallSessions?: readonly AckSessionRow[];
}) {
  if (offer.kind === 'none') return null;
  const age = (ms: number | null) => `계좌를 ${sinceRefresh(ms)}`;
  if (offer.kind === 'blocked') {
    return (
      <div data-testid="ack-blocked" className="text-caption space-y-0.5">
        <StatusGlyph kind="blocked" label="입출금을 인정할 수 없습니다" className="font-semibold text-[var(--foreground)]" />
        <ul className="pl-4 space-y-0.5">
          {offer.reasons.map((reason) => (
            <li key={reason.code} className="flex flex-wrap gap-x-2">
              <span>{reason.text}</span>
              <code className="num text-[var(--meta)] select-all">{reason.code}</code>
            </li>
          ))}
        </ul>
        {offer.reasons.some((reason) => reason.code === 'NON_KRW_POSITION_SHORTFALL') ? (
          <div data-testid="ack-shortfall-sessions" className="pl-4 space-y-0.5">
            <p className="text-[var(--muted-foreground)]">
              이 계좌에서 같은 코인을 거래하는 LIVE 세션입니다. 부족분을 가진 세션을 중지한 뒤 그 세션의 보유 기록을 해제하십시오.
            </p>
            {shortfallSessions.length === 0 ? (
              <p className="text-[var(--meta)]">현재 세션 목록에서 해당하는 세션을 찾지 못했습니다.</p>
            ) : (
              <ul className="space-y-0.5">
                {shortfallSessions.map((row) => (
                  <li key={row.sessionId} className="flex flex-wrap items-center gap-x-2">
                    <span className="num">{row.market}</span>
                    <span className="num select-all text-[var(--meta)]">{row.sessionId}</span>
                    <span>{labelOfSessionState(row.state)}</span>
                  </li>
                ))}
              </ul>
            )}
          </div>
        ) : null}
      </div>
    );
  }
  if (offer.kind === 'no_amount') {
    return (
      <p data-testid="ack-no-amount" className="text-caption text-[var(--muted-foreground)]">
        <StatusGlyph kind="unknown" label="인정할 차이 금액을 확인하지 못했습니다" />
      </p>
    );
  }
  if (offer.kind === 'unverifiable') {
    return (
      <p data-testid="ack-unverifiable" className="text-caption text-[var(--muted-foreground)]">
        <StatusGlyph kind="unknown" label={`입출금을 인정할 수 없습니다 · ${offer.reason}`} />
      </p>
    );
  }
  const reading = refreshing || accountRead?.phase === 'reading';
  if (offer.kind === 'stale') {
    return (
      <div data-testid="ack-stale" className="flex flex-wrap items-center gap-x-3 gap-y-1 text-caption">
        <StatusGlyph kind="stale" label={`${age(offer.readAgeMs)} · 이 값으로는 인정할 수 없습니다`} />
        <button
          type="button"
          disabled={reading}
          onClick={onRefresh}
          className="h-6 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] disabled:opacity-40"
        >
          {reading ? '계좌를 읽는 중' : '새로 불러온 뒤 인정'}
        </button>
        {accountRead?.phase === 'failed' ? (
          <span data-testid="ack-read-failed" role="alert" className="basis-full">
            <StatusGlyph kind="warn" label={accountRead.text} />
          </span>
        ) : null}
        {accountRead?.phase === 'ok' ? (
          <span data-testid="ack-read-still-stale" className="basis-full">
            <StatusGlyph kind="stale" label={`${accountRead.text} · 그래도 인정할 수 없습니다: ${describeStaleCause(offer.cause)}`} />
          </span>
        ) : null}
      </div>
    );
  }
  return (
    <div data-testid="ack-ready" className="flex flex-wrap items-center gap-x-3 gap-y-1 text-caption">
      <button
        type="button"
        onClick={onOpen}
        className="h-6 px-2 rounded border border-[var(--error)] text-[var(--error-text)] font-semibold hover:bg-[var(--err-tint)]"
      >
        {flowWord(offer.direction, offer.assetDeltas.length > 0)} 인정…
      </button>
      <span className="text-[var(--meta)]">{age(offer.readAgeMs)}</span>
      {accountRead?.phase === 'ok' ? (
        <span data-testid="ack-read-ok" className="basis-full">
          <StatusGlyph kind="ok" label={accountRead.text} />
        </span>
      ) : null}
    </div>
  );
}

export interface AccountFlowAckDialogProps {
  /** The session and projection the dialog was opened with; the dialog never re-reads them. */
  sessionId: string;
  /** The state of that session; a STOPPED one stays stopped after the acknowledgement. */
  sessionState?: string;
  expectedSequence: number;
  flow: AutomationExternalAccountFlowProjection;
  /** From the same projection: signed, exact. "0" when only coins differ. */
  delta: string;
  /** The sign of the KRW difference; `null` when only coins differ. */
  direction: AckDirection | null;
  /** Every differing coin, the server's strings; sent back unchanged. */
  assetDeltas?: readonly AutomationAccountAssetDelta[];
  /** Current roster rows on this account, only to preview which sessions will pause. */
  sessionsOnAccount: readonly AckSessionRow[];
  /** The global privacy setting; the amount is shown here only after an explicit reveal. */
  globallyMasked: boolean;
  /** Sends the request. Throws on refusal or transport failure; resolves with the raw response. */
  onSubmit: AccountFlowAckInput['onSubmit'];
  /** Resumes one session through the existing resume flow; resolves to an error sentence or null. */
  onResume: (sessionId: string) => Promise<string | null>;
  /** Re-reads the projection (used before reopening after a stale-amount refusal). */
  onRefresh: () => void;
  onClose: () => void;
  pushToast: (message: string, tone: 'warn') => void;
}

const ACK_TITLE = '외부 입출금 인정 · 되돌릴 수 없음';

/**
 * Tier T3: the highest confirmation in the app. It carries the whole safety burden of a
 * withdrawal acknowledgement, which lowers the loss reference and so can hide a loss made
 * outside this app. The amount is revealed only by an explicit action, the operator types it,
 * a withdrawal needs a second statement, and nothing is optimistic: the result shown is the
 * server's response.
 */
export function AccountFlowAckDialog({
  sessionId,
  sessionState,
  expectedSequence,
  flow,
  delta,
  direction,
  assetDeltas = [],
  sessionsOnAccount,
  globallyMasked,
  onSubmit,
  onResume,
  onRefresh,
  onClose,
  pushToast,
}: AccountFlowAckDialogProps) {
  const ack = useAccountFlowAck({ sessionId, expectedSequence, delta, direction, assetDeltas, globallyMasked, onSubmit, onResume });
  const {
    requestId,
    phase,
    resumeTarget,
    setResumeTarget,
    resumeBusy,
    resumeResult,
    cancelRef,
    doneRef,
    expected,
    amountVisible,
    hasAssets,
    canConfirm,
    submit,
    runResume,
  } = ack;
  const abs = expected;
  const absText = amountVisible ? formatPrice(abs).replace('₩', '') : '••••••';

  const confirmLabel = hasAssets ? `${flowWord(direction, true)} 인정` : `${flowWord(direction, false)} ${absText}원 인정`;
  const closable = phase.kind !== 'submitting';
  const bodyRef = useRef<HTMLDivElement>(null);
  // The notice mounts at the end of the scrolled body, behind the pinned buttons.
  useEffect(() => {
    if (phase.kind === 'unknown') bodyRef.current?.querySelector('[data-testid=ack-unknown]')?.scrollIntoView?.({ block: 'nearest' });
  }, [phase.kind]);
  const close = () => {
    // Closing drops the request id, so an unconfirmed outcome leaves a notice behind.
    if (phase.kind === 'unknown') pushToast(`${ACK_TITLE} · 결과를 확인하지 못한 채 닫았습니다. 서버가 받았을 수 있으니 현재 상태를 확인하십시오`, 'warn');
    ack.close();
    onClose();
  };

  return (
    <>
      <ModalShell
        open
        title={ACK_TITLE}
        onClose={() => {
          if (closable) close();
        }}
        maxWidth="max-w-xl"
        initialFocusRef={cancelRef}
        busy={phase.kind === 'submitting'}
      >
        <div ref={bodyRef} data-testid="ack-dialog" data-phase={phase.kind} className="space-y-3 text-body">
          {phase.kind === 'done' || phase.kind === 'refused' ? null : (
            <p className="rounded border border-[var(--error)] bg-[var(--err-tint)] px-3 py-2 shadow-[inset_3px_0_0_0_var(--error)]">
              <StatusGlyph
                kind="error"
                label="앱 밖에서 일어난 입출금을 이 계좌의 기준으로 받아들입니다. 인정하면 되돌릴 수 없습니다."
                className="font-semibold text-[var(--foreground)] items-start [&>span:last-child]:whitespace-normal"
              />
            </p>
          )}

          {phase.kind === 'done' ? (
            <DonePanel
              receipt={phase.receipt}
              sessionsOnAccount={sessionsOnAccount}
              amountVisible={amountVisible}
              resumeResult={resumeResult}
              onAskResume={setResumeTarget}
            />
          ) : phase.kind === 'refused' ? (
            <RefusedPanel refusal={phase.refusal} requestId={requestId} detailVisible={amountVisible} />
          ) : (
            <ReviewPanel
              ack={ack}
              flow={flow}
              delta={delta}
              direction={direction}
              assetDeltas={assetDeltas}
              sessionState={sessionState}
              sessionsOnAccount={sessionsOnAccount}
              globallyMasked={globallyMasked}
            />
          )}

          <div className="sticky -bottom-4 -mx-4 -mb-4 px-4 py-3 flex items-center justify-end gap-2 border-t border-[var(--border)] bg-[var(--card)]">
            <DialogCloseButtons
              done={phase.kind === 'done'}
              refusal={phase.kind === 'refused' ? phase.refusal : null}
              busy={phase.kind === 'submitting'}
              cancelLabel={phase.kind === 'unknown' ? '닫기 (결과 미확인)' : '취소'}
              doneRef={doneRef}
              cancelRef={cancelRef}
              onRefresh={onRefresh}
              onClose={close}
            />
            {phase.kind === 'done' || phase.kind === 'refused' ? null : (
              <button
                type="button"
                disabled={!canConfirm}
                onClick={() => void submit()}
                className="h-8 px-3 rounded bg-[var(--fault-solid)] text-white font-semibold hover:brightness-110 disabled:opacity-40"
              >
                {phase.kind === 'submitting' ? '처리 중…' : phase.kind === 'unknown' ? `같은 요청으로 다시 시도 · ${confirmLabel}` : confirmLabel}
              </button>
            )}
          </div>
        </div>
      </ModalShell>
      <ConfirmDialog
        open={resumeTarget !== null}
        title="세션 재개"
        description={resumeTarget ?? ''}
        irreversible="재개하면 이 세션이 다시 신규 주문을 낼 수 있습니다."
        confirmLabel="세션 재개"
        busy={resumeBusy}
        onConfirm={() => void runResume()}
        onClose={() => setResumeTarget(null)}
      />
    </>
  );
}
