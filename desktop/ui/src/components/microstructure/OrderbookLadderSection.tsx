import { useMemo } from 'react';
import Decimal from 'decimal.js';
import type { OrderbookLiquidityEstimateDto, OrderbookSnapshotDto } from '@/lib/api';
import {
  formatBps,
  formatPercentFromRatio,
  formatPrice,
  formatQty,
  parseDecimal,
} from '@/lib/decimal';
import { StatusBadge } from '@/components/ui/StatusBadge';
import {
  computeDepthPercent,
  computeSharePercents,
  formatExactDecimalNoSymbol,
  prepareOrderbookLevels,
  type MarketOrderbookRiskGuard,
} from './microstructureModel';

export interface OrderbookLadderSectionProps {
  orderbook: OrderbookSnapshotDto | null | undefined;
  liquidityEstimate: OrderbookLiquidityEstimateDto | null | undefined;
  riskGuard: MarketOrderbookRiskGuard | null | undefined;
  levelDepth: 10 | 15;
}

interface OrderbookLadderRowProps {
  side: 'ask' | 'bid';
  price: string;
  size: string;
  isBest: boolean;
  depthPct: number;
}

function OrderbookLadderRow({ side, price, size, isBest, depthPct }: OrderbookLadderRowProps) {
  const isAsk = side === 'ask';
  const colorClass = isAsk ? 'text-[var(--dir-down)]' : 'text-[var(--dir-up)]';
  const barClass = isAsk ? 'ob-ask-bar' : 'ob-bid-bar';

  return (
    <div
      data-testid={isAsk ? 'orderbook-ask-row' : 'orderbook-bid-row'}
      data-best={isBest ? 'true' : 'false'}
      className={`grid grid-cols-[64px_1fr_1fr] items-center h-7 px-3 text-body ${
        isBest ? 'bg-[var(--content)] font-semibold' : ''
      }`}
    >
      <div className="flex items-center gap-1 min-w-0">
        <span className={`text-caption font-medium ${colorClass}`}>{isAsk ? '매도' : '매수'}</span>
        {isBest ? (
          <span
            className="text-caption text-[var(--meta)]"
            title={isAsk ? '최우선 매도호가' : '최우선 매수호가'}
          >
            1
          </span>
        ) : null}
      </div>
      <div className={`num text-right truncate ${colorClass}`} title={price}>
        {formatExactDecimalNoSymbol(price)}
      </div>
      <div className="relative flex items-center justify-end h-full pl-2 overflow-hidden">
        <span
          aria-hidden="true"
          className={`${barClass} absolute right-0 top-0.5 bottom-0.5 rounded-sm pointer-events-none`}
          style={{ width: `${depthPct}%` }}
        />
        <span className="relative num text-right text-[var(--foreground)] truncate" title={size}>
          {formatQty(size, { maxDecimals: 6 })}
        </span>
      </div>
    </div>
  );
}

