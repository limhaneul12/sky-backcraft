import { useQuery } from '@tanstack/react-query';
import type { PaperOverviewResponse, PaperSessionView } from '@/lib/contracts';
import { McpToolError, type McpDesktopClient } from '@/lib/api';
import { fallbackOverviewFromSessions } from './paperModel';

export function usePaperOverview(client: McpDesktopClient | null) {
  return useQuery<PaperOverviewResponse>({
    queryKey: ['paper-sessions', client?.getBaseUrl()],
    queryFn: async ({ signal }) => {
      if (!client) {
        throw new Error('MCP client unavailable');
      }
      try {
        const overview = await client.fetchPaperOverview(signal);
        if (overview && Array.isArray(overview.sessions) && overview.ws_banner) {
          return overview;
        }
        throw new McpToolError('Paper overview unavailable', {
          code: 'DESKTOP_HTTP_ERROR',
          httpStatus: 404,
        });
      } catch (err) {
        if (err instanceof McpToolError && err.httpStatus === 404) {
          const raw = await client.paperSessionQuery(
            { action: 'list', cursor: null, limit: 50 },
            signal,
          );
          const items =
            raw && 'items' in raw && Array.isArray(raw.items)
              ? (raw.items as PaperSessionView[])
              : [];
          return fallbackOverviewFromSessions(items);
        }
        throw err;
      }
    },
    enabled: Boolean(client),
    retry: false,
    // Fallback: the realtime status stream carries feed health only, not session changes.
    refetchInterval: 30_000,
    refetchOnWindowFocus: true,
  });
}
