import type { PortfolioOverview } from '@/lib/contracts';

/**
 * Korean display text for the portfolio overview's server notes and reason codes. The strings
 * and codes are the ones `crates/backcraft-runtime/src/jobs/portfolio_overview.rs`,
 * `crates/backcraft-storage/.../portfolio_overview_store.rs` and the review/episode fold emit.
 * Anything not recognised becomes a calm generic line; the server's original text is shown only
 * under 자세히 (see `rawOverviewStrings`), never in the list itself.
 */

/** What a reason code means for the numbers and whether it clears by itself. */
const REASON_KO: Record<string, string> = {
  SESSION_SUMMARY_CORRUPT:
    '세션의 거래 요약 숫자가 서로 맞지 않아 통계와 손익에서 뺐습니다. 저절로 해결되지 않으니 세션 기록 확인이 필요합니다.',
  EPISODE_SUMMARY_MISSING: '저장된 검토에 청산 거래 요약이 없어 뺐습니다. 요약이 생기면 다음 계산부터 포함됩니다.',
  REVIEW_CAPACITY_BUSY: '다른 계산이 진행 중이라 이번에는 건너뛰었습니다. 잠시 뒤 자동으로 다시 계산됩니다.',
  REVIEW_SNAPSHOT_TOO_LARGE:
    '세션 기록이 계산 한도보다 커서 뺐습니다. 기록이 줄지 않는 한 저절로 해결되지 않습니다.',
  REVIEW_RESOURCE_LIMIT: '계산 자원 한도에 걸려 이번에는 뺐습니다. 다음 갱신 때 다시 시도합니다.',
  REVIEW_FAILED:
    '세션 검토 계산이 실패해 이번에는 뺐습니다. 다음 갱신 때 다시 시도하며, 계속되면 세션 기록을 확인해야 합니다.',
  PAPER_SCAN_BUDGET_EXHAUSTED:
    '이번 계산에서 모의투자 기록을 읽을 수 있는 한도를 다 써서 이 세션은 뺐습니다. 다음 갱신 때 다시 시도합니다.',
  PAPER_EVENT_LOG_OVER_BOUND: '모의투자 세션의 이벤트 기록이 읽기 한도를 넘어 뺐습니다. 저절로 해결되지 않습니다.',
  PAPER_CLOSED_EPISODES_OVER_BOUND: '청산 거래 수가 계산 한도를 넘어 이 세션은 뺐습니다. 저절로 해결되지 않습니다.',
  PAPER_DUPLICATE_CLOSED_EPISODE: '같은 청산 거래가 중복 기록되어 있어 이 세션은 뺐습니다. 기록 확인이 필요합니다.',
  LIVE_ROSTER_TRUNCATED: '실투자 세션이 읽기 범위를 넘어 일부만 읽었습니다. 손익 합계는 산출하지 않습니다.',
  PAPER_ROSTER_TRUNCATED: '모의투자 세션이 읽기 범위를 넘어 일부만 읽었습니다. 손익 합계는 산출하지 않습니다.',
  OPENING_INVENTORY_COST_UNKNOWN:
    '세션 시작 때 이미 가진 수량의 매입 원가를 알 수 없어 이 세션은 뺐습니다. 저절로 해결되지 않습니다.',
  OPENING_INVENTORY_UNVERIFIED:
    '세션 시작 때 보유 수량을 확인하지 못해 이 세션은 뺐습니다. 저절로 해결되지 않습니다.',
  UNRECONCILED_ORDER_OR_FILL_COVERAGE:
    '주문·체결 기록이 아직 맞춰지지 않아 이 세션은 뺐습니다. 맞춰지면 다음 계산에 포함됩니다.',
  FILL_RECEIPT_ORDER_UNCERTAIN:
    '체결이 어느 주문의 것인지 확실하지 않아 이 세션은 뺐습니다. 확인되면 다음 계산에 포함됩니다.',
  POSITION_RELEASED_UNPRICED:
    '앱이 팔지 않고 해제한 포지션이라 청산 가격이 없어 계산하지 않았습니다. 저절로 해결되지 않습니다.',
  NO_SAVED_COMPLETED_MARK_STRICTLY_AFTER_LAST_FILL:
    '마지막 체결 뒤에 확정된 시세가 아직 없어 계산하지 않았습니다. 새 봉이 확정되면 계산됩니다.',
  NO_SESSION_TRADE_RESULTS_AVAILABLE: '거래 결과를 읽을 수 있는 세션이 하나도 없어 통계를 계산하지 못했습니다.',
  NO_CLOSED_EPISODES: '청산된 거래가 아직 없습니다.',
  NO_WINNING_EPISODES: '이긴 거래가 없어 계산할 수 없습니다. 이긴 거래가 생기면 계산됩니다.',
  NO_LOSING_EPISODES: '잃은 거래가 없어 나눌 수 없습니다. 손실 거래가 생기면 계산됩니다.',
  NO_WINNING_OR_LOSING_EPISODES: '이긴 거래와 잃은 거래가 모두 없어 계산할 수 없습니다.',
  ZERO_DEPLOYED_CAPITAL_NO_TRADES: '투입한 자본이 0이라 계산할 수 없습니다.',
  SAVED_REASON_NOT_AVAILABLE: '저장된 사유가 없어 계산하지 못했습니다.',
  MISSING_HOLDING_CANDLE_COVERAGE: '보유 구간의 캔들이 모자라 계산하지 못했습니다.',
  INTRABAR_ORDER_AMBIGUOUS: '한 봉 안에서 일어난 순서를 알 수 없어 계산하지 못했습니다.',
  PROFIT_FACTOR_NOT_REPORTED: '이 기록에는 손익비가 저장되어 있지 않습니다. 새로 계산된 기록에는 나옵니다.',
  PAPER_MARK_UNAVAILABLE:
    '열린 포지션의 현재가를 읽지 못해 미실현·합계 손익을 계산하지 못했습니다. 시세가 들어오면 계산됩니다.',
  PAPER_FEES_NOT_ALLOCATED_TO_OPEN_POSITION:
    '열린 포지션에는 수수료를 나누지 않아 실현·미실현 손익을 나눠 보여 줄 수 없습니다. 포지션이 정리되면 계산됩니다.',
  UNAVAILABLE: '서버가 이유를 알려 주지 않았습니다.',
};

