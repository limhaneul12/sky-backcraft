import { queryOptions, type QueryClient } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type {
  AutomationSessionView,
  LiveOpsBundleResponse,
  LiveOrderControlResponse,
  PolicyRevision,
  PolicyRevisionRef,
  TradingControlStatus,
} from '@/lib/contracts';

export const LIVEOPS_SHARED_REFETCH_INTERVAL_MS = 15_000;
export const LIVEOPS_SHARED_STALE_TIME_MS = 5_000;
export const POLICY_REVISION_STALE_TIME_MS = 60 * 60 * 1_000;

export const SESSION_LIST_QUERY_PREFIX = ['automation-sessions'] as const;
export const TRADING_CONTROL_STATUS_QUERY_PREFIX = ['trading-control-status'] as const;
export const LIVE_ORDER_CONTROL_STATUS_QUERY_PREFIX = ['live-order-control-status'] as const;
export const POLICY_REVISION_QUERY_PREFIX = ['policy-revision'] as const;
export const LIVE_OPS_BUNDLE_QUERY_PREFIX = ['live-ops-bundle'] as const;

/**
 * After any change to the send switch or trading control: re-reads the control statuses, the
 * session list and the live-ops bundle together, so a screen never keeps an older answer for up to
 * a poll interval while another has already moved.
 */
export async function invalidateControlReads(queryClient: QueryClient): Promise<void> {
  await Promise.all(
    [
      LIVE_OPS_BUNDLE_QUERY_PREFIX,
      SESSION_LIST_QUERY_PREFIX,
      TRADING_CONTROL_STATUS_QUERY_PREFIX,
      LIVE_ORDER_CONTROL_STATUS_QUERY_PREFIX,
    ].map((queryKey) => queryClient.invalidateQueries({ queryKey })),
  );
}

export function sessionListQueryKey(client: McpDesktopClient | null | undefined) {
  return [...SESSION_LIST_QUERY_PREFIX, client?.getBaseUrl() ?? null] as const;
}

export function tradingControlStatusQueryKey(client: McpDesktopClient | null | undefined) {
  return [...TRADING_CONTROL_STATUS_QUERY_PREFIX, client?.getBaseUrl() ?? null] as const;
}

export function liveOrderControlStatusQueryKey(client: McpDesktopClient | null | undefined) {
  return [...LIVE_ORDER_CONTROL_STATUS_QUERY_PREFIX, client?.getBaseUrl() ?? null] as const;
}

export function policyRevisionQueryKey(
  client: McpDesktopClient | null | undefined,
  reference: PolicyRevisionRef | null | undefined,
) {
  return [
    ...POLICY_REVISION_QUERY_PREFIX,
    client?.getBaseUrl() ?? null,
    reference?.policy_id ?? null,
    reference?.revision_id ?? null,
    reference?.definition_digest ?? null,
  ] as const;
}

export interface SharedLiveOpsQueryOptions {
  enabled?: boolean;
}

function requireDesktopClient(client: McpDesktopClient | null | undefined): McpDesktopClient {
  if (!client) {
    throw new Error('Desktop client unavailable');
  }
  return client;
}

export function sessionListQuery(
  client: McpDesktopClient | null | undefined,
  options?: SharedLiveOpsQueryOptions & { limit?: number },
) {
  const limit = options?.limit ?? 50;
  const enabled = Boolean(client) && (options?.enabled ?? true);
  return queryOptions<{
    items: AutomationSessionView[];
    returned_count: number;
    total_count: number;
  }>({
    queryKey: sessionListQueryKey(client),
    queryFn: ({ signal }) => requireDesktopClient(client).automationSessionList(0, limit, signal),
    enabled,
    staleTime: LIVEOPS_SHARED_STALE_TIME_MS,
    refetchInterval: enabled ? LIVEOPS_SHARED_REFETCH_INTERVAL_MS : false,
    refetchOnWindowFocus: true,
    retry: false,
  });
}

export function tradingControlStatusQuery(
  client: McpDesktopClient | null | undefined,
  options?: SharedLiveOpsQueryOptions,
) {
  const enabled = Boolean(client) && (options?.enabled ?? true);
  return queryOptions<TradingControlStatus>({
    queryKey: tradingControlStatusQueryKey(client),
    queryFn: ({ signal }) => requireDesktopClient(client).tradingControl({ action: 'status' }, signal),
    enabled,
    staleTime: LIVEOPS_SHARED_STALE_TIME_MS,
    refetchInterval: enabled ? LIVEOPS_SHARED_REFETCH_INTERVAL_MS : false,
    refetchOnWindowFocus: true,
    retry: false,
  });
}

export function liveOrderControlStatusQuery(
  client: McpDesktopClient | null | undefined,
  options?: SharedLiveOpsQueryOptions,
) {
  const enabled = Boolean(client) && (options?.enabled ?? true);
  return queryOptions<LiveOrderControlResponse>({
    queryKey: liveOrderControlStatusQueryKey(client),
    queryFn: ({ signal }) => requireDesktopClient(client).liveOrderControl({ action: 'status' }, signal),
    enabled,
    staleTime: LIVEOPS_SHARED_STALE_TIME_MS,
    refetchInterval: enabled ? LIVEOPS_SHARED_REFETCH_INTERVAL_MS : false,
    refetchOnWindowFocus: true,
    retry: false,
  });
}

export function policyRevisionQuery(
  client: McpDesktopClient | null | undefined,
  reference: PolicyRevisionRef | null | undefined,
  options?: SharedLiveOpsQueryOptions,
) {
  const enabled = Boolean(client) && Boolean(reference) && (options?.enabled ?? true);
  return queryOptions<PolicyRevision>({
    queryKey: policyRevisionQueryKey(client, reference),
    queryFn: ({ signal }) => {
      const activeClient = requireDesktopClient(client);
      if (!reference) {
        throw new Error('Policy revision reference unavailable');
      }
      return activeClient.policyQueryGet(reference, signal);
    },
    enabled,
    staleTime: POLICY_REVISION_STALE_TIME_MS,
    refetchOnWindowFocus: false,
    retry: false,
  });
}

export interface LiveOpsBundleQueryParams {
  selectedSessionId?: string | null;
  kstDate?: string | null;
  selectedIntentId?: string | null;
}

export function liveOpsBundleQueryKey(
  client: McpDesktopClient | null | undefined,
  params: LiveOpsBundleQueryParams = {},
) {
  return [
    ...LIVE_OPS_BUNDLE_QUERY_PREFIX,
    client?.getBaseUrl() ?? null,
    params.selectedSessionId ?? null,
    params.kstDate ?? null,
    params.selectedIntentId ?? null,
  ] as const;
}

export function liveOpsBundleQuery(
  client: McpDesktopClient | null | undefined,
  params: LiveOpsBundleQueryParams = {},
  options?: SharedLiveOpsQueryOptions,
) {
  const enabled = Boolean(client) && (options?.enabled ?? true);
  return queryOptions<LiveOpsBundleResponse>({
    queryKey: liveOpsBundleQueryKey(client, params),
    queryFn: ({ signal }) =>
      requireDesktopClient(client).fetchLiveOpsBundle(
        {
          selected_session_id: params.selectedSessionId ?? null,
          kst_date: params.kstDate ?? null,
          selected_intent_id: params.selectedIntentId ?? null,
        },
        signal,
      ),
    enabled,
    staleTime: LIVEOPS_SHARED_STALE_TIME_MS,
    refetchInterval: enabled ? LIVEOPS_SHARED_REFETCH_INTERVAL_MS : false,
    refetchOnWindowFocus: true,
    retry: false,
  });
}
