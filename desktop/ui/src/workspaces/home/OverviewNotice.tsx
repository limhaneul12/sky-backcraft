import { useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import type { PortfolioOverview } from '@/lib/contracts';
import { overviewNotes, rawOverviewStrings, type DisplayNote } from './overviewNotes';

function NoteList({ notes }: { notes: DisplayNote[] }) {
  return (
    <ul className="space-y-0.5 text-body text-[var(--muted-foreground)]">
      {notes.map((note, index) => (
        <li key={index}>{note.text}</li>
      ))}
    </ul>
  );
}

/** The server's original strings, mounted only while open (same pattern as the live 자세히). */
function RawDisclosure({ raw }: { raw: string[] }) {
  const [open, setOpen] = useState(false);
  if (raw.length === 0) return null;
  const Icon = open ? ChevronDown : ChevronRight;
  return (
    <div>
      <button
        type="button"
        data-testid="overview-raw-toggle"
        aria-expanded={open}
        aria-controls="overview-raw"
        onClick={() => setOpen(!open)}
        className="h-7 px-1.5 rounded inline-flex items-center gap-1 text-caption text-[var(--muted-foreground)] hover:text-[var(--foreground)]"
      >
        <Icon className="w-3.5 h-3.5" aria-hidden="true" />
        자세히 · 서버 원문
      </button>
      {open ? (
        <ul id="overview-raw" data-testid="overview-raw" className="num mt-1 space-y-0.5 text-caption text-[var(--meta)]">
          {raw.map((text) => (
            <li key={text} className="break-all">
              {text}
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

/** What was left out of the totals (Attention) and the standing notes (quiet), in Korean. */
export function OverviewNotice({ data }: { data: PortfolioOverview }) {
  const notes = overviewNotes(data);
  const excluded = notes.filter((note) => note.group === 'excluded');
  const info = notes.filter((note) => note.group === 'info');
  const raw = rawOverviewStrings(data);
  if (notes.length === 0 && raw.length === 0) return null;
  return (
    <div data-testid="overview-partial-notice" className="space-y-2">
      {excluded.length > 0 ? (
        <div
          role="status"
          className="px-3 py-2 rounded-md bg-[var(--warn-tint)] shadow-[inset_3px_0_0_0_var(--warn)] space-y-1"
        >
          <StatusGlyph kind="warn" className="text-body font-semibold" label="집계에서 빠진 것" />
          <NoteList notes={excluded} />
        </div>
      ) : null}
      {info.length > 0 ? (
        <section aria-label="참고" className="px-3 py-2 rounded-md border border-[var(--border)] space-y-1">
          <h2 className="text-caption font-semibold text-[var(--muted-foreground)]">참고</h2>
          <NoteList notes={info} />
        </section>
      ) : null}
      <RawDisclosure raw={raw} />
    </div>
  );
}
