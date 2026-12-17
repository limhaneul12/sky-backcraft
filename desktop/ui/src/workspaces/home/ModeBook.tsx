import type React from 'react';
import { ShareBar } from '@/components/charts/ShareBar';
import { MoneyValue } from '@/components/ui/Primitives';
import { StatusBadge } from '@/components/ui/StatusBadge';
import type { PortfolioModeOverview, PortfolioOverviewMetric, PortfolioTradeStats } from '@/lib/contracts';
import { formatKrw, formatPercentFromRatio } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { ProfitFactorBullet } from './ProfitFactorBullet';
import { countShares, moneyShare, ratioText, SMALL_SAMPLE, takeaway } from './overviewFormat';
import { explainReason } from './overviewNotes';

const n = (value: number) => value.toLocaleString('ko-KR');

/** An unknown value: said so, with the reason in Korean when the server gave one. Never a zero. */
function Unavailable({ reason, className = '' }: { reason?: string | null; className?: string }) {
  const explained = explainReason(reason);
  return (
    <span className={`inline-flex flex-col items-start ${className}`}>
      <span className="text-[var(--unknown)] font-medium">산출 불가</span>
      {explained ? <span className="text-caption text-[var(--meta)] font-normal">{explained.text}</span> : null}
    </span>
  );
}

function Money({
  value,
  signed = false,
  className,
}: {
  value: string | null | undefined;
  signed?: boolean;
  className?: string;
}) {
  if (value === null || value === undefined) return <Unavailable />;
  return <MoneyValue value={value} signed={signed} colored={signed} className={className} />;
}

function Metric({
  metric,
  render,
}: {
  metric: PortfolioOverviewMetric;
  render: (value: string) => React.ReactNode;
}) {
  if (metric.value === null || metric.value === undefined) return <Unavailable reason={metric.unavailable_reason} />;
  return <>{render(metric.value)}</>;
}

function SessionStrip({ mode }: { mode: PortfolioModeOverview }) {
  const { sessions_total: total, sessions_running: running, sessions_paused: paused, sessions_needing_attention: attention } = mode;
  if (total <= 0) {
    return <p className="text-caption text-[var(--muted-foreground)]">세션이 없습니다</p>;
  }
  const other = Math.max(0, total - running - paused - attention);
  const width = (count: number) => ((count / Math.max(total, running + paused + attention + other)) * 100).toFixed(4);
  return (
    <ShareBar
      testId="session-strip"
      height="h-2.5"
      ariaLabel={`세션 ${n(total)}개: 실행 중 ${n(running)}, 일시정지 ${n(paused)}, 확인 필요 ${n(attention)}, 그 외 ${n(other)}`}
      segments={[
        { key: 'running', label: '실행 중', mark: '●', value: n(running), widthPct: width(running), fill: 'var(--ok)' },
        { key: 'paused', label: '일시정지', mark: '○', value: n(paused), widthPct: width(paused), fill: 'var(--border-control)' },
        { key: 'attention', label: '확인 필요', mark: '▲', value: n(attention), widthPct: width(attention), fill: 'var(--warn)' },
        { key: 'other', label: '그 외', value: n(other), widthPct: width(other), fill: 'var(--border-strong)' },
      ]}
    />
  );
}

function PnlHero({ mode, primary }: { mode: PortfolioModeOverview; primary: boolean }) {
  const { pnl } = mode;
  const missing = [pnl.realized_krw, pnl.unrealized_krw, pnl.total_krw].some((v) => v === null || v === undefined);
  const explained = missing ? explainReason(pnl.unavailable_reason) : null;
  return (
    <div className="space-y-2">
      <div>
        <div className="text-caption text-[var(--muted-foreground)]">실현 손익 · 수수료를 뺀 순손익</div>
        <div className={`font-semibold ${primary ? 'text-display' : 'text-title'}`}>
          <Money value={pnl.realized_krw} signed />
        </div>
      </div>
      <dl className="grid grid-cols-2 gap-3 text-body">
        <div>
          <dt className="text-caption text-[var(--muted-foreground)]">미실현 손익</dt>
          <dd className="num"><Money value={pnl.unrealized_krw} signed /></dd>
        </div>
        <div>
          <dt className="text-caption text-[var(--muted-foreground)]">합계</dt>
          <dd className="num"><Money value={pnl.total_krw} signed /></dd>
        </div>
      </dl>
      {explained ? <p className="text-caption text-[var(--meta)]">{explained.text}</p> : null}
    </div>
  );
}

