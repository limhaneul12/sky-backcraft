/* eslint-disable @typescript-eslint/no-explicit-any */
import Decimal from 'decimal.js';
import type { McpDesktopClient } from '@/lib/api';
import { NOW, asMarkers, basePrice, kstDate, kstDayStart, kstMinuteNow, fillsAtCandles, iso, makeCandles, notionalKrw, paperOverview, spreadIndexes, type FixtureInterval } from './paperData';

/**
 * Canned read models for screenshots and design review only (`fixtures.html?data=...`), layered on
 * the base fixture client: the routes it does not know (realtime, policies, runs, storage,
 * datasets, schedules, jobs) are answered here, and the ones it knows get the extra hard rows.
 *
 *  - `hard`    eight live and eight paper sessions, very long strategy names, a multi-market session,
 *              fills outside the candle range, an empty session, a recovering one.
 *  - `stale`   hard, with the account balance, the private feed and the paper websocket long out of date.
 *  - `unknown` hard, with a state code and a feed state the client has no word for.
 *  - `error`   every read fails with a long transport error.
 *  - `empty`   no sessions, no runs, no policies anywhere.
 *  - `nolive`  hard, with the LIVE profit-and-loss book answering "unavailable" and its reason.
 *  - `readfail` hard, with every live-ops read of a session after its first one failing (the poll comes 15 s later).
 *  - `readhang` hard, with every live-ops read of a session after its first one, and every control status read after the first 2 s, never answering until it is aborted.
 *
 * The client only reads, so nothing here can write: every handler returns data or throws.
 */
export type FixtureData = 'default' | 'hard' | 'stale' | 'error' | 'unknown' | 'empty' | 'nolive' | 'readfail' | 'readhang';
export const FIXTURE_DATA: readonly FixtureData[] = ['default', 'hard', 'stale', 'error', 'unknown', 'empty', 'nolive', 'readfail', 'readhang'];

const LONG_NAME = 'S3 RSI 눌림목 변형 — 거래량 확인 후 분할 진입 및 변동성 확대 시 단계 청산 (실험 17안, 파라미터 고원 검증용)';
const UNKNOWN_CODE = 'AWAITING_OWNER_RECONCILIATION_QUORUM_PENDING_REVIEW_X7';
const HASH = 'a3f9c2d17b8e4455a3f9c2d17b8e4455a3f9c2d17b8e4455a3f9c2d17b8e4455';
const POLICY_REF = { policy_id: 'policy-s3-rsi', revision_id: 'rev-s3-rsi-r2', definition_digest: HASH };

const feed = (over: Record<string, unknown> = {}) => ({
  state: 'READY', failure_code: null, connection_count: 1, subscription_count: 6,
  last_received_at_utc: iso(0), last_reconciled_at_utc: iso(-1), reconnect_count: 3, dropped_messages: 0,
  ready_for_decisions: true, readiness_blockers: [],
  subscription_readiness: ['KRW-BTC', 'KRW-ETH', 'KRW-XRP', 'KRW-SOL', 'KRW-DOGE', 'KRW-ADA'].map((market, i) => ({
    market, interval: i % 2 ? 'm5' : 'm1', ready: true, last_received_at_utc: iso(-i / 10),
  })),
  received_event_count: 482113, events_last_60s: 1240, disconnect_count: 3, last_disconnected_at_utc: iso(-640),
  last_reconnect_duration_ms: 2300, total_downtime_ms: 8200,
  recent_reconnects: [
    { disconnected_at_utc: iso(-640), reconnected_at_utc: iso(-639.9), duration_ms: 2300, reason: 'PING_TIMEOUT' },
    { disconnected_at_utc: iso(-1900), reconnected_at_utc: iso(-1899.9), duration_ms: 5900, reason: 'SERVER_CLOSED_1006' },
  ],
  throughput_history: Array.from({ length: 30 }, (_, i) => ({ at_utc: iso(-30 + i), events_per_min: 900 + ((i * 53) % 400), disconnected: false })),
  ...over,
});

function realtime(data: FixtureData) {
  if (data === 'stale') {
    return {
      observed_at_utc: iso(0),
      market: feed({ state: 'STALE', last_received_at_utc: iso(-4300), ready_for_decisions: false, readiness_blockers: ['MARKET_FEED_STALE'], events_last_60s: 0 }),
      private: feed({ state: 'ERROR', failure_code: 'PRIVATE_WS_AUTH_REJECTED', last_received_at_utc: iso(-2900), ready_for_decisions: false, events_last_60s: 0, retry: { attempt: 7, backoff_ms: 32000, next_retry_at_utc: iso(1) } }),
    };
  }
  if (data === 'unknown') {
    return {
      observed_at_utc: iso(0),
      market: feed({ state: 'QUARANTINED_PENDING_OWNER_ACTION', failure_code: 'UNRECOGNISED_PROVIDER_SEQUENCE_REGRESSION_DETECTED_ON_SHARD_4' }),
      private: feed(),
    };
  }
  return { observed_at_utc: iso(0), market: feed(), private: feed({ subscription_count: 1, subscription_readiness: [], events_last_60s: 3 }) };
}

interface ExtraLive {
  id: string; state: string; strategy: string; market: string; interval: FixtureInterval; startMin: number; endMin: number;
}

function liveSession(e: ExtraLive) {
  return {
    session_id: e.id, account_identity: 'live:upbit:fixture', mode: 'LIVE', state: e.state, sequence: 3, market: e.market,
    decision_interval: e.interval, created_at_utc: iso(e.startMin), updated_at_utc: iso(e.endMin), last_finalized_candle_at: iso(e.endMin),
    last_balance_observed_at: iso(e.endMin), unresolved_order_count: e.state === 'FAULTED' ? 2 : 0, fill_count: LONG[e.id]?.fills.length ?? 3,
    recovery_reason: e.state === 'FAULTED' ? 'ORDER_STATE_UNKNOWN_AFTER_TIMEOUT' : null, active_from: iso(e.startMin), active_until: iso(e.endMin),
  };
}

/** Candles and three fills for a session the base client does not know. Fills sit on candle closes. */
function extraChart(kind: 'LIVE' | 'PAPER', id: string, markets: string[], interval: FixtureInterval, market: string | null | undefined, endMin: number) {
  const charted = market && markets.includes(market) ? market : markets[0]!;
  const candles = makeCandles(charted, interval, 80, endMin);
  const fee = kind === 'PAPER' ? '19.6' : null;
  return {
    kind, session_id: id, market: charted, markets, interval, candles,
    markers: asMarkers(fillsAtCandles(candles, spreadIndexes(80, 3), '0.0004', id), fee), candles_note_ko: null, as_of_utc: iso(endMin),
  };
}

/** The session-chart fields the contract added later; a fixture reply that predates them gets neutral values. */
function withChartDefaults(chart: any, body: any) {
  return {
    span: body?.span ?? 'RECENT', candle_interval: chart.interval, has_older: false, open_position: null, forming_candle: null, ...chart,
  };
}

// ---- long sessions: paged RECENT, aggregated SESSION, open positions, forming bars ---------------------

const STEP_MIN: Record<string, number> = { m1: 1, m5: 5, m15: 15, h1: 60, h4: 240, d1: 1440 };
const GRID = Object.keys(STEP_MIN);
const price = (market: string, value: number) => (basePrice(market) < 1_000 ? value.toFixed(1) : String(Math.round(value)));
const level = (market: string, t: number) => basePrice(market) * (1 + Math.sin(t / 900) * 0.006 + Math.sin(t / 97) * 0.0015);

/** The bar of `interval` closing `closeMin` minutes from now: the same bar whichever page asks for it. */
function longBar(market: string, interval: string, closeMin: number) {
  const step = STEP_MIN[interval]!;
  const base = basePrice(market);
  const samples = Array.from({ length: 7 }, (_, k) => level(market, closeMin - step + (step * k) / 6));
  const open = level(market, closeMin - step) + Math.sin(closeMin * 1.7) * base * 0.0004;
  const close = level(market, closeMin) + Math.cos(closeMin * 1.3) * base * 0.0004;
  return {
    market, interval, open_time_utc: iso(closeMin - step), close_time_utc: iso(closeMin),
    open: price(market, open), high: price(market, Math.max(open, close, ...samples) + base * 0.0003),
    low: price(market, Math.min(open, close, ...samples) - base * 0.0003), close: price(market, close),
    volume: '1.2', quote_turnover: String(118_000_000 * step), completed: true,
  };
}

type Bar = ReturnType<typeof longBar>;

