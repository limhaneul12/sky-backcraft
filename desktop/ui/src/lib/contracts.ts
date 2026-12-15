/**
 * Exact TypeScript DTO contracts matching crates/backcraft-contracts/src/*.rs
 * and desktop/src-tauri IPC signatures.
 * All economic values are exact Decimal strings — never coerced to JS float.
 */

export type DecimalString = string;
export type UtcTimestamp = string;
export type ContentHash = string;

export type CandleInterval = 'm1' | 'm5' | 'm15' | 'h1' | 'h4' | 'd1';

export type StrategyKind =
  | 'S1'
  | 'S2'
  | 'S3'
  | 'S4'
  | 'S5'
  | 'BUY_AND_HOLD'
  | 'S1_COVERAGE_CONTROL'
  | 'OTHER';

export type CapitalMode = 'INDEPENDENT_MODELS' | 'SHARED_PORTFOLIO';

export type JobStatus =
  | 'QUEUED'
  | 'RUNNING'
  | 'COMPLETED'
  | 'PARTIAL'
  | 'FAILED'
  | 'CANCELLED'
  | 'INTERRUPTED'
  | 'BLOCKED';

export type ModelStatus =
  | 'COMPLETED'
  | 'BLOCKED_EVIDENCE'
  | 'BLOCKED_DATA'
  | 'FAILED'
  | 'SKIPPED';

export type ValidationStatus = 'PASS' | 'FAIL' | 'NOT_RUN' | 'NOT_APPLICABLE';

export interface PolicyRevisionRef {
  policy_id: string;
  revision_id: string;
  definition_digest: ContentHash;
}

/* ==================== Tauri Host Contracts ==================== */

export interface RuntimeStatusDto {
  state: string;
  publicUrl?: string | null;
  desktopPort?: number | null;
  /** Absolute `--data-root` the host passes to the backend for the current auth mode (derived, not persisted). */
  dataRoot?: string | null;
  /** Chosen parent directory. Null means the default, omission means this host lacks the picker. */
  dataRootBase?: string | null;
  pid?: number | null;
  tunnelRunning: boolean;
  externalTunnelDetected?: boolean;
  upbitCredentialsConfigured?: boolean;
  /** Local Keychain metadata only. Exchange read mode is reported separately by trading_control. */
  upbitCredentialState?: 'missing' | 'stored' | 'unavailable';
  oauthOwnerCodeAvailable: boolean;
  lastError?: string | null;
}

export interface DesktopBootstrapDto {
  desktopBaseUrl: string;
  desktopToken: string;
  publicPort: number;
  domain: string;
  authMode: string;
  tradingMcpEnabled: boolean;
  balancePrivacyMasked: boolean;
  runtime: RuntimeStatusDto;
}

export interface AppConfigDto {
  domain: string;
  publicPort: number;
  authMode: string;
  tradingMcpEnabled: boolean;
  balancePrivacyMasked: boolean;
}

export interface RuntimeLogsDto {
  content: string;
  logPath: string;
}

/* ==================== Realtime & WebSocket Health ==================== */

export type RealtimeConnectionState =
  | 'UNAVAILABLE'
  | 'IDLE'
  | 'CONNECTING'
  | 'RECOVERING'
  | 'READY'
  | 'STALE'
  | 'STOPPED'
  | 'ERROR';

export interface RealtimeReconnectSample {
  disconnected_at_utc: UtcTimestamp;
  reconnected_at_utc: UtcTimestamp;
  duration_ms: number;
  reason: string;
}

export interface RealtimeThroughputSample {
  at_utc: UtcTimestamp;
  events_per_min: number;
  disconnected: boolean;
}

export interface ProviderAbsenceSummary {
  proof_id: ContentHash;
  start_utc: UtcTimestamp;
  end_utc: UtcTimestamp;
}

export interface ProviderRecoveryProgressSummary {
  next_page_to_utc: UtcTimestamp | null;
  pages_scanned: number;
  rows_scanned: number;
  page_limit: number;
  row_limit: number;
  pending_absence_confirmation: boolean;
}

export interface RealtimeSubscriptionReadiness {
  market: string;
  interval: CandleInterval;
  ready: boolean;
  blockers?: string[];
  pending_rest_confirmation?: boolean;
  revision_snapshot_count?: number;
  last_revision_open_time_utc?: UtcTimestamp | null;
  last_revision_detected_at_utc?: UtcTimestamp | null;
  last_received_at_utc?: UtcTimestamp | null;
  provider_at_utc?: UtcTimestamp | null;
  latest_websocket_open_time_utc?: UtcTimestamp | null;
  latest_rest_close_time_utc?: UtcTimestamp | null;
  last_rest_fetched_at_utc?: UtcTimestamp | null;
  confirmed_provider_absence_spans?: ProviderAbsenceSummary[];
  provider_recovery_progress?: ProviderRecoveryProgressSummary | null;
}

export interface RealtimeFeedStatus {
  state: RealtimeConnectionState;
  /** Current sanitized failure category. Never display unknown codes or infer a cause from history. */
  failure_code?: string | null;
  connection_count: number;
  subscription_count: number;
  last_received_at_utc: UtcTimestamp | null;
  last_reconciled_at_utc: UtcTimestamp | null;
  reconnect_count: number;
  dropped_messages: number;
  ready_for_decisions: boolean;
  readiness_blockers?: string[];
  subscription_readiness?: RealtimeSubscriptionReadiness[];
  // Phase 4 additive telemetry fields from rt-core
  received_event_count?: number;
  events_last_60s?: number;
  disconnect_count?: number;
  last_disconnected_at_utc?: UtcTimestamp | null;
  last_reconnect_duration_ms?: number | null;
  total_downtime_ms?: number;
  recent_reconnects?: RealtimeReconnectSample[];
  throughput_history?: RealtimeThroughputSample[];
}

export interface RealtimeStatus {
  observed_at_utc: UtcTimestamp;
  market: RealtimeFeedStatus;
  private: RealtimeFeedStatus;
}

/* ==================== Control Gates (Live Send & 긴급 정지) ==================== */

export type ExchangeReadMode = 'LIVE_READ' | 'MOCK';

export type TradingControlState =
  | 'DISABLED_BY_CONFIG'
  | 'STANDBY'
  | 'RUNNING'
  | 'PAUSED'
  | 'EMERGENCY_STOP_ACTIVE';

export interface TradingControlReceipt {
  request_id: string;
  action: 'status' | 'start' | 'resume' | 'pause' | 'emergency_stop';
  outcome: 'ACKNOWLEDGED' | 'DENIED';
  sequence: number;
  observed_at_utc: UtcTimestamp;
  denied_code?: string | null;
}

/** Response of `POST /desktop/ui/emergency-stop-clear`. */
export interface EmergencyStopClearResponse {
  status: TradingControlStatus;
  receipt: {
    request_id: string;
    expected_sequence: number;
    sequence: number;
    reason: string;
    approval_evidence: string;
    live_order_sequence: number;
    cleared_at_utc: UtcTimestamp;
  };
  replayed: boolean;
}

/** Response of `POST /desktop/ui/position-release`. */
export interface AutomationPositionRelease {
  request_id: string;
  session_id: string;
  market: string;
  quantity: DecimalString;
  reason: string;
  approval_evidence: string;
  released_at_utc: UtcTimestamp;
  /** The server's fixed sentence on what a release means for the coins. */
  note: string;
  replayed: boolean;
}

/** Quantity the operator released after a sale outside the app: no fill, no price. */
export interface AutomationReviewPositionRelease {
  request_id: string;
  quantity: DecimalString;
  released_at_utc: UtcTimestamp;
  reason: string;
}

export interface TradingControlStatus {
  exchange_read_mode: ExchangeReadMode;
  live_trading_enabled: boolean;
  state: TradingControlState;
  sequence: number;
  observed_at_utc: UtcTimestamp;
  order_admission_blocked: boolean;
  emergency_latched: boolean;
  denied_code?: string | null;
  receipt?: TradingControlReceipt | null;
}

export interface LiveOrderControlReceipt {
  request_id: string;
  action: 'status' | 'enable' | 'disable' | 'request';
  outcome: 'ACKNOWLEDGED' | 'DENIED';
  sequence: number;
  boot_epoch: string;
  observed_at_utc: UtcTimestamp;
  denied_code?: string | null;
}

export interface LiveOrderControlResponse {
  boot_epoch: string;
  live_order_control_available: boolean;
  live_trading_enabled: boolean;
  sequence: number;
  observed_at_utc: UtcTimestamp;
  exchange_read_mode: ExchangeReadMode;
  order_admission_blocked: boolean;
  emergency_latched: boolean;
  confirmation_required: boolean;
  receipt?: LiveOrderControlReceipt | null;
}

/* ==================== Market & Data Hub ==================== */

export interface CandleRecord {
  market: string;
  interval: CandleInterval;
  open_time_utc: UtcTimestamp;
  close_time_utc: UtcTimestamp;
  open: DecimalString;
  high: DecimalString;
  low: DecimalString;
  close: DecimalString;
  volume: DecimalString;
  quote_turnover: DecimalString;
  completed: boolean;
}

