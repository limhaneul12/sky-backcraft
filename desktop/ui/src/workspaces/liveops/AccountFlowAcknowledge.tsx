import { useEffect, useRef, useState } from 'react';
import type { AutomationAccountAssetDelta, AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import { formatClock, formatPrice, makeRequestId } from '@/lib/decimal';
import {
  AckNotSentError,
  classifyAckFailure,
  describeStaleCause,
  expectedAmountText,
  hasOutflow,
  isAcceptableAmountInput,
  parseAckResponse,
  isStoppedAck,
  previewAckEffect,
  referenceAfter,
  typedAmountMatches,
  type AckDirection,
  type AckOffer,
  type AckReceipt,
  type AckRefusal,
} from '@/lib/liveops/accountFlowAck';
import { labelOfSessionState } from '@/lib/liveops/labels';
import { hardStopRuns } from '@/lib/liveops/positionManagement';
import { remedy, renderRemedy } from '@/lib/liveops/remedy';
import type { AccountReadState } from './useAccountRead';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { ModalShell } from '@/components/ui/Primitives';
import { formatAge } from '@/components/ui/RelativeTime';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

const DIRECTION_WORD: Record<AckDirection, string> = { deposit: '입금', withdrawal: '출금' };

/** Coins in the difference make "입금/출금" wrong: a coin bought by hand is cash out and coin in. */
export function flowWord(direction: AckDirection | null, withCoins: boolean): string {
  if (withCoins) return '외부 변동(원화·코인)';
  return direction === null ? '외부 변동' : DIRECTION_WORD[direction];
}

/** What the entry points (the ladder row and the reconciliation tab) show instead of a bare button. */
export function AccountFlowAckEntry({
  offer,
  onOpen,
  onRefresh,
  refreshing = false,
  accountRead,
  shortfallSessions = [],
  onSelectSession,
}: {
  offer: AckOffer;
  onOpen: () => void;
  onRefresh: () => void;
  refreshing?: boolean;
  /** The state of the fresh account read the stale button takes; absent means only a refetch. */
  accountRead?: AccountReadState;
  /** LIVE sessions on this account that trade a coin which differs, for the shortfall remedy. */
  shortfallSessions?: readonly AckSessionRow[];
  /** Goes to that session's own screen, where it is stopped and its position released. */
  onSelectSession?: (sessionId: string) => void;
}) {
  if (offer.kind === 'none') return null;
  const age = (ms: number | null) => (ms === null ? '읽은 시각 미확인' : `계좌를 읽은 지 ${formatAge(Math.floor(ms / 1000))}`);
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
                    {onSelectSession ? (
                      <button
                        type="button"
                        onClick={() => onSelectSession(row.sessionId)}
                        className="h-6 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)]"
                      >
                        세션 보기
                      </button>
                    ) : null}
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
        <StatusGlyph kind="stale" label={`${age(offer.readAgeMs)} · 오래된 값으로는 인정할 수 없습니다`} />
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

export interface AckSessionRow {
  sessionId: string;
  market: string;
  state: string;
  recoveryReason?: string | null;
}

type Phase =
  | { kind: 'review' }
  | { kind: 'submitting' }
  /** The request left but no answer came: the outcome is unknown, the same request id is retried. */
  | { kind: 'unknown'; message: string; code: string | null }
  | { kind: 'refused'; refusal: AckRefusal }
  | { kind: 'done'; receipt: AckReceipt };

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
  onSubmit: (request: {
    requestId: string;
    sessionId: string;
    expectedSequence: number;
    expectedDeltaKrw: string;
    expectedAssetDeltas: readonly AutomationAccountAssetDelta[];
  }) => Promise<unknown>;
  /** Resumes one session through the existing resume flow; resolves to an error sentence or null. */
  onResume: (sessionId: string) => Promise<string | null>;
  /** Re-reads the projection (used before reopening after a stale-amount refusal). */
  onRefresh: () => void;
  onClose: () => void;
}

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
}: AccountFlowAckDialogProps) {
  // One request id per dialog open; a retry of an unknown outcome reuses it, so the server's
  // idempotency applies. A refusal is terminal for that id, so a new open makes a new one.
  const [requestId] = useState(() => makeRequestId('auto-ack-flow'));
  const [phase, setPhase] = useState<Phase>({ kind: 'review' });
  const [revealed, setRevealed] = useState(false);
  const [typed, setTyped] = useState('');
  const [typedRejected, setTypedRejected] = useState(false);
  const [selfWithdrawn, setSelfWithdrawn] = useState(false);
  const [resumeTarget, setResumeTarget] = useState<string | null>(null);
  const [resumeBusy, setResumeBusy] = useState(false);
  const [resumeResult, setResumeResult] = useState<Record<string, string>>({});
  const sending = useRef(false);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const doneRef = useRef<HTMLButtonElement>(null);

  const expected = expectedAmountText(delta);
  const amountVisible = !globallyMasked || revealed;
  const abs = expected;
  const signedText = amountVisible ? `${direction === 'deposit' ? '+' : '−'}${formatPrice(abs)}` : '••••••';
  const absText = amountVisible ? formatPrice(abs).replace('₩', '') : '••••••';
  const adjusted = flow.adjusted_reference_equity_krw ?? null;
  const after = referenceAfter(adjusted, delta);
  const hasKrw = direction !== null;
  const hasAssets = assetDeltas.length > 0;
  // The typed KRW amount guards a KRW difference; coins alone are guarded by the statement below.
  const amountOk = !hasKrw || typedAmountMatches(typed, delta);
  const outflow = hasOutflow(direction, assetDeltas);
  const needsStatement = outflow || hasAssets;
  const canConfirm =
    amountVisible && amountOk && (!needsStatement || selfWithdrawn) && (phase.kind === 'review' || phase.kind === 'unknown');

  useEffect(() => {
    if (phase.kind === 'done' || phase.kind === 'refused') doneRef.current?.focus();
  }, [phase.kind]);

  const submit = async () => {
    if (!canConfirm || sending.current) return;
    sending.current = true;
    setPhase({ kind: 'submitting' });
    try {
      const raw = await onSubmit({
        requestId,
        sessionId,
        expectedSequence,
        expectedDeltaKrw: delta,
        expectedAssetDeltas: assetDeltas,
      });
      const receipt = parseAckResponse(raw);
      if (receipt) setPhase({ kind: 'done', receipt });
      else
        setPhase({
          kind: 'unknown',
          message: '서버 응답에 인정 영수증이 없어 반영 여부를 확인하지 못했습니다.',
          code: null,
        });
    } catch (error) {
      if (error instanceof AckNotSentError) {
        const step = remedy('refresh', `${error.message}. 서버에는 아무것도 보내지 않았습니다`);
        setPhase({
          kind: 'refused',
          refusal: {
            code: null,
            text: renderRemedy(step) ?? '',
            remedy: step,
            refreshable: true,
            certainty: 'not_sent',
          },
        });
      } else {
        const failure = classifyAckFailure(error);
        if (failure.kind === 'refused') setPhase({ kind: 'refused', refusal: failure.refusal });
        else setPhase({ kind: 'unknown', message: failure.message, code: failure.code });
      }
    } finally {
      sending.current = false;
    }
  };

  const confirmLabel = hasAssets ? `${flowWord(direction, true)} 인정` : `${flowWord(direction, false)} ${absText}원 인정`;
  const closable = phase.kind !== 'submitting';

  const runResume = async () => {
    const target = resumeTarget;
    if (!target) return;
    setResumeBusy(true);
    const problem = await onResume(target);
    setResumeBusy(false);
    setResumeResult((prev) => ({ ...prev, [target]: problem ?? 'ok' }));
    setResumeTarget(null);
  };

  return (
    <>
      <ModalShell
        open
        title="외부 입출금 인정 · 되돌릴 수 없음"
        onClose={() => {
          if (closable) onClose();
        }}
        maxWidth="max-w-xl"
        initialFocusRef={cancelRef}
        busy={phase.kind === 'submitting'}
      >
        <div data-testid="ack-dialog" data-phase={phase.kind} className="space-y-3 text-body">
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
            <>
              <dl className="space-y-1.5">
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                  <dt className="text-[var(--meta)] w-28 shrink-0">{hasAssets ? '원화 차이' : '관측된 차이'}</dt>
                  <dd className="flex flex-wrap items-center gap-x-3">
                    {hasKrw ? (
                      <>
                        <span className="font-semibold">{DIRECTION_WORD[direction]}</span>
                        <span data-testid="ack-amount" className="num num-lg font-semibold">
                          {signedText}
                        </span>
                      </>
                    ) : (
                      <span data-testid="ack-amount" className="text-[var(--muted-foreground)]">
                        원화 차이 없음 (서버 값 {delta})
                      </span>
                    )}
                    {globallyMasked ? (
                      <button
                        type="button"
                        onClick={() => setRevealed((value) => !value)}
                        className="h-6 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] text-caption"
                      >
                        {revealed ? '금액 숨기기' : '금액 보기'}
                      </button>
                    ) : null}
                  </dd>
                </div>
                {hasAssets ? (
                  <div className="flex gap-x-3">
                    <dt className="text-[var(--meta)] w-28 shrink-0">코인 수량 차이</dt>
                    <dd data-testid="ack-asset-deltas">
                      <ul className="space-y-0.5">
                        {assetDeltas.map((asset) => (
                          <li key={asset.currency} className="num">
                            <span className="font-semibold">{asset.currency}</span>{' '}
                            <span data-testid={`ack-asset-${asset.currency}`}>{amountVisible ? asset.delta : '••••••'}</span>
                          </li>
                        ))}
                      </ul>
                      <p className="text-caption text-[var(--meta)]">
                        거래소가 가진 수량에서 장부 수량을 뺀 값입니다 (서버 값). 원화 평가는 인정 시점의 확정 시세로 서버가 정합니다.
                      </p>
                      <p data-testid="ack-sold-coin-note" className="text-caption text-[var(--muted-foreground)]">
                        직접 판 코인이 있으면 세션을 중지하고 포지션 기록을 해제하십시오. 그렇지 않으면 앱이 기록된 수량을 그대로 팝니다.
                      </p>
                    </dd>
                  </div>
                ) : null}
                <div className="flex gap-x-3">
                  <dt className="text-[var(--meta)] w-28 shrink-0">손실 기준 평가액</dt>
                  <dd data-testid="ack-reference" className="space-y-0.5">
                    {hasAssets ? (
                      <span>코인의 원화 평가액은 인정 뒤 서버 응답으로만 보여 줍니다 · 인정 후 값은 계산하지 않습니다</span>
                    ) : adjusted === null || after === null ? (
                      <span>기준 평가액을 확인하지 못했습니다 · 인정 후 값을 보여줄 수 없습니다</span>
                    ) : (
                      <>
                        <div className="num">
                          지금 {amountVisible ? formatPrice(adjusted) : '••••••'}
                          <span className="text-[var(--meta)]"> · 서버 값</span>
                        </div>
                        <div className="num">
                          인정 후 {amountVisible ? formatPrice(after) : '••••••'}
                          <span className="text-[var(--meta)]"> · 계산값</span>
                        </div>
                        <div className="text-caption text-[var(--meta)]">
                          계산값은 이 화면에서 정확한 소수 덧셈으로 계산한 값입니다 (서버 값 아님)
                        </div>
                      </>
                    )}
                  </dd>
                </div>
              </dl>

              <p className="text-[var(--muted-foreground)]">
                {hasAssets
                  ? '코인을 앱 밖에서 사고판 경우 원화는 나가고 코인은 들어오는 식으로 함께 바뀝니다. 인정하면 원화와 코인의 평가액 합계만큼 손실 기준 평가액이 바뀌고, 그 일부가 손실이라면 활성화 손실 한도가 그 손실을 가릴 수 있습니다.'
                  : outflow
                    ? '출금을 인정하면 손실 기준 평가액이 낮아집니다. 앱 밖에서 거래해 생긴 손실도 똑같이 잔고 감소로 보이므로, 이 금액이 손실이라면 인정하는 순간 활성화 손실 한도가 그 손실을 가리게 됩니다.'
                    : '입금을 인정하면 손실 기준 평가액이 높아집니다. 손실 한도를 느슨하게 만들지 않고 더 엄격하게만 만듭니다.'}
              </p>

              <div data-testid="ack-sessions" className="space-y-0.5">
                <p className="font-semibold">이 계좌의 LIVE 세션에 미치는 영향</p>
                <p className="text-[var(--muted-foreground)]">
                  실행 중인 세션은 일시정지되며 직접 재개해야 합니다. 이 입출금 때문에 대조 필요였던 세션도 일시정지로 바뀌고, 다른 사유로 멈춘 세션은 그
                  상태가 유지됩니다. 일시정지된 세션은 전략 판단을 하지 않습니다. 사유 없이 일시정지했거나 이 입출금 때문에 멈춘 세션은 조건이 맞으면 강제
                  손절이 계속 작동하고, 주문 대조나 재시작 뒤 대조를 기다리는 세션은 손절도 작동하지 않으므로 업비트에서 직접 확인하십시오. 인정 뒤의 손절 여부는
                  세션 화면의 포지션 줄과 서버 응답이 말합니다.
                </p>
                {sessionState === 'STOPPED' ? (
                  <p data-testid="ack-via-stopped" className="text-[var(--muted-foreground)]">
                    {sessionsOnAccount.length === 0
                      ? '이 인정은 종료된 세션을 통해 진행됩니다. 현재 목록에는 실행 중·일시정지·대조 필요 LIVE 세션이 없고, 서버가 받으면 세션은 종료된 채로 남으며 재개할 필요가 없습니다.'
                      : '이 인정은 종료된 세션을 통해 진행됩니다. 이 계좌에 실행 중·일시정지·대조 필요 세션이 있으면 서버가 종료된 세션으로는 받지 않으므로, 그 세션을 선택해 인정하십시오.'}
                  </p>
                ) : null}
                {sessionsOnAccount.length > 0 ? (
                  <ul className="pl-4 list-disc text-caption">
                    {sessionsOnAccount.map((row) => {
                      const effect = previewAckEffect(row.state, row.recoveryReason);
                      return (
                        <li key={row.sessionId}>
                          <span className="num">{row.market}</span> · <span className="num select-all">{row.sessionId}</span> ·{' '}
                          {labelOfSessionState(row.state)}
                          {effect ? ` → ${effect}` : ''} (현재 목록 기준)
                        </li>
                      );
                    })}
                  </ul>
                ) : (
                  <p className="text-caption text-[var(--meta)]">영향받는 세션 목록은 인정 뒤 서버 응답에서 확인됩니다.</p>
                )}
              </div>

              {hasKrw ? (
              <div className="space-y-1">
                <label htmlFor="ack-typed" className="block font-semibold">
                  금액을 숫자로 입력하십시오 (부호 제외 · 원)
                </label>
                <div className="flex items-center gap-2">
                  <span aria-hidden="true" className="num w-4 text-center">
                    {direction === 'deposit' ? '+' : '−'}
                  </span>
                  <input
                    id="ack-typed"
                    type="text"
                    inputMode="numeric"
                    autoComplete="off"
                    spellCheck={false}
                    disabled={!amountVisible || phase.kind === 'submitting'}
                    value={typed}
                    onChange={(event) => {
                      const next = event.target.value;
                      // Rejected, never cleaned: "1,824" or "1824원" is not silently turned into a match.
                      if (isAcceptableAmountInput(next, expected)) {
                        setTyped(next);
                        setTypedRejected(false);
                      } else {
                        setTypedRejected(true);
                      }
                    }}
                    onKeyDown={(event) => {
                      if (event.key === 'Enter') event.preventDefault();
                    }}
                    className="control-field h-8 w-56 px-2 num"
                  />
                  {amountVisible ? null : (
                    <span className="text-caption text-[var(--meta)]">먼저 [금액 보기]로 금액을 확인하십시오</span>
                  )}
                  {typedRejected ? (
                    <span role="status" data-testid="ack-typed-rejected" className="text-caption text-[var(--warn)]">
                      숫자만 입력할 수 있습니다 (쉼표·공백·부호·원 제외)
                    </span>
                  ) : typed !== '' && !amountOk ? (
                    <span role="status" className="text-caption text-[var(--warn)]">
                      금액이 다릅니다
                    </span>
                  ) : null}
                </div>
              </div>
              ) : null}

              {needsStatement ? (
                <label className="flex items-start gap-2 rounded border border-[var(--error)] px-3 py-2">
                  <input
                    type="checkbox"
                    checked={selfWithdrawn}
                    disabled={phase.kind === 'submitting'}
                    onChange={(event) => setSelfWithdrawn(event.target.checked)}
                    className="mt-0.5"
                  />
                  <span className="font-semibold">
                    {hasAssets
                      ? '이 변동은 내가 직접 입출금하거나 앱 밖에서 사고판 것이며, 앱 밖에서의 매매 손실이 아닙니다'
                      : '이 금액은 내가 직접 출금한 것이며, 앱 밖에서의 매매 손실이 아닙니다'}
                  </span>
                </label>
              ) : null}

              {phase.kind === 'unknown' ? (
                <div role="alert" data-testid="ack-unknown" className="rounded border border-[var(--warn)] bg-[var(--warn-tint)] px-3 py-2 space-y-0.5">
                  <StatusGlyph kind="warn" label={phase.message} className="font-semibold" />
                  {phase.code ? <code className="num text-caption text-[var(--meta)] select-all block">{phase.code}</code> : null}
                  <p className="text-caption">
                    같은 요청 번호로 다시 시도하면 서버가 중복을 걸러냅니다.{' '}
                    <code className="num select-all text-[var(--meta)]">{requestId}</code>
                  </p>
                </div>
              ) : null}
            </>
          )}

          <div className="flex items-center justify-end gap-2 pt-1">
            {phase.kind === 'done' ? (
              <button
                ref={doneRef}
                type="button"
                onClick={onClose}
                className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)]"
              >
                닫기
              </button>
            ) : phase.kind === 'refused' ? (
              <>
                {phase.refusal.refreshable ? (
                  <button
                    type="button"
                    onClick={() => {
                      onRefresh();
                      onClose();
                    }}
                    className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)]"
                  >
                    새로 불러오고 닫기
                  </button>
                ) : null}
                <button
                  ref={doneRef}
                  type="button"
                  onClick={onClose}
                  className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)]"
                >
                  닫기
                </button>
              </>
            ) : (
              <>
                <button
                  ref={cancelRef}
                  type="button"
                  onClick={onClose}
                  disabled={phase.kind === 'submitting'}
                  className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)] disabled:opacity-40"
                >
                  취소
                </button>
                <button
                  type="button"
                  disabled={!canConfirm}
                  onClick={() => void submit()}
                  className="h-8 px-3 rounded bg-[var(--fault-solid)] text-white font-semibold hover:brightness-110 disabled:opacity-40"
                >
                  {phase.kind === 'submitting' ? '처리 중…' : phase.kind === 'unknown' ? `같은 요청으로 다시 시도 · ${confirmLabel}` : confirmLabel}
                </button>
              </>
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