function Tile({ label, hint, children }: { label: string; hint: string; children: React.ReactNode }) {
  return (
    <div className="rounded-md border border-[var(--border)] bg-[var(--background)] px-3 py-2">
      <div className="text-caption text-[var(--muted-foreground)]">{label}</div>
      <div className="num text-num-lg font-semibold">{children}</div>
      <div className="text-caption text-[var(--meta)]">{hint}</div>
    </div>
  );
}

/** Wins by count against wins by money: the pair that shows 1승 100패 can still be a profit. */
export function WinPair({ trades }: { trades: PortfolioTradeStats }) {
  const { balanceMasked } = useWorkbench();
  const counts = countShares(trades);
  const money = moneyShare(trades);
  const sentence = takeaway(trades);
  const krw = (v: string) => formatKrw(v, { masked: balanceMasked });
  const count = (key: 'wins' | 'losses' | 'breakeven') => counts?.find((c) => c.key === key);
  return (
    <div className="space-y-3">
      <div>
        <div className="flex flex-wrap items-baseline justify-between gap-x-3 text-caption">
          <span className="font-semibold text-[var(--foreground)]">횟수 기준</span>
          <span className="text-[var(--muted-foreground)]">이긴 · 진 · 본전 거래의 수</span>
        </div>
        {counts ? (
          <ShareBar
            testId="count-bar"
            ariaLabel={`횟수 기준. 청산된 거래 ${n(trades.closed)}건 중 이김 ${n(trades.wins)}건 ${count('wins')?.shareText}, 짐 ${n(trades.losses)}건 ${count('losses')?.shareText}, 본전 ${n(trades.breakeven)}건 ${count('breakeven')?.shareText}`}
            segments={[
              { key: 'wins', label: '이김', mark: '↑', value: `${n(trades.wins)}건`, shareText: count('wins')?.shareText, widthPct: count('wins')?.widthPct ?? '0', fill: 'var(--dir-up)' },
              { key: 'losses', label: '짐', mark: '↓', value: `${n(trades.losses)}건`, shareText: count('losses')?.shareText, widthPct: count('losses')?.widthPct ?? '0', fill: 'var(--dir-down)' },
              { key: 'breakeven', label: '본전', mark: '=', value: `${n(trades.breakeven)}건`, shareText: count('breakeven')?.shareText, widthPct: count('breakeven')?.widthPct ?? '0', fill: 'var(--border-control)' },
            ]}
          />
        ) : (
          <p className="pt-1 text-caption font-medium text-[var(--unknown)]">
            산출 불가 · 이김·짐·본전 합계가 청산 건수와 맞지 않아 막대를 그리지 않습니다
          </p>
        )}
      </div>

      <div>
        <div className="flex flex-wrap items-baseline justify-between gap-x-3 text-caption">
          <span className="font-semibold text-[var(--foreground)]">금액 기준</span>
          <span className="text-[var(--muted-foreground)]">번 금액(총이익)과 잃은 금액(총손실)</span>
        </div>
        {money === null ? (
          <Unavailable className="pt-1" />
        ) : money === 'none' ? (
          <p className="pt-1 text-caption text-[var(--muted-foreground)]">번 금액도 잃은 금액도 없습니다 (모두 본전)</p>
        ) : (
          <ShareBar
            testId="money-bar"
            ariaLabel={`금액 기준. 총이익 ${krw(money.profit)} ${money.profitShareText}, 총손실 ${krw(money.loss)} ${money.lossShareText}`}
            segments={[
              { key: 'profit', label: '총이익', mark: '↑', value: <MoneyValue value={money.profit} />, shareText: money.profitShareText, widthPct: money.profitWidthPct, fill: 'var(--dir-up)' },
              { key: 'loss', label: '총손실', mark: '↓', value: <MoneyValue value={money.loss} />, shareText: money.lossShareText, widthPct: money.lossWidthPct, fill: 'var(--dir-down)' },
            ]}
          />
        )}
      </div>

      {sentence ? (
        <p data-testid="takeaway" className="text-body text-[var(--foreground)]">
          {sentence}
        </p>
      ) : null}
    </div>
  );
}

