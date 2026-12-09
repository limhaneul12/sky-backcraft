import type { ReactNode } from 'react';
import type { AutomationSessionView } from '@/lib/contracts';
import { DirectionValue } from '@/components/ui/DirectionValue';
import { formatPrice, formatQty } from '@/lib/decimal';
import type { PositionManagement, StopLossState } from '@/lib/liveops/positionManagement';

const STOP_STATE_TEXT: Record<StopLossState, string> = {
  armed: '손절 작동 중',
  none: '손절 설정 없음',
  inactive: '설정됨 · 작동 안 함',
  unknown: '설정 확인 불가',
};

function Figure({
  label,
  detail,
  children,
  testId,
}: {
  label: string;
  detail?: string;
  children: ReactNode;
  testId?: string;
}) {
  return (
    <div data-testid={testId} className="min-w-0 px-3 flex flex-col justify-center">
      <dt className="text-caption text-[var(--meta)] truncate">{label}</dt>
      <dd className="num-lg truncate">{children}</dd>
      <dd className="text-caption text-[var(--meta)] truncate" title={detail}>
        {detail ?? ' '}
      </dd>
    </div>
  );
}

/**
 * The held position's protection figures, as the projection gave them. Every price is printed
 * digit for digit; a price the projection did not carry is "—", never zero. The prices are
 * masked under privacy because they reveal the cost basis.
 *
 * Backend request B3 asks for the session's own quantity, mark price, unrealised PnL and
 * equity beside these prices, with an observation time. Until it lands the quantity is the
 * account's base balance (labelled as such) and the PnL is "—".
 */
export function PositionProtectionCard({
  session,
  management,
  balanceMasked,
}: {
  session: AutomationSessionView;
  management: PositionManagement;
  balanceMasked: boolean;
}) {
  if (management.position !== 'held') return null;
  const protection = session.protection ?? null;
  const balance = session.account_risk?.balance ?? null;
  const baseCurrency = balance?.base_currency ?? null;
  return (
    <section
      aria-label="보유 포지션 보호 현황"
      data-testid="position-protection"
      className="shrink-0 mx-3 my-2 rounded-md border border-[var(--border)] bg-[var(--card)] py-1.5"
    >
      <dl className="flex flex-wrap gap-y-1.5">
        <Figure
          label="평균 체결가"
          detail={
            protection?.strategy_reference_price
              ? `전략 기준가 ${formatPrice(protection.strategy_reference_price, { masked: balanceMasked })}`
              : undefined
          }
          testId="protection-average-fill"
        >
          {formatPrice(protection?.average_fill_price, { masked: balanceMasked })}
        </Figure>
        <Figure label="손절 발동가" detail={STOP_STATE_TEXT[management.stopLoss]} testId="protection-stop">
          {formatPrice(protection?.stop_loss_trigger_price, { masked: balanceMasked })}
        </Figure>
        <Figure
          label="청산 추정가"
          detail={protection?.estimated_liquidation_price ? undefined : '프로젝션에 없음'}
          testId="protection-liquidation"
        >
          {formatPrice(protection?.estimated_liquidation_price, { masked: balanceMasked })}
        </Figure>
        <Figure label={`계좌 보유량${baseCurrency ? ` · ${baseCurrency}` : ''}`} detail="계좌 잔고 합계" testId="protection-quantity">
          {formatQty(balance?.base_total, { masked: balanceMasked, maxDecimals: 8 })}
        </Figure>
        <Figure label="평가손익" detail="프로젝션에 없음" testId="protection-pnl">
          <DirectionValue amount={null} masked={balanceMasked} />
        </Figure>
      </dl>
    </section>
  );
}
