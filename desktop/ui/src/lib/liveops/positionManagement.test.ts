import { describe, expect, it } from 'vitest';
import type { AutomationSessionView } from '@/lib/contracts';
import {
  controlInputsFromBundle,
  copyForReason,
  derivePositionHolding,
  derivePositionManagement,
  describeRecoveryReason,
  type ManagementInputs,
  type PositionManagement,
} from './positionManagement';
import { NOW_MS, heldSession, withAccount } from './positionManagement.fixture';

function derive(session: AutomationSessionView, over: Partial<ManagementInputs> = {}) {
  return derivePositionManagement({
    session,
    nowMs: NOW_MS,
    liveSendEnabled: true,
    orderAdmissionBlocked: false,
    ...over,
  });
}

const codes = (m: PositionManagement) => m.reasons.map((reason) => reason.code);

describe('derivePositionManagement', () => {
  it('is managed when holding, RUNNING, switch on, admission open, fresh and protected', () => {
    const result = derive(heldSession());
    expect(result.status).toBe('managed');
    expect(result.reasons).toEqual([]);
    expect(result.position).toBe('held');
    expect(result.stopLoss).toBe('armed');
    expect(result.lastFinalizedAgeSeconds).toBe(60);
  });

  it.each([
    ['NEEDS_RECONCILIATION', 'SESSION_RECOVERY'],
    ['PAUSED', 'SESSION_PAUSED'],
    ['STOPPED', 'SESSION_STOPPED'],
    ['BLOCKED_APPROVAL', 'SESSION_BLOCKED_APPROVAL'],
    ['FAULTED', 'SESSION_FAULTED'],
  ] as const)('is unmanaged when holding in state %s', (state, code) => {
    const result = derive(heldSession({ state }));
    expect(result.status).toBe('unmanaged');
    expect(codes(result)).toContain(code);
  });

  it('is unmanaged for a state string it does not know, and shows the raw value', () => {
    const result = derive(heldSession({ state: 'QUARANTINED' as never }));
    expect(result.status).toBe('unmanaged');
    expect(result.reasons[0]).toMatchObject({ code: 'SESSION_STATE_UNRECOGNISED', detail: 'QUARANTINED' });
  });

  it('is unmanaged when RUNNING but carrying a recovery reason', () => {
    const result = derive(heldSession({ recovery_reason: 'ORDER_READBACK_REQUIRED' }));
    expect(result.status).toBe('unmanaged');
    expect(codes(result)).toEqual(['SESSION_RECOVERY']);
    expect(result.recoveryReason).toBe('ORDER_READBACK_REQUIRED');
  });

  it('keeps the raw recovery reason for the operator', () => {
    const result = derive(
      heldSession({ state: 'NEEDS_RECONCILIATION', recovery_reason: 'MISSING_FINALIZED_CANDLE_GAP' }),
    );
    expect(result.recoveryReason).toBe('MISSING_FINALIZED_CANDLE_GAP');
  });

  it('is unmanaged when the shared send switch is off', () => {
    const result = derive(heldSession(), { liveSendEnabled: false });
    expect(result.status).toBe('unmanaged');
    expect(codes(result)).toEqual(['SEND_SWITCH_OFF']);
  });

  it('is not managed when the switch or admission state has no read: unknown is a risk, not a pass', () => {
    const noSwitch = derive(heldSession(), { liveSendEnabled: null });
    expect(noSwitch.status).toBe('at-risk');
    expect(codes(noSwitch)).toEqual(['SEND_SWITCH_UNKNOWN']);
    const noAdmission = derive(heldSession(), { orderAdmissionBlocked: null });
    expect(noAdmission.status).toBe('at-risk');
    expect(codes(noAdmission)).toEqual(['ADMISSION_UNKNOWN']);
    const neither = derive(heldSession(), { liveSendEnabled: null, orderAdmissionBlocked: null });
    expect(codes(neither)).toEqual(['SEND_SWITCH_UNKNOWN', 'ADMISSION_UNKNOWN']);
  });

  it('keeps off and paused as unmanaged, which is stronger than unknown', () => {
    expect(derive(heldSession(), { liveSendEnabled: false }).status).toBe('unmanaged');
    expect(derive(heldSession(), { orderAdmissionBlocked: true }).status).toBe('unmanaged');
  });

  it('says nothing about the switch for a flat position, and names only the policy when it is off', () => {
    const flat = derive(heldSession({}, { baseTotal: '0' }), { liveSendEnabled: null });
    expect(flat.status).toBe('flat');
    expect(codes(flat)).toEqual([]);
    const policyOff = derive(withAccount(heldSession(), { admissionBlockReasons: ['LIVE_TRADING_DISABLED'] }), {
      liveSendEnabled: null,
      orderAdmissionBlocked: null,
    });
    expect(codes(policyOff)).toEqual(['LIVE_POLICY_OFF']);
  });

  it('is unmanaged when account-wide order admission is paused', () => {
    const result = derive(heldSession(), { orderAdmissionBlocked: true });
    expect(result.status).toBe('unmanaged');
    expect(codes(result)).toEqual(['ADMISSION_PAUSED']);
  });

  it('reads the same refusals from the backend admission codes', () => {
    const session = withAccount(heldSession(), {
      admissionBlockReasons: ['ORDER_ADMISSION_BLOCKED', 'LIVE_TRADING_DISABLED', 'EMERGENCY_STOP_LATCHED', 'LIVE_GRANT_INACTIVE'],
    });
    const result = derive(session);
    expect(result.status).toBe('unmanaged');
    expect(codes(result)).toEqual(
      expect.arrayContaining(['ADMISSION_PAUSED', 'LIVE_POLICY_OFF', 'EMERGENCY_LATCHED', 'LIVE_GRANT_INACTIVE']),
    );
  });

  it('is unmanaged when the emergency stop is latched, from either source', () => {
    expect(codes(derive(heldSession(), { emergencyLatched: true }))).toContain('EMERGENCY_LATCHED');
    const fromRisk = heldSession({}, { riskOverrides: { emergency_latched: true } });
    expect(codes(derive(fromRisk))).toContain('EMERGENCY_LATCHED');
  });

  it('is unmanaged when the live grant is inactive', () => {
    const result = derive(heldSession({}, { riskOverrides: { live_grant_active: false } }));
    expect(result.status).toBe('unmanaged');
    expect(codes(result)).toEqual(['LIVE_GRANT_INACTIVE']);
  });

  it('lists every blocking reason, most severe first', () => {
    const result = derive(heldSession({ state: 'PAUSED' }), {
      liveSendEnabled: false,
      orderAdmissionBlocked: true,
    });
    expect(codes(result)).toEqual(['SESSION_PAUSED', 'SEND_SWITCH_OFF', 'ADMISSION_PAUSED']);
  });

  it('does not apply the send switch or admission pause to a MOCK session', () => {
    const result = derive(heldSession({ mode: 'MOCK' }), {
      liveSendEnabled: false,
      orderAdmissionBlocked: true,
    });
    expect(result.status).toBe('managed');
  });

  describe('freshness the backend applies to every exit', () => {
    it('is at-risk, not managed, for a DELAYED balance while held', () => {
      const result = derive(withAccount(heldSession(), { balanceFreshness: 'DELAYED' }));
      expect(result.status).toBe('at-risk');
      expect(result.reasons).toEqual([{ code: 'BALANCE_NOT_FRESH', severity: 'at-risk', detail: 'DELAYED' }]);
    });

    it('is unmanaged for a STALE balance while held', () => {
      const result = derive(withAccount(heldSession(), { balanceFreshness: 'STALE' }));
      expect(result.status).toBe('unmanaged');
      expect(result.reasons[0]).toMatchObject({ code: 'BALANCE_NOT_FRESH', detail: 'STALE' });
    });

    it('is unmanaged for an unavailable or unrecognised balance level', () => {
      expect(derive(withAccount(heldSession(), { balanceFreshness: 'UNAVAILABLE' })).status).toBe('unmanaged');
      expect(derive(withAccount(heldSession(), { balanceFreshness: 'WARM' })).status).toBe('unmanaged');
    });

    it('is not managed when the feed freshness is not FRESH', () => {
      expect(derive(withAccount(heldSession(), { feedFreshness: 'DELAYED' })).status).toBe('at-risk');
      const stale = derive(withAccount(heldSession(), { feedFreshness: 'STALE' }));
      expect(stale.status).toBe('unmanaged');
      expect(codes(stale)).toEqual(['FEED_NOT_FRESH']);
    });

    it('reads freshness from the admission code even when the typed field says FRESH', () => {
      const session = withAccount(heldSession(), {
        admissionBlockReasons: ['BALANCE_SNAPSHOT_NOT_FRESH:Stale'],
      });
      const result = derive(session);
      expect(result.status).toBe('unmanaged');
      expect(result.reasons[0]).toMatchObject({ code: 'BALANCE_NOT_FRESH', detail: 'STALE' });
    });
  });

  it('is unmanaged when another order on the account is unresolved', () => {
    const session = withAccount(heldSession(), {
      admissionBlockReasons: ['UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED'],
    });
    const result = derive(session);
    expect(result.status).toBe('unmanaged');
    expect(codes(result)).toEqual(['UNRESOLVED_ORDER']);
  });

  describe('order limits (exits are counted too)', () => {
    it('is unmanaged when the open-order limit is reached', () => {
      const result = derive(withAccount(heldSession(), { openOrderCount: 2 }));
      expect(result.status).toBe('unmanaged');
      expect(codes(result)).toEqual(['OPEN_ORDER_LIMIT']);
    });

    it('is at-risk when the per-interval limit is reached: the next bar re-evaluates', () => {
      const result = derive(withAccount(heldSession(), { ordersInInterval: 1 }));
      expect(result.status).toBe('at-risk');
      expect(codes(result)).toEqual(['INTERVAL_ORDER_LIMIT']);
    });

    it('is at-risk when the per-interval count is unknown', () => {
      const result = derive(withAccount(heldSession(), { ordersInInterval: null }));
      expect(result.status).toBe('at-risk');
      expect(result.reasons[0]).toMatchObject({ code: 'INTERVAL_ORDER_LIMIT', detail: 'unknown' });
    });

    it('reads the order-limit admission codes too', () => {
      const session = withAccount(heldSession(), {
        admissionBlockReasons: ['OPEN_ORDER_LIMIT_REACHED', 'INTERVAL_ORDER_LIMIT_REACHED'],
      });
      expect(codes(derive(session))).toEqual(['OPEN_ORDER_LIMIT', 'INTERVAL_ORDER_LIMIT']);
    });
  });

  it('never reads an admission code it does not know as calm', () => {
    const session = withAccount(heldSession(), { admissionBlockReasons: ['SOME_FUTURE_BLOCK'] });
    const result = derive(session);
    expect(result.status).toBe('unmanaged');
    expect(result.reasons[0]).toMatchObject({ code: 'ADMISSION_UNRECOGNISED', detail: 'SOME_FUTURE_BLOCK' });
  });

  describe('loss limit', () => {
    it('keeps the position managed and notes entries are refused, only while the balance is fresh', () => {
      const session = withAccount(heldSession(), {
        lossBlock: ['DAILY_LOSS_LIMIT_REACHED'],
        admissionBlockReasons: ['DAILY_LOSS_LIMIT_REACHED'],
      });
      const result = derive(session);
      expect(result.status).toBe('managed');
      expect(result.notes.map((note) => note.code)).toContain('ENTRIES_BLOCKED_BY_LOSS_LIMIT');
    });

    it('loses the exit waiver once the balance is not fresh', () => {
      const session = withAccount(heldSession(), {
        lossBlock: ['DAILY_LOSS_LIMIT_REACHED'],
        balanceFreshness: 'DELAYED',
      });
      const result = derive(session);
      expect(result.status).toBe('unmanaged');
      expect(codes(result)).toEqual(expect.arrayContaining(['EXIT_ORDERS_BLOCKED', 'BALANCE_NOT_FRESH']));
      expect(result.notes.map((note) => note.code)).not.toContain('ENTRIES_BLOCKED_BY_LOSS_LIMIT');
    });

    it('is unmanaged when any non-loss reason blocks exits too', () => {
      const session = withAccount(heldSession(), {
        lossBlock: ['DAILY_LOSS_LIMIT_REACHED', 'LIVE_ACCOUNT_FLOW_UNRECONCILED'],
      });
      const result = derive(session);
      expect(result.status).toBe('unmanaged');
      expect(result.reasons[0]).toMatchObject({ code: 'EXIT_ORDERS_BLOCKED', detail: 'LIVE_ACCOUNT_FLOW_UNRECONCILED' });
    });

    it('treats a block with no stated reason as blocking exits', () => {
      expect(codes(derive(withAccount(heldSession(), { lossBlock: [] })))).toEqual(['EXIT_ORDERS_BLOCKED']);
    });
  });

  describe('candle', () => {
    it('is at-risk when RUNNING but the last finalized candle is older than max_feed_age_seconds', () => {
      const result = derive(heldSession({ last_finalized_candle_at: '2026-12-07T23:58:59Z' }));
      expect(result.status).toBe('at-risk');
      expect(codes(result)).toEqual(['CANDLE_STALE']);
      expect(result.lastFinalizedAgeSeconds).toBe(121);
      expect(result.maxFeedAgeSource).toBe('session');
    });

    it('keeps the boundary: exactly the tolerance is still managed', () => {
      const edge = heldSession({ last_finalized_candle_at: '2026-12-07T23:59:00Z' });
      expect(derive(edge).lastFinalizedAgeSeconds).toBe(120);
      expect(derive(edge).status).toBe('managed');
    });

    it('falls back to two decision intervals when the view carries no usable max_feed_age_seconds', () => {
      const base = heldSession({ last_finalized_candle_at: '2026-12-07T23:57:59Z' });
      const noField = { ...base, risk: { ...base.risk, max_feed_age_seconds: undefined } } as unknown as AutomationSessionView;
      const result = derive(noField);
      expect(result.maxFeedAgeSource).toBe('fallback');
      expect(result.maxFeedAgeSeconds).toBe(120);
      expect(result.status).toBe('at-risk');
    });

    it('is at-risk when RUNNING with no finalized candle recorded', () => {
      const result = derive(heldSession({ last_finalized_candle_at: null }));
      expect(codes(result)).toEqual(['NO_FINALIZED_CANDLE']);
      expect(result.lastFinalizedAgeSeconds).toBeNull();
    });

    it('notes a future-dated candle as clock skew instead of silently clamping', () => {
      const result = derive(heldSession({ last_finalized_candle_at: '2026-12-08T00:05:00Z' }));
      expect(result.notes.map((note) => note.code)).toContain('CLOCK_SKEW_CANDLE_IN_FUTURE');
      expect(result.notes.find((note) => note.code === 'CLOCK_SKEW_CANDLE_IN_FUTURE')?.detail).toBe('240');
    });

    it('does not note skew inside the small tolerance', () => {
      const result = derive(heldSession({ last_finalized_candle_at: '2026-12-08T00:01:03Z' }));
      expect(result.notes.map((note) => note.code)).not.toContain('CLOCK_SKEW_CANDLE_IN_FUTURE');
    });

    it('does not call a stale candle on a session that is not RUNNING; it is already unmanaged', () => {
      const result = derive(heldSession({ state: 'PAUSED', last_finalized_candle_at: '2026-12-07T00:00:00Z' }));
      expect(codes(result)).toEqual(['SESSION_PAUSED']);
    });
  });

  it('is at-risk when the screen snapshot is stale', () => {
    const result = derive(heldSession(), { viewStale: true });
    expect(result.status).toBe('at-risk');
    expect(codes(result)).toEqual(['VIEW_STALE']);
  });

  describe('stop-loss visibility', () => {
    it('reports no hard stop as a legitimate configuration, still managed', () => {
      const session = heldSession({
        protection: {
          average_fill_price: '100000000',
          strategy_reference_price: '100000000',
          stop_loss_trigger_price: null,
          estimated_liquidation_price: null,
          protection_active: false,
        },
      });
      session.risk.hard_stop_loss_bps = null;
      const result = derive(session);
      expect(result.status).toBe('managed');
      expect(result.stopLoss).toBe('none');
    });

    it('treats missing protection as unknown, never as armed', () => {
      const session = heldSession();
      delete session.protection;
      const result = derive(session);
      expect(result.stopLoss).toBe('unknown');
      expect(result.status).toBe('managed');
    });

    it('is at-risk when a hard stop is configured but not armed', () => {
      const session = heldSession({
        protection: {
          average_fill_price: null,
          strategy_reference_price: null,
          stop_loss_trigger_price: null,
          estimated_liquidation_price: null,
          protection_active: false,
        },
      });
      const result = derive(session);
      expect(result.stopLoss).toBe('inactive');
      expect(result.status).toBe('at-risk');
      expect(codes(result)).toEqual(['STOP_LOSS_NOT_ARMED']);
    });
  });

  describe('flat', () => {
    it('is flat only for a FRESH zero balance on a current screen', () => {
      const result = derive(heldSession({}, { baseTotal: '0' }));
      expect(result.status).toBe('flat');
      expect(result.position).toBe('none');
      expect(result.reasons).toEqual([]);
    });

    it('is flat even with the switch off or admission paused: nothing is open to protect', () => {
      const result = derive(heldSession({}, { baseTotal: '0' }), {
        liveSendEnabled: false,
        orderAdmissionBlocked: true,
      });
      expect(result.status).toBe('flat');
    });

    it.each(['STALE', 'DELAYED', 'UNAVAILABLE'])('is at-risk, not flat, for a zero balance that is %s', (level) => {
      const result = derive(withAccount(heldSession({}, { baseTotal: '0' }), { balanceFreshness: level }));
      expect(result.status).toBe('at-risk');
      expect(result.position).toBe('unknown');
      expect(result.reasons.map((reason) => reason.code)).toContain('POSITION_UNKNOWN');
      expect(result.reasons.map((reason) => reason.code)).toContain('BALANCE_NOT_FRESH');
    });

    it('is at-risk, not flat, when the screen snapshot is stale', () => {
      const result = derive(heldSession({}, { baseTotal: '0' }), { viewStale: true });
      expect(result.status).toBe('at-risk');
      expect(codes(result)).toEqual(expect.arrayContaining(['POSITION_UNKNOWN', 'VIEW_STALE']));
    });

    it('adds a quiet recovery note on a flat session in recovery', () => {
      const result = derive(
        heldSession(
          { state: 'NEEDS_RECONCILIATION', recovery_reason: 'FIRST_POST_START_CANDLE_MISSING' },
          { baseTotal: '0' },
        ),
      );
      expect(result.status).toBe('flat');
      expect(result.notes.map((note) => note.code)).toContain('SESSION_RECOVERY');
    });
  });
});

