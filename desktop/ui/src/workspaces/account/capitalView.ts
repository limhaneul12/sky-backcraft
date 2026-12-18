import { parseDecimal } from '@/lib/decimal';

type Rec = Record<string, unknown>;

const rec = (value: unknown): Rec | null =>
  value !== null && typeof value === 'object' && !Array.isArray(value) ? (value as Rec) : null;

/** A money or quantity field: the server's decimal string, or unknown. A JSON number is not trusted. */
const dec = (value: unknown): string | null => (typeof value === 'string' && parseDecimal(value) !== null ? value : null);

export interface CapitalView {
  accountCap: {
    maxCapital: string | null;
    maxOrder: string | null;
    maxDailyNotional: string | null;
    maxExposure: string | null;
    maxDailyLoss: string | null;
    heldFunds: string | null;
  } | null;
  allocated: string | null;
  strategyHeld: string | null;
  /** Signed: allocated cash less what the strategy has spent and reserved. */
  unreserved: string | null;
  availableForBuy: string | null;
  totalActiveAllocated: string | null;
  strategyLossUsed: string | null;
  effective: {
    perOrder: string | null;
    dailyNotional: string | null;
    exposure: string | null;
    strategyLoss: string | null;
    accountDailyLoss: string | null;
  };
  validForNewRisk: boolean | null;
}

/**
 * The session's `capital_allocation` (typed `Record<string, unknown>` at this boundary). Absent is
 * `null`: the session has no durable allocation record, which is not an allocation of zero. Every
 * field that is missing or malformed reads as unknown, never as "0".
 */
export function readCapital(raw: unknown): CapitalView | null {
  const root = rec(raw);
  if (!root) return null;
  const allocation = rec(root.allocation);
  const cap = rec(root.account_cap);
  const effective = rec(root.effective_limits);
  const cash = rec(rec(root.segregation)?.strategy_cash);
  return {
    accountCap: cap
      ? {
          maxCapital: dec(cap.max_account_capital_krw),
          maxOrder: dec(cap.max_account_order_notional_krw),
          maxDailyNotional: dec(cap.max_account_daily_notional_krw),
          maxExposure: dec(cap.max_account_asset_exposure_krw),
          maxDailyLoss: dec(cap.max_account_daily_loss_krw),
          heldFunds: dec(cap.account_held_funds_krw),
        }
      : null,
    allocated: dec(allocation?.allocated_amount_krw),
    strategyHeld: dec(allocation?.strategy_held_funds_krw),
    unreserved: dec(cash?.strategy_unreserved_krw),
    availableForBuy: dec(cash?.effective_available_for_buy_krw),
    totalActiveAllocated: dec(root.total_active_allocated_krw),
    strategyLossUsed: dec(root.strategy_loss_used_krw),
    effective: {
      perOrder: dec(effective?.max_order_notional_krw),
      dailyNotional: dec(effective?.max_daily_notional_krw),
      exposure: dec(effective?.max_asset_exposure_krw),
      strategyLoss: dec(effective?.max_strategy_loss_krw),
      accountDailyLoss: dec(effective?.max_account_daily_loss_krw),
    },
    validForNewRisk: typeof root.currently_valid_for_new_risk === 'boolean' ? root.currently_valid_for_new_risk : null,
  };
}

export type UnexplainedKind = 'none' | 'outflow' | 'inflow' | 'unknown';

/**
 * Which way the unexplained account difference points. Only an outflow (cash out, or any coin
 * out) is acknowledged by the owner on the desktop; an inflow is the AI's. A preview with no
 * usable amount at all, or one that does not parse, is `unknown`: nothing is offered for it.
 */
export function unexplainedKind(
  unexplained: { delta_krw: string | null; asset_deltas?: ReadonlyArray<{ delta: string }> } | null | undefined,
): UnexplainedKind {
  if (!unexplained) return 'none';
  const krw = parseDecimal(unexplained.delta_krw);
  const coins = (unexplained.asset_deltas ?? []).map((asset) => parseDecimal(asset.delta));
  if (coins.some((coin) => coin === null)) return 'unknown';
  const parts = [krw, ...coins].filter((part) => part !== null);
  if (parts.length === 0) return 'unknown';
  if (parts.some((part) => part.isNegative() && !part.isZero())) return 'outflow';
  return parts.some((part) => part.gt(0)) ? 'inflow' : 'unknown';
}