export interface ProbeReport {
  market: string;
  interval: CandleInterval;
  requested_completed_count: number;
  fetched_at: UtcTimestamp;
  source_url: string;
  http_status: number;
  raw_file?: string | null;
  raw_sha256: ContentHash;
  remaining_req?: string | null;
  origin: 'exchange_observed' | 'synthetic_test_only';
  candles: CandleRecord[];
}

export interface DatasetListResult {
  action?: 'list';
  returned_count: number;
  dataset_ids: string[];
}

export interface QualityIssueView {
  kind?: string;
  issue_class?: string;
  severity?: string;
  market?: string;
  at_utc?: UtcTimestamp;
  detail?: string;
  summary?: string;
}

export interface CandleObservationRecord {
  id: string;
  candle: CandleRecord;
  content_digest?: ContentHash;
}

export interface DatasetManifestSummary {
  id: string;
  schema_version?: string;
  request?: {
    request_id?: string;
    markets?: string[];
    range?: { start: UtcTimestamp; end: UtcTimestamp };
    data_resolution?: CandleInterval;
    warmup_bars?: number;
  };
  coverage?: { start: UtcTimestamp; end: UtcTimestamp };
  status?: string;
  row_count?: number;
  semantic_digest?: ContentHash;
  provenance_digest?: ContentHash;
  raw_object_count?: number;
  quality_issues?: Array<QualityIssueView | Record<string, unknown>>;
  total_quality_issues?: number;
}

export interface DatasetPageResult {
  result?: 'snapshot';
  dataset_id?: string;
  manifest?: DatasetManifestSummary;
  markets?: string[];
  data_resolution?: CandleInterval;
  range?: { start: UtcTimestamp; end: UtcTimestamp };
  status?: string;
  row_count?: number;
  total_count?: number;
  returned_count?: number;
  next_offset?: number | null;
  digest?: ContentHash;
  quality_issues?: QualityIssueView[];
  observations?: Array<CandleObservationRecord | CandleRecord>;
}

export interface DatasetCatalogEntry {
  dataset_id: string;
  markets: string[];
  data_resolution: CandleInterval;
  row_count: number;
  status: string;
  range_start: UtcTimestamp;
  range_end: UtcTimestamp;
  quality_issue_count: number;
  referenced: boolean;
}

export interface DatasetCatalogPage {
  total_count: number;
  unreferenced_count: number;
  items: DatasetCatalogEntry[];
}

export interface StoragePruneOutcome {
  target: string;
  compacted: boolean;
  pruned_schedule_fires: number;
  deleted_datasets: number;
  deleted_jobs: number;
  deleted_runs: number;
  deleted_policies: number;
  deleted_paper_sessions: number;
  deleted_schedules: number;
  reclaimed_bytes: number;
  before: StorageUsage['sqlite'];
  after: StorageUsage['sqlite'];
}

export interface CollectionScheduleRecord {
  id: string;
  request: {
    request_id: string;
    markets: string[];
    interval: CandleInterval;
    lookback_bars: number;
    cadence_seconds: number;
    retry: { max_retries: number; backoff_seconds: number };
  };
  input_digest: ContentHash;
  status: 'active' | 'paused' | 'blocked';
  created_at: UtcTimestamp;
  next_action_at: UtcTimestamp;
  last_success_dataset_id: string | null;
  last_success_boundary: UtcTimestamp | null;
  recovery_state: string;
  recovery_attempt_count: number;
  pending_gap: { start: UtcTimestamp; end: UtcTimestamp } | null;
}

export interface CollectionFreshness {
  schedule_id: string;
  observed_at: UtcTimestamp;
  interval: CandleInterval;
  recovery_state: string;
  markets: Array<{
    market: string;
    expected_end: UtcTimestamp;
    latest_completed_end: UtcTimestamp | null;
    age_seconds: number | null;
    gap_count: number;
    consecutive_missing: number;
    state: string;
    state_reason: string;
    source_probe?: {
      attempted: boolean;
      source_has_boundary: boolean | null;
      note: string;
    } | null;
  }>;
}

/* ==================== Policy Studio ==================== */

export type PositionState = 'CASH' | 'LONG';

export type PolicyConditionRole =
  | 'UNSPECIFIED'
  | 'ENTRY'
  | 'ENTRY_QUOTA'
  | 'FILTER'
  | 'EXIT'
  | 'CLASSIFICATION';

export type CompareOp = 'GT' | 'GTE' | 'LT' | 'LTE' | 'EQ';

export interface StateParameters {
  ema_length: number;
  vol_length: number;
  k: number;
}

export type BuiltinStrategySpec =
  | { kind: 'S1'; state: StateParameters }
  | { kind: 'S2'; entry_length: number; exit_length: number }
  | {
      kind: 'S3';
      trend_length: number;
      rsi_length: number;
      entry_threshold: number;
      exit_threshold: number;
      max_holding_bars: number;
      signal_expiry_bars: number;
    }
  | {
      kind: 'S4';
      state: StateParameters;
      target_annual_vol: number;
      vol_floor: number;
      rebalance_band: DecimalString;
    }
  | { kind: 'S5'; state: StateParameters }
  | { kind: 'BUY_AND_HOLD' }
  | { kind: 'S1_COVERAGE_CONTROL'; state: StateParameters };

export type StrategySpec = BuiltinStrategySpec;

const DECIMAL_STRING_RE = /^[+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?$/;

function isFiniteNumber(v: unknown): v is number {
  return typeof v === 'number' && Number.isFinite(v);
}

function isPositiveInteger(v: unknown): v is number {
  return typeof v === 'number' && Number.isSafeInteger(v) && v > 0;
}

function isDecimalString(v: unknown): v is DecimalString {
  return typeof v === 'string' && DECIMAL_STRING_RE.test(v);
}

export function isStateParameters(v: unknown): v is StateParameters {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) {
    return false;
  }
  const rec = v as Record<string, unknown>;
  return (
    isPositiveInteger(rec.ema_length) &&
    isPositiveInteger(rec.vol_length) &&
    isFiniteNumber(rec.k)
  );
}

export function isBuiltinStrategySpec(v: unknown): v is BuiltinStrategySpec {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) {
    return false;
  }
  const rec = v as Record<string, unknown>;
  switch (rec.kind) {
    case 'S1':
    case 'S5':
    case 'S1_COVERAGE_CONTROL':
      return isStateParameters(rec.state);
    case 'S2':
      return isPositiveInteger(rec.entry_length) && isPositiveInteger(rec.exit_length);
    case 'S3':
      return (
        isPositiveInteger(rec.trend_length) &&
        isPositiveInteger(rec.rsi_length) &&
        isFiniteNumber(rec.entry_threshold) &&
        isFiniteNumber(rec.exit_threshold) &&
        isPositiveInteger(rec.max_holding_bars) &&
        isPositiveInteger(rec.signal_expiry_bars)
      );
    case 'S4':
      return (
        isStateParameters(rec.state) &&
        isFiniteNumber(rec.target_annual_vol) &&
        isFiniteNumber(rec.vol_floor) &&
        isDecimalString(rec.rebalance_band)
      );
    case 'BUY_AND_HOLD':
      return true;
    default:
      return false;
  }
}

export const isStrategySpec = isBuiltinStrategySpec;

export type PolicyIndicatorKind =
  | { kind: 'OPEN' }
  | { kind: 'HIGH' }
  | { kind: 'LOW' }
  | { kind: 'CLOSE' }
  | { kind: 'VOLUME' }
  | { kind: 'QUOTE_TURNOVER' }
  | { kind: 'SMA'; window: number }
  | { kind: 'EMA'; window: number }
  | { kind: 'RSI'; window: number }
  | { kind: 'SAMPLE_VOL'; window: number }
  | { kind: 'ANNUAL_VOL'; window: number }
  | { kind: 'PRIOR_HIGH'; window: number }
  | { kind: 'PRIOR_LOW'; window: number }
  | { kind: 'ATR'; window: number }
  | { kind: 'BOLLINGER_UPPER'; window: number; multiplier: number }
  | { kind: 'BOLLINGER_LOWER'; window: number; multiplier: number }
  | { kind: 'BOLLINGER_BANDWIDTH'; window: number; multiplier: number }
  | { kind: 'BOLLINGER_PERCENT_B'; window: number; multiplier: number }
  | { kind: 'MACD_LINE'; fast_window: number; slow_window: number }
  | { kind: 'MACD_SIGNAL'; fast_window: number; slow_window: number; signal_window: number }
  | { kind: 'MACD_HISTOGRAM'; fast_window: number; slow_window: number; signal_window: number }
  | { kind: 'Z_SCORE'; window: number }
  | { kind: 'ROC'; window: number }
  | { kind: 'DRAWDOWN_FROM_HIGH'; window: number };

export interface PolicyIndicator {
  id: string;
  indicator: PolicyIndicatorKind;
  source_interval?: CandleInterval;
}