describe('unknown position size', () => {
  it('is unknown without an account_risk projection', () => {
    const session = heldSession();
    delete session.account_risk;
    expect(derivePositionHolding(session)).toBe('unknown');
  });

  it('is unknown when the balance total is missing and exposure says nothing', () => {
    const session = heldSession({}, { baseTotal: null, riskOverrides: { asset_exposure_krw: null } });
    expect(derivePositionHolding(session)).toBe('unknown');
  });

  it('is held when the balance total is missing but exposure is positive', () => {
    expect(derivePositionHolding(heldSession({}, { baseTotal: null }))).toBe('held');
  });

  it('is at-risk, never fine, when RUNNING with an unknown position', () => {
    const session = heldSession({}, { baseTotal: null, riskOverrides: { asset_exposure_krw: null } });
    const result = derive(session);
    expect(result.status).toBe('at-risk');
    expect(codes(result)).toEqual(['POSITION_UNKNOWN']);
  });

  it('is at-risk, not unmanaged and not flat, when not RUNNING with an unknown position', () => {
    const session = heldSession(
      { state: 'NEEDS_RECONCILIATION', recovery_reason: 'ORDER_READBACK_REQUIRED' },
      { baseTotal: null, riskOverrides: { asset_exposure_krw: null } },
    );
    const result = derive(session);
    expect(result.status).toBe('at-risk');
    expect(codes(result)).toEqual(['SESSION_RECOVERY', 'POSITION_UNKNOWN']);
  });
});

