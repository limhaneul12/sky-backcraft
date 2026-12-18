import { render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import type { AutomationSessionView } from '@/lib/contracts';
import { heldSession } from '@/lib/liveops/positionManagement.fixture';
import { WorkbenchProvider, type WorkbenchContextValue } from '@/state/workbench';
import { LiveOpsWorkspace } from '@/workspaces/LiveOpsWorkspace';
import { EmergencyStopModal } from './EmergencyStopModal';
import { GlobalAuthorityBanner } from './GlobalAuthorityBanner';
import { LiveSendModal } from './LiveSendModal';
import { TopAuthorityRail } from './TopAuthorityRail';

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));

vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

beforeEach(() => {
  overrides.current = {};
});

/**
 * A control or live-ops read that is missing: it has never answered (`never`) or it failed
 * (`failing`). Unknown is not off, not clear and not normal, so none of these words may appear
 * anywhere a component renders while the read is missing.
 */
const REASSURING = ['전송 OFF', '전송 꺼짐', '꺼짐', '포지션 없음', '보유 포지션이 없습니다', '정상'];

type Missing = 'never' | 'failing';

const missingReply = (how: Missing) => (): Promise<unknown> =>
  how === 'never' ? new Promise(() => {}) : Promise.reject(new Error('offline'));

function clientWithMissingReads(how: Missing): McpDesktopClient {
  const reply = missingReply(how);
  return {
    getBaseUrl: () => 'http://127.0.0.1:1',
    liveOrderControl: reply,
    tradingControl: reply,
    automationSessionList: reply,
  } as unknown as McpDesktopClient;
}

/** The generic helper: renders `node` with the read missing and returns what it printed. */
async function renderWithReadMissing(node: React.ReactNode, how: Missing, context: Partial<WorkbenchContextValue> = {}) {
  overrides.current = { client: clientWithMissingReads(how), ...context };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const view = render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider disableAutoBootstrap>{node}</WorkbenchProvider>
    </QueryClientProvider>,
  );
  if (how === 'failing') await waitFor(() => expect(queryClient.isFetching()).toBe(0));
  return view;
}

function expectNothingReassuring(container: HTMLElement) {
  const text = container.ownerDocument.body.textContent ?? '';
  for (const word of REASSURING) {
    expect(text, `"${word}" printed while the read is missing`).not.toContain(word);
  }
}

const AFFECTED: Array<{ name: string; node: React.ReactNode; context?: Partial<WorkbenchContextValue>; says?: RegExp }> = [
  { name: 'the top transmission chip', node: <TopAuthorityRail />, says: /전송 상태 (확인 중|미확인)/ },
  { name: 'the authority banner', node: <GlobalAuthorityBanner /> },
  { name: 'the live-send modal', node: <LiveSendModal />, context: { liveSendModalOpen: true }, says: /LIVE ORDER SENDING: (확인 중|조회 실패)/ },
  { name: 'the emergency-stop modal', node: <EmergencyStopModal />, context: { estopModalOpen: true } },
  { name: 'the LIVE workspace', node: <LiveOpsWorkspace />, context: { workspace: 'activity' }, says: /LIVE · 전송 상태 미확인/ },
];

describe.each(['never', 'failing'] as const)('with every read %s answering', (how) => {
  it.each(AFFECTED)('$name prints nothing reassuring', async ({ node, context, says }) => {
    const { container } = await renderWithReadMissing(node, how, context);
    expectNothingReassuring(container);
    if (says) await waitFor(() => expect(screen.getByText(says)).toBeInTheDocument());
  });
});

describe('a bundle whose live_send_state is UNKNOWN', () => {
  const SESSION = { ...heldSession({ state: 'RUNNING' as never }), session_id: 'sess-live-1', mode: 'LIVE' } as AutomationSessionView;
  /** A LIVE row worded the way an older server words it from its plain boolean: "전송 OFF". */
  const liveRow = {
    session: SESSION,
    strategy_name: 'S3 RSI',
    sort_rank: 2,
    status_view: {
      glyph: 'ok',
      state_label: '실행 중',
      mode_glyph: null,
      mode_label: 'LIVE · 전송 OFF',
      combined_label: 'LIVE · 전송 OFF · 실행 중',
      stop_only: false,
      has_row_warning: false,
      has_error: false,
    },
  };
  const bundle = (over: Record<string, unknown>) => ({
    server_kst_date: '2026-12-10',
    server_utc_date: '2026-12-10',
    live_send_enabled: false,
    emergency_latched: false,
    trading_control: null,
    live_order_control: null,
    roster: [liveRow],
    active_session: SESSION,
    active_strategy_name: 'S3 RSI',
    dashboard: null,
    gate_model: null,
    orders: [],
    fills: [],
    baseline: null,
    decision_totals: null,
    decisions: [],
    selected_decision: null,
    ...over,
  });
  const clientWithBundle = (value: unknown) =>
    ({ ...clientWithMissingReads('failing'), fetchLiveOpsBundle: () => Promise.resolve(value) }) as unknown as McpDesktopClient;

  it.each([
    ['an UNKNOWN answer', { live_send_state: { state: 'UNKNOWN', reason: 'CONTROL_UNAVAILABLE: none' }, roster_truncated: false }],
    ['an older server with no answer and no truncation flag', {}],
  ])('prints nothing reassuring and says 미확인 for %s', async (_name, over) => {
    const { container } = await renderWithReadMissing(<LiveOpsWorkspace />, 'failing', {
      workspace: 'activity',
      client: clientWithBundle(bundle(over)),
    });
    await waitFor(() => expect(screen.getByTestId('send-badge')).toHaveAttribute('data-kind', 'unknown'));
    expect(screen.getByTestId('send-badge')).toHaveTextContent('LIVE · 전송 상태 미확인');
    // The LIVE row and the header say 미확인 too, whatever the server wrote on the row.
    expect(screen.getByRole('button', { name: /KRW-BTC/ }).getAttribute('aria-label')).toContain('LIVE · 전송 미확인');
    expect(screen.getAllByText('LIVE · 전송 미확인').length).toBeGreaterThanOrEqual(2);
    expectNothingReassuring(container);
  });
});

