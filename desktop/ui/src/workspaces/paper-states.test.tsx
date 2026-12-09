import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import { WorkbenchProvider } from '@/state/workbench';
import { PaperArenaWorkspace } from './PaperArenaWorkspace';
import { StrategyBacktestWorkspace } from './StrategyBacktestWorkspace';
import { SystemGuardStorageWorkspace } from './SystemGuardStorageWorkspace';

function renderPaper(fetchFn: typeof fetch) {
  const client = new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
  return render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="paper" disableAutoBootstrap>
        <PaperArenaWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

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
    fireEvent.click(screen.getByRole('button', { name: /원클릭 SQLite 일괄 정리/ }));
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