/** Native bars closing at `fromClose..toClose` minutes from now, on the interval's grid, oldest first. */
function barsBetween(market: string, interval: string, fromClose: number, toClose: number): Bar[] {
  const step = STEP_MIN[interval]!;
  const bars: Bar[] = [];
  for (let close = Math.ceil(fromClose / step) * step; close <= toClose; close += step) bars.push(longBar(market, interval, close));
  return bars;
}

/** Folds bars into `to`-sized buckets on the clock grid; the newest bucket is `completed: false` while it is still filling. */
function aggregate(bars: any[], to: string): any[] {
  const span = STEP_MIN[to]! * 60_000;
  const lastClose = bars.length > 0 ? Date.parse(bars[bars.length - 1].close_time_utc) : 0;
  const buckets = new Map<number, any[]>();
  for (const bar of bars) {
    const key = Math.floor(Date.parse(bar.open_time_utc) / span);
    buckets.set(key, [...(buckets.get(key) ?? []), bar]);
  }
  return [...buckets.entries()].map(([key, group]) => {
    const decimals = (group[0].close.split('.')[1] ?? '').length;
    const end = (key + 1) * span;
    return {
      market: group[0].market, interval: to, open_time_utc: new Date(key * span).toISOString(), close_time_utc: new Date(end).toISOString(),
      open: group[0].open, close: group[group.length - 1].close,
      high: Math.max(...group.map((g) => Number(g.high))).toFixed(decimals), low: Math.min(...group.map((g) => Number(g.low))).toFixed(decimals),
      volume: group.reduce((sum, g) => sum.plus(g.volume), new Decimal(0)).toString(),
      quote_turnover: group.reduce((sum, g) => sum.plus(g.quote_turnover), new Decimal(0)).toString(), completed: end <= lastClose,
    };
  });
}

/** The finest interval at or above the native one whose aggregate has at most `max` bars. */
function fitSession(bars: any[], native: string, max: number) {
  for (const interval of GRID.slice(GRID.indexOf(native))) {
    const folded = interval === native ? bars : aggregate(bars, interval);
    if (folded.length <= max || interval === 'd1') return { interval, candles: folded };
  }
  return { interval: native, candles: bars };
}

interface LongFill { min: number; side: 'BUY' | 'SELL'; quantity: string; pnl?: string }
interface LongSession {
  kind: 'LIVE' | 'PAPER'; id: string; market: string; interval: string; firstOpenMin: number; fills: LongFill[]; hardStop: boolean;
  /** The server's sentence when the holding could not be verified against the account (no entry or stop line). */
  positionNote?: string;
}

/**
 * paper-m1-btc-a1: six days of m1, 12 fills on bar closes (a three-fill scale-in on one bar), five round trips with their net realized P&L on the closing sell: three profits, two losses.
 * automation-run-eth-11 and automation-run-xrp-12: LIVE, fills in the middle of a bar, ending long.
 */
const LONG: Record<string, LongSession> = {
  'paper-m1-btc-a1': {
    kind: 'PAPER', id: 'paper-m1-btc-a1', market: 'KRW-BTC', interval: 'm1', firstOpenMin: -8640, hardStop: false,
    fills: [
      { min: -7900, side: 'BUY', quantity: '0.0004' }, { min: -7300, side: 'SELL', quantity: '0.0004', pnl: '312.4' },
      { min: -6500, side: 'BUY', quantity: '0.0004' }, { min: -5800, side: 'SELL', quantity: '0.0004', pnl: '-188.2' },
      { min: -5000, side: 'BUY', quantity: '0.0001' }, { min: -5000, side: 'BUY', quantity: '0.0001' }, { min: -5000, side: 'BUY', quantity: '0.0002' }, { min: -4300, side: 'SELL', quantity: '0.0004', pnl: '96.7' },
      { min: -3300, side: 'BUY', quantity: '0.0004' }, { min: -2700, side: 'SELL', quantity: '0.0004', pnl: '-41.5' },
      { min: -250, side: 'BUY', quantity: '0.0004' }, { min: -120, side: 'SELL', quantity: '0.0004', pnl: '71.3' },
    ],
  },
  'automation-run-eth-11': {
    kind: 'LIVE', id: 'automation-run-eth-11', market: 'KRW-ETH', interval: 'm5', firstOpenMin: -3000, hardStop: true,
    fills: [
      { min: -2197.5, side: 'BUY', quantity: '0.0050' }, { min: -1702.5, side: 'SELL', quantity: '0.0050' },
      { min: -422.5, side: 'BUY', quantity: '0.0050' }, { min: -152.5, side: 'BUY', quantity: '0.0050' },
    ],
  },
  'automation-run-xrp-12': {
    kind: 'LIVE', id: 'automation-run-xrp-12', market: 'KRW-XRP', interval: 'm5', firstOpenMin: -400, hardStop: false,
    fills: [{ min: -97.5, side: 'BUY', quantity: '10.0' }],
  },
  'automation-run-sol-13': {
    kind: 'LIVE', id: 'automation-run-sol-13', market: 'KRW-SOL', interval: 'm5', firstOpenMin: -400, hardStop: true,
    fills: [{ min: -182.5, side: 'BUY', quantity: '0.5' }],
    positionNote: '이 세션 기록상 0.5 SOL을 보유 중이나 계좌 기록과 일치하지 않아 진입 평균가와 손절 기준을 그리지 않았습니다.',
  },
};

const fillMarker = (session: LongSession, fill: LongFill, n: number) => ({
  time_utc: iso(fill.min), side: fill.side, price: price(session.market, level(session.market, fill.min)), quantity: fill.quantity,
  fee_krw: session.kind === 'PAPER' ? '19.6' : null, order_id: `${session.id}-order-${n}`, text: fill.side === 'BUY' ? '매수' : '매도',
  ...(fill.pnl ? { realized_pnl_krw: fill.pnl } : {}),
});

/** Average cost of what is still held after the fills (sells leave the average unchanged), or null when flat. */
function openPositionOf(session: LongSession) {
  let quantity = new Decimal(0);
  let cost = new Decimal(0);
  session.fills.forEach((fill, n) => {
    const m = fillMarker(session, fill, n);
    if (fill.side === 'BUY') { quantity = quantity.plus(fill.quantity); cost = cost.plus(new Decimal(m.price).times(fill.quantity)); }
    else if (quantity.gt(0)) { const average = cost.div(quantity); quantity = quantity.minus(fill.quantity); cost = average.times(quantity); }
  });
  if (quantity.lte(0)) return null;
  const average = cost.div(quantity);
  return {
    market: session.market, quantity: quantity.toString(), avg_entry_price: average.toFixed(basePrice(session.market) < 1_000 ? 1 : 0),
    ...(session.hardStop ? { hard_stop_price: average.times('0.985').toFixed(basePrice(session.market) < 1_000 ? 1 : 0) } : {}),
  };
}

/** The server's stop-readiness answer per held LIVE session; automation-run-sol-13 has none (unknown). */
const PROTECTION: Record<string, { status: 'READY' | 'BLOCKED'; hard_stop_configured: boolean; blockers: string[] }> = {
  'automation-run-eth-11': { status: 'READY', hard_stop_configured: true, blockers: [] },
  'automation-run-xrp-12': { status: 'BLOCKED', hard_stop_configured: false, blockers: ['HARD_STOP_NOT_CONFIGURED', 'INSUFFICIENT_FREE_BALANCE'] },
};

/**
 * A LONG LIVE session's open position on the bundle: the account balance in its base asset, the
 * protection prices (matching the chart's entry and stop lines) and the server's stop readiness.
 * sol-13's holding does not match the account, so its balance is unread and it has no assessment.
 */
