import type {
  AutomationSessionView,
  CandleInterval,
  LiveOpsBundleResponse,
} from '@/lib/contracts';
import { decimalSign } from '@/lib/decimal';
import { EMERGENCY_CLEAR_FACT, SEND_OFF_LABEL, SEND_OFF_STEP, remedy, renderRemedy, type Remedy } from './remedy';

/**
 * "Is the open position being managed right now, and if not, why."
 *
 * Stop-loss is evaluated only while the session is RUNNING, on each finalized
 * bar; there is no resting stop order at the exchange. Every input here is a
 * Rust projection already on the wire.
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

export type ManagementStatus = 'managed' | 'unmanaged' | 'at-risk' | 'flat';

/** Whether the account holds the session's base asset. `unknown` is its own answer. */
export type PositionHolding = 'held' | 'none' | 'unknown';

export type ReasonSeverity = 'unmanaged' | 'at-risk';

export type ManagementReasonCode =
  | 'SESSION_RECOVERY'
  | 'SESSION_PAUSED'
  | 'SESSION_STOPPED'
  | 'SESSION_BLOCKED_APPROVAL'
  | 'SESSION_FAULTED'
  | 'SESSION_STATE_UNRECOGNISED'
  | 'LIVE_POLICY_OFF'
  | 'SEND_SWITCH_OFF'
  | 'SEND_SWITCH_UNKNOWN'
  | 'ADMISSION_PAUSED'
  | 'ADMISSION_UNKNOWN'
  | 'EMERGENCY_LATCHED'
  | 'LIVE_GRANT_INACTIVE'
  | 'EXIT_ORDERS_BLOCKED'
  | 'UNRESOLVED_ORDER'
  | 'OPEN_ORDER_LIMIT'
  | 'INTERVAL_ORDER_LIMIT'
  | 'BALANCE_NOT_FRESH'
  | 'FEED_NOT_FRESH'
  | 'ADMISSION_UNRECOGNISED'
  | 'CANDLE_STALE'
  | 'NO_FINALIZED_CANDLE'
  | 'POSITION_UNKNOWN'
  | 'VIEW_STALE'
  | 'STOP_LOSS_NOT_ARMED';

export interface ManagementReason {
  code: ManagementReasonCode;
  severity: ReasonSeverity;
  /** Raw wire value or freshness level the sentence should show as given. */
  detail: string | null;
}

/** Quiet context that never changes the status by itself. */
export type ManagementNoteCode =
  | 'SESSION_RECOVERY'
  | 'ENTRIES_BLOCKED_BY_LOSS_LIMIT'
  | 'ASSET_EXPOSURE_UNKNOWN'
  | 'SESSION_OPEN_ORDERS'
  | 'CLOCK_SKEW_CANDLE_IN_FUTURE';

export interface ManagementNote {
  code: ManagementNoteCode;
  detail: string | null;
}

/**
 * Hard stop-loss, shown beside the status for any held position.
 * `none` is a legitimate configuration; `unknown` is never read as armed.
 */
export type StopLossState = 'armed' | 'none' | 'inactive' | 'unknown';

export interface PositionManagement {
  status: ManagementStatus;
  position: PositionHolding;
  /** Most severe first. Empty for `managed` and `flat`. */
  reasons: ManagementReason[];
  notes: ManagementNote[];
  stopLoss: StopLossState;
  /** Seconds since the last finalized candle closed; null when none was recorded or the clock is unparseable. */
  lastFinalizedAgeSeconds: number | null;
  maxFeedAgeSeconds: number;
  maxFeedAgeSource: 'session' | 'fallback';
  lastFinalizedCandleAt: string | null;
  /** Raw wire value of `recovery_reason`, shown as given. */
  recoveryReason: string | null;
  /** The wire `state`, raw. */
  sessionState: string;
  /** `capabilities.can_resume`; null when the projection is absent. */
  canResume: boolean | null;
  /** `live_order_control_available`: a shared send gate exists, so a disabled code means it is off. */
  orderControlAvailable?: boolean | null;
}

export interface ManagementInputs {
  session: AutomationSessionView;
  nowMs: number;
  /** The shared send switch. null = the control projection did not say. */
  liveSendEnabled: boolean | null;
  /** Account-wide order admission paused. null = the control projection did not say. */
  orderAdmissionBlocked: boolean | null;
  emergencyLatched?: boolean;
  /** `live_order_control_available`; null = the control projection did not say. */
  orderControlAvailable?: boolean | null;
  /** The screen's own snapshot is old or failed to refresh, so state may have moved on. */
  viewStale?: boolean;
}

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

