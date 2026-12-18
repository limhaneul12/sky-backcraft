import { describe, expect, it } from 'vitest';
import { readCapital, unexplainedKind } from './capitalView';

describe('readCapital', () => {
  it('has no view without a record: an unallocated session is not an allocation of zero', () => {
    expect(readCapital(null)).toBeNull();
    expect(readCapital(undefined)).toBeNull();
    expect(readCapital('x')).toBeNull();
    expect(readCapital([])).toBeNull();
  });

  it('keeps the server strings exactly and reads a missing or malformed field as unknown, never 0', () => {
    const view = readCapital({
      allocation: { allocated_amount_krw: '45000.5', strategy_held_funds_krw: 0 },
      account_cap: { max_account_capital_krw: '100000', account_held_funds_krw: 'not-a-number' },
      effective_limits: { max_order_notional_krw: '5000' },
      segregation: { strategy_cash: { strategy_unreserved_krw: '-12.25' } },
      currently_valid_for_new_risk: 'yes',
    });
    expect(view?.allocated).toBe('45000.5');
    expect(view?.strategyHeld).toBeNull();
    expect(view?.accountCap?.maxCapital).toBe('100000');
    expect(view?.accountCap?.heldFunds).toBeNull();
    expect(view?.accountCap?.maxOrder).toBeNull();
    expect(view?.effective.perOrder).toBe('5000');
    expect(view?.effective.exposure).toBeNull();
    expect(view?.unreserved).toBe('-12.25');
    expect(view?.availableForBuy).toBeNull();
    expect(view?.validForNewRisk).toBeNull();
  });
});

describe('unexplainedKind', () => {
  it('sends only an outflow (cash or any coin out) to the owner', () => {
    expect(unexplainedKind(null)).toBe('none');
    expect(unexplainedKind({ delta_krw: '-50000' })).toBe('outflow');
    expect(unexplainedKind({ delta_krw: '100000' })).toBe('inflow');
    // Cash in but a coin out is an outflow: it lowers the loss reference.
    expect(unexplainedKind({ delta_krw: '1000', asset_deltas: [{ delta: '-0.01' }] })).toBe('outflow');
    expect(unexplainedKind({ delta_krw: '0', asset_deltas: [{ delta: '0.01' }] })).toBe('inflow');
  });

  it('offers nothing for an incomplete or unparseable preview', () => {
    expect(unexplainedKind({ delta_krw: null })).toBe('unknown');
    expect(unexplainedKind({ delta_krw: '0' })).toBe('unknown');
    expect(unexplainedKind({ delta_krw: '1000', asset_deltas: [{ delta: 'x' }] })).toBe('unknown');
  });
});
