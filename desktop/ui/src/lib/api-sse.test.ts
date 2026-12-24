import { describe, expect, it, vi } from 'vitest';
import { McpDesktopClient, McpToolError, parseMcpResponseBody, unwrapMcpToolResult } from './api';
import { DesktopRealtimeSseClient, SseStreamParser } from './sse';
import type { RealtimeStatus } from './contracts';
import { deriveThroughputSeriesFromStatus } from '@/state/workbench/realtimeSeries';

describe('McpDesktopClient & SSE Streamable HTTP parsing', () => {
  it('does not replay realtime_private_restart on a session rejection', async () => {
    let requests = 0;
    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49200',
      token: 'fixture',
      fetchFn: async (_, init) => {
        const call = JSON.parse(String(init?.body));
        if (call.method === 'initialize') return new Response('{}', { headers: { 'mcp-session-id': 'fixture' } });
        if (call.method === 'notifications/initialized') return new Response(null, { status: 202 });
        expect(call.params.name).toBe('realtime_private_restart');
        requests++;
        return new Response(null, { status: 404 });
      },
    });
    await expect(client.realtimePrivateRestart()).rejects.toMatchObject({ httpStatus: 404 });
    expect(requests).toBe(1);
  });

  it('initializes once and reuses mcp-session-id so subsequent tool calls take 1 HTTP POST', async () => {
    const calls: Array<{ url: string; method: string; headers: Record<string, string>; body: unknown }> = [];

    const mockFetch = vi.fn<typeof fetch>(async (input, init) => {
      const url = String(input);
      const headers = (init?.headers ?? {}) as Record<string, string>;
      const parsedBody = init?.body ? JSON.parse(String(init.body)) : null;
      calls.push({ url, method: init?.method ?? 'GET', headers, body: parsedBody });

      if (parsedBody?.method === 'initialize') {
        return new Response(JSON.stringify({ jsonrpc: '2.0', id: parsedBody.id, result: { protocolVersion: '2025-03-26' } }), {
          status: 200,
          headers: { 'Content-Type': 'application/json', 'mcp-session-id': 'sess-abc-123' },
        });
      }
      if (parsedBody?.method === 'notifications/initialized') {
        return new Response(null, { status: 202 });
      }
      if (parsedBody?.method === 'tools/call') {
        const toolName = parsedBody.params.name;
        const ssePayload = `event: message\ndata: ${JSON.stringify({
          jsonrpc: '2.0',
          id: parsedBody.id,
          result: {
            content: [{ type: 'text', text: JSON.stringify({ echoedTool: toolName }) }],
            isError: false,
          },
        })}\n\n`;
        return new Response(ssePayload, {
          status: 200,
          headers: { 'Content-Type': 'text/event-stream' },
        });
      }
      return new Response(JSON.stringify({ ok: true }), { status: 200 });
    });

    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49200/',
      token: 'deadbeef'.repeat(8),
      fetchFn: mockFetch,
    });

    const first = await client.callTool<{ echoedTool: string }>('lab_status', {});
    const second = await client.callTool<{ echoedTool: string }>('realtime_status', {});

    expect(first.echoedTool).toBe('lab_status');
    expect(second.echoedTool).toBe('realtime_status');

    // Handshake: initialize (1) + notifications/initialized (1) + 2 tool calls = 4 total HTTP POSTs
    expect(calls).toHaveLength(4);
    expect(calls[2]?.headers['mcp-session-id']).toBe('sess-abc-123');
    expect(calls[3]?.headers['mcp-session-id']).toBe('sess-abc-123');
    expect(calls[2]?.headers.Authorization).toBe(`Bearer ${'deadbeef'.repeat(8)}`);
  });

  it('skips repeated initialize handshakes on stateless JSON MCP servers without mcp-session-id', async () => {
    let initCount = 0;
    const mockFetch = vi.fn<typeof fetch>(async (_input, init) => {
      const parsedBody = init?.body ? JSON.parse(String(init.body)) : null;
      if (parsedBody?.method === 'initialize') {
        initCount += 1;
        return new Response(
          JSON.stringify({ jsonrpc: '2.0', id: parsedBody.id, result: { protocolVersion: '2025-03-26' } }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (parsedBody?.method === 'notifications/initialized') {
        return new Response(null, { status: 202 });
      }
      return new Response(
        JSON.stringify({
          jsonrpc: '2.0',
          id: parsedBody?.id ?? 1,
          result: { content: [{ type: 'text', text: '{"ok":true}' }], isError: false },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    });

    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49200',
      token: 'a'.repeat(64),
      fetchFn: mockFetch,
    });
    await client.callTool('lab_status', {});
    await client.callTool('realtime_status', {});
    await client.callTool('upbit_account_balances', {});
    expect(initCount).toBe(1);
  });

  it('extracts structured McpToolError when tool returns isError=true', () => {
    const rpc = parseMcpResponseBody(
      'application/json',
      JSON.stringify({
        jsonrpc: '2.0',
        id: 2,
        result: {
          isError: true,
          content: [
            {
              type: 'text',
              text: JSON.stringify({ error: { code: 'CONFLICT', message: 'CAS sequence mismatch' } }),
            },
          ],
        },
      }),
    );

    expect(() => unwrapMcpToolResult(rpc)).toThrowError(McpToolError);
    try {
      unwrapMcpToolResult(rpc);
    } catch (err) {
      expect(err).toBeInstanceOf(McpToolError);
      expect((err as McpToolError).code).toBe('CONFLICT');
      expect((err as McpToolError).message).toBe('CAS sequence mismatch');
    }
  });

  it('calls Desktop fast batch routes with Bearer authentication', async () => {
    const routes: string[] = [];
    let deleteBody: unknown = null;
    const mockFetch = vi.fn<typeof fetch>(async (input, init) => {
      const url = String(input);
      const headers = (init?.headers ?? {}) as Record<string, string>;
      expect(headers.Authorization, url).toBe('Bearer secret-token');
      routes.push(url.slice(url.indexOf('/desktop/ui/')));
      if (url.endsWith('/desktop/ui/resource-delete')) deleteBody = JSON.parse(String(init?.body ?? '{}'));
      return new Response('{}', { status: 200 });
    });

    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49200',
      token: 'secret-token',
      fetchFn: mockFetch,
    });

    await client.fetchRunChartBundle({ run_id: 'r1', model_id: null, preferred_policy_id: 'pol-ai-1', max_points: 600 });
    await client.exportRunLedgerCsv({ run_id: 'r1', model_id: 'm1', section: 'fills' });
    await client.fetchPolicyDetail({ policy_id: 'pol-ai-1', run_id: 'r1' });
    await client.fetchPaperOverview();
    await client.stopAllPaperSessions();
    await client.fetchLiveOpsBundle({ selected_session_id: 'live-1', kst_date: '2026-12-08', selected_intent_id: 'intent-1' });
    await client.pruneStorage({ target: 'strategies_and_runs', keep_recent: 0, compact: false });
    await client.fetchPoliciesOverview();
    await client.deleteResource('paper_session', 'ps-1');

    expect(routes).toHaveLength(9);
    expect(deleteBody).toEqual({ kind: 'paper_session', id: 'ps-1' });
  });
});

