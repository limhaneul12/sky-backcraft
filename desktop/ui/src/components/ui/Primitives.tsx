import React from 'react';
import { AlertTriangle, Check, Copy, Unplug, X } from 'lucide-react';
import { decimalSign, formatKrw, formatQty, type DecimalInput } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';

import { StatusBadge } from './StatusBadge';

export { StatusBadge, type BadgeTone } from './StatusBadge';

export function MoneyValue({
  value,
  decimals = 0,
  signed = false,
  colored = false,
  className = '',
  unavailableText = '—',
  includeSymbol = true,
}: {
  value: DecimalInput;
  decimals?: number;
  signed?: boolean;
  colored?: boolean;
  className?: string;
  unavailableText?: string;
  includeSymbol?: boolean;
}) {
  const { balanceMasked } = useWorkbench();
  const formatted = formatKrw(value, {
    decimals,
    signed,
    masked: balanceMasked,
    unavailableText,
    includeSymbol,
  });
  const sign = decimalSign(value);
  // Direction, not good or bad: red up and blue down (Upbit's convention), never green and red.
  const colorClass = !colored
    ? ''
    : sign === 'positive'
      ? 'text-[var(--dir-up)]'
      : sign === 'negative'
        ? 'text-[var(--dir-down)]'
        : 'text-[var(--muted-foreground)]';
  const arrow = colored && sign === 'positive' ? '↑' : colored && sign === 'negative' ? '↓' : '';

  return (
    <span className={`num ${colorClass} ${className}`} title={balanceMasked ? '잔고 마스킹 활성화됨' : String(value ?? '')}>
      {arrow ? (
        <span aria-hidden="true" className="mr-0.5">
          {arrow}
        </span>
      ) : null}
      {formatted}
    </span>
  );
}

export function QtyValue({
  value,
  maxDecimals = 6,
  className = '',
}: {
  value: DecimalInput;
  maxDecimals?: number;
  className?: string;
}) {
  const { balanceMasked } = useWorkbench();
  return (
    <span className={`num ${className}`}>
      {formatQty(value, { maxDecimals, masked: balanceMasked })}
    </span>
  );
}

export function CopyableChip({
  value,
  label,
  truncateChars = 16,
}: {
  value: string;
  label?: string;
  truncateChars?: number;
}) {
  const [copied, setCopied] = React.useState(false);

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
      setTimeout(() => setCopied(false), 1400);
    } catch {
      // Clipboard unavailable in restricted environment
    }
  };

  const display =
    value.length > truncateChars ? `${value.slice(0, truncateChars)}…` : value;

  return (
    <button
      type="button"
      onClick={() => void handleCopy()}
      title={`클릭하여 복사: ${value}`}
      className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] text-caption num text-[var(--foreground)] transition-colors"
    >
      {label ? <span className="text-[var(--muted-foreground)] font-sans">{label}</span> : null}
      <span>{display}</span>
      {copied ? (
        <Check className="w-3 h-3 text-[var(--success)]" strokeWidth={1.75} />
      ) : (
        <Copy className="w-3 h-3 text-[var(--muted-foreground)]" strokeWidth={1.5} />
      )}
    </button>
  );
}

export function OfflineGuardBanner({ workspaceTitle }: { workspaceTitle: string }) {
  const { setWorkspace, bootstrapError } = useWorkbench();
  return (
    <div className="p-4">
      <div className="max-w-2xl border border-[var(--border)] bg-[var(--card)] rounded-md p-4 space-y-2.5 text-caption">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-2 font-semibold text-section text-[var(--foreground)]">
            <Unplug className="w-4 h-4 text-[var(--warning)]" strokeWidth={1.75} />
            <span>{workspaceTitle} — OFFLINE / DISCONNECTED</span>
          </div>
          <StatusBadge tone="warn">DESKTOP TRANSPORT OFFLINE</StatusBadge>
        </div>
        <p className="text-[var(--muted-foreground)] leading-relaxed">
          로컬 Tauri 호스트 또는 전용 Desktop 루프백 MCP 서버에 연결되어 있지 않습니다.
          Sky Backcraft는 백엔드 진실 없이 가상 데이터를 실데이터로 위장 표시하지 않습니다.
        </p>
        {bootstrapError ? (
          <div className="p-2 rounded badge-err num">{bootstrapError}</div>
        ) : null}
        <div className="pt-1 flex items-center gap-2">
          <button
            type="button"
            onClick={() => setWorkspace('settings')}
            className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-medium hover:opacity-90"
          >
            시스템 · 저장소에서 로컬 루프백 연결 구성
          </button>
        </div>
      </div>
    </div>
  );
}

export function ErrorBanner({ message, onRetry }: { message: string; onRetry?: () => void }) {
  return (
    <div className="p-3 rounded border border-[var(--error)]/40 bg-[var(--error)]/10 text-caption flex items-start justify-between gap-3">
      <div className="flex items-start gap-2 min-w-0">
        <AlertTriangle className="w-4 h-4 text-[var(--error)] shrink-0 mt-0.5" strokeWidth={1.75} />
        <span className="text-[var(--foreground)] break-all">{message}</span>
      </div>
      {onRetry ? (
        <button
          type="button"
          onClick={onRetry}
          className="shrink-0 px-2 py-0.5 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)]"
        >
          다시 시도
        </button>
      ) : null}
    </div>
  );
}