function SpreadGuardStrip({
  orderbook,
  liquidityEstimate,
  riskGuard,
}: {
  orderbook: OrderbookSnapshotDto;
  liquidityEstimate: OrderbookLiquidityEstimateDto | null | undefined;
  riskGuard: MarketOrderbookRiskGuard | null | undefined;
}) {
  const spreadBpsDecimal = parseDecimal(orderbook.spread_bps);
  const spreadLimit =
    riskGuard?.maxSpreadBps !== null && riskGuard?.maxSpreadBps !== undefined
      ? new Decimal(riskGuard.maxSpreadBps)
      : null;
  const spreadExceeded =
    spreadBpsDecimal !== null && spreadLimit !== null ? spreadBpsDecimal.gt(spreadLimit) : false;

  const slippageBpsDecimal = parseDecimal(liquidityEstimate?.estimated_slippage_vs_top_bps);
  const slippageLimit =
    riskGuard?.maxEstimatedSlippageBps !== null && riskGuard?.maxEstimatedSlippageBps !== undefined
      ? new Decimal(riskGuard.maxEstimatedSlippageBps)
      : null;
  const slippageExceeded =
    slippageBpsDecimal !== null && slippageLimit !== null
      ? slippageBpsDecimal.gt(slippageLimit)
      : false;

  return (
    <div
      data-testid="orderbook-spread-strip"
      className="px-3 py-2 bg-[var(--elevated)] border-y border-[var(--border)] space-y-1.5"
    >
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 text-caption">
        <div className="flex items-center gap-2">
          <span className="text-[var(--meta)]">스프레드</span>
          <span className="num font-semibold text-[var(--foreground)]" title={orderbook.spread_krw}>
            {formatPrice(orderbook.spread_krw)}
          </span>
          <span className="num text-[var(--muted-foreground)]" title={orderbook.spread_bps}>
            ({formatBps(orderbook.spread_bps)})
          </span>
        </div>
        <div className="flex items-center gap-1.5">
          <span className="text-[var(--meta)]">중간가</span>
          <span
            className="num font-semibold text-[var(--foreground)]"
            title={orderbook.mid_price_krw}
          >
            {formatPrice(orderbook.mid_price_krw)}
          </span>
        </div>
      </div>

      {spreadLimit !== null ? (
        <div
          className="flex flex-wrap items-center justify-between gap-2 text-caption"
          data-testid="spread-guard-status"
        >
          <StatusBadge
            tone={spreadExceeded ? 'err' : 'ok'}
            glyph={spreadExceeded ? 'blocked' : 'ok'}
            mono={false}
          >
            {spreadExceeded ? '스프레드 한도 초과 — 진입 차단' : '스프레드 한도 이내'}
          </StatusBadge>
          <span className="num text-[var(--meta)]">한도 {riskGuard?.maxSpreadBps} bps</span>
        </div>
      ) : null}

      {liquidityEstimate ? (
        <div
          data-testid="liquidity-estimate-strip"
          className="pt-1 border-t border-[var(--border)] flex flex-wrap items-center justify-between gap-2 text-caption"
        >
          <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5">
            <span className="text-[var(--meta)]">
              {liquidityEstimate.side === 'BID' ? '매수 예상 VWAP' : '매도 예상 VWAP'}
            </span>
            <span
              className="num font-medium text-[var(--foreground)]"
              title={liquidityEstimate.estimated_vwap_krw ?? '미산출'}
            >
              {formatPrice(liquidityEstimate.estimated_vwap_krw)}
            </span>
            <span
              className="num text-[var(--muted-foreground)]"
              title={liquidityEstimate.estimated_slippage_vs_top_bps ?? '미산출'}
            >
              슬리피지 {formatBps(liquidityEstimate.estimated_slippage_vs_top_bps)}
            </span>
            <span className="num text-[var(--meta)]">
              {liquidityEstimate.levels_consumed}호가 소진
            </span>
          </div>
          <div className="flex items-center gap-1.5">
            {!liquidityEstimate.fully_fillable ? (
              <StatusBadge tone="err" glyph="blocked" mono={false}>
                호가 깊이 부족 — 전량 체결 불가
              </StatusBadge>
            ) : slippageLimit !== null ? (
              <StatusBadge
                tone={slippageExceeded ? 'err' : 'ok'}
                glyph={slippageExceeded ? 'blocked' : 'ok'}
                mono={false}
              >
                {slippageExceeded ? '슬리피지 한도 초과 — 진입 차단' : '슬리피지 한도 이내'}
              </StatusBadge>
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}

function OrderbookImbalanceFooter({ orderbook }: { orderbook: OrderbookSnapshotDto }) {
  const imbalanceShares = computeSharePercents(orderbook.total_ask_size, orderbook.total_bid_size);
  const imbalanceParsed = parseDecimal(orderbook.imbalance_ratio);
  const imbalanceText =
    imbalanceParsed !== null
      ? formatPercentFromRatio(imbalanceParsed, { signed: true, decimals: 2 })
      : '— (미산출)';
  const imbalanceColor =
    imbalanceParsed === null
      ? 'text-[var(--muted-foreground)]'
      : imbalanceParsed.gt(0)
        ? 'text-[var(--dir-up)]'
        : imbalanceParsed.lt(0)
          ? 'text-[var(--dir-down)]'
          : 'text-[var(--foreground)]';

  return (
    <div
      data-testid="orderbook-imbalance-footer"
      className="px-3 py-2 bg-[var(--content)] border-t border-[var(--border)] space-y-1.5 text-caption"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5">
          <span className="text-[var(--meta)]">총 매도잔량</span>
          <span className="num font-medium text-[var(--dir-down)]" title={orderbook.total_ask_size}>
            {formatQty(orderbook.total_ask_size, { maxDecimals: 4 })}
          </span>
        </div>
        <div className="flex items-center gap-1.5">
          <span className="text-[var(--meta)]">호가 불균형</span>
          <span
            className={`num font-semibold ${imbalanceColor}`}
            title={orderbook.imbalance_ratio ?? '미산출'}
          >
            {imbalanceText}
          </span>
        </div>
        <div className="flex items-center gap-1.5">
          <span className="text-[var(--meta)]">총 매수잔량</span>
          <span className="num font-medium text-[var(--dir-up)]" title={orderbook.total_bid_size}>
            {formatQty(orderbook.total_bid_size, { maxDecimals: 4 })}
          </span>
        </div>
      </div>
      <div
        className="h-1.5 w-full rounded bg-[var(--elevated)] overflow-hidden flex"
        aria-label={
          imbalanceShares
            ? `매도잔량 ${imbalanceShares.firstPct}%, 매수잔량 ${imbalanceShares.secondPct}%`
            : '총 호가 잔량 비중 미산출'
        }
      >
        {imbalanceShares ? (
          <>
            <div
              className="h-full bg-[var(--dir-down)]"
              style={{ width: `${imbalanceShares.firstWidth}%` }}
            />
            <div
              className="h-full bg-[var(--dir-up)]"
              style={{ width: `${imbalanceShares.secondWidth}%` }}
            />
          </>
        ) : null}
      </div>
    </div>
  );
}

export function OrderbookLadderSection({
  orderbook,
  liquidityEstimate,
  riskGuard,
  levelDepth,
}: OrderbookLadderSectionProps) {
  const { asks, bids, maxSize } = useMemo(
    () => prepareOrderbookLevels(orderbook, levelDepth),
    [orderbook, levelDepth],
  );

  if (!orderbook || orderbook.units.length === 0) {
    return (
      <div className="p-4 text-center space-y-1.5" data-testid="orderbook-empty">
        <div className="text-body font-medium text-[var(--foreground)]">호가 데이터가 없습니다</div>
        <p className="text-caption text-[var(--muted-foreground)]">
          Upbit 호가 스냅샷이 수신되면 매도·매수 호가와 스프레드가 이곳에 표시됩니다.
        </p>
      </div>
    );
  }

  return (
    <div className="flex flex-col min-w-0" data-testid="orderbook-pane">
      <div className="grid grid-cols-[64px_1fr_1fr] items-center h-8 px-3 bg-[var(--elevated)] border-b border-[var(--border)] text-caption text-[var(--meta)]">
        <span>구분</span>
        <span className="text-right">호가 (KRW)</span>
        <span className="text-right">잔량</span>
      </div>

      <div data-testid="orderbook-asks" className="divide-y divide-[var(--border)]">
        {asks.map((unit, index) => (
          <OrderbookLadderRow
            key={`ask-${unit.ask_price}-${index}`}
            side="ask"
            price={unit.ask_price}
            size={unit.ask_size}
            isBest={index === asks.length - 1}
            depthPct={computeDepthPercent(unit.ask_size, maxSize)}
          />
        ))}
      </div>

      <SpreadGuardStrip
        orderbook={orderbook}
        liquidityEstimate={liquidityEstimate}
        riskGuard={riskGuard}
      />

      <div data-testid="orderbook-bids" className="divide-y divide-[var(--border)]">
        {bids.map((unit, index) => (
          <OrderbookLadderRow
            key={`bid-${unit.bid_price}-${index}`}
            side="bid"
            price={unit.bid_price}
            size={unit.bid_size}
            isBest={index === 0}
            depthPct={computeDepthPercent(unit.bid_size, maxSize)}
          />
        ))}
      </div>

      <OrderbookImbalanceFooter orderbook={orderbook} />
    </div>
  );
}
