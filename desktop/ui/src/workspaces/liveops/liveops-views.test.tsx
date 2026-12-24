import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type React from 'react';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import type {
  AlexandriaDebriefReceipt,
  AutomationCapabilities,
  AutomationDailyDebrief,
  AutomationOrderView,
  AutomationSessionView,
  LiveOpsBundleResponse,
} from '@/lib/contracts';
import { selectMatchingDebriefReceipt } from '@/lib/liveops/debriefReceipt';
import { WorkbenchProvider } from '@/state/workbench';
import { ReviewSection } from '@/workspaces/activity/ReviewSection';
import { OrdersTab } from './OrdersTab';

function renderInShell(node: React.ReactNode) {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider initialBalanceMasked disableAutoBootstrap>{node}</WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const order = (state: AutomationOrderView['state'], id: string): AutomationOrderView =>
  ({
    client_identifier: id,
    intent_id: 'intent-1',
    side: 'BID',
    state,
    executed_volume: '0.001',
    created_at_utc: '2026-12-07T00:00:00Z',
  }) as AutomationOrderView;

const capabilities = (canCancel: boolean) => ({ can_cancel_order: canCancel }) as AutomationCapabilities;

describe('OrdersTab cancel column', () => {
  it('offers cancel button only on open rows and only while the server capability is true', () => {
    const onCancel = vi.fn();
    const orders = [order('PARTIALLY_FILLED', 'ord-open'), order('FILLED', 'ord-done')];
    const view = renderInShell(
      <OrdersTab mode="LIVE" orders={orders} capabilities={capabilities(true)} realtimeStatus={null} onCancel={onCancel} />,
    );
    const buttons = screen.getAllByRole('button', { name: '주문 취소' });
    expect(buttons).toHaveLength(1);
    fireEvent.click(buttons[0]!);
    expect(onCancel).toHaveBeenCalledWith('ord-open');
    view.unmount();

    renderInShell(
      <OrdersTab mode="LIVE" orders={orders} capabilities={capabilities(false)} realtimeStatus={null} onCancel={onCancel} />,
    );
    expect(screen.queryByRole('button', { name: '주문 취소' })).not.toBeInTheDocument();
  });
});

function makeAutomationSession(overrides: Partial<AutomationSessionView> = {}): AutomationSessionView {
  const now = '2026-12-08T00:00:00Z';
  return {
    session_id: 'sess-live-1',
    account_identity: 'acct-upbit-1',
    mode: 'LIVE',
    state: 'RUNNING',
    sequence: 5,
    policy_ref: {
      policy_id: 'pol-1',
      revision_id: 'rev-1',
      definition_digest: 'a'.repeat(64),
    },
    market: 'KRW-BTC',
    decision_interval: 'h1',
    risk: {
      max_order_notional_krw: '100000',
      max_daily_notional_krw: '500000',
      max_asset_exposure_krw: '300000',
      max_daily_loss_krw: '50000',
      max_open_orders: 2,
      max_orders_per_interval: 1,
      max_balance_age_seconds: 60,
      max_feed_age_seconds: 120,
    },
    created_at_utc: now,
    updated_at_utc: now,
    last_finalized_candle_at: now,
    last_balance_observed_at: now,
    unresolved_order_count: 0,
    fill_count: 2,
    recovery_reason: null,
    account_risk: {
      balance: {
        source: 'UPBIT_LIVE_READ',
        observed_at_utc: now,
        received_at_utc: now,
        freshness: 'FRESH',
        quote_currency: 'KRW',
        quote_total: '4820450',
        quote_free: '4820450',
        quote_exchange_locked: '0',
        quote_local_reserved: '0',
        base_currency: 'BTC',
        base_total: '0',
        base_free: '0',
        base_exchange_locked: '0',
        base_local_reserved: '0',
      },
      risk: {
        daily_notional_used_krw: '100000',
        daily_notional_limit_krw: '500000',
        daily_loss_used_krw: '5000',
        daily_loss_limit_krw: '50000',
        asset_exposure_krw: '0',
        asset_exposure_limit_krw: '300000',
        open_order_count: 0,
        open_order_limit: 2,
        orders_in_interval: 0,
        orders_per_interval_limit: 1,
        emergency_latched: false,
        live_grant_active: false,
      },
      effective_loss: {
        basis: 'UTC_DAY_BASELINE',
        limit_krw: '50000',
        used_krw: '5000',
        admission_blocked: false,
        block_reasons: [],
      },
      feed: {
        source: 'UPBIT_PUBLIC_FEED',
        observation_close_at_utc: now,
        received_at_utc: now,
        freshness: 'FRESH',
      },
      capabilities: {
        can_pause: true,
        can_resume: false,
        can_stop: true,
        can_cancel_order: false,
        can_submit_orders: false,
        live_effects_enabled: false,
        explicit_approval_required: false,
      },
      mock_assumptions: null,
      admission_block_reasons: ['LIVE_TRADING_DISABLED'],
    },
    ...overrides,
  };
}

describe('daily debrief Alexandria receipt verification', () => {
  const NOW = '2026-12-08T00:00:00Z';
  const MATCHING_DIGEST = 'd'.repeat(64);
  const DIFFERENT_DIGEST = 'e'.repeat(64);

  function makeDebrief(overrides: Partial<AutomationDailyDebrief> = {}): AutomationDailyDebrief {
    return {
      schema_version: 'spot-lab-automation-daily-debrief-v1',
      session_id: 'sess-live-1',
      account_identity: 'acct-upbit-1',
      mode: 'LIVE',
      kst_date: '2026-12-08',
      kst_day_start_utc: '2026-12-07T15:00:00Z',
      kst_day_end_utc: '2026-12-08T15:00:00Z',
      observed_until_utc: NOW,
      missing_from_utc: null,
      completeness: 'PARTIAL_CUTOFF',
      source_digest: MATCHING_DIGEST,
      opening_equity_krw: '10000000',
      observed_equity_krw: '10050000',
      observed_equity_at_utc: NOW,
      account_equity_change_krw: '50000',
      intraday_realized_pnl_krw: '50000',
      intraday_net_pnl_krw: '49500',
      cumulative_session_net_pnl_krw: '49500',
      session_mark_at_utc: NOW,
      intraday_fees_krw: '500',
      executed_fill_count: 1,
      late_received_fill_count: 0,
      balance_reconciliation_delta_krw: '0',
      balance_reconciled: true,
      unavailable_reasons: [],
      alexandria_receipt: null,
      ...overrides,
    };
  }

  function makeReceipt(overrides: Partial<AlexandriaDebriefReceipt> = {}): AlexandriaDebriefReceipt {
    const account = overrides.account_identity ?? 'acct-upbit-1';
    const kstDate = overrides.kst_date ?? '2026-12-08';
    return {
      mode: 'LIVE',
      account_identity: account,
      kst_date: kstDate,
      logical_key: `backcraft/daily-debrief/${account}/${kstDate}`,
      source_digest: MATCHING_DIGEST,
      note_id: 'alex-note-20261208',
      note_content_hash: 'c'.repeat(64),
      canonical_identity_resolved: true,
      source_readable: true,
      indexed: null,
      duplicate_safe: true,
      vector_indexed: null,
      graph_linked: null,
      temporal_linked: null,
      provider_verified_at_utc: NOW,
      observed_at_utc: NOW,
      ...overrides,
    };
  }

  /** The 실거래 review section, which binds the receipt to the debrief it shows. */
  function renderDailyReviewWithDebrief(options: {
    dailyDebrief: AutomationDailyDebrief | null;
    latestReceipt: AlexandriaDebriefReceipt | null;
  }) {
    const session = makeAutomationSession();
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:49999',
      automationSessionPerformance: () => new Promise(() => {}),
    } as unknown as McpDesktopClient;
    const bundle = {
      server_kst_date: options.dailyDebrief?.kst_date ?? '2026-12-08',
      server_utc_date: '2026-12-08',
      baseline: {
        session_id: session.session_id,
        account_identity: session.account_identity,
        mode: 'LIVE',
        day_utc: '2026-12-08',
        admission_blocked: false,
        block_reasons: [],
        baseline: null,
      },
      dashboard: {
        session,
        observed_at_utc: NOW,
        feed_observed_at_utc: NOW,
        market_readiness: null,
        market_regime: null,
        entry_readiness: null,
        daily_debrief: options.dailyDebrief,
        latest_alexandria_receipt: options.latestReceipt,
        review: null,
        review_limit_reached: false,
      },
    } as unknown as LiveOpsBundleResponse;
    const { container } = renderInShell(
      <ReviewSection client={client} bundle={bundle} session={session} kstDate={bundle.server_kst_date} onKstDateChange={() => {}} />,
    );
    return container;
  }

  it('keeps the selected debrief unconfirmed when dashboard.latest_alexandria_receipt is for another KST date', async () => {
    const blotter = renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({ kst_date: '2026-12-08', alexandria_receipt: null }),
      latestReceipt: makeReceipt({ kst_date: '2026-12-07' }),
    });

    await waitFor(() =>
      expect(within(blotter).getByText('해당 일자의 복기 영수증이 아직 없습니다.')).toBeInTheDocument(),
    );
    expect(within(blotter).queryByRole('list', { name: '복기 영수증 검증' })).not.toBeInTheDocument();
  });

  it('keeps the selected debrief unconfirmed when dashboard.latest_alexandria_receipt has a mismatched source_digest', async () => {
    const blotter = renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: MATCHING_DIGEST,
        alexandria_receipt: null,
      }),
      latestReceipt: makeReceipt({
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: DIFFERENT_DIGEST,
      }),
    });

    await waitFor(() =>
      expect(within(blotter).getByText('해당 일자의 복기 영수증이 아직 없습니다.')).toBeInTheDocument(),
    );
    expect(within(blotter).queryByRole('list', { name: '복기 영수증 검증' })).not.toBeInTheDocument();
  });

  it('renders confirmed receipt evidence when kst_date, account_identity, mode, and source_digest all match', async () => {
    const matchingReceipt = makeReceipt({
      kst_date: '2026-12-08',
      account_identity: 'acct-upbit-1',
      mode: 'LIVE',
      source_digest: MATCHING_DIGEST,
    });
    const blotter = renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: MATCHING_DIGEST,
        alexandria_receipt: null,
      }),
      latestReceipt: matchingReceipt,
    });

    const receiptList = await within(blotter).findByRole('list', { name: '복기 영수증 검증' });
    expect(receiptList).toHaveTextContent('원본 읽기: 예');
    expect(receiptList).toHaveTextContent('식별자 검증: 예');
    expect(receiptList).toHaveTextContent('색인 반영: 미제공');
    expect(within(blotter).queryByText('해당 일자의 복기 영수증이 아직 없습니다.')).not.toBeInTheDocument();
  });

  it('fails closed on null debrief, account/mode mismatch, or mismatched debrief.alexandria_receipt', () => {
    const baseDebrief = makeDebrief();
    const matching = makeReceipt();

    expect(selectMatchingDebriefReceipt(null, matching)).toBeNull();
    expect(selectMatchingDebriefReceipt(baseDebrief, makeReceipt({ account_identity: 'acct-other' }))).toBeNull();
    expect(selectMatchingDebriefReceipt(baseDebrief, makeReceipt({ mode: 'MOCK' }))).toBeNull();
    expect(
      selectMatchingDebriefReceipt(
        makeDebrief({ alexandria_receipt: makeReceipt({ source_digest: DIFFERENT_DIGEST }) }),
        makeReceipt({ kst_date: '2026-12-07' }),
      ),
    ).toBeNull();
    expect(
      selectMatchingDebriefReceipt(makeDebrief({ source_digest: '' }), makeReceipt({ source_digest: '' })),
    ).toBeNull();

    const attached = makeReceipt({ note_id: 'alex-note-attached' });
    expect(selectMatchingDebriefReceipt(makeDebrief({ alexandria_receipt: attached }), matching)).toBe(attached);
    expect(selectMatchingDebriefReceipt(baseDebrief, matching)).toBe(matching);
  });

  it('keeps the selected session unconfirmed when only another session receipt exists on the same date, account, and mode', async () => {
    const siblingOnlyCompositeReceipt = makeReceipt({
      kst_date: '2026-12-08',
      account_identity: 'acct-upbit-1',
      mode: 'LIVE',
      source_digest: 'f'.repeat(64),
      source_digest_version: 'ACCOUNT_COMPOSITE_V1',
      session_digests: [
        {
          session_id: 'sess-live-other',
          source_digest: DIFFERENT_DIGEST,
          source_digest_version: 'V31_RECEIPT_SEQUENCE',
        },
      ],
    });
    const blotter = renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({
        session_id: 'sess-live-1',
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: MATCHING_DIGEST,
        alexandria_receipt: null,
      }),
      latestReceipt: siblingOnlyCompositeReceipt,
    });

    await waitFor(() =>
      expect(within(blotter).getByText('해당 일자의 복기 영수증이 아직 없습니다.')).toBeInTheDocument(),
    );
    expect(within(blotter).queryByRole('list', { name: '복기 영수증 검증' })).not.toBeInTheDocument();
  });

  it('renders confirmed receipt evidence when a composite receipt explicitly binds the selected session digest', async () => {
    const compositeReceipt = makeReceipt({
      kst_date: '2026-12-08',
      account_identity: 'acct-upbit-1',
      mode: 'LIVE',
      source_digest: 'f'.repeat(64),
      source_digest_version: 'ACCOUNT_COMPOSITE_V1',
      session_digests: [
        {
          session_id: 'sess-live-1',
          source_digest: MATCHING_DIGEST,
          source_digest_version: 'V31_RECEIPT_SEQUENCE',
        },
        {
          session_id: 'sess-live-2',
          source_digest: DIFFERENT_DIGEST,
          source_digest_version: 'V31_RECEIPT_SEQUENCE',
        },
      ],
    });
    const blotter = renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({
        session_id: 'sess-live-1',
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: MATCHING_DIGEST,
        alexandria_receipt: compositeReceipt,
      }),
      latestReceipt: compositeReceipt,
    });

    const receiptList = await within(blotter).findByRole('list', { name: '복기 영수증 검증' });
    expect(receiptList).toHaveTextContent('원본 읽기: 예');
    expect(receiptList).toHaveTextContent('식별자 검증: 예');
    expect(within(blotter).queryByText('해당 일자의 복기 영수증이 아직 없습니다.')).not.toBeInTheDocument();
  });

  it('fails closed for composite receipts missing the selected session, duplicate session entries, or server-side partial/pre-v31 rejection', () => {
    const baseDebrief = makeDebrief({
      session_id: 'sess-live-1',
      source_digest: MATCHING_DIGEST,
      alexandria_receipt: null,
    });

    const otherSessionOnly = makeReceipt({
      source_digest: 'f'.repeat(64),
      session_digests: [{ session_id: 'sess-live-2', source_digest: MATCHING_DIGEST }],
    });
    expect(selectMatchingDebriefReceipt(baseDebrief, otherSessionOnly)).toBeNull();

    const wrongDigestForSelectedSession = makeReceipt({
      source_digest: 'f'.repeat(64),
      session_digests: [
        { session_id: 'sess-live-1', source_digest: DIFFERENT_DIGEST },
        { session_id: 'sess-live-2', source_digest: MATCHING_DIGEST },
      ],
    });
    expect(selectMatchingDebriefReceipt(baseDebrief, wrongDigestForSelectedSession)).toBeNull();

    const duplicateSessionIds = makeReceipt({
      source_digest: 'f'.repeat(64),
      session_digests: [
        { session_id: 'sess-live-1', source_digest: MATCHING_DIGEST },
        { session_id: 'sess-live-1', source_digest: MATCHING_DIGEST },
      ],
    });
    expect(selectMatchingDebriefReceipt(baseDebrief, duplicateSessionIds)).toBeNull();

    const validComposite = makeReceipt({
      source_digest: 'f'.repeat(64),
      session_digests: [
        { session_id: 'sess-live-1', source_digest: MATCHING_DIGEST },
        { session_id: 'sess-live-2', source_digest: DIFFERENT_DIGEST },
      ],
    });
    expect(selectMatchingDebriefReceipt(baseDebrief, validComposite)).toBe(validComposite);

    // Server-side fail-closed reasons must never be overridden by latest_alexandria_receipt.
    expect(
      selectMatchingDebriefReceipt(
        makeDebrief({
          session_id: 'sess-live-1',
          source_digest: MATCHING_DIGEST,
          alexandria_receipt: null,
          unavailable_reasons: ['ALEXANDRIA_RECEIPT_PARTIAL_SESSION_COVERAGE'],
        }),
        validComposite,
      ),
    ).toBeNull();
    expect(
      selectMatchingDebriefReceipt(
        makeDebrief({
          session_id: 'sess-live-1',
          source_digest: MATCHING_DIGEST,
          alexandria_receipt: null,
          unavailable_reasons: ['ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY'],
        }),
        makeReceipt(),
      ),
    ).toBeNull();
  });
});
