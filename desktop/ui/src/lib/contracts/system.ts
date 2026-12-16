import type { ContentHash, DecimalString, UtcTimestamp } from './common';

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
