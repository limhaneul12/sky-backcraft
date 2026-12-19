import { useState } from 'react';
import { useWorkbench } from '@/state/workbench';
import { Tabs, TabPanel, type TabItem } from '@/components/ui/Tabs';
import { StrategyBacktestWorkspace } from '@/workspaces/StrategyBacktestWorkspace';
import { PaperArenaWorkspace } from '@/workspaces/PaperArenaWorkspace';

type ResearchTab = 'strategy' | 'paper';

const TABS: ReadonlyArray<TabItem<ResearchTab>> = [
  { id: 'strategy', label: '전략 · 백테스트' },
  { id: 'paper', label: '모의투자' },
];

/** 연구: what AI researched and what simulated trading did. Read-only for the owner. */
export function ResearchWorkspace() {
  // A session handed over from 홈 is a paper session, so the paper tab opens first.
  const { focusedSessionId } = useWorkbench();
  const [tab, setTab] = useState<ResearchTab>(focusedSessionId ? 'paper' : 'strategy');
  return (
    <section aria-label="연구" className="flex-1 min-h-0 flex flex-col overflow-hidden">
      <div className="shrink-0 px-4 pt-2 border-b border-[var(--border)] bg-[var(--sidebar)]">
        <Tabs tabs={TABS} activeId={tab} onChange={setTab} idPrefix="research" ariaLabel="연구 구역" />
      </div>
      <TabPanel idPrefix="research" id={tab} className="flex-1 min-h-0 flex flex-col overflow-hidden">
        {tab === 'strategy' ? <StrategyBacktestWorkspace /> : <PaperArenaWorkspace />}
      </TabPanel>
    </section>
  );
}
