import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { DesktopBootstrapDto, RuntimeStatusDto } from '@/lib/contracts';
import { WorkbenchProvider } from '@/state/workbench';
import { SystemGuardStorageWorkspace } from './SystemGuardStorageWorkspace';

const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));

const originalHost = window.__TAURI_INTERNALS__;
afterEach(() => {
  window.__TAURI_INTERNALS__ = originalHost;
  invoke.mockReset();
});

function settings(runtime: Partial<RuntimeStatusDto>, desktop = true) {
  window.__TAURI_INTERNALS__ = desktop ? {} : undefined;
  const bootstrap: DesktopBootstrapDto = {
    desktopBaseUrl: '',
    desktopToken: '',
    publicPort: 8130,
    domain: 'local.example',
    authMode: 'none',
    tradingMcpEnabled: false,
    balancePrivacyMasked: true,
    runtime: {
      state: 'stopped',
      dataRoot: '/fixture/public-research',
      tunnelRunning: false,
      oauthOwnerCodeAvailable: false,
      ...runtime,
    },
  };
  render(
    <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider initialWorkspace="system" bootstrapLoader={async () => ({ ...bootstrap })}>
        <SystemGuardStorageWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  return bootstrap;
}

describe('업비트 API 키 관리', () => {
  it('sends only the requested action to native UI, preserves unsaved settings and never starts the server', async () => {
    const bootstrap = settings({ upbitCredentialState: 'missing' });
    const group = await screen.findByRole('group', { name: '업비트 API 키 관리' });
    expect(group.querySelector('input, textarea')).toBeNull();
    expect(group).toHaveTextContent('OAuth');
    const domain = await screen.findByDisplayValue('local.example');
    fireEvent.change(domain, { target: { value: 'draft.example' } });
    invoke.mockImplementation(async (_: string, args: { action: string }) => {
      bootstrap.runtime = {
        ...bootstrap.runtime,
        upbitCredentialState: args.action === 'save' ? 'stored' : 'missing',
      };
      return bootstrap.runtime;
    });
    fireEvent.click(within(group).getByRole('button', { name: 'API 키 등록' }));
    await within(group).findByText('macOS 키체인에 저장됨');
    expect(screen.getByText('실계좌 조회 미확인')).toBeInTheDocument();
    expect(group).toHaveTextContent('이 Mac에서 삭제해도');
    expect(domain).toHaveValue('draft.example');
    const replace = within(group).getByRole('button', { name: 'API 키 교체' });
    await waitFor(() => expect(replace).toBeEnabled());
    fireEvent.click(replace);
    await waitFor(() => expect(invoke).toHaveBeenCalledTimes(2));
    const remove = within(group).getByRole('button', { name: 'API 키 삭제' });
    await waitFor(() => expect(remove).toBeEnabled());
    fireEvent.click(remove);
    await within(group).findByText('API 키 미등록');
    expect(invoke.mock.calls).toEqual([
      ['manage_upbit_credentials', { action: 'save' }],
      ['manage_upbit_credentials', { action: 'save' }],
      ['manage_upbit_credentials', { action: 'delete' }],
    ]);
  });

  it('does not claim a change on cancel or show bridge error contents on failure', async () => {
    const bootstrap = settings({ state: 'failed', pid: null, upbitCredentialState: 'stored' });
    const remove = await screen.findByRole('button', { name: 'API 키 삭제' });
    invoke.mockResolvedValueOnce(bootstrap.runtime).mockRejectedValueOnce(new Error('sensitive detail'));
    fireEvent.click(remove);
    await waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(remove).toBeEnabled());
    expect(screen.getByText('macOS 키체인에 저장됨')).toBeInTheDocument();
    fireEvent.click(remove);
    expect(await screen.findByRole('alert')).toHaveTextContent('키 관리 요청을 완료하지 못했습니다');
    expect(document.body).not.toHaveTextContent('sensitive detail');
  });

  it.each([
    { state: 'starting', pid: null },
    { state: 'stopping', pid: 503 },
    { state: 'failed', pid: 503 },
    { state: 'unknown', pid: null },
  ])('blocks key changes while the server may be active ($state)', async (runtime) => {
    settings({ ...runtime, upbitCredentialState: 'stored' });
    const remove = await screen.findByRole('button', { name: 'API 키 삭제' });
    expect(remove).toBeDisabled();
    expect(screen.getByRole('button', { name: 'API 키 교체' })).toBeDisabled();
    expect(screen.getByText(/서버를 중지하십시오/)).toBeInTheDocument();
    fireEvent.click(remove);
    expect(invoke).not.toHaveBeenCalled();
  });

  it('treats unavailable keychain metadata as unknown', async () => {
    settings({ upbitCredentialState: 'unavailable' });
    await screen.findByText(/키체인을 확인할 수 없습니다/);
    expect(screen.queryByText('API 키 미등록')).toBeNull();
    expect(screen.queryByRole('group', { name: '업비트 API 키 관리' })).toBeNull();
  });

  it('does not expose native actions outside Tauri even if the bootstrap reports a stored key', async () => {
    settings({ upbitCredentialState: 'stored' }, false);
    await screen.findByText(/공개\(no-auth\) 모드에서는 CLI/);
    expect(screen.queryByRole('group', { name: '업비트 API 키 관리' })).toBeNull();
  });
});
