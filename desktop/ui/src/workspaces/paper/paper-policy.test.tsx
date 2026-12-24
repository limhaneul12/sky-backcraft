import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import type { PolicyRevision, PolicyRevisionRef } from '@/lib/contracts';
import { PaperPolicyRules } from './PaperPolicyRules';
import { latestTrade } from './liveChartFeed';
import { formatAgeSecondsKo } from './paperModel';

const REF = { policy_id: `policy-${'a'.repeat(64)}`, revision_id: `policy-revision-${'b'.repeat(64)}`, definition_digest: 'x' } as PolicyRevisionRef;

const revision = (revisionId: string): PolicyRevision =>
  ({
    snapshot: {
      reference: { ...REF, revision_id: revisionId },
      revision_number: 3,
      parent_revision_id: null,
      family: 'RULES',
      origin: 'USER',
      definition: {
        schema_version: '1',
        name: 'RSI 눌림목',
        description: '',
        program: {
          kind: 'RULES',
          program: {
            indicators: [{ id: 'rsi', indicator: { kind: 'RSI', window: 14 } }],
            states: [],
            rules: [
              {
                id: 'entry_1',
                condition: { op: 'AND', conditions: [{ op: 'COMPARE', comparison: 'LT', left: { op: 'INDICATOR', id: 'rsi' }, right: { op: 'CONSTANT', value: 30 } }, { op: 'POSITION_IS', state: 'CASH' }] },
                target: { kind: 'WEIGHT', value: { op: 'CONSTANT', value: 1 } },
              },
            ],
            fallback: { kind: 'HOLD' },
            signal_expiry: { kind: 'END_OF_RANGE' },
          },
        },
      },
    },
    request_id: 'r',
    created_at: '2026-12-01T00:00:00Z',
  }) as unknown as PolicyRevision;

function renderRules(returned: PolicyRevision) {
  const client = { getBaseUrl: () => 'http://x', fetchPolicyDetail: vi.fn().mockResolvedValue(returned) } as unknown as McpDesktopClient;
  render(
    <QueryClientProvider client={new QueryClient()}>
      <PaperPolicyRules client={client} policyRef={REF} rulesSummary="규칙 1개 · 기본 HOLD" />
    </QueryClientProvider>,
  );
  fireEvent.click(screen.getByTestId('paper-policy-rules-toggle'));
  return client;
}

describe('PaperPolicyRules', () => {
  it('asks for the session’s own revision and writes its entry rule in words', async () => {
    const client = renderRules(revision(REF.revision_id));
    const rules = await screen.findByTestId('paper-policy-rules');
    await waitFor(() => expect(rules).toHaveTextContent('RSI(14) < 30'));
    expect(rules).toHaveTextContent('포지션이 현금');
    expect(rules).toHaveTextContent('목표 비중 = 1');
    expect(client.fetchPolicyDetail).toHaveBeenCalledWith(
      { policy_id: REF.policy_id, revision_id: REF.revision_id },
      expect.anything(),
    );
  });

  it('says the read failed instead of showing another revision when the revision is unknown', async () => {
    const client = {
      getBaseUrl: () => 'http://x',
      fetchPolicyDetail: vi.fn().mockRejectedValue(new Error('INVALID_CONFIG revision')),
    } as unknown as McpDesktopClient;
    render(
      <QueryClientProvider client={new QueryClient()}>
        <PaperPolicyRules client={client} policyRef={REF} rulesSummary="" />
      </QueryClientProvider>,
    );
    fireEvent.click(screen.getByTestId('paper-policy-rules-toggle'));
    const rules = await screen.findByTestId('paper-policy-rules');
    await waitFor(() => expect(rules).toHaveTextContent('정책 규칙'));
    expect(rules).not.toHaveTextContent('RSI(14)');
  });
});

it('reads no price from an empty tape and the newest price from an unordered one', () => {
  const trade = (seq: number, at: string, price: string) => ({ sequential_id: seq, trade_at_utc: at, trade_price: price });
  expect(latestTrade({ recent_trades: [] } as never)).toBeNull();
  expect(latestTrade(undefined)).toBeNull();
  expect(
    latestTrade({ recent_trades: [trade(1, '2026-12-20T00:00:01Z', '100'), trade(3, '2026-12-20T00:00:03Z', '103'), trade(2, '2026-12-20T00:00:02Z', '102')] } as never)?.price,
  ).toBe('103');
});

it('carries 119.6 seconds into 2분 0초 instead of printing 1분 60초', () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(Date.parse('2026-12-20T00:10:00Z'));
  try {
    expect(formatAgeSecondsKo('2026-12-20T00:08:00.400Z')).toBe('2분 0초 전');
  } finally {
    vi.useRealTimers();
  }
});
