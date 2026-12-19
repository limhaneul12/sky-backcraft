import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import { WorkbenchProvider } from '@/state/workbench';
import { ConnectionWorkspace } from './connection/ConnectionWorkspace';
import { StrategyWorkspaceHeader } from './strategy/StrategyWorkspaceHeader';

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));
vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

describe('a failed read is never shown as an empty or zero result', () => {
  it('research header: unknown run list claims neither 0건 nor 기록 없음', () => {
    render(
      <StrategyWorkspaceHeader
        client={{} as McpDesktopClient}
        selectedPolicy={null}
        totalRunsCount={0}
        runsUnknown="failed"
        visibleRuns={[]}
        activeRunId={null}
        summary={null}
        activeModel={null}
        policyNameById={new Map()}
        actionBusy={false}
        onSelectRun={() => undefined}
        onSelectModel={() => undefined}
        onRefreshAll={() => undefined}
        onExportCsv={() => undefined}
        onInspectEvidence={() => undefined}
      />,
    );
    expect(screen.queryByText(/0건/)).toBeNull();
    expect(screen.queryByText('백테스트 기록 없음')).toBeNull();
    expect(screen.getByText('백테스트 건수 확인 못 함')).toBeTruthy();
  });

  it('connection: failed status read says unknown in the subscription, reconnect and throughput panels', async () => {
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:1',
      realtimeStatus: () => Promise.reject(new Error('Desktop API failed (503)')),
    } as unknown as McpDesktopClient;
    overrides.current = { client, realtimeStatus: null, pushToast: vi.fn() };
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider disableAutoBootstrap>
          <ConnectionWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(screen.getByText(/구독 현황을 확인할 수 없습니다/)).toBeTruthy());
    expect(screen.queryByText(/활성 구독 없음/)).toBeNull();
    expect(screen.queryByText('기록된 재연결 이력이 없습니다.')).toBeNull();
    expect(screen.queryByText('이 연결의 수신 이력이 없습니다')).toBeNull();
    expect(screen.getByText(/재연결 이력을 확인할 수 없습니다/)).toBeTruthy();
  });
});