export type NumericExpr =
  | { op: 'CONSTANT'; value: number }
  | { op: 'INDICATOR'; id: string }
  | { op: 'STATE'; id: string }
  | { op: 'ACTUAL_WEIGHT' }
  | { op: 'ACTUAL_QTY' }
  | { op: 'HELD_BARS' }
  | { op: 'HELD_SECONDS' }
  | { op: 'ENTRY_PRICE' }
  | { op: 'UNREALIZED_RETURN_BPS' }
  | { op: 'TRAILING_DRAWDOWN_BPS' }
  | { op: 'AVG_ENTRY_PRICE' }
  | { op: 'AVG_COST_PRICE' }
  | { op: 'COST_BASIS_KRW' }
  | { op: 'ALLOCATED_ENTRY_FEE_KRW' }
  | { op: 'TOTAL_COST_BASIS_KRW' }
  | { op: 'COST_RETURN_BPS' }
  | { op: 'GROSS_UNREALIZED_PNL_KRW' }
  | { op: 'NET_UNREALIZED_PNL_KRW' }
  | { op: 'NET_UNREALIZED_RETURN_BPS' }
  | { op: 'LIQUIDATION_NET_PNL_KRW' }
  | { op: 'LIQUIDATION_NET_RETURN_BPS' }
  | { op: 'ROUND_TRIP_COST_KRW' }
  | { op: 'ROUND_TRIP_COST_BPS' }
  | { op: 'EPISODE_PEAK_CLOSE' }
  | { op: 'EPISODE_TROUGH_CLOSE' }
  | { op: 'PEAK_COST_RETURN_BPS' }
  | { op: 'COST_TRAILING_DRAWDOWN_BPS' }
  | { op: 'PEAK_LIQUIDATION_NET_PNL_KRW' }
  | { op: 'PEAK_LIQUIDATION_RETURN_BPS' }
  | { op: 'BAR_RANGE_BPS' }
  | { op: 'BAR_BODY_BPS' }
  | { op: 'CLOSE_LOCATION' }
  | { op: 'EPISODE_FILL_COUNT' }
  | { op: 'LAST_FILL_PRICE' }
  | { op: 'SECONDS_SINCE_LAST_FILL' }
  | { op: 'MOVE_SINCE_LAST_FILL_BPS' }
  | { op: 'UTC_HOUR' }
  | { op: 'UTC_MINUTE' }
  | { op: 'EVIDENCE_MULTIPLIER' }
  | { op: 'EVIDENCE_COVERAGE' }
  | { op: 'ADD'; left: NumericExpr; right: NumericExpr }
  | { op: 'SUB'; left: NumericExpr; right: NumericExpr }
  | { op: 'MUL'; left: NumericExpr; right: NumericExpr }
  | { op: 'DIV'; left: NumericExpr; right: NumericExpr }
  | { op: 'MIN'; left: NumericExpr; right: NumericExpr }
  | { op: 'MAX'; left: NumericExpr; right: NumericExpr }
  | { op: 'ABS'; value: NumericExpr }
  | { op: 'CLAMP'; value: NumericExpr; min: NumericExpr; max: NumericExpr }
  | { op: 'IF'; condition: BoolExpr; then_value: NumericExpr; else_value: NumericExpr };

export type BoolExpr =
  | { op: 'COMPARE'; comparison: CompareOp; left: NumericExpr; right: NumericExpr }
  | { op: 'AND'; conditions: BoolExpr[] }
  | { op: 'OR'; conditions: BoolExpr[] }
  | { op: 'NOT'; condition: BoolExpr }
  | { op: 'CROSSES_ABOVE'; left: NumericExpr; right: NumericExpr }
  | { op: 'CROSSES_BELOW'; left: NumericExpr; right: NumericExpr }
  | { op: 'POSITION_IS'; state: PositionState };

export type PolicyTarget =
  | { kind: 'HOLD' }
  | { kind: 'WEIGHT'; value: NumericExpr };

export interface PolicyStateDef {
  id: string;
  initial: number;
  scope?: 'GLOBAL' | 'EPISODE';
  next: NumericExpr;
}

export interface PolicyRule {
  id: string;
  condition: BoolExpr;
  target: PolicyTarget;
}

export interface PolicyConditionRoleDeclaration {
  ast_path: string;
  role: PolicyConditionRole;
}

export interface RulesProgram {
  indicators: PolicyIndicator[];
  states: PolicyStateDef[];
  rules: PolicyRule[];
  fallback: PolicyTarget;
  signal_expiry: { kind: 'END_OF_RANGE' } | { kind: 'DECISION_BARS'; bars: number };
  condition_roles?: PolicyConditionRoleDeclaration[];
}

export type PolicyProgram =
  | { kind: 'BUILTIN'; strategy: BuiltinStrategySpec | Record<string, unknown> }
  | { kind: 'RULES'; program: RulesProgram };

export interface PolicyDefinition {
  schema_version: string;
  name: string;
  description: string;
  program: PolicyProgram;
}

export interface PolicyHeader {
  policy_id: string;
  family: StrategyKind;
  origin: 'BUILTIN' | 'USER';
  created_at: UtcTimestamp;
  name: string;
  head: PolicyRevisionRef;
  revision_count: number;
}

export interface PolicyRevisionSummary {
  reference: PolicyRevisionRef;
  revision_number: number;
  parent_revision_id: string | null;
  name: string;
  created_at: UtcTimestamp;
  request_id: string;
}

export interface PolicyRevision {
  snapshot: {
    reference: PolicyRevisionRef;
    revision_number: number;
    parent_revision_id: string | null;
    family: StrategyKind;
    origin: 'BUILTIN' | 'USER';
    definition: PolicyDefinition;
  };
  request_id: string;
  created_at: UtcTimestamp;
}

export interface PolicyOverviewEntry {
  policy_id: string;
  name: string;
  description: string;
  origin: 'USER' | 'BUILTIN';
  family: string;
  head_revision_id: string;
  revision_count: number;
  created_at: UtcTimestamp;
  indicators_summary: string[];
  rules_summary: string;
  run_count: number;
  active_paper_count: number;
  active_live_count: number;
  referenced: boolean;
}

export interface PolicyOverviewPage {
  total_count: number;
  unreferenced_user_count: number;
  items: PolicyOverviewEntry[];
}

export interface DirectResourceDeleteOutcome {
  deleted: boolean;
  kind: string;
  id: string;
  reclaimed_bytes?: number | null;
}

/* ==================== Research Lab & Backtest ==================== */

export interface RunHistoryEntry {
  run_id: string;
  job_id: string;
  attempt_id: string;
  plan_id: string;
  created_at: UtcTimestamp;
  status: JobStatus;
  input_digest: ContentHash;
  semantic_digest: ContentHash | null;
  completed_models: number;
  blocked_models: number;
  failed_models: number;
  model_count: number;
  policy_revisions: PolicyRevisionRef[];
}

export interface ValidationResultSummary {
  check_id: string;
  status: ValidationStatus;
  input_digest: ContentHash;
  checked_models: number;
  checked_fills: number;
  checked_marks: number;
  finding_count: number;
  findings: string[];
  truncated_reason?: string | null;
}

export interface ModelResultSummary {
  model_id: string;
  market: string;
  strategy: StrategyKind;
  policy_ref?: PolicyRevisionRef | null;
  status?: ModelStatus | null;
  status_reason?: string | null;
  last_event_seq: number;
  signal_count: number;
  order_event_count: number;
  fill_count: number;
  account_mark_count: number;
  episode_count: number;
  initial_cash: DecimalString;
  terminal_equity?: DecimalString | null;
  total_fees?: DecimalString | null;
  total_return_ratio?: DecimalString | null;
  embedded_price_cost_quote?: DecimalString | null;
  win_rate?: DecimalString | null;
  payoff_ratio_r?: DecimalString | null;
  breakeven_win_rate?: DecimalString | null;
  closed_positions?: number | null;
  open_positions?: number | null;
  max_consecutive_losses?: number | null;
  financial_null_reason?: string | null;
  fact_digest?: ContentHash | null;
  final_digest?: ContentHash | null;
}

export interface RunResultSummary {
  run_id: string;
  job_id: string;
  attempt_id: string;
  plan_id: string;
  state: JobStatus;
  input_digest: ContentHash;
  semantic_digest?: ContentHash | null;
  policy_revisions: PolicyRevisionRef[];
  last_event_seq: number;
  models: ModelResultSummary[];
  validations: ValidationResultSummary[];
  validation_truncated_reason?: string | null;
  artifact_count: number;
}

export interface ModelCostSummary {
  run_id: string;
  model_id: string;
  policy_ref?: PolicyRevisionRef | null;
  status?: ModelStatus | null;
  fill_count: number;
  buy_notional: DecimalString;
  sell_notional: DecimalString;
  total_fees: DecimalString;
  price_cost_attribution: DecimalString;
  price_cost_attribution_unit: string;
  terminal_equity?: DecimalString | null;
  terminal_mark_seq?: number | null;
}

export interface AccountMarkRecord {
  context?: {
    run_id?: string;
    model_id?: string;
    market?: string;
    event_seq?: number;
    accounting_event_time?: UtcTimestamp;
  };
  kind?: string;
  mark_price?: DecimalString;
  equity: DecimalString;
  peak_equity?: DecimalString;
  drawdown?: DecimalString;
  drawdown_ratio?: DecimalString;
  timestamp?: UtcTimestamp;
  mark_time?: UtcTimestamp;
  cash?: DecimalString;
  position_value?: DecimalString;
}

