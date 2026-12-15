import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import {
  McpDesktopClient,
  type MarketCatalogQueryDto,
  type MarketCatalogSnapshotDto,
  type MarketMicrostructureQueryDto,
  type MarketMicrostructureSnapshotDto,
  type OrderbookSnapshotDto,
} from '@/lib/api';
import { WorkbenchProvider } from '@/state/workbench';
import {
  MarketOrderbookAndTradesPanel,
  type MarketOrderbookAndTradesPanelProps,
} from '../MarketOrderbookAndTradesPanel';

function makeOrderbook(overrides: Partial<OrderbookSnapshotDto> = {}): OrderbookSnapshotDto {
  return {
    market: 'KRW-BTC',
    provider_at_utc: '2026-12-15T06:00:04Z',
    observed_at_utc: '2026-12-15T06:00:04.200Z',
    total_ask_size: '4.50000000',
    total_bid_size: '5.50000000',
    best_ask_price: '142010000',
    best_bid_price: '142000000',
    mid_price_krw: '142005000',
    spread_krw: '10000',
    spread_bps: '0.7042',
    imbalance_ratio: '0.100000',
    // Deliberately out-of-order units to verify deterministic Decimal sorting
    units: [
      {
        ask_price: '142020000',
        bid_price: '141990000',
        ask_size: '1.25000000',
        bid_size: '0.75000000',
      },
      {
        ask_price: '142010000',
        bid_price: '142000000',
        ask_size: '0.50012345',
        bid_size: '2.00054321',
      },
      {
        ask_price: '142030000',
        bid_price: '141980000',
        ask_size: '2.74987655',
        bid_size: '2.74945679',
      },
    ],
    origin: 'UPBIT_WEBSOCKET',
    ...overrides,
  };
}

function makeSnapshot(
  overrides: Partial<MarketMicrostructureSnapshotDto> = {},
): MarketMicrostructureSnapshotDto {
  return {
    market: 'KRW-BTC',
    evaluated_at_utc: '2026-12-15T06:00:05Z',
    orderbook_source: 'REALTIME_WEBSOCKET',
    trades_source: 'REALTIME_WEBSOCKET',
    orderbook: makeOrderbook(),
    recent_trades: [
      {
        market: 'KRW-BTC',
        sequential_id: 90002,
        trade_at_utc: '2026-12-15T06:00:04Z',
        observed_at_utc: '2026-12-15T06:00:04.100Z',
        trade_price: '142010000',
        trade_volume: '0.01234567',
        notional_krw: '1753208.5967',
        ask_bid: 'BID',
        change: 'RISE',
        change_price: '100000',
        prev_closing_price: '141910000',
        best_ask_price: '142010000',
        best_bid_price: '142000000',
        origin: 'UPBIT_WEBSOCKET',
      },
      {
        market: 'KRW-BTC',
        sequential_id: 90001,
        trade_at_utc: '2026-12-15T06:00:02Z',
        observed_at_utc: '2026-12-15T06:00:02.100Z',
        trade_price: '142000000',
        trade_volume: '0.00500000',
        notional_krw: '710000',
        ask_bid: 'ASK',
        change: 'EVEN',
        change_price: '0',
        prev_closing_price: '142000000',
        best_ask_price: '142010000',
        best_bid_price: '142000000',
        origin: 'UPBIT_WEBSOCKET',
      },
    ],
    trade_summary: {
      tick_count: 2,
      buy_tick_count: 1,
      sell_tick_count: 1,
      buy_volume: '0.01234567',
      sell_volume: '0.00500000',
      buy_notional_krw: '1753208.5967',
      sell_notional_krw: '710000',
      net_buy_volume: '0.00734567',
      trade_intensity_pct: '246.9134',
      buy_volume_ratio: '0.711743',
      window_start_utc: '2026-12-15T06:00:02Z',
      window_end_utc: '2026-12-15T06:00:04Z',
    },
    liquidity_estimate: null,
    ...overrides,
  };
}

