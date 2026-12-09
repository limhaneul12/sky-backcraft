import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import { WorkbenchProvider } from '@/state/workbench';
import { PaperArenaWorkspace } from './PaperArenaWorkspace';
import { StrategyBacktestWorkspace } from './StrategyBacktestWorkspace';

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
