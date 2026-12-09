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
    expect(text.indexOf('직접 청산할지 판단하세요')).toBeGreaterThan(-1);
    expect(text.indexOf('직접 청산할지 판단하세요')).toBeLessThan(text.indexOf('복구:'));
    expect(alert).toHaveTextContent('세션이 복구 상태입니다: 확정 봉이 중간에 비어 있고');
    expect(alert).toHaveTextContent('재개할 수 없습니다. 중지하고 새 세션을 시작하세요');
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
        'PAUSED',
        '포지션 보유 중 · 일시정지 상태에서는 손절이 작동하지 않습니다 · 지금은 재개할 수 없습니다 · 포지션을 직접 정리할지 판단하세요',
      ],
      [
        'NEEDS_RECONCILIATION',
        '포지션 보유 중 · 대조 필요 상태에서는 손절이 작동하지 않습니다 · 대조가 끝나기를 기다리거나 포지션을 직접 정리하세요',
      ],
    ])('says in the Fault register, as an alert with the action, that stop-loss does not run (%s)', (state, sentence) => {
      renderBanner(heldSession({ state: state as never }));
      const line = screen.getByTestId('position-unevaluated');
      expect(line).toHaveTextContent(sentence);
      const banner = screen.getByTestId('position-management');
      expect(banner.className).toContain('--err-tint');
      expect(banner.className).toContain('--error');
      expect(banner.className).not.toContain('--warn-tint');
      expect(within(banner).getByRole('alert')).toContainElement(line);
    });

    it('offers resume for a paused session only when the server says it can be resumed', () => {
      const can = heldSession({ state: 'PAUSED' });
      can.account_risk!.capabilities.can_resume = true;
      renderBanner(can);
      expect(screen.getByTestId('position-unevaluated')).toHaveTextContent('재개하거나 포지션을 정리하세요');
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