const UNKNOWN_REASON_KO = '알 수 없는 사유';
const UNKNOWN_NOTE_KO = '알 수 없는 안내';

const MODE_KO: Record<string, string> = { LIVE: '실투자', PAPER: '모의투자' };
const PNL_FIELD_KO: Record<string, string> = {
  realized_krw: '실현',
  unrealized_krw: '미실현',
  total_krw: '합계',
};

/** A reason may carry detail after its code ("POSITION_RELEASED_UNPRICED: 0.5 released ..."). */
function codeOf(raw: string): string {
  return raw.split(':')[0]?.trim() ?? raw;
}

function sentenceFor(code: string): string | null {
  return Object.prototype.hasOwnProperty.call(REASON_KO, code) ? (REASON_KO[code] as string) : null;
}

/**
 * The Korean reading of one `unavailable_reason`. A P&L reason is a list
 * (`realized_krw: A,B; unrealized_krw: A; total_krw: A`): fields sharing a sentence are merged.
 * Null in, null out; an unknown code gives the generic line and `known: false`.
 */
export function explainReason(raw: string | null | undefined): { text: string; known: boolean } | null {
  if (raw === null || raw === undefined || raw.trim() === '') return null;
  const parts = raw.split('; ').map((p) => /^(realized_krw|unrealized_krw|total_krw): (.+)$/.exec(p));
  if (parts.length > 0 && parts.every((p) => p !== null)) {
    const bySentence = new Map<string, string[]>();
    let known = true;
    for (const part of parts) {
      const [, field, codes] = part as RegExpExecArray;
      for (const code of (codes as string).split(',')) {
        const sentence = sentenceFor(codeOf(code));
        if (sentence === null) known = false;
        const text = sentence ?? UNKNOWN_REASON_KO;
        bySentence.set(text, [...(bySentence.get(text) ?? []), PNL_FIELD_KO[field as string] as string]);
      }
    }
    const text = [...bySentence]
      .map(([sentence, fields]) => `${[...new Set(fields)].join('·')} 손익: ${sentence}`)
      .join(' ');
    return { text, known };
  }
  const sentence = sentenceFor(codeOf(raw));
  return sentence === null ? { text: UNKNOWN_REASON_KO, known: false } : { text: sentence, known: true };
}

export type NoteGroup = 'excluded' | 'info';
export type NoteKind = 'partial' | 'roster' | 'gap' | 'basis' | 'unknown';

export interface DisplayNote {
  group: NoteGroup;
  kind: NoteKind;
  /** Korean text, safe to show. */
  text: string;
}