describe('the live-send modal with no read', () => {
  it('names the badge unknown and offers neither switch direction', async () => {
    await renderWithReadMissing(<LiveSendModal />, 'failing', { liveSendModalOpen: true });
    await waitFor(() => expect(screen.getByText('LIVE ORDER SENDING: 조회 실패')).toBeInTheDocument());
    expect(screen.getByTestId('send-switch-unread')).toHaveTextContent('꺼져 있다는 뜻이 아닙니다');
    expect(screen.queryByRole('button', { name: /스위치 ON 활성화/ })).toBeNull();
    expect(screen.queryByRole('button', { name: /스위치 OFF 차단/ })).toBeNull();
    expect(screen.queryByText('CLEAR')).toBeNull();
  });

  it('says it is loading, not off, while the first read is in flight', async () => {
    await renderWithReadMissing(<LiveSendModal />, 'never', { liveSendModalOpen: true });
    expect(screen.getByText('LIVE ORDER SENDING: 확인 중')).toBeInTheDocument();
  });

  it('marks a last known value as such once a refresh failed', async () => {
    const calls: number[] = [];
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:2',
      liveOrderControl: () => {
        calls.push(1);
        return calls.length === 1
          ? Promise.resolve({ live_trading_enabled: true, live_order_control_available: true, sequence: 4, boot_epoch: 'e', observed_at_utc: new Date().toISOString(), emergency_latched: false })
          : Promise.reject(new Error('offline'));
      },
    } as unknown as McpDesktopClient;
    overrides.current = { client, liveSendModalOpen: true };
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <WorkbenchProvider disableAutoBootstrap>
          <LiveSendModal />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(screen.getByText('LIVE ORDER SENDING: ON')).toBeInTheDocument());
    await queryClient.refetchQueries({ queryKey: ['live-order-control-status'] });
    await waitFor(() => expect(screen.getByText(/LIVE ORDER SENDING: ON \(마지막 확인값 · 갱신 실패\)/)).toBeInTheDocument());
  });
});

describe('the emergency-stop modal position list', () => {
  const heldRow = {
    session_id: 's1',
    market: 'KRW-BTC',
    mode: 'LIVE',
    state: 'RUNNING',
    account_identity: 'acct',
    account_risk: {
      balance: { base_total: '0.5', freshness: 'FRESH' },
      risk: { asset_exposure_krw: '1000' },
    },
  };
  const clientWithList = (items: unknown[], counts: { total_count?: number; returned_count?: number }) =>
    ({
      getBaseUrl: () => 'http://127.0.0.1:3',
      tradingControl: () =>
        Promise.resolve({ state: 'RUNNING', sequence: 2, observed_at_utc: new Date().toISOString(), emergency_latched: false, live_trading_enabled: true, order_admission_blocked: false }),
      liveOrderControl: () => Promise.reject(new Error('offline')),
      automationSessionList: () => Promise.resolve({ items, ...counts }),
    }) as unknown as McpDesktopClient;

  it('says there is none only for a list that is whole', async () => {
    await renderWithReadMissing(<EmergencyStopModal />, 'never', {
      client: clientWithList([], { total_count: 0, returned_count: 0 }),
      estopModalOpen: true,
    });
    await waitFor(() => expect(screen.getByTestId('estop-positions-none')).toHaveTextContent('세션 목록에서 확인된 보유 포지션이 없습니다.'));
  });

  it('does not say there is none when the list was cut short', async () => {
    await renderWithReadMissing(<EmergencyStopModal />, 'never', {
      client: clientWithList([], { total_count: 80, returned_count: 50 }),
      estopModalOpen: true,
    });
    await waitFor(() => expect(screen.getByTestId('estop-positions-none')).toHaveTextContent('목록이 전부인지 확인되지 않았습니다'));
    expect(screen.getByTestId('estop-positions')).not.toHaveTextContent('확인된 보유 포지션이 없습니다');
  });

  it('does not say there is none when the response does not say how many sessions exist', async () => {
    await renderWithReadMissing(<EmergencyStopModal />, 'never', {
      client: clientWithList([], {}),
      estopModalOpen: true,
    });
    await waitFor(() => expect(screen.getByTestId('estop-positions-none')).toHaveTextContent('목록이 전부인지 확인되지 않았습니다'));
  });

  it('warns that held positions may be missing from a list that was cut short', async () => {
    await renderWithReadMissing(<EmergencyStopModal />, 'never', {
      client: clientWithList([heldRow], { total_count: 80, returned_count: 50 }),
      estopModalOpen: true,
    });
    await waitFor(() => expect(screen.getByTestId('estop-positions-incomplete')).toBeInTheDocument());
  });

  it('adds no warning to a whole list', async () => {
    await renderWithReadMissing(<EmergencyStopModal />, 'never', {
      client: clientWithList([heldRow], { total_count: 1, returned_count: 1 }),
      estopModalOpen: true,
    });
    await waitFor(() => expect(screen.getByTestId('estop-positions')).toHaveTextContent('KRW-BTC'));
    expect(screen.queryByTestId('estop-positions-incomplete')).toBeNull();
  });
});