export type EquityChartPoint = AccountMarkRecord;

export interface ChartOverlayPoint {
  time_utc: UtcTimestamp;
  value: number;
}

export interface ChartMarkerDto {
  time_utc: UtcTimestamp;
  side: 'BUY' | 'SELL' | 'BLOCKED';
  text: string;
}

export interface RunChartBundle {
  summary: RunResultSummary;
  selected_model_id?: string;
  model_costs?: ModelCostSummary | null;
  equity_chart?: {
    run_id?: string;
    model_id?: string;
    total_count?: number;
    sample_count?: number;
    sampled?: boolean;
    records?: AccountMarkRecord[];
    points?: EquityChartPoint[];
    marks?: EquityChartPoint[];
    max_drawdown_ratio?: DecimalString | null;
    total_return_ratio?: DecimalString | null;
    net_pnl?: DecimalString | null;
    candles?: CandleRecord[];
  } | null;
  net_pnl?: DecimalString | null;
  max_drawdown_ratio?: DecimalString | null;
  ema_20?: ChartOverlayPoint[];
  ema_60?: ChartOverlayPoint[];
  markers?: ChartMarkerDto[];
}

export interface RunLedgerCsvResponse {
  filename: string;
  csv: string;
  row_count: number;
}

export interface BacktestPreflightResponse {
  request_size: {
    collection_rows?: number | null;
    evaluation_days?: number | null;
    evaluation_seconds?: number | null;
    max_model_events?: number | null;
    model_count?: number | null;
    run_events?: number | null;
  };
  active_limits: {
    collection_evaluation_days: number;
    collection_evaluation_seconds: number;
    collection_rows: number;
    model_events: number;
    run_events: number;
  };
  within_limits: boolean;
  exceeded_limits: Array<{
    item: string;
    requested: number;
    allowed: number;
    excess: number;
    reduction_conditions: string[];
  }>;
  segment_mode_guidance: string;
}

export interface PortfolioResultSummary {
  run_id: string;
  initial_cash: DecimalString;
  terminal_equity: DecimalString;
  total_return: DecimalString;
  max_drawdown: DecimalString;
  cash_weight: DecimalString;
  turnover: DecimalString;
  fees: DecimalString;
  embedded_cost: DecimalString;
  portfolio_pnl: DecimalString;
  policy_sources: Array<{
    market: string;
    model_id: string;
    strategy: StrategyKind;
    policy_ref?: PolicyRevisionRef | null;
  }>;
}

export interface PortfolioContributions {
  run_id: string;
  market: Array<{
    market: string;
    strategy: StrategyKind;
    gross_pnl: DecimalString;
    fees: DecimalString;
    net_pnl: DecimalString;
  }>;
  policy: Array<{
    source: { market: string; model_id: string; strategy: StrategyKind; policy_ref?: PolicyRevisionRef | null };
    gross_pnl: DecimalString;
    fees: DecimalString;
    net_pnl: DecimalString;
  }>;
  fees: DecimalString;
  embedded_cost: DecimalString;
  cash_drag: DecimalString;
  portfolio_pnl: DecimalString;
  residual: DecimalString;
  tolerance: DecimalString;
}

/* ==================== Paper & Shadow Arena ==================== */

export interface PaperMarketSnapshot {
  market: string;
  model_id: string;
  initial_cash: DecimalString;
  cash_total: DecimalString;
  cash_free: DecimalString;
  cash_reserved: DecimalString;
  quantity: DecimalString;
  mark_price: DecimalString | null;
  equity: DecimalString | null;
  realized_pnl: DecimalString;
  unrealized_pnl: DecimalString | null;
  total_fees: DecimalString;
  drawdown_amount: DecimalString | null;
  drawdown_fraction: DecimalString | null;
  signal_count: number;
  fill_count: number;
  event_count: number;
  last_source_event_at: UtcTimestamp | null;
  last_finalized_candle_at: UtcTimestamp | null;
  last_account_mark_at: UtcTimestamp | null;
  last_heartbeat_at: UtcTimestamp | null;
  freshness: 'LIVE' | 'DELAYED' | 'STALE' | 'OFFLINE';
  verification: {
    status: 'PASS' | 'FAIL' | 'NOT_AVAILABLE';
    reason: string;
  };
}

export interface PaperSessionView {
  session_id: string;
  origin_request_id: string;
  state: 'RUNNING' | 'PAUSED' | 'STOPPED' | 'RECOVERY_REQUIRED';
  sequence: number;
  policy_ref: PolicyRevisionRef;
  decision_interval: CandleInterval;
  execution_resolution: CandleInterval;
  mode: 'SIMULATED';
  created_at: UtcTimestamp;
  started_at: UtcTimestamp;
  paused_at: UtcTimestamp | null;
  stopped_at: UtcTimestamp | null;
  last_evaluated_at: UtcTimestamp | null;
  event_count: number;
  markets: PaperMarketSnapshot[];
  recovery_cause?: 'FEED_GAP' | 'PROVIDER_GAP' | null;
  recovery_detail?: string | null;
}

export type PaperOverviewTone = 'ok' | 'warn' | 'err' | 'muted' | 'info';

export interface PaperWsBannerDto {
  tone: PaperOverviewTone | string;
  pulse: boolean;
  headline_ko: string;
  events_last_60s: number;
  last_received_at_utc: UtcTimestamp | null;
  recovery_pages_scanned: number | null;
  recovery_page_limit: number | null;
}

export interface PaperReconnectItemDto {
  disconnected_at_utc: UtcTimestamp;
  reconnected_at_utc: UtcTimestamp;
  duration_ms: number;
  reason: string;
  disconnected_hm_kst: string;
  duration_ko: string;
}

export interface PaperMarketOverviewDto {
  market: string;
  ws_status_label_ko: string;
  ws_status_tone: PaperOverviewTone | string;
  return_ratio: DecimalString | null;
  last_ws_received_at_utc: UtcTimestamp | null;
  recovery_progress: ProviderRecoveryProgressSummary | null;
}

export interface PaperSessionOverviewDto {
  session: PaperSessionView;
  strategy_name: string;
  rules_summary: string;
  interval_label_ko: string;
  state_label_ko: string;
  state_tone: PaperOverviewTone | string;
  market_views: PaperMarketOverviewDto[];
}

export interface PaperOverviewResponse {
  active_count: number;
  stopped_count: number;
  ws_banner: PaperWsBannerDto;
  recent_reconnects: PaperReconnectItemDto[];
  sessions: PaperSessionOverviewDto[];
}

export interface PaperShadowReport {
  schema_version: string;
  session_id: string;
  market: string;
  baseline_policy_ref: PolicyRevisionRef;
  candidate_policy_ref: PolicyRevisionRef;
  as_of_sequence: number;
  cutoff: UtcTimestamp;
  input_digest: ContentHash;
  baseline: {
    source: 'OBSERVED_PERSISTED_PAPER' | 'INDEPENDENT_CANDIDATE_REPLAY';
    policy_ref: PolicyRevisionRef;
    decision_count: number;
    order_count: number;
    fill_count: number;
    initial_cash: DecimalString;
    cash_total: DecimalString;
    quantity: DecimalString;
    equity: DecimalString | null;
    cumulative_fees: DecimalString;
    price_cost_attribution: DecimalString;
  };
  candidate: {
    source: 'OBSERVED_PERSISTED_PAPER' | 'INDEPENDENT_CANDIDATE_REPLAY';
    policy_ref: PolicyRevisionRef;
    decision_count: number;
    order_count: number;
    fill_count: number;
    initial_cash: DecimalString;
    cash_total: DecimalString;
    quantity: DecimalString;
    equity: DecimalString | null;
    cumulative_fees: DecimalString;
    price_cost_attribution: DecimalString;
  };
  differences: {
    baseline_decisions: number;
    candidate_decisions: number;
    paired_decisions: number;
    decision_disagreements: number;
    risk_disagreements: number;
    execution_disagreements: number;
    cumulative_fee_delta: DecimalString;
    price_cost_attribution_delta: DecimalString;
    equity_delta: DecimalString | null;
  };
  real_orders_emitted: number;
  promotion_applied: boolean;
  decision_differences: Array<{
    decision_cutoff: UtcTimestamp;
    baseline_target: DecimalString | null;
    candidate_target: DecimalString | null;
    baseline_side: string | null;
    candidate_side: string | null;
    baseline_outcome: string | null;
    candidate_outcome: string | null;
    baseline_risk_reasons: string[];
    candidate_risk_reasons: string[];
    decision_differs: boolean;
    risk_differs: boolean;
    execution_differs: boolean;
  }>;
}

/* ==================== Live Operations & Debrief ==================== */

export type AutomationSessionMode = 'MOCK' | 'LIVE';
export type AutomationSessionState =
  | 'RUNNING'
  | 'PAUSED'
  | 'STOPPED'
  | 'NEEDS_RECONCILIATION'
  | 'BLOCKED_APPROVAL'
  | 'FAULTED';

