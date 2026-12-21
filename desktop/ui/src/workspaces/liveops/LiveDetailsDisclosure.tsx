import { useState, type ReactNode } from 'react';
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
  /** The server's raw reason codes: kept for debugging, behind a closed control below the readable gate. */
  detailCodes?: readonly string[];
  children: ReactNode;
}) {
  const Icon = open ? ChevronDown : ChevronRight;
  const [codesOpen, setCodesOpen] = useState(false);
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
        <span className="text-caption font-normal text-[var(--muted-foreground)]">진입 준비도</span>
      </button>
      {open ? (
        <div id="live-details" data-testid="live-details" className="mt-2 rounded-md border border-[var(--border)] overflow-hidden">
          {children}
          {detailCodes.length > 0 ? (
            <section aria-label="서버 원본 코드" className="px-3 py-2 border-t border-[var(--border)] bg-[var(--card)]">
              <button
                type="button"
                data-testid="live-detail-codes-toggle"
                aria-expanded={codesOpen}
                aria-controls="live-detail-codes"
                onClick={() => setCodesOpen((value) => !value)}
                className="text-caption text-[var(--muted-foreground)] underline underline-offset-2 hover:text-[var(--foreground)]"
              >
                서버 원본 코드 {detailCodes.length}개 {codesOpen ? '접기' : '보기'}
              </button>
              {codesOpen ? (
                <ul id="live-detail-codes" data-testid="live-detail-codes" className="mt-1 num text-caption select-text">
                  {detailCodes.map((code, index) => (
                    <li key={`${index}:${code}`} className="break-all">
                      {code}
                    </li>
                  ))}
                </ul>
              ) : null}
            </section>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}
