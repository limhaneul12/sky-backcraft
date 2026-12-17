import { describe, expect, it } from 'vitest';
import type { AutomationSessionView } from '@/lib/contracts';
import { buyRefusals, deriveCauseLadder } from './causes';
import { knownBlockCodeLabel, labelOfSessionState } from './labels';
import { copyForReason, derivePositionManagement } from './positionManagement';
import { NOW_MS, heldSession, withAccount } from './positionManagement.fixture';

// The Rust twin is `live_status_builder/{causes,management}.rs`; each case pins one server rule
// that the TS port (still the live path for the cause ladder and the position banner) must keep.

const derive = (session: AutomationSessionView) =>
  derivePositionManagement({ session, nowMs: NOW_MS, liveSendEnabled: true, orderAdmissionBlocked: false });

describe('a start that never happened (BLOCKED_APPROVAL)', () => {
  it('is not called an approval wait, and the sentence names no approval', () => {
    expect(labelOfSessionState('BLOCKED_APPROVAL')).toBe('시작되지 않음');
    const m = derive(heldSession({ state: 'BLOCKED_APPROVAL', recovery_reason: 'LIVE_GRANT_INACTIVE' }));
    const reason = m.reasons.find((r) => r.code === 'SESSION_BLOCKED_APPROVAL');
    expect(reason).toBeDefined();
    const copy = copyForReason(reason!, m);
    expect(copy.sentence).toContain('세션이 시작되지 않았습니다');
    expect(copy.sentence).toContain('거래 제어가 실행 중이 아니어서 시작되지 않았습니다');
    expect(`${copy.sentence}${copy.restore}`).not.toContain('승인 대기');
    expect(copy.restore).toContain('새 세션을 시작하십시오');
    // The recovery reason is folded into that sentence instead of a second "recovery" row.
    expect(m.reasons.map((r) => r.code)).not.toContain('SESSION_RECOVERY');
  });
});

describe('entry-only block codes', () => {
  it.each([
    'STRATEGY_LOSS_LIMIT_REACHED',
    'CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK',
    'CAPITAL_ALLOCATION_REQUIRED',
    'LIVE_ENTRY_EXIT_GUARANTEE_MISSING',
  ])(
    '%s does not make a held position unmanaged: exits and the hard stop stay admitted',
    (code) => {
      const m = derive(withAccount(heldSession(), { admissionBlockReasons: [code] }));
      expect(m.status).toBe('managed');
      expect(m.reasons).toEqual([]);
    },
  );

  it('are named in Korean on the cause ladder', () => {
    expect(knownBlockCodeLabel('STRATEGY_LOSS_LIMIT_REACHED')).toBe('전략 손실 한도 도달');
    expect(knownBlockCodeLabel('CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK')).toBe('자본 배정 무효');
    expect(deriveCauseLadder(['STRATEGY_LOSS_LIMIT_REACHED'])?.root).toMatchObject({
      label: '전략 손실 한도 도달',
      known: true,
    });
    expect(knownBlockCodeLabel('CAPITAL_ALLOCATION_REQUIRED')).toBe('자본 배정 없음');
    expect(knownBlockCodeLabel('LIVE_ENTRY_EXIT_GUARANTEE_MISSING')).toBe('청산 보장 설정 없음');
    expect(deriveCauseLadder(['CAPITAL_ALLOCATION_REQUIRED'])?.root.action).toBe(
      '배정된 자본이 없어 새로 사지 않습니다 · 청산과 강제 손절은 계속 승인됩니다',
    );
    expect(deriveCauseLadder(['LIVE_ENTRY_EXIT_GUARANTEE_MISSING'])?.root.action).toContain(
      '강제 손절이나 진입 호가 조건이 설정되지 않아 새로 사지 않습니다',
    );
  });

  it('names the general reconciliation category apart from an unresolved order', () => {
    expect(knownBlockCodeLabel('RECONCILIATION_REQUIRED')).toBe('주문·계좌 대조 필요');
    expect(knownBlockCodeLabel('UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED')).toBe('미확정 주문 대조 필요');
  });
});

