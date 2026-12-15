import Decimal from 'decimal.js';
import type {
  MarketCatalogSnapshotDto,
  MarketCautionFlagsDto,
  MarketMicrostructureQueryDto,
  MarketMicrostructureSnapshotDto,
  MicrostructureDataSourceDto,
  OrderbookSnapshotDto,
  OrderbookUnitDto,
  UpbitKrwMarketEntryDto,
} from '@/lib/api';
import {
  compareDecimalStrings,
  formatClock,
  formatPrice,
  formatUtcDetail,
  parseDecimal,
  UNAVAILABLE_PLACEHOLDER,
} from '@/lib/decimal';

export const DEFAULT_MARKETS = ['KRW-BTC', 'KRW-ETH', 'KRW-XRP', 'KRW-SOL', 'KRW-DOGE'] as const;
export const DEFAULT_MAX_ORDERBOOK_AGE_SECONDS = 15;
export const MAX_TRADE_ROWS = 40;
export const CATALOG_FETCH_LIMIT = 300;
export const MAX_VISIBLE_CATALOG_ROWS = 100;

export interface MarketOrderbookRiskGuard {
  maxSpreadBps?: number | null;
  maxEstimatedSlippageBps?: number | null;
  maxOrderbookAgeSeconds?: number | null;
}

export interface SharePercents {
  firstPct: string;
  secondPct: string;
  firstWidth: number;
  secondWidth: number;
}

export interface OrderbookStaleness {
  isStale: boolean;
  ageSeconds: number | null;
}

export interface SourceBadgeMeta {
  tone: 'ok' | 'info' | 'muted';
  glyph: 'ok' | 'progress' | 'off';
  label: string;
  title: string;
}

export interface TradeIntensityDisplay {
  text: string;
  title: string;
  toneClass: string;
  isNullFallback: boolean;
}

export interface PreparedOrderbookLevels {
  asks: OrderbookUnitDto[];
  bids: OrderbookUnitDto[];
  maxSize: Decimal | null;
}

const KST_HMS = new Intl.DateTimeFormat('en-GB', {
  timeZone: 'Asia/Seoul',
  hourCycle: 'h23',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
});

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isOrderbookSnapshotRecord(value: unknown): boolean {
  return isRecord(value) && typeof value.market === 'string' && Array.isArray(value.units);
}

function isCatalogItemRecord(value: unknown): boolean {
  return (
    isRecord(value) &&
    typeof value.market === 'string' &&
    typeof value.korean_name === 'string' &&
    typeof value.english_name === 'string' &&
    typeof value.investment_warning === 'boolean'
  );
}

export function isMarketMicrostructureSnapshot(
  data: unknown,
): data is MarketMicrostructureSnapshotDto {
  if (!isRecord(data)) return false;
  if (typeof data.market !== 'string' || typeof data.evaluated_at_utc !== 'string') return false;
  if (!Array.isArray(data.recent_trades)) return false;
  if (!isRecord(data.trade_summary) || typeof data.trade_summary.tick_count !== 'number') {
    return false;
  }
  if (
    data.orderbook !== undefined &&
    data.orderbook !== null &&
    !isOrderbookSnapshotRecord(data.orderbook)
  ) {
    return false;
  }
  return true;
}

export function isMarketCatalogSnapshot(data: unknown): data is MarketCatalogSnapshotDto {
  if (!isRecord(data)) return false;
  if (typeof data.observed_at_utc !== 'string' || typeof data.total_krw_markets !== 'number') {
    return false;
  }
  return Array.isArray(data.items) && data.items.every(isCatalogItemRecord);
}

export function parsePositiveNotional(raw: string | null | undefined): string | undefined {
  if (!raw) return undefined;
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  const parsed = parseDecimal(trimmed);
  return parsed && parsed.gt(0) ? trimmed : undefined;
}

export function normalizeDirectKrwMarket(raw: string): string | null {
  const trimmed = raw.trim().toUpperCase();
  if (!trimmed) return null;
  if (/^KRW-[A-Z0-9]{1,15}$/.test(trimmed)) {
    return trimmed;
  }
  if (/^[A-Z0-9]{2,15}$/.test(trimmed)) {
    return `KRW-${trimmed}`;
  }
  return null;
}

export function activeCautionLabels(caution: MarketCautionFlagsDto | null | undefined): string[] {
  if (!caution) return [];
  const labels: string[] = [];
  if (caution.price_fluctuations) labels.push('가격 급등락');
  if (caution.trading_volume_soaring) labels.push('거래량 급등');
  if (caution.deposit_amount_soaring) labels.push('입금량 급등');
  if (caution.global_price_differences) labels.push('글로벌 시세 차이');
  if (caution.concentration_of_small_accounts) labels.push('소수 계정 집중');
  return labels;
}

export function matchesMarketSearch(entry: UpbitKrwMarketEntryDto, rawQuery: string): boolean {
  const needle = rawQuery.trim().toLowerCase();
  if (!needle) return true;
  const baseSymbol = entry.market.replace(/^KRW-/i, '').toLowerCase();
  return (
    entry.market.toLowerCase().includes(needle) ||
    baseSymbol.includes(needle) ||
    entry.korean_name.toLowerCase().includes(needle) ||
    entry.english_name.toLowerCase().includes(needle)
  );
}

export function formatKstHms(iso: string | null | undefined): string {
  if (!iso) return UNAVAILABLE_PLACEHOLDER;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return KST_HMS.format(date);
}

export function formatExactDecimalNoSymbol(value: string | null | undefined): string {
  const formatted = formatPrice(value);
  return formatted.startsWith('₩') ? formatted.slice(1) : formatted;
}