function heldPosition(out: any, extra: { id: string; market: string }) {
  const long = LONG[extra.id];
  const held = long ? openPositionOf(long) : null;
  const risk = out.active_session?.account_risk;
  if (!held || !risk) return;
  const unverified = Boolean(long!.positionNote);
  const assessment = PROTECTION[extra.id];
  // xrp-12's coin sits in an open order, so the sellable quantity falls short.
  const locked = assessment?.blockers.includes('INSUFFICIENT_FREE_BALANCE') ? held.quantity : '0';
  out.active_session = {
    ...out.active_session,
    // Two m5 bars, as the server's fallback: the fixture clock is floored to the minute.
    risk: { ...out.active_session.risk, max_feed_age_seconds: 600 },
    account_risk: {
      ...risk,
      balance: {
        ...risk.balance, base_currency: extra.market.slice(4), base_total: unverified ? null : held.quantity,
        base_free: unverified ? null : new Decimal(held.quantity).minus(locked).toString(), base_exchange_locked: locked,
      },
    },
    protection: unverified ? null : {
      average_fill_price: held.avg_entry_price, strategy_reference_price: held.avg_entry_price,
      stop_loss_trigger_price: held.hard_stop_price ?? null, estimated_liquidation_price: null, protection_active: held.hard_stop_price !== undefined,
    },
  };
  out.position_management = unverified
    ? {
        status: 'at-risk',
        position: 'unknown',
        reasons: [{ code: 'POSITION_UNKNOWN', severity: 'at-risk', detail: 'balance-total-missing' }],
        stop_loss: 'unknown',
        protective_stop: false,
        max_feed_age_seconds: 600,
        last_finalized_age_seconds: 0,
        last_finalized_candle_at: iso(0),
        recovery_reason: null,
        session_state: out.active_session.state,
        can_resume: false,
        order_control_available: true,
      }
    : {
        status: out.emergency_latched ? 'unmanaged' : 'managed',
        position: 'held',
        reasons: out.emergency_latched ? [{ code: 'EMERGENCY_LATCHED', severity: 'unmanaged', detail: null }] : [],
        stop_loss: held.hard_stop_price !== undefined ? 'armed' : 'none',
        protective_stop: false,
        max_feed_age_seconds: 600,
        last_finalized_age_seconds: 0,
        last_finalized_candle_at: iso(0),
        recovery_reason: null,
        session_state: out.active_session.state,
        can_resume: false,
        order_control_available: true,
      };
  if (!assessment) return;
  // Under the emergency latch the server refuses the stop as well.
  const answer = out.emergency_latched ? { ...assessment, status: 'BLOCKED', blockers: [...assessment.blockers, 'EMERGENCY_STOP'] } : assessment;
  const observed = new Date().toISOString();
  out.dashboard = {
    session: out.active_session, observed_at_utc: observed, feed_observed_at_utc: observed, market_readiness: null,
    protection_availability: { ...answer, strategy_quantity: held.quantity }, review: null, review_limit_reached: false,
  };
}

/**
 * `RECENT`: the newest `max_candles` (500 at most) bars, or those closing at or before `end_utc`;
 * markers are every fill of the session, as the server answers, even those before the first bar. `SESSION` (PAPER): the whole session folded to the finest
 * interval with at most `max_candles` bars, markers before its first bar dropped.
 */
function longChart(session: LongSession, body: { span?: string | null; end_utc?: string | null; max_candles?: number }) {
  const step = STEP_MIN[session.interval]!;
  const firstClose = session.firstOpenMin + step;
  const whole = body.span === 'SESSION';
  let candles: any[];
  let candleInterval = session.interval;
  let hasOlder = false;
  let markerFrom = -Infinity;
  if (whole) {
    const fitted = fitSession(barsBetween(session.market, session.interval, firstClose, 0), session.interval, body.max_candles ?? 500);
    candles = fitted.candles;
    candleInterval = fitted.interval;
    markerFrom = candles.length > 0 ? (Date.parse(candles[0].open_time_utc) - NOW) / 60_000 : markerFrom;
  } else {
    const cap = Math.min(body.max_candles ?? 500, 500);
    const end = body.end_utc ? Math.min(0, Math.floor((Date.parse(body.end_utc) - NOW) / 60_000 / step) * step) : 0;
    const first = Math.max(firstClose, end - (cap - 1) * step);
    candles = end >= first ? barsBetween(session.market, session.interval, first, end) : [];
    hasOlder = first > firstClose;
  }
  return {
    kind: session.kind, session_id: session.id, market: session.market, markets: [session.market], interval: session.interval,
    span: whole ? 'SESSION' : 'RECENT', candle_interval: candleInterval, candles, has_older: hasOlder,
    markers: session.fills.map((fill, n) => [fill, n] as const).filter(([fill]) => fill.min >= markerFrom).map(([fill, n]) => fillMarker(session, fill, n)),
    candles_note_ko: null, open_position: session.kind === 'LIVE' && !session.positionNote ? openPositionOf(session) : null,
    ...(session.positionNote ? { position_note_ko: session.positionNote } : {}), forming_candle: null, as_of_utc: iso(0),
  };
}

/** A live extra's chart: the long session's when it has one, else the canned 80 bars. */
const liveChartOf = (e: ExtraLive, body: object) => (LONG[e.id] ? longChart(LONG[e.id]!, body) : extraChart('LIVE', e.id, [e.market], e.interval, null, e.endMin));

/** The same window rules over a base chart whose candles are canned: end_utc, max_candles, and SESSION folding. */
function windowBase(chart: any, body: { span?: string | null; end_utc?: string | null; max_candles?: number }) {
  const cap = Math.min(body.max_candles ?? 500, 500);
  if (body.span === 'SESSION') {
    const fitted = fitSession(chart.candles, chart.interval, body.max_candles ?? 500);
    const from = fitted.candles.length > 0 ? Date.parse(fitted.candles[0].open_time_utc) : -Infinity;
    return { ...chart, span: 'SESSION', candle_interval: fitted.interval, candles: fitted.candles, markers: chart.markers.filter((m: any) => Date.parse(m.time_utc) >= from) };
  }
  const upTo = body.end_utc ? chart.candles.filter((c: any) => Date.parse(c.close_time_utc) <= Date.parse(body.end_utc!)) : chart.candles;
  const candles = upTo.slice(-cap);
  return { ...chart, candles, has_older: upTo.length > candles.length, markers: chart.markers };
}

/** Sessions whose newest bar is still forming on the live feed (RECENT, unpaged, running). */
const FORMING_IDS = new Set(['automation-7d3f5305', 'automation-run-eth-11', 'automation-run-xrp-12', 'paper-m1-btc-a1', 'paper-longname-b2']);

function withForming(chart: any, body: any) {
  const last = chart.candles[chart.candles.length - 1];
  if (!FORMING_IDS.has(chart.session_id) || chart.span === 'SESSION' || body?.end_utc || !last) return chart;
  const decimals = (last.close.split('.')[1] ?? '').length;
  const scaled = (value: string, factor: string) => new Decimal(value).times(factor).toFixed(decimals);
  return {
    ...chart,
    forming_candle: {
      ...last, open_time_utc: last.close_time_utc, close_time_utc: new Date(Date.parse(last.close_time_utc) + (STEP_MIN[chart.candle_interval] ?? 1) * 60_000).toISOString(),
      open: last.close, high: scaled(last.close, '1.0006'), low: scaled(last.close, '0.9998'), close: scaled(last.close, '1.0004'), volume: '0.3', quote_turnover: '29000000', completed: false,
    },
  };
}

/** The LIVE book's curve: realized only, so it steps at each sell and never moves while a position is held. */
function liveWaveform(mode: 'ok' | 'unavailable' | 'empty') {
  const bare = { book: 'LIVE', bucket_minutes: 5, days: [] as any[], session_count: 0, latest_equity_krw: null, as_of_utc: iso(0) };
  if (mode === 'unavailable') return { ...bare, unavailable: true, note_ko: '실거래 손익 곡선을 만들 수 없습니다. 체결 원장 일부가 아직 정산되지 않았습니다' };
  if (mode === 'empty') return { ...bare, note_ko: '실거래 장부에 기록이 없습니다' };
  const plan: Array<{ date: number; trips: Array<[number, number, number]> }> = [
    { date: 13, trips: [[400, 520, 210]] }, { date: 14, trips: [[200, 330, -95], [900, 1010, 160]] },
    { date: 16, trips: [[700, 810, 55]] }, { date: 17, trips: [[1250, 1330, 84]] },
  ];
  const nowMinute = kstMinuteNow();
  const days = plan.map(({ date, trips: planned }, d) => {
    const today = d === plan.length - 1;
    // Today stops at the clock: no round trip closes after the fixture's now.
    const trips = today ? planned.filter(([, sell]) => sell < nowMinute - 5) : planned;
    const until = today ? Math.max(1, Math.floor(nowMinute / 5)) : 288;
    const points = Array.from({ length: until }, (_, i) => {
      const minute = i * 5;
      return { minute, pnl_krw: trips.filter(([, sell]) => sell <= minute).reduce((sum, [, , result]) => sum + result, 0).toFixed(3) };
    });
    const at = (minute: number) => new Date(kstDayStart(date - 17) + minute * 60_000).toISOString();
    const fill = (minute: number, side: 'BUY' | 'SELL') => ({ minute, side, price: String(Math.round(level('KRW-BTC', minute - 1440 * (17 - date)))), quantity: '0.0004', market: 'KRW-BTC', session_id: 'automation-old-3', time_utc: at(minute) });
    return { day_kst: kstDate(date - 17), pnl_krw: points[points.length - 1]!.pnl_krw, points, fills: trips.flatMap(([buy, sell]) => [fill(buy, 'BUY'), fill(sell, 'SELL')]) };
  });
  return { ...bare, days, session_count: 4, note_ko: '실거래 장부는 확정된 실현 손익만 그립니다. 보유 중인 평가 손익은 포함하지 않습니다' };
}

