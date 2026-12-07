import type React from 'react';
import { useRef } from 'react';

export interface TabItem<Id extends string = string> {
  id: Id;
  label: React.ReactNode;
  disabled?: boolean;
}

export function tabElementId(idPrefix: string, id: string): string {
  return `${idPrefix}-tab-${id}`;
}

export function tabPanelId(idPrefix: string, id: string): string {
  return `${idPrefix}-panel-${id}`;
}

/**
 * APG tabs with a roving tabindex. `auto` activates on arrow movement; `manual`
 * only moves focus and leaves activation to Enter/Space (native button click),
 * for panels whose activation has a cost.
 */
export function Tabs<Id extends string = string>({
  tabs,
  activeId,
  onChange,
  idPrefix,
  ariaLabel,
  activation = 'auto',
  className = '',
}: {
  tabs: ReadonlyArray<TabItem<Id>>;
  activeId: Id;
  onChange: (id: Id) => void;
  idPrefix: string;
  ariaLabel: string;
  activation?: 'auto' | 'manual';
  className?: string;
}) {
  const buttons = useRef(new Map<Id, HTMLButtonElement>());

  const enabled = tabs.filter((tab) => !tab.disabled);
  const focusableId = (enabled.find((tab) => tab.id === activeId) ?? enabled[0])?.id;

  const handleKeyDown = (event: React.KeyboardEvent, id: Id) => {
    const index = enabled.findIndex((tab) => tab.id === id);
    const last = enabled.length - 1;
    const nextIndex =
      event.key === 'ArrowRight'
        ? index === last
          ? 0
          : index + 1
        : event.key === 'ArrowLeft'
          ? index === 0
            ? last
            : index - 1
          : event.key === 'Home'
            ? 0
            : event.key === 'End'
              ? last
              : null;
    if (nextIndex === null) return;
    const next = enabled[nextIndex];
    if (!next) return;
    event.preventDefault();
    buttons.current.get(next.id)?.focus();
    if (activation === 'auto') onChange(next.id);
  };

  return (
    <div role="tablist" aria-label={ariaLabel} className={`flex items-stretch ${className}`}>
      {tabs.map((item) => {
        const selected = item.id === activeId;
        return (
          <button
            key={item.id}
            ref={(node) => {
              if (node) buttons.current.set(item.id, node);
              else buttons.current.delete(item.id);
            }}
            type="button"
            role="tab"
            id={tabElementId(idPrefix, item.id)}
            aria-selected={selected}
            aria-controls={selected ? tabPanelId(idPrefix, item.id) : undefined}
            tabIndex={item.id === focusableId ? 0 : -1}
            disabled={item.disabled}
            data-active={selected}
            onClick={() => onChange(item.id)}
            onKeyDown={(event) => handleKeyDown(event, item.id)}
            className="tab-btn px-3 border-b-2 border-transparent text-[13px] whitespace-nowrap text-[var(--muted-foreground)] hover:text-[var(--foreground)] disabled:opacity-40"
          >
            {item.label}
          </button>
        );
      })}
    </div>
  );
}

export function TabPanel({
  idPrefix,
  id,
  className,
  children,
}: {
  idPrefix: string;
  id: string;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <div
      role="tabpanel"
      id={tabPanelId(idPrefix, id)}
      aria-labelledby={tabElementId(idPrefix, id)}
      tabIndex={0}
      className={className}
    >
      {children}
    </div>
  );
}