describe('SseStreamParser & DesktopRealtimeSseClient', () => {
  it('parses chunk-split SSE frames with snapshot, status, keepalive comments, and retry', () => {
    const parser = new SseStreamParser();
    const part1 = ': keepalive\r\nevent: snapshot\r\nretry: 3000\r\ndata: {"observed_at_utc":';
    const part2 = '"2026-11-20T06:00:00Z"}\r\n\r\nevent: status\ndata: {"ok":true}\n\n';

    expect(parser.feed(part1)).toEqual([]);
    const events = parser.feed(part2);
    expect(events).toHaveLength(2);
    expect(events[0]).toMatchObject({
      event: 'snapshot',
      retryMs: 3000,
      data: '{"observed_at_utc":"2026-11-20T06:00:00Z"}',
    });
    expect(events[1]).toMatchObject({
      event: 'status',
      data: '{"ok":true}',
    });
  });

  it('streams authenticated SSE snapshot and status events over fetch', async () => {
    const sampleStatus: RealtimeStatus = {
      observed_at_utc: '2026-11-20T06:00:00Z',
      market: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 2,
        last_received_at_utc: '2026-11-20T05:59:59Z',
        last_reconciled_at_utc: '2026-11-20T05:59:58Z',
        reconnect_count: 1,
        dropped_messages: 0,
        ready_for_decisions: true,
        received_event_count: 420,
        events_last_60s: 18,
        disconnect_count: 1,
        last_reconnect_duration_ms: 850,
        total_downtime_ms: 850,
        recent_reconnects: [],
      },
      private: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 1,
        last_received_at_utc: '2026-11-20T05:59:55Z',
        last_reconciled_at_utc: '2026-11-20T05:59:50Z',
        reconnect_count: 0,
        dropped_messages: 0,
        ready_for_decisions: true,
        received_event_count: 12,
        events_last_60s: 2,
        disconnect_count: 0,
        total_downtime_ms: 0,
        recent_reconnects: [],
      },
    };

    const encoder = new TextEncoder();
    const received: Array<{ type: string; events: number | undefined }> = [];

    const mockFetch = vi.fn<typeof fetch>(async (_url, init) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      expect(headers.Authorization).toBe('Bearer tok-123');
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(
            encoder.encode(`event: snapshot\ndata: ${JSON.stringify(sampleStatus)}\n\n`),
          );
          controller.close();
        },
      });
      return new Response(stream, {
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
      });
    });

    await new Promise<void>((resolve) => {
      const sse = new DesktopRealtimeSseClient({
        baseUrl: 'http://127.0.0.1:49200',
        token: 'tok-123',
        fetchFn: mockFetch,
        callbacks: {
          onStatus: (status, eventType) => {
            received.push({ type: eventType, events: status.market.received_event_count });
            sse.stop();
            resolve();
          },
          onPhaseChange: () => {},
        },
      });
      sse.start();
    });

    expect(received).toEqual([{ type: 'snapshot', events: 420 }]);
  });

  it('derives merged 30-sample throughput series directly from backend throughput_history', () => {
    const status: RealtimeStatus = {
      observed_at_utc: '2026-12-07T01:00:20Z',
      market: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 1,
        last_received_at_utc: '2026-12-07T01:00:20Z',
        last_reconciled_at_utc: '2026-12-07T01:00:20Z',
        reconnect_count: 0,
        dropped_messages: 0,
        ready_for_decisions: true,
        throughput_history: [
          { at_utc: '2026-12-07T01:00:10Z', events_per_min: 18, disconnected: false },
          { at_utc: '2026-12-07T01:00:00Z', events_per_min: 12, disconnected: false },
        ],
      },
      private: {
        state: 'RECOVERING',
        connection_count: 1,
        subscription_count: 1,
        last_received_at_utc: '2026-12-07T01:00:10Z',
        last_reconciled_at_utc: null,
        reconnect_count: 1,
        dropped_messages: 0,
        ready_for_decisions: false,
        throughput_history: [
          { at_utc: '2026-12-07T01:00:10Z', events_per_min: 6, disconnected: true },
        ],
      },
    };

    expect(deriveThroughputSeriesFromStatus(status)).toEqual([
      { atUtc: '2026-12-07T01:00:00Z', eventsPerMin: 12, disconnected: false },
      { atUtc: '2026-12-07T01:00:10Z', eventsPerMin: 24, disconnected: true },
    ]);

    const withoutHistory: RealtimeStatus = {
      ...status,
      market: { ...status.market, throughput_history: [] },
      private: { ...status.private, throughput_history: [] },
    };
    expect(deriveThroughputSeriesFromStatus(withoutHistory)).toBeNull();
  });
});