describe('controlInputsFromBundle', () => {
  it('reads the send switch and admission off the control projections', () => {
    const inputs = controlInputsFromBundle(
      {
        live_order_control: { live_trading_enabled: false, order_admission_blocked: false } as never,
        trading_control: { live_trading_enabled: true, order_admission_blocked: true } as never,
        emergency_latched: false,
      },
      heldSession(),
    );
    expect(inputs).toEqual({
      liveSendEnabled: false,
      orderAdmissionBlocked: true,
      emergencyLatched: false,
      orderControlAvailable: null,
    });
  });

  it('does not read the server policy as the send switch, nor a policy-off projection as a pause', () => {
    const session = heldSession();
    session.account_risk!.capabilities.live_effects_enabled = true;
    const noSwitch = controlInputsFromBundle(
      { live_order_control: null, trading_control: null, emergency_latched: false },
      session,
    );
    expect(noSwitch.liveSendEnabled).toBeNull();
    const policyOff = controlInputsFromBundle(
      {
        live_order_control: null,
        trading_control: { state: 'DISABLED_BY_CONFIG', live_trading_enabled: false, order_admission_blocked: true } as never,
        emergency_latched: false,
      },
      session,
    );
    expect(policyOff.orderAdmissionBlocked).toBeNull();
  });

  it('reports unknown, not off, when no control projection answered', () => {
    const noCaps = heldSession();
    delete noCaps.account_risk;
    const inputs = controlInputsFromBundle(
      { live_order_control: null, trading_control: null, emergency_latched: false },
      noCaps,
    );
    expect(inputs.liveSendEnabled).toBeNull();
    expect(inputs.orderAdmissionBlocked).toBeNull();
  });
});

