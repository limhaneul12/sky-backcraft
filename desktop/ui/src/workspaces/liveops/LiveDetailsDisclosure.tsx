import type { ReactNode } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';

/**
 * Everything dense lives here and is not mounted while it is closed, so its reads and its
 * subscriptions run only when someone opens it.
 */
export function LiveDetailsDisclosure({
  open,
  onOpenChange,
  detailCodes = [],
  children,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The server's raw reason codes and ids for the status above: shown here and nowhere else. */
  detailCodes?: readonly string[];
  children: ReactNode;
}) {
  const Icon = open ? ChevronDown : ChevronRight;
  return (
    <section className="shrink-0 mx-3 my-3">
      <button
        type="button"
        data-testid="live-details-toggle"
        aria-expanded={open}
        aria-controls="live-details"
        onClick={() => onOpenChange(!open)}
        className="h-8 px-2 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)] inline-flex items-center gap-1.5 text-body font-semibold"
      >
        <Icon className="w-4 h-4" aria-hidden="true" />
        자세히
        <span className="text-caption font-normal text-[var(--muted-foreground)]">준비도 · 규칙 · 판단 근거 · 주문 기록</span>
      </button>
      {open ? (
        <div id="live-details" data-testid="live-details" className="mt-2 rounded-md border border-[var(--border)] overflow-hidden">
          {detailCodes.length > 0 ? (
            <section aria-label="상태 원본 코드" data-testid="live-detail-codes" className="px-3 py-2 border-b border-[var(--border)] bg-[var(--card)]">
              <h3 className="text-caption text-[var(--meta)]">상태 원본 코드</h3>
              <ul className="num text-caption">
                {detailCodes.map((code, index) => (
                  <li key={`${index}:${code}`} className="break-all">
                    {code}
                  </li>
                ))}
              </ul>
            </section>
          ) : null}
          {children}
        </div>
      ) : null}
    </section>
  );
}
