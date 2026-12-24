import type { CandleInterval, ContentHash, DecimalString, UtcTimestamp } from './common';
import type { PolicyRevisionRef } from './policy';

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
/** A KRW-only deposit the server acknowledged on its own (`SYSTEM_AUTO_KRW_INFLOW`). */
export interface AutomationAutoAcknowledgedDeposit {
  amount_krw: DecimalString;
  /** When the venue read that showed the deposit was observed. */
  observed_at_utc: UtcTimestamp;
}

export interface AutomationExternalAccountFlowProjection {
  acknowledged_flow_krw: DecimalString;
  acknowledged_deposits_krw: DecimalString;
  acknowledged_withdrawals_krw: DecimalString;
  acknowledgement_count: number;
  adjusted_reference_equity_krw: DecimalString | null;
  unexplained?: AutomationUnexplainedAccountFlow | null;
  /** Latest server-side auto acknowledgement; absent when none. */
  last_auto_acknowledgement?: AutomationAutoAcknowledgedDeposit;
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
  /** Present only with an explicit durable allocation record; absent means unallocated, not zero. */
  capital_allocation?: Record<string, unknown> | null;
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

export type AutomationApprovalEvidenceStatus =
  | 'VERIFIED_LOCAL'
  | 'EXTERNAL_REFERENCE'
  | 'NOT_PROVIDED';

export interface AutomationApprovalLocalEvidenceVerification {
  policy_revision: AutomationApprovalEvidenceStatus;
  dataset: AutomationApprovalEvidenceStatus;
  in_sample_run: AutomationApprovalEvidenceStatus;
  out_of_sample_run: AutomationApprovalEvidenceStatus;
  research_suite: AutomationApprovalEvidenceStatus;
  paper_session: AutomationApprovalEvidenceStatus;
}

export interface AutomationAdoptionApprovalInput {
  approval_id: string;
  account_identity: string;
  mode: AutomationSessionMode;
  policy_ref: PolicyRevisionRef;
  dataset_id: string;
  dataset_semantic_digest: ContentHash;
  market: string;
  decision_interval: CandleInterval;
  cost_assumptions_digest: ContentHash;
  fee_bps: number;
  slippage_bps: number;
  approved_capital_krw: DecimalString;
  warmup_bars: number;
  approved_active_from?: UtcTimestamp | null;
  approved_active_until?: UtcTimestamp | null;
  hard_stop_loss_bps?: number | null;
  reentry_cooldown_bars?: number | null;
  approved_risk: AutomationRiskPolicy;
  acceptance_criteria_digest: ContentHash;
  criteria_frozen_at_utc: UtcTimestamp;
  evaluation_completed_at_utc: UtcTimestamp;
  in_sample_run_id: string;
  out_of_sample_run_id?: string | null;
  research_suite_id?: string | null;
  paper_session_id?: string | null;
  valid_from_utc: UtcTimestamp;
  valid_until_utc: UtcTimestamp;
  review_note?: string | null;
}

export interface AutomationRejectedAdoptionRequestItem {
  request_id: string;
  approval_id: string;
  account_identity: string;
  created_at_utc: UtcTimestamp;
  reason: string;
  reason_code?: string | null;
  require_local_evidence: boolean;
  approval: AutomationAdoptionApprovalInput;
  local_evidence: AutomationApprovalLocalEvidenceVerification;
  max_stop_loss_krw?: DecimalString | null;
}

export interface AutomationRejectedAdoptionRequestPage {
  items: AutomationRejectedAdoptionRequestItem[];
  returned_count: number;
  total_count: number;
  next_cursor: number | null;
  next_offset?: number | null;
}

export interface AutomationAccountCapitalCapView {
  account_identity: string;
  mode: AutomationSessionMode;
  max_account_capital_krw: DecimalString;
  max_account_order_notional_krw: DecimalString;
  max_account_daily_notional_krw: DecimalString;
  max_account_asset_exposure_krw: DecimalString;
  max_account_daily_loss_krw: DecimalString;
  account_held_funds_krw: DecimalString;
  version: number;
  updated_at_utc: UtcTimestamp;
  request_id: string;
  operator_note?: string | null;
}

export interface AutomationAccountCapitalSummaryView {
  account_identity: string;
  mode: AutomationSessionMode;
  account_cap?: AutomationAccountCapitalCapView | null;
  total_active_allocated_krw: DecimalString;
  total_active_strategy_held_funds_krw: DecimalString;
  remaining_allocatable_cap_krw?: DecimalString | null;
  account_quote_free_krw?: DecimalString | null;
  account_quote_exchange_locked_krw?: DecimalString | null;
  account_local_reserved_quote_krw: DecimalString;
  account_tradable_free_quote_krw?: DecimalString | null;
  observed_at_utc: UtcTimestamp;
}

export interface AutomationCapitalWriteResponse {
  receipt: {
    request_id: string;
    action: string;
    outcome: string;
    version: number;
    observed_at_utc: UtcTimestamp;
    reason?: string | null;
  };
  account_cap?: AutomationAccountCapitalCapView | null;
}

export interface AutomationAdoptionWriteResponse {
  receipt: {
    request_id: string;
    action: string;
    outcome: string;
    observed_at_utc: UtcTimestamp;
    reason?: string | null;
  };
  approval?: Record<string, unknown> | null;
}
