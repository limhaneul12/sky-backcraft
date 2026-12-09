import { fireEvent, render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { GateModelDto } from '@/lib/contracts';
import { ReadinessGate } from '@/workspaces/liveops/ReadinessGate';
import { deriveCauseLadder, describeAccountFlowDelta } from './causes';
import { adaptGateModel } from './readiness';

const FLOW_TEXT = '계좌 잔고가 장부와 다릅니다';
const FLOW_ACTION = '입금/출금을 인정하거나 잔고가 다시 맞으면 일시정지로 돌아옵니다';

describe('deriveCauseLadder', () => {
  it('puts the deposit fence first and folds its two codes into one row', () => {
    const ladder = deriveCauseLadder([
      'SESSION_NOT_RUNNING',
      'RECOVERY:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
      'ORDER_ADMISSION_BLOCKED',
      'LIVE_TRADING_DISABLED',
      'LIVE_ACCOUNT_FLOW_UNRECONCILED',
    ]);
    expect(ladder?.root.label).toBe(FLOW_TEXT);
    expect(ladder?.root.action).toBe(FLOW_ACTION);
    expect(ladder?.root.codes).toEqual([
      'RECOVERY:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
      'LIVE_ACCOUNT_FLOW_UNRECONCILED',
    ]);
    expect(ladder?.rest.map((cause) => cause.label)).toEqual([
      '실주문 전송이 꺼져 있습니다',
      '세션 미실행',
      '거래 제어 일시정지',
    ]);
  });

  it('shows an unknown code as itself, never as a generic other reason', () => {
    const ladder = deriveCauseLadder(['SOMETHING_NEW_FROM_RUST', 'LIVE_TRADING_DISABLED']);
    const unknown = [ladder?.root, ...(ladder?.rest ?? [])].find((cause) => cause?.codes[0] === 'SOMETHING_NEW_FROM_RUST');
    expect(unknown).toMatchObject({ label: 'SOMETHING_NEW_FROM_RUST', known: false });
    expect(ladder?.root.label).toBe('실주문 전송이 꺼져 있습니다');
    expect(JSON.stringify(ladder)).not.toContain('기타 사유');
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

describe('describeAccountFlowDelta', () => {
  it('says nothing when the projection has no unexplained block', () => {
    expect(describeAccountFlowDelta(undefined, false)).toBeNull();
    expect(describeAccountFlowDelta({ unexplained: null }, false)).toBeNull();
  });

  it('prints the delta exactly, masks it under privacy, and shows a missing delta as missing', () => {
    const flow = {
      unexplained: { delta_krw: '-182400', differing_currencies: ['KRW'], acknowledgeable: true, blocked_reasons: [] },
    };
    expect(describeAccountFlowDelta(flow, false)).toBe('차이 −₩182,400 · 다른 통화 KRW · 입출금으로 인정 가능');
    expect(describeAccountFlowDelta(flow, true)).toContain('차이 ••••••');
    expect(
      describeAccountFlowDelta({ unexplained: { ...flow.unexplained, delta_krw: null } }, false),
    ).toContain('차이 —');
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
  it('names the root cause and one next step, keeps the rest behind a button, never says 기타 사유', () => {
    const model = adaptGateModel(
      gateDto({
        raw_reasons: ['SESSION_NOT_RUNNING', 'LIVE_ACCOUNT_FLOW_UNRECONCILED', 'LIVE_TRADING_DISABLED', 'NEW_CODE'],
      }),
    );
    render(<ReadinessGate model={model} />);
    const gate = screen.getByLabelText('신규 진입 준비도');
    expect(within(gate).getByText(`신규 진입 차단 · ${FLOW_TEXT}`)).toBeInTheDocument();
    expect(within(gate).getByText(FLOW_ACTION)).toBeInTheDocument();
    expect(within(gate).queryByText('SESSION_NOT_RUNNING')).not.toBeInTheDocument();
    expect(gate.textContent).not.toContain('기타 사유');

    fireEvent.click(within(gate).getByRole('button', { name: '외 3건' }));
    const all = within(gate).getByRole('list', { name: '전체 사유' });
    expect(within(all).getByText('NEW_CODE', { selector: 'code' })).toBeInTheDocument();
    expect(within(all).getByText('이 앱이 알지 못하는 코드')).toBeInTheDocument();
    expect(within(all).getByText('SESSION_NOT_RUNNING')).toBeInTheDocument();
  });

  it('adds the optional account-flow delta only under the account-flow cause', () => {
    const model = adaptGateModel(gateDto({ raw_reasons: ['LIVE_ACCOUNT_FLOW_UNRECONCILED'] }));
    const flow = {
      unexplained: { delta_krw: '-182400', differing_currencies: [], acknowledgeable: false, blocked_reasons: ['NO_EVIDENCE'] },
    };
    render(<ReadinessGate model={model} accountFlow={flow} balanceMasked={false} />);
    expect(screen.getByText(/차이 −₩182,400/)).toBeInTheDocument();
    expect(screen.getByText('NO_EVIDENCE')).toBeInTheDocument();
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
