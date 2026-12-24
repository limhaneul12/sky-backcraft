import { useEffect, useRef, useState, type ReactNode } from 'react';
import { makeRequestId } from '@/lib/decimal';
import { CONTROL_STALE_MS } from '@/lib/liveops/controlFreshness';
import { classifyCommandFailure, type CommandFailure } from '@/lib/liveops/operatorCommands';
import { useWorkbench } from '@/state/workbench';
import { ConfirmDialog } from './ui/ConfirmDialog';
import { ModalShell } from './ui/Primitives';
import { StatusGlyph } from './ui/StatusGlyph';

type Prepared<B> = { ok: true; body: B } | { ok: false; text: string };

type Notice =
  | { kind: 'refused'; code: string; text: string; known: boolean }
  /** The request left (or may have) and no answer came back: only a retry with the same id settles it. */
  | { kind: 'unknown'; code: string | null }
  /** This app stopped the command before sending: the server never saw it. */
  | { kind: 'not_sent'; text: string };

/**
 * An operator command behind a confirmation, and a required reason when the command records one. The
 * request is built once, at the first send, from a read taken then (`prepare`); a retry of an
 * unknown outcome sends that same request under the same id, so the server's idempotency answers
 * it. A refusal changes nothing here: the dialog stays open and the next try gets a new id and a
 * new read. A send with no answer after `CONTROL_STALE_MS` reads as unknown, so the dialog can be
 * closed; the request is not aborted and its late answer still counts while the dialog is open.
 */
