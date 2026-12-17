import { MoneyValue } from '@/components/ui/Primitives';
import type { AutomationAutoAcknowledgedDeposit } from '@/lib/contracts';
import { formatClock, formatUtcDetail } from '@/lib/decimal';

/** The wire code behind the card; shown under 자세히 and nowhere else. */
export const AUTO_ACK_SOURCE_CODE = 'SYSTEM_AUTO_KRW_INFLOW';

/**
 * A KRW deposit the server acknowledged on its own: the loss reference rose by the same amount
 * and no session was paused. It is the latest one the projection holds, so its own clock is
 * printed and the card says nothing about "now". The amount goes through `MoneyValue`, so the
 * balance mask applies.
 */
export function AutoAckCard({ ack }: { ack: AutomationAutoAcknowledgedDeposit }) {
  return (
    <section
      aria-label="입금 자동 확인"
      data-testid="auto-ack-card"
      className="shrink-0 mx-3 mt-3 rounded-md border border-[var(--border)] bg-[var(--card)] px-3 py-2.5 space-y-1"
    >
      <h3 className="text-caption text-[var(--meta)]">입금 자동 확인</h3>
      <p className="flex flex-wrap items-baseline gap-x-3">
        <MoneyValue value={ack.amount_krw} signed colored className="num-lg" />
        <span className="num text-caption text-[var(--muted-foreground)]" title={formatUtcDetail(ack.observed_at_utc)}>
          {formatClock(ack.observed_at_utc)} 관측
        </span>
      </p>
      <p className="text-caption text-[var(--muted-foreground)]">
        손실 기준이 같은 금액만큼 올라갔습니다 · 세션은 멈추지 않았습니다
      </p>
    </section>
  );
}
