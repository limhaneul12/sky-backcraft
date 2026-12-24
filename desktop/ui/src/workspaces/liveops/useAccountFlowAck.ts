import { useEffect, useRef, useState } from 'react';
import type { AutomationAccountAssetDelta } from '@/lib/contracts';
import { makeRequestId } from '@/lib/decimal';
import {
  AckNotSentError,
  classifyAckFailure,
  expectedAmountText,
  hasOutflow,
  parseAckResponse,
  typedAmountMatches,
  type AckDirection,
  type AckReceipt,
  type AckRefusal,
} from '@/lib/liveops/accountFlowAck';
import { useBoundedSend } from './useBoundedSend';
import { remedy, renderRemedy } from '@/lib/liveops/remedy';

type Phase =
  | { kind: 'review' }
  | { kind: 'submitting' }
  /** The request left but no answer came: the outcome is unknown, the same request id is retried. */
  | { kind: 'unknown'; message: string; code: string | null }
  | { kind: 'refused'; refusal: AckRefusal }
  | { kind: 'done'; receipt: AckReceipt };

/** What the acknowledgement dialog's state machine reads from the dialog's props. */
export interface AccountFlowAckInput {
  sessionId: string;
  expectedSequence: number;
  delta: string;
  direction: AckDirection | null;
  assetDeltas: readonly AutomationAccountAssetDelta[];
  globallyMasked: boolean;
  onSubmit: (request: {
    requestId: string;
    sessionId: string;
    expectedSequence: number;
    expectedDeltaKrw: string;
    expectedAssetDeltas: readonly AutomationAccountAssetDelta[];
    /** A resend after an unknown outcome: the same request, for the server to replay or refuse. */
    retry: boolean;
  }) => Promise<unknown>;
  onResume: (sessionId: string) => Promise<string | null>;
}

/**
 * The dialog's state machine: review, sending, and the server's answer (receipt, refusal or
 * unknown outcome), the typed amount and statement that gate the confirm, and the resume of an
 * affected session. Nothing is optimistic: the phase moves only on the server's response.
 */
export function useAccountFlowAck({
  sessionId,
  expectedSequence,
  delta,
  direction,
  assetDeltas,
  globallyMasked,
  onSubmit,
  onResume,
}: AccountFlowAckInput) {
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
  const bounded = useBoundedSend();
  const cancelRef = useRef<HTMLButtonElement>(null);
  const doneRef = useRef<HTMLButtonElement>(null);

  const expected = expectedAmountText(delta);
  const amountVisible = !globallyMasked || revealed;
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

  const send = async (retry: boolean): Promise<Phase> => {
    try {
      const raw = await onSubmit({
        requestId,
        sessionId,
        expectedSequence,
        expectedDeltaKrw: delta,
        expectedAssetDeltas: assetDeltas,
        retry,
      });
      const receipt = parseAckResponse(raw);
      return receipt
        ? { kind: 'done', receipt }
        : { kind: 'unknown', message: '서버 응답에 인정 영수증이 없어 반영 여부를 확인하지 못했습니다.', code: null };
    } catch (error) {
      if (error instanceof AckNotSentError) {
        const step = remedy('refresh', `${error.message}. 서버에는 아무것도 보내지 않았습니다`);
        return {
          kind: 'refused',
          refusal: {
            code: null,
            text: renderRemedy(step) ?? '',
            remedy: step,
            refreshable: true,
            certainty: 'not_sent',
          },
        };
      }
      const failure = classifyAckFailure(error);
      return failure.kind === 'refused'
        ? { kind: 'refused', refusal: failure.refusal }
        : { kind: 'unknown', message: failure.message, code: failure.code };
    }
  };

  const submit = async () => {
    if (!canConfirm) return;
    await bounded.run(() => send(phase.kind === 'unknown'), setPhase);
  };

  const runResume = async () => {
    const target = resumeTarget;
    if (!target) return;
    setResumeBusy(true);
    const problem = await onResume(target);
    setResumeBusy(false);
    setResumeResult((prev) => ({ ...prev, [target]: problem ?? 'ok' }));
    setResumeTarget(null);
  };

  return {
    requestId,
    phase,
    revealed,
    setRevealed,
    typed,
    setTyped,
    typedRejected,
    setTypedRejected,
    selfWithdrawn,
    setSelfWithdrawn,
    resumeTarget,
    setResumeTarget,
    resumeBusy,
    resumeResult,
    cancelRef,
    doneRef,
    expected,
    amountVisible,
    hasAssets,
    amountOk,
    outflow,
    needsStatement,
    canConfirm,
    submit,
    runResume,
    close: bounded.close,
  };
}

export type AccountFlowAckState = ReturnType<typeof useAccountFlowAck>;
