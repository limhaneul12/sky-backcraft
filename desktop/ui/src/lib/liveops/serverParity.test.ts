import { describe, expect, it } from 'vitest';
import { deriveCauseLadder } from './causes';
import { labelOfSessionState } from './labels';

// Position management, buy refusals, and protective-stop rules now run exclusively in Rust
// (`live_status_builder/{causes,management}.rs`) and are pinned by Rust unit tests.
// This suite keeps the client-side presentation rules (state labels and cause-ladder folding).

describe('a start that never happened (BLOCKED_APPROVAL)', () => {
  it('is labelled not started, not an approval wait', () => {
    expect(labelOfSessionState('BLOCKED_APPROVAL')).toBe('시작되지 않음');
  });
});

describe('the reconciliation row of the cause ladder', () => {
  const rows = (context: Parameters<typeof deriveCauseLadder>[1]) => {
    const ladder = deriveCauseLadder(['RECONCILIATION_REQUIRED', 'SESSION_NOT_RUNNING'], context);
    return ladder ? [ladder.root, ...ladder.rest].map((cause) => cause.key) : [];
  };

  it('is dropped when no order is unresolved and the recovery reason is something else', () => {
    const keys = rows({ unresolvedOrderCount: 0, recoveryReason: 'LIVE_GRANT_INACTIVE' });
    expect(keys).not.toContain('order_reconciliation');
    expect(keys).toContain('recovery:LIVE_GRANT_INACTIVE');
  });

  it.each([
    ['an order is unresolved', { unresolvedOrderCount: 2, recoveryReason: 'LIVE_GRANT_INACTIVE' }],
    ['the reason is an order read-back', { unresolvedOrderCount: 0, recoveryReason: 'ORDER_READBACK_REQUIRED' }],
    ['the reason is a restart read-back', { unresolvedOrderCount: 0, recoveryReason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' }],
    ['the reason is an account-flow difference', { unresolvedOrderCount: 0, recoveryReason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' }],
    ['unresolved order count is absent', {}],
  ])('stays when %s', (_name, context) => {
    expect(rows(context)).toContain('order_reconciliation');
  });
});
