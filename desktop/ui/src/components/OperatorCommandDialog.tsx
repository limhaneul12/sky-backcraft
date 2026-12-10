import { useRef, useState, type ReactNode } from 'react';
import { makeRequestId } from '@/lib/decimal';
import { classifyCommandFailure } from '@/lib/liveops/operatorCommands';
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
 * A desktop-only operator command behind a reason and a confirmation. The reason is required. The
 * request is built once, at the first send, from a read taken then (`prepare`); a retry of an
 * unknown outcome sends that same request under the same id, so the server's idempotency answers
 * it. A refusal changes nothing here: the dialog stays open and the next try gets a new id and a
 * new read.
 */
export function OperatorCommandDialog<B extends object, R>({
  title,
  description,
  irreversible,
  confirmLabel,
  idPrefix,
  refusals,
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
  refusals: Readonly<Record<string, string>>;
  /** What the operator is confirming, shown above the reason field. */
  facts: ReactNode;
  /** Reads what the request must carry right now; `ok: false` stops the command before sending. */
  prepare: () => Promise<Prepared<B>>;
  send: (body: B & { request_id: string; reason: string }) => Promise<R>;
  onDone: (response: R) => void;
  /** When given, a success stays on screen as this content until the operator closes it. `onDone` runs at once. */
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
  const trimmed = reason.trim();

  const submit = async () => {
    if (trimmed === '' || sending.current) return;
    sending.current = true;
    setBusy(true);
    try {
      if (frozen.current === null) {
        const prepared = await prepare();
        if (!prepared.ok) {
          setNotice({ kind: 'not_sent', text: prepared.text });
          return;
        }
        frozen.current = { ...prepared.body, request_id: requestId, reason: trimmed };
      }
      try {
        const response = await send(frozen.current);
        // The side effects run now; a success view, if any, only waits to be read and closed.
        onDone(response);
        if (renderDone) setDone({ response });
      } catch (error) {
        const failure = classifyCommandFailure(error, refusals);
        if (failure.kind === 'refused') {
          frozen.current = null;
          setRequestId(makeRequestId(idPrefix));
          setNotice(failure);
        } else {
          setNotice(failure);
        }
      }
    } catch {
      // `prepare` failed before anything was sent.
      setNotice({ kind: 'not_sent', text: '서버 상태를 읽지 못해 보내지 않았습니다. 서버에는 아무것도 보내지 않았습니다' });
    } finally {
      sending.current = false;
      setBusy(false);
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
      confirmLabel={notice?.kind === 'unknown' ? `같은 요청으로 다시 시도 · ${confirmLabel}` : confirmLabel}
      busy={busy}
      confirmDisabled={trimmed === ''}
      onConfirm={() => void submit()}
      onClose={onClose}
    >
      {facts}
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
