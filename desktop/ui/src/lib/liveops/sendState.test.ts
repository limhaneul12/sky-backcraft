import { describe, expect, it } from 'vitest';
import type { LiveOpsBundleResponse } from '@/lib/contracts';
import { classifyControl } from './controlFreshness';
import { bundleSendReading } from './sendState';

const NOW = 1_800_000_000_000;

describe('the bundle as a reading of the switch', () => {
  const answer = (state: string, over: Record<string, unknown> = {}) =>
    ({ live_send_state: { state, source: 'LIVE_ORDER_CONTROL', observed_at_utc: '2026-12-10T03:00:00Z', ...over } }) as Pick<LiveOpsBundleResponse, 'live_send_state'>;
  const fresh = (over: Partial<Parameters<typeof classifyControl>[0]> = {}) =>
    classifyControl({ isLoading: false, isError: false, isFetching: false, hasData: true, observedAtMs: NOW - 1_000, nowMs: NOW, ...over });

  it('reads a bundle from an older server, with no answer, as unanswered and never off', () => {
    const old = { live_send_enabled: false } as unknown as LiveOpsBundleResponse;
    expect(bundleSendReading(old, fresh())).toMatchObject({ value: null, usable: false });
    expect(bundleSendReading({ live_send_state: null }, fresh())).toMatchObject({ value: null, usable: false });
    expect(bundleSendReading(answer('SOMETHING_NEW'), fresh())).toMatchObject({ value: null, usable: false });
  });

  it('is an unanswered reading, not an off one, when the server says UNKNOWN', () => {
    expect(bundleSendReading(answer('UNKNOWN'), fresh())).toMatchObject({ value: null, usable: false });
  });

  it('is a last known value, not a usable one, once the read failed or went stale', () => {
    const bundle = answer('OFF');
    expect(bundleSendReading(bundle, fresh())).toMatchObject({ value: false, usable: true });
    expect(bundleSendReading(bundle, fresh({ isError: true }))).toMatchObject({ value: false, usable: false });
    expect(bundleSendReading(bundle, fresh({ observedAtMs: NOW - 60_000 }))).toMatchObject({ value: false, usable: false });
  });
});
