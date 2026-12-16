import type { AutomationSessionView } from '@/lib/contracts';
import { decimalSign } from '@/lib/decimal';
import type { PositionHolding } from './types';

export type Freshness = 'FRESH' | 'DELAYED' | 'STALE' | 'UNAVAILABLE';

export function parseFreshness(raw: unknown): Freshness | 'UNRECOGNISED' {
  return raw === 'FRESH' || raw === 'DELAYED' || raw === 'STALE' || raw === 'UNAVAILABLE'
    ? raw
    : 'UNRECOGNISED';
}

/**
 * Whether the account holds the asset, from the balance projection only.
 * Flat needs a zero balance the backend calls FRESH; a zero from a balance
 * that is late, stale or unavailable may predate a fill.
 */
export function derivePositionHolding(session: AutomationSessionView): PositionHolding {
  const risk = session.account_risk;
  if (!risk) return 'unknown';
  const base = decimalSign(risk.balance.base_total);
  if (base === 'positive') return 'held';
  if (base === 'zero') {
    return parseFreshness(risk.balance.freshness) === 'FRESH' ? 'none' : 'unknown';
  }
  // Balance total missing: a positive exposure still proves a holding.
  return decimalSign(risk.risk.asset_exposure_krw) === 'positive' ? 'held' : 'unknown';
}

interface HeldPositionRow {
  key: string;
  market: string;
  quantity: string | null | undefined;
  state: string;
  holding: 'held' | 'unknown';
}

/**
 * The LIVE positions a session list shows, one row per account and market. A held position is
 * listed with its quantity; one that cannot be told (the balance is late or missing) is listed
 * as unknown rather than left out, because losing management leaves it unprotected either way.
 */
export function liveHeldPositions(items: readonly AutomationSessionView[]): HeldPositionRow[] {
  const rows = new Map<string, HeldPositionRow>();
  for (const session of items) {
    if (session.mode !== 'LIVE') continue;
    const holding = derivePositionHolding(session);
    if (holding === 'none') continue;
    // A closed session with no readable balance says nothing about the account.
    if (holding === 'unknown' && session.state === 'STOPPED') continue;
    const key = `${session.account_identity}|${session.market}`;
    const existing = rows.get(key);
    if (existing && (existing.holding === 'held' || holding === 'unknown')) continue;
    rows.set(key, {
      key,
      market: session.market,
      quantity: session.account_risk?.balance.base_total,
      state: session.state,
      holding,
    });
  }
  return [...rows.values()];
}
