import Decimal from 'decimal.js';

/**
 * Canned paper and chart data for `fixtures.html` only. It is shaped to hit the cases a real
 * book produces: a long strategy name, five markets in one session, a 300-candle m1 chart with fills
 * both inside and before the candle range, a policy whose head moved past the session's revision,
 * and a session that has no candle yet. Nothing here is read by the product.
 */
/** The fixture's clock: the real minute the page loaded, so running sessions read seconds old and ended ones stay in the past. */
export const NOW = Math.floor(Date.now() / 60_000) * 60_000;
export const iso = (offsetMin: number) => new Date(NOW + offsetMin * 60_000).toISOString();

const KST_MS = 9 * 3_600_000;
/** The KST calendar date `days` days from today, and that day's start and the KST minute of day at `NOW`. */
export const kstDate = (days: number) => new Date(NOW + KST_MS + days * 86_400_000).toISOString().slice(0, 10);
export const kstDayStart = (days: number) => Date.parse(`${kstDate(days)}T00:00:00+09:00`);
export const kstMinuteNow = () => Math.floor(((NOW + KST_MS) % 86_400_000) / 60_000);

export type FixtureInterval = 'm1' | 'm5' | 'm15';
const STEP_MIN: Record<FixtureInterval, number> = { m1: 1, m5: 5, m15: 15 };
export const INTERVAL_KO: Record<FixtureInterval, string> = { m1: '1분봉', m5: '5분봉', m15: '15분봉' };

const BASE_PRICE: Record<string, number> = {
  'KRW-BTC': 98_000_000,
  'KRW-ETH': 4_500_000,
  'KRW-XRP': 3_200,
  'KRW-SOL': 280_000,
  'KRW-DOGE': 420,
};
export const basePrice = (market: string) => BASE_PRICE[market] ?? 1_000;
const priceText = (market: string, value: number) => (basePrice(market) < 1_000 ? value.toFixed(1) : String(Math.round(value)));

/** Completed candles ending `endMin` minutes from the fixture's now, oldest first. */
export function makeCandles(market: string, interval: FixtureInterval, count: number, endMin: number) {
  const step = STEP_MIN[interval];
  const base = basePrice(market);
  return Array.from({ length: count }, (_, i) => {
    const level = base * (1 + Math.sin(i / 17) * 0.006 + (i / count) * 0.004);
    const open = level + Math.sin(i * 1.7) * base * 0.0009;
    const close = level + Math.cos(i * 1.3) * base * 0.0009;
    const high = Math.max(open, close) + base * 0.0007;
    const low = Math.min(open, close) - base * 0.0007;
    const closeAt = endMin - (count - 1 - i) * step;
    return {
      market, interval, open_time_utc: iso(closeAt - step), close_time_utc: iso(closeAt),
      open: priceText(market, open), high: priceText(market, high), low: priceText(market, low), close: priceText(market, close),
      volume: '1.2', quote_turnover: '118000000', completed: true,
    };
  });
}

export interface FixtureFill {
  time_utc: string;
  side: 'BUY' | 'SELL';
  price: string;
  quantity: string;
  order_id: string;
}

type Candles = ReturnType<typeof makeCandles>;

/** Fills at the close of the given candle indexes, alternating BUY then SELL. */
export function fillsAtCandles(candles: Candles, indexes: number[], quantity: string, tag: string): FixtureFill[] {
  return indexes.map((index, n) => ({
    time_utc: candles[index]!.close_time_utc, side: n % 2 === 0 ? 'BUY' : 'SELL',
    price: candles[index]!.close, quantity, order_id: `${tag}-in-${n}`,
  }));
}

/** Fills older than the first candle, every `gapMin` minutes before `firstOpenIso`. */
export function fillsBefore(firstOpenIso: string, count: number, gapMin: number, market: string, quantity: string, tag: string): FixtureFill[] {
  const first = Date.parse(firstOpenIso);
  return Array.from({ length: count }, (_, n) => ({
    time_utc: new Date(first - (count - n) * gapMin * 60_000).toISOString(),
    side: n % 2 === 0 ? 'BUY' : 'SELL',
    price: priceText(market, basePrice(market) * (1 + Math.sin(n * 0.9) * 0.004)),
    quantity, order_id: `${tag}-old-${n}`,
  }));
}

export const asMarkers = (fills: FixtureFill[], fee: string | null) =>
  fills.map((fill) => ({ ...fill, fee_krw: fee, text: fill.side === 'BUY' ? '매수' : '매도' }));

