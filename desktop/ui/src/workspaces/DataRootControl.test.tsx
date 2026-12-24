import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { DesktopBootstrapDto, RuntimeStatusDto } from '@/lib/contracts';
import { McpDesktopClient } from '@/lib/api';
import { WorkbenchProvider } from '@/state/workbench';
import { SettingsWorkspace } from './settings/SettingsWorkspace';

const { invoke, listen } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen }));

const originalHost = window.__TAURI_INTERNALS__;
const originalClipboard = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
const defaultRoot = '/fixture/default/research';
const customBase = '/Volumes/External Drive/백크래프트 데이터';

afterEach(() => {
  window.__TAURI_INTERNALS__ = originalHost;
  if (originalClipboard) Object.defineProperty(navigator, 'clipboard', originalClipboard);
  else Reflect.deleteProperty(navigator, 'clipboard');
  invoke.mockReset();
  listen.mockReset();
});

function renderSettings(runtime: Partial<RuntimeStatusDto> = {}, desktop = true) {
  window.__TAURI_INTERNALS__ = desktop ? {} : undefined;
  const bootstrap: DesktopBootstrapDto = {
    desktopBaseUrl: '',
    desktopToken: '',
    publicPort: 8130,
    tradingMcpEnabled: false,
    balancePrivacyMasked: true,
    maxModelEvents: 100_000,
    maxRunEvents: 400_000,
    runtime: {
      state: 'stopped',
      dataRoot: defaultRoot,
      dataRootBase: null,
      upbitCredentialState: 'missing',
      ...runtime,
    },
  };
  render(
    <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider initialWorkspace="settings" bootstrapLoader={async () => ({ ...bootstrap })}>
        <SettingsWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  return bootstrap;
}

describe('데이터 루트 선택', () => {
  it('retires the previous database sample and its pending cleanup confirmation on server stop', async () => {
    window.__TAURI_INTERNALS__ = {};
    let notify!: (event: { payload: RuntimeStatusDto }) => void;
    listen.mockImplementation(async (_: string, handler: typeof notify) => {
      notify = handler;
      return () => {};
    });
    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49123',
      token: 'fixture',
      fetchFn: async () => new Response('offline', { status: 503 }),
    });
    const prune = vi.spyOn(client, 'pruneStorage');
    vi.spyOn(client, 'storageMaintenanceGrowth').mockResolvedValue({
      sample: {
        observed_at_utc: '2026-12-12T00:00:00Z',
        database_scope_digest: 'old-scope',
        usage: {
          sqlite_allocated_bytes: 1, sqlite_live_bytes: 1, sqlite_reusable_bytes: 0,
          sqlite_wal_bytes: 0, sqlite_effective_bytes: 1, raw_bytes: 0,
          sealed_ledger_bytes: 0, exports_bytes: 0, managed_backup_bytes: 0, total_managed_bytes: 1,
        },
      },
    });
    const next: DesktopBootstrapDto = {
      desktopBaseUrl: '', desktopToken: '', publicPort: 8130,
      tradingMcpEnabled: false, balancePrivacyMasked: true,
      maxModelEvents: 100_000, maxRunEvents: 400_000,
      runtime: {
        state: 'stopped', dataRootBase: customBase, dataRoot: customBase + '/research',
      },
    };
    render(
      <QueryClientProvider client={new QueryClient()}>
        <WorkbenchProvider
          initialClient={client}
          initialWorkspace="settings"
          bootstrapLoader={async () => next}
          sseFetchFn={async () => new Response(new ReadableStream(), { headers: { 'Content-Type': 'text/event-stream' } })}
        >
          <SettingsWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(listen).toHaveBeenCalled());
    fireEvent.click(screen.getByRole('button', { name: '증가율 측정' }));
    await screen.findByText(/기준 샘플 확보됨/);
    fireEvent.click(screen.getByRole('button', { name: /SQLite 일괄 정리/ }));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    await act(async () => notify({ payload: next.runtime }));
    await screen.findByText(customBase);
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.queryByText(/기준 샘플 확보됨/)).toBeNull();
    expect(prune).not.toHaveBeenCalled();
  });

  it('uses a native picker, copies the active root rather than its parent, and resets without starting the server', async () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const bootstrap = renderSettings();
    const portInput = await screen.findByDisplayValue('8130');
    fireEvent.change(portInput, { target: { value: '8145' } });
    const row = within(screen.getByTestId('system-data-root-row'));
    expect(row.queryByRole('button', { name: '기본 위치로 복원' })).toBeNull();
    expect(row.getByText(/기존 데이터는 이동하지 않습니다/)).toHaveTextContent('research 폴더');
    invoke.mockImplementation(async (_: string, args: { action: string }) => {
      const choose = args.action === 'choose';
      bootstrap.runtime = {
        ...bootstrap.runtime,
        dataRootBase: choose ? customBase : null,
        dataRoot: choose ? customBase + '/research' : defaultRoot,
      };
      return bootstrap.runtime;
    });
    fireEvent.click(row.getByRole('button', { name: '폴더 선택' }));
    await row.findByText(customBase);
    expect(row.getByTestId('system-data-root-value')).toHaveTextContent(customBase + '/research');
    expect(row.getByTestId('system-data-root-helper')).toHaveTextContent('BACKCRAFT_DATA_ROOT 또는 --data-root');
    expect(portInput).toHaveValue(8145);
    fireEvent.click(row.getByRole('button', { name: '데이터 루트 경로 복사' }));
    expect(writeText).toHaveBeenCalledWith(customBase + '/research');
    const reset = row.getByRole('button', { name: '기본 위치로 복원' });
    await waitFor(() => expect(reset).toBeEnabled());
    fireEvent.click(reset);
    await row.findByText(defaultRoot);
    expect(row.queryByText(customBase)).toBeNull();
    expect(invoke.mock.calls).toEqual([
      ['manage_data_root', { action: 'choose' }],
      ['manage_data_root', { action: 'reset' }],
    ]);
  });

  it('preserves the old path after cancellation or failure and omits bridge details', async () => {
    const bootstrap = renderSettings({ state: 'failed', pid: null });
    const choose = await screen.findByRole('button', { name: '폴더 선택' });
    invoke.mockResolvedValueOnce(bootstrap.runtime).mockRejectedValueOnce(new Error('sensitive path'));
    fireEvent.click(choose);
    expect(screen.getByRole('button', { name: 'API 키 등록' })).toBeDisabled();
    await waitFor(() => expect(choose).toBeEnabled());
    expect(screen.getByTestId('system-data-root-value')).toHaveTextContent(defaultRoot);
    fireEvent.click(choose);
    expect(await screen.findByRole('alert')).toHaveTextContent('데이터 위치를 변경하지 못했습니다');
    expect(document.body).not.toHaveTextContent('sensitive path');
    expect(screen.getByTestId('system-data-root-value')).toHaveTextContent(defaultRoot);
  });

  it.each([
    { state: 'running', pid: 500 },
    { state: 'stopping', pid: null },
    { state: 'failed', pid: 500 },
  ])('blocks path changes during $state when a server might be active', async (runtime) => {
    renderSettings({ ...runtime, dataRootBase: customBase, dataRoot: customBase + '/research' });
    const choose = await screen.findByRole('button', { name: '폴더 선택' });
    expect(choose).toBeDisabled();
    expect(screen.getByRole('button', { name: '기본 위치로 복원' })).toBeDisabled();
    fireEvent.click(choose);
    expect(invoke).not.toHaveBeenCalled();
  });

  it('shows a root the host does not report as missing, with no copy button', async () => {
    renderSettings({ dataRoot: null });
    await screen.findByDisplayValue('8130');
    const row = within(screen.getByTestId('system-data-root-row'));
    expect(row.getByText('미확인')).toBeInTheDocument();
    expect(row.queryByRole('button', { name: '데이터 루트 경로 복사' })).toBeNull();
  });

  it('keeps native actions out of a standalone browser', async () => {
    renderSettings({}, false);
    await screen.findByText(defaultRoot);
    expect(screen.queryByRole('button', { name: '폴더 선택' })).toBeNull();
  });
});
