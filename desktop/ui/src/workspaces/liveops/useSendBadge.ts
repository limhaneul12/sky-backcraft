import { useEffect, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import type { ControlSnapshot } from '@/components/GlobalAuthorityBanner';
import type { LiveOpsBundleResponse } from '@/lib/contracts';
import type { ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import { LIVEOPS_SHARED_REFETCH_INTERVAL_MS, invalidateControlReads } from '@/lib/liveops/queries';
import {
  bundleSendReading,
  deriveSendBadge,
  sendReadsDisagree,
  shellSendReading,
  type SendBadge,
} from '@/lib/liveops/sendState';

/**
 * The resolved live-send state of the LIVE screen, from the bundle's one answer and the shell's own
 * control read. Right after a change the two are read at different moments, so a difference is
 * first treated as ambient ("확인 중") while both are read again, once: it becomes a disagreement
 * only if it survives a read taken after it was first seen. The wait is bounded by one poll
 * interval, so a failed re-read cannot leave the badge on "확인 중" for good.
 */
export function useSendBadge(input: {
  bundle: LiveOpsBundleResponse | null;
  bundleFreshness: ControlFreshnessView;
  bundleReceivedAtMs: number | null;
  bundleFetching: boolean;
  bundleFailed: boolean;
  shell: ControlSnapshot;
  nowMs: number;
}): SendBadge {
  const { bundle, bundleFreshness, bundleReceivedAtMs, bundleFetching, bundleFailed, shell, nowMs } = input;
  const queryClient = useQueryClient();

  const bundleReading = bundleSendReading(bundle, bundleFreshness, bundleReceivedAtMs);
  const shellReading = shellSendReading(shell);
  const disagrees = sendReadsDisagree(bundleReading, shellReading);

  const [since, setSince] = useState<number | null>(null);
  const requested = useRef(false);
  useEffect(() => {
    if (disagrees) {
      // Taken before the re-read starts, so a read that finishes after it counts as "since".
      const seenAt = Date.now();
      setSince((prev) => prev ?? seenAt);
      if (!requested.current) {
        requested.current = true;
        void invalidateControlReads(queryClient);
      }
    } else {
      setSince(null);
      requested.current = false;
    }
  }, [disagrees, queryClient]);

  const shellFetching = shell.sendFreshness.kind === 'REVALIDATING';
  const readAgain =
    since !== null &&
    bundleReceivedAtMs !== null &&
    bundleReceivedAtMs >= since &&
    shell.sendConfirmedAtMs !== null &&
    shell.sendConfirmedAtMs >= since;
  const settled =
    since !== null &&
    ((readAgain && !bundleFetching && !shellFetching) ||
      nowMs - since > LIVEOPS_SHARED_REFETCH_INTERVAL_MS ||
      bundleFailed ||
      shell.sendFreshness.kind === 'FAILED');

  return deriveSendBadge({
    latched: bundle?.emergency_latched === true || shell.emergencyLatched,
    bundle: bundleReading,
    shell: shellReading,
    nowMs,
    reconciling: disagrees && !settled,
  });
}
