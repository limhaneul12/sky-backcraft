import type { ReactNode } from 'react';
import { formatClock, formatKrw, formatQty, formatUtcDetail } from '@/lib/decimal';
import type { ActivityRow, LiveFacts } from './liveFacts';

const UNKNOWN = <span className="text-[var(--unknown)]">알 수 없음</span>;

function Card({ label, children, testId }: { label: string; children: ReactNode; testId: string }) {
  return (
    <div data-testid={testId} className="min-w-0 rounded-md border border-[var(--border)] bg-[var(--card)] px-3 py-2.5 space-y-1">
      <h3 className="text-caption text-[var(--meta)]">{label}</h3>
      {children}
    </div>
  );
}

/** A share of the limit as text and as a bar; no bar while either side is unknown. */
function LossBar({ pct }: { pct: number }) {
  const rounded = Math.round(pct);
  const tone = pct >= 100 ? 'bg-[var(--error)]' : pct >= 80 ? 'bg-[var(--warn)]' : 'bg-[var(--primary)]';
  return (
    <div className="space-y-0.5">
      <div
        role="meter"
        aria-label="하루 손실 한도 사용률"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={rounded}
        className="h-1.5 rounded bg-[var(--border)] overflow-hidden"
      >
        <div className={`h-full ${tone}`} style={{ width: `${pct}%` }} />
      </div>
      <p className="text-caption text-[var(--muted-foreground)]">한도의 {rounded}% 사용</p>
    </div>
  );
}

export function LiveFactsRow({ facts, masked }: { facts: LiveFacts; masked: boolean }) {
  const { equity, loss, holding } = facts;
  const qty = (value: string | null) =>
    value === null ? UNKNOWN : <span className="num">{formatQty(value, { masked, maxDecimals: 28 })}{holding.symbol ? ` ${holding.symbol}` : ''}</span>;
  return (
    <div data-testid="live-facts" className="shrink-0 mx-3 mt-3 grid grid-cols-1 lg:grid-cols-3 gap-3">
      <Card label="계좌 평가금" testId="fact-equity">
        <p className="num-lg">{equity.krw === null ? UNKNOWN : formatKrw(equity.krw, { masked })}</p>
        <p className="text-caption text-[var(--muted-foreground)]" title={formatUtcDetail(equity.observedAt)}>
          {equity.observedAt ? `${formatClock(equity.observedAt)} 관측 · 일일 복기 기준` : '오늘 관측한 값이 없습니다'}
        </p>
      </Card>
      <Card label="오늘 쓴 손실 / 하루 한도" testId="fact-loss">
        <p className="num-lg">
          {loss.usedKrw === null ? UNKNOWN : formatKrw(loss.usedKrw, { masked })}
          <span className="text-[var(--muted-foreground)]"> / </span>
          {loss.limitKrw === null ? UNKNOWN : formatKrw(loss.limitKrw, { masked })}
        </p>
        {loss.ratioPct === null ? null : <LossBar pct={loss.ratioPct} />}
      </Card>
      <Card label={holding.symbol ? `${holding.symbol} 보유` : '보유'} testId="fact-holding">
        <div className="flex items-baseline justify-between gap-2">
          <span className="text-caption text-[var(--meta)]">실제 보유{holding.symbol ? ` ${holding.symbol}` : ''}</span>
          <span data-testid="holding-account">{qty(holding.accountTotal)}</span>
        </div>
        <div className="flex items-baseline justify-between gap-2">
          <span className="text-caption text-[var(--meta)]">AI가 산{holding.symbol ? ` ${holding.symbol}` : ''}</span>
          <span data-testid="holding-strategy">{qty(holding.strategyBought)}</span>
        </div>
        {holding.accountTotal === null || holding.strategyBought === null ? (
          <p data-testid="holding-reason" className="text-caption text-[var(--muted-foreground)]">
            {holding.unavailableReason ?? '서버가 이 수량을 알리지 않았습니다'}
          </p>
        ) : null}
      </Card>
    </div>
  );
}

export function RecentActivity({ rows }: { rows: ActivityRow[] }) {
  return (
    <section aria-label="최근 활동" data-testid="recent-activity" className="shrink-0 mx-3 mt-3">
      <h3 className="text-caption text-[var(--meta)] mb-1">최근 활동</h3>
      {rows.length === 0 ? (
        <p className="text-caption text-[var(--muted-foreground)]">최근 체결·주문·매매 판단이 없습니다</p>
      ) : (
        <ul className="rounded-md border border-[var(--border)] bg-[var(--card)] divide-y divide-[var(--border)]">
          {rows.map((row) => (
            <li key={row.key} className="px-3 py-1.5 flex items-baseline gap-3 text-body">
              <span className="num text-caption text-[var(--meta)] w-32 shrink-0" title={formatUtcDetail(row.at)}>
                {formatClock(row.at)}
              </span>
              <span className="text-caption font-semibold w-8 shrink-0">{row.kind}</span>
              <span className="num min-w-0 truncate">{row.text}</span>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
