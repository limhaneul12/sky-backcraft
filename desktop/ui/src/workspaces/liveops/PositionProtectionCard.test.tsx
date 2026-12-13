import { render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { DirectionValue } from '@/components/ui/DirectionValue';
import type { AutomationProtectionAvailability } from '@/lib/contracts';
import { formatPrice } from '@/lib/decimal';
import { derivePositionManagement } from '@/lib/liveops/positionManagement';
import { heldSession, NOW_ISO, NOW_MS } from '@/lib/liveops/positionManagement.fixture';
import { protectionView } from '@/lib/liveops/protection';
import { PositionManagementBanner } from './PositionManagementBanner';
import { PositionProtectionCard } from './PositionProtectionCard';

const ready: AutomationProtectionAvailability = {
  status: 'READY',
  strategy_quantity: '0.000012345678',
  hard_stop_configured: true,
  blockers: [],
};

function renderCard(
  session = heldSession(),
  masked = false,
  assessment: AutomationProtectionAvailability | null = ready,
  observedAt = NOW_ISO,
  assessedSession = session,
) {
  const management = derivePositionManagement({
    session,
    nowMs: NOW_MS,
    liveSendEnabled: true,
    orderAdmissionBlocked: false,
  });
  const availability = protectionView(session, management, {
    session: assessedSession,
    observed_at_utc: observedAt,
    feed_observed_at_utc: observedAt,
    protection_availability: assessment,
    market_readiness: null,
    review_limit_reached: false,
    review: null,
  }, NOW_MS, false);
  return render(
    <>
      <PositionManagementBanner management={management} availability={availability} />
      <PositionProtectionCard session={session} management={management} balanceMasked={masked} availability={availability} />
    </>,
  );
}

describe('formatPrice', () => {
  it('keeps every digit the projection gave and never rounds to whole won', () => {
    expect(formatPrice('100000000')).toBe('₩100,000,000');
    expect(formatPrice('0.00001234')).toBe('₩0.00001234');
    expect(formatPrice('1234.50')).toBe('₩1,234.5');
  });
  it('shows a missing price as missing and a masked price as masked', () => {
    expect(formatPrice(null)).toBe('—');
    expect(formatPrice(undefined)).toBe('—');
    expect(formatPrice('1', { masked: true })).toBe('••••••');
  });
});

describe('DirectionValue', () => {
  it('uses the direction tokens with an arrow and a sign, red up and blue down', () => {
    const { container, rerender } = render(<DirectionValue amount="12300" ratio="0.0123" />);
    const up = container.querySelector('[data-direction]')!;
    expect(up).toHaveAttribute('data-direction', 'positive');
    expect(up.className).toContain('--dir-up');
    expect(up).toHaveTextContent('↑+₩12,300 (+1.23%)');
    rerender(<DirectionValue amount="-500" ratio="-0.005" />);
    const down = container.querySelector('[data-direction]')!;
    expect(down.className).toContain('--dir-down');
    expect(down).toHaveTextContent('↓−₩500 (−0.50%)');
  });
  it('masks the amount under privacy but keeps the percent', () => {
    const { container } = render(<DirectionValue amount="12300" ratio="0.0123" masked />);
    expect(container).toHaveTextContent('↑•••••• (+1.23%)');
  });
  it('shows nothing known as a dash, not zero', () => {
    const { container } = render(<DirectionValue amount={null} ratio={undefined} />);
    expect(container).toHaveTextContent('—');
    expect(container.querySelector('[data-direction]')).toBeNull();
  });
});

describe('PositionProtectionCard', () => {
  it('prints the protection prices exactly and marks the PnL as missing', () => {
    renderCard();
    expect(within(screen.getByTestId('protection-average-fill')).getByText('₩100,000,000')).toBeInTheDocument();
    expect(within(screen.getByTestId('protection-stop')).getByText('₩99,000,000')).toBeInTheDocument();
    const card = screen.getByTestId('position-protection');
    expect(card).toHaveTextContent('손절 설정됨');
    expect(card).toHaveTextContent('손절 주문 전송 조건 충족');
    expect(card).toHaveTextContent('실제 주문 전송과 체결은 보장되지 않습니다');
    expect(card).toHaveTextContent('전략 보유량 0.000012345678 BTC');
    expect(card).toHaveTextContent('관측 12-08 09:01:00 KST');
    expect(screen.getByTestId('protection-quantity')).toHaveTextContent('0.01');
    expect(within(screen.getByTestId('protection-liquidation')).getByText('—')).toBeInTheDocument();
    expect(within(screen.getByTestId('protection-pnl')).getByText('—')).toBeInTheDocument();
  });

  it('masks prices and quantity under privacy', () => {
    renderCard(heldSession(), true);
    expect(screen.queryByText('₩100,000,000')).not.toBeInTheDocument();
    expect(within(screen.getByTestId('protection-stop')).getByText('••••••')).toBeInTheDocument();
    expect(screen.getByTestId('position-protection').outerHTML).not.toContain(ready.strategy_quantity);
    expect(screen.getByTestId('protection-quantity')).not.toHaveTextContent('0.01');
  });

  it('shows an absent protection block as missing prices with an unknown stop-loss, not zero', () => {
    renderCard(heldSession({ protection: null }), false, null);
    expect(within(screen.getByTestId('protection-stop')).getByText('—')).toBeInTheDocument();
    expect(screen.getByTestId('position-protection')).toHaveTextContent('손절 설정 미확인');
    expect(screen.getByTestId('position-protection')).toHaveTextContent('손절 주문 전송 가능 여부 미확인');
  });

  it('separates a zero strategy position from an account that still owns the coin', () => {
    renderCard(heldSession(), false, { ...ready, status: 'NO_POSITION', strategy_quantity: '0' });
    expect(screen.getByTestId('position-protection')).toHaveTextContent('전략 보유분 없음');
    expect(screen.getByTestId('position-management')).toHaveTextContent('계좌에 보유 수량이 있습니다');
    expect(screen.queryByText('손절 주문 전송 조건 충족')).toBeNull();
  });

  it('shows configured but blocked even when the older trigger flag is active', () => {
    renderCard(heldSession(), false, {
      ...ready,
      status: 'BLOCKED',
      blockers: ['PRIVATE_NOT_READY', 'LIVE_SEND_DISABLED', 'UNRESOLVED_ORDERS'],
    });
    const card = screen.getByTestId('position-protection');
    expect(card).toHaveTextContent('손절 설정됨');
    expect(card).toHaveTextContent('손절 주문 전송 차단');
    expect(card).toHaveTextContent('계좌 실시간 수신 준비 안 됨');
    expect(card).toHaveTextContent('실주문 전송 꺼짐');
    expect(card).toHaveTextContent('처리 결과가 불분명한 주문 있음');
    expect(document.body).not.toHaveTextContent('손절 작동 중');
    expect(screen.queryByRole('button')).toBeNull();
  });

  it('shows unknown ownership without borrowing the account balance or displaying a raw code', () => {
    renderCard(heldSession(), false, {
      ...ready,
      status: 'UNKNOWN',
      strategy_quantity: null,
      blockers: ['POSITION_UNKNOWN', 'FUTURE_BLOCKER' as never],
    });
    const card = screen.getByTestId('position-protection');
    expect(card).toHaveTextContent('전략 보유량 —');
    expect(card).toHaveTextContent('전략 보유량 미확인');
    expect(card).toHaveTextContent('확인할 수 없는 차단 사유');
    expect(card).not.toHaveTextContent('FUTURE_BLOCKER');
  });

  it('rejects stale, conflicting, and cross-session readiness', () => {
    const stale = renderCard(heldSession(), false, ready, new Date(NOW_MS - 30_000).toISOString());
    expect(screen.getByTestId('position-protection')).toHaveTextContent('마지막 관측값');
    expect(screen.queryByText('손절 주문 전송 조건 충족')).toBeNull();
    stale.unmount();
    const paused = renderCard(heldSession({ state: 'PAUSED' }));
    expect(screen.queryByText('손절 주문 전송 조건 충족')).toBeNull();
    paused.unmount();
    renderCard(heldSession(), false, ready, NOW_ISO, heldSession({ session_id: 'another-session' }));
    expect(screen.getByTestId('position-protection')).toHaveTextContent('전략 보유량 —');
    expect(screen.queryByText('손절 주문 전송 조건 충족')).toBeNull();
  });

  it('does not present a LIVE assessment on a historical mock session', () => {
    renderCard(heldSession({ mode: 'MOCK' }));
    expect(screen.queryByTestId('position-protection')).toBeNull();
  });
});
