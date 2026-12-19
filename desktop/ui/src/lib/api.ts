import type {
  AutomationAccountReadRefresh,
  AutomationAccountDayBaselineStatus,
  AutomationPerformanceReport,
  AutomationPositionRelease,
  AutomationSessionMode,
  AutomationSessionView,
  CandleInterval,
  CollectionFreshness,
  CollectionScheduleRecord,
  DatasetCatalogPage,
  DirectResourceDeleteOutcome,
  EmergencyStopClearResponse,
  LiveOpsBundleResponse,
  LiveOrderControlResponse,
  OAuthGrantsResponse,
  PaperOverviewResponse,
  PaperSessionView,
  PolicyHeader,
  PolicyOverviewPage,
  PolicyRevision,
  PolicyRevisionRef,
  PortfolioOverview,
  RealtimeStatus,
  RunChartBundle,
  RunHistoryEntry,
  RunLedgerCsvResponse,
  RunLedgerResult,
  RunResultSummary,
  StorageGrowthResult,
  PnlWaveformRequest,
  PnlWaveformResponse,
  SessionChartRequest,
  SessionChartResponse,
  StorageGrowthSample,
  StoragePruneOutcome,
  StorageUsage,
  TradingControlStatus,
  UpbitAccountBalancesResponse,
  UpbitOrdersPage,
} from './contracts';
import { normalizeBaseUrl } from './tauri';
import { McpToolError, parseMcpResponseBody, unwrapMcpToolResult } from './api/mcpProtocol';
import type {
  MarketCatalogQueryDto,
  MarketCatalogSnapshotDto,
  MarketMicrostructureQueryDto,
  MarketMicrostructureSnapshotDto,
} from './api/microstructure';

export type {
  MarketCatalogQueryDto,
  MarketCatalogSnapshotDto,
  MarketCautionFlagsDto,
  MarketMicrostructureQueryDto,
  MarketMicrostructureSnapshotDto,
  MicrostructureDataSourceDto,
  OrderbookLiquidityEstimateDto,
  OrderbookSnapshotDto,
  OrderbookUnitDto,
  TradeTickDto,
  UpbitKrwMarketEntryDto,
} from './api/microstructure';
export { McpToolError, parseMcpResponseBody, unwrapMcpToolResult };

/** The desktop-only owner route that takes one fresh venue account read for a session. */
export const ACCOUNT_READ_ROUTE = '/desktop/ui/account-read-refresh';

export class McpDesktopClient {
  private readonly baseUrl: string;
  private readonly token: string;
  private readonly fetchFn: typeof fetch;
  private sessionId: string | null = null;
  private initialized = false;
  private initPromise: Promise<string> | null = null;
  private nextRpcId = 1;

  constructor(options: { baseUrl: string; token: string; fetchFn?: typeof fetch }) {
    this.baseUrl = normalizeBaseUrl(options.baseUrl);
    this.token = options.token;
    this.fetchFn = options.fetchFn ?? ((input, init) => fetch(input, init));
  }

  getBaseUrl(): string {
    return this.baseUrl;
  }

  getToken(): string {
    return this.token;
  }

  getSessionId(): string | null {
    return this.sessionId;
  }

  resetSession(): void {
    this.sessionId = null;
    this.initialized = false;
    this.initPromise = null;
  }

  private authHeaders(extra?: Record<string, string>): Record<string, string> {
    const headers: Record<string, string> = {
      Accept: 'application/json, text/event-stream',
      'Content-Type': 'application/json',
      ...extra,
    };
    if (this.token) {
      headers.Authorization = `Bearer ${this.token}`;
    }
    return headers;
  }