export function OperatorCommandDialog<B extends object, R>({
  title,
  description,
  irreversible,
  confirmLabel,
  idPrefix,
  refusals = {},
  askReason = true,
  confirmDisabled = false,
  classify = (error) => classifyCommandFailure(error, refusals),
  facts,
  prepare,
  send,
  onDone,
  renderDone,
  onClose,
}: {
  title: string;
  description: string;
  irreversible: string;
  confirmLabel: string;
  idPrefix: string;
  refusals?: Readonly<Record<string, string>>;
  /** False for a command whose request has no reason field; `send` then gets an empty one. */
  askReason?: boolean;
  /** Additional gate preventing confirmation (for example, manual input verification). */
  confirmDisabled?: boolean;
  /** Sorts a thrown error; the default reads the operator routes' `reason_code` through `refusals`. */
  classify?: (error: unknown) => CommandFailure;
  /** What the operator is confirming, shown above the reason field. */
  facts: ReactNode;
  /** Reads what the request must carry right now; `ok: false` stops the command before sending. */
  prepare: () => Promise<Prepared<B>>;
  send: (body: B & { request_id: string; reason: string }) => Promise<R>;
  onDone: (response: R) => void;
  /** A success stays on screen as this content until the operator closes it; `null` holds nothing. `onDone` runs at once. */
  renderDone?: (response: R) => ReactNode;
  onClose: () => void;
}) {
  const [done, setDone] = useState<{ response: R } | null>(null);
  const [requestId, setRequestId] = useState(() => makeRequestId(idPrefix));
  const [reason, setReason] = useState('');
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  const frozen = useRef<(B & { request_id: string; reason: string }) | null>(null);
  const sending = useRef(false);
  const attempts = useRef(0);
  const pending = useRef(0);
  const settled = useRef(false);
  const closed = useRef(false);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  const trimmed = reason.trim();
  const { pushToast } = useWorkbench();
  const unknown = notice?.kind === 'unknown';
  // Closing drops the request id, so an unconfirmed outcome leaves a notice behind.
  const close = () => {
    if (unknown) pushToast(`${title} · 결과를 확인하지 못한 채 닫았습니다. 서버가 받았을 수 있으니 현재 상태를 확인하십시오`, 'warn');
    closed.current = true;
    clearTimeout(timer.current);
    onClose();
  };

  const submit = async () => {
    if (confirmDisabled || (askReason && trimmed === '') || sending.current) return;
    sending.current = true;
    setBusy(true);
    const attempt = ++attempts.current;
    // A timed-out attempt that ends later must not unlock the retry that replaced it.
    const release = () => {
      if (attempt !== attempts.current) return;
      sending.current = false;
      setBusy(false);
    };
    try {
      if (frozen.current === null) {
        const prepared = await prepare();
        if (!prepared.ok) {
          setNotice({ kind: 'not_sent', text: prepared.text });
          return;
        }
        frozen.current = { ...prepared.body, request_id: requestId, reason: trimmed };
      }
      pending.current += 1;
      const waiting = setTimeout(() => {
        setNotice({ kind: 'unknown', code: null });
        release();
      }, CONTROL_STALE_MS);
      timer.current = waiting;
      try {
        const response = await send(frozen.current);
        if (closed.current || settled.current) return;
        settled.current = true;
        clearTimeout(timer.current);
        // The side effects run now; a success view, if any, only waits to be read and closed.
        onDone(response);
        if (renderDone?.(response)) setDone({ response });
      } catch (error) {
        if (closed.current || settled.current) return;
        const failure = classify(error);
        if (failure.kind === 'unknown') {
          setNotice(failure);
        } else if (pending.current > 1) {
          // Another send of this request is still out: keep its id and body until it answers.
          setNotice({ kind: 'unknown', code: failure.code });
        } else {
          frozen.current = null;
          setRequestId(makeRequestId(idPrefix));
          setNotice(failure);
        }
      } finally {
        pending.current -= 1;
        clearTimeout(waiting);
      }
    } catch {
      // `prepare` failed before anything was sent.
      setNotice({ kind: 'not_sent', text: '서버 상태를 읽지 못해 보내지 않았습니다. 서버에는 아무것도 보내지 않았습니다' });
    } finally {
      release();
    }
  };

  if (done && renderDone) {
    return (
      <ModalShell open title={title} onClose={onClose}>
        <div className="space-y-3 text-body">
          {renderDone(done.response)}
          <div className="flex justify-end">
            <button
              type="button"
              onClick={onClose}
              className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)]"
            >
              닫기
            </button>
          </div>
        </div>
      </ModalShell>
    );
  }

  return (
    <ConfirmDialog
      open
      title={title}
      description={description}
      irreversible={irreversible}
      confirmLabel={unknown ? `같은 요청으로 다시 시도 · ${confirmLabel}` : confirmLabel}
      cancelLabel={unknown ? '닫기 (결과 미확인)' : '취소'}
      busy={busy}
      confirmDisabled={confirmDisabled || (askReason && trimmed === '')}
      onConfirm={() => void submit()}
      onClose={close}
    >
      {facts}
      {askReason ? (
        <label className="block space-y-1">
          <span className="font-semibold">사유 (필수 · 기록에 남습니다)</span>
          <textarea
            value={reason}
            maxLength={512}
            rows={2}
            readOnly={frozen.current !== null}
            disabled={busy}
            onChange={(event) => setReason(event.target.value)}
            className="control-field w-full px-2 py-1"
          />
        </label>
      ) : null}
      {notice ? (
        <div role="alert" data-testid="operator-command-notice" data-kind={notice.kind} className="rounded border border-[var(--error)] bg-[var(--err-tint)] px-3 py-2 space-y-1">
          {notice.kind === 'refused' ? (
            <>
              <StatusGlyph
                kind="error"
                label={notice.known ? '서버가 거절했습니다 · 아무것도 바뀌지 않았습니다' : '서버가 거절했습니다'}
                className="font-semibold"
              />
              <p>{notice.text}</p>
              <code className="num text-caption text-[var(--meta)] select-all">{notice.code}</code>
            </>
          ) : notice.kind === 'not_sent' ? (
            <StatusGlyph kind="error" label={notice.text} className="font-semibold" />
          ) : (
            <>
              <StatusGlyph kind="warn" label="요청 결과를 확인하지 못했습니다. 서버가 받았을 수 있습니다" className="font-semibold" />
              {notice.code ? <code className="num text-caption text-[var(--meta)] select-all">{notice.code}</code> : null}
              <p className="text-caption">
                같은 요청 번호로 다시 시도하면 서버가 중복을 걸러냅니다.{' '}
                <code className="num select-all text-[var(--meta)]">{requestId}</code>
              </p>
            </>
          )}
        </div>
      ) : null}
    </ConfirmDialog>
  );
}
