import type { PaperSessionOverviewDto } from '@/lib/contracts';
import { QueryState, type QueryStateStatus } from '@/components/ui/QueryState';
import { MoneyValue } from '@/components/ui/Primitives';
import { RowBadge, SessionList, SessionRow, stateGlyph } from '../activity/SessionPicker';
import { intervalLabel } from '../liveops/SessionHeader';
import { paperAttentionReason, paperSessionGroup, paperStateBadge, paperUpdatedAtMs } from './paperModel';

interface PaperRosterProps {
  entries: PaperSessionOverviewDto[];
  /** False until the overview has loaded once: the count stays hidden. */
  loaded: boolean;
  status: QueryStateStatus;
  activeSessionId: string | null;
  onSelect: (sessionId: string) => void;
  onRetry: () => void;
}

/**
 * The row's one signed figure. A single-market session shows that market's realized P&L; with
 * several markets there is no session total in the data, so the row says where the amounts are
 * instead of adding independent virtual accounts together.
 */
function figureOf(entry: PaperSessionOverviewDto) {
  const markets = entry.session.markets;
  const only = markets.length === 1 ? markets[0]! : null;
  if (!only) return <span className="text-[var(--muted-foreground)]">손익은 마켓별로 표시</span>;
  return (
    <>
      <span className="text-[var(--muted-foreground)]">실현 </span>
      <MoneyValue value={only.realized_pnl} signed colored unavailableText="산출 불가" />
    </>
  );
}

export function PaperRoster({ entries, loaded, status, activeSessionId, onSelect, onRetry }: PaperRosterProps) {
  return (
    <SessionList
      title="모의투자 세션"
      label="모의투자 세션"
      items={entries}
      idOf={(entry) => entry.session.session_id}
      groupOf={(entry) => paperSessionGroup(entry.session)}
      selectedId={activeSessionId}
      countText={loaded ? undefined : status === 'error' ? '읽지 못함' : '읽는 중'}
      runningLabel="진행 중"
      noRunningText="지금 진행 중인 세션이 없습니다"
      whenEmpty={
        status === 'error' ? (
          // The detail pane carries the one error block with its retry; the list only says it is unread.
          <p className="px-1 text-caption text-[var(--muted-foreground)]">세션 목록을 읽지 못했습니다. 오른쪽 안내를 확인하십시오.</p>
        ) : (
          <QueryState
            status={status === 'ready' ? 'empty' : status}
            subject="세션 목록"
            onRetry={onRetry}
            skeletonRows={2}
            empty={{
              title: loaded ? '모의투자 세션 없음' : '세션 목록을 읽는 중입니다',
              description: '실행 중이거나 종료된 모의투자가 없습니다. AI가 모의투자를 시작하면 여기에 올라옵니다.',
            }}
          />
        )
      }
      renderRow={(entry, selected, group) => {
        const session = entry.session;
        const names = session.markets.map((market) => market.market);
        const first = names[0] ?? '마켓 없음';
        const badge = paperStateBadge(session.state);
        return (
          <SessionRow
            id={session.session_id}
            selected={selected}
            onSelect={onSelect}
            title={[names.join(', '), intervalLabel(session.decision_interval), entry.strategy_name, `상태 ${session.state}`, session.session_id].join('\n')}
            market={names.length > 1 ? `${first} 외 ${names.length - 1}개` : first}
            interval={intervalLabel(session.decision_interval)}
            badge={<RowBadge tone={badge.tone} glyph={stateGlyph(session.state)} label={badge.label} title={`서버 상태 ${session.state}`} />}
            strategy={entry.strategy_name}
            figure={figureOf(entry)}
            fills={session.markets.reduce((sum, market) => sum + market.fill_count, 0)}
            updatedAtMs={paperUpdatedAtMs(session)}
            reason={group === 'attention' ? paperAttentionReason(session) : null}
          />
        );
      }}
    />
  );
}