// ---- research run ledger: real record shapes behind `result_query` `ledger` ----------------------------

type LedgerSectionName = 'signals' | 'orders' | 'order_events' | 'fills' | 'episodes' | 'equity';

/** Rows per section, and how many of them the server says exist in all: the fills page is cut by the byte budget. */
const LEDGER_SHAPE: Record<LedgerSectionName, { rows: number; total: number; reason: string | null }> = {
  signals: { rows: 30, total: 30, reason: null },
  orders: { rows: 24, total: 24, reason: null },
  order_events: { rows: 36, total: 36, reason: null },
  fills: { rows: 36, total: 40, reason: 'RESPONSE_BYTE_BUDGET_REACHED_BEFORE_PAGE_LIMIT' },
  episodes: { rows: 20, total: 20, reason: null },
  equity: { rows: 30, total: 30, reason: null },
};

const LONG_REASONS = [
  'RSI14_BELOW_ENTRY_THRESHOLD_WITH_VOLUME_CONFIRMATION_AND_REGIME_FILTER_PASS',
  'EMA20_ABOVE_EMA60',
  'ENTRY_HELD_BACK_INSIDE_REENTRY_COOLDOWN_AFTER_HARD_STOP',
  'PROTECTION_TRAILING_STOP',
  'OUTSIDE_ACTIVE_WINDOW',
  'TARGET_WEIGHT_CAPPED_BY_MAX_ASSET_EXPOSURE_AND_ACCOUNT_CAPITAL_LIMIT',
];

function ledgerPage(section: LedgerSectionName, runId: string, modelId: string) {
  const { rows, total, reason } = LEDGER_SHAPE[section];
  const market = 'KRW-BTC';
  // Rows are newest last; the clock steps 15 minutes, the price follows the same curve as the charts.
  const at = (n: number) => iso(-15 * (rows - n) - 20);
  const priceAt = (n: number) => String(Math.round(level(market, -15 * (rows - n) - 20)));
  const context = (n: number) => ({ run_id: runId, model_id: modelId, market, event_seq: n + 1, accounting_event_time: at(n) });
  const sideOf = (n: number) => (n % 2 === 0 ? 'BUY' : 'SELL');
  const orderId = (n: number) => `ord-${runId.slice(-8)}-${String(n).padStart(4, '0')}`;
  const fee = (notional: string) => new Decimal(notional).times('0.0005').toFixed(4);
  const items: Array<Record<string, unknown>> = Array.from({ length: rows }, (_, n) => {
    const qty = n % 5 === 0 ? '0.00041237' : '0.0004';
    switch (section) {
      case 'signals':
        return {
          context: context(n), signal_id: `sig-${runId.slice(-8)}-${String(n).padStart(4, '0')}`, strategy: 'S3', strategy_version: '3.2.1+rev-s3-rsi-r2',
          policy_ref: { policy_id: 'policy-s3-rsi', revision_id: 'rev-s3-rsi-r2', definition_digest: 'd'.repeat(64) },
          actual_weight_at_decision: n % 2 === 0 ? '0' : '0.2487', source_bar_ids: [`obs-${market}-m15-${n}`], signal_time: at(n), decision_available_at: at(n),
          valid_until: iso(-15 * (rows - n) - 5), state_before: n % 2 === 0 ? 'FLAT' : 'LONG', state_after: n % 2 === 0 ? 'LONG' : 'FLAT',
          raw_target_weight: n % 2 === 0 ? '0.5' : '0', constrained_target_weight: n % 2 === 0 ? '0.2487' : '0',
          intended_side: n % 7 === 6 ? null : sideOf(n), reasons: [LONG_REASONS[n % LONG_REASONS.length]!, ...(n % 3 === 0 ? [LONG_REASONS[(n + 2) % LONG_REASONS.length]!] : [])],
          indicators: { version: '1', ema: 98_010_000, bar_sigma: 0.0021, annual_vol: 0.43, rsi: 24.7 + n, entry_high: null, exit_low: null, completed_bars_seen: 120 + n },
          evidence_effect: null, outcome: ['EXECUTED', 'NO_ACTION', 'CAPITAL_BLOCKED', 'RULE_BLOCKED', 'EVIDENCE_UNAVAILABLE', 'ORDER_UNFILLED', 'SIGNAL_EXPIRED'][n % 7],
        };
      case 'orders':
      case 'order_events': {
        // `order_events` carries each order's lifecycle: created, part-filled, then its final state.
        const o = section === 'orders' ? n : Math.floor(n / 3);
        const stage = section === 'orders' ? 'FINAL' : (['CREATED', 'PARTIALLY_FILLED', 'FINAL'] as const)[n % 3]!;
        const finalStatus = (['FILLED', 'FILLED', 'CANCELLED', 'REJECTED', 'EXPIRED', 'FILLED'] as const)[o % 6]!;
        const status = stage === 'FINAL' ? finalStatus : stage;
        const filled = status === 'FILLED' ? qty : status === 'PARTIALLY_FILLED' ? '0.0002' : '0';
        return {
          context: context(n), order_id: orderId(o), parent_signal_id: `sig-${runId.slice(-8)}-${String(o).padStart(4, '0')}`, episode_id: `ep-${runId.slice(-8)}-${Math.floor(o / 2)}`,
          side: sideOf(o), order_type: (['MARKET', 'PASSIVE_BUY_LIMIT', 'PASSIVE_SELL_LIMIT'] as const)[o % 3], requested_price: o % 3 === 0 ? null : priceAt(o),
          requested_qty: qty, created_at: at(o), effective_at: at(o), expires_at: iso(-15 * (rows - o) + 25), rule_snapshot_id: `rules-${'a'.repeat(24)}`, policy_version: 'rev-s3-rsi-r2',
          reserved_cash: new Decimal(priceAt(o)).times(qty).toFixed(2), cumulative_filled_qty: filled, status,
          reason: status === 'REJECTED' ? 'INSUFFICIENT_FREE_CASH_AFTER_FEE_RESERVATION_FOR_REQUESTED_QUANTITY' : 'STRATEGY_SIGNAL', order_origin: 'SIMULATED_FROM_COMPLETED_BAR',
        };
      }
      case 'fills': {
        const price = priceAt(n);
        const notional = new Decimal(price).times(qty).toFixed(2);
        const diff = new Decimal(price).times('0.0004').toFixed(2);
        return {
          context: context(n), fill_id: `fill-${runId.slice(-8)}-${String(n).padStart(4, '0')}`, order_id: orderId(n), episode_id: `ep-${runId.slice(-8)}-${Math.floor(n / 2)}`,
          side: sideOf(n), price, qty, notional, fee: fee(notional), fee_bps: '5', fee_currency: 'KRW',
          timing: n % 4 === 3 ? { kind: 'INTERVAL', start: at(n), end: iso(-15 * (rows - n) - 5), accounting_at: iso(-15 * (rows - n) - 5) } : { kind: 'EXACT', at: at(n) },
          source_bar_id: `obs-${market}-m15-${n}`, liquidity_source_bar_id: `obs-${market}-m1-${n * 15}`, liquidity_source_close_time: at(n),
          decision_reference: price, bar_open_proxy: priceAt(n - 1), arrival_mid: null, arrival_mid_null_reason: 'NO_L2_OBSERVATION_CAPTURED_IN_THIS_MODE',
          adverse_slippage_bps: '3.1', price_cost_attribution: diff, liquidity_role_assumption: 'TAKER', execution_origin: 'SIMULATED_FROM_COMPLETED_BAR',
          fill_observed: false, model_version: 'fill-model-3', artificial_terminal_exit: n === rows - 1, accounting_mark_seq: n * 3 + 2,
          price_cost_attribution_unit: 'KRW_PER_BASE_UNIT', price_difference_per_unit: diff,
          embedded_price_cost_quote: new Decimal(diff).times(qty).toFixed(4), embedded_price_cost_quote_unit: 'KRW',
        };
      }
      case 'episodes': {
        const buy = priceAt(n * 2);
        // Two round trips in three win, one loses: the ledger agrees in sign with a run that is up.
        const sell = String(Number(buy) + (n % 3 === 1 ? -1 : 1) * Math.round(Number(buy) * 0.0006));
        const closed = n < rows - 1;
        const gross = new Decimal(sell).minus(buy).times('0.0004');
        const fees = new Decimal(buy).plus(sell).times('0.0004').times('0.0005');
        return {
          episode_id: `ep-${runId.slice(-8)}-${n}`, run_id: runId, model_id: modelId, market, status: closed ? 'CLOSED' : 'OPEN', opened_at: at(n), closed_at: closed ? iso(-15 * (rows - n) + 40) : null,
          fill_ids: [`fill-${runId.slice(-8)}-${String(n * 2).padStart(4, '0')}`, `fill-${runId.slice(-8)}-${String(n * 2 + 1).padStart(4, '0')}`], order_ids: [orderId(n * 2), orderId(n * 2 + 1)],
          buy_vwap: buy, sell_vwap: closed ? sell : null, max_qty: '0.0004', time_weighted_avg_qty: '0.00031', holding_seconds: 3600 + n * 900,
          realized_price_pnl: closed ? gross.toFixed(4) : '0', fees: fees.toFixed(4), net_realized: closed ? gross.minus(fees).toFixed(4) : '0', residual_basis: closed ? '0' : new Decimal(buy).times('0.0004').toFixed(2),
          residual_qty: closed ? '0' : '0.0004', marked_unrealized: closed ? '0' : '31.2', exit_reason: closed ? (n % 3 === 0 ? 'PROTECTION_TRAILING_STOP' : 'STRATEGY_SIGNAL') : null,
          start_equity: '45000.000', mae_amount: '-61.2', mfe_amount: '88.4', mae_pct_of_start_equity: '-0.0014', mfe_pct_of_start_equity: '0.0020', time_to_mae_seconds: 900, time_to_mfe_seconds: 2400,
          sampling_definition: 'COMPLETED_BAR_CLOSE_MARKS_BETWEEN_FIRST_FILL_AND_LAST_FILL', exit_peak_giveback: '12.6',
          exit_reason_meaning: 'EXECUTION_RESULT_LEGACY_NAME', exit_details: closed ? { kind: n % 3 === 0 ? 'PROTECTION' : 'STRATEGY', trigger_price: sell, observed_bar_id: `obs-${market}-m15-${n * 2 + 1}` } : null,
        };
      }
      case 'equity': {
        const equity = new Decimal('45000').plus(n * 3.7).minus(n % 6 === 0 ? 18.2 : 0);
        return {
          context: context(n), kind: n === 0 ? 'INITIAL' : n === rows - 1 ? 'TERMINAL' : n % 2 === 0 ? 'AFTER_FILL' : 'EXECUTION_CLOSE',
          state: { cash_total: equity.toFixed(3), cash_free: equity.toFixed(3), cash_reserved: '0', qty: n % 2 === 0 ? '0' : '0.0004', price_basis: n % 2 === 0 ? '0' : '39192.4', gross_realized: (n * 2.1).toFixed(3), cumulative_fees: (n * 1.4).toFixed(3) },
          mark_price: priceAt(n), source_bar_id: `obs-${market}-m15-${n}`, position_value: n % 2 === 0 ? '0' : '39204.1', gross_unrealized: n % 2 === 0 ? '0' : '11.7', equity: equity.toFixed(3),
          target_weight: n % 2 === 0 ? '0' : '0.2487', actual_weight: n % 2 === 0 ? '0' : '0.2491', peak_equity: equity.plus(18.2).toFixed(3), drawdown: n % 6 === 0 ? '0.0004' : '0',
        };
      }
    }
  });
  return {
    section,
    page: { items, returned_count: items.length, total_count: total, next_cursor: reason ? { model_id: modelId, offset: items.length } : null, truncated_reason: reason },
  };
}

