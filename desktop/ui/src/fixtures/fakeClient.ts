import type { McpDesktopClient } from '@/lib/api';
import { liveStatus, nextAction } from '@/lib/liveops/liveStatus.fixture';

/**
 * Canned reads for screenshots and design review only (`fixtures.html`). It never talks to a
 * server and never writes: every method it does not know rejects, so an unfinished screen shows its
 * real error state instead of a made-up one.
 */
/** `idle` is what the owner usually opens: no live session, send switch off, one paper session running. */
export type FixtureScene = 'running' | 'estop' | 'idle';

const NOW = Date.parse('2026-12-17T14:52:00Z');
const iso = (offsetMin: number) => new Date(NOW + offsetMin * 60_000).toISOString();

function session(id: string, state: string, startMin: number, endMin: number, fills = 0) {
  return {
    session_id: id,
    account_identity: 'live:upbit:fixture',
    mode: 'LIVE',
    state,
    sequence: 3,
    market: 'KRW-BTC',
    decision_interval: 'm1',
    created_at_utc: iso(startMin),
    updated_at_utc: iso(endMin),
    last_finalized_candle_at: iso(endMin),
    last_balance_observed_at: iso(endMin),
    unresolved_order_count: 0,
    fill_count: fills,
    recovery_reason: null,
    active_from: iso(startMin),
    active_until: iso(endMin),
  };
}

