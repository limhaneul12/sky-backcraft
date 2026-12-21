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
  if (diffSec < 15) return { text: `${diffSec.toFixed(1)}초 전`, fresh: true };
  if (diffSec < 60) return { text: `${Math.round(diffSec)}초 전`, fresh: true };
  if (diffSec < 3600) return { text: `${Math.floor(diffSec / 60)}분 ${Math.round(diffSec % 60)}초 전`, fresh: false };
  return { text: `${formatClock(iso)} (${formatAge(Math.floor(diffSec))})`, fresh: false };
}
