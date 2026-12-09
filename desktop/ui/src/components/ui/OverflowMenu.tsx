import { useEffect, useId, useRef, useState } from 'react';
import { dialogReturnFocus } from './Primitives';

export interface OverflowMenuItem {
  label: string;
  onSelect: () => void;
  /** An action that destroys data: drawn in the error text colour, never the first item. */
  danger?: boolean;
  disabled?: boolean;
}

/**
 * A "⋯" menu for the actions that should not sit beside routine buttons. Items open their own
 * confirmation; this component only chooses. Arrow keys move, Escape closes and returns focus
 * to the trigger, a click outside closes.
 */
export function OverflowMenu({
  label,
  items,
  align = 'right',
  placement = 'down',
  className = '',
  returnFocusFallback,
}: {
  /** Where focus goes after a dialog from this menu closes if the trigger itself is gone. */
  returnFocusFallback?: () => HTMLElement | null;
  /** Accessible name of the trigger: "세션 관리". */
  label: string;
  items: readonly OverflowMenuItem[];
  align?: 'left' | 'right';
  placement?: 'up' | 'down';
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuId = useId();

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: MouseEvent) => {
      const target = event.target as Node;
      if (!menuRef.current?.contains(target) && !triggerRef.current?.contains(target)) setOpen(false);
    };
    document.addEventListener('mousedown', onPointerDown);
    menuRef.current?.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus();
    return () => document.removeEventListener('mousedown', onPointerDown);
  }, [open]);

  const close = (restoreFocus: boolean) => {
    setOpen(false);
    if (restoreFocus) triggerRef.current?.focus();
  };

  const onMenuKeyDown = (event: React.KeyboardEvent) => {
    if (event.key === 'Escape') {
      event.preventDefault();
      close(true);
      return;
    }
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    event.preventDefault();
    const buttons = Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? []);
    const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === 'ArrowDown' ? index + 1 : index - 1;
    buttons[(next + buttons.length) % buttons.length]?.focus();
  };

  return (
    <div className={`relative inline-block ${className}`}>
      <button
        ref={triggerRef}
        type="button"
        aria-label={label}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        onClick={() => setOpen((value) => !value)}
        className="h-7 w-7 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] text-body leading-none"
      >
        <span aria-hidden="true">⋯</span>
      </button>
      {open ? (
        <div
          ref={menuRef}
          id={menuId}
          role="menu"
          aria-label={label}
          onKeyDown={onMenuKeyDown}
          className={`absolute z-30 min-w-52 rounded-md border border-[var(--border-strong)] bg-[var(--card)] py-1 shadow-[var(--shadow-modal)] ${
            align === 'right' ? 'right-0' : 'left-0'
          } ${placement === 'up' ? 'bottom-full mb-1' : 'top-full mt-1'}`}
        >
          {items.map((item) => (
            <button
              key={item.label}
              type="button"
              role="menuitem"
              disabled={item.disabled}
              onClick={() => {
                close(false);
                // The menu unmounts as an item is chosen; a dialog it opens returns focus here.
                const trigger = triggerRef.current;
                dialogReturnFocus.target = trigger;
                dialogReturnFocus.fallback = returnFocusFallback ?? null;
                item.onSelect();
                // Not claimed by a dialog in this commit: do not leak it to an unrelated one.
                setTimeout(() => {
                  if (dialogReturnFocus.target === trigger) {
                    dialogReturnFocus.target = null;
                    dialogReturnFocus.fallback = null;
                  }
                }, 0);
              }}
              className={`block w-full px-3 py-1.5 text-left text-body hover:bg-[var(--elevated)] focus-visible:bg-[var(--elevated)] disabled:opacity-40 ${
                item.danger ? 'text-[var(--error-text)]' : ''
              }`}
            >
              {item.label}
            </button>
          ))}
        </div>
      ) : null}
    </div>
  );
}