describe('operator copy', () => {
  function copy(session: AutomationSessionView, over: Partial<ManagementInputs> = {}) {
    const management = derive(session, over);
    return management.reasons.map((reason) => copyForReason(reason, management));
  }

  it('says a restart recovery needs trading control started or resumed, and is not a wait', () => {
    const [first] = copy(
      heldSession({
        state: 'NEEDS_RECONCILIATION',
        recovery_reason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
      }),
    );
    expect(first!.remedy.kind).toBe('operator:resume-trading-control');
    expect(first!.restore).toContain('재시작 뒤 거래 제어는 실행 중으로 남지 않습니다');
    expect(first!.restore).toContain('거래 제어가 실행 중이고');
    expect(first!.restore).toContain('"거래 제어" 블록에서 시작하거나 재개해야 합니다');
    expect(first!.restore).not.toMatch(/스스로|기다리십시오|새 세션/);
  });

  it('keeps a paused session paused after its restart reason clears', () => {
    const [first] = copy(
      heldSession({ state: 'PAUSED', recovery_reason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' }),
    );
    expect(first!.remedy.kind).toBe('operator:resume-session');
    expect(first!.restore).toContain('일시정지였던 세션은 일시정지로 남습니다');
  });

  it('says a candle-gap session cannot be resumed', () => {
    const [first] = copy(
      heldSession({ state: 'NEEDS_RECONCILIATION', recovery_reason: 'MISSING_FINALIZED_CANDLE_GAP' }),
    );
    expect(first!.restore).toContain('재개할 수 없습니다');
    expect(first!.restore).toContain('새 세션');
    expect(first!.restore).toContain('새 세션은 기존 포지션을 이어받지 않습니다');
  });

  it('does not offer resume for a paused session that has a recovery reason', () => {
    const [first] = copy(heldSession({ state: 'PAUSED', recovery_reason: 'ORDER_READBACK_REQUIRED' }));
    expect(first!.restore).toContain('재개할 수 없습니다');
    expect(first!.remedy.kind).toBe('wait-server');
  });

  it('offers resume only when the backend says can_resume', () => {
    const can = heldSession({ state: 'PAUSED' });
    can.account_risk!.capabilities.can_resume = true;
    expect(copy(can)[0]!.restore).toBe('세션은 직접 재개해야 합니다');
    const cannot = heldSession({ state: 'PAUSED' });
    expect(copy(cannot)[0]!.restore).toContain('서버가 재개할 수 있다고 알리지 않았습니다');
  });

  it('says turning the switch on alone does not resume admission or sessions', () => {
    const [first] = copy(heldSession(), { liveSendEnabled: false });
    expect(first!.restore).toContain('켜기만으로는');
  });

  it('says where the emergency stop is cleared and that no order leaves while it is set', () => {
    const [first] = copy(heldSession(), { emergencyLatched: true });
    expect(first!.remedy.kind).toBe('exchange-manual');
    expect(first!.restore).toContain('창에서 사유를 적어 해제할 수 있습니다');
    expect(first!.restore).toContain('청산·손절을 포함해 어떤 주문도 보내지 않습니다');
    expect(first!.restore).toContain('업비트에서 직접');
    expect(first!.restore).not.toMatch(/이 앱에서 해제할 수 없습니다|새 세션/);
  });

  it('names the server start-up policy, not the send switch, when execution is not permitted', () => {
    const session = withAccount(heldSession(), { admissionBlockReasons: ['LIVE_TRADING_DISABLED'] });
    const management = derive(session, { liveSendEnabled: false });
    expect(codes(management)).toEqual(['LIVE_POLICY_OFF']);
    const [first] = management.reasons.map((reason) => copyForReason(reason, management));
    expect(first!.sentence).toContain('이 서버 프로세스에서는 실주문 실행이 허용되어 있지 않습니다');
    expect(first!.restore).toContain('서버 시작 설정(--live-order-control)');
    expect(first!.restore).toContain('"Trading MCP 노출"');
    expect(first!.restore).toContain('전송 스위치로는 바뀌지 않습니다');
    expect(first!.restore).not.toMatch(/스위치를 켜십시오/);
  });

  it('reads the policy off the capabilities too, so the switch is never asked to be turned on', () => {
    const session = heldSession();
    session.account_risk!.capabilities.live_effects_enabled = false;
    expect(codes(derive(session, { liveSendEnabled: false }))).toEqual(['LIVE_POLICY_OFF']);
  });

  it('does not tell the operator to turn on a switch that the server will not allow, or to allow what it will not', () => {
    const [admission] = copy(heldSession(), { orderAdmissionBlocked: true });
    expect(admission!.restore).not.toContain('설정에서');
    expect(admission!.restore).toContain('"거래 제어" 블록에서 시작하거나 재개해야 합니다');
    expect(admission!.restore).not.toContain('그 조작이 없습니다');
    expect(admission!.restore).not.toContain('MCP');
    expect(admission!.restore).toContain('긴급 정지가 없을 때');
    const grant = heldSession({}, { riskOverrides: { live_grant_active: false } });
    const [first] = copy(grant);
    expect(first!.restore).toContain('거래 제어가 실행 중이어야 풀립니다');
    expect(first!.restore).not.toContain('로그인');
  });

  it('says a session held for approval cannot be resumed', () => {
    const [first] = copy(heldSession({ state: 'BLOCKED_APPROVAL' as never }));
    expect(first!.restore).toContain('재개할 수 없고 중지만 가능합니다');
    expect(first!.restore).not.toContain('승인 절차');
    // A new LIVE start is admitted only when trading control is running and nothing latches it.
    expect(first!.restore).toContain('거래 제어가 실행 중이고 서버가 실주문 실행을 허용하며 긴급 정지가 없을 때만');
  });
});

describe('describeRecoveryReason', () => {
  it.each([
    'MISSING_FINALIZED_CANDLE_GAP',
    'FIRST_POST_START_CANDLE_MISSING',
    'CANDLE_BACKLOG_EXCEEDS_FEED_PAGE',
    'PROVIDER_ABSENCE_PROOF_CONTRADICTED',
    'PROVIDER_ABSENCE_EVIDENCE_CORRUPT',
    'PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT',
    'PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED',
    'PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT',
    'AWAITING_PROVIDER_ABSENCE_CONFIRMATION',
    'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
    'ORDER_READBACK_REQUIRED',
    'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
    'LIVE_TRADING_DISABLED',
  ])('maps %s to a Korean sentence without the raw code', (code) => {
    const text = describeRecoveryReason(code);
    expect(text).toMatch(/[가-힣]/);
    expect(text).not.toContain(code);
  });

  it('maps a code that carries a detail suffix by its head', () => {
    expect(describeRecoveryReason('MISSING_FINALIZED_CANDLE_GAP:2026-12-08T00:00Z')).toBe(
      describeRecoveryReason('MISSING_FINALIZED_CANDLE_GAP'),
    );
  });

  it('shows an unknown code raw instead of hiding it', () => {
    expect(describeRecoveryReason('SOMETHING_NEW')).toContain('SOMETHING_NEW');
  });
});