function makeCatalog(
  overrides: Partial<MarketCatalogSnapshotDto> = {},
): MarketCatalogSnapshotDto {
  const noCaution = {
    price_fluctuations: false,
    trading_volume_soaring: false,
    deposit_amount_soaring: false,
    global_price_differences: false,
    concentration_of_small_accounts: false,
  };
  return {
    observed_at_utc: '2026-12-15T06:00:00Z',
    total_krw_markets: 152,
    warning_market_count: 3,
    origin: 'UPBIT_PUBLIC_REST',
    items: [
      {
        market: 'KRW-BTC',
        korean_name: '비트코인',
        english_name: 'Bitcoin',
        investment_warning: false,
        caution: noCaution,
      },
      {
        market: 'KRW-SOL',
        korean_name: '솔라나',
        english_name: 'Solana',
        investment_warning: false,
        caution: noCaution,
      },
      {
        market: 'KRW-DOGE',
        korean_name: '도지코인',
        english_name: 'Dogecoin',
        investment_warning: false,
        caution: { ...noCaution, trading_volume_soaring: true },
      },
      {
        market: 'KRW-PEPE',
        korean_name: '페페',
        english_name: 'Pepe',
        investment_warning: true,
        caution: {
          ...noCaution,
          price_fluctuations: true,
          global_price_differences: true,
        },
      },
    ],
    ...overrides,
  };
}

function createRecordingFetchMock() {
  const calls: MarketMicrostructureQueryDto[] = [];
  const fetchMock = vi.fn(async (params?: MarketMicrostructureQueryDto) => {
    calls.push(params ?? {});
    return makeSnapshot({ market: params?.market ?? 'KRW-BTC' });
  });
  return { calls, fetchMock };
}

function createRecordedDesktopClient(responsePayload: unknown) {
  const requests: Array<{ url: string; method: string; body: unknown }> = [];
  const fetchFn = vi.fn<typeof fetch>(async (input, init) => {
    requests.push({
      url: String(input),
      method: init?.method ?? 'GET',
      body: init?.body ? JSON.parse(String(init.body)) : undefined,
    });
    return new Response(JSON.stringify(responsePayload), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  });
  const client = new McpDesktopClient({
    baseUrl: 'http://127.0.0.1:49999',
    token: 'a'.repeat(64),
    fetchFn,
  });
  return { client, requests };
}

function renderPanel(
  fetchMarketMicrostructure: (
    params?: MarketMicrostructureQueryDto,
  ) => Promise<MarketMicrostructureSnapshotDto>,
  props: MarketOrderbookAndTradesPanelProps = {},
  options?: {
    fetchMarketCatalog?: (query?: MarketCatalogQueryDto) => Promise<MarketCatalogSnapshotDto>;
  },
) {
  const client = {
    getBaseUrl: () => 'http://127.0.0.1:49999',
    getToken: () => 'a'.repeat(64),
    fetchMarketMicrostructure,
    ...(options?.fetchMarketCatalog ? { fetchMarketCatalog: options.fetchMarketCatalog } : {}),
  } as unknown as McpDesktopClient;

  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });

  return render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider
        initialClient={client}
        initialTransportMode="TAURI_CONNECTED"
        disableAutoBootstrap
      >
        <MarketOrderbookAndTradesPanel {...props} />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

