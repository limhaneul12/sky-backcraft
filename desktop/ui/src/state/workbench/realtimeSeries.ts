import type {
  RealtimeConnectionState,
  RealtimeStatus,
  RealtimeThroughputSample,
} from '@/lib/contracts';

/**
 * Single source of truth for realtime channel disconnection:
 * ERROR | STALE | RECOVERING are disconnected; IDLE is NOT disconnected.
 */
export function isRealtimeChannelDisconnected(
  state: RealtimeConnectionState | string | null | undefined,
): boolean {
  return state === 'ERROR' || state === 'STALE' || state === 'RECOVERING';
}

export function isRealtimeStatusDisconnected(status: RealtimeStatus | null | undefined): boolean {
  if (!status) return false;
  return (
    isRealtimeChannelDisconnected(status.market.state) ||
    isRealtimeChannelDisconnected(status.private.state)
  );
}

export interface ThroughputBucket {
  atUtc: string;
  eventsPerMin: number;
  disconnected: boolean;
}

export function areThroughputBucketsEqual(a: ThroughputBucket[], b: ThroughputBucket[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    const left = a[i];
    const right = b[i];
    if (
      !left ||
      !right ||
      left.atUtc !== right.atUtc ||
      left.eventsPerMin !== right.eventsPerMin ||
      left.disconnected !== right.disconnected
    ) {
      return false;
    }
  }
  return true;
}

/**
 * Derives up to 30 ordered throughput samples from backend `throughput_history`
 * across market & private feeds (merging events/min and disconnect flags by timestamp).
 * Returns null when backend history is not populated on the status payload.
 */
export function deriveThroughputSeriesFromStatus(
  status: RealtimeStatus | null | undefined,
): ThroughputBucket[] | null {
  if (!status) return null;
  const marketHistory = status.market.throughput_history ?? [];
  const privateHistory = status.private.throughput_history ?? [];
  if (marketHistory.length === 0 && privateHistory.length === 0) {
    return null;
  }
  const byTimestamp = new Map<string, ThroughputBucket>();
  const addSamples = (samples: RealtimeThroughputSample[]) => {
    for (const sample of samples) {
      const existing = byTimestamp.get(sample.at_utc);
      if (existing) {
        existing.eventsPerMin += sample.events_per_min;
        existing.disconnected = existing.disconnected || sample.disconnected;
      } else {
        byTimestamp.set(sample.at_utc, {
          atUtc: sample.at_utc,
          eventsPerMin: sample.events_per_min,
          disconnected: sample.disconnected,
        });
      }
    }
  };
  addSamples(marketHistory);
  addSamples(privateHistory);
  return Array.from(byTimestamp.values())
    .sort((a, b) => a.atUtc.localeCompare(b.atUtc))
    .slice(-30);
}

/**
 * Each feed's own throughput samples, newest 30, with that feed's own `disconnected` flag.
 * Nothing is summed or OR-ed across feeds. Returns null when neither feed reports a history.
 */
export function deriveThroughputBucketsByFeed(
  status: RealtimeStatus | null | undefined,
): { market: ThroughputBucket[]; account: ThroughputBucket[] } | null {
  if (!status) return null;
  const toBuckets = (samples: RealtimeThroughputSample[] | undefined): ThroughputBucket[] =>
    [...(samples ?? [])]
      .sort((a, b) => a.at_utc.localeCompare(b.at_utc))
      .slice(-30)
      .map((sample) => ({
        atUtc: sample.at_utc,
        eventsPerMin: sample.events_per_min,
        disconnected: sample.disconnected,
      }));
  const market = toBuckets(status.market.throughput_history);
  const account = toBuckets(status.private.throughput_history);
  return market.length === 0 && account.length === 0 ? null : { market, account };
}

export const REALTIME_FALLBACK_POLL_MS = 10_000;