export type AutomationFreshness = 'FRESH' | 'DELAYED' | 'STALE' | 'UNAVAILABLE';

export type AutomationDataSource =
  | 'UPBIT_LIVE_READ'
  | 'UPBIT_PUBLIC_FEED'
  | 'DURABLE_MOCK_VENUE';

export type AutomationBaselineSource =
  | 'OPERATOR_ATTESTED'
  | 'EXCHANGE_OBSERVED_DAY_START'
  | 'PRIOR_DAY_VERIFIED_LEDGER_ROLLOVER'
  | 'DURABLE_MOCK_VENUE_SEED';

export type AutomationBaselineVerificationState =
  | 'VERIFIED'
  | 'BLOCKED_INSUFFICIENT_EVIDENCE';

export type AutomationAssetValuationBasis =
  | 'QUOTE_CURRENCY_PARITY'
  | 'ZERO_BALANCE'
  | 'FINALIZED_CANDLE_CLOSE'
  | 'OPERATOR_ATTESTED_PRICE';

export interface AutomationBaselineAssetEntry {
  currency: string;
  free: DecimalString;
  locked: DecimalString;
  total: DecimalString;
  valuation_basis: AutomationAssetValuationBasis;
  mark_price_krw: DecimalString | null;
  valuation_krw: DecimalString | null;
  candle_observation_id: string | null;
  candle_content_digest: ContentHash | null;
}

export interface AutomationBaselineExchangeEvidence {
  snapshot_sequence: number | null;
  snapshot_observed_at_utc: UtcTimestamp | null;
  snapshot_received_at_utc: UtcTimestamp | null;
  snapshot_balances_digest: ContentHash | null;
  prior_day_baseline_digest: ContentHash | null;
}

export interface AutomationAccountDayBaselineView {
  baseline_id: string;
  account_identity: string;
  mode: AutomationSessionMode;
  day_utc: string;
  reference_time_utc: UtcTimestamp;
  recorded_at_utc: UtcTimestamp;
  source: AutomationBaselineSource;
  verification_state: AutomationBaselineVerificationState;
  sufficient_for_risk_admission: boolean;
  total_equity_krw: DecimalString | null;
  assets: AutomationBaselineAssetEntry[];
  exchange_evidence: AutomationBaselineExchangeEvidence | null;
  block_reasons: string[];
  baseline_digest: ContentHash;
  request_id: string | null;
  operator_note: string | null;
}

export interface AutomationLegacyMockBaselineView {
  account_identity: string;
  day_utc: string;
  baseline_equity_krw: DecimalString;
  balances_digest: ContentHash;
  recorded_at_utc: UtcTimestamp;
}

export interface AutomationAccountDayBaselineStatus {
  session_id: string;
  account_identity: string;
  mode: AutomationSessionMode;
  day_utc: string;
  admission_blocked: boolean;
  block_reasons: string[];
  baseline: AutomationAccountDayBaselineView | null;
  legacy_mock_baseline?: AutomationLegacyMockBaselineView | null;
}

export interface AutomationRiskPolicy {
  max_order_notional_krw: DecimalString;
  max_daily_notional_krw: DecimalString;
  max_asset_exposure_krw: DecimalString;
  max_daily_loss_krw: DecimalString;
  activation_loss_limit_krw?: DecimalString | null;
  hard_stop_loss_bps?: number | null;
  max_open_orders: number;
  max_orders_per_interval: number;
  max_balance_age_seconds: number;
  max_feed_age_seconds: number;
  max_spread_bps?: number | null;
  max_estimated_slippage_bps?: number | null;
  max_orderbook_age_seconds?: number | null;
  block_warning_market_entries?: boolean;
}

export interface AutomationBalanceProjection {
  source: AutomationDataSource;
  observed_at_utc: UtcTimestamp | null;
  received_at_utc: UtcTimestamp | null;
  freshness: AutomationFreshness;
  quote_currency: string;
  quote_total: DecimalString | null;
  quote_free: DecimalString | null;
  quote_exchange_locked: DecimalString | null;
  quote_local_reserved: DecimalString | null;
  base_currency: string;
  base_total: DecimalString | null;
  base_free: DecimalString | null;
  base_exchange_locked: DecimalString | null;
  base_local_reserved: DecimalString | null;
}

export interface AutomationRiskUsageProjection {
  daily_notional_used_krw: DecimalString | null;
  daily_notional_limit_krw: DecimalString;
  daily_loss_used_krw: DecimalString | null;
  daily_loss_limit_krw: DecimalString;
  asset_exposure_krw: DecimalString | null;
  asset_exposure_limit_krw: DecimalString;
  open_order_count: number;
  open_order_limit: number;
  orders_in_interval: number | null;
  orders_per_interval_limit: number;
  emergency_latched: boolean;
  live_grant_active: boolean;
}

export type AutomationLossReferenceBasis =
  | 'UTC_DAY_BASELINE'
  | 'LIVE_ACTIVATION_OBSERVED'
  | 'UNAVAILABLE';

export interface AutomationEffectiveLossProjection {
  basis: AutomationLossReferenceBasis;
  limit_krw: DecimalString | null;
  used_krw: DecimalString | null;
  admission_blocked: boolean;
  block_reasons: string[];
}

export type AutomationActivationReferenceSource = 'CURRENT_LOCAL_OBSERVED';

export type AutomationActivationValuationState = 'PENDING_MARKS' | 'VERIFIED';

export interface AutomationLiveActivationReferenceView {
  account_identity: string;
  mode: AutomationSessionMode;
  source: AutomationActivationReferenceSource;
  reference_observed_at_utc: UtcTimestamp;
  reference_received_at_utc: UtcTimestamp;
  valuation_recorded_at_utc: UtcTimestamp;
  snapshot_sequence: number;
  control_sequence: number;
  reference_max_feed_age_seconds: number;
  balances_digest: ContentHash;
  valuation_state: AutomationActivationValuationState;
  valuation_digest: ContentHash;
  reference_equity_krw: DecimalString | null;
}

export interface AutomationFeedProjection {
  source: AutomationDataSource;
  observation_close_at_utc: UtcTimestamp | null;
  received_at_utc: UtcTimestamp | null;
  freshness: AutomationFreshness;
}

export interface AutomationCapabilities {
  can_pause: boolean;
  can_resume: boolean;
  can_stop: boolean;
  can_cancel_order: boolean;
  can_submit_orders: boolean;
  live_effects_enabled: boolean;
  explicit_approval_required: boolean;
}

export interface AutomationMockAssumptions {
  initial_quote_balance_krw: DecimalString;
  initial_base_balance: DecimalString;
  fee_rate: string;
  fill_model: string;
}

/** One currency's exact external difference, in that currency's own units; sent back unchanged. */
export interface AutomationAccountAssetDelta {
  currency: string;
  delta: DecimalString;
}

/** One acknowledged non-KRW flow and its KRW value at the finalized mark the server used. */
export interface AutomationAcknowledgedAssetFlow {
  currency: string;
  quantity: DecimalString;
  mark_price_krw: DecimalString;
  value_krw: DecimalString;
}

export interface AutomationUnexplainedAccountFlow {
  snapshot_sequence: number;
  observed_at_utc: UtcTimestamp;
  differing_currencies: string[];
  /** "0" when only coins differ. Null means the preview is incomplete: nothing is offered. */
  delta_krw: DecimalString | null;
  /** Omitted when empty. */
  asset_deltas?: AutomationAccountAssetDelta[];
  acknowledgeable: boolean;
  blocked_reasons: string[];
}

/** Totals are in KRW: cash at par, coins at their acknowledgement mark. */
export interface AutomationExternalAccountFlowProjection {
  acknowledged_flow_krw: DecimalString;
  acknowledged_deposits_krw: DecimalString;
  acknowledged_withdrawals_krw: DecimalString;
  acknowledgement_count: number;
  adjusted_reference_equity_krw: DecimalString | null;
  unexplained?: AutomationUnexplainedAccountFlow | null;
}

/** One LIVE session settled by an external account-flow acknowledgement. */
export interface AutomationAccountFlowAffectedSession {
  session_id: string;
  previous_state: AutomationSessionState;
  state: AutomationSessionState;
  /** Account-level: the acknowledged read holds the session market's base asset. */
  holds_position: boolean;
}

/** `account_flow_acknowledgement` in the `acknowledge_account_flow` response. */
export interface AutomationAccountFlowAcknowledgementView {
  request_id: string;
  account_identity: string;
  session_id: string;
  currency: string;
  amount_krw: DecimalString;
  snapshot_sequence: number;
  control_sequence: number;
  acknowledged_at_utc: UtcTimestamp;
  /** Omitted when empty. The acknowledged coin flows; `amount_krw` is the KRW cash flow only. */
  asset_flows?: AutomationAcknowledgedAssetFlow[];
  /** Omitted when empty. A paused or held session holding a position has no stop-loss management until resumed. */
  affected_sessions?: AutomationAccountFlowAffectedSession[];
}

