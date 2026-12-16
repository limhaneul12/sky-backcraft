import type { AutomationSessionMode } from './automation-session';
import type { ContentHash, DecimalString, UtcTimestamp } from './common';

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
