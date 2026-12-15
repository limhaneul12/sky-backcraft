import type {
  AutomationAccountDayBaselineStatus,
  AutomationLedgerPage,
  AutomationOperationalDashboard,
  AutomationSessionMode,
  AutomationSessionView,
  BacktestPreflightResponse,
  CandleInterval,
  CollectionFreshness,
  CollectionScheduleRecord,
  DatasetCatalogPage,
  DatasetListResult,
  DatasetPageResult,
  DecisionAnalysisDecisionDetail,
  DecisionAnalysisDecisionRow,
  DecisionAnalysisOverviewResponse,
  AutomationPositionRelease,
  DeletePreview,
  EmergencyStopClearResponse,
  DeleteResource,
  DirectResourceDeleteOutcome,
  LiveOpsBundleResponse,
  LiveOrderControlResponse,
  ModelCostSummary,
  OAuthGrantsResponse,
  PaperOverviewResponse,
  PaperSessionView,
  PaperShadowReport,
  PolicyDefinition,
  PolicyHeader,
  PolicyOverviewPage,
  PolicyRevision,
  PolicyRevisionRef,
  PolicyRevisionSummary,
  PortfolioContributions,
  PortfolioResultSummary,
  ProbeReport,
  RealtimeStatus,
  RunChartBundle,
  RunHistoryEntry,
  RunLedgerCsvResponse,
  RunResultSummary,
  StorageGrowthResult,
  StorageGrowthSample,
  StoragePruneOutcome,
  StorageUsage,
  TradingControlStatus,
  UpbitAccountBalancesResponse,
  UpbitOrdersPage,
} from './contracts';
import { normalizeBaseUrl } from './tauri';

export interface MarketMicrostructureQueryDto {
  market?: string;
  source?: 'realtime_or_rest' | 'realtime_only' | 'rest_only';
  orderbook_levels?: number;
  trade_limit?: number;
  estimate_side?: 'ASK' | 'BID';
  estimate_notional_krw?: string;
  estimate_volume?: string;
}

export type MicrostructureDataSourceDto = 'REALTIME_WEBSOCKET' | 'REST_SNAPSHOT';

export interface OrderbookUnitDto {
  ask_price: string;
  bid_price: string;
  ask_size: string;
  bid_size: string;
}

export interface OrderbookSnapshotDto {
  market: string;
  provider_at_utc: string;
  observed_at_utc: string;
  total_ask_size: string;
  total_bid_size: string;
  best_ask_price: string;
  best_bid_price: string;
  mid_price_krw: string;
  spread_krw: string;
  spread_bps: string;
  imbalance_ratio?: string | null;
  units: OrderbookUnitDto[];
  origin: string;
}

export interface TradeTickDto {
  market: string;
  sequential_id: number;
  trade_at_utc: string;
  observed_at_utc: string;
  trade_price: string;
  trade_volume: string;
  notional_krw: string;
  ask_bid: 'ASK' | 'BID';
  change: 'RISE' | 'EVEN' | 'FALL';
  change_price: string;
  prev_closing_price: string;
  best_ask_price?: string | null;
  best_bid_price?: string | null;
  origin: string;
}

export interface TradeTapeSummaryDto {
  tick_count: number;
  buy_tick_count: number;
  sell_tick_count: number;
  buy_volume: string;
  sell_volume: string;
  buy_notional_krw: string;
  sell_notional_krw: string;
  net_buy_volume: string;
  trade_intensity_pct?: string | null;
  buy_volume_ratio?: string | null;
  window_start_utc?: string | null;
  window_end_utc?: string | null;
}

export interface OrderbookLiquidityEstimateDto {
  side: 'ASK' | 'BID';
  fully_fillable: boolean;
  levels_consumed: number;
  requested_quote_krw?: string | null;
  requested_base_volume?: string | null;
  filled_quote_krw: string;
  filled_base_volume: string;
  unfilled_quote_krw: string;
  unfilled_base_volume: string;
  reference_top_price_krw: string;
  estimated_vwap_krw?: string | null;
  worst_price_krw?: string | null;
  estimated_slippage_vs_top_bps?: string | null;
  estimated_effective_cost_vs_mid_bps?: string | null;
}

export interface MarketMicrostructureSnapshotDto {
  market: string;
  evaluated_at_utc: string;
  orderbook_source?: MicrostructureDataSourceDto | null;
  trades_source?: MicrostructureDataSourceDto | null;
  orderbook?: OrderbookSnapshotDto | null;
  recent_trades: TradeTickDto[];
  trade_summary: TradeTapeSummaryDto;
  liquidity_estimate?: OrderbookLiquidityEstimateDto | null;
}

