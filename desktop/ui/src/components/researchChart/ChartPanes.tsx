import type { RefObject } from 'react';
import type { CandleRecord, EquityChartPoint } from '@/lib/contracts';
import { formatPrice } from '@/lib/decimal';

/** The frames the chart panes draw into, each with its title strip, and the licence notice under them. */

/**
 * The notice the library ships in its own header (v5.3.0), word for word, with the year it states.
 * The licence also asks for a link to the creator; the URL is printed as selectable text so it
 * does not depend on a link opening inside the desktop webview.
 */
const TRADINGVIEW_NOTICE = 'TradingView Lightweight Charts™ Copyright (c) 2026 TradingView, Inc.';
const TRADINGVIEW_URL = 'https://www.tradingview.com/';

export function ChartAttribution() {
  return (
    <p data-testid="chart-attribution" className="shrink-0 text-right text-caption text-[var(--meta)] select-text">
      {TRADINGVIEW_NOTICE} ·{' '}
      <a
        href={TRADINGVIEW_URL}
        target="_blank"
        rel="noopener noreferrer"
        className="underline hover:text-[var(--foreground)] select-text"
      >
        {TRADINGVIEW_URL}
      </a>
    </p>
  );
}

/** The price pane: candles or the mark-price fallback, with the fill tooltip over it. */
export function PricePane({
  priceOnly,
  paneTitle,
  candleCount,
  markCount,
  lastClose,
  containerRef,
  tipRef,
}: {
  priceOnly: boolean;
  paneTitle: string | undefined;
  candleCount: number;
  markCount: number;
  lastClose: CandleRecord['close'] | undefined;
  containerRef: RefObject<HTMLDivElement | null>;
  tipRef: RefObject<HTMLDivElement | null>;
}) {
  return (
        <div className="flex-[5] min-h-0 flex flex-col rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
          <div className="shrink-0 px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between gap-3">
            {priceOnly ? (
              <>
              <span className="num truncate">
                {paneTitle ?? `봉 ${candleCount}개`}
                {lastClose !== undefined ? ` · 마지막 완료 봉 종가 ${formatPrice(lastClose)}` : ''}
              </span>
              <span className="shrink-0">시간축 KST · 가격 원</span>
              </>
            ) : (
              <>
                <span className="truncate">
                  {candleCount > 0
                    ? '가격 (원) · 캔들 · 지표 오버레이 · 확정 체결/차단 마커'
                    : '마크 가격 (원) · EMA 오버레이 · 확정 체결/차단 마커'}
                </span>
                <span className="num shrink-0">
                  {lastClose !== undefined ? `마지막 종가 ${formatPrice(lastClose)} · ` : ''}
                  {candleCount > 0 ? `${candleCount} bars` : `${markCount} marks`}
                </span>
              </>
            )}
          </div>
          <div className="relative flex-1 min-h-[120px] flex">
            <div ref={containerRef} className="w-full flex-1 min-h-[120px]" />
            <div
              ref={tipRef}
              role="status"
              style={{ display: 'none' }}
              className="pointer-events-none absolute z-10 num text-caption rounded border border-[var(--border-strong)] bg-[var(--elevated)] px-2 py-1 text-[var(--foreground)]"
            />
          </div>
        </div>
  );
}

export function EquityPane({
  lastEquity,
  markCount,
  balanceMasked,
  containerRef,
}: {
  lastEquity: EquityChartPoint['equity'] | undefined;
  markCount: number;
  balanceMasked: boolean;
  containerRef: RefObject<HTMLDivElement | null>;
}) {
  return (
        <div className="flex-[3] min-h-0 flex flex-col rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
          <div className="shrink-0 px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between gap-3">
            <span className="truncate">자산 곡선 (원) — 단일 불변 실행/모델 전용 (타 기간·타 마켓 병합 없음)</span>
            <span className="num shrink-0">
              {lastEquity !== undefined ? `마지막 ${formatPrice(lastEquity, { masked: balanceMasked })} · ` : ''}
              {markCount} marks
            </span>
          </div>
          <div ref={containerRef} className="w-full flex-1 min-h-[90px]" />
        </div>
  );
}

export function DrawdownPane({ containerRef }: { containerRef: RefObject<HTMLDivElement | null> }) {
  return (
        <div className="flex-[2] min-h-0 flex flex-col rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
          <div className="shrink-0 px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between">
            <span>낙폭 (%)</span>
            <span className="num">시간축 동기화</span>
          </div>
          <div ref={containerRef} className="w-full flex-1 min-h-[70px]" />
        </div>
  );
}
