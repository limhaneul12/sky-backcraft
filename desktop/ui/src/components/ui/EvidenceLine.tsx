import { Fragment } from 'react';
import { formatClock, formatUtcDetail } from '@/lib/decimal';
import { StatusGlyph } from './StatusGlyph';

export interface EvidenceField {
  label: string;
  /** Missing values render as "—" with the title "미수신", never as an empty string or zero. */
  value?: string | null;
  /** An instant: shown in KST with UTC on hover. `null` means the projection did not supply it. */
  at?: string | null;
  /** Full value for hover when `value` is shortened. */
  title?: string;
  /** Render the value in the tabular mono face (ids, revisions, digests). */
  mono?: boolean;
}

/**
 * One caption line that carries provenance under a result region: which run, model and
 * policy revision produced it, and the observed and received clocks in the operator's zone
 * (KST). UTC is in the hover text. A clock passed as `undefined` is not shown; `null` means
 * the projection did not supply it and is shown as missing.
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
  const items: EvidenceField[] = [...fields];
  if (observedAt !== undefined) items.push({ label: '관측', at: observedAt, mono: true });
  if (receivedAt !== undefined) items.push({ label: '수신', at: receivedAt, mono: true });
  const shown = items.map((item): EvidenceField => {
    if (item.at === undefined) return item;
    return {
      ...item,
      value: item.at ? formatClock(item.at) : null,
      title: item.at ? formatUtcDetail(item.at) : undefined,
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
        const missing = item.value === null || item.value === undefined || item.value === '';
        return (
          <Fragment key={`${item.label}-${index}`}>
            {index > 0 || stale ? (
              <span aria-hidden="true" className="select-none">
                ·
              </span>
            ) : null}
            <span className="min-w-0 max-w-full truncate" title={missing ? '미수신' : (item.title ?? item.value ?? undefined)}>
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