export interface AutomationAccountRiskProjection {
  balance: AutomationBalanceProjection;
  risk: AutomationRiskUsageProjection;
  effective_loss: AutomationEffectiveLossProjection;
  activation_reference?: AutomationLiveActivationReferenceView | null;
  external_account_flow?: AutomationExternalAccountFlowProjection | null;
  feed: AutomationFeedProjection;
  capabilities: AutomationCapabilities;
  mock_assumptions: AutomationMockAssumptions | null;
  legacy_mock_baseline?: AutomationLegacyMockBaselineView | null;
  day_baseline?: AutomationAccountDayBaselineView | null;
  admission_block_reasons: string[];
}

export interface PositionProtectionState {
  average_fill_price: DecimalString | null;
  strategy_reference_price: DecimalString | null;
  stop_loss_trigger_price: DecimalString | null;
  estimated_liquidation_price: DecimalString | null;
  protection_active: boolean;
}

export interface AutomationSessionView {
  session_id: string;
  account_identity: string;
  mode: AutomationSessionMode;
  state: AutomationSessionState;
  sequence: number;
  policy_ref: PolicyRevisionRef;
  market: string;
  decision_interval: CandleInterval;
  risk: AutomationRiskPolicy;
  created_at_utc: UtcTimestamp;
  updated_at_utc: UtcTimestamp;
  last_finalized_candle_at: UtcTimestamp | null;
  last_balance_observed_at: UtcTimestamp | null;
  unresolved_order_count: number;
  fill_count: number;
  recovery_reason: string | null;
  /** Strategy time window. Each bound is omitted when the session has none. */
  active_from?: UtcTimestamp;
  active_until?: UtcTimestamp;
  account_risk?: AutomationAccountRiskProjection | null;
  protection?: PositionProtectionState | null;
  /** LIVE sessions only: net fills minus releases, "0" when none. Omitted when absent. */
  releasable_quantity?: DecimalString;
}

export type DebriefSourceDigestVersion =
  | 'PRE_V31_FILL_ORDER'
  | 'V31_RECEIPT_SEQUENCE'
  | 'BOUNDED_V1'
  | 'ACCOUNT_COMPOSITE_V1';

export interface AlexandriaSessionDigest {
  session_id: string;
  source_digest: ContentHash;
  source_digest_version?: DebriefSourceDigestVersion | null;
}

export interface AlexandriaDebriefReceipt {
  mode: AutomationSessionMode;
  account_identity: string;
  kst_date: string;
  logical_key: string;
  source_digest: ContentHash;
  source_digest_version?: DebriefSourceDigestVersion | null;
  session_digests?: AlexandriaSessionDigest[];
  supersedes_source_digest?: ContentHash | null;
  note_id: string;
  note_content_hash: ContentHash;
  canonical_identity_resolved: boolean | null;
  source_readable: boolean | null;
  indexed: boolean | null;
  duplicate_safe: boolean | null;
  vector_indexed: boolean | null;
  graph_linked: boolean | null;
  temporal_linked: boolean | null;
  provider_verified_at_utc: UtcTimestamp | null;
  observed_at_utc: UtcTimestamp;
}

export interface AutomationDailyDebrief {
  schema_version: string;
  session_id: string;
  account_identity: string;
  mode: AutomationSessionMode;
  kst_date: string;
  kst_day_start_utc: UtcTimestamp;
  kst_day_end_utc: UtcTimestamp;
  observed_until_utc: UtcTimestamp | null;
  missing_from_utc: UtcTimestamp | null;
  completeness: 'COMPLETE_WITH_TRADES' | 'COMPLETE_ZERO_TRADES' | 'PARTIAL_CUTOFF' | 'NOT_CAPTURED';
  source_digest: ContentHash;
  source_digest_version?: DebriefSourceDigestVersion | null;
  opening_equity_krw: DecimalString | null;
  observed_equity_krw: DecimalString | null;
  observed_equity_at_utc: UtcTimestamp | null;
  account_equity_change_krw: DecimalString | null;
  intraday_realized_pnl_krw: DecimalString | null;
  intraday_net_pnl_krw: DecimalString | null;
  cumulative_session_net_pnl_krw: DecimalString | null;
  session_mark_at_utc: UtcTimestamp | null;
  intraday_fees_krw: DecimalString | null;
  executed_fill_count: number;
  late_received_fill_count: number;
  balance_reconciliation_delta_krw: DecimalString | null;
  balance_reconciled: boolean | null;
  unavailable_reasons: string[];
  alexandria_receipt: AlexandriaDebriefReceipt | null;
  amendment_required?: boolean;
  prior_verified_source_digest?: ContentHash | null;
  superseded_alexandria_receipt?: AlexandriaDebriefReceipt | null;
}

export interface AutomationSessionDailySettlementItem {
  session_id: string;
  market: string;
  source_digest: ContentHash;
  source_digest_version: DebriefSourceDigestVersion;
  bounded_fallback_used: boolean;
  opening_strategy_quantity: DecimalString | null;
  intraday_realized_pnl_krw: DecimalString | null;
  intraday_net_pnl_krw: DecimalString | null;
  cumulative_session_net_pnl_krw: DecimalString | null;
  session_mark_at_utc: UtcTimestamp | null;
  intraday_fees_krw: DecimalString | null;
  executed_fill_count: number;
  late_received_fill_count: number;
  unavailable_reasons: string[];
}

export interface AutomationAccountDailySettlement {
  schema_version: string;
  account_identity: string;
  mode: AutomationSessionMode;
  kst_date: string;
  kst_day_start_utc: UtcTimestamp;
  kst_day_end_utc: UtcTimestamp;
  observed_until_utc: UtcTimestamp | null;
  missing_from_utc: UtcTimestamp | null;
  completeness: 'COMPLETE_WITH_TRADES' | 'COMPLETE_ZERO_TRADES' | 'PARTIAL_CUTOFF' | 'NOT_CAPTURED';
  source_digest: ContentHash;
  source_digest_version: DebriefSourceDigestVersion;
  opening_equity_krw: DecimalString | null;
  observed_equity_krw: DecimalString | null;
  observed_equity_at_utc: UtcTimestamp | null;
  account_equity_change_krw: DecimalString | null;
  strategy_net_pnl_total_krw: DecimalString | null;
  strategy_realized_pnl_total_krw: DecimalString | null;
  strategy_fees_total_krw: DecimalString | null;
  net_external_flows_krw: DecimalString | null;
  non_strategy_valuation_delta_krw: DecimalString | null;
  reconciliation_residual_krw: DecimalString | null;
  balance_reconciled: boolean | null;
  executed_fill_count: number;
  late_received_fill_count: number;
  sessions: AutomationSessionDailySettlementItem[];
  unavailable_reasons: string[];
  alexandria_receipt: AlexandriaDebriefReceipt | null;
  amendment_required: boolean;
  prior_verified_source_digest?: ContentHash | null;
  superseded_alexandria_receipt?: AlexandriaDebriefReceipt | null;
}

export interface DebriefReceiptImportResult {
  stored: boolean;
  logical_key: string;
  source_digest: ContentHash;
  source_digest_version?: DebriefSourceDigestVersion | null;
  session_count: number;
}

export type EntryBlockCategory =
  | 'EXECUTION_NOT_RUNNING'
  | 'TRADING_CONTROL_PAUSED'
  | 'TRANSMISSION_BLOCKED'
  | { POLICY_ENTRY_LIMIT_EXHAUSTED: { used: number; limit: number } }
  | 'MARKET_CONDITION_UNMET'
  | 'ENTRY_EVIDENCE_UNAVAILABLE'
  | 'NO_RECORDED_ENTRY_REQUEST'
  | { ADMISSION_BLOCKED: { reason: string } }
  | { DATA_BLOCKED_OR_STALE: { detail: string } }
  | { INSUFFICIENT_RISK_BUDGET: { reason: string } }
  | 'RECONCILIATION_REQUIRED';

export interface TradableReadinessBreakdown {
  execution_state: AutomationSessionState;
  data_ready: boolean;
  trading_control_active: boolean;
  transmission_permitted: boolean;
  order_capable: boolean;
  active_holding_risk_krw: DecimalString | null;
  can_enter_new_position: boolean;
  market_condition_satisfied?: boolean | null;
  recorded_decision_at_utc?: UtcTimestamp | null;
  entry_block_reasons: EntryBlockCategory[];
  cumulative_entries_used: number | null;
  cumulative_entry_limit: number | null;
}

export type AutomationProtectionBlocker =
  | 'POSITION_UNKNOWN'
  | 'HARD_STOP_NOT_CONFIGURED'
  | 'TRIGGER_UNAVAILABLE'
  | 'SESSION_NOT_RUNNING'
  | 'RECONCILIATION_REQUIRED'
  | 'UNRESOLVED_ORDERS'
  | 'ACCOUNT_UNAVAILABLE'
  | 'BALANCE_NOT_FRESH'
  | 'INSUFFICIENT_FREE_BALANCE'
  | 'FEED_NOT_FRESH'
  | 'MARKET_NOT_READY'
  | 'PRIVATE_NOT_READY'
  | 'EMERGENCY_STOP'
  | 'ADMISSION_BLOCKED'
  | 'LIVE_SEND_DISABLED'
  | 'ORDER_LIMIT'
  | 'ORDER_BOUNDS'
  | 'ORDER_RULES_UNKNOWN'
  | 'ADMISSION_UNKNOWN';

