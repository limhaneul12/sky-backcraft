import type React from 'react';
import { TabPanel, Tabs } from '@/components/ui/Tabs';

export type BlotterTabId = 'decisions' | 'orders' | 'review' | 'account';

export const BLOTTER_TABS: ReadonlyArray<{ id: BlotterTabId; label: string }> = [
  { id: 'decisions', label: '판단' },
  { id: 'orders', label: '세션 주문' },
  { id: 'review', label: '일일 복기' },
  { id: 'account', label: '실계좌 조회·대조' },
];

export const BLOTTER_TABLE = 'w-full border-collapse text-left text-body';
export const BLOTTER_HEAD = 'sticky top-0 bg-[var(--content)] text-caption text-[var(--meta)] whitespace-nowrap';
export const BLOTTER_ROW = 'h-8 border-b border-[var(--border)]';

export function BlotterEmpty({ children }: { children: React.ReactNode }) {
  return <p className="px-3 py-2 text-body text-[var(--muted-foreground)]">{children}</p>;
}

const ID_PREFIX = 'liveops-blotter';

/** Manual activation: arrows only move focus, so traversing tabs never starts a read. */
export function BlotterTabs({
  activeTab,
  onTabChange,
  children,
}: {
  activeTab: BlotterTabId;
  onTabChange: (tab: BlotterTabId) => void;
  /** Content of the active tab only. */
  children: React.ReactNode;
}) {
  return (
    <section aria-label="블로터" className="flex-1 min-h-0 flex flex-col">
      <Tabs
        tabs={BLOTTER_TABS}
        activeId={activeTab}
        onChange={onTabChange}
        idPrefix={ID_PREFIX}
        ariaLabel="블로터 보기"
        activation="manual"
        className="h-[34px] shrink-0 px-1 border-b border-[var(--border)] bg-[var(--card)]"
      />
      <TabPanel idPrefix={ID_PREFIX} id={activeTab} className="flex-1 min-h-0 overflow-auto scroll-thin">
        {children}
      </TabPanel>
    </section>
  );
}
