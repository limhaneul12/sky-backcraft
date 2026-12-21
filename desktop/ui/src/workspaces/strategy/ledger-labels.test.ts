import { describe, expect, it } from 'vitest';
import { SIGNAL_REASON_KO, signalOutcomeLabel } from './strategyWorkspaceModel';

// Variants of `SignalOutcome` and `ReasonCode` in crates/backcraft-contracts/src/ledger.rs. The test
// bundle cannot read Rust sources, so a new variant is added here by hand when the enum grows.
const OUTCOMES = ['EXECUTED', 'NO_ACTION', 'CAPITAL_BLOCKED', 'RULE_BLOCKED', 'EVIDENCE_UNAVAILABLE', 'ORDER_UNFILLED', 'SIGNAL_EXPIRED'];
const REASONS = [
  'START_FROM_CASH', 'BAND_ENTRY', 'BAND_EXIT', 'BREAKOUT', 'BREAKDOWN', 'HOLD_STATE', 'TREND_PULLBACK_ENTRY',
  'TREND_INVALIDATED', 'RSI_RECOVERY', 'HOLDING_TIMEOUT', 'EVIDENCE_UNAVAILABLE', 'EVIDENCE_OVERLAY', 'REBALANCE_BAND',
  'NO_ACTION', 'CAPITAL_BLOCKED', 'RULE_BLOCKED', 'QUANTITY_ROUNDED_TO_ZERO', 'SIGNAL_EXPIRED', 'WOULD_TAKE_OR_UNKNOWN',
  'PASSIVE_NOT_PENETRATED', 'PASSIVE_PARTIAL', 'PASSIVE_REMAINDER_CANCELLED', 'MARKET_FILLED', 'VOLUME_CAP',
  'TERMINAL_MARK', 'ARTIFICIAL_TERMINAL_EXIT', 'CANCELLED', 'POLICY_RULE', 'POLICY_FALLBACK', 'PROTECTION_STOP_LOSS',
  'PROTECTION_TAKE_PROFIT', 'PROTECTION_TRAILING_STOP', 'REENTRY_COOLDOWN', 'OUTSIDE_ACTIVE_WINDOW',
];

describe('ledger labels cover the Rust enums', () => {
  it('every SignalOutcome variant has a Korean label, so none renders as 결과 미상', () => {
    expect(OUTCOMES.filter((code) => !signalOutcomeLabel(code).known)).toEqual([]);
  });

  it('every ReasonCode variant has a Korean phrase', () => {
    expect(REASONS.filter((code) => !SIGNAL_REASON_KO[code])).toEqual([]);
  });

  it('an unknown outcome reads as unknown', () => {
    expect(signalOutcomeLabel('SOMETHING_NEW')).toEqual({ text: '결과 미상', known: false });
  });
});
