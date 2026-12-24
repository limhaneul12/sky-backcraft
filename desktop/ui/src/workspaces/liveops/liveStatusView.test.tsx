import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { LiveStatusState } from '@/lib/contracts/live-status';
import type { ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import { liveStatus, nextAction } from '@/fixtures/liveStatus';
import { LiveStatusBandCard } from './LiveStatusBandCard';
import { bandOfStatus, overlayBand, type OverlayInput } from './liveStatusView';

const RAW_CODE = /[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+/;

/** One row per server state: what the card must say, and the one button it may offer. */
const STATES: Array<{ state: LiveStatusState; tone: string; action?: Parameters<typeof nextAction>[0]; who: string }> = [
  { state: 'RUNNING', tone: 'neutral', who: '지금 할 일 없음' },
  { state: 'PAUSED', tone: 'neutral', action: { id: 'RESUME', label_ko: '세션 재개…', enabled: true, who: 'OWNER_DESKTOP' }, who: '직접 · 데스크톱에서만' },
  { state: 'NEEDS_RECONCILIATION', tone: 'warn', action: { id: 'ACK', label_ko: '입금 인정…', enabled: true, who: 'OWNER_DESKTOP' }, who: '직접 · 데스크톱에서만' },
  { state: 'ACCOUNT_FEED_DOWN', tone: 'warn', action: { id: 'REFRESH', label_ko: '새로고침', enabled: true, who: 'OWNER_DESKTOP' }, who: '직접 · 데스크톱에서만' },
  { state: 'ACCOUNT_FEED_DOWN', tone: 'warn', action: { id: 'RESTART_ACCOUNT_FEED', label_ko: '계좌 연결 다시 시작 (데스크톱)', enabled: true, who: 'OWNER_DESKTOP' }, who: '직접 · 데스크톱에서만' },
  { state: 'NO_SESSION', tone: 'neutral', action: { who: 'AI' }, who: 'AI가 합니다' },
  { state: 'WINDOW_ENDED_GUARDING_STOP', tone: 'neutral', who: '지금 할 일 없음' },
  { state: 'OUTSIDE_WINDOW', tone: 'neutral', who: '지금 할 일 없음' },
  { state: 'STOPPED_HOLDING_RECORD', tone: 'warn', action: { id: 'RELEASE', label_ko: '보유 기록 해제…', enabled: true, who: 'OWNER_DESKTOP' }, who: '직접 · 데스크톱에서만' },
  { state: 'STOPPED', tone: 'neutral', action: { who: 'AI' }, who: 'AI가 합니다' },
  { state: 'FAULTED', tone: 'err', action: { who: 'AI_OR_OWNER' }, who: 'AI 또는 직접' },
  { state: 'NEEDS_ATTENTION', tone: 'warn', who: '지금 할 일 없음' },
  { state: 'ENTRY_BLOCKED', tone: 'warn', who: '지금 할 일 없음' },
  { state: 'EMERGENCY_STOPPED', tone: 'err', action: { who: 'OWNER_DESKTOP' }, who: '직접 · 데스크톱에서만' },
  { state: 'UNKNOWN', tone: 'unknown', action: { id: 'REFRESH', label_ko: '새로고침', enabled: false, disabled_reason_ko: '불러오는 중입니다', who: 'OWNER_DESKTOP' }, who: '직접 · 데스크톱에서만' },
];

describe('the band renders the server live_status', () => {
  it.each(STATES.map((row, index) => ({ ...row, index })))('$state', ({ state, tone, action, who, index }) => {
    const status = liveStatus({
      state,
      headline_ko: `${index} 제목`,
      cause_ko: `${index} 이유`,
      next_action: nextAction({ who: 'NONE', ...action }),
      detail_codes: ['SOME_RAW_CODE'],
    });
    const band = bandOfStatus(status, false);
    expect(band.tone).toBe(tone);
    render(<LiveStatusBandCard band={band} busy={false} onAction={() => {}} />);
    expect(screen.getByTestId('band-title')).toHaveTextContent(`${index} 제목`);
    expect(screen.getByTestId('band-cause')).toHaveTextContent(`${index} 이유`);
    expect(screen.getByTestId('band-who')).toHaveTextContent(who);
    // Raw codes are for "자세히" only, and there is at most one primary button.
    expect(screen.getByTestId('live-status-band').textContent).not.toMatch(RAW_CODE);
    const buttons = screen.queryAllByTestId('band-primary');
    expect(buttons).toHaveLength(action?.id ? 1 : 0);
    if (action?.id && action.enabled === false) {
      expect(buttons[0]).toBeDisabled();
      expect(screen.getByTestId('band-primary-reason')).toHaveTextContent(action.disabled_reason_ko!);
    }
  });

  it('announces an alert as role=alert in an error tone, and a calm state as no live region', () => {
    const alert = bandOfStatus(liveStatus({ state: 'OUTSIDE_WINDOW', alert: true }), false);
    expect(alert.tone).toBe('err');
    const view = render(<LiveStatusBandCard band={alert} busy={false} onAction={() => {}} />);
    expect(screen.getByRole('alert')).toBeInTheDocument();
    view.unmount();
    render(<LiveStatusBandCard band={bandOfStatus(liveStatus(), false)} busy={false} onAction={() => {}} />);
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.queryByRole('status')).toBeNull();
  });
});

describe('client-only overlay', () => {
  const fresh: ControlFreshnessView = { kind: 'CONFIRMED', label: '확인됨', glyph: 'ok', isStale: false, ageMs: 100 };
  const input = (over: Partial<OverlayInput> = {}): OverlayInput => ({
    status: liveStatus(),
    shellEmergencyLatched: false,
    authExpired: false,
    controlFreshness: fresh,
    bundleFailed: false,
    send: 'on',
    refreshing: false,
    ...over,
  });
  const keys = (over: Partial<OverlayInput>) => overlayBand(input(over))?.key ?? null;

  it('says nothing over a fresh server status', () => {
    expect(keys({})).toBeNull();
  });

  it.each<[string, Partial<OverlayInput>, string]>([
    ['no status read yet', { status: null }, 'overlay:missing'],
    ['read failed', { bundleFailed: true }, 'overlay:failed'],
    ['read stale', { controlFreshness: { ...fresh, kind: 'STALE', isStale: true } }, 'overlay:stale'],
    ['sign-in expired', { authExpired: true }, 'overlay:auth'],
    ['send reads disagree', { send: 'disagree' }, 'overlay:send'],
    ['shell latched an emergency stop over a failed read', { shellEmergencyLatched: true, bundleFailed: true }, 'overlay:emergency'],
  ])('%s', (_name, over, key) => {
    const band = overlayBand(input(over))!;
    expect(band.key).toBe(key);
    expect(band.cause).not.toMatch(RAW_CODE);
    // Unknown reads offer a refresh and never a calm word.
    expect(band.primary).toMatchObject({ id: 'REFRESH', enabled: true });
    // An emergency stop is always an alert, even over a calm last status.
    if (key === 'overlay:emergency') expect(band.alert).toBe(true);
    expect(band.tone).not.toBe('neutral');
  });

  it('shell latched an emergency stop over a fresh calm status', () => {
    const band = overlayBand(input({ shellEmergencyLatched: true }))!;
    expect(band.key).toBe('overlay:emergency');
    expect(band.alert).toBe(true);
    expect(band.primary).toBeNull();
  });

  it('does not override a server state that already says more than the overlay could', () => {
    expect(keys({ shellEmergencyLatched: true, status: liveStatus({ state: 'EMERGENCY_STOPPED' }) })).toBeNull();
    // A send disagreement only withholds a calm RUNNING.
    expect(keys({ send: 'disagree', status: liveStatus({ state: 'PAUSED' }) })).toBeNull();
  });

  it('does not point at last values when the first read failed', () => {
    expect(overlayBand(input({ status: null, bundleFailed: true }))?.cause).not.toContain('마지막으로 읽은 값');
  });

  it('disables the refresh while a read is already running', () => {
    expect(overlayBand(input({ bundleFailed: true, refreshing: true }))?.primary).toMatchObject({ enabled: false, disabledReason: '불러오는 중입니다' });
  });
});
