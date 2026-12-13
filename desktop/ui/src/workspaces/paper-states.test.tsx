import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import { useWorkbench, WorkbenchProvider } from '@/state/workbench';
import type { PaperSessionView } from '@/lib/contracts';
import { PaperArenaWorkspace } from './PaperArenaWorkspace';
import { StrategyBacktestWorkspace } from './StrategyBacktestWorkspace';
import { SystemGuardStorageWorkspace } from './SystemGuardStorageWorkspace';

function PaperNotices() {
  const { toasts } = useWorkbench();
  return <>{toasts.map((toast) => <output key={toast.id}>{toast.message}</output>)}</>;
}

function renderPaper(fetchFn: typeof fetch) {
  const client = new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
  return render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="paper" disableAutoBootstrap>
        <PaperArenaWorkspace />
        <PaperNotices />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

type PaperRequest = { action: string; session_id: string; expected_sequence: number; request_id: string };

function renderRecovery(
  state: PaperSessionView['state'],
  cause: PaperSessionView['recovery_cause'],
  respond: (name: string, args: PaperRequest) => Promise<Response>,
) {
  const calls: { name: string; args: PaperRequest }[] = [];
  const session = {
    session_id: 'paper-gap-1', sequence: 8, state, mode: 'SIMULATED', recovery_cause: cause,
    policy_ref: { policy_id: 'p', revision_id: 'v1' }, started_at: '2026-12-12T01:00:00Z',
    markets: [], last_evaluated_at: null,
  };
  renderPaper(async (url, init) => {
    if (String(url).endsWith('/desktop/ui/paper-overview')) {
      return json({
        sessions: [{ session, market_views: [], strategy_name: '모의 전략', state_label_ko: '대기' }],
        active_count: 1, stopped_count: 0, ws_banner: { headline_ko: '연결 대기', tone: 'muted' },
      });
    }
    const rpc = JSON.parse(String(init?.body));
    if (rpc.method === 'initialize') return json({});
    if (rpc.method === 'notifications/initialized') return new Response(null, { status: 202 });
    calls.push({ name: rpc.params.name, args: rpc.params.arguments });
    return respond(rpc.params.name, rpc.params.arguments);
  });
  return { session, calls };
}

function resumeReply(request: PaperRequest, state: PaperSessionView['state']) {
  return {
    receipt: { ...request, sequence: 9, outcome: 'APPLIED' },
    session: { session_id: request.session_id, sequence: 9, state },
  };
}

describe('Paper session resume', () => {
  it('only requests bounded feed recovery on a click, and waits for a matching running session', async () => {
    let finish!: () => void;
    const { session, calls } = renderRecovery('RECOVERY_REQUIRED', 'FEED_GAP', async (_, request) =>
      new Promise<Response>((resolve) => {
        finish = () => {
          session.state = 'RUNNING';
          session.sequence = 9;
          session.recovery_cause = null;
          resolve(json({ result: { structuredContent: resumeReply(request, 'RUNNING') } }));
        };
      }),
    );
    const resume = await screen.findByRole('button', { name: '시세 확인 후 재개' });
    expect(calls).toEqual([]);
    expect(screen.getByText(/지난 구간에 모의 주문을 만들지 않습니다/)).toBeInTheDocument();
    fireEvent.click(resume);
    expect(await screen.findByRole('button', { name: '누락 시세 확인 중…' })).toBeDisabled();
    fireEvent.click(resume);
    await waitFor(() => expect(calls).toEqual([{
      name: 'paper_session_write',
      args: { action: 'resume', request_id: expect.any(String), session_id: 'paper-gap-1', expected_sequence: 8 },
    }]));
    finish();
    expect(await screen.findByText('모의투자 세션이 실행 중입니다.')).toBeInTheDocument();
    expect(await screen.findByRole('button', { name: '일시정지' })).toBeEnabled();
    expect(calls).toHaveLength(1);
  });

  it.each(['PROVIDER_GAP', null, undefined] as const)('blocks manual recovery for %s', async (cause) => {
    const { calls } = renderRecovery('RECOVERY_REQUIRED', cause, async () => json({}));
    expect(await screen.findByText(/직접 재개할 수 없습니다/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /재개/ })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: '종료' })).toBeEnabled();
    expect(calls).toHaveLength(0);
  });

  it('still allows a paused session to resume normally', async () => {
    const { calls } = renderRecovery('PAUSED', null, async (_, request) =>
      json({ result: { structuredContent: resumeReply(request, 'RUNNING') } }),
    );
    fireEvent.click(await screen.findByRole('button', { name: '재개' }));
    expect(await screen.findByText('모의투자 세션이 실행 중입니다.')).toBeInTheDocument();
    expect(calls.map((call) => call.args.action)).toEqual(['resume']);
  });

  it('does not call a valid receipt with incomplete catch-up a successful resume', async () => {
    const { calls } = renderRecovery('RECOVERY_REQUIRED', 'FEED_GAP', async (_, request) =>
      json({ result: { structuredContent: resumeReply(request, 'RECOVERY_REQUIRED') } }),
    );
    fireEvent.click(await screen.findByRole('button', { name: '시세 확인 후 재개' }));
    expect(await screen.findByText(/아직 누락 구간이 남아/)).toBeInTheDocument();
    expect(screen.queryByText('모의투자 세션이 실행 중입니다.')).not.toBeInTheDocument();
    expect(calls).toHaveLength(1);
  });

  it('sends only a request lookup after a mismatched receipt and keeps a missing receipt unconfirmed', async () => {
    const { calls } = renderRecovery('RECOVERY_REQUIRED', 'FEED_GAP', async (_, request) =>
      json({ result: { structuredContent: request.action === 'request'
        ? { request_id: request.request_id, found: false }
        : resumeReply({ ...request, request_id: 'different-request' }, 'RUNNING') } }),
    );
    fireEvent.click(await screen.findByRole('button', { name: '시세 확인 후 재개' }));
    fireEvent.click(await screen.findByRole('button', { name: '서버 상태 재확인' }));
    expect(await screen.findByText(/재개 영수증을 아직 확인하지/)).toBeInTheDocument();
    expect(calls.map(({ name }) => name)).toEqual(['paper_session_write', 'paper_session_query']);
    expect(calls[1]?.args).toEqual({ action: 'request', request_id: calls[0]?.args.request_id });
    expect(screen.getByRole('button', { name: '시세 확인 후 재개' })).toBeDisabled();
  });

  it('reports a preflight conflict as a refusal, with no replay or lost-response message', async () => {
    const { calls } = renderRecovery('RECOVERY_REQUIRED', 'FEED_GAP', async () =>
      json({ result: { isError: true, structuredContent: { error_code: 'CONFLICT' } } }),
    );
    fireEvent.click(await screen.findByRole('button', { name: '시세 확인 후 재개' }));
    expect(await screen.findByText(/서버가 재개 요청을 거절/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '서버 상태 재확인' })).not.toBeInTheDocument();
    expect(calls).toHaveLength(1);
  });

  it('unlocks controls when feed-gap preflight fails with a pre-commit upstream error', async () => {
    const { calls } = renderRecovery('RECOVERY_REQUIRED', 'FEED_GAP', async () =>
      json({ result: { isError: true, structuredContent: { error_code: 'NETWORK_UNAVAILABLE' } } }),
    );
    fireEvent.click(await screen.findByRole('button', { name: '시세 확인 후 재개' }));
    expect(await screen.findByText(/누락 시세 확인에 실패해 재개가 적용되지 않았습니다/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '서버 상태 재확인' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: '시세 확인 후 재개' })).toBeEnabled();
    expect(screen.getByRole('button', { name: '종료' })).toBeEnabled();
    expect(calls).toHaveLength(1);
  });

  it('allows idempotent same-request-id retry after a missing receipt lookup and unlocks on replay', async () => {
    let writeCount = 0;
    const { session, calls } = renderRecovery('RECOVERY_REQUIRED', 'FEED_GAP', async (name, request) => {
      if (name === 'paper_session_query') {
        return json({ result: { structuredContent: { request_id: request.request_id, found: false } } });
      }
      writeCount += 1;
      if (writeCount === 1) {
        return new Response(null, { status: 404 });
      }
      session.state = 'RUNNING';
      session.sequence = 9;
      session.recovery_cause = null;
      return json({
        result: {
          structuredContent: {
            receipt: { ...request, sequence: 9, outcome: 'REPLAYED' },
            session: { session_id: request.session_id, sequence: 9, state: 'RUNNING' },
          },
        },
      });
    });
    fireEvent.click(await screen.findByRole('button', { name: '시세 확인 후 재개' }));
    fireEvent.click(await screen.findByRole('button', { name: '서버 상태 재확인' }));
    const retry = await screen.findByRole('button', { name: '동일 요청 ID로 재시도' });
    fireEvent.click(retry);
    expect(await screen.findByText('모의투자 세션이 실행 중입니다.')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '서버 상태 재확인' })).not.toBeInTheDocument();
    expect(calls.map(({ name }) => name)).toEqual(['paper_session_write', 'paper_session_query', 'paper_session_write']);
    expect(calls[2]?.args.request_id).toBe(calls[0]?.args.request_id);
    expect(calls[2]?.args.expected_sequence).toBe(8);
  });
});