  private async ensureSession(signal?: AbortSignal): Promise<string> {
    if (this.initialized) {
      return this.sessionId ?? '';
    }
    if (this.initPromise) {
      return this.initPromise;
    }

    const runInit = async (): Promise<string> => {
      const id = this.nextRpcId++;
      const response = await this.fetchFn(`${this.baseUrl}/desktop/mcp`, {
        method: 'POST',
        headers: this.authHeaders(),
        signal,
        body: JSON.stringify({
          jsonrpc: '2.0',
          id,
          method: 'initialize',
          params: {
            protocolVersion: '2025-03-26',
            capabilities: {},
            clientInfo: { name: 'sky-backcraft-desktop-ui', version: '2.0.0' },
          },
        }),
      });

      if (!response.ok) {
        const errText = await response.text().catch(() => '');
        throw new McpToolError(
          `MCP initialize failed (${response.status}): ${errText || response.statusText}`,
          { code: 'HTTP_INIT_ERROR', httpStatus: response.status },
        );
      }

      const sid = response.headers.get('mcp-session-id') ?? response.headers.get('Mcp-Session-Id') ?? '';
      const rawText = await response.text();
      if (rawText.trim()) {
        const parsed = parseMcpResponseBody(response.headers.get('content-type') ?? '', rawText);
        if (parsed.error) {
          throw new McpToolError(parsed.error.message ?? 'MCP initialize RPC error', {
            code: String(parsed.error.code ?? 'INIT_RPC_ERROR'),
          });
        }
      }

      this.sessionId = sid;
      this.initialized = true;

      // Send notifications/initialized (best-effort 202)
      const notifyHeaders = this.authHeaders(sid ? { 'mcp-session-id': sid } : undefined);
      await this.fetchFn(`${this.baseUrl}/desktop/mcp`, {
        method: 'POST',
        headers: notifyHeaders,
        signal,
        body: JSON.stringify({
          jsonrpc: '2.0',
          method: 'notifications/initialized',
          params: {},
        }),
      }).catch(() => undefined);

      return sid;
    };

    this.initPromise = runInit().finally(() => {
      this.initPromise = null;
    });
    return this.initPromise;
  }

  /**
   * Executes a single MCP tool call reusing the cached `mcp-session-id` header
   * so each call completes in 1 HTTP POST after initial handshake.
   */
  async callTool<T = unknown>(
    name: string,
    args: Record<string, unknown> = {},
    options?: { signal?: AbortSignal; retryOnSessionReset?: boolean },
  ): Promise<T> {
    const allowRetry = options?.retryOnSessionReset ?? true;
    const sid = await this.ensureSession(options?.signal);
    const id = this.nextRpcId++;
    const response = await this.fetchFn(`${this.baseUrl}/desktop/mcp`, {
      method: 'POST',
      headers: this.authHeaders(sid ? { 'mcp-session-id': sid } : undefined),
      signal: options?.signal,
      body: JSON.stringify({
        jsonrpc: '2.0',
        id,
        method: 'tools/call',
        params: {
          name,
          arguments: args,
        },
      }),
    });

    if ((response.status === 404 || response.status === 400) && allowRetry && this.sessionId) {
      this.resetSession();
      return this.callTool<T>(name, args, { signal: options?.signal, retryOnSessionReset: false });
    }

    const rawText = await response.text();
    if (!response.ok) {
      throw new McpToolError(
        `MCP tool "${name}" failed (${response.status}): ${rawText || response.statusText}`,
        { code: 'HTTP_ERROR', httpStatus: response.status },
      );
    }

    const rpc = parseMcpResponseBody(response.headers.get('content-type') ?? '', rawText);
    return unwrapMcpToolResult<T>(rpc);
  }

  /* ==================== Desktop Fast Batch HTTP Routes ==================== */

