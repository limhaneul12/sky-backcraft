import { describe, expect, it } from 'vitest';
import type { LiveOpsBundleResponse } from '@/lib/contracts';
import { classifyControl } from './controlFreshness';
import { labelOfSessionMode } from './labels';
import {
  bundleSendReading,
  bundleSendValue,
  deriveSendBadge,
  sendEvidence,
  sendValueOf,
  type SendReading,
} from './sendState';

const NOW = 1_800_000_000_000;

const reading = (over: Partial<SendReading>): SendReading => ({
  value: null,
  atMs: null,
  usable: false,
  why: 'loading',
  ...over,
});
const current = (value: boolean, ageMs = 2_000): SendReading => ({ value, atMs: NOW - ageMs, usable: true, why: null });

describe('the live-send badge', () => {
  it('says off only when a current read says off', () => {
    const badge = deriveSendBadge({ latched: false, bundle: current(false), shell: reading({}), nowMs: NOW });
    expect(badge).toMatchObject({ kind: 'off', label: 'LIVE · 실주문 전송 OFF' });
    expect(sendValueOf(badge)).toBe(false);
  });

  it('says on when a current read says on, even if the other read has no value', () => {
    const badge = deriveSendBadge({ latched: false, bundle: reading({ why: 'failed' }), shell: current(true), nowMs: NOW });
    expect(badge).toMatchObject({ kind: 'on', tone: 'warn' });
    expect(sendValueOf(badge)).toBe(true);
  });

  it('says unknown, with the reason, when neither read has a value', () => {
    for (const why of ['loading', 'failed', 'unanswered'] as const) {
      const badge = deriveSendBadge({ latched: false, bundle: reading({ why }), shell: reading({ why: 'loading' }), nowMs: NOW });
      expect(badge.kind).toBe('unknown');
      expect(badge.label).toBe('전송 상태 미확인');
      expect(sendValueOf(badge)).toBeNull();
    }
    const failed = deriveSendBadge({ latched: false, bundle: reading({ why: 'failed' }), shell: reading({ why: 'failed' }), nowMs: NOW });
    expect(failed.detail).toBe('상단 조회 실패 · 이 화면 조회 실패');
    // Each read is named: a failed shell read is not hidden behind a bundle that never said.
    const unanswered = deriveSendBadge({ latched: false, bundle: reading({ why: 'unanswered' }), shell: reading({ why: 'failed' }), nowMs: NOW });
    expect(unanswered.detail).toBe('상단 조회 실패 · 이 화면 서버가 알지 못함');
  });

  it('keeps a last known value, with its age, once it can no longer be verified', () => {
    const on = deriveSendBadge({
      latched: false,
      bundle: reading({ value: true, atMs: NOW - 90_000, why: 'stale' }),
      shell: reading({ why: 'failed' }),
      nowMs: NOW,
    });
    expect(on).toMatchObject({ kind: 'unknown', tone: 'warn' });
    expect(on.detail).toContain('마지막 확인 켜짐 (1분 전)');
    expect(sendValueOf(on)).toBeNull();
    const off = deriveSendBadge({
      latched: false,
      bundle: reading({}),
      shell: reading({ value: false, atMs: NOW - 45_000, why: 'failed' }),
      nowMs: NOW,
    });
    expect(off.kind).toBe('unknown');
    expect(off.detail).toContain('마지막 확인 꺼짐 (45초 전)');
    expect(off.detail).toContain('조회 실패');
  });

  it('shows a disagreement with both values and both ages instead of choosing one', () => {
    const shellOn = deriveSendBadge({ latched: false, bundle: current(false, 3_000), shell: current(true, 12_000), nowMs: NOW });
    expect(shellOn).toMatchObject({ kind: 'disagree', tone: 'warn', label: '전송 상태 불일치' });
    expect(shellOn.detail).toBe('상단 켜짐 (12초 전) · 이 화면 꺼짐 (3초 전)');
    const shellOff = deriveSendBadge({ latched: false, bundle: current(true, 3_000), shell: current(false, 12_000), nowMs: NOW });
    expect(shellOff.detail).toBe('상단 꺼짐 (12초 전) · 이 화면 켜짐 (3초 전)');
    expect(sendValueOf(shellOn)).toBeNull();
  });

  it('shows a disagreement even when one side is old: neither value is dropped', () => {
    const badge = deriveSendBadge({
      latched: false,
      bundle: reading({ value: false, atMs: NOW - 300_000, why: 'stale' }),
      shell: current(true),
      nowMs: NOW,
    });
    expect(badge.kind).toBe('disagree');
    expect(badge.detail).toContain('이 화면 꺼짐 (5분 전)');
  });

  it('puts the latch first, whatever the switch says', () => {
    const badge = deriveSendBadge({ latched: true, bundle: current(true), shell: current(false), nowMs: NOW });
    expect(badge).toMatchObject({ kind: 'latched', label: '긴급 정지 발동', tone: 'err' });
  });

  it('words a missing read time as missing', () => {
    const badge = deriveSendBadge({
      latched: false,
      bundle: reading({ value: true, atMs: null, usable: true, why: null }),
      shell: current(false),
      nowMs: NOW,
    });
    expect(badge.detail).toContain('읽은 시각 미확인');
  });
});

