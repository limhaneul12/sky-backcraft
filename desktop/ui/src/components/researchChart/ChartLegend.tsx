import { formatAge, useNow } from '@/components/ui/RelativeTime';
import { formatPrice, formatQty } from '@/lib/decimal';

function LegendArrow({ up }: { up: boolean }) {
  return (
    <svg aria-hidden="true" width="10" height="10" viewBox="0 0 10 10" style={{ color: up ? 'var(--dir-up)' : 'var(--dir-down)' }}>
      <path d={up ? 'M5 1 L9 8 L1 8 Z' : 'M5 9 L9 2 L1 2 Z'} fill="currentColor" />
    </svg>
  );
}

/** Legend: what each colour on the price pane means, drawn once. */
export function ChartLegend({
  hasCandles,
  showMarkers,
  hasPnlLabel,
  hasIncomplete,
  positionNote,
  position,
  entryPrice,
  stopPrice,
  balanceMasked,
  quantityUnit,
  showEma,
  lastPrice,
  lastPriceNumber,
  lastPriceAtMs,
  priceOnly,
}: {
  hasCandles: boolean;
  showMarkers: boolean;
  hasPnlLabel: boolean;
  hasIncomplete: boolean;
  positionNote: string | null;
  position: { quantity: string; avgEntryPrice: string; stopPrice?: string | null } | null;
  entryPrice: number | null;
  stopPrice: number | null;
  balanceMasked: boolean;
  quantityUnit: string;
  showEma: boolean;
  lastPrice: string | null;
  lastPriceNumber: number | null;
  lastPriceAtMs: number | null;
  priceOnly: boolean;
}) {
  return (
        <ul aria-label="차트 범례" className="shrink-0 flex flex-wrap items-center gap-x-4 gap-y-1 px-1 text-caption text-[var(--muted-foreground)]">
          {hasCandles ? (
          <li className="inline-flex items-center gap-1.5">
            <span aria-hidden="true" className="inline-flex gap-px">
              <span className="inline-block w-1.5 h-3 rounded-[1px]" style={{ background: 'var(--dir-up)' }} />
              <span className="inline-block w-1.5 h-3 rounded-[1px]" style={{ background: 'var(--dir-down)' }} />
            </span>
            상승 · 하락 봉
          </li>
          ) : null}
          {showMarkers ? (
            <>
              <li className="inline-flex items-center gap-1.5">
                <LegendArrow up />
                매수 (봉 아래)
              </li>
              <li className="inline-flex items-center gap-1.5">
                <LegendArrow up={false} />
                매도 (봉 위)
              </li>
            </>
          ) : null}
          {hasPnlLabel ? <li>+/− 금액 = 한 거래(진입~청산) 전체의 실현 손익, 수수료 반영</li> : null}
          {hasIncomplete && hasCandles ? (
            <li className="inline-flex items-center gap-1.5">
              <span aria-hidden="true" className="inline-block w-2 h-3 rounded-[1px] border border-[var(--muted-foreground)]" />
              진행 중인 봉 (속이 빈 봉)
            </li>
          ) : null}
          {positionNote ? (
            <li className="inline-flex items-center gap-1.5 text-[var(--unknown)]" data-testid="chart-position-note">
              <span aria-hidden="true" className="font-semibold">?</span>
              {positionNote}
            </li>
          ) : null}
          {position && entryPrice !== null ? (
            <li className="inline-flex items-center gap-1.5">
              <span aria-hidden="true" className="inline-block w-4 border-t border-[var(--primary)]" />
              <span className="num">
                진입 평균가 {formatPrice(position.avgEntryPrice)} · {formatQty(position.quantity, { masked: balanceMasked })}
                {quantityUnit ? ` ${quantityUnit}` : ''}
              </span>
            </li>
          ) : null}
          {position?.stopPrice && stopPrice !== null ? (
            <li className="inline-flex items-center gap-1.5">
              <span aria-hidden="true" className="inline-block w-4 border-t border-[var(--warn)]" />
              <span className="num">손절 기준 {formatPrice(position.stopPrice)}</span>
            </li>
          ) : null}
          {showEma ? (
            <>
              <li className="inline-flex items-center gap-1.5">
                <span aria-hidden="true" className="inline-block w-4 h-0.5 bg-[var(--primary)]" />
                EMA 20
              </li>
              <li className="inline-flex items-center gap-1.5">
                <span aria-hidden="true" className="inline-block w-4 h-0.5 bg-[var(--unknown)]" />
                EMA 60
              </li>
            </>
          ) : null}
          {lastPriceNumber !== null ? (
            <li className="inline-flex items-center gap-1.5">
              <span aria-hidden="true" className="inline-block w-4 border-t border-dashed border-[var(--foreground)]" />
              현재가 {formatPrice(lastPrice)}
              {lastPriceAtMs !== null ? <TradeAge atMs={lastPriceAtMs} /> : null}
            </li>
          ) : null}
          {priceOnly ? null : <li className="ml-auto">시간축 KST · 가격 단위 원</li>}
        </ul>
  );
}

/** "· 마지막 체결 N분 전", only once the last trade is over a minute old. */
function TradeAge({ atMs }: { atMs: number }) {
  const now = useNow(5_000);
  return now - atMs > 60_000 ? <span className="text-[var(--muted-foreground)]">· 마지막 체결 {formatAge(Math.floor((now - atMs) / 1000))}</span> : null;
}