  private async desktopHttp<T>(
    path: string,
    init: { method: 'GET' | 'POST'; body?: unknown; signal?: AbortSignal },
  ): Promise<T> {
    const headers: Record<string, string> = {
      Accept: 'application/json',
    };
    if (this.token) {
      headers.Authorization = `Bearer ${this.token}`;
    }
    if (init.body !== undefined) {
      headers['Content-Type'] = 'application/json';
    }
    const response = await this.fetchFn(`${this.baseUrl}${path}`, {
      method: init.method,
      headers,
      signal: init.signal,
      body: init.body !== undefined ? JSON.stringify(init.body) : undefined,
    });
    const text = await response.text();
    if (!response.ok) {
      // The operator commands name their refusal in the JSON body (`error.reason_code`).
      let payload: unknown;
      try {
        payload = text.trim() ? JSON.parse(text) : undefined;
      } catch {
        payload = undefined;
      }
      throw new McpToolError(`Desktop API ${path} failed (${response.status}): ${text || response.statusText}`, {
        code: 'DESKTOP_HTTP_ERROR',
        httpStatus: response.status,
        payload,
      });
    }
    return (text.trim() ? JSON.parse(text) : undefined) as T;
  }

  fetchRunChartBundle(
    params: {
      run_id: string;
      model_id?: string | null;
      preferred_policy_id?: string | null;
      max_points?: number;
    },
    signal?: AbortSignal,
  ): Promise<RunChartBundle> {
    return this.desktopHttp<RunChartBundle>('/desktop/ui/run-chart-bundle', {
      method: 'POST',
      body: params,
      signal,
    });
  }

  fetchSessionChart(body: SessionChartRequest, signal?: AbortSignal): Promise<SessionChartResponse> {
    return this.desktopHttp<SessionChartResponse>('/desktop/ui/session-chart', { method: 'POST', body, signal });
  }

  fetchPnlWaveform(body: PnlWaveformRequest, signal?: AbortSignal): Promise<PnlWaveformResponse> {
    return this.desktopHttp<PnlWaveformResponse>('/desktop/ui/pnl-waveform', { method: 'POST', body, signal });
  }

  exportRunLedgerCsv(
    params: {
      run_id: string;
      model_id: string;
      section: 'fills' | 'orders' | 'episodes' | 'signals';
    },
    signal?: AbortSignal,
  ): Promise<RunLedgerCsvResponse> {
    return this.desktopHttp<RunLedgerCsvResponse>('/desktop/ui/run-ledger-csv', {
      method: 'POST',
      body: params,
      signal,
    });
  }

  fetchPolicyDetail(
    /** `revision_id` names an exact revision of `policy_id` and wins over `run_id`. */
    params: { policy_id: string; run_id?: string | null; revision_id?: string | null },
    signal?: AbortSignal,
  ): Promise<PolicyRevision> {
    return this.desktopHttp<PolicyRevision>('/desktop/ui/policy-detail', {
      method: 'POST',
      body: params,
      signal,
    });
  }

  fetchPaperOverview(signal?: AbortSignal): Promise<PaperOverviewResponse> {
    return this.desktopHttp<PaperOverviewResponse>('/desktop/ui/paper-overview', {
      method: 'GET',
      signal,
    });
  }

  stopAllPaperSessions(signal?: AbortSignal): Promise<{ stopped_count: number }> {
    return this.desktopHttp<{ stopped_count: number }>('/desktop/ui/paper-stop-all', {
      method: 'POST',
      body: {},
      signal,
    });
  }

  portfolioOverview(signal?: AbortSignal): Promise<PortfolioOverview> {
    return this.desktopHttp<PortfolioOverview>('/desktop/ui/portfolio-overview', {
      method: 'GET',
      signal,
    });
  }

  fetchLiveOpsBundle(
    params: {
      selected_session_id?: string | null;
      kst_date?: string | null;
      selected_intent_id?: string | null;
    } = {},
    signal?: AbortSignal,
  ): Promise<LiveOpsBundleResponse> {
    return this.desktopHttp<LiveOpsBundleResponse>('/desktop/ui/live-ops-bundle', {
      method: 'POST',
      body: params,
      signal,
    });
  }

  fetchMarketMicrostructure(
    params: MarketMicrostructureQueryDto = {},
    signal?: AbortSignal,
  ): Promise<MarketMicrostructureSnapshotDto> {
    return this.desktopHttp<MarketMicrostructureSnapshotDto>('/desktop/ui/market-microstructure', {
      method: 'POST',
      body: params,
      signal,
    });
  }