describe('buy refusals the readiness gate does not carry (server: buy_refusals)', () => {
  const guarded = () => {
    const session = heldSession();
    Object.assign(session.risk, {
      hard_stop_loss_bps: 300,
      max_orderbook_age_seconds: 5,
      max_spread_bps: 30,
      max_estimated_slippage_bps: 30,
    });
    return session;
  };

  it('reads a LIVE session with no allocation record and a full guard as unallocated only', () => {
    expect(buyRefusals(guarded())).toEqual(['CAPITAL_ALLOCATION_REQUIRED']);
  });

  it('adds the exit guarantee when a guard field is missing, and never reads a MOCK session', () => {
    const open = guarded();
    open.risk.max_spread_bps = null;
    expect(buyRefusals(open)).toEqual(['LIVE_ENTRY_EXIT_GUARANTEE_MISSING', 'CAPITAL_ALLOCATION_REQUIRED']);
    expect(buyRefusals({ ...open, mode: 'MOCK' } as never)).toEqual([]);
  });

  it('is empty once an allocation is bound', () => {
    const bound = guarded();
    bound.account_risk!.capital_allocation = { allocation_id: 'a' };
    expect(buyRefusals(bound)).toEqual([]);
  });
});

describe('protective stop (server: protective_stop_active)', () => {
  it.each([
    ['PAUSED with no reason', { state: 'PAUSED' }, true],
    ['PAUSED under the account-flow fence', { state: 'PAUSED', recovery_reason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' }, true],
    ['NEEDS_RECONCILIATION under the fence', { state: 'NEEDS_RECONCILIATION', recovery_reason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' }, true],
    ['NEEDS_RECONCILIATION with no reason', { state: 'NEEDS_RECONCILIATION' }, false],
    ['an order read-back', { state: 'NEEDS_RECONCILIATION', recovery_reason: 'ORDER_READBACK_REQUIRED' }, false],
    ['a restart read-back', { state: 'PAUSED', recovery_reason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' }, false],
    ['STOPPED', { state: 'STOPPED' }, false],
    ['BLOCKED_APPROVAL', { state: 'BLOCKED_APPROVAL' }, false],
  ])('%s', (_name, over, runs) => {
    expect(derive(heldSession(over as never)).protectiveStop).toBe(runs);
  });

  it('keeps running through a stale current mark and pending marks (the stop waives them)', () => {
    for (const code of ['LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH', 'LIVE_ACTIVATION_REFERENCE_MARKS_PENDING']) {
      const session = withAccount(heldSession({ state: 'PAUSED' }), { lossBlock: [code] });
      expect(derive(session).protectiveStop, code).toBe(true);
    }
  });

  it('turns off for a loss block outside the waived set', () => {
    const session = withAccount(heldSession({ state: 'PAUSED' }), { lossBlock: ['SOMETHING_NEW_LOSS_BLOCK'] });
    expect(derive(session).protectiveStop).toBe(false);
  });

  it('does not run when the account shows fewer coins than the session holds', () => {
    const session = withAccount(heldSession({ state: 'PAUSED' }), {});
    session.account_risk!.external_account_flow = {
      unexplained: { asset_deltas: [{ currency: session.market.split('-')[1], delta: '-0.5' }], blocked_reasons: [] },
    } as never;
    expect(derive(session).protectiveStop).toBe(false);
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
    ['the reason is the account-flow fence', { unresolvedOrderCount: 0, recoveryReason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' }],
    ['the count was not read', { unresolvedOrderCount: null, recoveryReason: 'LIVE_GRANT_INACTIVE' }],
    ['no session context is given', {}],
  ])('is kept when %s', (_name, context) => {
    expect(rows(context)).toContain('order_reconciliation');
  });
});

describe('a held position whose session is stopped or faulted', () => {
  it.each([
    ['STOPPED', '중지된 세션이라 손절이 없습니다'],
    ['FAULTED', '장애가 난 세션이라 손절이 없습니다'],
  ])('%s says there is no stop and that a new session does not take the position over', (state, plain) => {
    const m = derive(heldSession({ state } as never));
    const reason = m.reasons.find((r) => r.code === `SESSION_${state}`)!;
    const copy = copyForReason(reason, m);
    expect(copy.sentence).toContain(plain);
    expect(copy.restore).toContain('새 세션은 기존 포지션을 이어받지 않습니다');
    expect(copy.restore).not.toContain('이어받습니다');
  });
});