export function makeFixtureClient(scene: FixtureScene): McpDesktopClient {
  const estop = scene === 'estop';
  const idle = scene === 'idle';
  const sessions = [
    ...(estop || idle ? [] : [session('automation-7d3f5305', 'RUNNING', -108, 12)]),
    ...[1, 2, 3, 4, 5].map((n) => session(`automation-old-${n}`, 'STOPPED', -2000 - n * 200, -1900 - n * 200)),
  ];
  const trading = {
    exchange_read_mode: 'LIVE_READ',
    live_trading_enabled: !estop && !idle,
    state: estop ? 'EMERGENCY_STOP_ACTIVE' : 'RUNNING',
    sequence: estop ? 14 : 11,
    observed_at_utc: iso(0),
    order_admission_blocked: estop,
    emergency_latched: estop,
  };
  const send = {
    boot_epoch: 'boot-fixture',
    live_order_control_available: true,
    live_trading_enabled: !estop && !idle,
    sequence: 1,
    observed_at_utc: iso(0),
    exchange_read_mode: 'LIVE_READ',
    order_admission_blocked: estop,
    emergency_latched: estop,
    confirmation_required: true,
  };
  const book = (running: number, closed: number, wins: number) => ({
    sessions_total: running + 5,
    sessions_running: running,
    sessions_paused: 0,
    sessions_needing_attention: 0,
    pnl: { realized_krw: closed ? '202.076' : '0', unrealized_krw: '0', total_krw: closed ? '202.076' : '0' },
    trades: {
      closed,
      wins,
      losses: closed - wins,
      breakeven: 0,
      win_rate_ratio: { value: closed ? String(wins / closed) : null, unit: 'ratio', unavailable_reason: closed ? null : '종료 거래가 없습니다' },
      gross_profit_krw: closed ? '420' : '0',
      gross_loss_krw: closed ? '217.9' : '0',
      net_realized_krw: closed ? '202.076' : '0',
      profit_factor: { value: closed ? '1.4856' : null, unit: 'ratio', unavailable_reason: null },
      payoff_ratio: { value: closed ? '0.7428' : null, unit: 'ratio', unavailable_reason: null },
      expectancy_krw: { value: closed ? '67.36' : null, unit: 'KRW', unavailable_reason: null },
    },
  });
  const status = estop
    ? liveStatus({ state: 'EMERGENCY_STOPPED', headline_ko: '긴급 정지가 걸려 있습니다', cause_ko: '새 주문을 내지 않습니다', alert: true, next_action: nextAction({ id: 'NONE', who: 'OWNER_DESKTOP', label_ko: '긴급 정지 해제는 사람만 할 수 있습니다' }) })
    : liveStatus({
        headline_ko: '정상 운용 중입니다',
        cause_ko: '진입 조건이 맞지 않아 기다리는 중입니다',
        session_id: 'automation-7d3f5305',
        holdings: { symbol: 'BTC', account_total_quantity: '0', strategy_bought_quantity: '0', unavailable_reason: null },
      });
  const sessionRisk = {
    max_order_notional_krw: '45000', max_daily_notional_krw: '90000', max_asset_exposure_krw: '45000',
    max_daily_loss_krw: '4000', max_open_orders: 1, max_orders_per_interval: 1,
    max_balance_age_seconds: 300, max_feed_age_seconds: 30,
  };
  const fresh = { source: 'UPBIT_PRIVATE_REST', observed_at_utc: iso(-1), received_at_utc: iso(-1), freshness: 'FRESH' };
  const accountRisk = {
    balance: {
      ...fresh, quote_currency: 'KRW', quote_total: '100002.31', quote_free: '100002.31',
      quote_exchange_locked: '0', quote_local_reserved: '0', base_currency: 'BTC', base_total: '0',
      base_free: '0', base_exchange_locked: '0', base_local_reserved: '0',
    },
    risk: {
      daily_notional_used_krw: '0', daily_notional_limit_krw: '90000', daily_loss_used_krw: '0',
      daily_loss_limit_krw: '4000', asset_exposure_krw: '0', asset_exposure_limit_krw: '45000',
      open_order_count: 0, open_order_limit: 1, orders_in_interval: 0, orders_per_interval_limit: 1,
      emergency_latched: false, live_grant_active: true,
    },
    effective_loss: { basis: 'UTC_DAY_BASELINE', limit_krw: '4000', used_krw: '0', admission_blocked: false, block_reasons: [] },
    external_account_flow: null,
    feed: { source: 'UPBIT_PUBLIC_WS', observation_close_at_utc: iso(0), received_at_utc: iso(0), freshness: 'FRESH' },
    capabilities: {
      can_pause: true, can_resume: true, can_stop: true, can_cancel_order: false, can_submit_orders: true,
      live_effects_enabled: true, explicit_approval_required: true,
    },
    mock_assumptions: null,
    admission_block_reasons: [],
    capital_allocation: {
      allocation: { allocated_amount_krw: '45000', strategy_held_funds_krw: '0' },
      account_cap: {
        max_account_capital_krw: '48000', max_account_order_notional_krw: '45000',
        max_account_daily_notional_krw: '90000', max_account_asset_exposure_krw: '45000',
        max_account_daily_loss_krw: '4000', account_held_funds_krw: '0',
      },
      segregation: { strategy_cash: { strategy_unreserved_krw: '45000', effective_available_for_buy_krw: '45000' } },
      effective_limits: {
        max_order_notional_krw: '45000', max_daily_notional_krw: '90000', max_asset_exposure_krw: '45000',
        max_strategy_loss_krw: '4000', max_account_daily_loss_krw: '4000',
      },
      total_active_allocated_krw: '45000', strategy_loss_used_krw: '0', currently_valid_for_new_risk: true,
    },
  };
  const known: Record<string, unknown> = {
    getBaseUrl: () => 'http://fixture.invalid',
    getToken: () => 'fixture-token',
    automationSessionList: () => ({ items: sessions, returned_count: sessions.length, total_count: sessions.length }),
    tradingControl: () => trading,
    liveOrderControl: () => send,
    portfolioOverview: () => ({
      as_of_utc: iso(0),
      live: book(estop || idle ? 0 : 1, 0, 0),
      paper: book(1, 3, 2),
      partial: false,
      roster_truncated: false,
      notes: [],
    }),
    fetchLiveOpsBundle: () => ({
      server_kst_date: '2026-12-17',
      server_utc_date: '2026-12-17',
      live_send_enabled: !estop,
      emergency_latched: estop,
      trading_control: trading,
      live_order_control: send,
      roster: [],
      live_status: status,
      dashboard: null,
      active_session: estop ? null : { ...sessions[0], risk: sessionRisk, account_risk: accountRisk },
      active_strategy_name: 'S3 RSI 눌림목',
      decisions: Array.from({ length: 6 }, (_, i) => ({
        decision_id: { family: 'automation', intent_id: i < 5 ? `intent-hold-${i}` : 'intent-buy' },
        market: 'KRW-BTC',
        decision_time: iso(-12 + i * 2),
        period_placement: 'in_period',
        policy_ref: {},
        saved_fact_digest: 'f'.repeat(64),
        strategy_action: i < 5 ? 'HOLD' : 'BUY',
        constrained_action: i < 5 ? 'HOLD' : 'BUY',
        execution_state: i < 5 ? 'NO_ORDER' : 'SENT',
        reasons: [{ stage: 'STRATEGY', code: i < 5 ? 'UNMET' : 'MET', label_ko: i < 5 ? '진입 기준 미달' : '진입 기준 충족' }],
      })),
      orders: [],
      fills: [],
    }),
    // Synthetic: six KST days of a paper book, the newest one stopping at the fixture's "now".
    fetchPnlWaveform: () => {
      // Shaped like the real book: flat while out of the market, moving only while a position is held.
      const plan: Array<{ date: number; holds: Array<[number, number, number]> }> = [
        { date: 12, holds: [] },
        { date: 13, holds: [[290, 420, -120], [610, 760, 260]] },
        { date: 14, holds: [[95, 300, -310], [820, 1010, 190], [1180, 1300, 240]] },
        { date: 15, holds: [] },
        { date: 16, holds: [[250, 390, -119], [790, 930, 337]] },
        { date: 17, holds: [[1210, 1350, 86]] },
      ];
      const days = plan.map(({ date, holds }, d) => {
        const until = d === plan.length - 1 ? 287 : 288;
        let settled = 0;
        const points = Array.from({ length: until }, (_, i) => {
          const minute = i * 5;
          let pnl = settled;
          for (const [from, to, result] of holds) {
            if (minute >= from && minute < to) {
              const t = (minute - from) / (to - from);
              pnl = settled + result * t + Math.sin(t * 19 + d) * 70 * Math.sin(t * Math.PI) + Math.sin(t * 47) * 24;
            } else if (minute === to - (to % 5) || (minute < to + 5 && minute >= to)) {
              settled += result;
              pnl = settled;
            }
          }
          return { minute, pnl_krw: pnl.toFixed(3) };
        });
        const fill = (minute: number, side: 'BUY' | 'SELL', price: string) => ({
          minute, side, price, quantity: '0.0004', market: 'KRW-BTC', session_id: 'paper-session-fixture',
          time_utc: new Date(Date.parse(`2026-12-${date}T00:00:00+09:00`) + minute * 60_000).toISOString(),
        });
        return {
          day_kst: `2026-12-${date}`,
          pnl_krw: points[points.length - 1]!.pnl_krw,
          points,
          fills: holds.flatMap(([from, to]) => [fill(from, 'BUY', String(98_000_000 + from * 400)), fill(to, 'SELL', String(98_000_000 + to * 420))]),
        };
      });
      return { book: 'PAPER', bucket_minutes: 5, days, session_count: 1, latest_equity_krw: '45420.212', note_ko: null, as_of_utc: iso(0) };
    },
    fetchSessionChart: () => {
      const candles = Array.from({ length: 110 }, (_, i) => {
        const base = 98_000_000 + Math.sin(i / 9) * 450_000 + i * 8_000;
        const open = base + Math.sin(i * 1.7) * 90_000;
        const close = base + Math.cos(i * 1.3) * 90_000;
        return {
          market: 'KRW-BTC', interval: 'm1', open_time_utc: iso(-110 + i), close_time_utc: iso(-109 + i),
          open: String(Math.round(open)), high: String(Math.round(Math.max(open, close) + 70_000)),
          low: String(Math.round(Math.min(open, close) - 70_000)), close: String(Math.round(close)),
          volume: '1.2', quote_turnover: '118000000', completed: true,
        };
      });
      return {
        kind: 'LIVE', session_id: 'automation-7d3f5305', market: 'KRW-BTC', interval: 'm1', candles,
        markers: [
          { time_utc: candles[40]!.close_time_utc, side: 'BUY', price: candles[40]!.close, quantity: '0.0004', fee_krw: '18', order_id: 'o1', text: '매수' },
          { time_utc: candles[78]!.close_time_utc, side: 'SELL', price: candles[78]!.close, quantity: '0.0004', fee_krw: null, order_id: 'o2', text: '매도' },
        ],
        candles_note_ko: null, as_of_utc: iso(0),
      };
    },
  };
  return new Proxy(known, {
    get(target, prop: string) {
      if (prop in target) {
        const value = target[prop];
        if (prop === 'getBaseUrl' || prop === 'getToken') return value;
        return typeof value === 'function' ? (...args: unknown[]) => Promise.resolve((value as (...a: unknown[]) => unknown)(...args)) : value;
      }
      if (prop === 'then') return undefined;
      return () => Promise.reject(new Error(`fixture: no canned data for ${prop}`));
    },
  }) as unknown as McpDesktopClient;
}
