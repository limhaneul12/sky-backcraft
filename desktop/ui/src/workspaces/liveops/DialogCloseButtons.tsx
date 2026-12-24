import type { RefObject } from 'react';

/** The dismissing half of a write dialog's footer; the caller renders its own confirm button. */
export function DialogCloseButtons({
  done,
  refusal,
  busy,
  cancelLabel,
  doneRef,
  cancelRef,
  onRefresh,
  onClose,
}: {
  done: boolean;
  /** Set when the server refused; `refreshable` offers a reload before closing. */
  refusal: { refreshable: boolean } | null;
  busy: boolean;
  cancelLabel: string;
  doneRef: RefObject<HTMLButtonElement | null>;
  cancelRef: RefObject<HTMLButtonElement | null>;
  onRefresh: () => void;
  onClose: () => void;
}) {
  if (done) {
    return (
      <button
        ref={doneRef}
        type="button"
        onClick={onClose}
        className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)]"
      >
        닫기
      </button>
    );
  }
  if (refusal) {
    return (
      <>
        {refusal.refreshable ? (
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
    );
  }
  return (
    <button
      ref={cancelRef}
      type="button"
      onClick={onClose}
      disabled={busy}
      className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)] disabled:opacity-40"
    >
      {cancelLabel}
    </button>
  );
}
