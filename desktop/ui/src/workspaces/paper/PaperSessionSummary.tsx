import type { PaperSessionOverviewDto } from '@/lib/contracts';
import { StatusBadge } from '@/components/ui/Primitives';
import { EvidenceLine } from '@/components/ui/EvidenceLine';
import { recoveryHint, toBadgeTone } from './paperModel';

interface PaperSessionSummaryProps {
  entry: PaperSessionOverviewDto;
  /** The overview read failed after an earlier success: the evidence line is a last known value. */
  stale: boolean;
  dataUpdatedAt: number;
}

/** Session identity and state. Read only: the AI starts, pauses, resumes and stops sessions. */
export function PaperSessionSummary({ entry, stale, dataUpdatedAt }: PaperSessionSummaryProps) {
  const session = entry.session;
  return (
    <div className="bg-[var(--card)] border border-[var(--border)] rounded-md px-3.5 py-3 space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          <span className="text-section font-semibold text-[var(--foreground)]">{entry.strategy_name}</span>
          <StatusBadge tone={toBadgeTone(entry.state_tone)} mono={false}>
            {session.state === 'RECOVERY_REQUIRED' ? '복구 필요' : entry.state_label_ko}
          </StatusBadge>
          <StatusBadge tone="muted" mono={false}>
            {entry.interval_label_ko}
          </StatusBadge>
        </div>
      </div>
      {session.state === 'RECOVERY_REQUIRED' ? (
        <p role="status" className="text-caption text-[var(--foreground)]">
          {recoveryHint(session)}
        </p>
      ) : null}
      <EvidenceLine
        fields={[
          { label: '세션', value: session.session_id, mono: true },
          {
            label: '정책',
            value: `${session.policy_ref.policy_id}@${session.policy_ref.revision_id}`,
            mono: true,
          },
          { label: '시작', at: session.started_at },
          { label: '마지막 판단', at: session.last_evaluated_at },
        ]}
        receivedAt={dataUpdatedAt > 0 ? new Date(dataUpdatedAt).toISOString() : null}
        stale={stale}
      />
      {entry.rules_summary ? (
        <p className="text-caption text-[var(--muted-foreground)]" title={entry.rules_summary}>
          규칙 · {entry.rules_summary}
        </p>
      ) : null}
    </div>
  );
}
