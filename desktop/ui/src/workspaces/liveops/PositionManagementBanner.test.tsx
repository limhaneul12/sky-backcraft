import { render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { AutomationSessionView } from '@/lib/contracts';
import { derivePositionManagement, type ManagementInputs } from '@/lib/liveops/positionManagement';
import { NOW_MS, heldSession, withAccount } from '@/lib/liveops/positionManagement.fixture';
import { PositionManagementBanner } from './PositionManagementBanner';

function managementFor(session: AutomationSessionView, over: Partial<ManagementInputs> = {}, nowMs = NOW_MS) {
  return derivePositionManagement({
    session,
    nowMs,
    liveSendEnabled: true,
    orderAdmissionBlocked: false,
    ...over,
  });
}

function renderBanner(session: AutomationSessionView, over: Partial<ManagementInputs> = {}, nowMs = NOW_MS) {
  return render(<PositionManagementBanner management={managementFor(session, over, nowMs)} />);
}

describe('PositionManagementBanner', () => {
  it('shows a non-dismissable alert with the protective step first, then reason and restore step', () => {
    renderBanner(
      heldSession({ state: 'NEEDS_RECONCILIATION', recovery_reason: 'MISSING_FINALIZED_CANDLE_GAP' }),
    );
    const alert = screen.getByRole('alert');
    expect(alert).toHaveTextContent('포지션 보유 중 · 대조 필요 상태에서는 손절이 작동하지 않습니다');
    const text = alert.textContent ?? '';
    expect(text.indexOf('직접 청산할지 판단하십시오')).toBeGreaterThan(-1);
    expect(text.indexOf('직접 청산할지 판단하십시오')).toBeLessThan(text.indexOf('복구:'));
    expect(alert).toHaveTextContent('세션이 복구 상태입니다: 확정 봉이 중간에 비어 있고');
    expect(alert).toHaveTextContent('이 세션은 재개할 수 없습니다. 중지하십시오');
    expect(screen.getByTestId('position-management')).toHaveAttribute('data-status', 'unmanaged');
    expect(screen.queryByRole('button')).toBeNull();
  });

  it('prints every reason and its restore step in the DOM, with no hover or truncation needed', () => {
    renderBanner(heldSession({ state: 'PAUSED' }), { liveSendEnabled: false, orderAdmissionBlocked: true });
    const items = within(screen.getByRole('alert')).getAllByRole('listitem');
    expect(items.map((item) => item.getAttribute('data-reason'))).toEqual([
      'SESSION_PAUSED',
      'SEND_SWITCH_OFF',
      'ADMISSION_PAUSED',
    ]);
    for (const item of items) {
      expect(item).toHaveTextContent('복구:');
      expect(item.className).not.toContain('truncate');
    }
    expect(items[1]).toHaveTextContent('켜기만으로는');
  });

  it('does not read as managed when the switch and admission state have no read', () => {
    renderBanner(heldSession(), { liveSendEnabled: null, orderAdmissionBlocked: null });
    expect(screen.getByTestId('position-management')).toHaveAttribute('data-status', 'at-risk');
    const text = screen.getByRole('status').textContent ?? '';
    expect(text).toContain('전송 스위치 상태를 확인하지 못했습니다');
    expect(text).toContain('주문 승인 상태를 확인하지 못했습니다');
    expect(text).not.toContain('꺼져 있습니다');
  });

  it('shows the raw code of an admission block it cannot interpret', () => {
    renderBanner(withAccount(heldSession(), { admissionBlockReasons: ['SOME_FUTURE_BLOCK'] }));
    expect(screen.getByRole('alert')).toHaveTextContent('SOME_FUTURE_BLOCK');
  });

  it('shows the raw value of an unknown session state', () => {
    renderBanner(heldSession({ state: 'QUARANTINED' as never }));
    expect(screen.getByRole('alert')).toHaveTextContent('QUARANTINED');
  });

  it('shows a status (not an alert) with the candle age beside it for an at-risk position', () => {
    renderBanner(heldSession({ last_finalized_candle_at: '2026-12-07T23:55:00Z' }));
    expect(screen.queryByRole('alert')).toBeNull();
    const status = screen.getByRole('status');
    expect(status).toHaveTextContent('손절 평가를 보장하지 못합니다');
    expect(status).toHaveTextContent('마지막 확정 봉이 허용 2분보다 오래되었습니다');
    // The clock and its age live in the evidence line, not here.
    expect(screen.queryByTestId('position-management-clock')).toBeNull();
  });

  it('announces the move from status to alert: severity changes mount a new live region', () => {
    const atRisk = managementFor(heldSession({ last_finalized_candle_at: null }));
    const unmanaged = managementFor(heldSession({ state: 'PAUSED' }));
    const { rerender } = render(<PositionManagementBanner management={atRisk} />);
    const statusNode = screen.getByRole('status');
    rerender(<PositionManagementBanner management={unmanaged} />);
    const alertNode = screen.getByRole('alert');
    expect(alertNode).not.toBe(statusNode);
    expect(statusNode.isConnected).toBe(false);
    expect(screen.queryByRole('status')).toBeNull();
  });

  it('shows a quiet confirmation with the last finalized candle time when managed', () => {
    renderBanner(heldSession());
    const banner = screen.getByTestId('position-management');
    expect(banner).toHaveAttribute('data-status', 'managed');
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.queryByRole('status')).toBeNull();
    expect(banner).toHaveTextContent('포지션 보유 · 세션이 확정 봉마다 판단하고 있습니다');
    expect(screen.queryByTestId('position-management-stop-loss')).toBeNull();
    expect(banner).not.toHaveTextContent(/\d{2}:\d{2}:\d{2}/);
  });

  it('keeps a held position with no hard stop visible beside the managed status', () => {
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
    renderBanner(session);
    expect(screen.getByTestId('position-management')).toHaveAttribute('data-status', 'managed');
    expect(screen.getByTestId('position-management-stop-loss')).toHaveTextContent(
      '강제 손절 없음 · 전략 청산 규칙만 적용',
    );
  });

  it('says it does not know when protection data is missing', () => {
    const session = heldSession();
    delete session.protection;
    renderBanner(session);
    const line = screen.getByTestId('position-management-stop-loss');
    expect(line).toHaveAttribute('data-stop-loss', 'unknown');
    expect(line).toHaveTextContent('확인하지 못했습니다');
  });

  it('shows a quiet flat line and a recovery note when flat in recovery', () => {
    renderBanner(
      heldSession(
        { state: 'NEEDS_RECONCILIATION', recovery_reason: 'PROVIDER_ABSENCE_PROOF_CONTRADICTED' },
        { baseTotal: '0' },
      ),
    );
    const banner = screen.getByTestId('position-management');
    expect(banner).toHaveAttribute('data-status', 'flat');
    expect(banner).toHaveTextContent('보유 포지션 없음');
    // The cause is the ladder's to state; the position line states the position only.
    expect(banner).not.toHaveTextContent('세션 복구 중');
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.queryByTestId('position-management-stop-loss')).toBeNull();
  });

  it('does not show "no position" for a zero balance that is not fresh', () => {
    renderBanner(withAccount(heldSession({}, { baseTotal: '0' }), { balanceFreshness: 'STALE' }));
    const banner = screen.getByTestId('position-management');
    expect(banner).not.toHaveAttribute('data-status', 'flat');
    expect(banner).not.toHaveTextContent('보유 포지션 없음');
    expect(banner).toHaveTextContent('잔고 확인이 최신이 아닙니다');
  });

  it('never offers a way to dismiss a warning', () => {
    renderBanner(heldSession({ state: 'STOPPED' }));
    expect(screen.queryByRole('button')).toBeNull();
  });

  describe('a held position while the session is not evaluated', () => {
    it.each([
      [
        'a pause with no recovery reason keeps the stop',
        { state: 'PAUSED' },
        '포지션 보유 중 · 일시정지 상태에서도 강제 손절은 작동합니다. 손절 가격에 닿으면 이 세션이 산 수량만 시장가로 팝니다 · 보유 포지션은 업비트에서 직접 처리해야 합니다',
      ],
      [
        'the account-flow fence keeps the stop',
        { state: 'NEEDS_RECONCILIATION', recovery_reason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' },
        '포지션 보유 중 · 대조 필요 상태에서도 강제 손절은 작동합니다. 손절 가격에 닿으면 이 세션이 산 수량만 시장가로 팝니다',
      ],
      [
        'a paused session under an account-flow fence keeps the stop',
        { state: 'PAUSED', recovery_reason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' },
        '포지션 보유 중 · 일시정지 상태에서도 강제 손절은 작동합니다. 손절 가격에 닿으면 이 세션이 산 수량만 시장가로 팝니다',
      ],
      [
        'an order read-back has no stop',
        { state: 'NEEDS_RECONCILIATION', recovery_reason: 'ORDER_READBACK_REQUIRED' },
        '포지션 보유 중 · 대조 필요 상태에서는 손절이 작동하지 않습니다',
      ],
      [
        'a restart read-back has no stop',
        { state: 'PAUSED', recovery_reason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' },
        '포지션 보유 중 · 일시정지 상태에서는 손절이 작동하지 않습니다',
      ],
      [
        'a reconciliation hold with no reason does not promise a stop',
        { state: 'NEEDS_RECONCILIATION' },
        '포지션 보유 중 · 대조 필요 상태에서는 손절이 작동하지 않습니다',
      ],
    ])('says in the Fault register, as an alert, what the stop does: %s', (_name, over, sentence) => {
      renderBanner(heldSession(over as never));
      const line = screen.getByTestId('position-unevaluated');
      expect(line).toHaveTextContent(sentence);
      const banner = screen.getByTestId('position-management');
      expect(banner.className).toContain('--err-tint');
      expect(banner.className).toContain('--error');
      expect(banner.className).not.toContain('--warn-tint');
      expect(within(banner).getByRole('alert')).toContainElement(line);
    });

    it('does not claim the stop runs when no hard stop is configured', () => {
      const session = heldSession({ state: 'PAUSED' }, {});
      session.risk.hard_stop_loss_bps = undefined as never;
      session.protection = { ...session.protection!, protection_active: false, stop_loss_trigger_price: null };
      renderBanner(session);
      const line = screen.getByTestId('position-unevaluated');
      expect(line).toHaveTextContent('일시정지 상태에서는 손절이 작동하지 않습니다');
      expect(line).not.toHaveTextContent('손절 가격에 닿으면');
    });

    it('offers resume for a paused session only when the server says it can be resumed', () => {
      const can = heldSession({ state: 'PAUSED' });
      can.account_risk!.capabilities.can_resume = true;
      renderBanner(can);
      expect(screen.getByTestId('position-unevaluated')).toHaveTextContent('세션을 직접 재개해야 합니다');
    });

    it.each([
      [
        'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
        ['원화와 코인의 외부 변동은 인정할 수 있습니다'],
        ['기다리'],
      ],
      [
        'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
        ['"거래 제어" 블록에서 거래 제어를 시작하거나 재개해야 합니다'],
        ['스스로', '기다리'],
      ],
      ['ORDER_READBACK_REQUIRED', ['서버가 조건을 확인하면 풀립니다'], ['거래 제어를']],
    ])('says what a needs-reconciliation hold on %s needs, not a generic wait', (reason, present, absent) => {
      renderBanner(heldSession({ state: 'NEEDS_RECONCILIATION', recovery_reason: reason }));
      const line = screen.getByTestId('position-unevaluated');
      for (const text of present) expect(line).toHaveTextContent(text);
      for (const text of absent) expect(line).not.toHaveTextContent(text);
    });

    it('stays silent for a running session and for a flat one', () => {
      renderBanner(heldSession());
      expect(screen.queryByTestId('position-unevaluated')).toBeNull();
    });

    it('does not claim a position it does not know about', () => {
      renderBanner(heldSession({ state: 'PAUSED' }, { baseTotal: '0' }));
      expect(screen.queryByTestId('position-unevaluated')).toBeNull();
    });
  });
});
