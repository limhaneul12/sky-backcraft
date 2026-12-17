import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { LiveStatusState } from '@/lib/contracts/live-status';
import type { ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import { heldSession } from '@/lib/liveops/positionManagement.fixture';
import { liveStatus, nextAction } from '@/lib/liveops/liveStatus.fixture';
import { deriveLiveFacts } from './liveFacts';
import { LiveFactsRow } from './LiveFactsAndActivity';
import { LiveStatusBandCard } from './LiveStatusBandCard';
import {
  bandOfStatus,
  overlayBand,
  releaseTargetOf,
  type LocalGuards,
  type OverlayInput,
} from './liveStatusView';

const OPEN: LocalGuards = { release: { sessionId: 's', market: 'KRW-BTC', quantity: '0.1' }, ackReady: true, resumeReady: true };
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
    const band = bandOfStatus(status, OPEN, false);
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
    const alert = bandOfStatus(liveStatus({ state: 'OUTSIDE_WINDOW', alert: true }), OPEN, false);
    expect(alert.tone).toBe('err');
    const view = render(<LiveStatusBandCard band={alert} busy={false} onAction={() => {}} />);
    expect(screen.getByRole('alert')).toBeInTheDocument();
    view.unmount();
    render(<LiveStatusBandCard band={bandOfStatus(liveStatus(), OPEN, false)} busy={false} onAction={() => {}} />);
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.queryByRole('status')).toBeNull();
  });

  it('withholds a step this screen cannot open, with a plain reason, instead of a dead button', () => {
    const release = liveStatus({ next_action: nextAction({ id: 'RELEASE', label_ko: '보유 기록 해제…', enabled: true, who: 'OWNER_DESKTOP', target_session_id: 's' }) });
    const band = bandOfStatus(release, { ...OPEN, release: null }, false);
    expect(band.primary).toMatchObject({ id: 'RELEASE', enabled: false });
    expect(band.primary?.disabledReason).toBeTruthy();
    expect(bandOfStatus(release, OPEN, false).primary).toMatchObject({ enabled: true, targetSessionId: 's' });
  });
});

describe('release target comes from the roster row of the target session', () => {
  const holder = { ...heldSession({ state: 'STOPPED', releasable_quantity: '0.005' }), session_id: 'sess-a', market: 'KRW-ETH' };
  const other = { ...heldSession({ state: 'STOPPED', releasable_quantity: '9' }), session_id: 'sess-b' };
  it('uses the target row quantity, and nothing when it is not offered or not on screen', () => {
    expect(releaseTargetOf([other, holder], 'sess-a')).toEqual({ sessionId: 'sess-a', market: 'KRW-ETH', quantity: '0.005' });
    expect(releaseTargetOf([other], 'sess-a')).toBeNull();
    expect(releaseTargetOf([{ ...holder, releasable_quantity: '0' }], 'sess-a')).toBeNull();
    expect(releaseTargetOf([holder], null)).toBeNull();
  });
});

describe('client-only overlay', () => {
  const fresh: ControlFreshnessView = { kind: 'CONFIRMED', label: '확인됨', glyph: 'ok', isStale: false, ageMs: 100 };
  const input = (over: Partial<OverlayInput> = {}): OverlayInput => ({
    status: liveStatus(),
    bundleStatus: 'ready',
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
    ['no status read yet', { status: null, bundleStatus: 'loading' }, 'overlay:missing'],
    ['read failed', { bundleFailed: true }, 'overlay:failed'],
    ['read stale', { controlFreshness: { ...fresh, kind: 'STALE', isStale: true } }, 'overlay:stale'],
    ['sign-in expired', { authExpired: true }, 'overlay:auth'],
    ['send reads disagree', { send: 'disagree' }, 'overlay:send'],
    ['send reads settling', { send: 'settling' }, 'overlay:send'],
    ['shell latched an emergency stop', { shellEmergencyLatched: true }, 'overlay:emergency'],
  ])('%s', (_name, over, key) => {
    const band = overlayBand(input(over))!;
    expect(band.key).toBe(key);
    expect(band.cause).not.toMatch(RAW_CODE);
    // Unknown reads offer a refresh and never a calm word.
    if (key !== 'overlay:emergency') expect(band.primary).toMatchObject({ id: 'REFRESH', enabled: true });
    expect(band.tone).not.toBe('neutral');
  });

  it('does not override a server state that already says more than the overlay could', () => {
    expect(keys({ shellEmergencyLatched: true, status: liveStatus({ state: 'EMERGENCY_STOPPED' }) })).toBeNull();
    // A send disagreement only withholds a calm RUNNING.
    expect(keys({ send: 'disagree', status: liveStatus({ state: 'PAUSED' }) })).toBeNull();
  });

  it('disables the refresh while a read is already running', () => {
    expect(overlayBand(input({ bundleFailed: true, refreshing: true }))?.primary).toMatchObject({ enabled: false, disabledReason: '불러오는 중입니다' });
  });
});

describe('the two holding numbers', () => {
  const facts = (holdings: ReturnType<typeof liveStatus>['holdings']) =>
    deriveLiveFacts({ server_kst_date: '2026-12-08', dashboard: null, live_status: liveStatus({ holdings }) } as never, { cells: [] } as never);

  it('shows the server numbers as sent, with the real symbol, and never subtracts', () => {
    const f = facts({ symbol: 'ETH', account_total_quantity: '0.123456789012', strategy_bought_quantity: '0.1', unavailable_reason: null });
    expect(f.holding).toMatchObject({ symbol: 'ETH', accountTotal: '0.123456789012', strategyBought: '0.1' });
    render(<LiveFactsRow facts={f} masked={false} />);
    expect(screen.getByText('실제 보유 ETH')).toBeInTheDocument();
    expect(screen.getByText('AI가 산 ETH')).toBeInTheDocument();
    expect(screen.getByTestId('holding-account')).toHaveTextContent('0.123456789012 ETH');
    expect(screen.getByTestId('holding-strategy')).toHaveTextContent('0.1 ETH');
    expect(screen.queryByTestId('holding-reason')).toBeNull();
  });

  it('reads unknown as unknown with the server reason, masks when asked, and never invents zero', () => {
    const f = facts({ symbol: 'BTC', account_total_quantity: null, strategy_bought_quantity: '0.004', unavailable_reason: '잔고를 최근에 읽지 못했습니다' });
    const view = render(<LiveFactsRow facts={f} masked={false} />);
    expect(screen.getByTestId('holding-account')).toHaveTextContent('알 수 없음');
    expect(screen.getByTestId('holding-reason')).toHaveTextContent('잔고를 최근에 읽지 못했습니다');
    view.unmount();
    render(<LiveFactsRow facts={f} masked />);
    expect(screen.getByTestId('holding-strategy')).toHaveTextContent('••••••');
    expect(screen.getByTestId('holding-account')).toHaveTextContent('알 수 없음');
  });

  it('reads both unknown when the server sent no holdings', () => {
    const f = facts(null);
    render(<LiveFactsRow facts={f} masked={false} />);
    expect(screen.getByTestId('holding-account')).toHaveTextContent('알 수 없음');
    expect(screen.getByTestId('holding-strategy')).toHaveTextContent('알 수 없음');
    // No loss figure and no debrief: unknown, not ₩0.
    expect(f.loss).toEqual({ usedKrw: null, limitKrw: null, ratioPct: null });
    expect(f.equity).toEqual({ krw: null, observedAt: null });
  });
});