/** A STOPPED live session that still holds a quantity the app counts as its own: the position-release offer on 계좌. */
const RELEASABLE_ID = 'automation-old-5';
const RELEASABLE_QTY = '0.00412037';

/** Open orders on the running live session: one the server lets the owner cancel, a partial, a filled one and one it does not know the fate of. */
const OPEN_ORDERS = [
  { ageMin: -4, client_identifier: 'auto-7d3f5305-intent-0017-buy-limit-1f3a9c2e-long-client-identifier', state: 'OPEN', side: 'BUY', executed_volume: '0', trade_count: 0 },
  { ageMin: -22, client_identifier: 'auto-7d3f5305-intent-0016-sell', state: 'PARTIALLY_FILLED', side: 'SELL', executed_volume: '0.00020118', trade_count: 2 },
  { ageMin: -95, client_identifier: 'auto-7d3f5305-intent-0015-buy', state: 'FILLED', side: 'BUY', executed_volume: '0.0004', trade_count: 1 },
  { ageMin: -130, client_identifier: 'auto-7d3f5305-intent-0014-sell', state: 'SUBMITTED_UNKNOWN', side: 'SELL', executed_volume: '0', trade_count: 0 },
].map((o) => ({
  ...o, intent_id: o.client_identifier.replace(/^auto-/, 'intent-'), market: 'KRW-BTC', venue_order_uuid: o.state === 'SUBMITTED_UNKNOWN' ? null : `3f9d2c1e-7a54-4b8e-9c0d-${String(Math.abs(o.ageMin)).padStart(12, '0')}`,
  requested_notional_krw: '39204', reserved_fee_krw: '19.6', paid_fee_krw: o.executed_volume === '0' ? '0' : '9.8', locked_quote_krw: o.state === 'OPEN' ? '39223.6' : null, locked_base: null,
}));

const emptyBook = {
  sessions_total: 0, sessions_running: 0, sessions_paused: 0, sessions_needing_attention: 0,
  pnl: { realized_krw: null, unrealized_krw: null, total_krw: null, unavailable_reason: '세션이 없습니다' },
  trades: {
    closed: 0, wins: 0, losses: 0, breakeven: 0,
    win_rate_ratio: { value: null, unit: 'ratio', unavailable_reason: '종료 거래가 없습니다' },
    profit_factor: { value: null, unit: 'ratio', unavailable_reason: '종료 거래가 없습니다' },
    payoff_ratio: { value: null, unit: 'ratio', unavailable_reason: null },
    expectancy_krw: { value: null, unit: 'KRW', unavailable_reason: null },
  },
};

function runBundle(runId: string, modelId?: string | null) {
  const n = 140;
  const records = Array.from({ length: n }, (_, i) => ({
    equity: (45000 + Math.sin(i / 11) * 900 + i * 14).toFixed(2), peak_equity: (45000 + i * 14 + 900).toFixed(2),
    drawdown_ratio: (0.002 + Math.abs(Math.sin(i / 23)) * 0.03).toFixed(4), timestamp: iso(-60 * 24 * 14 + i * 144),
  }));
  const model = (id: string, market: string, over: Record<string, unknown> = {}) => ({
    model_id: id, market, strategy: 'S3', policy_ref: POLICY_REF, status: 'COMPLETED', last_event_seq: 900, signal_count: 120, order_event_count: 60,
    fill_count: 40, account_mark_count: 300, episode_count: 20, initial_cash: '45000', terminal_equity: '47015.8', total_fees: '412.2', total_return_ratio: '0.0448',
    win_rate: '0.55', payoff_ratio_r: '1.31', breakeven_win_rate: '0.43', closed_positions: 20, open_positions: 0, max_consecutive_losses: 4, ...over,
  });
  return {
    summary: {
      run_id: runId, job_id: 'job-0', attempt_id: 'att-0', plan_id: 'plan-0', state: 'PARTIAL', input_digest: HASH, semantic_digest: HASH,
      policy_revisions: [POLICY_REF], last_event_seq: 900,
      models: [
        model('model-btc', 'KRW-BTC'),
        model('model-eth', 'KRW-ETH', { status: 'BLOCKED_DATA', status_reason: 'DATASET_GAP_UNPROVEN', terminal_equity: null, total_return_ratio: null, win_rate: null, payoff_ratio_r: null, financial_null_reason: '데이터 공백이 증명되지 않아 계산하지 않았습니다' }),
        model('model-xrp', 'KRW-XRP', { total_return_ratio: '-0.0211', terminal_equity: '44050.1' }),
      ],
      validations: [
        { check_id: 'fill-accounting', status: 'PASS', input_digest: HASH, checked_models: 3, checked_fills: 80, checked_marks: 900, finding_count: 0, findings: [] },
        { check_id: 'cost-replay', status: 'FAIL', input_digest: HASH, checked_models: 3, checked_fills: 80, checked_marks: 900, finding_count: 2, findings: ['수수료 재계산 불일치 2건'] },
      ],
      artifact_count: 3,
    },
    selected_model_id: modelId ?? 'model-btc',
    model_costs: { run_id: runId, model_id: 'model-btc', fill_count: 40, buy_notional: '1840000', sell_notional: '1852000', total_fees: '412.2', price_cost_attribution: '380.1', price_cost_attribution_unit: 'KRW', terminal_equity: '47015.8' },
    equity_chart: { run_id: runId, model_id: 'model-btc', total_count: n, sample_count: n, sampled: false, records, max_drawdown_ratio: '0.0312', total_return_ratio: '0.0448', net_pnl: '2015.8' },
    net_pnl: '2015.8', max_drawdown_ratio: '0.0312',
  };
}