/** Spread `count` fill positions evenly across `candleCount` candles. */
export function spreadIndexes(candleCount: number, count: number): number[] {
  return Array.from({ length: count }, (_, n) => Math.floor(((n + 0.5) * candleCount) / count));
}

export const notionalKrw = (price: string, quantity: string) => new Decimal(price).times(quantity).toFixed(0);

// ---- paper sessions -------------------------------------------------------------------------

interface PaperSpec {
  id: string;
  state: 'RUNNING' | 'STOPPED';
  strategy: string;
  policyId: string;
  /** The revision the session was started on. */
  revisionId: string;
  /** The policy's head revision. */
  headRevisionId: string;
  interval: FixtureInterval;
  markets: string[];
  startMin: number;
  stopMin?: number;
  candleCount: number;
  /** Candle indexes (into the charted market) that carry a fill, and how many fills precede the first candle. */
  fillIndexes: number[];
  olderFills: number;
  realized: string;
  unrealized: string;
  held: string;
}

export const PAPER_SPECS: PaperSpec[] = [
  {
    id: 'paper-m1-btc-a1', state: 'RUNNING', strategy: 'S3 RSI 눌림목', policyId: 'policy-s3-rsi', revisionId: 'rev-s3-rsi-r2', headRevisionId: 'rev-s3-rsi-r2',
    interval: 'm1', markets: ['KRW-BTC'], startMin: -420, candleCount: 300, fillIndexes: [35, 80, 130, 175, 225, 270], olderFills: 10,
    realized: '202.076', unrealized: '218.136', held: '0.0004',
  },
  {
    id: 'paper-longname-b2', state: 'RUNNING', strategy: '이더리움 눌림목 반등 후 거래량 확인 진입 및 변동성 확대 시 단계 청산 전략 (실험 3안)', policyId: 'policy-eth-longname', revisionId: 'rev-eth-r2', headRevisionId: 'rev-eth-r4',
    interval: 'm5', markets: ['KRW-ETH'], startMin: -1500, candleCount: 160, fillIndexes: [20, 55, 95, 140], olderFills: 0,
    realized: '-412.9', unrealized: '35.2', held: '0',
  },
  {
    id: 'paper-fresh-c3', state: 'RUNNING', strategy: 'S5 변동성 돌파', policyId: 'policy-s5', revisionId: 'rev-s5-r1', headRevisionId: 'rev-s5-r1',
    interval: 'm1', markets: ['KRW-XRP'], startMin: -3, candleCount: 0, fillIndexes: [], olderFills: 0,
    realized: '0', unrealized: '0', held: '0',
  },
  {
    id: 'paper-multi-d4', state: 'STOPPED', strategy: 'S1 추세 추종 (EMA 정렬)', policyId: 'policy-s1', revisionId: 'rev-s1-r3', headRevisionId: 'rev-s1-r3',
    interval: 'm15', markets: ['KRW-BTC', 'KRW-ETH', 'KRW-XRP', 'KRW-SOL', 'KRW-DOGE'], startMin: -4300, stopMin: -900, candleCount: 120, fillIndexes: [12, 33, 60, 90], olderFills: 0,
    realized: '1530.5', unrealized: '0', held: '0',
  },
  {
    id: 'paper-sol-e5', state: 'STOPPED', strategy: 'S2 돌파 (채널 20/10)', policyId: 'policy-s2', revisionId: 'rev-s2-r1', headRevisionId: 'rev-s2-r1',
    interval: 'm15', markets: ['KRW-SOL'], startMin: -6000, stopMin: -5200, candleCount: 80, fillIndexes: [10, 40], olderFills: 0,
    realized: '-88', unrealized: '0', held: '0',
  },
];

const fillCountOf = (spec: PaperSpec) => spec.fillIndexes.length + spec.olderFills;

/** Answers for the requested market, or the first one, like the real route. */
export function paperChart(sessionId: string, market?: string | null) {
  const spec = PAPER_SPECS.find((s) => s.id === sessionId);
  if (!spec) return null;
  const charted = spec.markets.includes(market ?? '') ? (market as string) : spec.markets[0]!;
  const endMin = spec.stopMin ?? 0;
  const candles = makeCandles(charted, spec.interval, spec.candleCount, endMin);
  const inRange = candles.length > 0 ? fillsAtCandles(candles, spec.fillIndexes, '0.0004', spec.id) : [];
  const older = candles.length > 0 ? fillsBefore(candles[0]!.open_time_utc, spec.olderFills, 12, charted, '0.0004', spec.id) : [];
  return {
    kind: 'PAPER' as const, session_id: spec.id, market: charted, markets: spec.markets, interval: spec.interval, candles,
    markers: asMarkers([...older, ...inRange], '19.6'),
    candles_note_ko: candles.length === 0 ? '세션이 시작된 지 얼마 되지 않아 완료된 봉이 아직 없습니다' : null,
    as_of_utc: iso(endMin),
  };
}