type Freshness = 'FRESH' | 'DELAYED' | 'STALE' | 'UNAVAILABLE';

function parseFreshness(raw: unknown): Freshness | 'UNRECOGNISED' {
  return raw === 'FRESH' || raw === 'DELAYED' || raw === 'STALE' || raw === 'UNAVAILABLE'
    ? raw
    : 'UNRECOGNISED';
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

export interface HeldPositionRow {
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

function stopLossState(session: AutomationSessionView): StopLossState {
  const protection = session.protection;
  if (!protection) return 'unknown';
  if (protection.protection_active === true) return 'armed';
  const configured = isFiniteNumber(session.risk?.hard_stop_loss_bps) && session.risk.hard_stop_loss_bps! > 0;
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
  if (recoveryReason !== null) reasons.add('SESSION_RECOVERY', 'unmanaged');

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

/* ==================== Operator copy ==================== */

const RECOVERY_REASON_KO: Record<string, string> = {
  MISSING_FINALIZED_CANDLE_GAP: '확정 봉이 중간에 비어 있고 거래 없는 분을 확인하지 못했습니다',
  FIRST_POST_START_CANDLE_MISSING: '시작 후 첫 확정 봉이 없고 거래 없는 분을 확인하지 못했습니다',
  CANDLE_BACKLOG_EXCEEDS_FEED_PAGE: '앱이 오래 멈춰 있어 밀린 봉이 한 번에 읽을 수 있는 양을 넘었습니다',
  SOURCE_COVERAGE_GAP: '정책이 보는 다른 봉·종목의 데이터가 한 번에 읽을 수 있는 양보다 많이 비었습니다',
  PROVIDER_ABSENCE_PROOF_CONTRADICTED: '거래소의 "거래 없음" 확인이 실제 봉과 모순됩니다',
  PROVIDER_ABSENCE_EVIDENCE_CORRUPT: '"거래 없음" 확인 증거가 손상되었습니다',
  PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT: '"거래 없음" 확인 증거가 허용 크기를 넘었습니다',
  PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED: '"거래 없음" 확인 증거의 시각이 미래입니다',
  PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT: '거래소의 "거래 없음" 확인이 제한 시간 안에 오지 않았습니다',
  AWAITING_PROVIDER_ABSENCE_CONFIRMATION: '거래소의 거래 없는 분 확인을 기다리는 중입니다',
  PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK: '재시작 뒤 계좌·주문 대조가 끝나지 않았습니다',
  ORDER_READBACK_REQUIRED: '주문 상태를 읽지 못해 대조가 필요합니다',
  LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION: '계좌 자금 흐름이 세션 기록과 달라 대조가 필요합니다',
  LIVE_TRADING_DISABLED: '이 서버에서 실주문 실행이 허용되어 있지 않아 세션이 멈췄습니다',
  LIVE_GRANT_INACTIVE: '세션을 시작할 때 거래 제어가 실행 중이 아니어서 세션이 멈췄습니다',
};

/** The recovery reasons this build explains; every one needs a pinned remedy kind in `remedies.test.ts`. */
export const KNOWN_RECOVERY_HEADS: readonly string[] = Object.keys(RECOVERY_REASON_KO);

function recoveryHead(code: string): string {
  return code.split(':', 1)[0] ?? code;
}

/**
 * One Korean sentence for a `recovery_reason` code. A code with a `:detail`
 * suffix maps by its head; an unknown code is shown raw, never hidden.
 */
export function describeRecoveryReason(code: string, orderControlAvailable?: boolean | null): string {
  const head = recoveryHead(code);
  if (head === 'LIVE_TRADING_DISABLED' && orderControlAvailable === true) return `${SEND_OFF_LABEL}. 세션이 멈췄습니다`;
  return RECOVERY_REASON_KO[head] ?? `알 수 없는 복구 사유입니다 (${code})`;
}

/** Gap and evidence reasons the store will not resume (docs/live-trading-mcp.md, "Missing finalized candles"). */
const NOT_RESUMABLE_RECOVERY: ReadonlySet<string> = new Set([
  'MISSING_FINALIZED_CANDLE_GAP',
  'FIRST_POST_START_CANDLE_MISSING',
  'CANDLE_BACKLOG_EXCEEDS_FEED_PAGE',
  'SOURCE_COVERAGE_GAP',
  'PROVIDER_ABSENCE_PROOF_CONTRADICTED',
  'PROVIDER_ABSENCE_EVIDENCE_CORRUPT',
  'PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT',
  'PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED',
  'PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT',
]);

/** What the session's own state adds to a recovery reason: a user pause or stop outlives the reason. */
export interface RecoveryContext {
  state?: string | null;
  orderControlAvailable?: boolean | null;
}

const RESTART_CONDITIONS =
  '거래 제어가 실행 중이고 서버가 실주문 실행을 허용하며, 잔고·시세가 최신이고 미확정 주문이 없고 손실 기준이 검증되어야 합니다';

export function recoveryRemedy(code: string | null, context: RecoveryContext = {}): Remedy {
  if (code === null) return remedy('none', '복구 사유가 기록되지 않았습니다. 세션 상태를 확인하세요');
  const head = recoveryHead(code);
  if (NOT_RESUMABLE_RECOVERY.has(head)) return remedy('operator:new-session', '이 세션은 재개할 수 없습니다');
  switch (head) {
    case 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK':
      // A restart never leaves trading control running (a running one is paused at start-up), so
      // the session cannot come back until control is started or resumed.
      return context.state === 'PAUSED' || context.state === 'STOPPED'
        ? remedy(
            'operator:resume-session',
            `재시작 뒤 거래 제어는 실행 중으로 남지 않습니다. 복구 사유가 풀리려면 ${RESTART_CONDITIONS}. 사유가 풀려도 일시정지였던 세션은 일시정지로 남습니다`,
          )
        : remedy(
            'operator:resume-trading-control',
            `재시작 뒤 거래 제어는 실행 중으로 남지 않습니다. 서버가 세션을 RUNNING으로 되돌리려면 ${RESTART_CONDITIONS}`,
          );
    case 'ORDER_READBACK_REQUIRED':
      return remedy(
        'wait-server',
        '주문 대조가 끝나면 서버가 풀어 줍니다. 계좌의 모든 주문이 종료되고, 거래 제어가 실행 중이며, 잔고·시세가 최신이어야 합니다',
      );
    case 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION':
      return remedy(
        'operator:acknowledge-flow',
        '계좌 잔고(원화 또는 코인)가 장부와 다릅니다',
      );
    case 'LIVE_TRADING_DISABLED':
      return context.orderControlAvailable === true
        ? remedy('none', `이 세션은 재개할 수 없습니다. ${SEND_OFF_STEP}`)
        : remedy('operator:server-setting', '이 세션은 재개할 수 없습니다. 서버가 실주문 실행을 허용하지 않아 멈췄습니다');
    case 'LIVE_GRANT_INACTIVE':
      return remedy(
        'operator:new-session',
        '이 세션은 재개할 수 없고 중지만 가능합니다. 새 LIVE 세션은 거래 제어가 실행 중이고 서버가 실주문 실행을 허용하며 긴급 정지가 없을 때만 승인 대기 없이 시작됩니다',
      );
    case 'AWAITING_PROVIDER_ABSENCE_CONFIRMATION':
      return remedy(
        'wait-server',
        '거래소의 거래 없는 분 확인을 기다리는 중이며, 허용 시간을 넘기면 세션이 복구 상태로 바뀝니다',
      );
    default:
      return remedy('none', '이 앱이 해석하지 못하는 복구 사유입니다. 세션 상태와 서버 로그를 확인하세요');
  }
}

export function recoveryRestore(code: string | null, context: RecoveryContext = {}): string {
  return renderRemedy(recoveryRemedy(code, context)) ?? '';
}

/**
 * The step for a held position whose session is paused or needs reconciliation, specific to
 * why it is held. `null` when the session is in neither state.
 */
export function unevaluatedHeldRemedy(m: PositionManagement): Remedy | null {
  if (m.sessionState === 'PAUSED') {
    if (m.recoveryReason) {
      return withPrefix('복구 사유가 있어 재개할 수 없습니다', recoveryRemedy(m.recoveryReason, { state: 'PAUSED', orderControlAvailable: m.orderControlAvailable }));
    }
    return m.canResume === true
      ? remedy('operator:resume-session')
      : remedy('exchange-manual', '서버가 지금은 재개할 수 있다고 알리지 않았습니다');
  }
  if (m.sessionState === 'NEEDS_RECONCILIATION') {
    return m.recoveryReason
      ? recoveryRemedy(m.recoveryReason, { state: 'NEEDS_RECONCILIATION', orderControlAvailable: m.orderControlAvailable })
      : remedy('none', '복구 사유가 기록되지 않았습니다. 세션 상태를 확인하세요');
  }
  return null;
}

export interface ReasonCopy {
  /** What is happening, in plain Korean. */
  sentence: string;
  /** How to restore management, rendered from `remedy`. The "protect the position now" step comes first and is fixed. */
  restore: string;
  /** The typed step behind `restore`; `remedies.test.ts` pins its kind per reason. */
  remedy: Remedy;
}

/** The one thing that protects the position while management is lost. */
export const PROTECT_NOW =
  '먼저 업비트에서 보유 수량을 확인하고 직접 청산할지 판단하세요';

export function formatSpan(seconds: number): string {
  if (seconds < 60) return `${seconds}초`;
  if (seconds < 3600) return `${Math.round(seconds / 60)}분`;
  return `${Math.round((seconds / 3600) * 10) / 10}시간`;
}

const FRESHNESS_KO: Record<string, string> = {
  DELAYED: '지연',
  STALE: '오래됨',
  UNAVAILABLE: '없음',
};

function freshnessKo(detail: string | null): string {
  return detail && FRESHNESS_KO[detail] ? FRESHNESS_KO[detail]! : `알 수 없음(${detail ?? '—'})`;
}

type ReasonEntry = (m: PositionManagement, detail: string | null) => { sentence: string; remedy: Remedy };

const NEW_LIVE_START =
  '새 LIVE 세션은 거래 제어가 실행 중이고 서버가 실주문 실행을 허용하며 긴급 정지가 없을 때만 승인 대기 없이 시작됩니다';

/**
 * One entry per reason code. Adding a reason (for example "awaiting the
 * exchange's confirmation since T") is one new code plus one entry here.
 * The restore text is always rendered from the entry's typed remedy.
 */
const REASON_COPY: Record<ManagementReasonCode, ReasonEntry> = {
  SESSION_RECOVERY: (m) => ({
    sentence: m.recoveryReason
      ? `세션이 복구 상태입니다: ${describeRecoveryReason(m.recoveryReason, m.orderControlAvailable)}`
      : '세션이 복구 상태입니다 (사유 미기록)',
    remedy: recoveryRemedy(m.recoveryReason, { state: m.sessionState, orderControlAvailable: m.orderControlAvailable }),
  }),
  SESSION_PAUSED: (m) => ({
    sentence: m.recoveryReason
      ? `세션이 일시정지 상태입니다 (복구 사유 있음): ${describeRecoveryReason(m.recoveryReason, m.orderControlAvailable)}`
      : '세션이 일시정지 상태입니다',
    remedy: m.recoveryReason
      ? withPrefix('복구 사유가 있어 재개할 수 없습니다', recoveryRemedy(m.recoveryReason, { state: m.sessionState, orderControlAvailable: m.orderControlAvailable }))
      : m.canResume === true
        ? remedy('operator:resume-session')
        : remedy('operator:resume-session', '서버가 재개할 수 있다고 알리지 않았습니다. 차단 사유가 풀려야 재개할 수 있습니다'),
  }),
  SESSION_STOPPED: (m) => ({
    sentence: m.recoveryReason
      ? `세션이 종료되었습니다: ${describeRecoveryReason(m.recoveryReason, m.orderControlAvailable)}`
      : '세션이 종료되었습니다',
    remedy: remedy('operator:new-session', '종료된 세션은 재개할 수 없습니다'),
  }),
  SESSION_BLOCKED_APPROVAL: () => ({
    sentence: '세션이 승인 대기 상태입니다',
    remedy: remedy('operator:new-session', `이 세션은 재개할 수 없고 중지만 가능합니다. ${NEW_LIVE_START}`),
  }),
  SESSION_FAULTED: () => ({
    sentence: '세션에 장애가 발생했습니다',
    remedy: remedy('operator:new-session', `이 세션은 재개할 수 없고 중지만 가능합니다. ${NEW_LIVE_START}`),
  }),
  SESSION_STATE_UNRECOGNISED: (_m, detail) => ({
    sentence: `알 수 없는 세션 상태입니다 (${detail ?? '—'})`,
    remedy: remedy('none', '세션 상태를 직접 확인하세요'),
  }),
  LIVE_POLICY_OFF: (m) =>
    m.orderControlAvailable === true
      ? { sentence: SEND_OFF_LABEL, remedy: remedy('none', SEND_OFF_STEP) }
      : {
          sentence: '이 서버 프로세스에서는 실주문 실행이 허용되어 있지 않습니다',
          remedy: remedy('operator:server-setting', '실주문 전송 스위치로는 바뀌지 않습니다'),
        },
  SEND_SWITCH_OFF: () => ({
    sentence: '전송 스위치가 꺼져 있습니다',
    remedy: remedy(
      'none',
      '전송 스위치는 상단의 실주문 전송 칩에서 바꿉니다. 켜기만으로는 세션이나 계좌 주문 승인이 재개되지 않으므로 두 상태도 함께 확인하세요',
    ),
  }),
  SEND_SWITCH_UNKNOWN: () => ({
    sentence: '전송 스위치 상태를 확인하지 못했습니다 (읽지 못했거나 두 읽기가 서로 다릅니다)',
    remedy: remedy('refresh', '켜져 있는지 꺼져 있는지 모르는 상태입니다. 상단의 실주문 전송 칩과 이 화면의 값이 같아질 때까지 보호되고 있다고 보지 마세요'),
  }),
  ADMISSION_UNKNOWN: () => ({
    sentence: '계좌 전체의 주문 승인 상태를 확인하지 못했습니다',
    remedy: remedy('refresh', '거래 제어 상태를 읽을 때까지 주문이 나가는지 알 수 없습니다'),
  }),
  ADMISSION_PAUSED: () => ({
    sentence: '계좌 전체의 주문 승인이 정지되어 있습니다',
    remedy: remedy(
      'operator:resume-trading-control',
      '재개는 서버가 실주문 실행을 허용하고 긴급 정지가 없을 때만 받아들여집니다',
    ),
  }),
  EMERGENCY_LATCHED: () => ({
    sentence: '긴급 정지가 걸려 있습니다',
    remedy: remedy(
      'exchange-manual',
      `${EMERGENCY_CLEAR_FACT}. 걸려 있는 동안 이 서버는 청산·손절을 포함해 어떤 주문도 보내지 않습니다. 전송 스위치나 거래 제어로는 풀리지 않습니다`,
    ),
  }),
  LIVE_GRANT_INACTIVE: () => ({
    sentence: '실주문 권한이 활성 상태가 아닙니다',
    remedy: remedy(
      'operator:resume-trading-control',
      '거래 제어가 실행 중이어야 풀립니다. 시작·재개는 서버가 실주문 실행을 허용하고 긴급 정지가 없을 때만 받아들여집니다',
    ),
  }),
  EXIT_ORDERS_BLOCKED: (_m, detail) => ({
    sentence: `청산 주문도 승인되지 않습니다${detail ? ` (${detail})` : ' (차단 사유 미기록)'}`,
    remedy: remedy('none', '차단 사유가 풀려야 합니다. 손실 기준만의 차단이라도 잔고가 최신이어야 청산이 허용됩니다'),
  }),
  UNRESOLVED_ORDER: () => ({
    sentence: '계좌에 확정되지 않은 주문이 있어 새 주문(청산 포함)이 승인되지 않습니다',
    remedy: remedy('wait-server', '미확정 주문의 조회·대조가 끝나면 풀립니다. 결과는 실계좌 조회·대조 탭에서 볼 수 있습니다'),
  }),
  OPEN_ORDER_LIMIT: (_m, detail) => ({
    sentence: `미체결 주문 한도에 도달해 청산 주문도 승인되지 않습니다${detail ? ` (${detail})` : ''}`,
    remedy: remedy('wait-server', '미체결 주문이 체결되거나 취소되면 풀립니다'),
  }),
  INTERVAL_ORDER_LIMIT: (_m, detail) => ({
    sentence:
      detail === 'unknown'
        ? '이번 봉의 주문 횟수를 확인하지 못해 청산이 승인되지 않을 수 있습니다'
        : `이번 봉의 주문 횟수 한도에 도달해 청산이 이번 봉에는 승인되지 않습니다${detail ? ` (${detail})` : ''}`,
    remedy: remedy('wait-server', '다음 봉에서 청산이 다시 평가됩니다'),
  }),
  BALANCE_NOT_FRESH: (_m, detail) => ({
    sentence: `잔고 확인이 최신이 아닙니다 (${freshnessKo(detail)}). 최신이 아니면 청산 주문이 승인되지 않습니다`,
    remedy: remedy('wait-server', '잔고가 다시 읽히면 풀립니다. 계속되면 업비트 연결을 확인하세요'),
  }),
  FEED_NOT_FRESH: (_m, detail) => ({
    sentence: `확정 시세가 최신이 아닙니다 (${freshnessKo(detail)}). 최신이 아니면 청산 주문이 승인되지 않습니다`,
    remedy: remedy('wait-server', '시세가 다시 들어오면 풀립니다. 계속되면 시세 연결을 확인하세요'),
  }),
  ADMISSION_UNRECOGNISED: (_m, detail) => ({
    sentence: `알 수 없는 주문 승인 차단 사유입니다 (${detail ?? '—'})`,
    remedy: remedy('none', '이 화면은 그 사유를 해석하지 못합니다. 차단 사유를 직접 확인하세요'),
  }),
  CANDLE_STALE: (m) => ({
    sentence: `마지막 확정 봉이 허용 ${formatSpan(m.maxFeedAgeSeconds)}보다 오래되었습니다. 거래소의 거래 없는 분 확인을 기다리는 중일 수도 있습니다`,
    remedy: remedy('none', '시세 연결을 확인하세요. 허용 시간을 넘기면 세션이 복구 상태로 바뀔 수 있습니다'),
  }),
  NO_FINALIZED_CANDLE: () => ({
    sentence: '확정 봉 기록이 없어 손절 평가를 확인할 수 없습니다',
    remedy: remedy('none', '시세 연결을 확인하세요'),
  }),
  POSITION_UNKNOWN: (_m, detail) => ({
    sentence:
      detail && detail.startsWith('balance-') && detail !== 'balance-total-missing'
        ? `보유 수량을 확인하지 못했습니다: 잔고 확인이 최신이 아닙니다 (${freshnessKo(detail.slice('balance-'.length))})`
        : detail === 'view-stale'
          ? '보유 수량을 확인하지 못했습니다: 화면의 상태가 오래되었습니다'
          : '보유 수량을 확인하지 못했습니다',
    remedy: remedy('none', '업비트 실계좌 조회로 보유 여부를 확인하세요'),
  }),
  VIEW_STALE: () => ({
    sentence: '화면의 상태가 오래되었습니다',
    remedy: remedy('refresh'),
  }),
  STOP_LOSS_NOT_ARMED: () => ({
    sentence: '강제 손절이 설정되어 있지만 작동하지 않습니다 (기준가 없음)',
    remedy: remedy('none', '전략의 손절 설정과 평균 매수가를 확인하세요'),
  }),
};

/** Puts a fact in front of a remedy's own description, keeping its kind. */
function withPrefix(prefix: string, base: Remedy): Remedy {
  return { kind: base.kind, description: base.description ? `${prefix}. ${base.description}` : prefix };
}

const NOTE_COPY: Record<ManagementNoteCode, (m: PositionManagement, detail: string | null) => string> = {
  SESSION_RECOVERY: (m) =>
    m.recoveryReason
      ? `세션 복구 중: ${describeRecoveryReason(m.recoveryReason, m.orderControlAvailable)}`
      : '세션이 복구 상태입니다',
  ENTRIES_BLOCKED_BY_LOSS_LIMIT: () => '손실 한도로 신규 진입은 막혀 있습니다 (잔고가 최신인 동안 청산은 승인됩니다)',
  ASSET_EXPOSURE_UNKNOWN: () => '자산 노출을 산출하지 못해 신규 진입은 막혀 있습니다 (청산에는 영향 없음)',
  SESSION_OPEN_ORDERS: (_m, detail) => `이 세션의 미종결 주문 ${detail ?? '?'}건`,
  CLOCK_SKEW_CANDLE_IN_FUTURE: (_m, detail) =>
    `확정 봉 시각이 이 기기 시계보다 ${detail ?? '?'}초 앞서 있습니다. 기기 시계가 느릴 수 있어 봉 경과 시간을 믿을 수 없습니다`,
};

export function copyForReason(reason: ManagementReason, m: PositionManagement): ReasonCopy {
  const { sentence, remedy: step } = REASON_COPY[reason.code](m, reason.detail);
  return { sentence, restore: renderRemedy(step) ?? '', remedy: step };
}

export function copyForNote(note: ManagementNote, m: PositionManagement): string {
  return NOTE_COPY[note.code](m, note.detail);
}

export const STOP_LOSS_LINE: Record<StopLossState, string | null> = {
  armed: null,
  none: '강제 손절 없음 · 전략 청산 규칙만 적용',
  inactive: '강제 손절이 설정되어 있지만 작동하지 않습니다',
  unknown: '강제 손절 설정 여부를 확인하지 못했습니다',
};