describe('PaperArenaWorkspace read states', () => {
  it('a failed overview says so with retry; it never sits on "조회 중" and never says no sessions', async () => {
    let calls = 0;
    renderPaper(async () => {
      calls += 1;
      return json({ error: 'sqlite busy' }, 500);
    });
    await waitFor(() => expect(screen.getAllByRole('alert').length).toBeGreaterThan(0));
    expect(screen.queryByText(/조회 중/)).not.toBeInTheDocument();
    expect(screen.getByTestId('paper-feed-line')).toHaveTextContent('시세 연결 상태를 확인하지 못했습니다');
    expect(screen.queryByText('실행 중인 실시간 모의투자가 없습니다')).not.toBeInTheDocument();
    expect(screen.queryByText('모의투자 세션 없음')).not.toBeInTheDocument();
    const before = calls;
    fireEvent.click(screen.getAllByRole('button', { name: '재조회' })[0]!);
    await waitFor(() => expect(calls).toBeGreaterThan(before));
  });

  it('shows skeletons while the first read is pending, and no destructive menu without data', () => {
    const hang = new Promise<Response>(() => {});
    renderPaper(() => hang);
    expect(screen.getAllByRole('status', { name: /조회 중/ }).length).toBeGreaterThan(0);
    expect(screen.queryByRole('button', { name: '세션 목록 정리' })).not.toBeInTheDocument();
  });
});