describe('MarketOrderbookAndTradesPanel', () => {
  it('renders asks descending into best_ask above spread, bids descending from best_bid below spread, exact Decimal tooltips, and explicit Korean 매수/매도 labels', async () => {
    const fetchMock = vi.fn(async () => makeSnapshot());
    renderPanel(fetchMock, { pinnedMarket: 'KRW-BTC', syncLabel: '선택 세션 연동' });

    await waitFor(() => expect(screen.getByTestId('orderbook-pane')).toBeInTheDocument());

    // Source badge & KST observation time (06:00:04 UTC = 15:00:04 KST)
    expect(screen.getByText('실시간 WS')).toBeInTheDocument();
    expect(screen.getByTestId('microstructure-observed-clock')).toHaveTextContent('15:00:04 KST');
    expect(screen.getByTestId('microstructure-market-badge')).toHaveTextContent('KRW-BTC');
    expect(screen.getByText('선택 세션 연동')).toBeInTheDocument();

    // Ask ordering: highest ask (142,030,000) -> 142,020,000 -> best_ask (142,010,000) directly above spread
    const askRows = screen.getAllByTestId('orderbook-ask-row');
    expect(askRows).toHaveLength(3);
    expect(askRows[0]).toHaveTextContent('142,030,000');
    expect(askRows[0]).toHaveTextContent('매도');
    expect(askRows[0]).toHaveAttribute('data-best', 'false');
    expect(askRows[1]).toHaveTextContent('142,020,000');
    expect(askRows[2]).toHaveTextContent('142,010,000');
    expect(askRows[2]).toHaveAttribute('data-best', 'true');
    // Exact Decimal string preserved in tooltip
    expect(within(askRows[2]!).getByTitle('0.50012345')).toBeInTheDocument();
    expect(within(askRows[2]!).getByTitle('142010000')).toBeInTheDocument();

    // Bid ordering: best_bid (142,000,000) directly below spread -> 141,990,000 -> 141,980,000
    const bidRows = screen.getAllByTestId('orderbook-bid-row');
    expect(bidRows).toHaveLength(3);
    expect(bidRows[0]).toHaveTextContent('142,000,000');
    expect(bidRows[0]).toHaveTextContent('매수');
    expect(bidRows[0]).toHaveAttribute('data-best', 'true');
    expect(within(bidRows[0]!).getByTitle('2.00054321')).toBeInTheDocument();
    expect(bidRows[1]).toHaveTextContent('141,990,000');
    expect(bidRows[2]).toHaveTextContent('141,980,000');

    // Spread strip & exact tooltips
    const spreadStrip = screen.getByTestId('orderbook-spread-strip');
    expect(spreadStrip).toHaveTextContent('₩10,000');
    expect(spreadStrip).toHaveTextContent('0.7 bps');
    expect(spreadStrip).toHaveTextContent('₩142,005,000');
    expect(within(spreadStrip).getByTitle('0.7042')).toBeInTheDocument();

    // Imbalance footer
    const footer = screen.getByTestId('orderbook-imbalance-footer');
    expect(footer).toHaveTextContent('+10.00%');
    expect(within(footer).getByTitle('0.100000')).toBeInTheDocument();

    // Trade tape: explicit 매수/매도 chips, KST time, exact Decimal tooltips
    const tradeRows = screen.getAllByTestId('trade-tick-row');
    expect(tradeRows).toHaveLength(2);
    expect(tradeRows[0]).toHaveTextContent('15:00:04');
    expect(tradeRows[0]).toHaveTextContent('매수');
    expect(within(tradeRows[0]!).getByTitle('0.01234567')).toBeInTheDocument();
    expect(within(tradeRows[0]!).getByTitle('1753208.5967')).toBeInTheDocument();
    expect(tradeRows[1]).toHaveTextContent('15:00:02');
    expect(tradeRows[1]).toHaveTextContent('매도');

    // Trade intensity formatted cleanly
    expect(screen.getByTestId('trade-intensity-value')).toHaveTextContent('246.9%');
    expect(screen.getByTestId('trade-intensity-value')).toHaveAttribute('title', '246.9134');

    // Observer boundary: no order submission controls
    expect(screen.queryByRole('button', { name: /매수 주문|매도 주문|주문 실행|전송/ })).toBeNull();
  });

  it('displays honest non-zero fallback when trade_intensity_pct and imbalance_ratio are null (sell_volume == 0)', async () => {
    const snapshot = makeSnapshot({
      orderbook: makeOrderbook({
        imbalance_ratio: null,
      }),
      trade_summary: {
        tick_count: 1,
        buy_tick_count: 1,
        sell_tick_count: 0,
        buy_volume: '0.05000000',
        sell_volume: '0',
        buy_notional_krw: '7100500',
        sell_notional_krw: '0',
        net_buy_volume: '0.05000000',
        trade_intensity_pct: null,
        buy_volume_ratio: '1',
        window_start_utc: '2026-12-15T06:00:04Z',
        window_end_utc: '2026-12-15T06:00:04Z',
      },
    });
    renderPanel(async () => snapshot, { pinnedMarket: 'KRW-BTC' });

    await waitFor(() => expect(screen.getByTestId('trade-intensity-value')).toBeInTheDocument());
    expect(screen.getByTestId('trade-intensity-value')).toHaveTextContent('— (매도체결 없음)');
    expect(screen.getByTestId('trade-intensity-value')).not.toHaveTextContent('0%');
    expect(screen.getByTestId('orderbook-imbalance-footer')).toHaveTextContent('— (미산출)');
  });

  it('shows spread guard warning and slippage guard warning when risk limits are exceeded, and pass state when within limits', async () => {
    const blockedSnapshot = makeSnapshot({
      orderbook: makeOrderbook({
        spread_krw: '500000',
        spread_bps: '35.2500',
      }),
      liquidity_estimate: {
        side: 'BID',
        fully_fillable: true,
        levels_consumed: 4,
        requested_quote_krw: '5000000',
        requested_base_volume: null,
        filled_quote_krw: '5000000',
        filled_base_volume: '0.0351',
        unfilled_quote_krw: '0',
        unfilled_base_volume: '0',
        reference_top_price_krw: '142010000',
        estimated_vwap_krw: '142450142.45',
        worst_price_krw: '142600000',
        estimated_slippage_vs_top_bps: '30.9900',
        estimated_effective_cost_vs_mid_bps: '48.6000',
      },
    });

    const fetchMock = vi.fn(async () => blockedSnapshot);
    const { unmount } = renderPanel(fetchMock, {
      pinnedMarket: 'KRW-BTC',
      estimateNotionalKrw: '5000000',
      riskGuard: { maxSpreadBps: 20, maxEstimatedSlippageBps: 25, maxOrderbookAgeSeconds: 15 },
    });

    await waitFor(() => expect(screen.getByTestId('spread-guard-status')).toBeInTheDocument());
    expect(screen.getByTestId('spread-guard-status')).toHaveTextContent(
      '스프레드 한도 초과 — 진입 차단',
    );
    expect(screen.getByTestId('liquidity-estimate-strip')).toHaveTextContent(
      '슬리피지 한도 초과 — 진입 차단',
    );
    expect(screen.getByTestId('liquidity-estimate-strip')).toHaveTextContent('4호가 소진');
    expect(fetchMock).toHaveBeenCalledWith(
      expect.objectContaining({
        market: 'KRW-BTC',
        estimate_side: 'BID',
        estimate_notional_krw: '5000000',
      }),
      expect.any(AbortSignal),
    );
    unmount();

    // Within limits + insufficient depth check
    const okSnapshot = makeSnapshot({
      orderbook: makeOrderbook({
        spread_bps: '4.5000',
      }),
      liquidity_estimate: {
        side: 'BID',
        fully_fillable: false,
        levels_consumed: 15,
        requested_quote_krw: '900000000',
        requested_base_volume: null,
        filled_quote_krw: '400000000',
        filled_base_volume: '2.8',
        unfilled_quote_krw: '500000000',
        unfilled_base_volume: '0',
        reference_top_price_krw: '142010000',
        estimated_vwap_krw: '142857142.85',
        worst_price_krw: '143000000',
        estimated_slippage_vs_top_bps: '59.6500',
        estimated_effective_cost_vs_mid_bps: '60.0000',
      },
    });
    renderPanel(async () => okSnapshot, {
      pinnedMarket: 'KRW-BTC',
      estimateNotionalKrw: '900000000',
      riskGuard: { maxSpreadBps: 20, maxEstimatedSlippageBps: 25 },
    });

    await waitFor(() => expect(screen.getByTestId('spread-guard-status')).toBeInTheDocument());
    expect(screen.getByTestId('spread-guard-status')).toHaveTextContent('스프레드 한도 이내');
    expect(screen.getByTestId('liquidity-estimate-strip')).toHaveTextContent(
      '호가 깊이 부족 — 전량 체결 불가',
    );
  });

  it('shows REST snapshot badge, stale orderbook warning, empty panes, and error state honestly', async () => {
    const staleRestSnapshot = makeSnapshot({
      evaluated_at_utc: '2026-12-15T06:00:30Z',
      orderbook_source: 'REST_SNAPSHOT',
      trades_source: 'REST_SNAPSHOT',
      orderbook: makeOrderbook({
        provider_at_utc: '2026-12-15T06:00:05Z',
      }),
    });

    const { unmount } = renderPanel(async () => staleRestSnapshot, {
      pinnedMarket: 'KRW-ETH',
      riskGuard: { maxOrderbookAgeSeconds: 15 },
    });

    await waitFor(() => expect(screen.getByText('REST 스냅샷')).toBeInTheDocument());
    expect(screen.getByText('호가 지연 · 25초')).toBeInTheDocument();
    unmount();

    // Empty orderbook and trades
    const emptySnapshot = makeSnapshot({
      orderbook_source: null,
      trades_source: null,
      orderbook: null,
      recent_trades: [],
      trade_summary: {
        tick_count: 0,
        buy_tick_count: 0,
        sell_tick_count: 0,
        buy_volume: '0',
        sell_volume: '0',
        buy_notional_krw: '0',
        sell_notional_krw: '0',
        net_buy_volume: '0',
        trade_intensity_pct: null,
        buy_volume_ratio: null,
        window_start_utc: null,
        window_end_utc: null,
      },
    });
    const view2 = renderPanel(async () => emptySnapshot, { pinnedMarket: 'KRW-XRP' });
    await waitFor(() => expect(screen.getByTestId('orderbook-empty')).toBeInTheDocument());
    expect(screen.getByTestId('trade-tape-empty')).toBeInTheDocument();
    expect(screen.getByText('수신 대기')).toBeInTheDocument();
    view2.unmount();

    // Error state
    renderPanel(async () => {
      throw new Error('upstream 503');
    }, { pinnedMarket: 'KRW-BTC' });
    await waitFor(() => expect(screen.getByTestId('microstructure-error')).toBeInTheDocument());
    expect(screen.getByTestId('microstructure-error')).toHaveTextContent('upstream 503');
    expect(screen.getByRole('button', { name: '재조회' })).toBeInTheDocument();
  });

  it('supports unpinned market switching and level depth toggling', async () => {
    const { calls, fetchMock } = createRecordingFetchMock();

    renderPanel(fetchMock);

    await waitFor(() => expect(screen.getByTestId('orderbook-pane')).toBeInTheDocument());
    expect(calls[0]).toMatchObject({ market: 'KRW-BTC', orderbook_levels: 15 });

    fireEvent.click(screen.getByRole('button', { name: 'KRW-ETH' }));
    await waitFor(() =>
      expect(calls.some((c) => c.market === 'KRW-ETH' && c.orderbook_levels === 15)).toBe(true),
    );

    fireEvent.click(screen.getByRole('button', { name: '10호가' }));
    await waitFor(() =>
      expect(calls.some((c) => c.market === 'KRW-ETH' && c.orderbook_levels === 10)).toBe(true),
    );
  });

  it('calls POST /desktop/ui/market-microstructure via McpDesktopClient with pinned DTO shape', async () => {
    const { client, requests } = createRecordedDesktopClient(makeSnapshot());
    const result = await client.fetchMarketMicrostructure({
      market: 'KRW-BTC',
      source: 'realtime_or_rest',
      orderbook_levels: 15,
      trade_limit: 40,
      estimate_side: 'BID',
      estimate_notional_krw: '250000',
    });

    expect(result.market).toBe('KRW-BTC');
    expect(requests).toEqual([
      {
        url: 'http://127.0.0.1:49999/desktop/ui/market-microstructure',
        method: 'POST',
        body: {
          market: 'KRW-BTC',
          source: 'realtime_or_rest',
          orderbook_levels: 15,
          trade_limit: 40,
          estimate_side: 'BID',
          estimate_notional_krw: '250000',
        },
      },
    ]);
  });

  it('supports quick-switching to KRW-SOL and KRW-DOGE from default pills', async () => {
    const { calls, fetchMock } = createRecordingFetchMock();

    renderPanel(fetchMock);
    await waitFor(() => expect(screen.getByTestId('orderbook-pane')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: 'KRW-SOL' }));
    await waitFor(() => expect(calls.some((c) => c.market === 'KRW-SOL')).toBe(true));

    fireEvent.click(screen.getByRole('button', { name: 'KRW-DOGE' }));
    await waitFor(() => expect(calls.some((c) => c.market === 'KRW-DOGE')).toBe(true));
  });

  it('searches full KRW market catalog by Korean name, selects KRW-PEPE, and displays investment warning & Korean name', async () => {
    const { calls, fetchMock } = createRecordingFetchMock();
    const catalogMock = vi.fn(async () => makeCatalog());

    renderPanel(fetchMock, {}, { fetchMarketCatalog: catalogMock });
    await waitFor(() => expect(screen.getByTestId('orderbook-pane')).toBeInTheDocument());

    // Open searchable market picker
    const toggleBtn = screen.getByRole('button', { name: '마켓 검색' });
    expect(toggleBtn).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(toggleBtn);
    expect(toggleBtn).toHaveAttribute('aria-expanded', 'true');

    const directory = await screen.findByTestId('market-catalog-directory');
    const searchInput = within(directory).getByRole('textbox', { name: '전체 KRW 마켓 검색' });

    // Search by Korean name: 솔라나
    fireEvent.change(searchInput, { target: { value: '솔라나' } });
    const solItems = within(directory).getAllByTestId('catalog-market-item');
    expect(solItems).toHaveLength(1);
    expect(solItems[0]).toHaveTextContent('KRW-SOL');
    expect(solItems[0]).toHaveTextContent('솔라나');

    // Search by Korean name: 페페 (investment_warning = true, 2 active caution flags)
    fireEvent.change(searchInput, { target: { value: '페페' } });
    const pepeItems = within(directory).getAllByTestId('catalog-market-item');
    expect(pepeItems).toHaveLength(1);
    expect(pepeItems[0]).toHaveTextContent('KRW-PEPE');
    expect(pepeItems[0]).toHaveTextContent('투자유의');
    expect(pepeItems[0]).toHaveTextContent('주의 2');

    // Select KRW-PEPE -> closes picker, calls microstructure for KRW-PEPE, renders custom pill + warning badge
    fireEvent.click(pepeItems[0]!);
    expect(screen.queryByTestId('market-catalog-directory')).not.toBeInTheDocument();

    await waitFor(() => expect(calls.some((c) => c.market === 'KRW-PEPE')).toBe(true));
    expect(screen.getByRole('button', { name: 'KRW-PEPE' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('microstructure-market-ko-name')).toHaveTextContent('페페');
    expect(screen.getByTestId('investment-warning-badge')).toHaveTextContent(
      '투자유의 종목 — 신규 진입 주의',
    );
  });

  it('offers direct canonical KRW-SUI entry fallback when catalog is offline and closes picker on Escape', async () => {
    const { calls, fetchMock } = createRecordingFetchMock();
    const failingCatalog = vi.fn(async () => {
      throw new Error('catalog offline 503');
    });

    renderPanel(fetchMock, {}, { fetchMarketCatalog: failingCatalog });
    await waitFor(() => expect(screen.getByTestId('orderbook-pane')).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: '마켓 검색' }));
    const directory = screen.getByTestId('market-catalog-directory');
    const searchInput = within(directory).getByRole('textbox', { name: '전체 KRW 마켓 검색' });

    // Bare symbol "sui" normalizes to canonical "KRW-SUI"
    fireEvent.change(searchInput, { target: { value: 'sui' } });
    const directBtn = screen.getByTestId('direct-market-fallback-btn');
    expect(directBtn).toHaveTextContent('직접 조회: KRW-SUI');

    fireEvent.click(directBtn);
    await waitFor(() => expect(calls.some((c) => c.market === 'KRW-SUI')).toBe(true));
    expect(screen.getByRole('button', { name: 'KRW-SUI' })).toHaveAttribute('aria-pressed', 'true');

    // Reopen and verify Escape closes directory
    fireEvent.click(screen.getByRole('button', { name: '마켓 검색' }));
    expect(screen.getByTestId('market-catalog-directory')).toBeInTheDocument();
    fireEvent.keyDown(screen.getByTestId('market-catalog-directory'), { key: 'Escape' });
    expect(screen.queryByTestId('market-catalog-directory')).not.toBeInTheDocument();
  });

  it('calls POST /desktop/ui/market-catalog via McpDesktopClient with pinned DTO shape', async () => {
    const { client, requests } = createRecordedDesktopClient(makeCatalog());
    const catalog = await client.fetchMarketCatalog({
      search: 'SOL',
      exclude_investment_warnings: true,
      limit: 300,
    });

    expect(catalog.total_krw_markets).toBe(152);
    expect(requests).toEqual([
      {
        url: 'http://127.0.0.1:49999/desktop/ui/market-catalog',
        method: 'POST',
        body: {
          search: 'SOL',
          exclude_investment_warnings: true,
          limit: 300,
        },
      },
    ]);
  });
});