export interface MarketCautionFlagsDto {
  price_fluctuations: boolean;
  trading_volume_soaring: boolean;
  deposit_amount_soaring: boolean;
  global_price_differences: boolean;
  concentration_of_small_accounts: boolean;
}

export interface UpbitKrwMarketEntryDto {
  market: string;
  korean_name: string;
  english_name: string;
  investment_warning: boolean;
  caution: MarketCautionFlagsDto;
  tick_size_krw?: string | null;
  supported_levels?: string[];
}

export interface MarketCatalogQueryDto {
  search?: string;
  markets?: string[];
  exclude_investment_warnings?: boolean;
  include_instruments?: boolean;
  limit?: number;
}

export interface MarketCatalogSnapshotDto {
  observed_at_utc: string;
  total_krw_markets: number;
  warning_market_count: number;
  items: UpbitKrwMarketEntryDto[];
  origin: string;
}

export class McpToolError extends Error {
  readonly code: string;
  readonly httpStatus?: number;
  readonly payload?: unknown;

  constructor(message: string, options?: { code?: string; httpStatus?: number; payload?: unknown }) {
    super(message);
    this.name = 'McpToolError';
    this.code = options?.code ?? 'MCP_ERROR';
    this.httpStatus = options?.httpStatus;
    this.payload = options?.payload;
  }
}

interface JsonRpcResponse {
  jsonrpc?: string;
  id?: number | string | null;
  result?: {
    content?: Array<{ type?: string; text?: string }>;
    structuredContent?: unknown;
    isError?: boolean;
  };
  error?: {
    code?: number;
    message?: string;
    data?: unknown;
  };
}

/**
 * Parses an MCP Streamable HTTP response body that may be either direct JSON
 * or an SSE frame stream (`event: message\ndata: {...}`).
 */
export function parseMcpResponseBody(contentType: string, rawBody: string): JsonRpcResponse {
  const trimmed = rawBody.trim();
  if (!trimmed) {
    return {};
  }
  if (contentType.toLowerCase().includes('text/event-stream') || trimmed.startsWith('event:') || trimmed.startsWith('data:')) {
    const dataLines: string[] = [];
    const blocks = trimmed.split(/\r?\n\r?\n/);
    for (let i = blocks.length - 1; i >= 0; i--) {
      const block = blocks[i];
      if (!block) continue;
      const lines = block.split(/\r?\n/);
      const blockData: string[] = [];
      for (const line of lines) {
        if (line.startsWith('data:')) {
          blockData.push(line.slice(5).trimStart());
        }
      }
      if (blockData.length > 0) {
        dataLines.push(blockData.join('\n'));
        break;
      }
    }
    const candidate = dataLines[0];
    if (!candidate) {
      throw new McpToolError('Empty SSE JSON-RPC frame from MCP endpoint', { code: 'EMPTY_SSE_FRAME' });
    }
    return JSON.parse(candidate) as JsonRpcResponse;
  }
  return JSON.parse(trimmed) as JsonRpcResponse;
}

/**
 * Extracts typed payload from an MCP CallToolResult.
 */