describe('StrategyBacktestWorkspace read states', () => {
  it('failed policy and run reads say so with retry and never read as an empty registry', async () => {
    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49999',
      token: 'a'.repeat(64),
      fetchFn: async () => json({ error: 'sqlite busy' }, 500),
    });
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="strategy" disableAutoBootstrap>
          <StrategyBacktestWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(screen.getAllByTestId('query-error').length).toBe(2));
    expect(screen.getByText(/전략 목록 · 불러오지 못했습니다/)).toBeInTheDocument();
    expect(screen.getByText(/백테스트 목록 · 불러오지 못했습니다/)).toBeInTheDocument();
    expect(screen.queryByText(/등록된 전략이 없습니다/)).not.toBeInTheDocument();
    expect(screen.queryByText(/완료된 백테스트 결과가 아직 없습니다/)).not.toBeInTheDocument();
    // Counts are unknown, not zero.
    expect(screen.queryByText('0건')).not.toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: '재조회' }).length).toBe(2);
  });
});

describe('SystemGuardStorageWorkspace read states and confirmations', () => {
  function renderSystem(fetchFn: typeof fetch) {
    const client = new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
    return render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="system" disableAutoBootstrap>
          <SystemGuardStorageWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
  }

  it('a failed OAuth read says so with retry and never calls the registry clean', async () => {
    renderSystem(async () => json({ error: 'sqlite busy' }, 500));
    await waitFor(() => expect(screen.getByText(/OAuth 클라이언트 목록 · 불러오지 못했습니다/)).toBeInTheDocument());
    expect(screen.queryByText(/깨끗함/)).not.toBeInTheDocument();
    expect(screen.queryByText(/등록된 OAuth 클라이언트가 없습니다/)).not.toBeInTheDocument();
    expect(screen.getByText(/데이터셋 목록 · 불러오지 못했습니다/)).toBeInTheDocument();
    // Counts are unknown, not zero.
    expect(screen.getByText('전체 — · 미참조 —')).toBeInTheDocument();
    expect(screen.getByText(/정기 수집 스케줄 \(—\)/)).toBeInTheDocument();
  });

  it('every irreversible action asks first, naming the outcome, and does not send until confirmed', async () => {
    const writes: string[] = [];
    renderSystem(async (input, init) => {
      const url = String(input);
      if (init?.method === 'POST' && /storage-prune|oauth|resource-delete/.test(url)) writes.push(url);
      return json({ error: 'unavailable' }, 500);
    });
    fireEvent.click(screen.getByRole('button', { name: /SQLite 일괄 정리/ }));
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText('SQLite 일괄 정리와 물리 압축(VACUUM)')).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: '일괄 정리 + VACUUM 실행' })).toBeInTheDocument();
    expect(within(dialog).getByText(/개수를 확인하지 못했습니다|—/)).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole('button', { name: '취소' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: '전체 회수 · 목록 비우기' }));
    expect(within(screen.getByRole('dialog')).getByText('모든 OAuth 토큰 회수와 클라이언트 목록 비우기')).toBeInTheDocument();
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '취소' }));
    expect(writes).toEqual([]);
  });

  it('offers an anchor navigation to each panel', () => {
    renderSystem(async () => json({}, 500));
    const nav = screen.getByRole('navigation', { name: '이 화면의 구역' });
    expect(within(nav).getAllByRole('button').map((b) => b.textContent)).toEqual([
      '서버 · 터널',
      'OAuth 클라이언트',
      '저장소',
      '데이터셋 · 수집 스케줄',
    ]);
    expect(document.getElementById('sys-oauth')).not.toBeNull();
  });
});
