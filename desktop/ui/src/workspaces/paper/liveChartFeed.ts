import { useQuery } from '@tanstack/react-query';
import type { MarketMicrostructureSnapshotDto } from '@/lib/api';
import {
  buildMicrostructureQueryParams,
  isMarketMicrostructureSnapshot,
} from '@/components/microstructure/microstructureModel';
import { useWorkbench } from '@/state/workbench';

/** The order book panel's default depth: the same key lets the panel and this feed share one request. */
const PANEL_LEVEL_DEPTH = 15;

/** Newest trade price in a microstructure snapshot, or null when the tape is empty (never 0). */
export function latestTradePrice(snapshot: MarketMicrostructureSnapshotDto | null | undefined): string | null {
  return latestTrade(snapshot)?.price ?? null;
}

function latestTrade(snapshot: MarketMicrostructureSnapshotDto | null | undefined): { at: number; price: string } | null {
  let best: { at: number; seq: number; price: string } | null = null;
  for (const trade of snapshot?.recent_trades ?? []) {
    const at = Date.parse(trade.trade_at_utc);
    if (Number.isNaN(at)) continue;
    if (best === null || at > best.at || (at === best.at && trade.sequential_id > best.seq)) {
      best = { at, seq: trade.sequential_id, price: trade.trade_price };
    }
  }
  return best;
}

/**
 * Last traded price of one market from the `market-microstructure` read that the order book panel
 * already makes (same key, so one request). Completed candles are what the chart reads; this is the
 * only value that moves between them. `enabled` is false for a stopped session.
 */
export function useLastTradePrice(market: string | null, enabled: boolean, refetchMs = 2_000) {
  const { client } = useWorkbench();
  const baseUrl = client?.getBaseUrl() ?? null;
  const query = useQuery<MarketMicrostructureSnapshotDto>({
    queryKey: ['market-microstructure', baseUrl, market, PANEL_LEVEL_DEPTH, null],
    queryFn: async ({ signal }) => {
      if (!client || !market) throw new Error('호가·체결 클라이언트가 연결되어 있지 않습니다.');
      const result: unknown = await client.fetchMarketMicrostructure(
        buildMicrostructureQueryParams(market, PANEL_LEVEL_DEPTH, undefined),
        signal,
      );
      if (!isMarketMicrostructureSnapshot(result)) throw new Error('호가·체결 응답 형식이 예상 계약과 일치하지 않습니다.');
      return result;
    },
    enabled: Boolean(client && market && enabled),
    staleTime: 1_000,
    retry: false,
    // TanStack already skips interval fetches while the window is unfocused.
    refetchInterval: refetchMs,
  });
  // The query may still hold a snapshot the order book panel read: a session that is not running
  // draws no line from it. A failed refetch keeps the old snapshot in `data`; it is not drawn either.
  // The current price is the last traded price however old; the legend states its age.
  const latest = enabled && !query.isError ? latestTrade(query.data) : null;
  const missing = enabled && Boolean(market) && (query.isError || (query.data !== undefined && latest === null));
  return {
    price: latest?.price ?? null,
    /** When that trade happened, epoch ms. */
    tradeAtMs: latest?.at ?? null,
    /** Why no current-price line is drawn, when the session should have one. */
    note: missing ? '현재가를 받지 못해 현재가 선을 그리지 않았습니다.' : null,
  };
}
