import type {
  AutomationAccountCapitalSummaryView,
  AutomationAccountDayBaselineStatus,
  AutomationAccountReadRefresh,
  AutomationAdoptionApprovalInput,
  AutomationAdoptionWriteResponse,
  AutomationCapitalWriteResponse,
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
  McpConnectionsSnapshotDto,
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
  StorageGrowthResult,
  PnlWaveformRequest,
  PnlWaveformResponse,
  SessionChartRequest,
  SessionChartResponse,
  StorageGrowthSample,
  StoragePruneOutcome,
  StorageUsage,
  TradingControlStatus,
} from './contracts';
import { McpToolError, parseMcpResponseBody, unwrapMcpToolResult } from './api/mcpProtocol';
import { McpTransport } from './api/mcpTransport';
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
const ACCOUNT_READ_ROUTE = '/desktop/ui/account-read-refresh';

export class McpDesktopClient {
  private readonly transport: McpTransport;

  constructor(options: { baseUrl: string; token: string; fetchFn?: typeof fetch }) {
    this.transport = new McpTransport(options);
  }

  getBaseUrl(): string {
    return this.transport.baseUrl;
  }

  getToken(): string {
    return this.transport.token;
  }

  /**
   * Executes a single MCP tool call reusing the cached `mcp-session-id` header
   * so each call completes in 1 HTTP POST after initial handshake.
   */
  callTool<T = unknown>(
    name: string,
    args: Record<string, unknown> = {},
    options?: { signal?: AbortSignal; retryOnSessionReset?: boolean },
  ): Promise<T> {
    return this.transport.callTool<T>(name, args, options);
  }

  /* ==================== Desktop Fast Batch HTTP Routes ==================== */

  private desktopHttp<T>(
    path: string,
    init: { method: 'GET' | 'POST'; body?: unknown; signal?: AbortSignal },
  ): Promise<T> {
    return this.transport.desktopHttp<T>(path, init);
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

  fetchMcpConnections(signal?: AbortSignal): Promise<McpConnectionsSnapshotDto> {
    return this.desktopHttp<McpConnectionsSnapshotDto>('/desktop/ui/mcp-connections', {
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

  policyQueryList(limit = 100, cursor: string | null = null, signal?: AbortSignal) {
    return this.callTool<{ items: PolicyHeader[]; total_count: number; returned_count: number }>(
      'policy_query',
      { action: 'list', cursor, limit },
      { signal },
    );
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

  paperSessionWrite(args: { action: 'pause' | 'resume' | 'stop'; request_id: string; session_id: string; expected_sequence: number }) {
    return this.callTool<{ session: PaperSessionView }>('paper_session_write', args);
  }

  automationSessionList(cursor = 0, limit = 50, signal?: AbortSignal) {
    return this.callTool<{ items: AutomationSessionView[]; returned_count: number; total_count: number }>(
      'automation_session_query',
      { action: 'list', cursor, limit },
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

  accountCapitalCap(
    account_identity: string,
    mode: AutomationSessionMode = 'LIVE',
    signal?: AbortSignal,
  ) {
    return this.callTool<AutomationAccountCapitalSummaryView>(
      'automation_session_query',
      {
        action: 'account_capital_cap',
        account_identity,
        mode,
      },
      { signal },
    );
  }

  setAccountCapitalCap(args: {
    request_id: string;
    account_identity: string;
    mode: AutomationSessionMode;
    expected_version: number;
    max_account_capital_krw: string;
    max_account_order_notional_krw: string;
    max_account_daily_notional_krw: string;
    max_account_asset_exposure_krw: string;
    max_account_daily_loss_krw: string;
    account_held_funds_krw: string;
    operator_note?: string | null;
  }) {
    return this.callTool<AutomationCapitalWriteResponse>('automation_capital_write', {
      action: 'set_account_cap',
      ...args,
    });
  }

  registerAdoptionApproval(args: {
    request_id: string;
    approval: AutomationAdoptionApprovalInput;
    require_local_evidence: boolean;
  }) {
    return this.callTool<AutomationAdoptionWriteResponse>('automation_adoption_write', {
      action: 'register_approval',
      ...args,
    });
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
}