const MARKET_NAMES: Record<string, [string, string]> = {
  'KRW-BTC': ['비트코인', 'Bitcoin'], 'KRW-ETH': ['이더리움', 'Ethereum'], 'KRW-XRP': ['리플', 'XRP'],
  'KRW-SOL': ['솔라나', 'Solana'], 'KRW-DOGE': ['도지코인', 'Dogecoin'],
};

function marketSnapshot(spec: PaperSpec, market: string) {
  const total = new Decimal(45_000).plus(spec.realized).plus(spec.unrealized);
  const stopped = spec.state === 'STOPPED';
  const fills = fillCountOf(spec);
  return {
    market, model_id: `model-${spec.id}-${market}`, initial_cash: '45000', cash_total: total.toFixed(3), cash_free: total.toFixed(3),
    cash_reserved: '0', quantity: spec.held, mark_price: priceText(market, basePrice(market)), equity: total.toFixed(3),
    realized_pnl: spec.realized, unrealized_pnl: spec.unrealized, total_fees: (fills * 19.6).toFixed(1),
    drawdown_amount: '310.4', drawdown_fraction: '0.0068', signal_count: fills * 4, fill_count: fills,
    event_count: fills * 9, last_source_event_at: stopped ? iso(spec.stopMin!) : iso(0),
    last_finalized_candle_at: spec.candleCount > 0 ? iso((spec.stopMin ?? 0) - 1) : null, last_account_mark_at: iso(0), last_heartbeat_at: stopped ? null : iso(0),
    freshness: stopped ? ('OFFLINE' as const) : ('LIVE' as const),
    verification: { status: 'PASS' as const, reason: '' },
  };
}

function paperSession(spec: PaperSpec) {
  return {
    session_id: spec.id, origin_request_id: `req-${spec.id}`, state: spec.state, sequence: 7,
    policy_ref: { policy_id: spec.policyId, revision_id: spec.revisionId, definition_digest: 'd'.repeat(64) },
    decision_interval: spec.interval, execution_resolution: 'm1', mode: 'SIMULATED' as const,
    created_at: iso(spec.startMin), started_at: iso(spec.startMin), paused_at: null,
    stopped_at: spec.stopMin !== undefined ? iso(spec.stopMin) : null,
    last_evaluated_at: spec.candleCount > 0 ? iso(spec.stopMin ?? -1) : null,
    event_count: fillCountOf(spec) * 9, markets: spec.markets.map((market) => marketSnapshot(spec, market)),
  };
}

export function paperOverview() {
  const running = PAPER_SPECS.filter((spec) => spec.state === 'RUNNING').length;
  return {
    active_count: running,
    stopped_count: PAPER_SPECS.length - running,
    ws_banner: {
      tone: 'ok', pulse: true, headline_ko: '업비트 WebSocket 실시간 수신 중', events_last_60s: 1240,
      last_received_at_utc: new Date().toISOString(), recovery_pages_scanned: null, recovery_page_limit: null,
    },
    recent_reconnects: [],
    sessions: PAPER_SPECS.map((spec) => ({
      session: paperSession(spec),
      strategy_name: spec.strategy,
      rules_summary: '규칙 2개 · 상태 0개 · 기본 HOLD',
      interval_label_ko: INTERVAL_KO[spec.interval],
      state_label_ko: spec.state === 'RUNNING' ? '진행 중' : '종료',
      state_tone: spec.state === 'RUNNING' ? 'ok' : 'muted',
      market_views: spec.markets.map((market) => ({
        market,
        ws_status_label_ko: spec.state === 'RUNNING' ? '실시간 수신' : '종료',
        ws_status_tone: spec.state === 'RUNNING' ? 'ok' : 'muted',
        return_ratio: spec.state === 'RUNNING' ? '0.0093' : null,
        last_ws_received_at_utc: spec.state === 'RUNNING' ? new Date().toISOString() : null,
        recovery_progress: null,
      })),
    })),
  };
}

/**
 * `revision_id` names an exact revision and wins; without it the policy's head answers. A revision
 * the policy does not have is refused, as the real route does (400 INVALID_CONFIG).
 */
