import type { ControlSnapshot } from '@/components/GlobalAuthorityBanner';
import { formatAge } from '@/components/ui/RelativeTime';
import { formatClock } from '@/lib/decimal';
import type { LiveOpsBundleResponse, LiveSendStatus } from '@/lib/contracts';
import type { ControlFreshnessView } from './controlFreshness';

/**
 * What the live-send badge may say when two reads can answer the same question: the shell's own
 * control read (the top chip) and the live-ops bundle. The answer is one of five and a missing
 * value is never turned into "OFF": off is shown only when a current read says off.
 */
export interface SendReading {
  /** The switch as that read reported it; `null` when the read has no value. */
  value: boolean | null;
  /** When that read was received (epoch ms); `null` when it never was. */
  atMs: number | null;
  /** The read is current: not failed and not older than the freshness bound. */
  usable: boolean;
  /** Why there is no usable value, when there is not. */
  why: 'loading' | 'failed' | 'stale' | 'unanswered' | null;
}

export type SendBadge =
  | { kind: 'latched'; label: string; detail: null; tone: 'err' }
  | { kind: 'on'; label: string; detail: null; tone: 'warn' }
  | { kind: 'off'; label: string; detail: null; tone: 'muted' }
  | { kind: 'unknown'; label: string; detail: string; tone: 'warn' | 'unknown' }
  | { kind: 'disagree'; label: string; detail: string; tone: 'warn' };

const WORD = (value: boolean) => (value ? '켜짐' : '꺼짐');

const WHY: Record<NonNullable<SendReading['why']>, string> = {
  loading: '읽는 중',
  failed: '조회 실패',
  stale: '오래된 값',
  unanswered: '서버가 알지 못함',
};

function ageOf(reading: SendReading, nowMs: number): string {
  return reading.atMs === null ? '읽은 시각 미확인' : formatAge(Math.max(0, Math.floor((nowMs - reading.atMs) / 1000)));
}

export function deriveSendBadge(input: {
  latched: boolean;
  /** The live-ops bundle's own value. */
  bundle: SendReading;
  /** The shell's control read (what the top chip shows). */
  shell: SendReading;
  nowMs: number;
}): SendBadge {
  const { bundle, shell, nowMs } = input;
  if (input.latched) return { kind: 'latched', label: '긴급 정지 발동', detail: null, tone: 'err' };

  // Two reads that both have a value and differ are shown as a disagreement with both values and
  // their ages, whichever is older. Neither is picked, and neither is resolved toward OFF.
  if (bundle.value !== null && shell.value !== null && bundle.value !== shell.value) {
    return {
      kind: 'disagree',
      label: '전송 상태 불일치',
      detail: `상단 ${WORD(shell.value)} (${ageOf(shell, nowMs)}) · 이 화면 ${WORD(bundle.value)} (${ageOf(bundle, nowMs)})`,
      tone: 'warn',
    };
  }

  const current = [bundle, shell].find((reading) => reading.value !== null && reading.usable);
  if (current && current.value !== null) {
    return current.value
      ? { kind: 'on', label: 'LIVE · 실주문 전송 ON', detail: null, tone: 'warn' }
      : { kind: 'off', label: 'LIVE · 실주문 전송 OFF', detail: null, tone: 'muted' };
  }

  // No current value. A value that was read earlier is shown as the last known one, with its age.
  const last = [bundle, shell].find((reading) => reading.value !== null);
  if (last && last.value !== null) {
    const why = WHY[last.why ?? bundle.why ?? shell.why ?? 'stale'];
    return {
      kind: 'unknown',
      label: '전송 상태 미확인',
      detail: `마지막 확인 ${WORD(last.value)} (${ageOf(last, nowMs)}) · ${why}`,
      tone: last.value ? 'warn' : 'unknown',
    };
  }
  // Both reads are named, so a failed shell read is not hidden behind a bundle that never said.
  const parts = [`상단 ${WHY[shell.why ?? 'loading']}`, `이 화면 ${WHY[bundle.why ?? 'loading']}`];
  return { kind: 'unknown', label: '전송 상태 미확인', detail: parts.join(' · '), tone: 'unknown' };
}

/**
 * The switch as the server's one bundle answer (`live_send_state`) reports it. ON and OFF are the
 * only values; `UNKNOWN`, a state this build does not know and a bundle from an older server that
 * sends no answer are all `null`, never off. The bundle's plain `live_send_enabled` is not read:
 * it is false for both OFF and unknown.
 */
export function bundleSendValue(status: LiveSendStatus | null | undefined): boolean | null {
  if (!status) return null;
  return status.state === 'ON' ? true : status.state === 'OFF' ? false : null;
}

export function bundleSendReading(
  bundle: Pick<LiveOpsBundleResponse, 'live_send_state'> | null,
  freshness: ControlFreshnessView,
  receivedAtMs: number | null,
): SendReading {
  const value = bundleSendValue(bundle?.live_send_state);
  const failed = freshness.kind === 'FAILED';
  const why: SendReading['why'] = failed
    ? 'failed'
    : freshness.isStale
      ? 'stale'
      : value === null
        ? bundle
          ? 'unanswered'
          : 'loading'
        : null;
  return { value, atMs: value === null ? null : receivedAtMs, usable: value !== null && why === null, why };
}

/** The code of an unknown answer's `reason`: the text before the first colon. */
function reasonCode(reason: string | null | undefined): string | null {
  const code = reason?.split(':')[0]?.trim();
  return code ? code : null;
}

/**
 * Where the bundle's answer came from, for the evidence line. A value inferred from the session's
 * readiness is said to be inferred and not a control read. `null` when there is no bundle.
 */
export function sendEvidence(
  bundle: Pick<LiveOpsBundleResponse, 'live_send_state'> | null,
): { text: string; inferred: boolean } | null {
  if (!bundle) return null;
  const status = bundle.live_send_state;
  if (!status) return { text: '서버가 전송 상태를 보내지 않았습니다 (이 앱보다 이전 버전의 서버)', inferred: false };
  if (status.source === 'SESSION_READINESS') {
    return { text: '세션의 준비도에서 추정한 값이며 제어 조회가 아닙니다 · SESSION_READINESS', inferred: true };
  }
  const parts: string[] = [];
  if (status.source) parts.push(status.source);
  if (status.observed_at_utc) parts.push(`${formatClock(status.observed_at_utc)} KST 관측`);
  if (status.state === 'ON' || status.state === 'OFF') {
    if (parts.length === 0) parts.push('서버가 출처를 알리지 않음');
  } else {
    const code = reasonCode(status.reason);
    parts.push(code ? `서버가 알지 못함 · ${code}` : '서버가 알지 못함');
  }
  return { text: parts.join(' · '), inferred: false };
}

export function shellSendReading(control: Pick<ControlSnapshot, 'liveSendEnabled' | 'sendConfirmedAtMs' | 'sendFreshness' | 'sendUnverified'>): SendReading {
  const value = control.liveSendEnabled;
  const kind = control.sendFreshness.kind;
  const why: SendReading['why'] = control.sendUnverified
    ? kind === 'FAILED'
      ? 'failed'
      : 'stale'
    : value === null
      ? kind === 'FAILED'
        ? 'failed'
        : 'loading'
      : null;
  return { value, atMs: control.sendConfirmedAtMs, usable: value !== null && why === null, why };
}

/** The switch value a one-word label may state: only a current, undisputed read counts. */
export function sendValueOf(badge: SendBadge): boolean | null {
  return badge.kind === 'on' ? true : badge.kind === 'off' ? false : null;
}
