import type {
  AutomationFillView,
  AutomationOrderView,
  DecisionAnalysisDecisionRow,
} from '@/lib/contracts';

export type TimelineEntry =
  | {
      kind: 'decision';
      /** Newest row of the group: the one a click inspects. */
      row: DecisionAnalysisDecisionRow;
      count: number;
      /** Oldest and newest decision time of the group; null when the server gave none. */
      fromIso: string | null;
      toIso: string | null;
    }
  | { kind: 'order'; order: AutomationOrderView; timeIso: string }
  | { kind: 'fill'; fill: AutomationFillView; timeIso: string };

const ms = (iso: string | null): number => {
  const value = iso ? Date.parse(iso) : NaN;
  return Number.isFinite(value) ? value : Number.NEGATIVE_INFINITY;
};

/** What makes two decisions "the same": the conclusion, how it went to execution, and why. */
function signature(row: DecisionAnalysisDecisionRow): string {
  return [
    row.strategy_action,
    row.constrained_action,
    row.execution_state,
    row.reasons.map((reason) => reason.code).join(','),
  ].join('|');
}

/**
 * Decisions, orders and fills on one newest-first line. Neighbouring decisions with the same
 * signature fold into one entry; an order or a fill between two decisions keeps them apart, so a
 * run never swallows something that happened inside it. A decision without a time sorts last and never folds.
 */
export function buildTimeline(
  decisions: readonly DecisionAnalysisDecisionRow[],
  orders: readonly AutomationOrderView[],
  fills: readonly AutomationFillView[],
): TimelineEntry[] {
  const raw: Array<{ at: number; entry: TimelineEntry }> = [
    ...decisions.map((row) => ({
      at: ms(row.decision_time),
      entry: { kind: 'decision', row, count: 1, fromIso: row.decision_time, toIso: row.decision_time } as TimelineEntry,
    })),
    ...orders.map((order) => ({
      at: ms(order.created_at_utc),
      entry: { kind: 'order', order, timeIso: order.created_at_utc } as TimelineEntry,
    })),
    ...fills.map((fill) => ({
      at: ms(fill.observed_at_utc),
      entry: { kind: 'fill', fill, timeIso: fill.observed_at_utc } as TimelineEntry,
    })),
  ];
  raw.sort((a, b) => b.at - a.at);
  const out: TimelineEntry[] = [];
  for (const { entry } of raw) {
    const last = out[out.length - 1];
    if (
      entry.kind === 'decision' &&
      last?.kind === 'decision' &&
      entry.fromIso !== null &&
      last.fromIso !== null &&
      signature(last.row) === signature(entry.row)
    ) {
      last.count += 1;
      last.fromIso = entry.fromIso;
    } else {
      out.push(entry);
    }
  }
  return out;
}

const HM = new Intl.DateTimeFormat('en-GB', {
  timeZone: 'Asia/Seoul',
  hour: '2-digit',
  minute: '2-digit',
  hourCycle: 'h23',
});

/** KST `hh:mm`; missing stays `—`. */
export function formatHm(iso: string | null): string {
  const date = iso ? new Date(iso) : null;
  return date && !Number.isNaN(date.getTime()) ? HM.format(date) : '—';
}