const REFUSED_HEAD: Record<AckRefusal['certainty'], string> = {
  none_changed: '서버가 인정을 거절했습니다 · 세션과 기준은 바뀌지 않았습니다',
  unconfirmed: '서버가 오류로 답했습니다 · 인정이 반영되었는지 확인되지 않았습니다',
  not_sent: '서버에 보내지 않았습니다 · 아무것도 바뀌지 않았습니다',
};

function RefusedPanel({
  refusal,
  requestId,
  detailVisible,
}: {
  refusal: AckRefusal;
  requestId: string;
  detailVisible: boolean;
}) {
  return (
    <div role="alert" data-testid="ack-refused" data-certainty={refusal.certainty} className="rounded border border-[var(--error)] bg-[var(--err-tint)] px-3 py-2 space-y-1">
      <StatusGlyph kind="error" label={REFUSED_HEAD[refusal.certainty]} className="font-semibold" />
      <p>{refusal.text}</p>
      {refusal.code ? <code className="num text-caption text-[var(--meta)] select-all">{refusal.code}</code> : null}
      {refusal.detail && detailVisible ? (
        <p className="text-caption text-[var(--meta)] break-words">{refusal.detail}</p>
      ) : null}
      <p className="text-caption text-[var(--meta)]">
        요청 번호 <code className="num select-all">{requestId}</code>
      </p>
    </div>
  );
}

