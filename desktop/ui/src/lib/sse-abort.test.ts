import { afterEach, describe, expect, it, vi } from 'vitest';
import { DesktopRealtimeSseClient } from './sse';

// The project carries no Node typings; only the two process listeners the test needs.
const proc = (globalThis as unknown as {
  process: {
    on(event: 'unhandledRejection', listener: (reason: unknown) => void): void;
    off(event: 'unhandledRejection', listener: (reason: unknown) => void): void;
  };
}).process;

describe('DesktopRealtimeSseClient.stop', () => {
  const unhandled: unknown[] = [];
  const record = (reason: unknown) => unhandled.push(reason);

  afterEach(() => {
    proc.off('unhandledRejection', record);
    unhandled.length = 0;
  });

  it('does not leak an unhandled AbortError when a response resolves after the abort', async () => {
    proc.on('unhandledRejection', record);
    // A transport that ignores the abort signal, as a response already in flight does.
    const fetchFn = vi.fn<typeof fetch>(async () => {
      await Promise.resolve();
      return new Response(new ReadableStream<Uint8Array>({ start() {} }), {
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
      });
    });
    const client = new DesktopRealtimeSseClient({
      baseUrl: 'http://127.0.0.1:49200',
      token: 'tok',
      fetchFn,
      callbacks: { onStatus: () => {}, onPhaseChange: () => {} },
    });

    client.start();
    client.stop();
    await new Promise((resolve) => setTimeout(resolve, 20));

    expect(unhandled).toEqual([]);
  });
});