/** Profit factor as a number with its bullet bar; unavailable says why and never prints 0. */
export function ProfitFactorRow({ trades, basis }: { trades: PortfolioTradeStats; basis: string }) {
  const text = ratioText(trades.profit_factor.value);
  return (
    <div className="space-y-1">
      <div className="flex flex-wrap items-baseline justify-between gap-x-3">
        <span className="text-body font-semibold text-[var(--foreground)]">
          손익비 <span className="text-caption font-normal text-[var(--muted-foreground)]">총이익 ÷ 총손실 · {basis}</span>
        </span>
        {text === null ? (
          <Unavailable reason={trades.profit_factor.unavailable_reason} />
        ) : (
          <span className="num text-num-lg font-semibold">{text}</span>
        )}
      </div>
      {text === null ? null : <ProfitFactorBullet value={trades.profit_factor.value} />}
    </div>
  );
}

function TradeSection({ trades }: { trades: PortfolioTradeStats }) {
  const unavailable = explainReason(trades.unavailable_reason);
  const small = trades.closed > 0 && trades.closed < SMALL_SAMPLE;
  const basis = `청산 ${n(trades.closed)}건 기준`;
  return (
    <div className="border-t border-[var(--border)] pt-3 space-y-3">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h3 className="text-section font-semibold text-[var(--foreground)]">거래 통계</h3>
        {unavailable ? null : (
          <span className="text-caption text-[var(--muted-foreground)]">
            청산된 거래 <span className="num text-[var(--foreground)]">{n(trades.closed)}</span>건 · 수수료 반영
          </span>
        )}
        {small ? (
          <StatusBadge tone="muted" mono={false}>
            표본이 적어 참고용
          </StatusBadge>
        ) : null}
      </div>

      {unavailable ? (
        <div data-testid="trades-unavailable" className="space-y-0.5">
          <p className="text-body font-medium text-[var(--unknown)]">거래 통계를 계산하지 못했습니다</p>
          <p className="text-caption text-[var(--meta)]">{unavailable.text}</p>
        </div>
      ) : trades.closed === 0 ? (
        <p data-testid="trades-empty" className="text-body text-[var(--muted-foreground)]">
          아직 청산된 거래가 없습니다
        </p>
      ) : (
        <>
          <WinPair trades={trades} />

          <div className="grid grid-cols-[repeat(auto-fit,minmax(9.5rem,1fr))] gap-2">
            <Tile label="승률" hint={`이긴 횟수 ÷ 청산 거래 · ${basis}`}>
              <Metric metric={trades.win_rate_ratio} render={(v) => formatPercentFromRatio(v)} />
            </Tile>
            <Tile label="거래당 기대값" hint={`한 번에 평균 남기는 금액 · ${basis}`}>
              <Metric metric={trades.expectancy_krw} render={(v) => <Money value={v} signed />} />
            </Tile>
            <Tile label="평균 손익비" hint={`평균 이익 ÷ 평균 손실 · ${basis}`}>
              <Metric metric={trades.payoff_ratio} render={(v) => ratioText(v)} />
            </Tile>
          </div>

          <ProfitFactorRow trades={trades} basis={basis} />

          <div className="flex flex-wrap items-baseline justify-between gap-x-3 text-body">
            <span className="text-[var(--muted-foreground)]">순실현 손익 <span className="text-caption text-[var(--meta)]">청산된 거래만</span></span>
            <Money value={trades.net_realized_krw} signed />
          </div>
        </>
      )}
    </div>
  );
}

/** One book (LIVE or PAPER): session health, the P&L headline and the closed-trade picture. */
export function ModeBook({ title, mode, primary = false }: { title: string; mode: PortfolioModeOverview; primary?: boolean }) {
  return (
    <section
      aria-label={title}
      data-testid={primary ? 'book-primary' : 'book-secondary'}
      className={`rounded-md border bg-[var(--card)] p-4 space-y-4 ${
        primary ? 'border-[var(--border-strong)]' : 'border-[var(--border)]'
      }`}
    >
      <div className="flex flex-wrap items-baseline justify-between gap-x-3">
        <h2 className="text-title font-semibold text-[var(--foreground)]">{title}</h2>
        <span className="text-caption text-[var(--muted-foreground)]">
          {primary ? '실제 자금' : '가상 자금 · 합산하지 않음'} · 세션 <span className="num">{n(mode.sessions_total)}</span>개
        </span>
      </div>
      <SessionStrip mode={mode} />
      <PnlHero mode={mode} primary={primary} />
      <TradeSection trades={mode.trades} />
    </section>
  );
}
