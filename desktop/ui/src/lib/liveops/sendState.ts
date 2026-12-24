import type { ControlSnapshot } from '@/components/GlobalAuthorityBanner';
import type { LiveOpsBundleResponse } from '@/lib/contracts';
import type { ControlFreshnessView } from './controlFreshness';

/**
 * What the live-send switch resolves to when two reads can answer the same question: the shell's
 * own control read (the top chip) and the live-ops bundle. A missing value is never turned into
 * "off": off is resolved only when a current read says off.
 */
export interface SendReading {
  /** The switch as that read reported it; `null` when the read has no value. */
  value: boolean | null;
  /** The read has a value and is current: not failed and not older than the freshness bound. */
  usable: boolean;
}

/** `disagree` is two reads that both have a value and differ, however fresh either is. */
export type SendResolved = 'on' | 'off' | 'unknown' | 'disagree';

export function resolveSend(bundle: SendReading, shell: SendReading): SendResolved {
  // Neither of two differing values is picked, and neither is resolved toward OFF.
  if (bundle.value !== null && shell.value !== null && bundle.value !== shell.value) return 'disagree';
  const current = [bundle, shell].find((reading) => reading.value !== null && reading.usable);
  if (current?.value === true) return 'on';
  if (current?.value === false) return 'off';
  return 'unknown';
}

/**
 * The switch as the server's one bundle answer (`live_send_state`) reports it. ON and OFF are the
 * only values; `UNKNOWN`, a state this build does not know and a bundle from an older server that
 * sends no answer are all `null`, never off. The bundle's plain `live_send_enabled` is not read:
 * it is false for both OFF and unknown.
 */
export function bundleSendReading(
  bundle: Pick<LiveOpsBundleResponse, 'live_send_state'> | null,
  freshness: ControlFreshnessView,
): SendReading {
  const state = bundle?.live_send_state?.state;
  const value = state === 'ON' ? true : state === 'OFF' ? false : null;
  return { value, usable: value !== null && freshness.kind !== 'FAILED' && !freshness.isStale };
}

export function shellSendReading(
  control: Pick<ControlSnapshot, 'liveSendEnabled' | 'sendUnverified'>,
): SendReading {
  const value = control.liveSendEnabled;
  return { value, usable: value !== null && !control.sendUnverified };
}