  fetchMarketCatalog(
    query: MarketCatalogQueryDto = {},
    signal?: AbortSignal,
  ): Promise<MarketCatalogSnapshotDto> {
    return this.desktopHttp<MarketCatalogSnapshotDto>('/desktop/ui/market-catalog', {
      method: 'POST',
      body: query,
      signal,
    });
  }

  fetchOAuthGrants(signal?: AbortSignal): Promise<OAuthGrantsResponse> {
    return this.desktopHttp<OAuthGrantsResponse>('/desktop/ui/oauth-grants', {
      method: 'GET',
      signal,
    });
  }

  revokeOAuthGrants(
    clientId?: string,
    purgeClients = true,
    signal?: AbortSignal,
  ): Promise<{
    client_id?: string | null;
    revoked_access_tokens?: number;
    revoked_refresh_tokens?: number;
    revoked_persisted_refresh_grants?: number;
    removed_clients?: number;
  }> {
    return this.desktopHttp('/desktop/ui/oauth-revoke', {
      method: 'POST',
      body: clientId
        ? { client_id: clientId, purge_clients: purgeClients }
        : { purge_clients: purgeClients },
      signal,
    });
  }

  fetchDatasetsCatalog(signal?: AbortSignal): Promise<DatasetCatalogPage> {
    return this.desktopHttp<DatasetCatalogPage>('/desktop/ui/datasets-catalog', {
      method: 'GET',
      signal,
    });
  }

  fetchPoliciesOverview(signal?: AbortSignal): Promise<PolicyOverviewPage> {
    return this.desktopHttp<PolicyOverviewPage>('/desktop/ui/policies-overview', {
      method: 'GET',
      signal,
    });
  }

  /** Desktop-only operator command: clears a latched emergency stop (trading control stays PAUSED, sending OFF). */
  clearEmergencyStop(
    body: { request_id: string; expected_sequence: number; reason: string },
    signal?: AbortSignal,
  ): Promise<EmergencyStopClearResponse> {
    return this.desktopHttp<EmergencyStopClearResponse>('/desktop/ui/emergency-stop-clear', {
      method: 'POST',
      body,
      signal,
    });
  }

  /** Desktop-only owner route: takes ONE fresh venue account read for a session. Orders nothing. */
  readAccount(body: { session_id: string }, signal?: AbortSignal): Promise<AutomationAccountReadRefresh> {
    return this.desktopHttp<AutomationAccountReadRefresh>(ACCOUNT_READ_ROUTE, { method: 'POST', body, signal });
  }

  /** Desktop-only operator command: releases a STOPPED LIVE session's position claim; nothing is sold. */
  releasePosition(
    body: { request_id: string; session_id: string; expected_quantity: string; reason: string },
    signal?: AbortSignal,
  ): Promise<AutomationPositionRelease> {
    return this.desktopHttp<AutomationPositionRelease>('/desktop/ui/position-release', {
      method: 'POST',
      body,
      signal,
    });
  }

  deleteResource(
    kind: 'policy' | 'run' | 'dataset' | 'schedule' | 'paper_session',
    id: string,
    signal?: AbortSignal,
  ): Promise<DirectResourceDeleteOutcome> {
    return this.desktopHttp<DirectResourceDeleteOutcome>('/desktop/ui/resource-delete', {
      method: 'POST',
      body: { kind, id },
      signal,
    });
  }

  pruneStorage(
    params: {
      target?:
        | 'all'
        | 'datasets'
        | 'jobs'
        | 'runs'
        | 'policies'
        | 'strategies_and_runs'
        | 'paper_stopped'
        | 'schedules_inactive';
      keep_recent?: number;
      compact?: boolean;
    } = {},
    signal?: AbortSignal,
  ): Promise<StoragePruneOutcome> {
    return this.desktopHttp<StoragePruneOutcome>('/desktop/ui/storage-prune', {
      method: 'POST',
      body: {
        target: params.target ?? 'all',
        keep_recent: params.keep_recent ?? 5,
        compact: params.compact ?? true,
      },
      signal,
    });
  }