function DonePanel({
  receipt,
  sessionsOnAccount,
  amountVisible,
  resumeResult,
  onAskResume,
}: {
  receipt: AckReceipt;
  /** The roster rows read before sending: their recovery reasons say whether a paused session's stop runs. */
  sessionsOnAccount: readonly AckSessionRow[];
  amountVisible: boolean;
  resumeResult: Record<string, string>;
  onAskResume: (sessionId: string) => void;
}) {
  const holding = receipt.affected.filter((item) => item.holds_position && item.state === 'PAUSED');
  // A paused holder's stop runs only when its reason is known to leave it running; a session the
  // list did not show, or one waiting for a read-back, is told to be checked at the exchange.
  const stopRuns = holding.every(
    (item) => hardStopRuns('PAUSED', sessionsOnAccount.find((row) => row.sessionId === item.session_id)?.recoveryReason) === 'runs' &&
      sessionsOnAccount.some((row) => row.sessionId === item.session_id),
  );
  const stoppedHolding = receipt.affected.filter((item) => item.holds_position && item.state === 'STOPPED');
  const replayed = receipt.outcome === 'REPLAYED';
  return (
    <div data-testid="ack-done" className="space-y-2">
      <p>
        <StatusGlyph
          kind="ok"
          label={
            replayed
              ? '이미 인정된 요청입니다 (서버가 중복을 걸러냈습니다)'
              : receipt.assetFlows.length > 0
                ? '서버가 외부 변동을 인정했습니다'
                : '서버가 입출금을 인정했습니다'
          }
          className="font-semibold"
        />{' '}
        <span className="num text-[var(--meta)]">
          원화 {amountVisible ? formatPrice(receipt.amountKrw) : '••••••'} · {formatClock(receipt.acknowledgedAtUtc)} (KST)
        </span>
      </p>
      {receipt.assetFlows.length > 0 ? (
        <table data-testid="ack-asset-flows" className="w-full text-left text-caption">
          <thead className="text-[var(--meta)]">
            <tr>
              <th className="font-medium py-1">코인</th>
              <th className="font-medium text-right">수량</th>
              <th className="font-medium text-right">적용 시세 (원)</th>
              <th className="font-medium text-right">원화 평가액</th>
            </tr>
          </thead>
          <tbody className="num">
            {receipt.assetFlows.map((flow) => (
              <tr key={flow.currency} className="border-t border-[var(--border)]">
                <td className="py-1">{flow.currency}</td>
                <td className="text-right">{amountVisible ? flow.quantity : '••••••'}</td>
                <td className="text-right">{amountVisible ? formatPrice(flow.mark_price_krw) : '••••••'}</td>
                <td className="text-right">{amountVisible ? formatPrice(flow.value_krw) : '••••••'}</td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : null}
      {holding.length > 0 ? (
        <div
          role="alert"
          data-testid="ack-position-warning"
          className="rounded bg-[var(--fault-solid)] text-white px-3 py-2 space-y-1"
        >
          <p className="font-semibold">
            {stopRuns
              ? '◆ 포지션을 보유한 세션이 일시정지 상태입니다 · 세션은 전략 판단을 하지 않습니다'
              : '◆ 포지션을 보유한 세션이 일시정지 상태입니다 · 손절이 작동하지 않을 수 있습니다'}
          </p>
          <p>
            {stopRuns
              ? '강제 손절은 조건이 맞으면 계속 작동합니다. 지금 작동하는지는 세션 화면의 포지션 줄에서 확인하십시오. 전략 청산을 받으려면 재개하고, 아니면 직접 포지션을 정리하십시오. 자동으로 재개하지 않습니다.'
              : '주문 대조나 재시작 뒤 대조를 기다리는 세션은 손절도 작동하지 않습니다. 업비트에서 보유 수량을 직접 확인하고, 재개하거나 직접 포지션을 정리하십시오. 자동으로 재개하지 않습니다.'}
          </p>
        </div>
      ) : null}
      {stoppedHolding.length > 0 ? (
        <div role="alert" data-testid="ack-stopped-holding" className="rounded bg-[var(--fault-solid)] text-white px-3 py-2">
          ◆ 종료된 세션에 보유 기록이 남아 있습니다 · 종료된 세션은 손절도 하지 않으므로 업비트에서 보유 수량을 직접 확인하십시오
        </div>
      ) : null}
      {receipt.affected.length === 0 ? (
        <p className="text-[var(--meta)]">영향받은 세션 목록이 응답에 없습니다. 세션 상태를 직접 확인하십시오.</p>
      ) : (
        <table data-testid="ack-affected" className="w-full text-left text-caption">
          <thead className="text-[var(--meta)]">
            <tr>
              <th className="font-medium py-1">세션</th>
              <th className="font-medium">상태 변화</th>
              <th className="font-medium">포지션</th>
              <th className="font-medium text-right">조치</th>
            </tr>
          </thead>
          <tbody>
            {receipt.affected.map((item) => {
              const result = resumeResult[item.session_id];
              return (
                <tr key={item.session_id} className="border-t border-[var(--border)]">
                  <td className="py-1 num select-all">{item.session_id}</td>
                  <td>
                    {labelOfSessionState(item.previous_state)} → {labelOfSessionState(item.state)}
                  </td>
                  <td>{item.holds_position ? <span className="font-semibold">보유 중</span> : '없음'}</td>
                  <td className="text-right">
                    {result === 'ok' ? (
                      <StatusGlyph kind="ok" label="재개 요청 반영됨" />
                    ) : isStoppedAck(item) ? (
                      <span data-testid="ack-stays-stopped" className="text-[var(--muted-foreground)]">
                        종료된 채로 남음 · 재개 필요 없음
                      </span>
                    ) : item.state === 'PAUSED' ? (
                      <>
                        {result ? <span className="text-[var(--error-text)] mr-2">{result}</span> : null}
                        <button
                          type="button"
                          onClick={() => onAskResume(item.session_id)}
                          className="h-6 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)]"
                        >
                          재개
                        </button>
                      </>
                    ) : null}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      )}
    </div>
  );
}
