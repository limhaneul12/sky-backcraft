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
  why: 'loading' | 'failed' | 'stale' | 'unanswered' | 'notsent' | null;
}

/**
 * What the switch resolves to, apart from the emergency latch: `settling` is two reads that differ
 * while they are being read again (the ambient register), `disagree` is a difference that survived
 * a fresh read (the Attention register).
 */
export type SendResolved = 'on' | 'off' | 'unknown' | 'disagree' | 'settling';

export type SendBadge = (
  | { kind: 'latched'; label: string; detail: null; tone: 'err' }
  | { kind: 'on'; label: string; detail: null; tone: 'warn' }
  | { kind: 'off'; label: string; detail: null; tone: 'muted' }
  | { kind: 'unknown'; label: string; detail: string; tone: 'warn' | 'unknown' }
  | { kind: 'settling'; label: string; detail: string; tone: 'unknown' }
  | { kind: 'disagree'; label: string; detail: string; tone: 'warn' }
) & {
  /** The switch the rows and the header may word, whatever the latch says. */
  send: SendResolved;
};

const WORD = (value: boolean) => (value ? '켜짐' : '꺼짐');

const WHY: Record<NonNullable<SendReading['why']>, string> = {
  loading: '읽는 중',
  failed: '조회 실패',
  stale: '오래된 값',
  /** The server answered UNKNOWN. */
  unanswered: '서버가 확인하지 못함',
  /** No answer in the bundle, or a state this build does not know. */
  notsent: '서버가 알려 주지 않음',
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
  /** The two reads differ and are being read again; see `SendResolved`. */
  reconciling?: boolean;
}): SendBadge {
  const resolved = resolveSend(input);
  if (!input.latched) return resolved;
  return { kind: 'latched', label: '긴급 정지 발동', detail: null, tone: 'err', send: resolved.send };
}

/** True when both reads have a value and the values differ. */
export function sendReadsDisagree(bundle: SendReading, shell: SendReading): boolean {
  return bundle.value !== null && shell.value !== null && bundle.value !== shell.value;
}

function resolveSend(input: { bundle: SendReading; shell: SendReading; nowMs: number; reconciling?: boolean }): SendBadge {
  const { bundle, shell, nowMs } = input;

  // Two reads that both have a value and differ are shown with both values and their ages,
  // whichever is older. Neither is picked, and neither is resolved toward OFF.
  if (bundle.value !== null && shell.value !== null && bundle.value !== shell.value) {
    const both = `상단 ${WORD(shell.value)} (${ageOf(shell, nowMs)}) · 이 화면 ${WORD(bundle.value)} (${ageOf(bundle, nowMs)})`;
    // Right after a change one read is older than the other. While they are read again this is
    // ambient; only a difference that survives a fresh read is a disagreement.
    if (input.reconciling) {
      return { kind: 'settling', label: '전송 상태 확인 중', detail: `${both} · 다시 읽는 중`, tone: 'unknown', send: 'settling' };
    }
    return { kind: 'disagree', label: '전송 상태 불일치', detail: both, tone: 'warn', send: 'disagree' };
  }

  const current = [bundle, shell].find((reading) => reading.value !== null && reading.usable);
  if (current && current.value !== null) {
    return current.value
      ? { kind: 'on', label: 'LIVE · 실주문 전송 ON', detail: null, tone: 'warn', send: 'on' }
      : { kind: 'off', label: 'LIVE · 실주문 전송 OFF', detail: null, tone: 'muted', send: 'off' };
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
      send: 'unknown',
    };
  }
  // Both reads are named, so a failed shell read is not hidden behind a bundle that never said.
  const parts = [`상단 ${WHY[shell.why ?? 'loading']}`, `이 화면 ${WHY[bundle.why ?? 'loading']}`];
  return { kind: 'unknown', label: '전송 상태 미확인', detail: parts.join(' · '), tone: 'unknown', send: 'unknown' };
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
          ? bundle.live_send_state?.state === 'UNKNOWN'
            ? 'unanswered'
            : 'notsent'
          : 'loading'
        : null;
  // The control read's own clock orders two answers better than when each was received.
  const observed = parseObserved(bundle?.live_send_state?.observed_at_utc);
  return { value, atMs: value === null ? null : (observed ?? receivedAtMs), usable: value !== null && why === null, why };
}

function parseObserved(iso: string | null | undefined): number | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? ms : null;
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
  } else if (status.state === 'UNKNOWN') {
    const code = reasonCode(status.reason);
    parts.push(code ? `${WHY.unanswered} · ${code}` : WHY.unanswered);
  } else {
    parts.push(`${WHY.notsent} · 알 수 없는 상태 ${String(status.state)}`);
  }
  return { text: parts.join(' · '), inferred: false };
}

export function shellSendReading(
  control: Pick<ControlSnapshot, 'liveSendEnabled' | 'sendConfirmedAtMs' | 'sendFreshness' | 'sendUnverified'> & {
    sendObservedAtMs?: number | null;
  },
): SendReading {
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
  return { value, atMs: control.sendObservedAtMs ?? control.sendConfirmedAtMs, usable: value !== null && why === null, why };
}

/** The switch value a one-word label may state: only a current, undisputed read counts. */
export function sendValueOf(badge: SendBadge): boolean | null {
  return badge.send === 'on' ? true : badge.send === 'off' ? false : null;
}

/**
 * The switch's own value, for the evidence line while the emergency latch hides it from the badge
 * and the rows: under the latch no order is sent, but the switch is still on or off.
 */
export function switchValueNote(send: SendResolved): string {
  switch (send) {
    case 'on':
      return '전송 스위치는 켜짐 (긴급 정지로 주문은 나가지 않음)';
    case 'off':
      return '전송 스위치는 꺼짐';
    case 'settling':
      return '전송 스위치 값을 다시 읽는 중';
    default:
      return '전송 스위치 값은 확인되지 않음';
  }
}