const PARTIAL = /^PARTIAL: (\d+) session\(s\) excluded from trade statistics \(LIVE (\d+), PAPER (\d+)\)/;
const GAP = /^(LIVE|PAPER) sessions excluded from trade statistics: (.+):(\d+)\.$/;
const ROSTER = /^(LIVE|PAPER) roster truncated at (\d+) sessions/;

/** Fixed explanations the server always sends, matched by their opening words. */
const BASIS_NOTES: Array<[string, string]> = [
  [
    'All amounts are KRW and net of fees.',
    '모든 금액은 수수료를 뺀 원화이며, 비율은 세션별 평균이 아니라 합친 총액으로 계산합니다.',
  ],
  [
    'pnl.realized_krw includes partial exits',
    '실현 손익은 열린 포지션의 부분 청산을 포함하고, 거래 통계의 순실현 손익은 청산된 거래만 셉니다. 두 값은 다를 수 있습니다.',
  ],
  [
    "LIVE trades are the sessions' 0 -> >0 -> 0 episodes",
    '실투자 거래는 포지션이 0에서 생겼다가 0으로 돌아온 구간이며, 외부에서 해제한 구간은 뺍니다.',
  ],
  [
    'PAPER trades are the closed episode records',
    '모의투자는 열린 포지션에 수수료를 나누지 않아, 모든 마켓이 정리된 때만 실현·미실현 손익을 보여 줍니다.',
  ],
];

export function translateNote(raw: string): DisplayNote {
  const partial = PARTIAL.exec(raw);
  if (partial) {
    return {
      group: 'excluded',
      kind: 'partial',
      text: `일부 세션 ${partial[1]}개(실투자 ${partial[2]}, 모의투자 ${partial[3]})가 거래 통계에서 빠졌습니다. 합계와 비율은 나머지 세션만 반영합니다.`,
    };
  }
  const gap = GAP.exec(raw);
  if (gap) {
    const reason = explainReason(gap[2])?.text ?? UNKNOWN_REASON_KO;
    return {
      group: 'excluded',
      kind: 'gap',
      text: `${MODE_KO[gap[1] as string]} 세션 ${gap[3]}개가 거래 통계에서 빠졌습니다. ${reason}`,
    };
  }
  const roster = ROSTER.exec(raw);
  if (roster) {
    return {
      group: 'excluded',
      kind: 'roster',
      text: `${MODE_KO[roster[1] as string]} 세션이 ${roster[2]}개를 넘어 앞의 ${roster[2]}개만 읽었습니다(진행 중인 세션 먼저, 그다음 최신순). 손익 합계는 산출하지 않고, 거래 통계는 읽은 세션만 반영합니다.`,
    };
  }
  const basis = BASIS_NOTES.find(([prefix]) => raw.startsWith(prefix));
  if (basis) return { group: 'info', kind: 'basis', text: basis[1] };
  return { group: 'info', kind: 'unknown', text: UNKNOWN_NOTE_KO };
}

/**
 * The notes to list, in two groups. When the server's flags say partial or truncated but no note
 * explains it, a generic Korean line stands in so the warning is never lost.
 */
export function overviewNotes(data: Pick<PortfolioOverview, 'notes' | 'partial' | 'roster_truncated'>): DisplayNote[] {
  const notes = data.notes.map(translateNote);
  const has = (kind: NoteKind) => notes.some((n) => n.kind === kind);
  const extra: DisplayNote[] = [];
  if (data.partial && !has('partial')) {
    extra.push({
      group: 'excluded',
      kind: 'partial',
      text: '일부 세션을 집계하지 못했습니다. 아래 합계와 비율은 나머지 세션만의 값입니다.',
    });
  }
  if (data.roster_truncated && !has('roster')) {
    extra.push({
      group: 'excluded',
      kind: 'roster',
      text: '세션이 많아 읽는 범위를 넘었습니다. 일부 세션은 집계에 없습니다.',
    });
  }
  return [...extra, ...notes];
}

/** The server's own words, for the 자세히 disclosure only: notes and the reason codes in use. */
export function rawOverviewStrings(data: PortfolioOverview): string[] {
  const reasons = [data.live, data.paper].flatMap((mode) => [
    mode.pnl.unavailable_reason,
    mode.trades.unavailable_reason,
    mode.trades.win_rate_ratio.unavailable_reason,
    mode.trades.profit_factor.unavailable_reason,
    mode.trades.payoff_ratio.unavailable_reason,
    mode.trades.expectancy_krw.unavailable_reason,
  ]);
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of [...data.notes, ...reasons]) {
    if (raw && !seen.has(raw)) {
      seen.add(raw);
      out.push(raw);
    }
  }
  return out;
}
