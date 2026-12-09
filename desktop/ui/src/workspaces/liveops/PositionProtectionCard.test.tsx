import { render, screen, within } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { DirectionValue } from '@/components/ui/DirectionValue';
import { formatPrice } from '@/lib/decimal';
import { derivePositionManagement } from '@/lib/liveops/positionManagement';
import { heldSession, NOW_MS } from '@/lib/liveops/positionManagement.fixture';
import { PositionProtectionCard } from './PositionProtectionCard';

function renderCard(session = heldSession(), masked = false) {
  const management = derivePositionManagement({
    session,
    nowMs: NOW_MS,
    liveSendEnabled: true,
    orderAdmissionBlocked: false,
  });
  return render(<PositionProtectionCard session={session} management={management} balanceMasked={masked} />);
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
    expect(up).toHaveTextContent('▲+₩12,300 (+1.23%)');
    rerender(<DirectionValue amount="-500" ratio="-0.005" />);
    const down = container.querySelector('[data-direction]')!;
    expect(down.className).toContain('--dir-down');
    expect(down).toHaveTextContent('▼−₩500 (−0.50%)');
  });
  it('masks the amount under privacy but keeps the percent', () => {
    const { container } = render(<DirectionValue amount="12300" ratio="0.0123" masked />);
    expect(container).toHaveTextContent('▲•••••• (+1.23%)');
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
    expect(screen.getByTestId('protection-stop')).toHaveTextContent('손절 작동 중');
    expect(within(screen.getByTestId('protection-liquidation')).getByText('—')).toBeInTheDocument();
    expect(within(screen.getByTestId('protection-pnl')).getByText('—')).toBeInTheDocument();
  });

  it('masks prices and quantity under privacy', () => {
    renderCard(heldSession(), true);
    expect(screen.queryByText('₩100,000,000')).not.toBeInTheDocument();
    expect(within(screen.getByTestId('protection-stop')).getByText('••••••')).toBeInTheDocument();
  });

  it('shows an absent protection block as missing prices with an unknown stop-loss, not zero', () => {
    renderCard(heldSession({ protection: null }));
    expect(within(screen.getByTestId('protection-stop')).getByText('—')).toBeInTheDocument();
    expect(screen.getByTestId('protection-stop')).toHaveTextContent('설정 확인 불가');
  });

  it('renders nothing when no position is held', () => {
    const { container } = renderCard(heldSession({}, { baseTotal: '0' }));
    expect(container).toBeEmptyDOMElement();
  });
});
