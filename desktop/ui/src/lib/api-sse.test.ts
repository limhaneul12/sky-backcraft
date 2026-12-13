import { describe, expect, it, vi } from 'vitest';
import { McpDesktopClient, McpToolError, parseMcpResponseBody, unwrapMcpToolResult } from './api';
import { DesktopRealtimeSseClient, SseStreamParser } from './sse';
import type { RealtimeStatus } from './contracts';
import { deriveThroughputSeriesFromStatus } from '@/state/workbench';

describe('McpDesktopClient & SSE Streamable HTTP parsing', () => {
  it.each(['realtime_private_restart', 'paper_session_write'])('does not replay %s on a session rejection', async (tool) => {
    let requests = 0;
    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49200',
      token: 'fixture',
      fetchFn: async (_, init) => {
        const call = JSON.parse(String(init?.body));
        if (call.method === 'initialize') return new Response('{}', { headers: { 'mcp-session-id': 'fixture' } });
        if (call.method === 'notifications/initialized') return new Response(null, { status: 202 });
        expect(call.params.name).toBe(tool);
        requests++;
        return new Response(null, { status: 404 });
      },
    });
    const result = tool === 'paper_session_write'
      ? client.paperSessionWrite({ action: 'resume', session_id: 'paper-test', request_id: 'req-test', expected_sequence: 1 })
      : client.realtimePrivateRestart();
    await expect(result).rejects.toMatchObject({ httpStatus: 404 });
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
    expect(client.getSessionId()).toBe('sess-abc-123');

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
    const mockFetch = vi.fn<typeof fetch>(async (input, init) => {
      const url = String(input);
      const headers = (init?.headers ?? {}) as Record<string, string>;
      expect(headers.Authorization).toBe('Bearer secret-token');
      if (url.endsWith('/desktop/ui/oauth-grants')) {
        return new Response(JSON.stringify({ oauth_enabled: true, clients: [] }), { status: 200 });
      }
      if (url.endsWith('/desktop/ui/oauth-revoke')) {
        return new Response(JSON.stringify({ revoked_access_tokens: 2 }), { status: 200 });
      }
      if (url.endsWith('/desktop/ui/run-chart-bundle')) {
        const body = JSON.parse(String(init?.body ?? '{}'));
        expect(body).toEqual({
          run_id: 'r1',
          model_id: null,
          preferred_policy_id: 'pol-ai-1',
          max_points: 600,
        });
        return new Response(
          JSON.stringify({
            summary: { run_id: 'r1', models: [], validations: [] },
            selected_model_id: 'm1',
            model_costs: { run_id: 'r1', model_id: 'm1', total_fees: '10' },
            equity_chart: { run_id: 'r1', model_id: 'm1', records: [] },
            net_pnl: '250000',
            max_drawdown_ratio: '-0.032',
            ema_20: [{ time_utc: '2026-12-07T00:00:00Z', value: 140000000 }],
            ema_60: [{ time_utc: '2026-12-07T00:00:00Z', value: 138000000 }],
            markers: [{ time_utc: '2026-12-07T00:00:00Z', side: 'BUY', text: '매수' }],
          }),
          { status: 200 },
        );
      }
      if (url.endsWith('/desktop/ui/run-ledger-csv')) {
        expect(init?.method).toBe('POST');
        const body = JSON.parse(String(init?.body ?? '{}'));
        expect(body).toEqual({ run_id: 'r1', model_id: 'm1', section: 'fills' });
        return new Response(
          JSON.stringify({
            filename: 'sky-backcraft-r1-m1-fills.csv',
            csv: 'run_id,model_id\nr1,m1\n',
            row_count: 1,
          }),
          { status: 200 },
        );
      }
      if (url.endsWith('/desktop/ui/policy-detail')) {
        expect(init?.method).toBe('POST');
        const body = JSON.parse(String(init?.body ?? '{}'));
        expect(body).toEqual({ policy_id: 'pol-ai-1', run_id: 'r1' });
        return new Response(
          JSON.stringify({
            snapshot: {
              reference: { policy_id: 'pol-ai-1', revision_id: 'rev-1', definition_digest: 'a'.repeat(64) },
              revision_number: 1,
              parent_revision_id: null,
              family: 'OTHER',
              origin: 'USER',
              definition: {
                schema_version: '1.0',
                name: 'AI 추세 추종',
                description: 'EMA 크로스 전략',
                program: { kind: 'BUILTIN', strategy: { kind: 'BUY_AND_HOLD' } },
              },
            },
            request_id: 'req-1',
            created_at: '2026-12-07T00:00:00Z',
          }),
          { status: 200 },
        );
      }
      if (url.endsWith('/desktop/ui/paper-overview')) {
        expect(init?.method).toBe('GET');
        return new Response(
          JSON.stringify({
            active_count: 1,
            stopped_count: 0,
            ws_banner: {
              tone: 'ok',
              pulse: true,
              headline_ko: '실시간 Upbit WebSocket 수신 중',
              events_last_60s: 24,
              last_received_at_utc: '2026-12-07T01:00:00Z',
              recovery_pages_scanned: null,
              recovery_page_limit: null,
            },
            recent_reconnects: [],
            sessions: [],
          }),
          { status: 200 },
        );
      }
      if (url.endsWith('/desktop/ui/paper-stop-all')) {
        expect(init?.method).toBe('POST');
        return new Response(JSON.stringify({ stopped_count: 2 }), { status: 200 });
      }
      if (url.endsWith('/desktop/ui/live-ops-bundle')) {
        expect(init?.method).toBe('POST');
        const body = JSON.parse(String(init?.body ?? '{}'));
        expect(body).toEqual({
          selected_session_id: 'live-1',
          kst_date: '2026-12-08',
          selected_intent_id: 'intent-1',
        });
        return new Response(
          JSON.stringify({
            server_kst_date: '2026-12-08',
            server_utc_date: '2026-12-07',
            live_send_enabled: false,
            emergency_latched: false,
            trading_control: null,
            live_order_control: null,
            roster: [],
            active_session: null,
            active_strategy_name: null,
            dashboard: null,
            gate_model: null,
            orders: [],
            fills: [],
            baseline: null,
            decision_totals: null,
            decisions: [],
            selected_decision: null,
          }),
          { status: 200 },
        );
      }
      if (url.endsWith('/desktop/ui/storage-prune')) {
        expect(init?.method).toBe('POST');
        const body = JSON.parse(String(init?.body ?? '{}'));
        expect(body).toEqual({
          target: 'strategies_and_runs',
          keep_recent: 0,
          compact: false,
        });
        return new Response(
          JSON.stringify({
            target: 'strategies_and_runs',
            compacted: false,
            pruned_schedule_fires: 0,
            deleted_datasets: 0,
            deleted_jobs: 0,
            deleted_runs: 2,
            deleted_policies: 1,
            deleted_paper_sessions: 0,
            deleted_schedules: 0,
            reclaimed_bytes: 2048,
            before: { allocated_bytes: 0, live_bytes: 0, reusable_bytes: 0, wal_bytes: 0, limit_bytes: 1, utilization: 0, main_db_utilization: 0, effective_db_bytes: 0, effective_utilization: 0 },
            after: { allocated_bytes: 0, live_bytes: 0, reusable_bytes: 0, wal_bytes: 0, limit_bytes: 1, utilization: 0, main_db_utilization: 0, effective_db_bytes: 0, effective_utilization: 0 },
          }),
          { status: 200 },
        );
      }
      if (url.endsWith('/desktop/ui/policies-overview')) {
        expect(init?.method).toBe('GET');
        return new Response(
          JSON.stringify({
            total_count: 1,
            unreferenced_user_count: 1,
            items: [
              {
                policy_id: 'pol-ai-1',
                name: 'AI 추세 추종',
                description: 'EMA 크로스 전략',
                origin: 'USER',
                family: 'OTHER',
                head_revision_id: 'rev-1',
                revision_count: 2,
                created_at: '2026-12-07T00:00:00Z',
                indicators_summary: ['EMA(20)', 'EMA(60)'],
                rules_summary: 'EMA(20) > EMA(60) 진입',
                run_count: 3,
                active_paper_count: 1,
                active_live_count: 0,
                referenced: true,
              },
            ],
          }),
          { status: 200 },
        );
      }
      if (url.endsWith('/desktop/ui/resource-delete')) {
        expect(init?.method).toBe('POST');
        const body = JSON.parse(String(init?.body ?? '{}'));
        expect(body).toEqual({ kind: 'paper_session', id: 'ps-1' });
        return new Response(
          JSON.stringify({
            deleted: true,
            kind: 'paper_session',
            id: 'ps-1',
            reclaimed_bytes: 4096,
          }),
          { status: 200 },
        );
      }
      return new Response('not found', { status: 404 });
    });

    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49200',
      token: 'secret-token',
      fetchFn: mockFetch,
    });

    const grants = await client.fetchOAuthGrants();
    expect(grants.oauth_enabled).toBe(true);

    const revoked = await client.revokeOAuthGrants('client-1');
    expect(revoked.revoked_access_tokens).toBe(2);

    const bundle = await client.fetchRunChartBundle({
      run_id: 'r1',
      model_id: null,
      preferred_policy_id: 'pol-ai-1',
      max_points: 600,
    });
    expect(bundle.summary.run_id).toBe('r1');
    expect(bundle.selected_model_id).toBe('m1');
    expect(bundle.net_pnl).toBe('250000');
    expect(bundle.max_drawdown_ratio).toBe('-0.032');
    expect(bundle.ema_20).toHaveLength(1);
    expect(bundle.markers?.[0]?.side).toBe('BUY');

    const csvRes = await client.exportRunLedgerCsv({ run_id: 'r1', model_id: 'm1', section: 'fills' });
    expect(csvRes.filename).toBe('sky-backcraft-r1-m1-fills.csv');
    expect(csvRes.row_count).toBe(1);

    const policyRev = await client.fetchPolicyDetail({ policy_id: 'pol-ai-1', run_id: 'r1' });
    expect(policyRev.snapshot.definition.name).toBe('AI 추세 추종');

    const paperOverview = await client.fetchPaperOverview();
    expect(paperOverview.active_count).toBe(1);
    expect(paperOverview.ws_banner.tone).toBe('ok');

    const stopAll = await client.stopAllPaperSessions();
    expect(stopAll.stopped_count).toBe(2);

    const liveBundle = await client.fetchLiveOpsBundle({
      selected_session_id: 'live-1',
      kst_date: '2026-12-08',
      selected_intent_id: 'intent-1',
    });
    expect(liveBundle.server_kst_date).toBe('2026-12-08');

    const pruneRes = await client.pruneStorage({
      target: 'strategies_and_runs',
      keep_recent: 0,
      compact: false,
    });
    expect(pruneRes.deleted_runs).toBe(2);
    expect(pruneRes.deleted_policies).toBe(1);

    const overview = await client.fetchPoliciesOverview();
    expect(overview.total_count).toBe(1);
    expect(overview.items[0]?.name).toBe('AI 추세 추종');

    const delOutcome = await client.deleteResource('paper_session', 'ps-1');
    expect(delOutcome).toEqual({
      deleted: true,
      kind: 'paper_session',
      id: 'ps-1',
      reclaimed_bytes: 4096,
    });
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
