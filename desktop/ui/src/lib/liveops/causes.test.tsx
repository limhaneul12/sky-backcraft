import { fireEvent, render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { GateModelDto } from '@/lib/contracts';
import { ReadinessGate } from '@/workspaces/liveops/ReadinessGate';
import type { AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import { causeRemedyOf, deriveCauseLadder, describeAccountFlowFacts } from './causes';
import { renderRemedy } from './remedy';
import { adaptGateModel } from './readiness';

const FLOW_TEXT = '계좌 잔고가 장부와 다릅니다';
const FLOW_ACTION = renderRemedy(causeRemedyOf('LIVE_ACCOUNT_FLOW_UNRECONCILED')) ?? '';

describe('deriveCauseLadder', () => {
  it('ranks emergency stop, send switch and control, then account flow, readback, reconciliation, feed, limits, session state', () => {
    const ladder = deriveCauseLadder([
      'SESSION_NOT_RUNNING',
      'LOSS_LIMIT_REACHED',
      'FINALIZED_FEED_NOT_FRESH:90s',
      'RECONCILIATION_REQUIRED',
      'RECOVERY:PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
      'LIVE_ACCOUNT_FLOW_UNRECONCILED',
      'TRADING_CONTROL_PAUSED',
      'LIVE_TRADING_DISABLED',
      'EMERGENCY_STOP_LATCHED',
    ]);
    expect([ladder?.root, ...(ladder?.rest ?? [])].map((cause) => cause?.key)).toEqual([
      'emergency',
      'paused',
      'live_policy_off',
      'account_flow',
      'recovery:readback:PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
      'order_reconciliation',
      'data',
      'LOSS_LIMIT_REACHED',
      'not_running',
    ]);
  });

  it('puts the deposit fence first when nothing outranks it, and folds its two codes into one row', () => {
    const ladder = deriveCauseLadder([
      'SESSION_NOT_RUNNING',
      'RECOVERY:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
      'LIVE_ACCOUNT_FLOW_UNRECONCILED',
    ]);
    expect(ladder?.root.label).toBe(FLOW_TEXT);
    expect(ladder?.root.action).toBe(FLOW_ACTION);
    expect(ladder?.root.codes).toEqual([
      'RECOVERY:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
      'LIVE_ACCOUNT_FLOW_UNRECONCILED',
    ]);
    expect(ladder?.rest.map((cause) => cause.label)).toEqual(['세션 미실행']);
  });

  it('keeps the runtime send switch and the process-level execution policy apart', () => {
    const switchOff = deriveCauseLadder(['TRANSMISSION_BLOCKED']);
    expect(switchOff?.root).toMatchObject({ key: 'send_off', label: '실주문 전송이 꺼져 있습니다' });
    const policyOff = deriveCauseLadder(['LIVE_TRADING_DISABLED']);
    expect(policyOff?.root.key).toBe('live_policy_off');
    expect(policyOff?.root.action).toContain('서버 시작 설정(--live-order-control)');
    expect(policyOff?.root.action).toContain('상단의 실주문 전송 스위치로는 바뀌지 않습니다');
    expect(policyOff?.root.action).not.toContain('켜지기 전에는');
  });

  it('names a send gate that is off, not a start-up setting, when the server has a gate', () => {
    const ladder = deriveCauseLadder(['LIVE_TRADING_DISABLED'], { orderControlAvailable: true });
    expect(ladder?.root.label).toBe('실주문 전송이 꺼져 있습니다');
    expect(ladder?.root.action).toBe('전송을 켜면 해제됩니다');
    expect(ladder?.root.action).not.toContain('--live-order-control');
  });

  it('ranks the execution policy above the account-flow fence, as the operator order says', () => {
    const ladder = deriveCauseLadder(['LIVE_ACCOUNT_FLOW_UNRECONCILED', 'LIVE_TRADING_DISABLED']);
    expect(ladder?.root.label).toBe('이 서버에서는 실주문 실행이 허용되어 있지 않습니다');
    expect(ladder?.rest[0]?.label).toBe(FLOW_TEXT);
  });

  it('shows an unknown code as itself, never as a generic other reason', () => {
    const ladder = deriveCauseLadder(['SOMETHING_NEW_FROM_RUST', 'LIVE_TRADING_DISABLED']);
    const unknown = [ladder?.root, ...(ladder?.rest ?? [])].find((cause) => cause?.codes[0] === 'SOMETHING_NEW_FROM_RUST');
    expect(unknown).toMatchObject({ label: 'SOMETHING_NEW_FROM_RUST', known: false });
    expect(ladder?.root.label).toBe('이 서버에서는 실주문 실행이 허용되어 있지 않습니다');
    expect(JSON.stringify(ladder)).not.toContain('기타 사유');
  });

  it('ranks an unknown code right after the emergency stop and the control causes, with a server-log step', () => {
    const ladder = deriveCauseLadder(['SESSION_NOT_RUNNING', 'SOMETHING_NEW_FROM_RUST', 'LIVE_ACCOUNT_FLOW_UNRECONCILED', 'LIVE_TRADING_DISABLED']);
    const keys = [ladder?.root, ...(ladder?.rest ?? [])].map((cause) => cause?.key);
    expect(keys).toEqual(['live_policy_off', 'unknown:SOMETHING_NEW_FROM_RUST', 'account_flow', 'not_running']);
    expect(ladder?.rest[0]?.action).toBe('알 수 없는 차단 사유 · 서버 로그를 확인하십시오');
  });

  it('keeps recovery codes with different next steps in separate rows', () => {
    const ladder = deriveCauseLadder([
      'RECOVERY:AWAITING_PROVIDER_ABSENCE_CONFIRMATION',
      'RECOVERY:MISSING_FINALIZED_CANDLE_GAP',
    ]);
    const rows = [ladder?.root, ...(ladder?.rest ?? [])];
    expect(rows).toHaveLength(2);
    expect(rows[0]?.action).toContain('거래 없는 분 확인을 기다리는 중');
    expect(rows[1]?.action).toContain('재개할 수 없습니다');
    expect(rows[1]?.codes).toEqual(['RECOVERY:MISSING_FINALIZED_CANDLE_GAP']);
  });

  it('reads typed categories by the code they carry', () => {
    const ladder = deriveCauseLadder([
      { ADMISSION_BLOCKED: { reason: 'BALANCE_SNAPSHOT_NOT_FRESH:90s' } },
      { POLICY_ENTRY_LIMIT_EXHAUSTED: { used: 3, limit: 3 } },
    ]);
    expect(ladder?.root.label).toBe('잔고 스냅샷 지연');
    expect(ladder?.rest[0]?.label).toBe('진입 한도 소진 (3/3)');
  });

  it('returns null when the projection carries no raw codes', () => {
    expect(deriveCauseLadder([])).toBeNull();
  });

  it('keeps the backend order among equal ranks', () => {
    const ladder = deriveCauseLadder(['LOSS_LIMIT_REACHED', 'ASSET_EXPOSURE_LIMIT_REACHED']);
    expect(ladder?.root.codes).toEqual(['LOSS_LIMIT_REACHED']);
  });
});

const flow = (overrides: Partial<NonNullable<AutomationExternalAccountFlowProjection['unexplained']>> | null = {}): AutomationExternalAccountFlowProjection => ({
  acknowledged_flow_krw: '300000',
  acknowledged_deposits_krw: '500000',
  acknowledged_withdrawals_krw: '200000',
  acknowledgement_count: 3,
  adjusted_reference_equity_krw: null,
  ...(overrides === null
    ? {}
    : {
        unexplained: {
          snapshot_sequence: 7,
          observed_at_utc: '2026-12-09T15:00:00Z',
          differing_currencies: ['KRW'],
          delta_krw: '-182400',
          acknowledgeable: true,
          blocked_reasons: [],
          ...overrides,
        },
      }),
});

describe('describeAccountFlowFacts', () => {
  it('says nothing when the projection has no unexplained block', () => {
    expect(describeAccountFlowFacts(undefined, false)).toBeNull();
    expect(describeAccountFlowFacts(flow(null), false)).toBeNull();
  });

  it('gives the delta exactly, masks it under privacy, and shows a missing delta as missing', () => {
    expect(describeAccountFlowFacts(flow(), false)).toEqual({
      delta: '−₩182,400',
      currencies: 'KRW',
      acknowledgeable: true,
      blockedReasons: [],
    });
    expect(describeAccountFlowFacts(flow(), true)?.delta).toBe('••••••');
    expect(describeAccountFlowFacts(flow({ delta_krw: null }), false)?.delta).toBe('—');
  });
});

function gateDto(overrides: Partial<GateModelDto['headline']>): GateModelDto {
  return {
    headline: {
      glyph: 'error',
      text: '신규 진입 차단 · 사유 3건 — 세션 미실행, 실주문 전송 꺼짐, 기타 사유',
      text_with_glyph: '◆ 신규 진입 차단 · 사유 3건',
      reason_count: 3,
      reasons: ['세션 미실행', '실주문 전송 꺼짐', '기타 사유'],
      raw_reasons: [],
      can_enter: false,
      ...overrides,
    },
    cells: [],
    raw_reasons: [],
  };
}

describe('ReadinessGate cause ladder', () => {
  it('shows the first three causes with their next step, collapses the rest behind a counted button, never says 기타 사유', () => {
    const model = adaptGateModel(
      gateDto({
        raw_reasons: ['SESSION_NOT_RUNNING', 'LIVE_ACCOUNT_FLOW_UNRECONCILED', 'LOSS_LIMIT_REACHED', 'DATA_NOT_READY'],
      }),
    );
    render(<ReadinessGate model={model} />);
    const gate = screen.getByLabelText('신규 진입 준비도');
    const list = within(gate).getByRole('list', { name: '차단 사유' });
    const items = within(list).getAllByRole('listitem');
    expect(items).toHaveLength(3);
    expect(items[0]).toHaveTextContent(`근본 원인 · ${FLOW_TEXT}`);
    expect(within(gate).getByText(FLOW_ACTION)).toBeInTheDocument();
    expect(gate.textContent).not.toContain('기타 사유');
    expect(within(gate).queryByText('SESSION_NOT_RUNNING')).not.toBeInTheDocument();

    fireEvent.click(within(gate).getByRole('button', { name: '외 1건' }));
    expect(within(list).getAllByRole('listitem')).toHaveLength(4);
    expect(within(list).getByText('SESSION_NOT_RUNNING', { selector: 'code' })).toBeInTheDocument();
    expect(within(gate).getByRole('button', { name: '접기' })).toBeInTheDocument();
  });

  it('never collapses an unknown code: it is shown with its raw code and the server-log step', () => {
    const model = adaptGateModel(
      gateDto({
        raw_reasons: ['LIVE_TRADING_DISABLED', 'TRADING_CONTROL_PAUSED', 'LIVE_GRANT_INACTIVE', 'EMERGENCY_STOP_LATCHED', 'SOMETHING_NEW_FROM_RUST'],
      }),
    );
    render(<ReadinessGate model={model} />);
    const list = screen.getByRole('list', { name: '차단 사유' });
    expect(within(list).getByText('SOMETHING_NEW_FROM_RUST', { selector: 'code' })).toBeInTheDocument();
    expect(within(list).getByText('알 수 없는 차단 사유 · 서버 로그를 확인하십시오')).toBeInTheDocument();
    // Five causes: three by position plus the unknown one, so only one is collapsed.
    expect(screen.getByRole('button', { name: '외 1건' })).toBeInTheDocument();
  });

  it('shows no collapse control when three or fewer causes exist', () => {
    const model = adaptGateModel(gateDto({ raw_reasons: ['LIVE_TRADING_DISABLED', 'LIVE_ACCOUNT_FLOW_UNRECONCILED', 'SESSION_NOT_RUNNING'] }));
    render(<ReadinessGate model={model} />);
    expect(screen.queryByRole('button', { name: /^외 \d+건$/ })).not.toBeInTheDocument();
    expect(within(screen.getByRole('list', { name: '차단 사유' })).getAllByRole('listitem')).toHaveLength(3);
  });

  it('shows the unexplained difference as three labelled facts under the account-flow cause', () => {
    const model = adaptGateModel(gateDto({ raw_reasons: ['LIVE_ACCOUNT_FLOW_UNRECONCILED'] }));
    render(<ReadinessGate model={model} accountFlow={flow()} balanceMasked={false} />);
    const facts = screen.getByTestId('account-flow-facts');
    expect(within(facts).getByText('차이 금액').nextSibling).toHaveTextContent('−₩182,400');
    expect(within(facts).getByText('차이가 난 통화').nextSibling).toHaveTextContent('KRW');
    expect(within(facts).getByText('인정 가능 여부').nextSibling).toHaveTextContent('인정 가능');
    expect(within(facts).queryByText('인정할 수 없는 이유')).not.toBeInTheDocument();
  });

  it('when not acknowledgeable, lists the blocked reasons', () => {
    const model = adaptGateModel(gateDto({ raw_reasons: ['LIVE_ACCOUNT_FLOW_UNRECONCILED'] }));
    render(<ReadinessGate model={model} accountFlow={flow({ acknowledgeable: false, blocked_reasons: ['NO_EVIDENCE'] })} />);
    const facts = screen.getByTestId('account-flow-facts');
    expect(within(facts).getByText('인정 불가')).toBeInTheDocument();
    expect(within(facts).getByText('인정할 수 없는 이유').nextSibling).toHaveTextContent('NO_EVIDENCE');
  });

  it('keeps the facts visible when a higher-ranked cause is the root', () => {
    const model = adaptGateModel(gateDto({ raw_reasons: ['LIVE_TRADING_DISABLED', 'LIVE_ACCOUNT_FLOW_UNRECONCILED'] }));
    render(<ReadinessGate model={model} accountFlow={flow()} balanceMasked={false} />);
    // Within the first three causes, so the facts are shown without a click.
    expect(screen.getByTestId('account-flow-facts')).toBeInTheDocument();
  });

  it('reads an allowed entry as blocked when a buy refusal the gate does not carry applies', () => {
    const model = adaptGateModel(gateDto({ glyph: 'ok', can_enter: true, text: '신규 진입 가능', raw_reasons: [] }));
    render(<ReadinessGate model={model} buyRefusals={['CAPITAL_ALLOCATION_REQUIRED']} />);
    const ladder = screen.getByTestId('cause-ladder');
    expect(ladder).toHaveTextContent('신규 진입 차단');
    expect(ladder).toHaveTextContent('자본 배정 없음');
    expect(ladder).toHaveTextContent('청산과 강제 손절은 계속 승인됩니다');
  });

  it('prints the backend sentence unchanged when no raw codes arrive', () => {
    const model = adaptGateModel(gateDto({ raw_reasons: [] }));
    render(<ReadinessGate model={model} />);
    expect(screen.queryByTestId('cause-ladder')).not.toBeInTheDocument();
    expect(screen.getByText(/신규 진입 차단 · 사유 3건/)).toBeInTheDocument();
  });

  it('withholds the ladder when the verdict is an overlay (auth expired)', () => {
    const model = adaptGateModel(gateDto({ raw_reasons: ['LIVE_TRADING_DISABLED'] }), { authExpired: true });
    render(<ReadinessGate model={model} />);
    expect(screen.queryByTestId('cause-ladder')).not.toBeInTheDocument();
    expect(screen.getByText('진입 가능 여부 확인 불가 — 인증 만료')).toBeInTheDocument();
  });
});
