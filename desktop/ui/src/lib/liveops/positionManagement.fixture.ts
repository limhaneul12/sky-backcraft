import type { AutomationSessionView } from '@/lib/contracts';

/** Fixed clock for the management tests: one minute after the last finalized candle. */
export const NOW_ISO = '2026-12-08T00:01:00Z';
export const NOW_MS = Date.parse(NOW_ISO);
export const CANDLE_ISO = '2026-12-08T00:00:00Z';

type RiskOverrides = Partial<NonNullable<AutomationSessionView['account_risk']>['risk']>;

/** A RUNNING LIVE m1 session that holds 0.01 BTC, fresh and unblocked. */
export function heldSession(
  overrides: Partial<AutomationSessionView> = {},
  opts: { baseTotal?: string | null; riskOverrides?: RiskOverrides } = {},
): AutomationSessionView {
  return {
    session_id: 'sess-live-1',
    account_identity: 'acct-upbit-1',
    mode: 'LIVE',
    state: 'RUNNING',
    sequence: 5,
    policy_ref: { policy_id: 'pol-1', revision_id: 'rev-1', definition_digest: 'a'.repeat(64) },
    market: 'KRW-BTC',
    decision_interval: 'm1',
    risk: {
      max_order_notional_krw: '100000',
      max_daily_notional_krw: '500000',
      max_asset_exposure_krw: '300000',
      max_daily_loss_krw: '50000',
      max_open_orders: 2,
      max_orders_per_interval: 1,
      max_balance_age_seconds: 60,
      max_feed_age_seconds: 120,
      hard_stop_loss_bps: 100,
    },
    created_at_utc: CANDLE_ISO,
    updated_at_utc: CANDLE_ISO,
    last_finalized_candle_at: CANDLE_ISO,
    last_balance_observed_at: CANDLE_ISO,
    unresolved_order_count: 0,
    fill_count: 1,
    recovery_reason: null,
    protection: {
      average_fill_price: '100000000',
      strategy_reference_price: '100000000',
      stop_loss_trigger_price: '99000000',
      estimated_liquidation_price: null,
      protection_active: true,
    },
    account_risk: {
      balance: {
        source: 'UPBIT_LIVE_READ',
        observed_at_utc: CANDLE_ISO,
        received_at_utc: CANDLE_ISO,
        freshness: 'FRESH',
        quote_currency: 'KRW',
        quote_total: '1000000',
        quote_free: '1000000',
        quote_exchange_locked: '0',
        quote_local_reserved: '0',
        base_currency: 'BTC',
        base_total: opts.baseTotal === undefined ? '0.01' : opts.baseTotal,
        base_free: '0.01',
        base_exchange_locked: '0',
        base_local_reserved: '0',
      },
      risk: {
        daily_notional_used_krw: '100000',
        daily_notional_limit_krw: '500000',
        daily_loss_used_krw: '0',
        daily_loss_limit_krw: '50000',
        asset_exposure_krw: '150000',
        asset_exposure_limit_krw: '300000',
        open_order_count: 0,
        open_order_limit: 2,
        orders_in_interval: 0,
        orders_per_interval_limit: 1,
        emergency_latched: false,
        live_grant_active: true,
        ...opts.riskOverrides,
      },
      effective_loss: {
        basis: 'UTC_DAY_BASELINE',
        limit_krw: '50000',
        used_krw: '0',
        admission_blocked: false,
        block_reasons: [],
      },
      feed: {
        source: 'UPBIT_PUBLIC_FEED',
        observation_close_at_utc: CANDLE_ISO,
        received_at_utc: CANDLE_ISO,
        freshness: 'FRESH',
      },
      capabilities: {
        can_pause: true,
        can_resume: false,
        can_stop: true,
        can_cancel_order: false,
        can_submit_orders: true,
        live_effects_enabled: true,
        explicit_approval_required: true,
      },
      mock_assumptions: null,
      admission_block_reasons: [],
    },
    ...overrides,
  };
}

/** Mutates the fixture's account projection in place and returns the session. */
export function withAccount(
  session: AutomationSessionView,
  patch: {
    balanceFreshness?: string;
    feedFreshness?: string;
    admissionBlockReasons?: string[];
    openOrderCount?: number;
    ordersInInterval?: number | null;
    lossBlock?: string[];
  },
): AutomationSessionView {
  const account = session.account_risk!;
  if (patch.balanceFreshness !== undefined) {
    account.balance.freshness = patch.balanceFreshness as never;
  }
  if (patch.feedFreshness !== undefined) account.feed.freshness = patch.feedFreshness as never;
  if (patch.admissionBlockReasons) account.admission_block_reasons = patch.admissionBlockReasons;
  if (patch.openOrderCount !== undefined) account.risk.open_order_count = patch.openOrderCount;
  if (patch.ordersInInterval !== undefined) account.risk.orders_in_interval = patch.ordersInInterval;
  if (patch.lossBlock) {
    account.effective_loss = {
      ...account.effective_loss,
      admission_blocked: true,
      block_reasons: patch.lossBlock,
    };
  }
  return session;
}
