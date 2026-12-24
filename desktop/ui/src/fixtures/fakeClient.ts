import type { McpDesktopClient } from '@/lib/api';
import { liveStatus, nextAction } from '@/fixtures/liveStatus';
import { withSceneData, type FixtureData } from './sceneData';
import {
  asMarkers, fillsAtCandles, iso, kstDate, kstDayStart, kstMinuteNow, makeCandles, marketCatalog, microstructure, notionalKrw, paperChart, paperOverview, policyDetail,
  spreadIndexes, type FixtureInterval,
} from './paperData';

/**
 * Canned reads for screenshots and design review only (`fixtures.html`). It never talks to a
 * server and never writes: every method it does not know rejects, so an unfinished screen shows its
 * real error state instead of a made-up one.
 */
/** `idle` is what the owner usually opens: no live session, send switch off, one paper session running. */
export type FixtureScene = 'running' | 'estop' | 'idle';
/** The account-wide trading control the page opens with: `standby` offers 시작, `paused` offers 재개; the default runs, which offers 일시정지. */
export type FixtureControl = 'standby' | 'paused';

interface LiveSpec {
  id: string;
  state: string;
  strategy: string;
  market: string;
  interval: FixtureInterval;
  startMin: number;
  endMin: number;
  /** The fills the session list reports; the chart and the fills read carry exactly this many. */
  fills: number;
  candleCount: number;
}

const LIVE_RUNNING: LiveSpec = {
  id: 'automation-7d3f5305', state: 'RUNNING', strategy: 'S3 RSI 눌림목', market: 'KRW-BTC', interval: 'm1', startMin: -108, endMin: 0, fills: 2, candleCount: 108,
};
// Ended sessions differ in market, strategy, interval and fill count so the list can be told apart.
const LIVE_ENDED: LiveSpec[] = [
  { id: 'automation-old-1', state: 'STOPPED', strategy: 'S1 추세 추종 (EMA 정렬)', market: 'KRW-ETH', interval: 'm5', startMin: -2200, endMin: -2100, fills: 4, candleCount: 90 },
  { id: 'automation-old-2', state: 'STOPPED', strategy: 'S5 변동성 돌파', market: 'KRW-XRP', interval: 'm15', startMin: -2400, endMin: -2300, fills: 0, candleCount: 40 },
  { id: 'automation-old-3', state: 'STOPPED', strategy: 'S3 RSI 눌림목', market: 'KRW-BTC', interval: 'm1', startMin: -2600, endMin: -2500, fills: 6, candleCount: 100 },
  { id: 'automation-old-4', state: 'BLOCKED_APPROVAL', strategy: 'S2 돌파 (채널 20/10)', market: 'KRW-SOL', interval: 'm5', startMin: -2800, endMin: -2800, fills: 0, candleCount: 0 },
  { id: 'automation-old-5', state: 'STOPPED', strategy: 'S1 추세 추종 (EMA 정렬)', market: 'KRW-BTC', interval: 'm15', startMin: -3000, endMin: -2900, fills: 8, candleCount: 60 },
];

function liveChart(spec: LiveSpec) {
  const candles = makeCandles(spec.market, spec.interval, spec.candleCount, spec.endMin);
  const fills = candles.length > 0 ? fillsAtCandles(candles, spreadIndexes(candles.length, spec.fills), '0.0004', spec.id) : [];
  return {
    kind: 'LIVE' as const, session_id: spec.id, market: spec.market, markets: [spec.market], interval: spec.interval, candles,
    markers: asMarkers(fills, null), candles_note_ko: candles.length === 0 ? '이 세션은 봉이 만들어지기 전에 끝났습니다' : null, as_of_utc: iso(spec.endMin),
  };
}

