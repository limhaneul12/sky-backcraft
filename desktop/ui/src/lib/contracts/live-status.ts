import type { DecimalString, UtcTimestamp } from './common';

/**
 * Server-computed LIVE status: the one answer to "what state is this and what do I do now" that
 * the desktop band and the AI agent both read. Mirrors `LiveStatusProjection`
 * (skill_backcraft/cli_skill_guide/schema/live-status-projection.json); the client renders it and derives nothing from it.
 */
export type LiveStatusState =
  | 'RUNNING'
  | 'PAUSED'
  | 'NEEDS_RECONCILIATION'
  | 'ACCOUNT_FEED_DOWN'
  | 'NO_SESSION'
  | 'WINDOW_ENDED_GUARDING_STOP'
  | 'OUTSIDE_WINDOW'
  | 'STOPPED_HOLDING_RECORD'
  | 'STOPPED'
  | 'FAULTED'
  | 'NEEDS_ATTENTION'
  | 'ENTRY_BLOCKED'
  | 'EMERGENCY_STOPPED'
  | 'UNKNOWN';

/** The one next step the status names; every step is an existing, separately confirmed flow. */
export type LiveNextActionId = 'NONE' | 'RELEASE' | 'ACK' | 'REFRESH' | 'RESUME' | 'RESTART_ACCOUNT_FEED';

export type LiveActionWho = 'NONE' | 'AI' | 'AI_OR_OWNER' | 'OWNER_DESKTOP';

export interface LiveNextAction {
  id: LiveNextActionId;
  label_ko: string;
  enabled: boolean;
  /** Plain-language reason beside a disabled step; never a raw code. */
  disabled_reason_ko: string | null;
  who: LiveActionWho;
  /** MCP tool and action an AI would call, e.g. `automation_session_write resume`. */
  tool_hint: string | null;
  target_session_id: string | null;
}

/** Read-only strategy window of the projected session. */
export interface LiveStrategyWindow {
  active_from: UtcTimestamp | null;
  active_until: UtcTimestamp | null;
  ended: boolean;
}

/** Exactly two holding numbers: what the account really holds and what the strategy bought. */
export interface LiveHoldingsFacts {
  /** Base asset code of the projected market, e.g. `BTC`. */
  symbol: string;
  /** Account balance of `symbol` including locked quantity; null when not freshly read. */
  account_total_quantity: DecimalString | null;
  /** Sum of strategy-owned quantity over the account's LIVE sessions on this market. */
  strategy_bought_quantity: DecimalString | null;
  unavailable_reason: string | null;
}

/** What one amount beside the sentence measures. */
export type LiveStatusAmountKind =
  | 'ACCOUNT_FLOW_DIFFERENCE_KRW'
  | 'ACCOUNT_FLOW_DIFFERENCE_ASSET'
  | 'LAST_AUTO_ACKNOWLEDGED_DEPOSIT_KRW'
  | 'LOSS_USED_KRW'
  | 'LOSS_LIMIT_KRW'
  | 'LOSS_REMAINING_KRW'
  | 'OPEN_ORDER_LOCKED_KRW'
  | 'CAPITAL_ALLOCATED_KRW'
  | 'CAPITAL_AVAILABLE_FOR_BUY_KRW'
  | 'ACCOUNT_HOLDING_QUANTITY'
  | 'STRATEGY_BOUGHT_QUANTITY';

/** One amount the cause sentence names, for a client that reads numbers rather than prose. */
export interface LiveStatusAmount {
  kind: LiveStatusAmountKind;
  label_ko: string;
  /** Exact decimal, signed for an account-flow difference. */
  value: DecimalString;
  /** `KRW`, or the asset code of a quantity. */
  unit: string;
}

export interface LiveStatusProjection {
  as_of_utc: UtcTimestamp;
  session_id: string | null;
  market: string | null;
  state: LiveStatusState;
  headline_ko: string;
  cause_ko: string;
  /** A held position that nothing is protecting: announced as an alert. */
  alert: boolean;
  strategy_window: LiveStrategyWindow | null;
  next_action: LiveNextAction;
  holdings: LiveHoldingsFacts | null;
  /** Raw reason codes and ids, for the "details" disclosure only. */
  detail_codes: string[];
  /**
   * The amounts `cause_ko` names, on the `live_status` tool only; the desktop bundle omits them
   * and its sentences carry none. Render any amount through `MoneyValue` so the balance mask holds.
   */
  amounts?: LiveStatusAmount[];
}
