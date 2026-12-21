import { describe, expect, it } from 'vitest';
import type { AutomationSessionView } from '@/lib/contracts';
import { deriveMode, ownerListEmptyCopy, type ModeInput, type ModeTier } from './mode';

const session = (state: string, market = 'KRW-BTC') =>
  ({ session_id: `s-${state}`, state, market, decision_interval: 'm1', unresolved_order_count: state === 'FAULTED' ? 2 : 0 }) as unknown as AutomationSessionView;
const status = (state: string, over: Record<string, unknown> = {}) => ({ state, alert: false, headline_ko: '서버 제목', cause_ko: '서버 사유', ...over }) as unknown as ModeInput['status'];

const calm: ModeInput = {
  authExpired: false,
  emergencyLatched: false,
  tradingState: 'RUNNING',
  controlHealth: 'FRESH',
  liveSessions: [session('RUNNING')],
  rosterFailed: false,
  status: status('RUNNING'),
  statusFailed: false,
  accountFeedStale: false,
  ownerItems: [],
  paperRunning: 1,
};

describe('홈 hero precedence', () => {
  // Highest first: emergency stop, owner, account feed, unknown, session needing a look, running, idle.
  const table: [string, Partial<ModeInput>, ModeTier][] = [
    ['calm running', {}, 'running'],
    ['no live session', { liveSessions: [], status: status('NO_SESSION') }, 'idle'],
    ['paused trading control', { tradingState: 'PAUSED' }, 'idle'],
    ['emergency stop beats owner, feed and fault', { emergencyLatched: true, ownerItems: [{ title: 'x' }], status: status('ACCOUNT_FEED_DOWN'), liveSessions: [session('FAULTED')] }, 'estop'],
    ['server alert', { status: status('RUNNING', { alert: true }) }, 'owner'],
    ['owner item beats a down feed', { ownerItems: [{ title: '실주문 전송이 꺼져 있습니다' }], status: status('ACCOUNT_FEED_DOWN') }, 'owner'],
    ['account feed down', { status: status('ACCOUNT_FEED_DOWN') }, 'feed'],
    ['account balance stale', { accountFeedStale: true }, 'feed'],
    ['stale feed beats unknown', { accountFeedStale: true, status: status('SOMETHING_NEW') }, 'feed'],
    ['unrecognised server state', { status: status('AWAITING_OWNER_RECONCILIATION_X7') }, 'unknown'],
    ['unrecognised session state', { liveSessions: [session('RUNNING'), session('X7_NEW_STATE')] }, 'unknown'],
    ['status read failed', { statusFailed: true }, 'unknown'],
    ['control read old', { controlHealth: 'STALE' }, 'unknown'],
    ['roster not read yet', { liveSessions: null }, 'unknown'],
    ['unknown beats a faulted session', { statusFailed: true, liveSessions: [session('FAULTED')] }, 'unknown'],
    ['faulted session', { liveSessions: [session('RUNNING'), session('FAULTED', 'KRW-ADA')] }, 'attention'],
    ['needs reconciliation', { liveSessions: [session('NEEDS_RECONCILIATION')] }, 'attention'],
  ];
  it.each(table)('%s', (_name, over, tier) => {
    const mode = deriveMode({ ...calm, ...over });
    expect(mode.tier).toBe(tier);
    // Only a clean running state may say the AI is operating, and every state names a next step or that none is needed.
    expect(mode.title === 'AI가 운용 중입니다').toBe(tier === 'running');
    expect(mode.tone === 'ok').toBe(tier === 'running');
    // Sentences are separated, never run together.
    expect(mode.detail).not.toMatch(/다 (?=[가-힣])/);
  });
});

describe('내가 할 일 under a failed read', () => {
  it('never says there is nothing to do while the state could not be read', () => {
    const failed = deriveMode({ ...calm, statusFailed: true });
    expect(ownerListEmptyCopy(failed.tier).text).not.toMatch(/할 일은 없습니다/);
    expect(ownerListEmptyCopy(failed.tier).text).toContain('실거래에서 확인');
    expect(ownerListEmptyCopy(failed.tier).caption).not.toBe('없음');
    // A successful read with nothing to do keeps the plain sentence.
    expect(ownerListEmptyCopy(deriveMode(calm).tier).text).toMatch(/^지금 소유자가 할 일은 없습니다/);
  });
});
