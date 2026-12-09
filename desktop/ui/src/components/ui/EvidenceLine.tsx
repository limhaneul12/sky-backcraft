import { Fragment } from 'react';
import { formatClock, formatUtcDetail } from '@/lib/decimal';
import { formatAge, useNow } from './RelativeTime';
import { StatusGlyph } from './StatusGlyph';

export interface EvidenceField {
  label: string;
  /** Missing values render as "—" with the title "미수신", never as an empty string or zero. */
  value?: string | null;
  /** An instant: shown in KST with UTC on hover. `null` means the projection did not supply it. */
  at?: string | null;
  /** Append the age of `at` ("1분 전") after the clock. */
  age?: boolean;
  /** Full value for hover when `value` is shortened. */
  title?: string;
  /** Render the value in the tabular mono face (ids, revisions, digests). */
  mono?: boolean;
  /** Set by the line itself for a declared clock that has no value. */
  missing?: boolean;
}

/**
 * One caption line that carries provenance under a result region: which run, model and
 * policy revision produced it, and the observed and received clocks in the operator's zone
 * (KST). UTC is in the hover text. A clock the screen declares (a field with `at`, or
 * `observedAt` / `receivedAt`) always renders: when the projection has no value it reads
 * "기록 없음". Only a clock the screen did not declare (`undefined`) is omitted.
 */
export function EvidenceLine({
  fields = [],
  observedAt,
  receivedAt,
  stale = false,
  className = '',
}: {
  fields?: readonly EvidenceField[];
  observedAt?: string | null;
  receivedAt?: string | null;
  /** The shown value is the last known one, not a fresh read. */
  stale?: boolean;
  className?: string;
}) {
  const now = useNow();
  const items: EvidenceField[] = [...fields];
  if (observedAt !== undefined) items.push({ label: '관측', at: observedAt, mono: true });
  if (receivedAt !== undefined) items.push({ label: '수신', at: receivedAt, mono: true });
  // A declared clock with no value says so; order is kept. (An id field with no value shows "—".)
  const shown = items.map((item): EvidenceField => {
      if (item.at === null) return { ...item, value: '기록 없음', title: '미수신', missing: true };
      if (item.at === undefined) return item;
      const ms = Date.parse(item.at);
      const age = item.age && !Number.isNaN(ms) ? formatAge(Math.max(0, Math.floor((now - ms) / 1000))) : null;
      return {
        ...item,
        value: age ? `${formatClock(item.at)} (${age})` : formatClock(item.at),
        title: formatUtcDetail(item.at),
        mono: true,
      };
  });
  return (
    <div
      data-testid="evidence-line"
      className={`flex flex-wrap items-center gap-x-2 gap-y-0 text-caption text-[var(--meta)] ${className}`}
    >
      {stale ? <StatusGlyph kind="stale" label="마지막 값" className="text-[var(--warn)]" /> : null}
      {shown.map((item, index) => {
        const noRecord = item.missing === true;
        const missing = !noRecord && (item.value === null || item.value === undefined || item.value === '');
        return (
          <Fragment key={`${item.label}-${index}`}>
            {index > 0 || stale ? (
              <span aria-hidden="true" className="select-none">
                ·
              </span>
            ) : null}
            <span className="min-w-0 max-w-full truncate" title={missing || noRecord ? (item.title ?? '미수신') : (item.title ?? item.value ?? undefined)}>
              {item.label}{' '}
              <span className={`${item.mono ? 'num' : ''} ${missing ? '' : 'text-[var(--muted-foreground)]'}`}>
                {missing ? '—' : item.value}
              </span>
            </span>
          </Fragment>
        );
      })}
    </div>
  );
}
