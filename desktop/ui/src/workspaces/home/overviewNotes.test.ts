import { describe, expect, it } from 'vitest';
import { explainReason, overviewNotes, translateNote } from './overviewNotes';

/** Strings exactly as `portfolio_overview.rs` builds them. */
const PARTIAL =
  'PARTIAL: 3 session(s) excluded from trade statistics (LIVE 2, PAPER 1); totals and ratios cover the remaining sessions only.';
const ROSTER =
  'LIVE roster truncated at 100 sessions (non-terminal first, then newest): P&L totals are null and trade statistics cover the read sessions only.';
const BASIS = [
  'All amounts are KRW and net of fees. LIVE and PAPER are separate books and are never summed. Win rate, profit factor (winning net total / losing net absolute total), payoff ratio (average net win / average absolute net loss) and expectancy (net total / closed) are derived from totals folded across sessions, never averaged per session. A win is a closed trade with net > 0, a loss net < 0, breakeven net = 0.',
  'pnl.realized_krw includes partial exits of still-open positions; trades.net_realized_krw covers closed round trips only, so the two can differ.',
  "LIVE trades are the sessions' 0 -> >0 -> 0 episodes; episodes touched by an external position release are excluded.",
  "PAPER trades are the closed episode records in each session's saved ledger (net of entry and exit fees). PAPER realized and unrealized are reported only when every market is flat, because paper fees are not allocated to open positions.",
];

/** Every code the overview path can emit (portfolio_overview.rs, its store, the fold and the episode metrics). */
const CODES = [
  'SESSION_SUMMARY_CORRUPT', 'EPISODE_SUMMARY_MISSING', 'REVIEW_CAPACITY_BUSY', 'REVIEW_SNAPSHOT_TOO_LARGE',
  'REVIEW_RESOURCE_LIMIT', 'REVIEW_FAILED', 'PAPER_SCAN_BUDGET_EXHAUSTED', 'PAPER_EVENT_LOG_OVER_BOUND',
  'PAPER_CLOSED_EPISODES_OVER_BOUND', 'PAPER_DUPLICATE_CLOSED_EPISODE', 'LIVE_ROSTER_TRUNCATED',
  'PAPER_ROSTER_TRUNCATED', 'OPENING_INVENTORY_COST_UNKNOWN', 'OPENING_INVENTORY_UNVERIFIED',
  'UNRECONCILED_ORDER_OR_FILL_COVERAGE', 'FILL_RECEIPT_ORDER_UNCERTAIN', 'POSITION_RELEASED_UNPRICED',
  'NO_SAVED_COMPLETED_MARK_STRICTLY_AFTER_LAST_FILL', 'NO_SESSION_TRADE_RESULTS_AVAILABLE', 'NO_CLOSED_EPISODES',
  'NO_WINNING_EPISODES', 'NO_LOSING_EPISODES', 'NO_WINNING_OR_LOSING_EPISODES', 'ZERO_DEPLOYED_CAPITAL_NO_TRADES',
  'SAVED_REASON_NOT_AVAILABLE', 'MISSING_HOLDING_CANDLE_COVERAGE', 'INTRABAR_ORDER_AMBIGUOUS',
  'PROFIT_FACTOR_NOT_REPORTED', 'PAPER_MARK_UNAVAILABLE', 'PAPER_FEES_NOT_ALLOCATED_TO_OPEN_POSITION', 'UNAVAILABLE',
];

describe('overview notes in Korean', () => {
  it('translates the partial line, a gap line and the roster line from the server strings', () => {
    expect(translateNote(PARTIAL)).toMatchObject({
      group: 'excluded',
      text: expect.stringContaining('일부 세션 3개(실거래 2, 모의투자 1)가 거래 통계에서 빠졌습니다'),
    });
    expect(translateNote('PAPER sessions excluded from trade statistics: PAPER_SCAN_BUDGET_EXHAUSTED:4.').text).toMatch(
      /^모의투자 세션 4개가 거래 통계에서 빠졌습니다\. .*다시 시도합니다/,
    );
    expect(translateNote(ROSTER)).toMatchObject({ group: 'excluded', kind: 'roster' });
    expect(translateNote(ROSTER).text).toContain('실거래 세션이 100개를 넘어');
  });

  it('knows the four fixed notes and every reason code, and never prints an English word for them', () => {
    for (const note of BASIS) expect(translateNote(note)).toMatchObject({ group: 'info', kind: 'basis' });
    for (const code of CODES) {
      const reason = explainReason(code);
      expect(reason?.known, code).toBe(true);
      expect(reason?.text, code).toMatch(/[가-힣]/);
      expect(reason?.text, code).not.toContain(code);
    }
  });

  it('merges a P&L reason list by sentence and keeps a detail suffix', () => {
    const merged = explainReason(
      'realized_krw: PAPER_FEES_NOT_ALLOCATED_TO_OPEN_POSITION; unrealized_krw: PAPER_FEES_NOT_ALLOCATED_TO_OPEN_POSITION; total_krw: PAPER_MARK_UNAVAILABLE',
    );
    expect(merged?.text).toContain('실현·미실현 손익: 열린 포지션에는 수수료를');
    expect(merged?.text).toContain('합계 손익: 열린 포지션의 현재가를');
    expect(explainReason('POSITION_RELEASED_UNPRICED: 0.5 released at 2026-12-01')?.known).toBe(true);
  });

  it('turns unknown text into a generic line and null into null', () => {
    expect(translateNote('Something new')).toEqual({ group: 'info', kind: 'unknown', text: '알 수 없는 안내' });
    expect(explainReason('SOME_NEW_CODE')).toEqual({ text: '알 수 없는 사유', known: false });
    expect(explainReason(null)).toBeNull();
  });

  it('adds a generic line when a flag is set but no note explains it', () => {
    const notes = overviewNotes({ notes: [], partial: true, roster_truncated: true });
    expect(notes.map((n) => n.kind)).toEqual(['partial', 'roster']);
    expect(overviewNotes({ notes: [PARTIAL, ROSTER], partial: true, roster_truncated: true })).toHaveLength(2);
  });
});
