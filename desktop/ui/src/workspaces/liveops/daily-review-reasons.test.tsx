import { render, screen, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { expect, it, vi } from 'vitest';
import type { AutomationAccountDayBaselineStatus } from '@/lib/contracts';
import { WorkbenchProvider } from '@/state/workbench';
import { DailyReviewTab } from './DailyReviewTab';

it('lists each reason that holds new entries on its own line, not as one comma-joined sentence', () => {
  const baseline = {
    session_id: 's',
    account_identity: 'a',
    mode: 'LIVE',
    day_utc: '2026-12-19',
    admission_blocked: true,
    block_reasons: ['EXECUTION_NOT_RUNNING', 'TRADING_CONTROL_PAUSED'],
    baseline: null,
  } as AutomationAccountDayBaselineStatus;
  render(
    <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider initialBalanceMasked disableAutoBootstrap>
        <DailyReviewTab mode="LIVE" kstDate="2026-12-20" onKstDateChange={vi.fn()} baseline={baseline} debrief={null} receipt={null} />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  const block = screen.getByTestId('baseline-block-reasons');
  expect(within(block).getAllByRole('listitem')).toHaveLength(2);
  expect(block.textContent).not.toMatch(/—|, /);
});
