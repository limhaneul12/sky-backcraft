import { describe, expect, it } from 'vitest';
import type { LiveOpsBundleResponse } from '@/lib/contracts';
import { classifyControl } from './controlFreshness';
import { labelOfSessionMode } from './labels';
import { withResolvedSend, type RosterRowModel } from './roster';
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
    const unanswered = deriveSendBadge({ latched: false, bundle: reading({ why: 'notsent' }), shell: reading({ why: 'failed' }), nowMs: NOW });
    expect(unanswered.detail).toBe('상단 조회 실패 · 이 화면 서버가 알려 주지 않음');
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
    expect(bundleSendReading(old, fresh(), NOW - 1_000)).toMatchObject({ value: null, usable: false, why: 'notsent' });
    expect(bundleSendReading({ live_send_state: null }, fresh(), NOW - 1_000)).toMatchObject({ value: null, why: 'notsent' });
    expect(bundleSendReading(answer('SOMETHING_NEW'), fresh(), NOW - 1_000)).toMatchObject({ value: null, why: 'notsent' });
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
    expect(unknown?.text).toBe('서버가 확인하지 못함 · CONTROL_UNAVAILABLE');
    expect(sendEvidence({ live_send_state: undefined })?.text).toContain('이전 버전의 서버');
    expect(sendEvidence(status({ state: 'SOMETHING_NEW', source: null }))?.text).toBe('서버가 알려 주지 않음 · 알 수 없는 상태 SOMETHING_NEW');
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

describe('two reads that differ while they are read again', () => {
  it('is ambient (확인 중), not a disagreement, until the difference survives a fresh read', () => {
    const input = { latched: false, bundle: current(false, 3_000), shell: current(true, 1_000), nowMs: NOW };
    const settling = deriveSendBadge({ ...input, reconciling: true });
    expect(settling).toMatchObject({ kind: 'settling', send: 'settling', tone: 'unknown', label: '전송 상태 확인 중' });
    expect(settling.detail).toContain('상단 켜짐');
    expect(settling.detail).toContain('이 화면 꺼짐');
    expect(sendValueOf(settling)).toBeNull();
    expect(deriveSendBadge({ ...input, reconciling: false })).toMatchObject({ kind: 'disagree', send: 'disagree', tone: 'warn' });
  });

  it('keeps the switch the rows may word under the latch', () => {
    expect(deriveSendBadge({ latched: true, bundle: current(true), shell: current(true), nowMs: NOW })).toMatchObject({ kind: 'latched', send: 'on' });
    expect(deriveSendBadge({ latched: true, bundle: reading({}), shell: reading({}), nowMs: NOW })).toMatchObject({ kind: 'latched', send: 'unknown' });
  });
});

describe('a roster row worded from the resolved state', () => {
  const row = (mode: 'LIVE' | 'MOCK', modeLabel: string): RosterRowModel =>
    ({
      session: { mode } as never,
      strategyName: 's',
      sortRank: 2,
      statusView: { glyph: 'ok', stateLabel: '실행 중', modeGlyph: null, modeLabel, combinedLabel: `${modeLabel} · 실행 중`, stopOnly: false, hasRowWarning: false, hasError: false },
    }) as RosterRowModel;

  it.each([
    ['on', 'LIVE · 전송 ON', 'live'],
    ['off', 'LIVE · 전송 OFF', null],
    ['unknown', 'LIVE · 전송 미확인', null],
    ['disagree', 'LIVE · 전송 미확인', null],
    ['settling', 'LIVE · 전송 확인 중', null],
  ] as const)('words a LIVE row as %s from the typed mode, whatever the server wrote', (send, word, glyph) => {
    // The server's label says the opposite of every state but OFF.
    const out = withResolvedSend(row('LIVE', 'LIVE · 전송 OFF'), send);
    expect(out.statusView.modeLabel).toBe(word);
    expect(out.statusView.combinedLabel).toBe(`${word} · 실행 중`);
    expect(out.statusView.modeGlyph).toBe(glyph);
    expect(out.statusView.sendState).toBe(send);
  });

  it('does not word the label of a row whose server text is not in the usual shape', () => {
    const out = withResolvedSend(row('LIVE', '서버가 바꾼 문구'), 'on');
    expect(out.statusView.modeLabel).toBe('LIVE · 전송 ON');
  });

  it('says sending is blocked by the emergency stop under the latch, whatever the switch is', () => {
    for (const send of ['on', 'off', 'unknown', 'disagree', 'settling'] as const) {
      const out = withResolvedSend(row('LIVE', 'LIVE · 전송 ON'), send, true);
      expect(out.statusView.modeLabel).toBe('LIVE · 긴급 정지로 전송 차단');
      expect(out.statusView.combinedLabel).toBe('LIVE · 긴급 정지로 전송 차단 · 실행 중');
      expect(out.statusView.modeGlyph).toBeNull();
      expect(out.statusView.sendState).toBe(send);
    }
  });

  it('leaves a MOCK row saying only MOCK', () => {
    const out = withResolvedSend(row('MOCK', 'MOCK'), 'unknown');
    expect(out.statusView.modeLabel).toBe('MOCK');
    expect(out.statusView.sendState).toBeUndefined();
  });
});
