import { useCallback, useEffect, useRef, useState } from 'react';
import { formatAge } from '@/components/ui/RelativeTime';
import type { McpDesktopClient } from '@/lib/api';
import { describeAccountReadFailure } from '@/lib/liveops/operatorCommands';

export type AccountReadState =
  | { phase: 'idle' }
  | { phase: 'reading' }
  | { phase: 'ok'; text: string }
  | { phase: 'failed'; text: string };

/**
 * One fresh venue account read for the active session, then a refetch of the bundle that carries
 * the stored read. A refetch alone only re-reads what is stored, which is old when no session is
 * running. The result belongs to the session it was taken for: a switch or a later click drops it.
 */
export function useAccountRead(
  client: McpDesktopClient | null,
  sessionId: string | null,
  refetchBundle: () => Promise<unknown>,
  nowMs: () => number = Date.now,
) {
  const [state, setState] = useState<AccountReadState>({ phase: 'idle' });
  const token = useRef(0);
  useEffect(() => {
    token.current += 1;
    setState({ phase: 'idle' });
  }, [sessionId]);
  useEffect(() => () => void (token.current += 1), []);

  const run = useCallback(async () => {
    if (!client || !sessionId) return;
    const mine = (token.current += 1);
    setState({ phase: 'reading' });
    try {
      const read = await client.readAccount({ session_id: sessionId });
      await refetchBundle();
      if (token.current !== mine) return;
      const observed = Date.parse(read.observed_at_utc);
      const age = Number.isNaN(observed) ? null : Math.max(0, Math.floor((nowMs() - observed) / 1000));
      setState({
        phase: 'ok',
        text: `계좌를 새로 읽었습니다 · ${age === null ? '읽은 시각 미확인' : `읽은 지 ${formatAge(age)}`}`,
      });
    } catch (error) {
      if (token.current === mine) setState({ phase: 'failed', text: describeAccountReadFailure(error) });
    }
  }, [client, sessionId, refetchBundle, nowMs]);

  return { state, run };
}
