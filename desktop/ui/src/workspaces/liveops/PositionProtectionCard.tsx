import type { ReactNode } from 'react';
import type { AutomationSessionView } from '@/lib/contracts';
import { DirectionValue } from '@/components/ui/DirectionValue';
import { StatusBadge, type BadgeTone } from '@/components/ui/StatusBadge';
import { decimalSign, formatClock, formatPrice, formatQty } from '@/lib/decimal';
import type { PositionManagement } from '@/lib/liveops/positionManagement';
import type { ProtectionView } from '@/lib/liveops/protection';

const DISPATCH: Record<ProtectionView['status'], { label: string; tone: BadgeTone }> = {
  READY: { label: '손절 주문 전송 조건 충족', tone: 'ok' },
  BLOCKED: { label: '손절 주문 전송 차단', tone: 'err' },
  UNKNOWN: { label: '손절 주문 전송 가능 여부 미확인', tone: 'unknown' },
  NO_POSITION: { label: '전략 보유분 없음', tone: 'muted' },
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
 * Strategy and account quantities are distinct. A configured trigger does not prove
 * dispatch readiness and none of these fields implies a resting stop order.
 */
export function PositionProtectionCard({
  session,
  management,
  balanceMasked,
  availability,
}: {
  session: AutomationSessionView;
  management: PositionManagement;
  balanceMasked: boolean;
  availability: ProtectionView;
}) {
  if (session.mode !== 'LIVE') return null;
  const protection = session.protection ?? null;
  const balance = session.account_risk?.balance ?? null;
  const baseCurrency = balance?.base_currency ?? null;
  const dispatch = DISPATCH[availability.status];
  const configured = availability.configured === true ? '손절 설정됨'
    : availability.configured === false ? '손절 미설정' : '손절 설정 미확인';
  return (
    <section
      aria-label="보유 포지션 보호 현황"
      data-testid="position-protection"
      className="shrink-0 mx-3 my-2 rounded-md border border-[var(--border)] bg-[var(--card)] py-1.5"
    >
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 text-caption">
        <span className="font-medium">{configured}</span>
        <StatusBadge tone={dispatch.tone} mono={false}>{dispatch.label}</StatusBadge>
        <span>
          전략 보유량{' '}
          <span className="num">{formatQty(availability.quantity, { masked: balanceMasked, maxDecimals: 28 })}</span>
          {baseCurrency ? ` ${baseCurrency}` : ''}
        </span>
        <span className="ml-auto text-[var(--meta)]">관측 {formatClock(availability.observedAt, { zone: true })}</span>
      </div>
      {availability.detail ? (
        <p className="mt-1 px-3 text-caption text-[var(--muted-foreground)]">{availability.detail}</p>
      ) : null}
      {management.position === 'held' || availability.status === 'BLOCKED' || decimalSign(availability.quantity) === 'positive' ? (
        <dl className="mt-1.5 border-t border-[var(--border)] pt-1.5 flex flex-wrap gap-y-1.5">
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
          <Figure label="손절 발동가" testId="protection-stop">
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
      ) : null}
    </section>
  );
}