export interface AutomationProtectionAvailability {
  status: 'NO_POSITION' | 'UNKNOWN' | 'BLOCKED' | 'READY';
  strategy_quantity: DecimalString | null;
  hard_stop_configured: boolean;
  blockers: AutomationProtectionBlocker[];
}

export interface AutomationOperationalDashboard {
  session: AutomationSessionView;
  observed_at_utc: UtcTimestamp;
  feed_observed_at_utc: UtcTimestamp;
  market_readiness: RealtimeSubscriptionReadiness | null;
  market_regime?: {
    status: 'READY' | 'STALE' | 'INSUFFICIENT_HISTORY' | 'DATA_GAP' | 'UNAVAILABLE';
    source_cutoff_utc: UtcTimestamp | null;
    observation: {
      label?: string;
      regime?: string;
      classifier_revision?: string;
      vol_state?: string;
    } | null;
  } | null;
  entry_readiness?: TradableReadinessBreakdown | null;
  /** LIVE only. Prerequisites observed at observed_at_utc, never a standing exchange order. */
  protection_availability?: AutomationProtectionAvailability | null;
  daily_debrief?: AutomationDailyDebrief | null;
  latest_alexandria_receipt?: AlexandriaDebriefReceipt | null;
  review: {
    snapshot_digest: ContentHash;
    snapshot_at_utc: UtcTimestamp;
    mark_at_utc: UtcTimestamp | null;
    strategy_quantity: DecimalString | null;
    strategy_cost_krw: DecimalString | null;
    cumulative_net_pnl_krw: { value: DecimalString | null; unit: string; unavailable_reason: string | null };
    /** Omitted when there is none. */
    position_releases?: AutomationReviewPositionRelease[];
    max_drawdown_ratio: { value: DecimalString | null; unit: string; unavailable_reason: string | null };
  } | null;
  review_limit_reached: boolean;
}

export type AutomationSide = 'BID' | 'ASK';

export type AutomationOrderState =
  | 'RESERVED'
  | 'SUBMITTED_UNKNOWN'
  | 'OPEN'
  | 'PARTIALLY_FILLED'
  | 'FILLED'
  | 'CANCELLED'
  | 'REJECTED'
  | 'NEEDS_RECONCILIATION';

export interface AutomationOrderView {
  client_identifier: string;
  intent_id: string;
  market: string;
  side: AutomationSide | 'BUY' | 'SELL';
  state: AutomationOrderState;
  venue_order_uuid: string | null;
  requested_notional_krw: DecimalString;
  reserved_fee_krw: DecimalString;
  executed_volume: DecimalString;
  paid_fee_krw: DecimalString;
  locked_quote_krw: DecimalString | null;
  locked_base: DecimalString | null;
  trade_count: number;
  created_at_utc: UtcTimestamp;
  updated_at_utc: UtcTimestamp;
}

export interface AutomationFillView {
  trade_uuid: string;
  client_identifier: string;
  market: string;
  side: AutomationSide | 'BUY' | 'SELL';
  price_krw: DecimalString;
  volume: DecimalString;
  funds_krw: DecimalString;
  observed_at_utc: UtcTimestamp;
}

export interface AutomationLedgerPage {
  orders: AutomationOrderView[];
  fills: AutomationFillView[];
  next_sequence: number | null;
}

export type PolicyConditionReason =
  | 'CROSS_HISTORY_UNAVAILABLE'
  | 'AND_SHORT_CIRCUIT'
  | 'OR_SHORT_CIRCUIT'
  | 'IF_BRANCH_NOT_SELECTED'
  | 'PRIOR_RULE_MATCHED'
  | 'RULE_NOT_MATCHED'
  | 'TRACE_NOT_CAPTURED'
  | 'RISK_LIMIT_BLOCKED';

export type PolicyConditionOutcome =
  | { status: 'TRUE' }
  | { status: 'FALSE' }
  | { status: 'UNKNOWN'; reason: PolicyConditionReason }
  | { status: 'NOT_EVALUATED'; reason: PolicyConditionReason }
  | { status: 'NOT_CAPTURED'; reason: PolicyConditionReason };

export type PolicyConditionScope =
  | { kind: 'RULE_CONDITION'; rule_id: string }
  | { kind: 'STATE_TRANSITION'; state_id: string }
  | { kind: 'RULE_TARGET'; rule_id: string }
  | { kind: 'FALLBACK_TARGET' }
  | { kind: 'BUILTIN_STRATEGY'; strategy: StrategyKind };

export interface PolicyOperandPair {
  left: number;
  right: number;
}

export type PolicyConditionEvidence =
  | { kind: 'COMPARISON'; left: number; comparison: CompareOp; right: number }
  | { kind: 'CROSSING'; previous?: PolicyOperandPair | null; current: PolicyOperandPair }
  | { kind: 'POSITION'; expected: PositionState; actual: PositionState }
  | { kind: 'COUNT_COMPARISON'; left: number; comparison: CompareOp; right: number }
  | {
      kind: 'WEIGHT_BAND';
      target: DecimalString;
      actual: DecimalString;
      difference: DecimalString;
      band: DecimalString;
    }
  | {
      kind: 'WEIGHT_COMPARISON';
      left: DecimalString;
      comparison: CompareOp;
      right: DecimalString;
    };

export interface PolicyConditionTraceRow {
  scope: PolicyConditionScope;
  ast_path: string;
  role: PolicyConditionRole;
  outcome: PolicyConditionOutcome;
  engine_result?: boolean | null;
  evidence?: PolicyConditionEvidence | null;
}

export type PolicyConditionTrace = PolicyConditionTraceRow;

export interface DecisionAnalysisOverviewResponse {
  action: 'overview';
  schema_version: string;
  source_snapshot: {
    selection: {
      population: {
        source: { family: 'paper' | 'automation'; session_id: string };
        period: { start: UtcTimestamp; end: UtcTimestamp };
        market?: string | null;
      };
      fence: { family: 'paper'; as_of_sequence: number } | { family: 'automation'; snapshot_digest: ContentHash };
    };
    mode: 'SIMULATED' | 'MOCK' | 'LIVE';
    policy_ref: PolicyRevisionRef;
  };
  population_complete: boolean;
  totals: {
    decisions: number;
    decisions_with_time: number;
    unplaced_decisions: number;
    strategy: { buy: number; sell: number; hold: number; not_evaluated: number; not_captured: number };
    constrained: { buy: number; sell: number; hold: number; not_evaluated: number; not_captured: number };
    execution: {
      not_evaluated: number;
      no_order: number;
      rejected: number;
      pending: number;
      filled: number;
      partially_filled: number;
      cancelled: number;
      expired: number;
      not_captured: number;
    };
    orders: number;
    fills: number;
    reasons: Array<{ stage: string; code: string; distinct_decisions: number; occurrences: number }>;
  };
}

export interface DecisionAnalysisDecisionRow {
  decision_id:
    | { family: 'paper'; event_sequence: number; signal_id: string }
    | { family: 'automation'; intent_id: string };
  market: string;
  decision_time: UtcTimestamp | null;
  period_placement: 'in_period' | 'unplaced';
  policy_ref: PolicyRevisionRef;
  saved_fact_digest: ContentHash;
  strategy_action: string;
  constrained_action: string;
  execution_state: string;
  reasons: Array<{ stage: string; code: string; label_ko: string }>;
}

export interface DecisionAnalysisDecisionDetail {
  row: DecisionAnalysisDecisionRow;
  explanation: {
    schema_version: string;
    policy_ref: PolicyRevisionRef | null;
    decision_time: UtcTimestamp | null;
    strategy_action: string;
    constrained_action: string;
    execution_state: string;
    actual_weight_at_decision?: DecimalString | null;
    raw_target_weight?: DecimalString | null;
    constrained_target_weight?: DecimalString | null;
    matched_rule_id: string | null;
    condition_trace_capture: string;
    condition_trace: PolicyConditionTraceRow[];
    reasons: Array<{ stage: string; code: string; label_ko: string }>;
    orders: Array<{ order_id: string; state: string; reason: string | null }>;
    fills: Array<{ fill_id: string; order_id: string }>;
  };
  unified_rationale?: {
    satisfied_conditions: string[];
    failed_conditions: string[];
    short_circuited_conditions: string[];
    not_captured_conditions: string[];
    unknown_conditions: string[];
    risk_limit_reasons: Array<{ stage: string; code: string; label_ko: string }>;
    all_reasons?: Array<{ stage: string; code: string; label_ko: string }>;
  } | null;
}

export type LiveOpsGlyphDto = 'ok' | 'off' | 'warn' | 'error' | 'estop' | 'live' | 'unknown';

export interface LiveRosterStatusViewDto {
  glyph: LiveOpsGlyphDto | null;
  state_label: string;
  mode_glyph: LiveOpsGlyphDto | null;
  mode_label: string;
  combined_label: string;
  stop_only: boolean;
  has_row_warning: boolean;
  has_error: boolean;
}