export function policyDetail(policyId: string, revisionId?: string | null) {
  const spec = PAPER_SPECS.find((s) => s.policyId === policyId);
  const known = spec ? [spec.revisionId, spec.headRevisionId] : [`rev-${policyId}-r1`];
  const headId = spec?.headRevisionId ?? known[0]!;
  const revision = revisionId ?? headId;
  if (!known.includes(revision)) throw new Error(`fixture: INVALID_CONFIG revision ${revision} of ${policyId}`);
  const rule = (id: string, comparison: 'LT' | 'GT', value: number, weight: number) => ({
    id,
    condition: {
      op: 'COMPARE' as const, comparison,
      left: { op: 'INDICATOR' as const, id: 'rsi14' }, right: { op: 'CONSTANT' as const, value },
    },
    target: { kind: 'WEIGHT' as const, value: { op: 'CONSTANT' as const, value: weight } },
  });
  return {
    snapshot: {
      reference: { policy_id: policyId, revision_id: revision, definition_digest: 'd'.repeat(64) },
      revision_number: Number(/-r(\d+)$/.exec(revision)?.[1] ?? 1), parent_revision_id: null, family: 'S3', origin: 'USER',
      definition: {
        schema_version: '1', name: spec?.strategy ?? policyId, description: '과매도 구간에서 진입하고 회복되면 청산합니다',
        program: {
          kind: 'RULES',
          program: {
            indicators: [{ id: 'rsi14', indicator: { kind: 'RSI', window: 14 } }],
            states: [],
            rules: [rule('entry_oversold', 'LT', 30, 1), rule('exit_recovered', 'GT', 60, 0)],
            fallback: { kind: 'HOLD' },
            signal_expiry: { kind: 'END_OF_RANGE' },
          },
        },
      },
    },
    request_id: `req-${policyId}`, created_at: iso(-9000),
  };
}

// ---- order book and tape --------------------------------------------------------------------

export function microstructure(market: string) {
  const base = basePrice(market);
  const tick = base >= 1_000_000 ? 1_000 : base >= 100_000 ? 100 : base >= 1_000 ? 1 : 0.1;
  const price = (n: number) => priceText(market, base + n * tick);
  const units = Array.from({ length: 15 }, (_, i) => ({
    ask_price: price(i + 1), bid_price: price(-i), ask_size: (0.4 + ((i * 7) % 5) * 0.31).toFixed(4), bid_size: (0.5 + ((i * 3) % 6) * 0.27).toFixed(4),
  }));
  const trades = Array.from({ length: 24 }, (_, i) => ({
    market, sequential_id: 1_000 + i, trade_at_utc: iso(-i / 20), observed_at_utc: iso(-i / 20),
    trade_price: price(i % 3 === 0 ? 1 : 0), trade_volume: '0.0123', notional_krw: String(Math.round(base * 0.0123)),
    ask_bid: i % 2 === 0 ? ('BID' as const) : ('ASK' as const), change: 'EVEN' as const, change_price: '0', prev_closing_price: price(-2),
    best_ask_price: price(1), best_bid_price: price(0), origin: 'REALTIME_WEBSOCKET',
  }));
  return {
    market, evaluated_at_utc: iso(0), orderbook_source: 'REALTIME_WEBSOCKET' as const, trades_source: 'REALTIME_WEBSOCKET' as const,
    orderbook: {
      market, provider_at_utc: iso(0), observed_at_utc: iso(0), total_ask_size: '9.1', total_bid_size: '9.8',
      best_ask_price: price(1), best_bid_price: price(0), mid_price_krw: price(0), spread_krw: String(tick),
      spread_bps: '1.02', imbalance_ratio: '0.52', units, origin: 'REALTIME_WEBSOCKET',
    },
    recent_trades: trades,
    trade_summary: {
      tick_count: 24, buy_tick_count: 12, sell_tick_count: 12, buy_volume: '0.1476', sell_volume: '0.1476',
      buy_notional_krw: '14465000', sell_notional_krw: '14465000', net_buy_volume: '0', trade_intensity_pct: '104.2', buy_volume_ratio: '0.5',
      window_start_utc: iso(-1.2), window_end_utc: iso(0),
    },
    liquidity_estimate: null,
  };
}

export function marketCatalog() {
  const items = Object.entries(MARKET_NAMES).map(([market, [korean, english]]) => ({
    market, korean_name: korean, english_name: english, investment_warning: false,
    caution: {
      price_fluctuations: false, trading_volume_soaring: false, deposit_amount_soaring: false,
      global_price_differences: false, concentration_of_small_accounts: false,
    },
  }));
  return { observed_at_utc: iso(0), total_krw_markets: items.length, warning_market_count: 0, items, origin: 'REST_SNAPSHOT' };
}