  /* ==================== Typed MCP Tool Wrappers ==================== */

  realtimeStatus(signal?: AbortSignal) {
    return this.callTool<RealtimeStatus>('realtime_status', {}, { signal });
  }

  realtimePrivateRestart(signal?: AbortSignal) {
    // Non-idempotent: a failed response must not replay the restart.
    return this.callTool<{ accepted: boolean }>('realtime_private_restart', {}, { signal, retryOnSessionReset: false });
  }

  collectionSchedule(args: Record<string, unknown>, signal?: AbortSignal) {
    return this.callTool<
      | { items: CollectionScheduleRecord[]; total_count: number; returned_count: number }
      | CollectionScheduleRecord
      | CollectionFreshness
      | Record<string, unknown>
    >('collection_schedule', args, { signal });
  }

  policyQueryList(limit = 100, after_policy_id: string | null = null, signal?: AbortSignal) {
    return this.callTool<{ items: PolicyHeader[]; total_count: number; returned_count: number }>(
      'policy_query',
      { action: 'list', after_policy_id, limit },
      { signal },
    );
  }

  policyQueryGet(reference: PolicyRevisionRef, signal?: AbortSignal) {
    return this.callTool<PolicyRevision>('policy_query', { action: 'get', reference }, { signal });
  }

  historyQueryRuns(limit = 50, signal?: AbortSignal) {
    return this.callTool<{ items: RunHistoryEntry[]; total_count: number }>(
      'history_query',
      { action: 'runs', cursor: null, limit },
      { signal },
    );
  }

  historyQueryJobs(limit = 30, signal?: AbortSignal) {
    return this.callTool<{ items: Array<Record<string, unknown>>; total_count: number }>(
      'history_query',
      { action: 'jobs', cursor: null, limit },
      { signal },
    );
  }

  resultQuerySummary(run_id: string, signal?: AbortSignal) {
    return this.callTool<RunResultSummary>('result_query', { action: 'summary', run_id }, { signal });
  }

  resultQueryLedger(
    params: {
      run_id: string;
      model_id?: string | null;
      section: 'signals' | 'orders' | 'order_events' | 'fills' | 'episodes' | 'equity';
      limit: number;
      cursor?: { model_id: string; offset: number } | null;
    },
    signal?: AbortSignal,
  ) {
    return this.callTool<RunLedgerResult>(
      'result_query',
      {
        action: 'ledger',
        query: {
          run_id: params.run_id,
          model_id: params.model_id ?? null,
          section: params.section,
          limit: params.limit,
          cursor: params.cursor ?? null,
          range: null,
        },
      },
      { signal },
    );
  }

  paperSessionQuery(args: Record<string, unknown>, signal?: AbortSignal) {
    return this.callTool<
      | { items: PaperSessionView[]; total_count: number; capital_mode?: string }
      | { session: PaperSessionView }
      | Record<string, unknown>
    >('paper_session_query', args, { signal });
  }

  paperSessionWrite(args: Record<string, unknown>) {
    return this.callTool<Record<string, unknown>>('paper_session_write', args, { retryOnSessionReset: false });
  }

  automationSessionList(offset = 0, limit = 50, signal?: AbortSignal) {
    return this.callTool<{ items: AutomationSessionView[]; returned_count: number; total_count: number }>(
      'automation_session_query',
      { action: 'list', offset, limit },
      { signal },
    );
  }

  automationSessionBaseline(session_id: string, day_utc?: string, signal?: AbortSignal) {
    return this.callTool<AutomationAccountDayBaselineStatus>(
      'automation_session_query',
      { action: 'baseline', session_id, day_utc: day_utc ?? null },
      { signal },
    );
  }

  automationSessionPerformance(session_id: string, signal?: AbortSignal) {
    return this.callTool<AutomationPerformanceReport>(
      'automation_session_query',
      { action: 'performance', session_id },
      { signal },
    );
  }

