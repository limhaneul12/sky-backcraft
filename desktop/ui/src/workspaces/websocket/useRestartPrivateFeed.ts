import { useEffect, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { McpToolError, type McpDesktopClient } from '@/lib/api';
import type { RealtimeStatus } from '@/lib/contracts';
import { accountFeedView } from '@/lib/connection';

type ToastTone = 'warn' | 'err' | 'ok';

/**
 * The server's restart cooldown names its remaining wait as `retry_after_ms:<n>` (tool error
 * `RATE_LIMITED` or HTTP 429). Null when the error is anything else.
 */
export function restartCooldownMs(err: unknown): number | null {
  if (!(err instanceof McpToolError)) return null;
  const text = `${err.message} ${typeof err.payload === 'string' ? err.payload : JSON.stringify(err.payload ?? '')}`;
  if (!(err.code === 'RATE_LIMITED' || err.httpStatus === 429 || text.includes('RATE_LIMITED'))) return null;
  const match = /retry_after_ms:\s*(\d+)/.exec(text);
  return match ? Number(match[1]) : null;
}

/**
 * Restart of the private (account) stream. Acknowledgement means a new generation has started,
 * not that it is ready; the hook only polls the read endpoint while it is still connecting and
 * never replays the command. Stale read callbacks are fenced by the abort signal.
 */
export function useRestartPrivateFeed({
  client,
  authExpired,
  status,
  pushToast,
}: {
  client: McpDesktopClient | null;
  authExpired: boolean;
  status: RealtimeStatus | null;
  pushToast: (message: string, tone: ToastTone) => void;
}) {
  const queryClient = useQueryClient();
  const restartRef = useRef<AbortController | null>(null);
  const [restartProgress, setRestartProgress] = useState<string | null>(null);
  // Epoch ms until which the server refuses another restart; the button counts it down.
  const [cooldownUntilMs, setCooldownUntilMs] = useState<number | null>(null);

  useEffect(() => {
    setRestartProgress(null);
    setCooldownUntilMs(null);
    return () => {
      restartRef.current?.abort();
      restartRef.current = null;
    };
  }, [client, authExpired]);

  const latestStatus = useRef(status);
  useEffect(() => { latestStatus.current = status; }, [status]);

  const restart = async () => {
    if (!client || authExpired || restartRef.current) return;
    const controller = new AbortController();
    restartRef.current = controller;
    const { signal } = controller;
    setRestartProgress('계좌 연결 재시작을 요청하고 있습니다.');
    const finish = (message: string, tone: ToastTone) => {
      if (signal.aborted) return;
      controller.abort();
      restartRef.current = null;
      setRestartProgress(null);
      pushToast(message, tone);
    };
    const timeout = window.setTimeout(() => {
      finish('계좌 연결 재시작 결과를 확인하지 못했습니다. 즉시 갱신으로 상태를 확인하십시오.', 'warn');
    }, 15_000);
    let nextRead: number | undefined;
    signal.addEventListener('abort', () => {
      window.clearTimeout(timeout);
      window.clearTimeout(nextRead);
    }, { once: true });

    const verify = async () => {
      try {
        const fresh = await client.realtimeStatus(signal);
        if (signal.aborted) return;
        const observed = Date.parse(fresh.observed_at_utc);
        const latest = latestStatus.current;
        if (
          Number.isFinite(observed) &&
          (!status || observed > Date.parse(status.observed_at_utc)) &&
          (!latest || observed >= Date.parse(latest.observed_at_utc))
        ) {
          const displayed = queryClient.setQueryData<RealtimeStatus>(['realtime-status', client.getBaseUrl()], (old) =>
            old && Date.parse(old.observed_at_utc) > observed ? old : fresh,
          );
          if (displayed && Date.parse(displayed.observed_at_utc) > observed) {
            nextRead = window.setTimeout(() => void verify(), 1_000);
            return;
          }
          const current = fresh.private;
          if (current.state === 'READY') {
            finish('계좌 연결이 정상입니다.', 'ok');
            return;
          }
          if (current.state === 'ERROR') {
            finish(accountFeedView(current.state, current.failure_code).hint ? '업비트 계좌 인증에 실패했습니다.' : '계좌 연결에 실패했습니다.', 'err');
            return;
          }
          if (current.state !== 'CONNECTING' && current.state !== 'RECOVERING') {
            finish('계좌 연결이 준비되지 않았습니다. 연결 상태를 확인하십시오.', 'warn');
            return;
          }
          setRestartProgress('재시작 요청 접수 · 계좌 연결을 확인하고 있습니다.');
        }
        nextRead = window.setTimeout(() => void verify(), 1_000);
      } catch {
        finish('재시작 요청은 접수됐지만 계좌 연결 상태를 확인하지 못했습니다.', 'warn');
      }
    };
    try {
      const receipt = await client.realtimePrivateRestart(signal);
      if (signal.aborted) return;
      if (receipt?.accepted !== true) {
        finish(receipt?.accepted === false ? '계좌 연결 재시작이 거절됐습니다.' : '계좌 연결 재시작 접수 여부를 확인하지 못했습니다.', 'err');
        return;
      }
      setRestartProgress('재시작 요청 접수 · 계좌 연결 상태 조회 중');
      await verify();
    } catch (err) {
      const cooldown = restartCooldownMs(err);
      if (cooldown !== null) {
        // A refused restart started nothing: wait it out instead of reporting a failure.
        if (signal.aborted) return;
        controller.abort();
        restartRef.current = null;
        setRestartProgress(null);
        setCooldownUntilMs(Date.now() + cooldown);
      } else if (err instanceof McpToolError && err.code === 'TOOL_ERROR') {
        finish('계좌 연결 재시작이 거절됐습니다. 계좌 설정과 서버 상태를 확인하십시오.', 'err');
      } else {
        finish('계좌 연결 재시작 접수 여부를 확인하지 못했습니다. 즉시 갱신으로 상태를 확인하십시오.', 'warn');
      }
    }
  };

  return { restart, restartProgress, restarting: restartProgress !== null, cooldownUntilMs };
}
