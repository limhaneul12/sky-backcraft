import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import { WorkbenchProvider } from '@/state/workbench';
import { ConnectionWorkspace } from './connection/ConnectionWorkspace';

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));
vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

describe('a failed read is never shown as an empty or zero result', () => {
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
