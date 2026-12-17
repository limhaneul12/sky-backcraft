import type { LiveOpsBundleResponse } from '@/lib/contracts';
import { formatKrw, formatPrice, formatQty, parseDecimal, ratioPercent } from '@/lib/decimal';
import { labelOfDecisionAction, labelOfExecutionState, labelOfOrderSide, labelOfOrderState } from '@/lib/liveops/labels';
import type { GateModel } from '@/lib/liveops/readiness';

/** Unknown stays `null`; nothing here turns a missing value into zero. */
export interface LiveFacts {
  equity: { krw: string | null; observedAt: string | null };
  loss: { usedKrw: string | null; limitKrw: string | null; ratioPct: number | null };
  /** The server's two numbers, each as sent; no subtraction and no default. */
  holding: { symbol: string | null; accountTotal: string | null; strategyBought: string | null; unavailableReason: string | null };
}

/** A quantity that does not parse is unknown, not zero. */
const known = (value: string | null | undefined): string | null => (value && parseDecimal(value) !== null ? value : null);

export function deriveLiveFacts(bundle: LiveOpsBundleResponse, gate: GateModel): LiveFacts {
  // The debrief is the only account valuation the projection carries, and only for its own day.
  const debrief = bundle.dashboard?.daily_debrief ?? null;
  const equityKnown = debrief && debrief.kst_date === bundle.server_kst_date && parseDecimal(debrief.observed_equity_krw) !== null;

  const lossCell = gate.cells.find((cell) => cell.id === 'daily_loss');
  const used = lossCell?.rawValueKrw ?? null;
  const limit = lossCell?.rawLimitKrw ?? null;
  const usable = parseDecimal(used) !== null && parseDecimal(limit) !== null;

  // `live_status` is absent from a server older than this app: both numbers then read unknown.
  const holdings = bundle.live_status?.holdings ?? null;

  return {
    equity: {
      krw: equityKnown && debrief ? debrief.observed_equity_krw : null,
      observedAt: equityKnown && debrief ? debrief.observed_equity_at_utc : null,
    },
    loss: {
      usedKrw: parseDecimal(used) !== null ? used : null,
      limitKrw: parseDecimal(limit) !== null ? limit : null,
      ratioPct: usable ? ratioPercent(used, limit) : null,
    },
    holding: {
      symbol: holdings?.symbol ?? null,
      accountTotal: known(holdings?.account_total_quantity),
      strategyBought: known(holdings?.strategy_bought_quantity),
      unavailableReason: holdings?.unavailable_reason ?? null,
    },
  };
}

export interface ActivityRow {
  key: string;
  at: string | null;
  kind: '체결' | '주문' | '판단';
  text: string;
}

const RECENT_ROWS = 5;

/**
 * The newest rows of what the screen already loaded. A decision that held or was not evaluated
 * happens every bar and would push out everything else, so only decisions that asked to trade
 * are listed.
 */
export function deriveRecentActivity(bundle: LiveOpsBundleResponse, masked: boolean): ActivityRow[] {
  const rows: ActivityRow[] = [];
  for (const fill of bundle.fills ?? []) {
    rows.push({
      key: `fill:${fill.trade_uuid}`,
      at: fill.observed_at_utc,
      kind: '체결',
      text: `${labelOfOrderSide(fill.side)} ${formatQty(fill.volume, { masked })} · ${formatPrice(fill.price_krw, { masked })}`,
    });
  }
  for (const order of bundle.orders ?? []) {
    rows.push({
      key: `order:${order.client_identifier}`,
      at: order.updated_at_utc,
      kind: '주문',
      text: `${labelOfOrderSide(order.side)} ${labelOfOrderState(order.state, order.executed_volume)} · ${formatKrw(order.requested_notional_krw, { masked })}`,
    });
  }
  for (const decision of bundle.decisions ?? []) {
    const action = decision.constrained_action;
    if (action !== 'BUY' && action !== 'SELL') continue;
    rows.push({
      key: `decision:${decision.saved_fact_digest}`,
      at: decision.decision_time,
      kind: '판단',
      text: `${labelOfDecisionAction(action)} 판단 · ${labelOfExecutionState(decision.execution_state)}`,
    });
  }
  const time = (row: ActivityRow) => {
    const ms = Date.parse(row.at ?? '');
    return Number.isFinite(ms) ? ms : Number.NEGATIVE_INFINITY;
  };
  return rows.sort((a, b) => time(b) - time(a)).slice(0, RECENT_ROWS);
}
