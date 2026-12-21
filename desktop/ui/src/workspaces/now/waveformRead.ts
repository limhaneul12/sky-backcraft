import { formatAge } from '@/components/ui/RelativeTime';

// One 5-minute bucket: the curve cannot change sooner, and the read scans stored JSON on the
// single database thread that live order writes also use.
export const WAVEFORM_REFRESH_MS = 300_000;

/** The KST calendar day of an instant. */
export const kstDay = (iso: string) => new Date(Date.parse(iso) + 9 * 3_600_000).toISOString().slice(0, 10);

/** Today in KST from the clock, never from the held answer: a held answer from yesterday must not call itself today. */
export const todayKstAt = (nowMs: number) => kstDay(new Date(nowMs).toISOString());

/** When the last read failed and an older answer is still held, the sentence that marks it old; otherwise `null`. */
export function heldStaleText(read: { isError: boolean; dataUpdatedAt: number }, hasData: boolean, nowMs: number): string | null {
  if (!read.isError || !hasData) return null;
  const age = read.dataUpdatedAt > 0 ? ` ${formatAge(Math.max(0, Math.floor((nowMs - read.dataUpdatedAt) / 1000)))}` : '';
  return `새로 읽지 못해${age} 값입니다`;
}