export function prepareOrderbookLevels(
  orderbook: OrderbookSnapshotDto | null | undefined,
  levelDepth: 10 | 15,
): PreparedOrderbookLevels {
  if (!orderbook || orderbook.units.length === 0) {
    return { asks: [], bids: [], maxSize: null };
  }
  const sliced = orderbook.units.slice(0, levelDepth);
  const asks = [...sliced].sort((a, b) => compareDecimalStrings(a.ask_price, b.ask_price, 'desc'));
  const bids = [...sliced].sort((a, b) => compareDecimalStrings(a.bid_price, b.bid_price, 'desc'));

  let maxSize: Decimal | null = null;
  for (const unit of sliced) {
    const askSize = parseDecimal(unit.ask_size);
    const bidSize = parseDecimal(unit.bid_size);
    if (askSize && (!maxSize || askSize.gt(maxSize))) maxSize = askSize;
    if (bidSize && (!maxSize || bidSize.gt(maxSize))) maxSize = bidSize;
  }
  return { asks, bids, maxSize };
}

export function computeDepthPercent(sizeStr: string, maxSize: Decimal | null): number {
  if (!maxSize || maxSize.lte(0)) return 0;
  const parsed = parseDecimal(sizeStr);
  if (!parsed || parsed.lte(0)) return 0;
  const pct = parsed.div(maxSize).mul(100);
  if (pct.lt(0)) return 0;
  if (pct.gt(100)) return 100;
  return Number(pct.toFixed(2));
}

export function computeSharePercents(
  firstStr: string | null | undefined,
  secondStr: string | null | undefined,
): SharePercents | null {
  const first = parseDecimal(firstStr);
  const second = parseDecimal(secondStr);
  if (!first || !second) return null;
  const total = first.plus(second);
  if (total.lte(0)) return null;
  const firstRatio = first.div(total).mul(100);
  const secondRatio = new Decimal(100).minus(firstRatio);
  const clampedFirst = Decimal.min(new Decimal(100), Decimal.max(new Decimal(0), firstRatio));
  const clampedSecond = Decimal.min(new Decimal(100), Decimal.max(new Decimal(0), secondRatio));
  return {
    firstPct: clampedFirst.toFixed(1),
    secondPct: clampedSecond.toFixed(1),
    firstWidth: Number(clampedFirst.toFixed(2)),
    secondWidth: Number(clampedSecond.toFixed(2)),
  };
}

export function computeOrderbookStaleness(
  evaluatedAtUtc: string | null | undefined,
  providerAtUtc: string | null | undefined,
  maxAgeSeconds: number,
): OrderbookStaleness {
  if (!evaluatedAtUtc || !providerAtUtc) {
    return { isStale: false, ageSeconds: null };
  }
  const evalMs = Date.parse(evaluatedAtUtc);
  const provMs = Date.parse(providerAtUtc);
  if (!Number.isFinite(evalMs) || !Number.isFinite(provMs)) {
    return { isStale: false, ageSeconds: null };
  }
  const ageSec = Math.max(0, (evalMs - provMs) / 1000);
  return {
    isStale: ageSec > maxAgeSeconds,
    ageSeconds: Math.round(ageSec),
  };
}

export function sourceBadgeMeta(
  source: MicrostructureDataSourceDto | null | undefined,
): SourceBadgeMeta {
  if (source === 'REALTIME_WEBSOCKET') {
    return {
      tone: 'ok',
      glyph: 'ok',
      label: '실시간 WS',
      title: 'Upbit 실시간 WebSocket 스트림 수신',
    };
  }
  if (source === 'REST_SNAPSHOT') {
    return {
      tone: 'info',
      glyph: 'progress',
      label: 'REST 스냅샷',
      title: 'Upbit 공개 REST API 스냅샷 조회',
    };
  }
  return {
    tone: 'muted',
    glyph: 'off',
    label: '수신 대기',
    title: '호가 또는 체결 원천이 아직 수신되지 않았습니다',
  };
}

export function formatTradeIntensity(raw: string | null | undefined): TradeIntensityDisplay {
  const parsed = parseDecimal(raw);
  if (parsed === null) {
    return {
      text: '— (매도체결 없음)',
      title: '매도 체결량이 0이어서 체결강도를 산출하지 않습니다',
      toneClass: 'text-[var(--muted-foreground)]',
      isNullFallback: true,
    };
  }
  const toneClass = parsed.gt(100)
    ? 'text-[var(--dir-up)]'
    : parsed.lt(100)
      ? 'text-[var(--dir-down)]'
      : 'text-[var(--foreground)]';
  return {
    text: `${parsed.toFixed(1)}%`,
    title: raw ?? parsed.toFixed(),
    toneClass,
    isNullFallback: false,
  };
}

export function buildMicrostructureQueryParams(
  market: string,
  levelDepth: 10 | 15,
  estimateNotionalKrw: string | undefined,
): MarketMicrostructureQueryDto {
  return {
    market,
    source: 'realtime_or_rest',
    orderbook_levels: levelDepth,
    trade_limit: MAX_TRADE_ROWS,
    ...(estimateNotionalKrw
      ? { estimate_side: 'BID' as const, estimate_notional_krw: estimateNotionalKrw }
      : {}),
  };
}

export function formatObservedClockTitle(observedIso: string | null): string {
  return observedIso
    ? `관측: ${formatClock(observedIso, { year: true, zone: true })} (${formatUtcDetail(observedIso)})`
    : '아직 관측 시각이 수신되지 않았습니다';
}

export function formatQueryErrorMessage(error: unknown): string | null {
  if (error instanceof Error) return error.message;
  return error ? String(error) : null;
}
