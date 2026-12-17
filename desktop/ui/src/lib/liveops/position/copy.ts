import { EMERGENCY_CLEAR_FACT, SEND_OFF_LABEL, SEND_OFF_STEP, remedy, renderRemedy, type Remedy } from '../remedy';
import { describeRecoveryReason, recoveryRemedy, withPrefix } from './recovery';
import type {
  ManagementNote,
  ManagementNoteCode,
  ManagementReason,
  ManagementReasonCode,
  PositionManagement,
  StopLossState,
} from './types';

interface ReasonCopy {
  /** What is happening, in plain Korean. */
  sentence: string;
  /** How to restore management, rendered from `remedy`. The "protect the position now" step comes first and is fixed. */
  restore: string;
  /** The typed step behind `restore`; `remedies.test.ts` pins its kind per reason. */
  remedy: Remedy;
}

/** The one thing that protects the position while management is lost. */
export const PROTECT_NOW =
  '먼저 업비트에서 보유 수량을 확인하고 직접 청산할지 판단하십시오';

function formatSpan(seconds: number): string {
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
  const mapped = detail ? FRESHNESS_KO[detail] : undefined;
  return mapped ?? `알 수 없음(${detail ?? '—'})`;
}

type ReasonEntry = (m: PositionManagement, detail: string | null) => { sentence: string; remedy: Remedy };

const NEW_LIVE_START =
  '새 LIVE 세션은 거래 제어가 실행 중이고 서버가 실주문 실행을 허용하며 긴급 정지가 없을 때만 시작됩니다';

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
    sentence: `${
      m.recoveryReason
        ? `세션이 종료되었습니다: ${describeRecoveryReason(m.recoveryReason, m.orderControlAvailable)}`
        : '세션이 종료되었습니다'
    } · 중지된 세션이라 손절이 없습니다`,
    remedy: remedy('operator:new-session', '종료된 세션은 재개할 수 없습니다. 코인을 직접 팔지 않으려면 "보유 기록 해제"로 포지션 기록을 푸십시오'),
  }),
  // Nobody is waiting for an approval: a start while trading control was not running leaves a
  // stub that can only be stopped.
  SESSION_BLOCKED_APPROVAL: (m) => ({
    sentence: m.recoveryReason
      ? `세션이 시작되지 않았습니다: ${describeRecoveryReason(m.recoveryReason, m.orderControlAvailable)}`
      : '세션이 시작되지 않았습니다',
    remedy: remedy('operator:new-session', `이 세션은 재개할 수 없고 중지만 가능합니다. ${NEW_LIVE_START}`),
  }),
  SESSION_FAULTED: () => ({
    sentence: '세션에 장애가 발생했습니다 · 장애가 난 세션이라 손절이 없습니다',
    remedy: remedy('operator:new-session', `이 세션은 재개할 수 없고 중지만 가능합니다. ${NEW_LIVE_START}`),
  }),
  SESSION_STATE_UNRECOGNISED: (_m, detail) => ({
    sentence: `알 수 없는 세션 상태입니다 (${detail ?? '—'})`,
    remedy: remedy('none', '세션 상태를 직접 확인하십시오'),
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
      '전송 스위치는 상단의 실주문 전송 칩에서 바꿉니다. 켜기만으로는 세션이나 계좌 주문 승인이 재개되지 않으므로 두 상태도 함께 확인하십시오',
    ),
  }),
  SEND_SWITCH_UNKNOWN: () => ({
    sentence: '전송 스위치 상태를 확인하지 못했습니다 (읽지 못했거나 두 읽기가 서로 다릅니다)',
    remedy: remedy('refresh', '켜져 있는지 꺼져 있는지 모르는 상태입니다. 상단의 실주문 전송 칩과 이 화면의 값이 같아질 때까지 보호되고 있다고 보지 마십시오'),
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
    remedy: remedy('wait-server', '잔고가 다시 읽히면 풀립니다. 계속되면 업비트 연결을 확인하십시오'),
  }),
  FEED_NOT_FRESH: (_m, detail) => ({
    sentence: `확정 시세가 최신이 아닙니다 (${freshnessKo(detail)}). 최신이 아니면 청산 주문이 승인되지 않습니다`,
    remedy: remedy('wait-server', '시세가 다시 들어오면 풀립니다. 계속되면 시세 연결을 확인하십시오'),
  }),
  ADMISSION_UNRECOGNISED: (_m, detail) => ({
    sentence: `알 수 없는 주문 승인 차단 사유입니다 (${detail ?? '—'})`,
    remedy: remedy('none', '이 화면은 그 사유를 해석하지 못합니다. 차단 사유를 직접 확인하십시오'),
  }),
  CANDLE_STALE: (m) => ({
    sentence: `마지막 확정 봉이 허용 ${formatSpan(m.maxFeedAgeSeconds)}보다 오래되었습니다. 거래소의 거래 없는 분 확인을 기다리는 중일 수도 있습니다`,
    remedy: remedy('none', '시세 연결을 확인하십시오. 허용 시간을 넘기면 세션이 복구 상태로 바뀔 수 있습니다'),
  }),
  NO_FINALIZED_CANDLE: () => ({
    sentence: '확정 봉 기록이 없어 손절 평가를 확인할 수 없습니다',
    remedy: remedy('none', '시세 연결을 확인하십시오'),
  }),
  POSITION_UNKNOWN: (_m, detail) => ({
    sentence:
      detail && detail.startsWith('balance-') && detail !== 'balance-total-missing'
        ? `보유 수량을 확인하지 못했습니다: 잔고 확인이 최신이 아닙니다 (${freshnessKo(detail.slice('balance-'.length))})`
        : detail === 'view-stale'
          ? '보유 수량을 확인하지 못했습니다: 화면의 상태가 오래되었습니다'
          : '보유 수량을 확인하지 못했습니다',
    remedy: remedy('none', '업비트 실계좌 조회로 보유 여부를 확인하십시오'),
  }),
  VIEW_STALE: () => ({
    sentence: '화면의 상태가 오래되었습니다',
    remedy: remedy('refresh'),
  }),
  STOP_LOSS_NOT_ARMED: () => ({
    sentence: '강제 손절이 설정되어 있지만 작동하지 않습니다 (기준가 없음)',
    remedy: remedy('none', '전략의 손절 설정과 평균 매수가를 확인하십시오'),
  }),
};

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
