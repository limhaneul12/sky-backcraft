import type { MarketMicrostructureSnapshotDto, TradeTickDto } from '@/lib/api';
import {
  formatClock,
  formatKrw,
  formatQty,
  formatUtcDetail,
  UNAVAILABLE_PLACEHOLDER,
} from '@/lib/decimal';
import {
  computeSharePercents,
  formatExactDecimalNoSymbol,
  formatKstHms,
  formatTradeIntensity,
  MAX_TRADE_ROWS,
} from './microstructureModel';

export interface TradeTapeSectionProps {
  trades: readonly TradeTickDto[];
  summary: MarketMicrostructureSnapshotDto['trade_summary'];
}

export function TradeTapeSection({ trades, summary }: TradeTapeSectionProps) {
  const intensity = formatTradeIntensity(summary.trade_intensity_pct);
  const volumeShares = computeSharePercents(summary.buy_volume, summary.sell_volume);
  const visibleTrades = trades.slice(0, MAX_TRADE_ROWS);

  return (
    <div className="flex flex-col min-w-0" data-testid="trade-tape-pane">
      <div
        data-testid="trade-summary-ribbon"
        className="px-3 py-2 bg-[var(--content)] border-b border-[var(--border)] space-y-1.5 text-caption"
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5">
            <span className="text-[var(--meta)]">체결강도</span>
            <span
              data-testid="trade-intensity-value"
              className={`num font-semibold ${intensity.toneClass}`}
              title={intensity.title}
            >
              {intensity.text}
            </span>
          </div>
          <div className="flex items-center gap-2 num text-[var(--muted-foreground)]">
            <span>최근 {summary.tick_count}건</span>
            <span className="text-[var(--dir-up)]">매수 {summary.buy_tick_count}</span>
            <span className="text-[var(--dir-down)]">매도 {summary.sell_tick_count}</span>
          </div>
        </div>
        <div className="space-y-1">
          <div className="flex items-center justify-between text-caption">
            <span className="text-[var(--dir-up)] num" title={summary.buy_volume}>
              매수 비중 {volumeShares ? `${volumeShares.firstPct}%` : UNAVAILABLE_PLACEHOLDER}
            </span>
            <span className="text-[var(--dir-down)] num" title={summary.sell_volume}>
              매도 비중 {volumeShares ? `${volumeShares.secondPct}%` : UNAVAILABLE_PLACEHOLDER}
            </span>
          </div>
          <div
            className="h-1.5 w-full rounded bg-[var(--elevated)] overflow-hidden flex"
            aria-label={
              volumeShares
                ? `매수 체결 비중 ${volumeShares.firstPct}%, 매도 체결 비중 ${volumeShares.secondPct}%`
                : '체결 비중 미산출'
            }
          >
            {volumeShares ? (
              <>
                <div
                  className="h-full bg-[var(--dir-up)]"
                  style={{ width: `${volumeShares.firstWidth}%` }}
                />
                <div
                  className="h-full bg-[var(--dir-down)]"
                  style={{ width: `${volumeShares.secondWidth}%` }}
                />
              </>
            ) : null}
          </div>
        </div>
      </div>

      {visibleTrades.length === 0 ? (
        <div className="p-4 text-center space-y-1.5" data-testid="trade-tape-empty">
          <div className="text-body font-medium text-[var(--foreground)]">최근 체결 내역이 없습니다</div>
          <p className="text-caption text-[var(--muted-foreground)]">
            실시간 체결이 유입되거나 다음 스냅샷이 도착하면 이곳에 표시됩니다.
          </p>
        </div>
      ) : (
        <div className="max-h-[420px] overflow-y-auto scroll-thin">
          <table className="w-full border-collapse text-left text-body">
            <thead className="sticky top-0 z-10 bg-[var(--elevated)] text-caption text-[var(--meta)] whitespace-nowrap">
              <tr className="h-8 border-b border-[var(--border)]">
                <th className="px-2.5 font-medium">시각 (KST)</th>
                <th className="px-2 font-medium">구분</th>
                <th className="px-2 font-medium text-right">체결가 (KRW)</th>
                <th className="px-2 font-medium text-right">체결량</th>
                <th className="px-2.5 font-medium text-right">체결금액 (KRW)</th>
              </tr>
            </thead>
            <tbody>
              {visibleTrades.map((tick) => {
                const isBuy = tick.ask_bid === 'BID';
                const timeTitle = `${formatClock(tick.trade_at_utc, { year: true, zone: true })} (${formatUtcDetail(tick.trade_at_utc)})`;
                return (
                  <tr
                    key={`${tick.sequential_id}-${tick.trade_at_utc}`}
                    data-testid="trade-tick-row"
                    className="h-8 border-b border-[var(--border)] align-middle"
                  >
                    <td
                      className="px-2.5 num text-caption text-[var(--muted-foreground)] whitespace-nowrap"
                      title={timeTitle}
                    >
                      {formatKstHms(tick.trade_at_utc)}
                    </td>
                    <td className="px-2 whitespace-nowrap">
                      <span
                        className={`inline-flex items-center px-1.5 py-0.5 rounded text-caption font-medium ${
                          isBuy ? 'chip-dir-buy' : 'chip-dir-sell'
                        }`}
                      >
                        {isBuy ? '매수' : '매도'}
                      </span>
                    </td>
                    <td
                      className={`px-2 num text-right whitespace-nowrap font-medium ${
                        isBuy ? 'text-[var(--dir-up)]' : 'text-[var(--dir-down)]'
                      }`}
                      title={tick.trade_price}
                    >
                      {formatExactDecimalNoSymbol(tick.trade_price)}
                    </td>
                    <td
                      className="px-2 num text-right whitespace-nowrap text-[var(--foreground)]"
                      title={tick.trade_volume}
                    >
                      {formatQty(tick.trade_volume, { maxDecimals: 6 })}
                    </td>
                    <td
                      className="px-2.5 num text-right whitespace-nowrap text-[var(--muted-foreground)]"
                      title={tick.notional_krw}
                    >
                      {formatKrw(tick.notional_krw, { decimals: 0, includeSymbol: false })}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
