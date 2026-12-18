import { useState } from 'react';
import type { AutomationSessionView } from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { labelOfSessionState } from '@/lib/liveops/labels';
import { isActiveSession } from './mode';

/**
 * Sessions on the LIVE account. Finished sessions are folded: a session that is over never carries
 * the live badge, so the table cannot suggest that something ended is still sending orders.
 */
export function SessionTable({
  sessions,
  headline,
  onOpen,
}: {
  /** `null` while the roster is unknown. */
  sessions: readonly AutomationSessionView[] | null;
  headline: { sessionId: string; text: string } | null;
  onOpen: (sessionId: string) => void;
}) {
  const [showEnded, setShowEnded] = useState(false);
  if (sessions === null) {
    return (
      <section aria-label="세션" className="rounded-md border border-[var(--border)] bg-[var(--card)] px-3.5 py-3 text-[var(--muted-foreground)]">
        세션 목록을 읽는 중이거나 읽지 못했습니다. 목록이 없는 것과는 다릅니다.
      </section>
    );
  }
  const active = sessions.filter(isActiveSession);
  const ended = sessions.filter((s) => !isActiveSession(s));
  const row = (s: AutomationSessionView, isActive: boolean) => (
    <tr key={s.session_id} className="border-t border-[var(--border)] h-10">
      <td className="px-3.5">
        <button type="button" onClick={() => onOpen(s.session_id)} className="font-semibold hover:text-[var(--primary)]">
          {s.market}
        </button>{' '}
        <span className="text-caption text-[var(--muted-foreground)]">{s.decision_interval}</span>
      </td>
      <td className="px-3.5">
        <span aria-hidden="true" className={isActive ? 'text-[var(--ok)]' : 'text-[var(--meta)]'}>
          {isActive ? '●' : '■'}
        </span>{' '}
        {labelOfSessionState(s.state)}
      </td>
      <td className="px-3.5 text-caption text-[var(--muted-foreground)]">
        {headline && headline.sessionId === s.session_id ? headline.text : ''}
      </td>
      <td className="px-3.5 text-caption num">{s.active_until ? `~ ${formatClock(s.active_until)} KST` : '—'}</td>
      <td className="px-3.5 text-caption num">
        체결 {s.fill_count}
        {s.unresolved_order_count > 0 ? ` · 미해결 ${s.unresolved_order_count}` : ''}
      </td>
    </tr>
  );
  return (
    <section aria-label="세션" className="rounded-md border border-[var(--border)] bg-[var(--card)] overflow-hidden">
      <div className="px-3.5 py-2 flex items-center gap-2">
        <h2 className="text-section font-semibold">활성 세션</h2>
        <span className="text-caption text-[var(--muted-foreground)]">{active.length}개</span>
      </div>
      {active.length === 0 ? (
        <p className="px-3.5 pb-3 text-[var(--muted-foreground)]">실행 중이거나 대기 중인 세션이 없습니다.</p>
      ) : (
        <table className="w-full text-left">
          <thead className="text-caption text-[var(--muted-foreground)]">
            <tr>
              <th className="px-3.5 font-medium">시장</th>
              <th className="px-3.5 font-medium">상태</th>
              <th className="px-3.5 font-medium">한 줄 설명</th>
              <th className="px-3.5 font-medium">운용 창</th>
              <th className="px-3.5 font-medium">체결</th>
            </tr>
          </thead>
          <tbody>{active.map((s) => row(s, true))}</tbody>
        </table>
      )}
      {ended.length > 0 ? (
        <div className="border-t border-[var(--border)]">
          <button
            type="button"
            aria-expanded={showEnded}
            onClick={() => setShowEnded((v) => !v)}
            className="w-full px-3.5 py-2 text-left text-caption text-[var(--muted-foreground)] hover:text-[var(--foreground)]"
          >
            종료된 세션 {ended.length}개 {showEnded ? '▾ 접기' : '▸ 펼치기'}
          </button>
          {showEnded ? (
            <table className="w-full text-left">
              <tbody>{ended.map((s) => row(s, false))}</tbody>
            </table>
          ) : null}
        </div>
      ) : null}
    </section>
  );
}