  automationSessionRequestReadback(request_id: string, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>(
      'automation_session_query',
      {
        action: 'request',
        request_id,
      },
      { signal },
    );
  }

  automationSessionWrite(
    args:
      | {
          action: 'start';
          request_id: string;
          policy_ref: PolicyRevisionRef;
          market: string;
          decision_interval: CandleInterval;
          mode: AutomationSessionMode;
          risk: Record<string, unknown>;
        }
      | { action: 'pause' | 'resume' | 'stop'; request_id: string; session_id: string; expected_sequence: number }
      | {
          action: 'cancel_order';
          request_id: string;
          session_id: string;
          expected_sequence: number;
          client_identifier: string;
        }
      | {
          action: 'record_baseline';
          request_id: string;
          session_id: string;
          expected_sequence: number;
          baseline: Record<string, unknown>;
        }
      | {
          action: 'acknowledge_account_flow';
          request_id: string;
          session_id: string;
          expected_sequence: number;
          expected_delta_krw: string;
          confirmation: 'ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW';
          /** The preview's `asset_deltas`, strings unchanged. */
          expected_asset_deltas?: Array<{ currency: string; delta: string }>;
        },
  ) {
    return this.callTool<Record<string, unknown>>('automation_session_write', args);
  }

  liveOrderControl(args: {
    action: 'status' | 'enable' | 'disable' | 'request';
    request_id?: string;
    expected_sequence?: number;
    expected_epoch?: string;
    confirmation?: string;
  }, signal?: AbortSignal) {
    return this.callTool<LiveOrderControlResponse>('live_order_control', args, { signal });
  }

  tradingControl(args: {
    action: 'status' | 'start' | 'resume' | 'pause' | 'emergency_stop';
    request_id?: string | null;
    expected_sequence?: number | null;
    approval_token?: string | null;
  }, signal?: AbortSignal) {
    return this.callTool<TradingControlStatus>('trading_control', args, { signal });
  }

  async storageMaintenanceUsage(signal?: AbortSignal): Promise<StorageUsage | null> {
    const raw = await this.callTool<
      StorageUsage | { result: 'usage'; usage: StorageUsage } | Record<string, unknown>
    >('storage_maintenance', { action: 'usage' }, { signal });
    if (raw && typeof raw === 'object' && 'usage' in raw && raw.usage && typeof raw.usage === 'object') {
      return raw.usage as StorageUsage;
    }
    if (raw && typeof raw === 'object' && 'sqlite' in raw) {
      return raw as StorageUsage;
    }
    return null;
  }

  async storageMaintenanceGrowth(
    earlier: StorageGrowthSample | null = null,
    signal?: AbortSignal,
  ): Promise<StorageGrowthResult> {
    const raw = await this.callTool<
      StorageGrowthResult | { result: 'growth'; observation: StorageGrowthResult }
    >('storage_maintenance', { action: 'growth', earlier }, { signal });
    if (raw && typeof raw === 'object' && 'observation' in raw && raw.observation) {
      return raw.observation;
    }
    return raw as StorageGrowthResult;
  }

  storageMaintenanceAction(args: Record<string, unknown>) {
    return this.callTool<Record<string, unknown>>('storage_maintenance', args);
  }

  upbitAccountBalances(signal?: AbortSignal) {
    return this.callTool<UpbitAccountBalancesResponse>('upbit_account_balances', {}, { signal });
  }

  upbitOrdersOpen(params: { market?: string; page?: number; limit?: number } = {}, signal?: AbortSignal) {
    return this.callTool<UpbitOrdersPage>('upbit_orders_open', params, { signal });
  }

  upbitOrdersClosed(params: { market?: string; page?: number; limit?: number } = {}, signal?: AbortSignal) {
    return this.callTool<UpbitOrdersPage>('upbit_orders_closed', params, { signal });
  }

  upbitOrderReconcile(params: { uuid?: string; identifier?: string }, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>('upbit_order_reconcile', params, { signal });
  }
}
