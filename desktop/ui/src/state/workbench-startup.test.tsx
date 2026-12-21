import { QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query';
import { act, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { DesktopBootstrapDto, RuntimeStatusDto } from '@/lib/contracts';
import { retryStartupRead } from './startupRead';
import { useWorkbench, WorkbenchProvider } from './workbench';

const events = vi.hoisted(() => ({ listen: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => events);

const originalHost = window.__TAURI_INTERNALS__;
afterEach(() => {
  window.__TAURI_INTERNALS__ = originalHost;
  events.listen.mockReset();
  vi.useRealTimers();
});

function snapshot(state: string, root = '/old'): DesktopBootstrapDto {
  return {
    runtime: { state, dataRoot: root, tunnelRunning: false, oauthOwnerCodeAvailable: false },
    desktopBaseUrl: 'http://127.0.0.1:49123',
    desktopToken: 'fixture',
    publicPort: 8130,
    domain: 'localhost',
    authMode: 'oauth',
    tradingMcpEnabled: false,
    balancePrivacyMasked: true,
  };
}

function SessionProbe() {
  const { client, runtimeStatus } = useWorkbench();
  const query = useQuery({
    queryKey: ['storage-usage', client?.getBaseUrl()],
    queryFn: () => Promise.resolve(runtimeStatus?.dataRoot),
    enabled: Boolean(client),
    staleTime: Infinity,
  });
  return <output>{client ? query.data : 'offline'}</output>;
}

function mount(loader: () => Promise<DesktopBootstrapDto>) {
  const sse = vi.fn<typeof fetch>(async () => new Response(new ReadableStream(), {
    headers: { 'Content-Type': 'text/event-stream' },
  }));
  const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const view = render(
    <QueryClientProvider client={queries}>
      <WorkbenchProvider bootstrapLoader={loader} sseFetchFn={sse}>
        <SessionProbe />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  return { ...view, sse, queries };
}

function MaskProbe() {
  const { balanceMasked, client } = useWorkbench();
  return <output>{client ? String(balanceMasked) : 'offline'}</output>;
}

describe('desktop startup', () => {
  it('keeps amounts visible after bootstrap although the stored host flag says masked', async () => {
    const queries = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const sse = vi.fn<typeof fetch>(async () => new Response(new ReadableStream(), {
      headers: { 'Content-Type': 'text/event-stream' },
    }));
    render(
      <QueryClientProvider client={queries}>
        <WorkbenchProvider bootstrapLoader={async () => snapshot('running')} sseFetchFn={sse}>
          <MaskProbe />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('false'));
  });

  it('recovers from a stopped autostart snapshot when host event subscription fails', async () => {
    vi.useFakeTimers();
    window.__TAURI_INTERNALS__ = {};
    events.listen.mockRejectedValueOnce(new Error('events unavailable'));
    const load = vi.fn(async () => snapshot('running'))
      .mockResolvedValueOnce(snapshot('stopped'))
      .mockResolvedValueOnce(snapshot('starting'))
      .mockRejectedValueOnce(new Error('temporary IPC failure'));
    const { sse } = mount(load);
    await act(async () => { await vi.dynamicImportSettled(); });
    expect(load).toHaveBeenCalledTimes(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(500); });
    await act(async () => { await vi.advanceTimersByTimeAsync(500); });
    expect(sse).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(500); });
    expect(sse).toHaveBeenCalledTimes(1);
    await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
    expect(load).toHaveBeenCalledTimes(4);
  });

  it('stops retrying persistent bootstrap errors without ever contacting the helper', async () => {
    vi.useFakeTimers();
    const load = vi.fn(async (): Promise<DesktopBootstrapDto> => { throw new Error('IPC unavailable'); });
    const { sse } = mount(load);
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    await act(async () => { await vi.advanceTimersByTimeAsync(6000); });
    expect(load).toHaveBeenCalledTimes(11);
    await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
    expect(load).toHaveBeenCalledTimes(11);
    expect(sse).not.toHaveBeenCalled();
  });

  it('waits for Running even when Starting includes credentials and a ready event is missed', async () => {
    vi.useFakeTimers();
    let dto = snapshot('starting');
    const load = vi.fn(async () => dto);
    const { sse } = mount(load);
    await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
    expect(sse).not.toHaveBeenCalled();
    expect(screen.getByRole('status')).toHaveTextContent('offline');
    dto = snapshot('running');
    await act(async () => { await vi.advanceTimersByTimeAsync(600); });
    expect(sse).toHaveBeenCalledTimes(1);
    const calls = load.mock.calls.length;
    await act(async () => { await vi.advanceTimersByTimeAsync(3000); });
    expect(load).toHaveBeenCalledTimes(calls);
  });

  it('coalesces host changes during bootstrap, discards stale snapshots and retires same-port cached reads', async () => {
    window.__TAURI_INTERNALS__ = {};
    let notify!: (event: { payload: RuntimeStatusDto }) => void;
    events.listen.mockImplementation(async (_: string, handler: typeof notify) => {
      notify = handler;
      return () => {};
    });
    let finish!: (dto: DesktopBootstrapDto) => void;
    let dto = snapshot('running', '/new');
    const load = vi.fn(async () => dto).mockImplementationOnce(
      () => new Promise<DesktopBootstrapDto>((resolve) => { finish = resolve; }),
    );
    const { sse, queries } = mount(load);
    await waitFor(() => expect(load).toHaveBeenCalledTimes(1));
    await act(async () => {
      notify({ payload: snapshot('starting').runtime });
      notify({ payload: dto.runtime });
      finish(snapshot('running', '/superseded'));
    });
    await screen.findByText('/new');
    expect(load).toHaveBeenCalledTimes(2);
    expect(sse).toHaveBeenCalledTimes(1);
    dto = snapshot('running', '/another-root');
    await act(async () => notify({ payload: dto.runtime }));
    await screen.findByText('/another-root');
    expect(queries.getQueryData(['storage-usage', dto.desktopBaseUrl])).toBe('/another-root');
    dto = snapshot('stopped');
    await act(async () => notify({ payload: dto.runtime }));
    expect(screen.getByRole('status')).toHaveTextContent('offline');
    expect(queries.getQueryData(['storage-usage', dto.desktopBaseUrl])).toBeUndefined();
  });

  it('bounds transient fetch retries without retrying refusals, aborts, or decode errors', () => {
    expect(retryStartupRead(1, new TypeError('Load failed'))).toBe(true);
    expect(retryStartupRead(2, new TypeError('Load failed'))).toBe(false);
    for (const error of [new Error('HTTP 401'), new DOMException('Load failed', 'AbortError'), new TypeError('bad payload')]) {
      expect(retryStartupRead(0, error)).toBe(false);
    }
  });
});
