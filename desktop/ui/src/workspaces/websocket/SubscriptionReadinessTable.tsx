import type { RealtimeSubscriptionReadiness } from '@/lib/contracts';
import { formatClock, formatUtcDetail } from '@/lib/decimal';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { formatAgeFromUtc } from './format';

export function SubscriptionReadinessTable({ subscriptions }: { subscriptions: RealtimeSubscriptionReadiness[] }) {
  return (
    <div className="min-h-0 flex flex-col">
      <div className="text-section font-semibold mb-1 shrink-0">
        구독 준비도 ({subscriptions.length}개)
      </div>
      <div className="overflow-auto scroll-thin rounded border border-[var(--border)] bg-[var(--background)]">
        <table className="w-full text-left border-collapse text-caption">
          <thead className="sticky top-0 bg-[var(--content)] border-b border-[var(--border)] text-[var(--muted-foreground)]">
            <tr>
              <th className="px-2 py-1 font-medium">마켓 · 주기</th>
              <th className="px-2 py-1 font-medium">상태</th>
              <th className="px-2 py-1 font-medium">마지막 수신</th>
              <th className="px-2 py-1 font-medium">진단 · 복구</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-[var(--border)] num">
            {subscriptions.length === 0 ? (
              <tr>
                <td colSpan={4} className="px-2 py-2 text-center font-sans text-[var(--muted-foreground)]">
                  활성 구독 없음 (실행 중인 모의·자동화 세션이 있을 때 구독됩니다)
                </td>
              </tr>
            ) : (
              subscriptions.map((sub) => {
                const age = formatAgeFromUtc(sub.last_received_at_utc);
                return (
                  <tr key={`${sub.market}-${sub.interval}`}>
                    <td className="px-2 py-1 font-medium whitespace-nowrap">
                      {sub.market} · {sub.interval}
                    </td>
                    <td className="px-2 py-1 whitespace-nowrap">
                      <StatusBadge tone={sub.ready ? 'ok' : 'warn'} glyph={sub.ready ? 'ok' : 'stale'} mono={false}>
                        {sub.ready ? '정상 수신' : '복구 대기'}
                      </StatusBadge>
                    </td>
                    <td
                      className={`px-2 py-1 whitespace-nowrap ${
                        age.fresh ? 'text-[var(--ok)] font-semibold' : 'text-[var(--muted-foreground)]'
                      }`}
                      title={sub.last_received_at_utc ? formatUtcDetail(sub.last_received_at_utc) : '미수신'}
                    >
                      {age.text}
                    </td>
                    <td className="px-2 py-1 text-[var(--muted-foreground)] break-all">
                      {sub.blockers?.length
                        ? sub.blockers.join(', ')
                        : sub.pending_rest_confirmation
                          ? 'REST 확정봉 교차검증 대기'
                          : sub.provider_recovery_progress &&
                              (sub.provider_recovery_progress.next_page_to_utc != null ||
                                sub.provider_recovery_progress.pending_absence_confirmation)
                            ? `복구 ${sub.provider_recovery_progress.pages_scanned}/${sub.provider_recovery_progress.page_limit}쪽`
                            : `최신 봉 ${formatClock(sub.latest_websocket_open_time_utc ?? sub.latest_rest_close_time_utc)}`}
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>
    </div>
  );
}
