import type {
  AutomationSessionView,
  CandleInterval,
  LiveOpsBundleResponse,
} from '@/lib/contracts';
import { type Freshness, derivePositionHolding, parseFreshness } from './holding';
import type {
  ManagementInputs,
  ManagementNote,
  ManagementReason,
  ManagementReasonCode,
  ManagementStatus,
  PositionHolding,
  PositionManagement,
  ReasonSeverity,
  StopLossState,
} from './types';

/**
 * "Is the open position being managed right now, and if not, why."
 *
 * Strategy decisions run only while the session is RUNNING, on each finalized
 * bar; there is no resting stop order at the exchange. The server's hard stop
 * also runs for a PAUSED session with no recovery reason and under the
 * account-flow fence, but not while an order or restart read-back is pending
 * (`hardStopRuns`); a not-RUNNING session still reads `unmanaged` here because
 * it makes no strategy decisions. Every input here is a Rust projection
 * already on the wire.
 *
 * Governing rule: a false "managed" or a false "flat" is the dangerous
 * failure. Anything unknown, unrecognised or not fresh degrades to `at-risk`
 * or `unmanaged`, never to calm.
 *
 * Reason -> status (held position):
 *   unmanaged  session state is not exactly RUNNING (known or not), a recovery
 *              reason is set, emergency latch, send switch off, account
 *              admission paused, live grant inactive, a non-waivable loss or
 *              reference block, an unresolved order on the account, the
 *              open-order limit reached, balance or feed freshness STALE /
 *              UNAVAILABLE / unrecognised, any admission code not listed here.
 *   at-risk    balance or feed freshness DELAYED (exits are refused until it
 *              is FRESH, but it normally recovers on the next read), the
 *              per-interval order limit reached or its count unknown, last
 *              finalized candle older than the tolerance or missing, the
 *              screen snapshot stale, a configured hard stop that is not
 *              armed, and an unknown position.
 *   managed    held and none of the above.
 *   flat       balance FRESH, zero, and the screen snapshot not stale.
 */

const INTERVAL_SECONDS: Record<CandleInterval, number> = {
  m1: 60,
  m5: 300,
  m15: 900,
  h1: 3600,
  h4: 14_400,
  d1: 86_400,
};

/** A candle stamped further ahead than this means the two clocks disagree. */
const CLOCK_SKEW_TOLERANCE_SECONDS = 5;

/**
 * Loss-reference reasons that only describe the loss value. Mirrors the
 * backend's waiver for risk-reducing orders (`exit_risk.rs`): when every
 * block reason is one of these, and the balance snapshot is fresh, exits are
 * still admitted and only entries are refused.
 */
const LOSS_VALUE_REASONS: ReadonlySet<string> = new Set([
  'DAILY_LOSS_LIMIT_REACHED',
  'DAILY_LOSS_UNKNOWN',
  'DAILY_START_BASELINE_MISSING',
  'DAILY_START_BASELINE_BLOCKED',
  'LIVE_ACTIVATION_LOSS_LIMIT_REACHED',
  'LIVE_ACTIVATION_REFERENCE_MISSING',
  'LIVE_ACTIVATION_REFERENCE_MARKS_PENDING',
  'LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH',
  'LIVE_ACTIVATION_CURRENT_MARK_UNSUPPORTED',
]);

function isLossValueCode(code: string): boolean {
  return LOSS_VALUE_REASONS.has(code) || code.startsWith('BASELINE:');
}

/** The backend writes the Rust `Debug` name after the colon: `Delayed`, `Stale`... */
function freshnessFromCodeSuffix(code: string): Freshness | 'UNRECOGNISED' {
  return parseFreshness(code.slice(code.indexOf(':') + 1).toUpperCase());
}