export function EmptyState({
  title,
  description,
  action,
}: {
  title: string;
  description: string;
  action?: React.ReactNode;
}) {
  return (
    <div className="border border-[var(--border)] bg-[var(--card)] rounded-md p-6 text-center space-y-2 text-caption">
      <div className="font-semibold text-section text-[var(--foreground)]">{title}</div>
      <p className="text-[var(--muted-foreground)] max-w-md mx-auto leading-relaxed">{description}</p>
      {action ? <div className="pt-1">{action}</div> : null}
    </div>
  );
}

const FOCUSABLE_SELECTOR = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  'summary',
  '[tabindex]:not([tabindex="-1"])',
].join(',');

/** Open modals in mount order. Only the topmost one reacts to Escape and Tab. */
const modalStack: symbol[] = [];

/**
 * Where focus should return when a dialog opened from a transient control (a menu item that
 * unmounts as it is chosen) closes. The control sets this just before it hands off; the next
 * dialog to open takes it once.
 */
export const dialogReturnFocus: {
  target: HTMLElement | null;
  /** Looked up on close when the target no longer exists (the action removed its own trigger). */
  fallback: (() => HTMLElement | null) | null;
} = { target: null, fallback: null };

export function ModalShell({
  open,
  title,
  subtitle,
  onClose,
  maxWidth = 'max-w-lg',
  initialFocusRef,
  busy = false,
  children,
}: {
  open: boolean;
  title: string;
  subtitle?: string;
  onClose: () => void;
  maxWidth?: string;
  /** Element focused when the dialog opens. Defaults to the dialog panel itself. */
  initialFocusRef?: React.RefObject<HTMLElement | null>;
  /** While true the dialog cannot be dismissed (Escape, backdrop, close button). */
  busy?: boolean;
  children: React.ReactNode;
}) {
  const panelRef = React.useRef<HTMLDivElement>(null);
  const latest = React.useRef({ onClose, busy });
  latest.current = { onClose, busy };

  React.useLayoutEffect(() => {
    if (!open) return;
    const token = Symbol('modal');
    modalStack.push(token);
    const handedOff = dialogReturnFocus.target;
    const fallback = dialogReturnFocus.fallback;
    dialogReturnFocus.target = null;
    dialogReturnFocus.fallback = null;
    const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const opener = handedOff ?? active;
    (initialFocusRef?.current ?? panelRef.current)?.focus();

    // Capture phase so this runs before app-level Escape handlers that would
    // otherwise dismiss a busy dialog.
    const onKeyDown = (event: KeyboardEvent) => {
      if (modalStack[modalStack.length - 1] !== token) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopImmediatePropagation();
        if (!latest.current.busy) latest.current.onClose();
        return;
      }
      if (event.key !== 'Tab') return;
      const panel = panelRef.current;
      if (!panel) return;
      const focusable = Array.from(panel.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      const active = document.activeElement;
      const outside = !active || !panel.contains(active) || active === panel;
      if (!first || !last) {
        event.preventDefault();
        panel.focus();
      } else if (event.shiftKey && (outside || active === first)) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && (active === last || !active || !panel.contains(active))) {
        event.preventDefault();
        first.focus();
      }
    };
    window.addEventListener('keydown', onKeyDown, true);

    return () => {
      window.removeEventListener('keydown', onKeyDown, true);
      modalStack.splice(modalStack.indexOf(token), 1);
      if (opener?.isConnected) opener.focus();
      else fallback?.()?.focus();
    };
    // initialFocusRef is a ref object; focus is assigned only on the open transition.
  }, [open]);

  if (!open) return null;
  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-black/55"
      role="dialog"
      aria-modal="true"
      aria-label={title}
      onClick={(e) => {
        if (e.target === e.currentTarget && !busy) onClose();
      }}
    >
      <div
        ref={panelRef}
        tabIndex={-1}
        className={`w-full ${maxWidth} bg-[var(--card)] border border-[var(--border-strong)] rounded-md shadow-xl overflow-hidden text-caption`}
      >
        <div className="px-4 py-2.5 bg-[var(--content)] border-b border-[var(--border)] flex items-center justify-between gap-3">
          <div className="min-w-0">
            <h2 className="text-section font-semibold text-[var(--foreground)] truncate">{title}</h2>
            {subtitle ? <div className="text-caption text-[var(--muted-foreground)] truncate">{subtitle}</div> : null}
          </div>
          <button
            type="button"
            onClick={onClose}
            disabled={busy}
            aria-label="닫기"
            className="h-6 w-6 rounded border border-[var(--border)] bg-[var(--card)] flex items-center justify-center text-[var(--muted-foreground)] hover:text-[var(--foreground)] disabled:opacity-40"
          >
            <X className="w-3.5 h-3.5" strokeWidth={1.75} />
          </button>
        </div>
        <div className="p-4 max-h-[80vh] overflow-y-auto scroll-thin">{children}</div>
      </div>
    </div>
  );
}
