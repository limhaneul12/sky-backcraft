import { RefreshCw } from 'lucide-react';
import { useNow } from '@/components/ui/RelativeTime';

/** Restart of the account stream. While the server's cooldown runs it is disabled and counts down. */
export function RestartButton({
  disabled,
  restarting,
  cooldownUntilMs,
  onClick,
  className,
}: {
  disabled: boolean;
  restarting: boolean;
  cooldownUntilMs: number | null;
  onClick: () => void;
  className: string;
}) {
  const now = useNow();
  const waitSeconds = cooldownUntilMs === null ? 0 : Math.ceil((cooldownUntilMs - now) / 1000);
  const cooling = waitSeconds > 0;
  return (
    <button type="button" disabled={disabled || cooling} onClick={onClick} className={className}>
      <RefreshCw className={`w-3 h-3 ${restarting ? 'animate-spin' : ''}`} strokeWidth={1.6} />
      <span>계좌 연결 재시작</span>
      {cooling ? <span className="num text-[var(--muted-foreground)]">· {waitSeconds}초 뒤 가능</span> : null}
    </button>
  );
}
