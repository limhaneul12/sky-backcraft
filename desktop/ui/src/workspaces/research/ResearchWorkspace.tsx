import { StrategyBacktestWorkspace } from '@/workspaces/StrategyBacktestWorkspace';

/** 연구: what AI researched. Read-only for the owner. Simulated trading has its own section, 모의투자. */
export function ResearchWorkspace() {
  return (
    <section aria-label="연구" className="flex-1 min-h-0 flex flex-col overflow-hidden">
      <StrategyBacktestWorkspace />
    </section>
  );
}
