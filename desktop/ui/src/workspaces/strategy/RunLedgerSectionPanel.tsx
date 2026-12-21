import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { useVirtualizer } from '@tanstack/react-virtual';
import type { McpDesktopClient } from '@/lib/api';
import type { ModelResultSummary, RunLedgerResult } from '@/lib/contracts';
import { formatClock, formatPercentFromRatio } from '@/lib/decimal';
import type { EvidenceRecord } from '@/state/workbench';
import { MoneyValue, QtyValue, StatusBadge } from '@/components/ui/Primitives';
import { QueryState } from '@/components/ui/QueryState';
import {
  asDecimalInput,
  EPISODE_STATUS_KO,
  extractRowMarket,
  extractRowTimestamp,
  formatSignalReasons,
  LEDGER_PAGE_LIMIT,
  ledgerTruncationSentence,
  middleEllipsis,
  signalOutcomeLabel,
  signalReasonCodes,
  ORDER_STATUS_KO,
  ORDER_TYPE_KO,
  SIDE_KO,
  type LedgerSection,
} from './strategyWorkspaceModel';

interface RunLedgerSectionPanelProps {
  client: McpDesktopClient;
  activeRunId: string;
  activeModel: ModelResultSummary | null;
  onSectionChange: (section: LedgerSection) => void;
  onInspectEvidence: (record: EvidenceRecord, open: boolean) => void;
}

const LEDGER_TABS: Array<[LedgerSection, string]> = [
  ['fills', '체결 내역 (fills)'],
  ['orders', '주문 (orders)'],
  ['episodes', '에피소드 (episodes)'],
  ['signals', '시그널 · 차단 사유 (signals)'],
];

