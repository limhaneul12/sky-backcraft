import { Fragment } from 'react';
import type { PaperMarketOverviewDto, PaperSessionOverviewDto } from '@/lib/contracts';
import { formatClock, formatPercentFromRatio } from '@/lib/decimal';
import { MoneyValue, QtyValue, StatusBadge } from '@/components/ui/Primitives';
import { DirectionValue } from '@/components/ui/DirectionValue';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import type { EvidenceRecord } from '@/state/workbench';
import { baseAsset, formatAgeSecondsKo, paperMarketWsBadge } from './paperModel';

interface PaperMarketsTableProps {
  entry: PaperSessionOverviewDto;
  marketViewByMarket: ReadonlyMap<string, PaperMarketOverviewDto>;
  inspectEvidence: (record: EvidenceRecord) => void;
}

/** Virtual account per market: one row each, so figures line up. */
export function PaperMarketsTable({ entry, marketViewByMarket, inspectEvidence }: PaperMarketsTableProps) {
  const session = entry.session;
  return (
    <section aria-label="마켓별 가상 계좌" className="rounded-md border border-[var(--border)] bg-[var(--card)] overflow-x-auto scroll-thin">
      <table className="w-full border-collapse text-left text-body">
        <thead className="text-caption text-[var(--meta)] whitespace-nowrap">
          <tr className="h-8 border-b border-[var(--border)]">
            <th className="px-3 font-medium">마켓</th>
            <th className="px-2 font-medium text-right">가상 평가자산</th>
            <th className="px-2 font-medium text-right">실현 손익</th>
            <th className="px-2 font-medium text-right">미실현 손익</th>
            <th className="px-2 font-medium text-right">보유 수량</th>
            <th className="px-2 font-medium text-right">낙폭</th>
            <th className="px-2 font-medium text-right">모의 체결</th>
            <th className="px-3 font-medium">확정봉 · 수신 (KST)</th>
          </tr>
        </thead>
        <tbody>
          {session.markets.map((mkt) => {
            const mv = marketViewByMarket.get(mkt.market);
            const recovery = mv?.recovery_progress ?? null;
            const lastRealtimeAt = mv?.last_ws_received_at_utc ?? mkt.last_source_event_at;
            const inspect = () =>
              inspectEvidence({
                kind: '모의투자 마켓 계좌',
                title: `${entry.strategy_name} · ${mkt.market}`,
                subtitle: session.session_id,
                immutableIds: [
                  { label: 'session_id', value: session.session_id },
                  { label: 'model_id', value: mkt.model_id },
                ],
                f08Status: {
                  status: mkt.verification.status,
                  detail: mkt.verification.reason,
                },
                rawJson: { market: mkt, market_view: mv ?? null },
              });
            return (
              <Fragment key={mkt.market}>
                <tr className="h-14 border-b border-[var(--border)] align-middle">
                  <td className="px-3 whitespace-nowrap">
                    <button type="button" onClick={inspect} title="근거 보기" className="num font-semibold hover:underline">
                      {mkt.market}
                    </button>
                    <div className="mt-0.5">
                      {(() => {
                        const wsBadge = paperMarketWsBadge(mv?.ws_status);
                        return (
                          <StatusBadge tone={wsBadge.tone} mono={false}>
                            {wsBadge.label}
                          </StatusBadge>
                        );
                      })()}
                    </div>
                  </td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <MoneyValue value={mkt.equity} decimals={0} className="font-semibold" />
                    <div>
                      {mv?.return_ratio ? <DirectionValue ratio={mv.return_ratio} className="text-caption" /> : null}
                    </div>
                  </td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <MoneyValue value={mkt.realized_pnl} decimals={2} signed colored />
                  </td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <MoneyValue value={mkt.unrealized_pnl} decimals={2} signed colored />
                  </td>
                  <td className="px-2 text-right whitespace-nowrap">
                    <QtyValue value={mkt.quantity} maxDecimals={6} /> <span className="text-caption text-[var(--muted-foreground)]">{baseAsset(mkt.market)}</span>
                  </td>
                  <td className="px-2 text-right whitespace-nowrap num">
                    {formatPercentFromRatio(mkt.drawdown_fraction)}
                  </td>
                  <td className="px-2 text-right whitespace-nowrap num">{mkt.fill_count}회</td>
                  <td className="px-3 whitespace-nowrap num">
                    <div>{formatClock(mkt.last_finalized_candle_at)}</div>
                    <div className="text-caption text-[var(--muted-foreground)]">{formatAgeSecondsKo(lastRealtimeAt)}</div>
                  </td>
                </tr>
                {recovery ? (
                  <tr className="border-b border-[var(--border)]">
                    <td colSpan={8} className="px-3 py-1.5 bg-[var(--warn-tint)] shadow-[inset_3px_0_0_0_var(--warn)]">
                      <StatusGlyph kind="stale" label="끊긴 시간 구간 REST 캔들 보충 진행 중" className="font-semibold" />
                      <span className="num text-caption text-[var(--muted-foreground)]">
                        {' · '}스캔 {recovery.pages_scanned}/{recovery.page_limit} 페이지 · {recovery.rows_scanned}행
                        {recovery.pending_absence_confirmation ? ' · 거래소 공백 확인 대기' : ''}
                      </span>
                    </td>
                  </tr>
                ) : null}
              </Fragment>
            );
          })}
        </tbody>
      </table>
    </section>
  );
}
