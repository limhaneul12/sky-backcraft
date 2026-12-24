import { useRef } from 'react';
import { ModalShell } from './Primitives';
import { StatusGlyph } from './StatusGlyph';

/**
 * Tier T2: an irreversible action that stays on this machine (delete a paper session, prune
 * and compact storage, revoke every grant). The dialog says what happens, to how many, and
 * that it cannot be undone. Buttons are named for the outcome, focus starts on cancel and
 * Escape cancels. Market-affecting actions use their own server-snapshot dialogs instead.
 */
export function ConfirmDialog({
  open,
  title,
  description,
  count,
  countUnit = '건',
  irreversible = '되돌릴 수 없습니다.',
  confirmLabel,
  cancelLabel = '취소',
  busy = false,
  confirmDisabled = false,
  error,
  onConfirm,
  onClose,
  children,
}: {
  open: boolean;
  /** What will happen, as a sentence: "모의 세션 3건 삭제". */
  title: string;
  description?: string;
  /** How many items the action touches. `null` means the count is not known and is shown so. */
  count?: number | null;
  countUnit?: string;
  irreversible?: string;
  /** Names the outcome: "세션 3건 삭제", never "확인". */
  confirmLabel: string;
  cancelLabel?: string;
  busy?: boolean;
  /** Keeps the confirm button off until the operator has supplied what the action needs. */
  confirmDisabled?: boolean;
  error?: string | null;
  onConfirm: () => void;
  onClose: () => void;
  children?: React.ReactNode;
}) {
  const cancelRef = useRef<HTMLButtonElement>(null);
  return (
    <ModalShell open={open} title={title} onClose={onClose} maxWidth="max-w-md" initialFocusRef={cancelRef} busy={busy}>
      <div className="space-y-3 text-body">
        {description ? <p className="text-[var(--foreground)]">{description}</p> : null}
        {count !== undefined ? (
          <p className="text-[var(--muted-foreground)]">
            대상{' '}
            <span className="num font-semibold text-[var(--foreground)]">
              {count === null ? '— (개수를 확인하지 못했습니다)' : `${count}${countUnit}`}
            </span>
          </p>
        ) : null}
        {children}
        <p className="rounded border border-[var(--error)] bg-[var(--err-tint)] px-3 py-2">
          <StatusGlyph kind="error" label={<span className="whitespace-normal">{irreversible}</span>} className="font-semibold text-[var(--foreground)]" />
        </p>
        {error ? (
          <p role="alert" className="num text-caption text-[var(--error-text)] break-all">
            {error}
          </p>
        ) : null}
        <div className="flex items-center justify-end gap-2 pt-1">
          <button
            ref={cancelRef}
            type="button"
            onClick={onClose}
            disabled={busy}
            className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)] disabled:opacity-40"
          >
            {cancelLabel}
          </button>
          <button
            type="button"
            onClick={onConfirm}
            disabled={busy || confirmDisabled}
            className="h-8 px-3 rounded bg-[var(--fault-solid)] text-white font-semibold hover:brightness-110 disabled:opacity-40"
          >
            {busy ? '처리 중…' : confirmLabel}
          </button>
        </div>
      </div>
    </ModalShell>
  );
}