describe('the bundle as a reading of the switch', () => {
  const answer = (state: string, over: Record<string, unknown> = {}) =>
    ({ live_send_state: { state, source: 'LIVE_ORDER_CONTROL', observed_at_utc: '2026-12-10T03:00:00Z', ...over } }) as Pick<LiveOpsBundleResponse, 'live_send_state'>;
  const fresh = (over: Partial<Parameters<typeof classifyControl>[0]> = {}) =>
    classifyControl({ isLoading: false, isError: false, isFetching: false, hasData: true, observedAtMs: NOW - 1_000, nowMs: NOW, ...over });

  it.each([
    ['ON', true],
    ['OFF', false],
    ['UNKNOWN', null],
    ['SOMETHING_NEW', null],
  ])('maps the server state %s to %s, and only ON and OFF to a value', (state, expected) => {
    expect(bundleSendValue({ state } as never)).toBe(expected);
  });

  it('reads a bundle from an older server, with no answer, as unanswered and never off', () => {
    const old = { live_send_enabled: false } as unknown as LiveOpsBundleResponse;
    expect(bundleSendValue(old.live_send_state)).toBeNull();
    expect(bundleSendReading(old, fresh(), NOW - 1_000)).toMatchObject({ value: null, usable: false, why: 'unanswered' });
    expect(bundleSendReading({ live_send_state: null }, fresh(), NOW - 1_000)).toMatchObject({ value: null, why: 'unanswered' });
  });

  it('is an unanswered reading, not an off one, when the server says UNKNOWN', () => {
    expect(bundleSendReading(answer('UNKNOWN'), fresh(), NOW - 1_000)).toMatchObject({ value: null, usable: false, why: 'unanswered' });
  });

  it('is a last known value, not a usable one, once the read failed or went stale', () => {
    const bundle = answer('OFF');
    expect(bundleSendReading(bundle, fresh(), NOW - 1_000)).toMatchObject({ value: false, usable: true, why: null });
    expect(bundleSendReading(bundle, fresh({ isError: true }), NOW - 1_000)).toMatchObject({ value: false, usable: false, why: 'failed' });
    expect(bundleSendReading(bundle, fresh({ observedAtMs: NOW - 60_000 }), NOW - 60_000)).toMatchObject({ value: false, usable: false, why: 'stale' });
  });

  it('is loading when there is no bundle yet', () => {
    expect(bundleSendReading(null, fresh({ hasData: false, isLoading: true }), null)).toMatchObject({ value: null, why: 'loading' });
  });
});

describe('the evidence line', () => {
  const status = (over: Record<string, unknown>) => ({ live_send_state: { state: 'ON', ...over } }) as Pick<LiveOpsBundleResponse, 'live_send_state'>;

  it('names the control read and when it was taken', () => {
    const e = sendEvidence(status({ source: 'LIVE_ORDER_CONTROL', observed_at_utc: '2026-12-10T03:00:00Z' }));
    expect(e).toEqual({ text: 'LIVE_ORDER_CONTROL · 12-10 12:00:00 KST 관측', inferred: false });
  });

  it('says a value taken from the session readiness is inferred and not a control read', () => {
    const e = sendEvidence(status({ state: 'OFF', source: 'SESSION_READINESS' }));
    expect(e?.inferred).toBe(true);
    expect(e?.text).toContain('추정한 값이며 제어 조회가 아닙니다');
    expect(e?.text).toContain('SESSION_READINESS');
  });

  it('gives the code of an unknown answer, and says an older server sent nothing', () => {
    const unknown = sendEvidence(status({ state: 'UNKNOWN', source: null, reason: 'CONTROL_UNAVAILABLE: no service' }));
    expect(unknown?.text).toBe('서버가 알지 못함 · CONTROL_UNAVAILABLE');
    expect(sendEvidence({ live_send_state: undefined })?.text).toContain('이전 버전의 서버');
    expect(sendEvidence(null)).toBeNull();
  });
});

describe('the session mode label', () => {
  it('words a switch with no current read as unknown, never as off', () => {
    expect(labelOfSessionMode('LIVE', null)).toBe('LIVE · 전송 미확인');
    expect(labelOfSessionMode('LIVE')).toBe('LIVE · 전송 미확인');
    expect(labelOfSessionMode('LIVE', true)).toBe('LIVE · 전송 ON');
    expect(labelOfSessionMode('LIVE', false)).toBe('LIVE · 전송 OFF');
    expect(labelOfSessionMode('MOCK', null)).toBe('MOCK');
  });
});
