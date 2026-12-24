import { useEffect, useRef } from 'react';
import { CONTROL_STALE_MS } from '@/lib/liveops/controlFreshness';

/** The phase a write dialog takes when its send has had no answer for `CONTROL_STALE_MS`. */
export const UNANSWERED = { kind: 'unknown', message: '서버가 아직 응답하지 않았습니다.', code: null } as const;

/**
 * The hang bound of a write dialog. Nothing is aborted: a send with no answer reads as unknown, which
 * lets the operator close or retry, and a late answer still counts until the dialog is closed.
 */
export function useBoundedSend() {
  const sending = useRef(false);
  const attempts = useRef(0);
  const pending = useRef(0);
  const settled = useRef(false);
  const closed = useRef(false);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);

  /** `send` answers with the phase to show and never throws. */
  const run = async <P extends { kind: string }>(send: () => Promise<P>, show: (phase: P | typeof UNANSWERED | { kind: 'submitting' }) => void) => {
    if (sending.current) return;
    sending.current = true;
    const attempt = ++attempts.current;
    // A timed-out attempt that ends later must not unlock the retry that replaced it.
    const release = () => {
      if (attempt === attempts.current) sending.current = false;
    };
    show({ kind: 'submitting' });
    pending.current += 1;
    const waiting = setTimeout(() => {
      release();
      show(UNANSWERED);
    }, CONTROL_STALE_MS);
    timer.current = waiting;
    const phase = await send();
    clearTimeout(waiting);
    pending.current -= 1;
    release();
    if (closed.current || settled.current) return;
    if (phase.kind === 'done') {
      settled.current = true;
      clearTimeout(timer.current);
      show(phase);
    } else {
      // Another send of this request is still out: a refusal here does not settle it.
      show(phase.kind !== 'unknown' && pending.current > 0 ? UNANSWERED : phase);
    }
  };

  const close = () => {
    closed.current = true;
    clearTimeout(timer.current);
  };

  return { run, close };
}
