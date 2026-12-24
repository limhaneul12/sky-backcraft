import type { AutomationSessionView, LiveRosterRowDto } from '@/lib/contracts';
import { decimalSign } from '@/lib/decimal';
import type { PositionHolding } from './types';

export type Freshness = 'FRESH' | 'DELAYED' | 'STALE' | 'UNAVAILABLE';

export function parseFreshness(raw: unknown): Freshness | 'UNRECOGNISED' {
  return raw === 'FRESH' || raw === 'DELAYED' || raw === 'STALE' || raw === 'UNAVAILABLE'
    ? raw
    : 'UNRECOGNISED';
}

/**
 * Fallback holding classification for raw `AutomationSessionView` reads from the public
 * `automation_session_query` tool (which does not include desktop roster annotations).
 * `LiveRosterRowDto` callers read the Rust-computed `row.holding` directly.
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

function isRosterRow(item: AutomationSessionView | LiveRosterRowDto): item is LiveRosterRowDto {
  return 'session' in item && typeof item.session === 'object' && item.session !== null;
}

/**
 * The LIVE positions a session list or roster shows, one row per account and market. Prefers the
 * server-classified `LiveRosterRowDto.holding` when available; falls back to balance inspection
 * only for raw `AutomationSessionView` lists.
 */
export function liveHeldPositions(
  items: readonly (AutomationSessionView | LiveRosterRowDto)[],
): HeldPositionRow[] {
  const rows = new Map<string, HeldPositionRow>();
  for (const item of items) {
    const session = isRosterRow(item) ? item.session : item;
    if (session.mode !== 'LIVE') continue;
    const holding = (isRosterRow(item) ? item.holding : undefined) ?? derivePositionHolding(session);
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