export interface LiveRosterRowDto {
  session: AutomationSessionView;
  strategy_name: string;
  sort_rank: 0 | 1 | 2 | 3 | 4;
  status_view: LiveRosterStatusViewDto;
}

export type GateCellIdDto =
  | 'control_transmission'
  | 'realtime_market'
  | 'order_reconciliation'
  | 'daily_loss'
  | 'daily_notional_open_orders'
  | 'entry_quota';

export interface GateHeadlineDto {
  glyph: LiveOpsGlyphDto;
  text: string;
  text_with_glyph: string;
  reason_count: number;
  reasons: string[];
  raw_reasons: Array<EntryBlockCategory | string>;
  can_enter: boolean;
}

export interface GateCellDto {
  id: GateCellIdDto;
  title: string;
  glyph: LiveOpsGlyphDto | null;
  headline: string;
  detail: string;
  masked_sensitive: boolean;
  raw_value_krw: DecimalString | null;
  raw_limit_krw: DecimalString | null;
  ratio_pct: number | null;
}

export interface GateModelDto {
  headline: GateHeadlineDto;
  cells: GateCellDto[];
  raw_reasons: Array<EntryBlockCategory | string>;
}

export interface ResolvedConditionOutcomeDto {
  status: PolicyConditionOutcome['status'];
  reason: PolicyConditionReason | null;
  label: string;
  detail_label: string;
  tone: 'ok' | 'err' | 'muted' | 'warn';
  is_short_circuited: boolean;
}

export interface ResolvedConditionEvidenceDto {
  text: string;
  sr_text: string;
  kind_label: string;
}

export interface ResolvedConditionRowDto {
  ast_path: string;
  tier: 1 | 2;
  role: PolicyConditionRole;
  role_label: string;
  display_name: string;
  expression: string;
  outcome: ResolvedConditionOutcomeDto;
  evidence: ResolvedConditionEvidenceDto | null;
  raw_trace: PolicyConditionTraceRow;
}

export interface SelectedDecisionBundleDto {
  row: DecisionAnalysisDecisionRow;
  detail: DecisionAnalysisDecisionDetail;
  policy_revision: PolicyRevision | null;
  resolved_conditions: ResolvedConditionRowDto[];
}

/** Whether live orders are being sent. `UNKNOWN` is neither ON nor OFF. */
export type LiveSendStateName = 'ON' | 'OFF' | 'UNKNOWN';

/** The bundle's one live-send answer, with the read it came from. */
export interface LiveSendStatus {
  state: LiveSendStateName;
  /** Why the state is `UNKNOWN` (a code, then text). */
  reason?: string | null;
  /** `LIVE_ORDER_CONTROL`, `TRADING_CONTROL`, or `SESSION_READINESS` (inferred from the session). */
  source?: string | null;
  observed_at_utc?: string | null;
}

export interface LiveOpsBundleResponse {
  server_kst_date: string;
  server_utc_date: string;
  /** True only when `live_send_state` is ON; also false when it is unknown. */
  live_send_enabled: boolean;
  /**
   * Optional only at this boundary: a server older than the UI does not send it, and that reads
   * as unknown, never as off.
   */
  live_send_state?: LiveSendStatus | null;
  /** Optional for the same reason: absent reads as "not known whether the roster is complete". */
  roster_truncated?: boolean | null;
  emergency_latched: boolean;
  trading_control: TradingControlStatus | null;
  live_order_control: LiveOrderControlResponse | null;
  roster: LiveRosterRowDto[];
  active_session: AutomationSessionView | null;
  active_strategy_name: string | null;
  dashboard: AutomationOperationalDashboard | null;
  gate_model: GateModelDto | null;
  orders: AutomationOrderView[];
  fills: AutomationFillView[];
  baseline: AutomationAccountDayBaselineStatus | null;
  decision_totals: DecisionAnalysisOverviewResponse['totals'] | null;
  decisions: DecisionAnalysisDecisionRow[];
  selected_decision: SelectedDecisionBundleDto | null;
}

/* ==================== Upbit Private Read ==================== */

export interface UpbitBalanceItem {
  currency: string;
  balance: DecimalString;
  locked: DecimalString;
  avg_buy_price: DecimalString;
  avg_buy_price_modified?: boolean;
  unit_currency?: string;
}

export interface UpbitAccountBalancesResponse {
  venue: string;
  mode: 'LIVE_HTTP_READ' | 'HERMETIC_MOCK';
  observed_at_utc: UtcTimestamp;
  accounts_count: number;
  balances: UpbitBalanceItem[];
}

export interface UpbitOrderRecord {
  uuid: string;
  identifier?: string | null;
  side: string;
  ord_type: string;
  price?: DecimalString | null;
  state: string;
  market: string;
  created_at?: string;
  volume?: DecimalString | null;
  remaining_volume?: DecimalString | null;
  executed_volume?: DecimalString | null;
  paid_fee?: DecimalString | null;
  locked?: DecimalString | null;
}

export interface UpbitOrdersPage {
  venue: string;
  exchange_read_mode: ExchangeReadMode;
  order_scope: string;
  observed_at_utc: UtcTimestamp;
  page: number | null;
  limit: number;
  returned_count: number;
  records: UpbitOrderRecord[];
  next_page: number | null;
  truncated_reason: string | null;
  snapshot_end_time_utc: UtcTimestamp | null;
  snapshot_digest: ContentHash | null;
}

/* ==================== Storage Maintenance & Delete & OAuth ==================== */

export interface SqliteStorageUsage {
  allocated_bytes: number;
  live_bytes: number;
  reusable_bytes: number;
  wal_bytes: number;
  limit_bytes: number;
  utilization: number | DecimalString | { value?: DecimalString | number };
  main_db_utilization: number | DecimalString | { value?: DecimalString | number };
  effective_db_bytes: number;
  effective_utilization: number | DecimalString | { value?: DecimalString | number };
}

export interface StorageUsage {
  sqlite: SqliteStorageUsage;
  raw_bytes: number;
  sealed_ledger_bytes: number;
  exports_bytes: number;
  managed_backup_bytes: number;
  managed_backup_count: number;
  managed_backup_limit_bytes: number;
  managed_backup_limit_count: number;
  total_managed_bytes: number;
  data_root_utilization: number | DecimalString | { value?: DecimalString | number };
  managed_backup_utilization: number | DecimalString | { value?: DecimalString | number };
}

export interface StorageGrowthSample {
  observed_at_utc: UtcTimestamp;
  database_scope_digest: ContentHash;
  usage: {
    sqlite_allocated_bytes: number;
    sqlite_live_bytes: number;
    sqlite_reusable_bytes: number;
    sqlite_wal_bytes: number;
    sqlite_effective_bytes: number;
    raw_bytes: number;
    sealed_ledger_bytes: number;
    exports_bytes: number;
    managed_backup_bytes: number;
    total_managed_bytes: number;
  };
}

export interface StorageGrowthResult {
  sample: StorageGrowthSample;
  comparison?: {
    earlier_observed_at_utc: UtcTimestamp;
    elapsed_nanoseconds: number;
    total_managed?: { delta_bytes: number; bytes_per_second: number };
    sqlite_effective?: { delta_bytes: number; bytes_per_second: number };
    sqlite_wal?: { delta_bytes: number; bytes_per_second: number };
    raw?: { delta_bytes: number; bytes_per_second: number };
  } | null;
}

export type DeleteResource =
  | { kind: 'policy'; policy_id: string }
  | { kind: 'dataset'; dataset_id: string }
  | { kind: 'job'; job_id: string }
  | { kind: 'run'; run_id: string }
  | { kind: 'evidence_snapshot'; snapshot_id: string }
  | { kind: 'artifact'; artifact_id: string }
  | { kind: 'suite'; suite_id: string }
  | { kind: 'schedule'; schedule_id: string }
  | { kind: 'backup'; backup_id: string }
  | { kind: 'paper_session'; session_id: string };

export interface DeletePreview {
  resource: DeleteResource;
  cascade_required: boolean;
  blockers: Array<{
    class: 'active_job' | 'live_reference' | 'protected_reference';
    reference: string;
    reason: string;
  }>;
  cascade: Array<{ kind: string; count: number; examples: string[] }>;
  retained_shared: Array<{ kind: string; count: number }>;
  reclaimable_file_bytes: number | null;
  exclusive_file_count: number;
  db_row_estimate: number;
  scope_digest: ContentHash;
  expires_at: UtcTimestamp;
  confirmation_token: ContentHash;
  irreversible: boolean;
}

export interface OAuthGrantClientInfo {
  client_id: string;
  client_name?: string | null;
  pinned?: boolean;
  redirect_uris?: string[];
  active_scopes?: string[];
  scopes?: string[];
  scope?: string;
  active_access_tokens?: number;
  active_refresh_tokens?: number;
  persisted_refresh_grants?: number;
  has_active_grant?: boolean;
  latest_refresh_expires_at_utc?: UtcTimestamp | null;
}

export interface OAuthGrantsResponse {
  oauth_enabled?: boolean;
  issuer?: string | null;
  clients: OAuthGrantClientInfo[];
  total_active_access_tokens?: number;
  total_active_refresh_tokens?: number;
  total_persisted_refresh_grants?: number;
}
