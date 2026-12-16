export interface MarketMicrostructureQueryDto {
  market?: string;
  source?: 'realtime_or_rest' | 'realtime_only' | 'rest_only';
  orderbook_levels?: number;
  trade_limit?: number;
  estimate_side?: 'ASK' | 'BID';
  estimate_notional_krw?: string;
  estimate_volume?: string;
}

export type MicrostructureDataSourceDto = 'REALTIME_WEBSOCKET' | 'REST_SNAPSHOT';

export interface OrderbookUnitDto {
  ask_price: string;
  bid_price: string;
  ask_size: string;
  bid_size: string;
}

export interface OrderbookSnapshotDto {
  market: string;
  provider_at_utc: string;
  observed_at_utc: string;
  total_ask_size: string;
  total_bid_size: string;
  best_ask_price: string;
  best_bid_price: string;
  mid_price_krw: string;
  spread_krw: string;
  spread_bps: string;
  imbalance_ratio?: string | null;
  units: OrderbookUnitDto[];
  origin: string;
}

export interface TradeTickDto {
  market: string;
  sequential_id: number;
  trade_at_utc: string;
  observed_at_utc: string;
  trade_price: string;
  trade_volume: string;
  notional_krw: string;
  ask_bid: 'ASK' | 'BID';
  change: 'RISE' | 'EVEN' | 'FALL';
  change_price: string;
  prev_closing_price: string;
  best_ask_price?: string | null;
  best_bid_price?: string | null;
  origin: string;
}

export interface TradeTapeSummaryDto {
  tick_count: number;
  buy_tick_count: number;
  sell_tick_count: number;
  buy_volume: string;
  sell_volume: string;
  buy_notional_krw: string;
  sell_notional_krw: string;
  net_buy_volume: string;
  trade_intensity_pct?: string | null;
  buy_volume_ratio?: string | null;
  window_start_utc?: string | null;
  window_end_utc?: string | null;
}

export interface OrderbookLiquidityEstimateDto {
  side: 'ASK' | 'BID';
  fully_fillable: boolean;
  levels_consumed: number;
  requested_quote_krw?: string | null;
  requested_base_volume?: string | null;
  filled_quote_krw: string;
  filled_base_volume: string;
  unfilled_quote_krw: string;
  unfilled_base_volume: string;
  reference_top_price_krw: string;
  estimated_vwap_krw?: string | null;
  worst_price_krw?: string | null;
  estimated_slippage_vs_top_bps?: string | null;
  estimated_effective_cost_vs_mid_bps?: string | null;
}

export interface MarketMicrostructureSnapshotDto {
  market: string;
  evaluated_at_utc: string;
  orderbook_source?: MicrostructureDataSourceDto | null;
  trades_source?: MicrostructureDataSourceDto | null;
  orderbook?: OrderbookSnapshotDto | null;
  recent_trades: TradeTickDto[];
  trade_summary: TradeTapeSummaryDto;
  liquidity_estimate?: OrderbookLiquidityEstimateDto | null;
}

export interface MarketCautionFlagsDto {
  price_fluctuations: boolean;
  trading_volume_soaring: boolean;
  deposit_amount_soaring: boolean;
  global_price_differences: boolean;
  concentration_of_small_accounts: boolean;
}

export interface UpbitKrwMarketEntryDto {
  market: string;
  korean_name: string;
  english_name: string;
  investment_warning: boolean;
  caution: MarketCautionFlagsDto;
  tick_size_krw?: string | null;
  supported_levels?: string[];
}

export interface MarketCatalogQueryDto {
  search?: string;
  markets?: string[];
  exclude_investment_warnings?: boolean;
  include_instruments?: boolean;
  limit?: number;
}

export interface MarketCatalogSnapshotDto {
  observed_at_utc: string;
  total_krw_markets: number;
  warning_market_count: number;
  items: UpbitKrwMarketEntryDto[];
  origin: string;
}