function session(spec: LiveSpec) {
  const { id, state, startMin, endMin, market, interval, fills } = spec;
  return {
    session_id: id,
    account_identity: 'live:upbit:fixture',
    mode: 'LIVE',
    state,
    sequence: 3,
    market,
    decision_interval: interval,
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

/**
 * `data` picks the canned read model on top of `scene`: `default` is the small set below, the others
 * (`hard`, `stale`, `error`, `unknown`, `empty`) are layered by `sceneData.ts`.
 */
export function makeFixtureClient(scene: FixtureScene, data: FixtureData = 'default', control?: FixtureControl): McpDesktopClient {
  const base = makeBaseClient(data === 'empty' ? 'idle' : scene, control);
  return data === 'default' ? base : withSceneData(base, data);
}

function makeBaseClient(scene: FixtureScene, control?: FixtureControl): McpDesktopClient {
  const estop = scene === 'estop';
  const idle = scene === 'idle';
  const specs = [...(estop || idle ? [] : [LIVE_RUNNING]), ...LIVE_ENDED];
  const sessions = specs.map(session);
  const roster = specs.map((spec, index) => ({
    session: sessions[index]!,
    strategy_name: spec.strategy,
    sort_rank: spec.state === 'RUNNING' ? 0 : 3,
    status_view: { stop_only: false, has_row_warning: false, has_error: false },
    holding: 'none' as const,
    hard_stop_runs: spec.state === 'RUNNING' || spec.state === 'PAUSED' ? ('runs' as const) : ('unknown' as const),
  }));
  const trading = {
    exchange_read_mode: 'LIVE_READ',
    live_trading_enabled: !estop && !idle,
    state: estop ? 'EMERGENCY_STOP_ACTIVE' : control === 'standby' ? 'STANDBY' : control === 'paused' ? 'PAUSED' : 'RUNNING',
    sequence: estop ? 14 : 11,
    observed_at_utc: new Date().toISOString(), // the control snapshot is fresh at load: a dialog's 30 s validity runs from the real clock
    order_admission_blocked: estop || control !== undefined,
    emergency_latched: estop,
  };
  const send = {
    boot_epoch: 'boot-fixture',
    live_order_control_available: true,
    live_trading_enabled: !estop && !idle,
    sequence: 1,
    observed_at_utc: new Date().toISOString(),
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
  const accountCapitalSummary = {
    account_identity: 'live:upbit:fixture',
    mode: 'LIVE' as const,
    account_cap: {
      account_identity: 'live:upbit:fixture',
      mode: 'LIVE' as const,
      max_account_capital_krw: '200000',
      max_account_order_notional_krw: '100000',
      max_account_daily_notional_krw: '300000',
      max_account_asset_exposure_krw: '150000',
      max_account_daily_loss_krw: '15000',
      account_held_funds_krw: '10000',
      version: 2,
      updated_at_utc: iso(-120),
      request_id: 'cap-fixture-v2',
      operator_note: '데스크톱 초기 상한',
    },
    total_active_allocated_krw: '45000',
    total_active_strategy_held_funds_krw: '0',
    remaining_allocatable_cap_krw: '145000',
    account_quote_free_krw: '100002.31',
    account_quote_exchange_locked_krw: '0',
    account_local_reserved_quote_krw: '0',
    account_tradable_free_quote_krw: '100002.31',
    observed_at_utc: iso(-1),
  };
  const pendingApprovalItem = {
    request_id: 'req-approval-pending-1',
    approval_id: 'approval-btc-m15-trial-plus',
    account_identity: 'live:upbit:fixture',
    created_at_utc: iso(-15),
    reason: 'CONFLICT: DESKTOP_APPROVAL_REQUIRED: approved_capital_krw (150000) exceeds autonomous LIVE trial limit (100000 KRW)',
    reason_code: 'DESKTOP_APPROVAL_REQUIRED',
    require_local_evidence: true,
    approval: {
      approval_id: 'approval-btc-m15-trial-plus',
      account_identity: 'live:upbit:fixture',
      mode: 'LIVE' as const,
      policy_ref: { policy_id: 'pol-s3-rsi', revision_id: 'rev-0004', definition_digest: 'a'.repeat(64) },
      dataset_id: 'ds-krw-btc-m15-fixture',
      dataset_semantic_digest: 'b'.repeat(64),
      market: 'KRW-BTC',
      decision_interval: 'm15' as const,
      cost_assumptions_digest: 'c'.repeat(64),
      fee_bps: 5,
      slippage_bps: 5,
      approved_capital_krw: '150000',
      warmup_bars: 50,
      hard_stop_loss_bps: 200,
      reentry_cooldown_bars: 3,
      approved_risk: { ...sessionRisk, hard_stop_loss_bps: 200 },
      acceptance_criteria_digest: 'd'.repeat(64),
      criteria_frozen_at_utc: iso(-1440),
      evaluation_completed_at_utc: iso(-120),
      in_sample_run_id: 'run-is-fixture-01',
      out_of_sample_run_id: 'run-oos-fixture-02',
      research_suite_id: 'suite-wf-fixture-01',
      paper_session_id: 'paper-m1-btc-a1',
      valid_from_utc: iso(-60),
      valid_until_utc: iso(60 * 24 * 7),
      review_note: '15분봉 모멘텀 돌파 전략입니다. 워크포워드 OOS와 모의투자를 통과해 150,000원 승인을 요청합니다.',
    },
    local_evidence: {
      policy_revision: 'VERIFIED_LOCAL' as const,
      dataset: 'VERIFIED_LOCAL' as const,
      in_sample_run: 'VERIFIED_LOCAL' as const,
      out_of_sample_run: 'VERIFIED_LOCAL' as const,
      research_suite: 'VERIFIED_LOCAL' as const,
      paper_session: 'VERIFIED_LOCAL' as const,
    },
    max_stop_loss_krw: '3000',
  };
  const rejectedAdoptionRequests = {
    items: [pendingApprovalItem],
    returned_count: 1,
    total_count: 1,
    next_cursor: null,
  };
  const known: Record<string, unknown> = {
    getBaseUrl: () => 'http://fixture.invalid',
    getToken: () => 'fixture-token',
    accountCapitalCap: () => accountCapitalSummary,
    setAccountCapitalCap: (args: { request_id: string; expected_version: number }) => ({
      receipt: {
        request_id: args.request_id,
        action: 'SET_ACCOUNT_CAP',
        outcome: 'APPLIED',
        version: args.expected_version + 1,
        observed_at_utc: new Date().toISOString(),
      },
      account_cap: { ...accountCapitalSummary.account_cap, version: args.expected_version + 1 },
    }),
    registerAdoptionApproval: (args: { request_id: string }) => ({
      receipt: {
        request_id: args.request_id,
        action: 'REGISTER_APPROVAL',
        outcome: 'APPLIED',
        observed_at_utc: new Date().toISOString(),
      },
    }),
    automationSessionList: () => ({ items: sessions, returned_count: sessions.length, total_count: sessions.length }),
    tradingControl: () => trading,
    liveOrderControl: () => send,
    portfolioOverview: () => ({
      as_of_utc: iso(0),
      live: book(estop || idle ? 0 : 1, 2, 1),
      paper: book(1, 3, 2),
      partial: false,
      roster_truncated: false,
      notes: [],
    }),
    fetchLiveOpsBundle: (params?: { selected_session_id?: string | null }) => {
      const pick = specs.find((spec) => spec.id === params?.selected_session_id) ?? specs[0] ?? null;
      const picked = pick ? sessions[specs.indexOf(pick)]! : null;
      const fills = pick
        ? liveChart(pick).markers.map((marker, n) => ({
            trade_uuid: `${pick.id}-fill-${n}`, client_identifier: `${pick.id}-order-${n}`, market: pick.market, side: marker.side,
            price_krw: marker.price, volume: marker.quantity, funds_krw: notionalKrw(marker.price, marker.quantity), observed_at_utc: marker.time_utc,
          }))
        : [];
      const ended = pick !== null && pick.state !== 'RUNNING';
      return {
        server_kst_date: kstDate(0),
        server_utc_date: iso(0).slice(0, 10),
        live_send_enabled: !estop,
        emergency_latched: estop,
        trading_control: trading,
        live_order_control: send,
        roster,
        live_status: ended
          ? liveStatus({ state: 'STOPPED', headline_ko: '이 세션은 끝났습니다', cause_ko: '새 주문을 내지 않습니다', session_id: pick.id, market: pick.market })
          : status,
        position_management: picked
          ? {
              status: 'flat',
              position: 'none',
              reasons: [],
              stop_loss: 'none',
              protective_stop: false,
              max_feed_age_seconds: 30,
              last_finalized_age_seconds: 0,
              last_finalized_candle_at: iso(0),
              recovery_reason: null,
              session_state: picked.state,
              can_resume: true,
              order_control_available: true,
            }
          : null,
        dashboard: null,
        active_session: picked ? { ...picked, risk: sessionRisk, account_risk: accountRisk } : null,
        active_strategy_name: pick?.strategy ?? null,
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
        fills,
        live_account_identity: 'live:upbit:fixture',
        account_capital_summary: accountCapitalSummary,
        rejected_adoption_requests: rejectedAdoptionRequests,
      };
    },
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
      const nowMinute = kstMinuteNow();
      const days = plan.map(({ date, holds: planned }, d) => {
        const today = d === plan.length - 1;
        // Today stops at the clock: no position opens or closes after the fixture's now.
        const holds = today ? planned.filter(([, to]) => to < nowMinute - 5) : planned;
        const until = today ? Math.max(1, Math.floor(nowMinute / 5)) : 288;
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
          time_utc: new Date(kstDayStart(date - 17) + minute * 60_000).toISOString(),
        });
        return {
          day_kst: kstDate(date - 17),
          pnl_krw: points[points.length - 1]!.pnl_krw,
          points,
          fills: holds.flatMap(([from, to]) => [fill(from, 'BUY', String(98_000_000 + from * 400)), fill(to, 'SELL', String(98_000_000 + to * 420))]),
        };
      });
      return { book: 'PAPER', bucket_minutes: 5, days, session_count: 1, latest_equity_krw: '45420.212', note_ko: null, as_of_utc: iso(0) };
    },
    fetchSessionChart: (body: { kind: 'LIVE' | 'PAPER'; session_id: string; market?: string | null }) => {
      if (body.kind === 'PAPER') {
        const chart = paperChart(body.session_id, body.market);
        if (chart) return chart;
      } else {
        const spec = specs.find((s) => s.id === body.session_id);
        if (spec) return liveChart(spec);
      }
      throw new Error(`fixture: unknown session ${body.session_id}`);
    },
    fetchPaperOverview: () => paperOverview(),
    fetchPolicyDetail: (params: { policy_id: string; revision_id?: string | null }) => policyDetail(params.policy_id, params.revision_id),
    fetchMarketMicrostructure: (params: { market?: string }) => microstructure(params.market ?? 'KRW-BTC'),
    fetchMarketCatalog: () => marketCatalog(),
  };
  return new Proxy(known, {
    get(target, prop: string) {
      if (prop in target) {
        const value = target[prop];
        if (prop === 'getBaseUrl' || prop === 'getToken') return value;
        return typeof value === 'function'
          ? (...args: unknown[]) => {
              try {
                return Promise.resolve((value as (...a: unknown[]) => unknown)(...args));
              } catch (error) {
                return Promise.reject(error);
              }
            }
          : value;
      }
      if (prop === 'then') return undefined;
      return () => Promise.reject(new Error(`fixture: no canned data for ${prop}`));
    },
  }) as unknown as McpDesktopClient;
}
