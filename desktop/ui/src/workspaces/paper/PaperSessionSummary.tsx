import { useState, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type { PaperSessionOverviewDto, PolicyRevision } from '@/lib/contracts';
import type { McpDesktopClient } from '@/lib/api';
import { formatClock } from '@/lib/decimal';
import { paperSessionCommandView, type SessionAction } from '@/lib/liveops/sessionCommands';
import { SessionControlButtons, SessionControlDialog } from '@/components/SessionControls';
import { CopyableChip, StatusBadge } from '@/components/ui/Primitives';
import { RelativeTime } from '@/components/ui/RelativeTime';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { useWorkbench } from '@/state/workbench';
import { stateGlyph } from '../activity/SessionPicker';
import { intervalLabel } from '@/lib/liveops/labels';
import { paperStateBadge, recoveryHint } from './paperModel';
import { PaperPolicyRules, policyDetailKey } from './PaperPolicyRules';
import { shortId } from './policyRuleText';

interface PaperSessionSummaryProps {
  client: McpDesktopClient;
  entry: PaperSessionOverviewDto;
  /** The overview read failed after an earlier success: the fields are last known values. */
  stale: boolean;
  dataUpdatedAt: number;
  /** One fresh overview read; `null` when it failed. */
  onReread: () => Promise<readonly PaperSessionOverviewDto[] | null>;
}

function Field({ label, title, children }: { label: string; title?: string; children: ReactNode }) {
  return (
    <div className="flex items-baseline gap-1.5 whitespace-nowrap min-w-0" title={title}>
      <dt className="text-[var(--meta)]">{label}</dt>
      <dd className="num text-[var(--foreground)] truncate">{children}</dd>
    </div>
  );
}

/**
 * Session identity and state. The policy reads name, revision and short hash, in that order, and
 * the header says when the session runs a revision other than the policy's newest. The AI starts
 * sessions; pause, resume and stop are also here, each behind its confirmation.
 */
export function PaperSessionSummary({ client, entry, stale, dataUpdatedAt, onReread }: PaperSessionSummaryProps) {
  const { inspectEvidence, pushToast, authExpired } = useWorkbench();
  const queryClient = useQueryClient();
  const [action, setAction] = useState<SessionAction | null>(null);
  const session = entry.session;
  const ref = session.policy_ref;
  const command = paperSessionCommandView(session);
  const badge = paperStateBadge(session.state);
  // The revision the session runs (same key as the rules below, so one read) and the policy's head.
  const running = useQuery<PolicyRevision>({
    queryKey: policyDetailKey(client, ref.policy_id, ref.revision_id),
    queryFn: ({ signal }) => client.fetchPolicyDetail({ policy_id: ref.policy_id, revision_id: ref.revision_id }, signal),
    retry: false,
    staleTime: 60_000,
  });
  const head = useQuery<PolicyRevision>({
    queryKey: policyDetailKey(client, ref.policy_id, null),
    queryFn: ({ signal }) => client.fetchPolicyDetail({ policy_id: ref.policy_id }, signal),
    retry: false,
    staleTime: 60_000,
  });
  const revisionNumber = running.data?.snapshot.revision_number ?? null;
  const headRef = head.data?.snapshot.reference ?? null;
  const notHead = headRef !== null && headRef.revision_id !== ref.revision_id;

  return (
    <div className="bg-[var(--card)] border border-[var(--border)] rounded-md px-3.5 py-3 space-y-2">
      <div className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-2 min-w-0">
          <h2 className="text-section font-semibold text-[var(--foreground)] truncate" title={entry.strategy_name}>
            {entry.strategy_name}
          </h2>
          <StatusBadge tone={badge.tone} glyph={stateGlyph(session.state)} mono={false}>
            {badge.label}
          </StatusBadge>
          <StatusBadge tone="muted" mono={false}>
            {intervalLabel(session.decision_interval)}
          </StatusBadge>
        </div>
        <button
          type="button"
          onClick={() =>
            inspectEvidence(
              {
                kind: '모의투자 정책',
                title: entry.strategy_name,
                subtitle: session.session_id,
                immutableIds: [
                  { label: 'session_id', value: session.session_id },
                  { label: 'policy_id', value: ref.policy_id },
                  { label: 'revision_id', value: ref.revision_id },
                ],
                digests: [{ label: 'definition_digest', value: ref.definition_digest }],
                rawJson: ref,
              },
              true,
            )
          }
          className="shrink-0 h-6 px-2 rounded border border-[var(--border)] hover:border-[var(--primary)] text-caption"
        >
          정책 근거 보기
        </button>
      </div>
      <dl className="flex flex-wrap gap-x-5 gap-y-1 text-caption">
        <Field label="리비전" title={ref.revision_id}>
          {revisionNumber !== null ? `r${revisionNumber}` : running.isError ? '번호 미확인' : shortId(ref.revision_id)}
        </Field>
        <Field label="해시" title={ref.definition_digest}>
          {ref.definition_digest ? ref.definition_digest.slice(0, 10) : '—'}
        </Field>
        <Field label="세션" title={session.session_id}>
          {shortId(session.session_id)}
        </Field>
        <Field label="시작">{formatClock(session.started_at)}</Field>
        <Field label="마지막 판단">{session.last_evaluated_at ? formatClock(session.last_evaluated_at) : '기록 없음'}</Field>
        {session.protection ? (
          <Field label="보호 규칙">
            {[
              session.protection.hard_stop_loss_bps != null
                ? `SL -${(session.protection.hard_stop_loss_bps / 100).toFixed(2)}%`
                : null,
              session.protection.take_profit_bps != null
                ? `TP +${(session.protection.take_profit_bps / 100).toFixed(2)}%`
                : null,
              session.protection.trailing_stop_bps != null
                ? `TS -${(session.protection.trailing_stop_bps / 100).toFixed(2)}%`
                : null,
              session.protection.reentry_cooldown_bars != null
                ? `쿨다운 ${session.protection.reentry_cooldown_bars}봉`
                : null,
            ]
              .filter(Boolean)
              .join(' · ') || '활성'}
          </Field>
        ) : null}
        <Field label="갱신">
          {dataUpdatedAt > 0 ? <RelativeTime atMs={dataUpdatedAt} warnAfterMs={60_000} /> : '—'}
          {stale ? ' · 새로 읽지 못했습니다' : ''}
        </Field>
      </dl>
      {notHead ? (
        <p role="note" className="text-caption text-[var(--warn)]">
          <StatusGlyph
            kind="warn"
            label={`정책의 최신 리비전은 r${head.data?.snapshot.revision_number ?? '?'}입니다. 이 세션은 ${revisionNumber !== null ? `r${revisionNumber}` : '이전 리비전'} 규칙으로 실행 중이며, 아래 규칙도 그 리비전입니다.`}
          />
        </p>
      ) : null}
      {session.state === 'RECOVERY_REQUIRED' ? (
        <p role="status" className="text-caption text-[var(--foreground)]">
          {recoveryHint(session)}
        </p>
      ) : null}
      {!badge.known ? (
        <div role="status" className="text-caption space-y-1">
          <p className="text-[var(--foreground)]">
            서버가 보낸 세션 상태를 이 화면이 해석하지 못했습니다. 세션이 무엇을 하고 있는지 확정할 수 없으니 차트와 체결을 직접 확인하십시오.
          </p>
          <details>
            <summary className="cursor-pointer text-[var(--muted-foreground)]">서버 원본 코드</summary>
            <div className="mt-1">
              <CopyableChip value={session.state} truncateChars={64} />
            </div>
          </details>
        </div>
      ) : null}
      <SessionControlButtons view={command} blocked={authExpired ? '백엔드 인증이 만료되어 제어가 잠겨 있습니다' : null} onOpen={setAction} />
      {action ? (
        <SessionControlDialog
          desk="PAPER"
          action={action}
          view={command}
          name={entry.strategy_name}
          market={session.markets.map((m) => m.market).join(', ') || '—'}
          reread={async () => {
            const fresh = (await onReread())?.find((row) => row.session.session_id === session.session_id);
            return fresh ? paperSessionCommandView(fresh.session) : null;
          }}
          send={async (write) => {
            try {
              return await client.paperSessionWrite(write);
            } finally {
              void queryClient.invalidateQueries({ queryKey: ['paper-sessions'] });
            }
          }}
          onDone={(message) => pushToast(message, 'ok')}
          onClose={() => setAction(null)}
        />
      ) : null}
      <PaperPolicyRules client={client} policyRef={ref} rulesSummary={entry.rules_summary} />
    </div>
  );
}