export const RunLedgerSectionPanel = memo(function RunLedgerSectionPanel({
  client,
  activeRunId,
  activeModel,
  onSectionChange,
  onInspectEvidence,
}: RunLedgerSectionPanelProps) {
  const [ledgerSection, setLedgerSection] = useState<LedgerSection>('fills');
  const ledgerParentRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    onSectionChange(ledgerSection);
  }, [ledgerSection, onSectionChange]);

  const handleSelectSection = (sec: LedgerSection) => {
    setLedgerSection(sec);
    onSectionChange(sec);
  };

  const ledgerQuery = useQuery({
    queryKey: [
      'result-ledger',
      client.getBaseUrl(),
      activeRunId,
      activeModel?.model_id,
      ledgerSection,
    ],
    queryFn: ({ signal }) =>
      client.resultQueryLedger(
        {
          run_id: activeRunId,
          model_id: activeModel?.model_id ?? null,
          section: ledgerSection,
          limit: LEDGER_PAGE_LIMIT,
        },
        signal,
      ),
    enabled: Boolean(activeModel),
    staleTime: activeModel?.status === 'COMPLETED' ? 5 * 60_000 : 8_000,
    retry: false,
  });

  // Pages after the first are held here, keyed by what they belong to; a different run, model or tab starts over.
  const pageKey = `${activeRunId}|${activeModel?.model_id ?? ''}|${ledgerSection}`;
  const [more, setMore] = useState<{
    key: string;
    items: Array<Record<string, unknown>>;
    next: RunLedgerResult['page']['next_cursor'];
    reason: string | null;
    failed: string | null;
    busy: boolean;
  } | null>(null);
  const keyRef = useRef(pageKey);
  keyRef.current = pageKey;
  const moreHere = more?.key === pageKey ? more : null;
  const firstPage = ledgerQuery.data?.page;

  const ledgerRows = useMemo<Array<Record<string, unknown>>>(() => {
    const items = firstPage?.items;
    return Array.isArray(items) ? [...items, ...(moreHere?.items ?? [])] : [];
  }, [firstPage, moreHere?.items]);
  const nextCursor = moreHere ? moreHere.next : (firstPage?.next_cursor ?? null);
  const truncatedReason = moreHere ? moreHere.reason : (firstPage?.truncated_reason ?? null);
  // The answer is `{ section, page: { items } }`. Any other shape is a failed read, never an empty table.
  const shapeInvalid = ledgerQuery.data !== undefined && !Array.isArray(ledgerQuery.data.page?.items);

  const loadMore = async () => {
    if (!nextCursor || moreHere?.busy) return;
    const key = pageKey;
    const base = moreHere ?? { key, items: [], next: nextCursor, reason: truncatedReason, failed: null, busy: false };
    setMore({ ...base, failed: null, busy: true });
    try {
      const answer = await client.resultQueryLedger({
        run_id: activeRunId,
        model_id: activeModel?.model_id ?? null,
        section: ledgerSection,
        limit: LEDGER_PAGE_LIMIT,
        cursor: nextCursor,
      });
      const items = answer?.page?.items;
      if (!Array.isArray(items)) throw new Error('ledger answer has no page.items array');
      if (keyRef.current !== key) return; // the view moved on; this page belongs to another run, model or tab
      setMore({ key, items: [...base.items, ...items], next: answer.page.next_cursor ?? null, reason: answer.page.truncated_reason ?? null, failed: null, busy: false });
    } catch (error) {
      if (keyRef.current !== key) return;
      setMore({ ...base, failed: error instanceof Error ? error.message : String(error), busy: false });
    }
  };

  const rawTotal = firstPage?.total_count;
  const ledgerTotal = typeof rawTotal === 'number' ? rawTotal : null;

  const rowVirtualizer = useVirtualizer({
    count: ledgerRows.length,
    getScrollElement: () => ledgerParentRef.current,
    estimateSize: () => 32,
    overscan: 12,
  });

  return (
    <div className="bg-[var(--card)] border border-[var(--border)] rounded overflow-hidden flex flex-col">
      <div className="px-3 py-1.5 bg-[var(--content)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-3">
          {LEDGER_TABS.map(([sec, label]) => (
            <button
              key={sec}
              type="button"
              data-active={ledgerSection === sec}
              onClick={() => handleSelectSection(sec)}
              className="tab-btn pb-1 border-b-2 border-transparent text-[var(--muted-foreground)] hover:text-[var(--foreground)]"
            >
              {label}
            </button>
          ))}
        </div>
        <span className="text-caption text-[var(--muted-foreground)] num">
          {(ledgerQuery.isError && ledgerQuery.data === undefined) || shapeInvalid
            ? '—'
            : ledgerTotal !== null && ledgerTotal > ledgerRows.length
              ? `${ledgerRows.length}/${ledgerTotal}건 (처음 ${ledgerRows.length}건만 표시)`
              : `${ledgerRows.length}건`}{' '}
          · 행 클릭 시 상세 원문 표시
        </span>
      </div>
      {(() => {
        const sentence = ledgerTruncationSentence(truncatedReason);
        const remaining = ledgerTotal !== null ? Math.max(0, ledgerTotal - ledgerRows.length) : null;
        if (!sentence && !nextCursor) return null;
        return (
          <div className="px-3 py-1.5 border-b border-[var(--border)] flex flex-wrap items-center gap-x-3 gap-y-1 text-caption text-[var(--muted-foreground)]">
            {sentence ? <span>{sentence}</span> : null}
            {nextCursor ? (
              <button
                type="button"
                onClick={() => void loadMore()}
                disabled={moreHere?.busy === true}
                className="h-6 px-2 rounded border border-[var(--border-control)] bg-[var(--card)] text-[var(--foreground)] hover:border-[var(--primary)] disabled:opacity-50"
              >
                {moreHere?.busy
                  ? '불러오는 중'
                  : `다음 ${remaining !== null ? Math.min(LEDGER_PAGE_LIMIT, remaining) : LEDGER_PAGE_LIMIT}건 더 보기`}
              </button>
            ) : null}
            {moreHere?.failed ? <span role="alert" className="text-[var(--error-text)]">다음 쪽을 불러오지 못했습니다. 다시 시도해 주십시오.</span> : null}
          </div>
        );
      })()}

      <LedgerColumnHeader section={ledgerSection} />

      <div ref={ledgerParentRef} className="h-[clamp(24rem,50vh,40rem)] overflow-auto scroll-thin relative">
        {ledgerQuery.isError && ledgerQuery.data !== undefined ? (
          <div className="sticky top-0 z-10">
            <QueryState
              status="error"
              hasData
              subject="거래 원장"
              error={ledgerQuery.error}
              lastKnownAtMs={ledgerQuery.dataUpdatedAt || null}
              onRetry={() => void ledgerQuery.refetch()}
            />
          </div>
        ) : null}
        {ledgerQuery.isLoading || shapeInvalid || (ledgerQuery.isError && ledgerQuery.data === undefined) ? (
          <div className="p-2">
            <QueryState
              status={ledgerQuery.isError || shapeInvalid ? 'error' : 'loading'}
              subject="거래 원장"
              errorKind={shapeInvalid ? 'schema' : undefined}
              error={shapeInvalid ? new Error('ledger answer has no page.items array') : ledgerQuery.error}
              onRetry={() => void ledgerQuery.refetch()}
              skeletonRows={3}
            />
          </div>
        ) : ledgerRows.length === 0 ? (
          <div className="p-4 text-center text-[var(--muted-foreground)]">
            이 탭에 기록된 내역이 없습니다.
          </div>
        ) : (
          <div
            style={{
              height: `${rowVirtualizer.getTotalSize()}px`,
              width: '100%',
              position: 'relative',
            }}
          >
            {rowVirtualizer.getVirtualItems().map((vRow) => {
              const row = ledgerRows[vRow.index];
              if (!row) return null;
              const ts = extractRowTimestamp(row, ledgerSection);
              const market = extractRowMarket(row, activeModel?.market ?? '');
              const rowId = String(
                row.fill_id ??
                  row.order_id ??
                  row.episode_id ??
                  row.signal_id ??
                  `row-${vRow.index}`,
              );
              return (
                <button
                  key={vRow.key}
                  type="button"
                  onClick={() =>
                    onInspectEvidence(
                      {
                        kind: `백테스트 원장 · ${ledgerSection.toUpperCase()}`,
                        title: `${market} · ${formatClock(ts)}`,
                        immutableIds: [{ label: 'id', value: rowId }],
                        rawJson: row,
                      },
                      true,
                    )
                  }
                  style={{
                    position: 'absolute',
                    top: 0,
                    left: 0,
                    width: '100%',
                    height: `${vRow.size}px`,
                    transform: `translateY(${vRow.start}px)`,
                  }}
                  className="px-3 flex items-center gap-2 border-b border-[var(--border)] hover:bg-[var(--content)] text-left text-caption"
                >
                  <LedgerRowCells section={ledgerSection} row={row} ts={ts} market={market} />
                </button>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
});

function LedgerColumnHeader({ section }: { section: LedgerSection }) {
  return (
    <div className="px-3 h-7 bg-[var(--background)] border-b border-[var(--border)] flex items-center gap-2 text-caption font-medium text-[var(--muted-foreground)]">
      {section === 'fills' ? (
        <>
          <span className="w-32 shrink-0">체결 시각</span>
          <span className="w-24 shrink-0">마켓</span>
          <span className="w-16 shrink-0">방향</span>
          <span className="w-28 shrink-0 text-right">체결가</span>
          <span className="w-24 shrink-0 text-right">수량</span>
          <span className="flex-1 text-right">거래대금</span>
          <span className="w-24 shrink-0 text-right">수수료</span>
        </>
      ) : section === 'orders' ? (
        <>
          <span className="w-32 shrink-0">생성 시각</span>
          <span className="w-24 shrink-0">마켓</span>
          <span className="w-16 shrink-0">방향</span>
          <span className="w-28 shrink-0">유형</span>
          <span className="w-32 shrink-0">주문 ID</span>
          <span className="w-28 shrink-0 text-right">요청 수량</span>
          <span className="flex-1 text-right">상태</span>
        </>
      ) : section === 'episodes' ? (
        <>
          <span className="w-32 shrink-0">진입 시각</span>
          <span className="w-24 shrink-0">마켓</span>
          <span className="w-20 shrink-0">상태</span>
          <span className="w-28 shrink-0 text-right">매수 평단</span>
          <span className="w-28 shrink-0 text-right">매도 평단</span>
          <span className="w-24 shrink-0 text-right">수수료</span>
          <span className="flex-1 text-right">순실현 손익</span>
        </>
      ) : (
        <>
          <span className="w-32 shrink-0">판단 시각</span>
          <span className="w-24 shrink-0">마켓</span>
          <span className="w-16 shrink-0">방향</span>
          <span className="w-20 shrink-0 text-right">목표 비중</span>
          <span className="w-24 shrink-0">결과</span>
          <span className="flex-1">사유</span>
        </>
      )}
    </div>
  );
}

function SideBadge({ rawSide }: { rawSide: unknown }) {
  const upper = String(rawSide ?? '').toUpperCase();
  const tone = upper === 'BUY' ? 'ok' : upper === 'SELL' ? 'err' : 'muted';
  return (
    <StatusBadge tone={tone} mono={false}>
      {SIDE_KO[upper] ?? String(rawSide ?? '—')}
    </StatusBadge>
  );
}

function LedgerRowCells({
  section,
  row,
  ts,
  market,
}: {
  section: LedgerSection;
  row: Record<string, unknown>;
  ts: string;
  market: string;
}) {
  if (section === 'fills') {
    return (
      <>
        <span className="w-32 shrink-0 num text-[var(--muted-foreground)] truncate">
          {formatClock(ts)}
        </span>
        <span className="w-24 shrink-0 num font-medium truncate">{market}</span>
        <span className="w-16 shrink-0">
          <SideBadge rawSide={row.side} />
        </span>
        <span className="w-28 shrink-0 text-right">
          <MoneyValue value={asDecimalInput(row.price)} />
        </span>
        <span className="w-24 shrink-0 text-right">
          <QtyValue value={asDecimalInput(row.qty ?? row.quantity)} maxDecimals={6} />
        </span>
        <span className="flex-1 text-right">
          <MoneyValue value={asDecimalInput(row.notional)} />
        </span>
        <span className="w-24 shrink-0 text-right text-[var(--muted-foreground)]">
          <MoneyValue value={asDecimalInput(row.fee)} decimals={2} />
        </span>
      </>
    );
  }

  if (section === 'orders') {
    const statusUpper = String(row.status ?? '').toUpperCase();
    const orderTypeUpper = String(row.order_type ?? '').toUpperCase();
    return (
      <>
        <span className="w-32 shrink-0 num text-[var(--muted-foreground)] truncate">
          {formatClock(ts)}
        </span>
        <span className="w-24 shrink-0 num font-medium truncate">{market}</span>
        <span className="w-16 shrink-0">
          <SideBadge rawSide={row.side} />
        </span>
        <span className="w-28 shrink-0 truncate text-[var(--muted-foreground)]" title={String(row.order_type ?? '')}>
          {ORDER_TYPE_KO[orderTypeUpper] ?? String(row.order_type ?? '—')}
        </span>
        <span className="w-32 shrink-0 num truncate text-[var(--meta)]" title={String(row.order_id ?? '')}>
          {row.order_id ? middleEllipsis(String(row.order_id)) : '—'}
        </span>
        <span className="w-28 shrink-0 text-right">
          <QtyValue value={asDecimalInput(row.requested_qty ?? row.qty)} maxDecimals={6} />
        </span>
        <span className="flex-1 text-right">
          <StatusBadge
            tone={statusUpper === 'FILLED' ? 'ok' : statusUpper === 'REJECTED' ? 'err' : 'muted'}
            mono={false}
          >
            {ORDER_STATUS_KO[statusUpper] ?? String(row.status ?? '—')}
          </StatusBadge>
        </span>
      </>
    );
  }

  if (section === 'episodes') {
    const statusUpper = String(row.status ?? '').toUpperCase();
    return (
      <>
        <span className="w-32 shrink-0 num text-[var(--muted-foreground)] truncate">
          {formatClock(ts)}
        </span>
        <span className="w-24 shrink-0 num font-medium truncate">{market}</span>
        <span className="w-20 shrink-0">
          <StatusBadge tone={statusUpper === 'CLOSED' ? 'ok' : 'info'} mono={false}>
            {EPISODE_STATUS_KO[statusUpper] ?? String(row.status ?? '—')}
          </StatusBadge>
        </span>
        <span className="w-28 shrink-0 text-right">
          <MoneyValue value={asDecimalInput(row.buy_vwap)} />
        </span>
        <span className="w-28 shrink-0 text-right">
          <MoneyValue value={asDecimalInput(row.sell_vwap)} />
        </span>
        <span className="w-24 shrink-0 text-right text-[var(--muted-foreground)]">
          <MoneyValue value={asDecimalInput(row.fees ?? row.fee)} decimals={2} />
        </span>
        <span className="flex-1 text-right">
          <MoneyValue
            value={asDecimalInput(row.net_realized ?? row.net_pnl)}
            decimals={2}
            signed
            colored
          />
        </span>
      </>
    );
  }

  const outcomeUpper = String(row.outcome ?? '').toUpperCase();
  const outcome = signalOutcomeLabel(row.outcome);
  const outcomeTone =
    outcomeUpper === 'EXECUTED'
      ? 'ok'
      : outcomeUpper.includes('BLOCK')
        ? 'warn'
        : 'muted';

  return (
    <>
      <span className="w-32 shrink-0 num text-[var(--muted-foreground)] truncate">
        {formatClock(ts)}
      </span>
      <span className="w-24 shrink-0 num font-medium truncate">{market}</span>
      <span className="w-16 shrink-0">
        {row.intended_side ? (
          <StatusBadge
            tone={String(row.intended_side).toUpperCase() === 'BUY' ? 'ok' : 'err'}
            mono={false}
          >
            {SIDE_KO[String(row.intended_side).toUpperCase()] ?? String(row.intended_side)}
          </StatusBadge>
        ) : (
          <span className="text-[var(--muted-foreground)]">—</span>
        )}
      </span>
      <span className="w-20 shrink-0 text-right num">
        {formatPercentFromRatio(
          asDecimalInput(row.constrained_target_weight ?? row.target_weight),
          { decimals: 1 },
        )}
      </span>
      <span className="w-24 shrink-0 min-w-0 overflow-hidden" title={String(row.outcome ?? '')}>
        <StatusBadge tone={outcome.known ? outcomeTone : 'unknown'} mono={false}>
          {outcome.text}
        </StatusBadge>
      </span>
      <span className="flex-1 min-w-0 truncate text-[var(--muted-foreground)]" title={signalReasonCodes(row).join(', ')}>
        {formatSignalReasons(row)}
      </span>
    </>
  );
}
