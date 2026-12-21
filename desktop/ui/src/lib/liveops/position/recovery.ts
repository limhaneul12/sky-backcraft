import { SEND_OFF_LABEL, SEND_OFF_STEP, remedy, type Remedy } from '../remedy';
import type { PositionManagement } from './types';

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
  LIVE_GRANT_INACTIVE: '거래 제어가 실행 중이 아니어서 시작되지 않았습니다',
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

/** Gap and evidence reasons the store will not resume (docs/mcp_guide/live-trading-mcp.md, "Missing finalized candles"). */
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
  if (code === null) return remedy('none', '복구 사유가 기록되지 않았습니다. 세션 상태를 확인하십시오');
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
        '이 세션은 시작되지 않았고 재개할 수 없습니다. 새 LIVE 세션은 거래 제어가 실행 중이고 서버가 실주문 실행을 허용하며 긴급 정지가 없을 때만 시작됩니다',
      );
    case 'AWAITING_PROVIDER_ABSENCE_CONFIRMATION':
      return remedy(
        'wait-server',
        '거래소의 거래 없는 분 확인을 기다리는 중이며, 허용 시간을 넘기면 세션이 복구 상태로 바뀝니다',
      );
    default:
      return remedy('none', '이 앱이 해석하지 못하는 복구 사유입니다. 세션 상태와 서버 로그를 확인하십시오');
  }
}

/** Recovery reasons under which the server's hard stop does not run: it waits for the order and account read-back. */
const HARD_STOP_BLOCKING_RECOVERY: ReadonlySet<string> = new Set([
  'ORDER_READBACK_REQUIRED',
  'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
]);

export type HardStopRuns = 'runs' | 'does-not-run' | 'unknown';

/**
 * Whether the server's hard stop (a market sell of the session's own coins) runs for a LIVE
 * session that is not RUNNING. It runs while PAUSED with no recovery reason (an explicit pause)
 * and under the account-flow fence (PAUSED or NEEDS_RECONCILIATION), and it does not run while an
 * order or process-restart read-back is pending. Any other state or reason is `unknown`: the
 * screen says neither, so it never promises a stop the server did not report.
 */
export function hardStopRuns(state: string, recoveryReason: string | null | undefined): HardStopRuns {
  const head = recoveryReason ? recoveryHead(recoveryReason) : null;
  if (head !== null && HARD_STOP_BLOCKING_RECOVERY.has(head)) return 'does-not-run';
  if (head === 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION') {
    return state === 'PAUSED' || state === 'NEEDS_RECONCILIATION' ? 'runs' : 'unknown';
  }
  return state === 'PAUSED' && head === null ? 'runs' : 'unknown';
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
      : remedy('none', '복구 사유가 기록되지 않았습니다. 세션 상태를 확인하십시오');
  }
  return null;
}

/** Puts a fact in front of a remedy's own description, keeping its kind. */
export function withPrefix(prefix: string, base: Remedy): Remedy {
  return { kind: base.kind, description: base.description ? `${prefix}. ${base.description}` : prefix };
}
