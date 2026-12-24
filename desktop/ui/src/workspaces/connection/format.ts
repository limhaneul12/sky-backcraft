import { formatAge } from '@/components/ui/RelativeTime';
import { formatClock } from '@/lib/decimal';

export function formatDurationMs(ms: number | null | undefined): string {
  if (ms === null || ms === undefined) return '—';
  if (ms >= 1000) return `${(ms / 1000).toFixed(2)}초`;
  return `${ms}ms`;
}

export function formatAgeFromUtc(iso: string | null | undefined): { text: string; fresh: boolean } {
  if (!iso) return { text: '수신 전', fresh: false };
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return { text: formatClock(iso), fresh: false };
  const diffSec = Math.max(0, (Date.now() - ms) / 1000);
  // Round once and branch on what is printed, so 59.6 s is "1분 0초", never "60초".
  const tenths = Math.round(diffSec * 10) / 10;
  if (tenths < 15) return { text: `${tenths.toFixed(1)}초 전`, fresh: true };
  const total = Math.round(diffSec);
  if (total < 60) return { text: `${total}초 전`, fresh: true };
  if (total < 3600) return { text: `${Math.floor(total / 60)}분 ${total % 60}초 전`, fresh: false };
  return { text: `${formatClock(iso)} (${formatAge(total)})`, fresh: false };
}
