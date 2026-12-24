import { useCallback, useRef, useState } from 'react';
import type { RealtimeStatus } from '@/lib/contracts';
import {
  areThroughputBucketsEqual,
  deriveThroughputSeriesFromStatus,
  isRealtimeStatusDisconnected,
  type ThroughputBucket,
} from './realtimeSeries';

/** The last realtime status and the throughput series built from it, fed by the stream or its polling fallback. */
export function useRealtimeObservation(initialRealtimeStatus: RealtimeStatus | null) {
  const [realtimeStatus, setRealtimeStatus] = useState<RealtimeStatus | null>(initialRealtimeStatus);
  const [throughputSeries, setThroughputSeries] = useState<ThroughputBucket[]>(() =>
    deriveThroughputSeriesFromStatus(initialRealtimeStatus) ?? [],
  );
  const lastRealtimeStatusRef = useRef<RealtimeStatus | null>(initialRealtimeStatus);

  const recordRealtimeObservation = useCallback((status: RealtimeStatus) => {
    const prevStatus = lastRealtimeStatusRef.current;
    const sameObservation =
      prevStatus !== null &&
      prevStatus.observed_at_utc === status.observed_at_utc &&
      prevStatus.market.state === status.market.state &&
      prevStatus.private.state === status.private.state;
    lastRealtimeStatusRef.current = status;

    setRealtimeStatus((prev) =>
      sameObservation && prev !== null && JSON.stringify(prev) === JSON.stringify(status)
        ? prev
        : status,
    );

    const backendSeries = deriveThroughputSeriesFromStatus(status);
    if (backendSeries) {
      setThroughputSeries((prev) =>
        areThroughputBucketsEqual(prev, backendSeries) ? prev : backendSeries,
      );
      return;
    }
    if (sameObservation) {
      return;
    }
    const marketEvents60s = status.market.events_last_60s ?? 0;
    const privateEvents60s = status.private.events_last_60s ?? 0;
    const disconnected = isRealtimeStatusDisconnected(status);
    setThroughputSeries((prev) => [
      ...prev.slice(-29),
      {
        atUtc: status.observed_at_utc,
        eventsPerMin: marketEvents60s + privateEvents60s,
        disconnected,
      },
    ]);
  }, []);

  /** Forgets every observation, together with the client they came from. */
  const clearRealtimeObservation = useCallback(() => {
    lastRealtimeStatusRef.current = null;
    setRealtimeStatus(null);
    setThroughputSeries([]);
  }, []);

  return { realtimeStatus, throughputSeries, recordRealtimeObservation, clearRealtimeObservation };
}