export function withSceneData(baseClient: McpDesktopClient, data: Exclude<FixtureData, 'default'>): McpDesktopClient {
  const base = baseClient as unknown as Record<string, (...a: unknown[]) => Promise<any>>;
  const stale = data === 'stale';
  const unknown = data === 'unknown';
  const empty = data === 'empty';

  const extraLive: ExtraLive[] = empty ? [] : [
    { id: 'automation-long-9', state: unknown ? UNKNOWN_CODE : 'PAUSED', strategy: LONG_NAME, market: 'KRW-DOGE', interval: 'm5', startMin: -3300, endMin: -3200 },
    { id: 'automation-run-eth-11', state: 'RUNNING', strategy: 'S1 추세 추종 (EMA 정렬) · 보유 중 (손절가 있음)', market: 'KRW-ETH', interval: 'm5', startMin: -3000, endMin: 0 },
    { id: 'automation-run-xrp-12', state: 'RUNNING', strategy: 'S2 돌파 (채널 20/10) · 보유 중 (손절가 없음)', market: 'KRW-XRP', interval: 'm5', startMin: -400, endMin: 0 },
    { id: 'automation-run-sol-13', state: 'RUNNING', strategy: 'S2 돌파 (채널 20/10) · 보유 미확인', market: 'KRW-SOL', interval: 'm5', startMin: -400, endMin: 0 },
    { id: 'automation-long-10', state: 'FAULTED', strategy: 'S4 평균 회귀 (볼린저 20/2.0) + 손절 -0.35% 트레일링', market: 'KRW-ADA', interval: 'm15', startMin: -3500, endMin: -3450 },
  ];
  const extraRoster = extraLive.map((e) => ({
    session: liveSession(e),
    strategy_name: e.strategy,
    sort_rank: e.state === 'RUNNING' ? 0 : 3,
    status_view: { stop_only: false, has_row_warning: e.state === 'FAULTED', has_error: e.state === 'FAULTED' },
    holding: 'none' as const,
    hard_stop_runs: e.state === 'RUNNING' || e.state === 'PAUSED' ? ('runs' as const) : ('unknown' as const),
  }));

  /** Eight paper sessions: the five the base knows plus a long name, a recovering one and a paused multi-market one. */
  const paperExtra = () => {
    const src = (paperOverview() as any).sessions[0];
    const mk = (id: string, name: string, state: string, markets: string[], interval: FixtureInterval) => {
      const s = structuredClone(src);
      s.session.session_id = id; s.strategy_name = name; s.session.state = state;
      s.session.decision_interval = interval;
      // extraChart carries three fills per market: the counts the overview shows must be the same three.
      const counted = (m: string) => ({ ...structuredClone(src.session.markets[0]), market: m, model_id: `model-${id}-${m}`, fill_count: 3, signal_count: 12, event_count: 27, total_fees: '58.8' });
      s.session.markets = markets.map(counted);
      if (state === 'RECOVERY_REQUIRED' || state === 'PAUSED') {
        // Neither evaluates: the last decision, candle and event are well behind the clock.
        s.session.last_evaluated_at = iso(-95);
        for (const m of s.session.markets) Object.assign(m, { last_source_event_at: iso(-95), last_finalized_candle_at: iso(-96), last_heartbeat_at: null });
      }
      s.session.event_count = 27 * markets.length;
      const wsStatus = state === 'PAUSED' ? 'SESSION_PAUSED' : state === 'RECOVERY_REQUIRED' ? 'FEED_DELAYED' : 'REALTIME_OK';
      s.market_views = markets.map((m) => ({ ...structuredClone(src.market_views[0]), market: m, ws_status: wsStatus }));
      if (state === 'RECOVERY_REQUIRED') { s.session.recovery_cause = 'FEED_GAP'; s.session.recovery_detail = 'KRW-XRP 15:02~15:09 구간 봉 누락, 복구 대기'; }
      return s;
    };
    return [
      mk('paper-ext-f6', LONG_NAME, unknown ? UNKNOWN_CODE : 'RUNNING', ['KRW-BTC'], 'm1'),
      mk('paper-ext-g7', 'S4 평균 회귀 (볼린저 20/2.0)', 'RECOVERY_REQUIRED', ['KRW-XRP'], 'm1'),
      mk('paper-ext-h8', 'S1 추세 추종 (EMA 정렬) 멀티마켓', 'PAUSED', ['KRW-BTC', 'KRW-ETH', 'KRW-SOL'], 'm5'),
    ];
  };
  const paperExtraMarkets = (id: string) => (paperExtra().find((s: any) => s.session.session_id === id) as any)?.session.markets.map((m: any) => m.market) as string[] | undefined;

  const policies: Array<[string, string, string, 'USER', number, number, number, number, boolean]> = [
    ['policy-s3-rsi', 'S3 RSI 눌림목', 'OTHER', 'USER', 6, 4, 1, 1, true],
    ['policy-eth-longname', LONG_NAME, 'OTHER', 'USER', 4, 1, 1, 0, true],
    ['policy-s5', 'S5 변동성 돌파', 'OTHER', 'USER', 1, 2, 1, 0, true],
    ['policy-s1', 'S1 추세 추종 (EMA 정렬)', 'OTHER', 'USER', 3, 5, 0, 0, true],
    ['policy-s2', 'S2 돌파 (채널 20/10)', 'OTHER', 'USER', 1, 0, 0, 0, false],
    ['policy-x', '실험 임시 전략 (미참조)', 'OTHER', 'USER', 2, 0, 0, 0, false],
    ['policy-bh', '단순 보유 (대조군)', 'OTHER', 'USER', 1, 3, 0, 0, true],
  ];
  const runs: Array<[string, string]> = [
    ['run-2026-12-17-btc-s3-walkforward-a1b2c3', 'COMPLETED'],
    ['run-2026-12-16-eth-sweep-batch-0007-with-a-very-long-identifier', 'PARTIAL'],
    ['run-2026-12-15-xrp-s5', 'FAILED'],
    ['run-2026-12-14-sol-s2', 'RUNNING'],
    ['run-2026-12-13-multi', 'BLOCKED'],
    ['run-2026-12-12-doge', unknown ? 'PARTIALLY_RECONCILED_PENDING_VALIDATION_GATE' : 'CANCELLED'],
    ['run-2026-12-11-ada', 'COMPLETED'],
  ];

  const answers: Record<string, (...a: any[]) => any> = {
    realtimeStatus: () => realtime(data),
    historyQueryJobs: () => ({ items: [{ job_id: 'job-1', status: 'RUNNING' }, { job_id: 'job-2', status: 'QUEUED' }, { job_id: 'job-3', status: 'COMPLETED' }], total_count: 3 }),
    storageMaintenanceUsage: () => ({
      sqlite: { allocated_bytes: 2_400_000_000, live_bytes: 1_900_000_000, reusable_bytes: 500_000_000, wal_bytes: 64_000_000, limit_bytes: 8_589_934_592, utilization: '0.28', main_db_utilization: '0.28', effective_db_bytes: 2_464_000_000, effective_utilization: '0.2868' },
      raw_bytes: 5_100_000_000, sealed_ledger_bytes: 800_000_000, exports_bytes: 12_000_000, managed_backup_bytes: 3_000_000_000, managed_backup_count: 4,
      managed_backup_limit_bytes: 10_000_000_000, managed_backup_limit_count: 8, total_managed_bytes: 11_300_000_000, data_root_utilization: '0.62', managed_backup_utilization: '0.30',
    }),
    storageMaintenanceGrowth: () => ({
      sample: { observed_at_utc: iso(0), database_scope_digest: HASH, usage: { sqlite_allocated_bytes: 1, sqlite_live_bytes: 1, sqlite_reusable_bytes: 0, sqlite_wal_bytes: 0, sqlite_effective_bytes: 1, raw_bytes: 1, sealed_ledger_bytes: 1, exports_bytes: 1, managed_backup_bytes: 1, total_managed_bytes: 1 } },
      comparison: null,
    }),
    fetchDatasetsCatalog: () => ({
      total_count: empty ? 0 : 7, unreferenced_count: empty ? 0 : 3,
      items: empty ? [] : [
        { dataset_id: 'ds-krw-btc-m1-20261201', markets: ['KRW-BTC'], data_resolution: 'm1', row_count: 43200, status: 'READY', range_start: iso(-60 * 24 * 14), range_end: iso(-5), quality_issue_count: 0, referenced: true },
        { dataset_id: 'ds-multi-m5-long-id-20261105-to-20261215-top20-krw-markets-adjusted', markets: ['KRW-BTC', 'KRW-ETH', 'KRW-XRP', 'KRW-SOL', 'KRW-DOGE', 'KRW-ADA', 'KRW-AVAX'], data_resolution: 'm5', row_count: 1_250_000, status: unknown ? 'PARTIALLY_VERIFIED_AWAITING_GAP_PROOF' : 'READY', range_start: iso(-60 * 24 * 40), range_end: iso(-60), quality_issue_count: 12, referenced: false },
        { dataset_id: 'ds-krw-eth-m15', markets: ['KRW-ETH'], data_resolution: 'm15', row_count: 0, status: 'EMPTY', range_start: iso(-60 * 24 * 3), range_end: iso(-60 * 24 * 3), quality_issue_count: 0, referenced: false },
      ],
    }),
    collectionSchedule: () => ({
      total_count: empty ? 0 : 2, returned_count: empty ? 0 : 2,
      items: empty ? [] : [
        { id: 'sched-btc-m1', request: { request_id: 'r1', markets: ['KRW-BTC', 'KRW-ETH'], interval: 'm1', lookback_bars: 600, cadence_seconds: 300, retry: { max_retries: 3, backoff_seconds: 30 } }, input_digest: HASH, status: 'active', created_at: iso(-9000), next_action_at: iso(3), last_success_dataset_id: 'ds-krw-btc-m1-20261201', last_success_boundary: iso(-5), recovery_state: 'IDLE', recovery_attempt_count: 0, pending_gap: null },
        { id: 'sched-blocked', request: { request_id: 'r2', markets: ['KRW-XRP'], interval: 'm5', lookback_bars: 300, cadence_seconds: 900, retry: { max_retries: 5, backoff_seconds: 60 } }, input_digest: HASH, status: 'blocked', created_at: iso(-9000), next_action_at: iso(-600), last_success_dataset_id: null, last_success_boundary: null, recovery_state: 'GAP_RECOVERY_WAITING_FOR_PROVIDER_ABSENCE_PROOF', recovery_attempt_count: 9, pending_gap: { start: iso(-3000), end: iso(-2500) } },
      ],
    }),
    fetchPoliciesOverview: () => ({
      total_count: empty ? 0 : policies.length, unreferenced_user_count: empty ? 0 : 2,
      items: empty ? [] : policies.map(([id, name, family, origin, revs, runCount, paper, live, referenced]) => ({
        policy_id: id, name, description: '과매도 구간에서 진입하고 회복되면 청산합니다', origin, family, head_revision_id: `rev-${id}-r${revs}`, revision_count: revs,
        created_at: iso(-9000), indicators_summary: ['RSI(14)', 'EMA(20)'], rules_summary: '규칙 2개 · 상태 0개 · 기본 HOLD',
        run_count: runCount, active_paper_count: paper, active_live_count: live, referenced,
      })),
    }),
    historyQueryRuns: () => ({
      total_count: empty ? 0 : runs.length,
      items: empty ? [] : runs.map(([id, status], i) => ({
        run_id: id, job_id: `job-${i}`, attempt_id: `att-${i}`, plan_id: `plan-${i}`, created_at: iso(-1440 * (i + 1)), status, input_digest: HASH, semantic_digest: i === 2 ? null : HASH,
        completed_models: i === 0 ? 4 : i === 1 ? 2 : 0, blocked_models: i === 4 ? 3 : 0, failed_models: i === 2 ? 1 : 0, model_count: 4, policy_revisions: [POLICY_REF],
      })),
    }),
    policyQueryList: () => ({ items: [], total_count: 0, returned_count: 0 }),
    fetchRunChartBundle: (p: any) => runBundle(p.run_id, p.model_id),
    resultQueryLedger: (p: { run_id: string; model_id?: string | null; section: LedgerSectionName }) => (empty
      ? { section: p.section, page: { items: [], total_count: 0, returned_count: 0, next_cursor: null, truncated_reason: null } }
      : ledgerPage(p.section, p.run_id, p.model_id ?? 'model-btc')),
  };

  const after: Record<string, (r: any, args: any[]) => any> = {
    automationSessionList: (r) => {
      if (empty) return { items: [], returned_count: 0, total_count: 0 };
      const items = [...r.items, ...extraLive.map(liveSession)].map((it: any) => (it.session_id === RELEASABLE_ID ? { ...it, releasable_quantity: RELEASABLE_QTY } : it));
      return { ...r, items, returned_count: items.length, total_count: items.length };
    },
    fetchLiveOpsBundle: (r, args) => {
      if (empty) {
        return {
          ...r,
          roster: [],
          active_session: null,
          fills: [],
          decisions: [],
          rejected_adoption_requests: { items: [], returned_count: 0, total_count: 0, next_cursor: null },
          live_status: { ...r.live_status, state: 'NO_SESSION', session_id: null, market: null, headline_ko: '실행 중인 실거래 세션이 없습니다', cause_ko: '새 세션을 만들면 이곳에 표시됩니다' },
        };
      }
      const out = { ...r, roster: [...r.roster, ...extraRoster] };
      const extra = extraLive.find((e) => e.id === args[0]?.selected_session_id);
      if (extra) {
        const chart = liveChartOf(extra, {});
        const risk = r.active_session?.account_risk;
        out.active_session = {
          ...liveSession(extra), risk: r.active_session?.risk,
          account_risk: risk && { ...risk, capabilities: { ...risk.capabilities, can_pause: extra.state === 'RUNNING', can_resume: extra.state === 'PAUSED', can_stop: true } },
        };
        out.active_strategy_name = extra.strategy;
        out.fills = chart.markers.map((m, n) => ({
          trade_uuid: `${extra.id}-fill-${n}`, client_identifier: `${extra.id}-order-${n}`, market: extra.market, side: m.side, price_krw: m.price, volume: m.quantity,
          funds_krw: notionalKrw(m.price, m.quantity), observed_at_utc: m.time_utc,
        }));
        heldPosition(out, extra);
        const faulted = extra.state === 'FAULTED';
        out.live_status = extra.state === 'RUNNING' ? { ...r.live_status, session_id: extra.id, market: extra.market, holdings: null } : {
          ...r.live_status, state: unknown ? 'UNKNOWN' : faulted ? 'FAULTED' : 'PAUSED', session_id: extra.id, market: extra.market, alert: faulted,
          headline_ko: unknown ? UNKNOWN_CODE : faulted ? '이 세션에 장애가 있습니다' : '일시 정지 중입니다',
          cause_ko: unknown ? '서버가 알려 준 상태 코드를 해석하지 못했습니다' : faulted ? '미해결 주문 2건을 대조하기 전에는 새 주문을 내지 않습니다' : '사람이 멈춘 세션입니다',
          detail_codes: unknown ? [UNKNOWN_CODE] : faulted ? ['ORDER_STATE_UNKNOWN_AFTER_TIMEOUT'] : [],
          ...(extra.state === 'PAUSED'
            ? { next_action: { id: 'RESUME', label_ko: '세션 재개…', enabled: true, disabled_reason_ko: null, who: 'AI_OR_OWNER', tool_hint: null, target_session_id: extra.id } }
            : {}),
        };
      } else if (unknown && out.active_session) {
        out.live_status = {
          ...r.live_status, state: UNKNOWN_CODE, headline_ko: '상태를 알 수 없습니다', cause_ko: '서버가 알려 준 상태 코드를 해석하지 못했습니다',
          detail_codes: [UNKNOWN_CODE, 'RECONCILIATION_QUORUM_NOT_REACHED_AFTER_3_ATTEMPTS'],
        };
      }
      // What the owner has to act on, so the dialogs behind those buttons can be opened and looked at.
      if (out.active_session?.account_risk) {
        const observed = stale ? iso(-60 * 52) : iso(-1);
        out.active_session = {
          ...out.active_session,
          account_risk: {
            ...out.active_session.account_risk,
            capabilities: { ...out.active_session.account_risk.capabilities, can_cancel_order: true },
            external_account_flow: {
              acknowledged_flow_krw: '3500000', acknowledged_deposits_krw: '5000000', acknowledged_withdrawals_krw: '1500000', acknowledgement_count: 4,
              adjusted_reference_equity_krw: '103502.31', last_auto_acknowledgement: { amount_krw: '300000', observed_at_utc: iso(-600) },
              unexplained: { snapshot_sequence: 41, observed_at_utc: observed, differing_currencies: ['KRW'], delta_krw: '-48000', acknowledgeable: true, blocked_reasons: [] },
            },
          },
        };
      }
      out.roster = out.roster.map((row: any) => (row.session.session_id === RELEASABLE_ID ? { ...row, session: { ...row.session, releasable_quantity: RELEASABLE_QTY } } : row));
      if (!extra && out.active_session) out.active_session = { ...out.active_session, unresolved_order_count: OPEN_ORDERS.length };
      out.orders = extra ? [] : OPEN_ORDERS.map((o) => ({ ...o, created_at_utc: iso(o.ageMin), updated_at_utc: iso(o.ageMin + 1) }));
      if (stale && out.active_session?.account_risk) {
        const risk = out.active_session.account_risk;
        const old = iso(-60 * 52);
        out.active_session = {
          ...out.active_session,
          account_risk: {
            ...risk,
            balance: { ...risk.balance, freshness: 'STALE', observed_at_utc: old, received_at_utc: old },
            feed: { ...risk.feed, freshness: 'STALE', received_at_utc: old, observation_close_at_utc: old },
          },
        };
        out.live_status = { ...out.live_status, state: 'ACCOUNT_FEED_DOWN', headline_ko: '계좌 시세 수신이 끊겼습니다', cause_ko: '마지막 잔고는 52시간 전 값입니다', alert: true, detail_codes: ['PRIVATE_WS_AUTH_REJECTED'] };
      }
      return out;
    },
    portfolioOverview: (r) => (empty
      ? { ...r, live: emptyBook, paper: emptyBook }
      : stale ? { ...r, partial: true, roster_truncated: true, notes: ['세션 2개의 평가를 읽지 못해 나머지 합계만 보입니다'] } : r),
    fetchPaperOverview: (r) => {
      if (empty) {
        return { active_count: 0, stopped_count: 0, recent_reconnects: [], sessions: [], ws_banner: { state: 'IDLE', is_recovering: false, events_last_60s: 0, last_received_at_utc: null, recovery_pages_scanned: null, recovery_page_limit: null } };
      }
      const sessions = [...r.sessions, ...paperExtra()].map((s: any) => (s.session.session_id === 'paper-m1-btc-a1'
        ? { ...s, session: { ...s.session, created_at: iso(LONG['paper-m1-btc-a1']!.firstOpenMin), started_at: iso(LONG['paper-m1-btc-a1']!.firstOpenMin), event_count: 108, markets: s.session.markets.map((m: any, i: number) => (i === 0 ? { ...m, fill_count: 12, signal_count: 48, event_count: 108, total_fees: '235.2' } : m)) } }
        : s));
      const out = { ...r, sessions, active_count: sessions.filter((s: any) => s.session.state === 'RUNNING').length, stopped_count: sessions.filter((s: any) => s.session.state === 'STOPPED').length };
      if (stale) {
        // The feed died 71 minutes ago: running sessions' last decision, candle and event are as old.
        out.sessions = sessions.map((x: any) => (x.session.state !== 'RUNNING' ? x : {
          ...x,
          session: {
            ...x.session, last_evaluated_at: x.session.last_evaluated_at ? iso(-72) : null,
            markets: x.session.markets.map((m: any) => ({ ...m, last_source_event_at: iso(-71), last_finalized_candle_at: m.last_finalized_candle_at ? iso(-72) : null, last_heartbeat_at: iso(-71), freshness: 'STALE' })),
          },
          market_views: x.market_views.map((mv: any) => ({ ...mv, ws_status: 'FEED_DELAYED' })),
        }));
      }
      if (stale) out.ws_banner = { state: 'STALE', is_recovering: false, events_last_60s: 0, last_received_at_utc: iso(-71), recovery_pages_scanned: 14, recovery_page_limit: 40 };
      return out;
    },
    // `book: 'LIVE'` asks for the realized-only live curve; any other request is the paper book.
    fetchPnlWaveform: (r, args) => {
      if (args[0]?.book === 'LIVE') return liveWaveform(data === 'nolive' ? 'unavailable' : empty ? 'empty' : 'ok');
      return empty ? { ...r, days: [], session_count: 0, latest_equity_krw: null, note_ko: '모의 장부에 기록이 없습니다' } : r;
    },
    tradingControl: (r) => (stale ? { ...r, observed_at_utc: iso(-60 * 52) } : r),
  };

  const bundleReads = new Set<string>();
  const controlSince: Record<string, number> = {};
  const call = async (name: string, args: any[]) => {
    // Control status reads answer for the first 2 s (StrictMode's remount included), then hang like the bundle.
    if (data === 'readhang' && (name === 'tradingControl' || name === 'liveOrderControl') && args[0]?.action === 'status') {
      const since = (controlSince[name] ??= Date.now());
      const signal = args[1] as AbortSignal | undefined;
      if (Date.now() - since > 2_000) return new Promise((_, reject) => signal?.addEventListener('abort', () => reject(signal.reason)));
    }
    if ((data === 'readfail' || data === 'readhang') && name === 'fetchLiveOpsBundle') {
      const id = String(args[0]?.selected_session_id ?? '');
      if (bundleReads.has(id) && data === 'readhang') {
        const signal = args[1] as AbortSignal | undefined;
        return new Promise((_, reject) => signal?.addEventListener('abort', () => reject(signal.reason)));
      }
      if (bundleReads.has(id)) throw new Error('Desktop API /desktop/ui/fetchLiveOpsBundle failed (503): {"error":"STORAGE_BUSY_WAL_CHECKPOINT_IN_PROGRESS"}');
      bundleReads.add(id);
    }
    if (data === 'error') {
      throw new Error(`Desktop API /desktop/ui/${name} failed (503): {"error":"STORAGE_BUSY_WAL_CHECKPOINT_IN_PROGRESS","detail":"read replica lagging by 48s"}`);
    }
    if (name === 'fetchSessionChart') {
      const body = args[0] as { kind: 'LIVE' | 'PAPER'; session_id: string; market?: string | null; span?: string | null; end_utc?: string | null; max_candles?: number };
      if (body.span === 'SESSION' && body.kind === 'LIVE') {
        throw new Error('Desktop API /desktop/ui/fetchSessionChart failed (400): {"error":"INVALID_CONFIG","detail":"span SESSION is available for PAPER sessions only"}');
      }
      const live = extraLive.find((e) => e.id === body.session_id);
      const markets = body.kind === 'PAPER' ? paperExtraMarkets(body.session_id) : undefined;
      const long = LONG[body.session_id];
      let chart: any;
      if (long) chart = longChart(long, body);
      else if (live) chart = windowBase(extraChart('LIVE', live.id, [live.market], live.interval, body.market, live.endMin), body);
      else if (markets) chart = windowBase(extraChart('PAPER', body.session_id, markets, body.session_id === 'paper-ext-h8' ? 'm5' : 'm1', body.market, 0), body);
      else chart = windowBase(await base.fetchSessionChart!(...args), body);
      const out = withForming(withChartDefaults(chart, body), body);
      // The server names the market it picked when a multi-market session is asked without one.
      if (out.kind === 'PAPER' && !body.market && out.markets.length > 1) {
        out.candles_note_ko = [out.candles_note_ko, `이 세션은 마켓 ${out.markets.length}개를 거래합니다. 첫 마켓 ${out.market}만 표시합니다.`].filter(Boolean).join(' ');
      }
      return out;
    }
    if (answers[name]) return answers[name]!(...args);
    const raw = await base[name]!(...args);
    return after[name] ? after[name]!(raw, args) : raw;
  };

  return new Proxy({}, {
    get(_target, prop: string) {
      if (prop === 'getBaseUrl' || prop === 'getToken') return base[prop];
      if (prop === 'then') return undefined;
      return (...args: unknown[]) => call(prop, args);
    },
  }) as unknown as McpDesktopClient;
}
