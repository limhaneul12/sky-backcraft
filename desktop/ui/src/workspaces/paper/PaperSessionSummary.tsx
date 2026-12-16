import { Pause, Play, Square } from 'lucide-react';
import type { PaperSessionOverviewDto } from '@/lib/contracts';
import { dialogReturnFocus, StatusBadge } from '@/components/ui/Primitives';
import { EvidenceLine } from '@/components/ui/EvidenceLine';
import { OverflowMenu } from '@/components/ui/OverflowMenu';
import { ROSTER_MENU_LABEL, recoveryHint, toBadgeTone, type PaperConfirm } from './paperModel';

const rosterMenuTrigger = () =>
  document.querySelector<HTMLElement>(`button[aria-label="${ROSTER_MENU_LABEL}"]`);

interface PaperSessionSummaryProps {
  entry: PaperSessionOverviewDto;
  controlsLocked: boolean;
  resumeLocked: boolean;
  canResume: boolean;
  feedGap: boolean;
  /** The server is checking missing candles for this session's resume. */
  checking: boolean;
  /** The overview read failed after an earlier success: the evidence line is a last known value. */
  stale: boolean;
  dataUpdatedAt: number;
  onLifecycle: (action: 'pause' | 'resume') => void;
  onRequestConfirm: (confirm: PaperConfirm) => void;
}

/** Session identity, state and its pause / resume / stop / delete controls. */
export function PaperSessionSummary({
  entry,
  controlsLocked,
  resumeLocked,
  canResume,
  feedGap,
  checking,
  stale,
  dataUpdatedAt,
  onLifecycle,
  onRequestConfirm,
}: PaperSessionSummaryProps) {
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

        <div className="flex flex-wrap items-center gap-1.5">
          {session.state === 'RUNNING' ? (
            <button
              type="button"
              disabled={controlsLocked}
              onClick={() => onLifecycle('pause')}
              className="h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 disabled:opacity-40"
            >
              <Pause className="w-3 h-3" />
              <span>일시정지</span>
            </button>
          ) : null}
          {canResume ? (
            <button
              type="button"
              disabled={resumeLocked}
              onClick={() => onLifecycle('resume')}
              className="h-7 px-2.5 rounded badge-info inline-flex items-center gap-1 disabled:opacity-40"
            >
              <Play className="w-3 h-3" />
              <span>{checking ? '누락 시세 확인 중…' : feedGap ? '시세 확인 후 재개' : '재개'}</span>
            </button>
          ) : null}
          {session.state !== 'STOPPED' ? (
            <button
              type="button"
              disabled={controlsLocked}
              onClick={(event) => {
                // Stopping is final for a paper session: it goes through the T2 dialog, and focus
                // returns to this button (or the roster menu once the session is stopped).
                dialogReturnFocus.target = event.currentTarget;
                dialogReturnFocus.fallback = rosterMenuTrigger;
                onRequestConfirm({ kind: 'stop-one', entry });
              }}
              className="h-7 px-2.5 rounded badge-warn inline-flex items-center gap-1 disabled:opacity-40"
            >
              <Square className="w-3 h-3" />
              <span>종료</span>
            </button>
          ) : null}
          <OverflowMenu
            returnFocusFallback={rosterMenuTrigger}
            label="세션 관리"
            items={[
              {
                label: '세션 삭제…',
                onSelect: () => onRequestConfirm({ kind: 'delete', entry }),
                disabled: controlsLocked,
                danger: true,
              },
            ]}
          />
        </div>
      </div>
      {session.state === 'RECOVERY_REQUIRED' ? (
        <p role="status" className="text-caption text-[var(--foreground)]">
          {checking ? '서버에서 누락된 시세를 확인하고 있습니다.' : recoveryHint(session)}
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