export function unwrapMcpToolResult<T>(rpc: JsonRpcResponse): T {
  if (rpc.error) {
    throw new McpToolError(rpc.error.message ?? 'MCP JSON-RPC error', {
      code: String(rpc.error.code ?? 'RPC_ERROR'),
      payload: rpc.error.data,
    });
  }
  const result = rpc.result;
  if (!result) {
    return undefined as T;
  }

  let parsedPayload: unknown = result.structuredContent;
  if (parsedPayload === undefined && Array.isArray(result.content)) {
    const textPart = result.content.find((part) => part.type === 'text' && typeof part.text === 'string');
    if (textPart && typeof textPart.text === 'string') {
      const rawText = textPart.text.trim();
      try {
        parsedPayload = JSON.parse(rawText);
      } catch {
        parsedPayload = rawText;
      }
    }
  }

  if (result.isError) {
    const errObj =
      parsedPayload && typeof parsedPayload === 'object'
        ? (parsedPayload as Record<string, unknown>)
        : null;
    const nestedError =
      errObj && errObj.error && typeof errObj.error === 'object'
        ? (errObj.error as Record<string, unknown>)
        : null;
    const message =
      (typeof nestedError?.message === 'string' && nestedError.message) ||
      (typeof errObj?.message === 'string' && errObj.message) ||
      (typeof errObj?.reason === 'string' && errObj.reason) ||
      (typeof parsedPayload === 'string' && parsedPayload) ||
      'MCP tool reported an error';
    const code =
      (typeof nestedError?.code === 'string' && nestedError.code) ||
      (typeof errObj?.code === 'string' && errObj.code) ||
      'TOOL_ERROR';
    throw new McpToolError(message, { code, payload: parsedPayload });
  }

  return parsedPayload as T;
}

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
    params: { policy_id: string; run_id?: string | null },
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

  labStatus(signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>('lab_status', {}, { signal });
  }

  realtimeStatus(signal?: AbortSignal) {
    return this.callTool<RealtimeStatus>('realtime_status', {}, { signal });
  }

  realtimePrivateRestart(signal?: AbortSignal) {
    // Non-idempotent: a failed response must not replay the restart.
    return this.callTool<{ accepted: boolean }>('realtime_private_restart', {}, { signal, retryOnSessionReset: false });
  }

  probeUpbit(params: { market: string; interval: CandleInterval; count: number; save_raw: boolean }) {
    return this.callTool<ProbeReport>('probe_upbit', params);
  }

  collectData(params: {
    request_id: string;
    markets: string[];
    range: { start: string; end: string };
    data_resolution: CandleInterval;
    warmup_bars: number;
    completed_only: true;
  }) {
    return this.callTool<Record<string, unknown>>('collect_data', params);
  }

  datasetQueryList(limit = 100, signal?: AbortSignal) {
    return this.callTool<DatasetListResult>('dataset_query', { action: 'list', limit }, { signal });
  }

  datasetQueryGet(dataset_id: string, offset = 0, limit = 100, signal?: AbortSignal) {
    return this.callTool<DatasetPageResult>(
      'dataset_query',
      { action: 'get', dataset_id, offset, limit },
      { signal },
    );
  }

  collectionSchedule(args: Record<string, unknown>, signal?: AbortSignal) {
    return this.callTool<
      | { items: CollectionScheduleRecord[]; total_count: number; returned_count: number }
      | CollectionScheduleRecord
      | CollectionFreshness
      | Record<string, unknown>
    >('collection_schedule', args, { signal });
  }

  evidenceRegister(args: Record<string, unknown>) {
    return this.callTool<{ snapshot_id: string; digest: string; version_count: number }>(
      'evidence_register',
      args,
    );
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

  policyQueryHistory(policy_id: string, limit = 50, signal?: AbortSignal) {
    return this.callTool<{ items: PolicyRevisionSummary[]; total_count: number }>(
      'policy_query',
      { action: 'history', policy_id, before_revision_number: null, limit },
      { signal },
    );
  }

  policyWriteCreate(request_id: string, definition: PolicyDefinition) {
    return this.callTool<PolicyRevision>('policy_write', {
      action: 'create',
      request_id,
      definition,
    });
  }

  policyWriteRevise(
    request_id: string,
    policy_id: string,
    expected_parent_revision_id: string,
    definition: PolicyDefinition,
  ) {
    return this.callTool<PolicyRevision>('policy_write', {
      action: 'revise',
      request_id,
      policy_id,
      expected_parent_revision_id,
      definition,
    });
  }

  policyDeleteWrite(args: {
    request_id: string;
    items: Array<{
      policy_id: string;
      preview?: {
        scope_digest?: string | null;
        expires_at?: string | null;
        confirmation_token?: string | null;
      } | null;
    }>;
    confirmation_text: string;
  }) {
    return this.callTool<Record<string, unknown>>('policy_delete_write', args);
  }

  policyDeleteQuery(request_id: string, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>('policy_delete_query', { request_id }, { signal });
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

  preflightBacktest(spec: Record<string, unknown>, signal?: AbortSignal) {
    return this.callTool<BacktestPreflightResponse>('preflight_backtest', spec, { signal });
  }

  planBacktest(request_id: string, spec: Record<string, unknown>) {
    return this.callTool<Record<string, unknown>>('plan_backtest', { request_id, spec });
  }

  runBacktests(params: Record<string, unknown>) {
    return this.callTool<Record<string, unknown>>('run_backtests', params);
  }

  portfolioBacktest(params: Record<string, unknown>) {
    return this.callTool<Record<string, unknown>>('portfolio_backtest', params);
  }

  researchSuite(params: Record<string, unknown>, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>('research_suite', params, { signal });
  }

  resultQuerySummary(run_id: string, signal?: AbortSignal) {
    return this.callTool<RunResultSummary>('result_query', { action: 'summary', run_id }, { signal });
  }

  resultQueryCosts(run_id: string, model_id: string, signal?: AbortSignal) {
    return this.callTool<ModelCostSummary>('result_query', { action: 'costs', run_id, model_id }, { signal });
  }

  resultQueryEquityChart(run_id: string, model_id: string, max_points = 500, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>(
      'result_query',
      { action: 'equity_chart', run_id, model_id, max_points },
      { signal },
    );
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
    return this.callTool<Record<string, unknown>>(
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

  resultQueryPortfolioSummary(run_id: string, signal?: AbortSignal) {
    return this.callTool<{ status: 'AVAILABLE' | 'UNAVAILABLE'; data?: PortfolioResultSummary; reason?: string }>(
      'result_query',
      { action: 'portfolio_summary', run_id },
      { signal },
    );
  }

  resultQueryPortfolioContributions(run_id: string, signal?: AbortSignal) {
    return this.callTool<{ status: 'AVAILABLE' | 'UNAVAILABLE'; data?: PortfolioContributions; reason?: string }>(
      'result_query',
      { action: 'portfolio_contributions', run_id },
      { signal },
    );
  }

  resultQueryPortfolioAllocations(run_id: string, offset = 0, limit = 100, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>(
      'result_query',
      { action: 'portfolio_allocations', run_id, offset, limit },
      { signal },
    );
  }

  verifyRun(params: { request_id: string; artifact_id: string; replay: boolean }) {
    return this.callTool<Record<string, unknown>>('verify_run', params);
  }

  exportReport(params: { request_id: string; run_id: string; market?: string | null }) {
    return this.callTool<Record<string, unknown>>('export_report', params);
  }

  artifactQuery(params: Record<string, unknown>, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>('artifact_query', params, { signal });
  }

  jobControl(params: { action: 'get' | 'cancel' | 'retry'; job_id: string }) {
    return this.callTool<Record<string, unknown>>('job_control', params);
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

  paperReviewShadow(
    request: {
      session_id: string;
      market: string;
      expected_session_sequence: number;
      expected_baseline_policy_ref: PolicyRevisionRef;
      candidate_policy_ref: PolicyRevisionRef;
      cutoff: string;
    },
    signal?: AbortSignal,
  ) {
    return this.callTool<PaperShadowReport>('paper_review_query', { action: 'shadow', request }, { signal });
  }

  automationSessionList(offset = 0, limit = 50, signal?: AbortSignal) {
    return this.callTool<{ items: AutomationSessionView[]; returned_count: number; total_count: number }>(
      'automation_session_query',
      { action: 'list', offset, limit },
      { signal },
    );
  }

  automationSessionDashboard(session_id: string, kst_date?: string, signal?: AbortSignal) {
    return this.callTool<AutomationOperationalDashboard>(
      'automation_session_query',
      kst_date ? { action: 'dashboard', session_id, kst_date } : { action: 'dashboard', session_id },
      { signal },
    );
  }

  automationSessionLedger(session_id: string, limit = 50, signal?: AbortSignal) {
    return this.callTool<AutomationLedgerPage>(
      'automation_session_query',
      { action: 'ledger', session_id, after_sequence: null, limit },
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

  decisionAnalysisOverview(args: {
    source: { family: 'paper' | 'automation'; session_id: string };
    period: { start: string; end: string };
    market?: string;
  }, signal?: AbortSignal) {
    return this.callTool<DecisionAnalysisOverviewResponse>(
      'decision_analysis_query',
      { action: 'overview', population: args },
      { signal },
    );
  }

  decisionAnalysisList(
    selection: Record<string, unknown>,
    page: { offset: number; limit: number },
    signal?: AbortSignal,
  ) {
    return this.callTool<{
      action: 'decisions';
      page: { items: DecisionAnalysisDecisionRow[]; total_count: number; returned_count: number };
    }>('decision_analysis_query', { action: 'decisions', selection, page }, { signal });
  }

  decisionAnalysisDetail(
    selection: Record<string, unknown>,
    decision_id: Record<string, unknown>,
    signal?: AbortSignal,
  ) {
    return this.callTool<{ action: 'decision'; decision: DecisionAnalysisDecisionDetail }>(
      'decision_analysis_query',
      { action: 'decision', selection, decision_id },
      { signal },
    );
  }

  decisionAnalysisComparePrevious(
    selection: Record<string, unknown>,
    decision_id: Record<string, unknown>,
    signal?: AbortSignal,
  ) {
    return this.callTool<{
      action: 'compare';
      comparison: {
        kind: string;
        changed_fields: string[];
        unavailable_reason?: string | null;
      };
    }>(
      'decision_analysis_query',
      { action: 'compare', selection, decision_id, against: { kind: 'previous' } },
      { signal },
    );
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

  resourceDeletePreview(resource: DeleteResource) {
    return this.callTool<DeletePreview>('resource_delete_preview', { resource });
  }

  resourceHardDelete(preview: DeletePreview, cascade: boolean) {
    return this.callTool<Record<string, unknown>>('resource_hard_delete', { preview, cascade });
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

  upbitOrderChance(market: string, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>('upbit_order_chance', { market }, { signal });
  }

  upbitOrderPreview(params: Record<string, unknown>, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>('upbit_order_preview', params, { signal });
  }

  upbitOrderReconcile(params: { uuid?: string; identifier?: string }, signal?: AbortSignal) {
    return this.callTool<Record<string, unknown>>('upbit_order_reconcile', params, { signal });
  }
}