function isRecoveryState(session: AutomationSessionView): boolean {
  return session.state === 'NEEDS_RECONCILIATION' || session.recovery_reason !== null;
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

function feedTolerance(session: AutomationSessionView): {
  seconds: number;
  source: 'session' | 'fallback';
} {
  const declared = session.risk?.max_feed_age_seconds;
  if (isFiniteNumber(declared) && declared > 0) {
    return { seconds: declared, source: 'session' };
  }
  return { seconds: 2 * (INTERVAL_SECONDS[session.decision_interval] ?? 60), source: 'fallback' };
}

const KNOWN_STATE_REASON: Record<string, ManagementReasonCode> = {
  NEEDS_RECONCILIATION: 'SESSION_RECOVERY',
  PAUSED: 'SESSION_PAUSED',
  STOPPED: 'SESSION_STOPPED',
  BLOCKED_APPROVAL: 'SESSION_BLOCKED_APPROVAL',
  FAULTED: 'SESSION_FAULTED',
};

const ACCOUNT_FLOW_FENCE = 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION';

/**
 * The protective stop's own loss waiver (`protective_exit::loss_block_waived`): every loss-value
 * code, the stale current mark and the pending marks included, and the flow divergence. Any other
 * loss code turns the stop off.
 */
function protectiveLossWaived(codes: readonly string[]): boolean {
  return codes.length > 0 && codes.every((code) => code === 'LIVE_ACCOUNT_FLOW_UNRECONCILED' || isLossValueCode(code));
}

/**
 * Whether the server still sends this session's hard stop although it is not RUNNING
 * (`protective_exit.rs`; the Rust twin is `protective_stop_active`): a LIVE session PAUSED with no
 * recovery reason, or PAUSED or NEEDS_RECONCILIATION under the account-flow fence, holding coin with
 * an armed stop, and nothing else that refuses the stop's sell (another reason, a loss block the
 * stop does not waive, a base-coin shortfall). Fail closed: anything unrecognised reads as no stop.
 */
function protectiveStopActive(input: {
  session: AutomationSessionView;
  recoveryReason: string | null;
  reasons: readonly ManagementReason[];
  lossCodes: readonly string[];
  lossBlockedWithoutReason: boolean;
  position: PositionHolding;
  stopLoss: StopLossState;
}): boolean {
  const { session, recoveryReason } = input;
  const inScope =
    session.mode === 'LIVE' &&
    ((session.state === 'PAUSED' && (recoveryReason === null || recoveryReason === ACCOUNT_FLOW_FENCE)) ||
      (session.state === 'NEEDS_RECONCILIATION' && recoveryReason === ACCOUNT_FLOW_FENCE));
  const lossOk = input.lossCodes.length === 0 ? !input.lossBlockedWithoutReason : protectiveLossWaived(input.lossCodes);
  // It sells exactly the session's own coins and refuses when the venue holds fewer.
  const base = session.market.split('-')[1] ?? '';
  const unexplained = session.account_risk?.external_account_flow?.unexplained ?? null;
  const shortfall =
    unexplained !== null &&
    ((unexplained.asset_deltas ?? []).some((asset) => asset.currency === base && asset.delta.trim().startsWith('-')) ||
      (unexplained.blocked_reasons ?? []).includes('NON_KRW_POSITION_SHORTFALL'));
  return (
    inScope &&
    input.position === 'held' &&
    input.stopLoss === 'armed' &&
    lossOk &&
    !shortfall &&
    input.reasons.every(
      (reason) =>
        reason.code === 'SESSION_PAUSED' ||
        reason.code === 'SESSION_RECOVERY' ||
        (reason.code === 'EXIT_ORDERS_BLOCKED' && lossOk),
    )
  );
}

function stopLossState(session: AutomationSessionView): StopLossState {
  const protection = session.protection;
  if (!protection) return 'unknown';
  // The server reports `protection_active` only while RUNNING; outside it a trigger price shows
  // the stop is armed, and `protectiveStop` says whether it is still sent.
  if (protection.protection_active === true) return 'armed';
  if (session.state !== 'RUNNING' && protection.stop_loss_trigger_price != null) return 'armed';
  const hardStopLossBps = session.risk?.hard_stop_loss_bps;
  const configured = isFiniteNumber(hardStopLossBps) && hardStopLossBps > 0;
  return configured ? 'inactive' : 'none';
}

/** Collects reasons once per code+detail, keeping the first. */
class ReasonSet {
  private readonly seen = new Set<string>();
  readonly items: ManagementReason[] = [];
  add(code: ManagementReasonCode, severity: ReasonSeverity, detail: string | null = null): void {
    const key = `${code}|${detail ?? ''}`;
    if (this.seen.has(key)) return;
    this.seen.add(key);
    this.items.push({ code, severity, detail });
  }
}

function freshnessSeverity(level: Freshness | 'UNRECOGNISED'): ReasonSeverity {
  // DELAYED normally recovers on the next read; everything else, including a
  // level this build does not know, is treated as a standing refusal.
  return level === 'DELAYED' ? 'at-risk' : 'unmanaged';
}

function worstFreshness(levels: Array<Freshness | 'UNRECOGNISED'>): Freshness | 'UNRECOGNISED' | null {
  const order: Array<Freshness | 'UNRECOGNISED'> = ['UNRECOGNISED', 'UNAVAILABLE', 'STALE', 'DELAYED'];
  for (const level of order) if (levels.includes(level)) return level;
  return null;
}

export function derivePositionManagement(input: ManagementInputs): PositionManagement {
  const { session, nowMs } = input;
  const position = derivePositionHolding(session);
  const live = session.mode === 'LIVE';
  const running = session.state === 'RUNNING';
  const risk = session.account_risk ?? null;
  const tolerance = feedTolerance(session);
  const candleMs = session.last_finalized_candle_at ? Date.parse(session.last_finalized_candle_at) : NaN;
  const candleKnown = !Number.isNaN(candleMs);
  const skewSeconds = candleKnown ? (candleMs - nowMs) / 1000 : 0;
  const clockSkew = skewSeconds > CLOCK_SKEW_TOLERANCE_SECONDS;
  const ageSeconds = candleKnown ? Math.max(0, Math.floor((nowMs - candleMs) / 1000)) : null;

  const reasons = new ReasonSet();
  const notes: ManagementNote[] = [];
  const admissionCodes = [...(risk?.admission_block_reasons ?? [])];

  // Session state: anything but exactly RUNNING is a reason, known or not.
  if (!running) {
    const known = KNOWN_STATE_REASON[session.state];
    if (known) reasons.add(known, 'unmanaged');
    else reasons.add('SESSION_STATE_UNRECOGNISED', 'unmanaged', String(session.state));
  }
  // A recovery reason on a RUNNING, paused or stopped session is still recovery.
  const recoveryCode = admissionCodes.find((code) => code.startsWith('RECOVERY:'));
  const recoveryReason =
    session.recovery_reason ?? (recoveryCode ? recoveryCode.slice('RECOVERY:'.length) : null);
  // A start that never happened (BLOCKED_APPROVAL) already carries its reason in its own sentence.
  if (recoveryReason !== null && session.state !== 'BLOCKED_APPROVAL') reasons.add('SESSION_RECOVERY', 'unmanaged');

  if (input.emergencyLatched || risk?.risk.emergency_latched) reasons.add('EMERGENCY_LATCHED', 'unmanaged');
  // The process-level execution policy (fixed at server start) is not the runtime send switch:
  // with the policy off the switch cannot be turned on, so only the policy is named.
  const policyOff =
    live && (admissionCodes.includes('LIVE_TRADING_DISABLED') || risk?.capabilities.live_effects_enabled === false);
  if (live) {
    if (policyOff) reasons.add('LIVE_POLICY_OFF', 'unmanaged');
    else if (input.liveSendEnabled === false) reasons.add('SEND_SWITCH_OFF', 'unmanaged');
    // A switch or admission state that has no current read is neither off nor on. It cannot make
    // a held position "managed", so it is named as a risk instead of being left out.
    else if (input.liveSendEnabled == null) reasons.add('SEND_SWITCH_UNKNOWN', 'at-risk');
    if (input.orderAdmissionBlocked === true) reasons.add('ADMISSION_PAUSED', 'unmanaged');
    else if (!policyOff && input.orderAdmissionBlocked == null) reasons.add('ADMISSION_UNKNOWN', 'at-risk');
    if (risk && risk.risk.live_grant_active === false) reasons.add('LIVE_GRANT_INACTIVE', 'unmanaged');
  }

  // Backend admission codes (`compute_admission_block_reasons`) plus typed fields.
  const balanceLevels: Array<Freshness | 'UNRECOGNISED'> = [];
  const feedLevels: Array<Freshness | 'UNRECOGNISED'> = [];
  const lossCodes: string[] = [];
  if (risk) {
    const balanceLevel = parseFreshness(risk.balance.freshness);
    if (balanceLevel !== 'FRESH') balanceLevels.push(balanceLevel);
    const feedLevel = parseFreshness(risk.feed.freshness);
    if (feedLevel !== 'FRESH') feedLevels.push(feedLevel);
    if (risk.effective_loss.admission_blocked) lossCodes.push(...risk.effective_loss.block_reasons);
  }
  const lossBlockedWithoutReason = risk?.effective_loss.admission_blocked === true && lossCodes.length === 0;
  for (const code of admissionCodes) {
    if (code.startsWith('RECOVERY:')) continue;
    switch (code) {
      case 'SESSION_NOT_RUNNING':
        // Already reported from the state; if the state says RUNNING the two disagree.
        if (running) reasons.add('ADMISSION_UNRECOGNISED', 'unmanaged', code);
        continue;
      case 'EMERGENCY_STOP_LATCHED':
        reasons.add('EMERGENCY_LATCHED', 'unmanaged');
        continue;
      case 'ORDER_ADMISSION_BLOCKED':
        reasons.add('ADMISSION_PAUSED', 'unmanaged');
        continue;
      case 'LIVE_TRADING_DISABLED':
        reasons.add('LIVE_POLICY_OFF', 'unmanaged');
        continue;
      case 'LIVE_GRANT_INACTIVE':
        reasons.add('LIVE_GRANT_INACTIVE', 'unmanaged');
        continue;
      case 'UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED':
        reasons.add('UNRESOLVED_ORDER', 'unmanaged');
        continue;
      case 'OPEN_ORDER_LIMIT_REACHED':
        reasons.add('OPEN_ORDER_LIMIT', 'unmanaged');
        continue;
      case 'INTERVAL_ORDER_LIMIT_REACHED':
        reasons.add('INTERVAL_ORDER_LIMIT', 'at-risk');
        continue;
      // These only block new risk: exits and the hard stop stay admitted (`validate_shared_order_risk`).
      case 'CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK':
      case 'CAPITAL_ALLOCATION_REQUIRED':
      case 'LIVE_ENTRY_EXIT_GUARANTEE_MISSING':
      case 'STRATEGY_LOSS_LIMIT_REACHED':
        continue;
      case 'ASSET_EXPOSURE_UNKNOWN':
        // The exposure cap is waived for exits; this only blocks new risk.
        notes.push({ code: 'ASSET_EXPOSURE_UNKNOWN', detail: null });
        continue;
      default:
    }
    if (code.startsWith('BALANCE_SNAPSHOT_NOT_FRESH')) {
      balanceLevels.push(freshnessFromCodeSuffix(code));
    } else if (code.startsWith('FINALIZED_FEED_NOT_FRESH')) {
      feedLevels.push(freshnessFromCodeSuffix(code));
    } else if (isLossValueCode(code) || lossCodes.includes(code)) {
      if (!lossCodes.includes(code)) lossCodes.push(code);
    } else {
      // A code this build does not know can never read as calm.
      reasons.add('ADMISSION_UNRECOGNISED', 'unmanaged', code);
    }
  }

  const balanceWorst = worstFreshness(balanceLevels);
  if (balanceWorst) {
    reasons.add('BALANCE_NOT_FRESH', freshnessSeverity(balanceWorst), balanceWorst);
  }
  const feedWorst = worstFreshness(feedLevels);
  if (feedWorst) {
    reasons.add('FEED_NOT_FRESH', freshnessSeverity(feedWorst), feedWorst);
  }

  // Loss block: exits stay admitted only for loss-value reasons AND a fresh balance.
  const balanceFresh = balanceWorst === null;
  const nonWaivable = lossCodes.filter((code) => !isLossValueCode(code));
  if (lossCodes.length > 0 || lossBlockedWithoutReason) {
    if (nonWaivable.length > 0 || lossBlockedWithoutReason || !balanceFresh) {
      const shown = nonWaivable.length > 0 ? nonWaivable : lossCodes;
      reasons.add('EXIT_ORDERS_BLOCKED', 'unmanaged', shown.join(', ') || null);
    } else {
      notes.push({ code: 'ENTRIES_BLOCKED_BY_LOSS_LIMIT', detail: null });
    }
  }

  // Order-loop guards apply to exits too (`validate_shared_order_risk`: `>=`).
  if (risk) {
    const open = risk.risk.open_order_count;
    const openLimit = risk.risk.open_order_limit;
    if (isFiniteNumber(open) && isFiniteNumber(openLimit) && open >= openLimit) {
      reasons.add('OPEN_ORDER_LIMIT', 'unmanaged', `${open}/${openLimit}`);
    }
    const used = risk.risk.orders_in_interval;
    const limit = risk.risk.orders_per_interval_limit;
    if (used === null || !isFiniteNumber(used)) {
      reasons.add('INTERVAL_ORDER_LIMIT', 'at-risk', 'unknown');
    } else if (isFiniteNumber(limit) && used >= limit) {
      reasons.add('INTERVAL_ORDER_LIMIT', 'at-risk', `${used}/${limit}`);
    }
  }

  // Secondary, UI-clock checks on the candle.
  if (running) {
    if (!candleKnown) reasons.add('NO_FINALIZED_CANDLE', 'at-risk');
    else if (ageSeconds !== null && ageSeconds > tolerance.seconds) reasons.add('CANDLE_STALE', 'at-risk');
  }
  if (clockSkew) {
    notes.push({ code: 'CLOCK_SKEW_CANDLE_IN_FUTURE', detail: `${Math.round(skewSeconds)}` });
  }
  if (input.viewStale) reasons.add('VIEW_STALE', 'at-risk');

  const stopLoss = stopLossState(session);
  if (stopLoss === 'inactive') reasons.add('STOP_LOSS_NOT_ARMED', 'at-risk');
  const protectiveStop = protectiveStopActive({
    session,
    recoveryReason,
    reasons: reasons.items,
    lossCodes,
    lossBlockedWithoutReason,
    position,
    stopLoss,
  });
  if (session.unresolved_order_count > 0) {
    notes.push({ code: 'SESSION_OPEN_ORDERS', detail: String(session.unresolved_order_count) });
  }

  let status: ManagementStatus;
  let finalReasons: ManagementReason[];
  const severityRank = (reason: ManagementReason) => (reason.severity === 'unmanaged' ? 0 : 1);
  const sorted = [...reasons.items].sort((a, b) => severityRank(a) - severityRank(b));
  if (position === 'none') {
    // Flat also needs a current picture: a stale screen cannot vouch for it.
    if (input.viewStale) {
      status = 'at-risk';
      finalReasons = [{ code: 'POSITION_UNKNOWN', severity: 'at-risk', detail: 'view-stale' }, ...sorted.filter((r) => r.code === 'VIEW_STALE')];
    } else {
      status = 'flat';
      finalReasons = [];
    }
  } else if (position === 'unknown') {
    status = 'at-risk';
    const detail = balanceWorst ? `balance-${balanceWorst}` : risk ? 'balance-total-missing' : 'no-account-risk';
    finalReasons = [...sorted, { code: 'POSITION_UNKNOWN', severity: 'at-risk', detail }];
  } else if (sorted.some((reason) => reason.severity === 'unmanaged')) {
    status = 'unmanaged';
    finalReasons = sorted;
  } else if (sorted.length > 0) {
    status = 'at-risk';
    finalReasons = sorted;
  } else {
    status = 'managed';
    finalReasons = [];
  }
  // A held position already carries its recovery state as a reason; a flat one gets a quiet note.
  if (status === 'flat' && isRecoveryState(session)) {
    notes.unshift({ code: 'SESSION_RECOVERY', detail: null });
  }

  return {
    status,
    position,
    reasons: finalReasons,
    notes,
    stopLoss,
    lastFinalizedAgeSeconds: ageSeconds,
    maxFeedAgeSeconds: tolerance.seconds,
    maxFeedAgeSource: tolerance.source,
    lastFinalizedCandleAt: session.last_finalized_candle_at,
    recoveryReason,
    sessionState: String(session.state),
    canResume: risk ? risk.capabilities.can_resume : null,
    orderControlAvailable: input.orderControlAvailable ?? null,
    protectiveStop,
  };
}

/**
 * Reads the shared control state off the bundle. The bundle's own
 * `live_send_enabled` is a plain boolean that is `false` when no control
 * service answered, so it cannot tell "off" from "unknown"; the control
 * projections can.
 */
export function controlInputsFromBundle(
  bundle: Pick<
    LiveOpsBundleResponse,
    'trading_control' | 'live_order_control' | 'emergency_latched'
  >,
  _session: AutomationSessionView,
): Pick<ManagementInputs, 'liveSendEnabled' | 'orderAdmissionBlocked' | 'emergencyLatched' | 'orderControlAvailable'> {
  const order = bundle.live_order_control;
  const trading = bundle.trading_control;
  return {
    // `capabilities.live_effects_enabled` is the server's start-up policy, not this switch, so it
    // is not a fallback: an unanswered switch stays unknown.
    liveSendEnabled: order?.live_trading_enabled ?? trading?.live_trading_enabled ?? null,
    // With the policy off the trading-control projection reports admission as blocked whatever
    // the stored state is, so it cannot vouch for a pause then.
    orderAdmissionBlocked:
      trading?.state === 'DISABLED_BY_CONFIG'
        ? (order?.order_admission_blocked ?? null)
        : (trading?.order_admission_blocked ?? order?.order_admission_blocked ?? null),
    emergencyLatched: bundle.emergency_latched,
    orderControlAvailable: order?.live_order_control_available ?? null,
  };
}
