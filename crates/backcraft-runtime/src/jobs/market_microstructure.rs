//! Market microstructure, orderbook, KRW catalog, and instrument-rule queries
//! backed by the shared public market feed and bounded in-process caches.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::contracts::{
    DEFAULT_ORDERBOOK_MAX_AGE_SECONDS, LabError, MAX_ORDERBOOK_FUTURE_SKEW_SECONDS,
    MAX_SCREENER_ORDERBOOK_MARKETS, MarketCatalogQuery, MarketCatalogSnapshot, MarketDataOrigin,
    MarketId, MarketMicrostructureQuery, MarketMicrostructureSnapshot, MarketScreenerEntry,
    MarketScreenerQuery, MarketScreenerSnapshot, MarketScreenerSortBy, MicrostructureDataSource,
    MicrostructureSourcePreference, OrderbookSnapshot, QuoteAmount, TradeTapeSummary,
    UpbitInstrumentRule, UpbitKrwMarketEntry, UpbitTickerSnapshot, UtcTimestamp,
    estimate_orderbook_execution,
};
use rust_decimal::Decimal;

use super::JobService;

const MARKET_CATALOG_CACHE_TTL: Duration = Duration::from_secs(60);
const MARKET_TICKER_CACHE_TTL: Duration = Duration::from_secs(15);
const INSTRUMENT_RULE_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_INSTRUMENT_RULE_CACHE: usize = 256;

#[derive(Clone)]
pub(super) struct CachedMarketCatalog {
    entries: Vec<UpbitKrwMarketEntry>,
    observed_at_utc: UtcTimestamp,
    origin: MarketDataOrigin,
    cached_at: Instant,
}

#[derive(Clone)]
pub(super) struct CachedMarketTickers {
    tickers: Vec<UpbitTickerSnapshot>,
    observed_at_utc: UtcTimestamp,
    origin: MarketDataOrigin,
    cached_at: Instant,
}

fn is_ws_orderbook_fresh(
    snapshot: &OrderbookSnapshot,
    now: UtcTimestamp,
    max_age_seconds: i64,
) -> bool {
    let provider_age = now.0.signed_duration_since(snapshot.provider_at_utc.0);
    let observed_age = now.0.signed_duration_since(snapshot.observed_at_utc.0);
    let max_age = chrono::Duration::seconds(max_age_seconds);
    let max_future_skew = chrono::Duration::seconds(MAX_ORDERBOOK_FUTURE_SKEW_SECONDS);
    provider_age <= max_age && observed_age <= max_age && provider_age >= -max_future_skew
}

fn filter_market_catalog_entries(
    entries: &[UpbitKrwMarketEntry],
    query: &MarketCatalogQuery,
) -> Result<(u32, u32, Vec<UpbitKrwMarketEntry>), LabError> {
    let total_krw_markets = u32::try_from(entries.len())
        .map_err(|_| LabError::ResourceLimit("market catalog entry count exceeds u32".into()))?;
    let warning_count = entries
        .iter()
        .filter(|entry| entry.investment_warning)
        .count();
    let warning_market_count = u32::try_from(warning_count)
        .map_err(|_| LabError::ResourceLimit("warning market count exceeds u32".into()))?;
    let limit = usize::try_from(query.limit)
        .map_err(|_| LabError::InvalidConfig("market catalog limit out of range".into()))?;
    let items = entries
        .iter()
        .filter(|entry| query.matches_entry(entry))
        .take(limit)
        .cloned()
        .collect();
    Ok((total_krw_markets, warning_market_count, items))
}

fn apply_instrument_rules(
    items: &mut [UpbitKrwMarketEntry],
    rules: &BTreeMap<MarketId, UpbitInstrumentRule>,
) {
    for item in items {
        if let Some(rule) = rules.get(&item.market) {
            item.tick_size_krw = Some(rule.tick_size_krw);
            item.supported_levels.clone_from(&rule.supported_levels);
        }
    }
}

fn insert_instrument_rule_entry(
    cache: &mut BTreeMap<MarketId, (UpbitInstrumentRule, Instant)>,
    rule: UpbitInstrumentRule,
    cached_at: Instant,
) {
    let key = rule.market.clone();
    cache.retain(|_, (_, at)| cached_at.saturating_duration_since(*at) < INSTRUMENT_RULE_CACHE_TTL);
    if !cache.contains_key(&key)
        && cache.len() >= MAX_INSTRUMENT_RULE_CACHE
        && let Some(oldest) = cache
            .iter()
            .min_by(|(left_key, (_, left_at)), (right_key, (_, right_at))| {
                left_at
                    .cmp(right_at)
                    .then_with(|| left_key.code().cmp(&right_key.code()))
            })
            .map(|(existing_key, _)| existing_key.clone())
    {
        cache.remove(&oldest);
    }
    cache.insert(key, (rule, cached_at));
}

impl JobService {
    /// Side-effect-free peek of the currently cached realtime orderbook for
    /// `market` (checks test seeds first; never registers an on-demand watch
    /// and never performs network I/O).
    #[must_use]
    pub fn peek_realtime_orderbook(
        &self,
        market: &MarketId,
    ) -> Option<(OrderbookSnapshot, MicrostructureDataSource)> {
        #[cfg(any(test, feature = "test-support"))]
        if let Ok(guard) = self.inner.seeded_orderbooks.lock()
            && let Some(snapshot) = guard.get(market).cloned()
        {
            return Some((snapshot, MicrostructureDataSource::RealtimeWebsocket));
        }
        self.inner
            .public_market_feed
            .as_ref()?
            .latest_ws_orderbook(market)
            .map(|book| (book, MicrostructureDataSource::RealtimeWebsocket))
    }

    /// Side-effect-free peek of the most recent cached realtime WebSocket trade
    /// tick for `market` (checks test seeds first; never performs network I/O).
    #[must_use]
    pub fn peek_realtime_ws_trade(&self, market: &MarketId) -> Option<crate::contracts::TradeTick> {
        #[cfg(any(test, feature = "test-support"))]
        if let Ok(guard) = self.inner.seeded_trades.lock()
            && let Some(tick) = guard.get(market).cloned()
        {
            return Some(tick);
        }
        self.inner
            .public_market_feed
            .as_ref()?
            .recent_ws_trades(market, 1)
            .into_iter()
            .next()
    }

    /// Resolve an orderbook snapshot for `market` honoring the caller's source
    /// preference (`RealtimeOrRest`, `RealtimeOnly`, `RestOnly`) and optional
    /// WebSocket freshness ceiling (`max_ws_age_seconds`).
    ///
    /// # Errors
    /// Propagates REST transport, parsing, or internal cache-lock failures.
    pub async fn resolve_orderbook_snapshot(
        &self,
        market: &MarketId,
        preference: MicrostructureSourcePreference,
        max_ws_age_seconds: Option<u32>,
    ) -> Result<Option<(OrderbookSnapshot, MicrostructureDataSource)>, LabError> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let seeded = self
                .inner
                .seeded_orderbooks
                .lock()
                .map_err(|_| LabError::Internal("seeded orderbook lock poisoned".into()))?
                .get(market)
                .cloned();
            if let Some(snapshot) = seeded {
                let source = match preference {
                    MicrostructureSourcePreference::RestOnly => {
                        MicrostructureDataSource::RestSnapshot
                    }
                    MicrostructureSourcePreference::RealtimeOrRest
                    | MicrostructureSourcePreference::RealtimeOnly => {
                        MicrostructureDataSource::RealtimeWebsocket
                    }
                };
                return Ok(Some((snapshot, source)));
            }
        }
        if preference != MicrostructureSourcePreference::RestOnly
            && let Some(feed) = &self.inner.public_market_feed
        {
            feed.watch_microstructure_market(market.clone());
        }
        match preference {
            MicrostructureSourcePreference::RealtimeOnly => {
                let snapshot = self
                    .inner
                    .public_market_feed
                    .as_ref()
                    .and_then(|feed| feed.latest_ws_orderbook(market));
                Ok(snapshot.map(|book| (book, MicrostructureDataSource::RealtimeWebsocket)))
            }
            MicrostructureSourcePreference::RestOnly => {
                self.fetch_and_cache_rest_orderbook(market).await.map(Some)
            }
            MicrostructureSourcePreference::RealtimeOrRest => {
                let max_age =
                    i64::from(max_ws_age_seconds.unwrap_or(DEFAULT_ORDERBOOK_MAX_AGE_SECONDS));
                let now = UtcTimestamp::now();
                if let Some(feed) = &self.inner.public_market_feed
                    && let Some(snapshot) = feed.latest_ws_orderbook(market)
                    && is_ws_orderbook_fresh(&snapshot, now, max_age)
                {
                    return Ok(Some((
                        snapshot,
                        MicrostructureDataSource::RealtimeWebsocket,
                    )));
                }
                self.fetch_and_cache_rest_orderbook(market).await.map(Some)
            }
        }
    }

    async fn fetch_and_cache_rest_orderbook(
        &self,
        market: &MarketId,
    ) -> Result<(OrderbookSnapshot, MicrostructureDataSource), LabError> {
        let books = self
            .inner
            .upbit
            .fetch_orderbooks(std::slice::from_ref(market))
            .await?;
        let snapshot = books
            .into_iter()
            .find(|book| &book.market == market)
            .ok_or_else(|| {
                LabError::ContractParse(format!(
                    "Upbit orderbook response omitted {}",
                    market.code()
                ))
            })?;
        if let Some(feed) = &self.inner.public_market_feed {
            feed.record_rest_orderbook(snapshot.clone());
        }
        Ok((snapshot, MicrostructureDataSource::RestSnapshot))
    }

    /// Query validated orderbook depth, recent trade ticks, deterministic tape
    /// summary, and optional full-depth VWAP liquidity estimate for a market.
    ///
    /// # Errors
    /// Rejects invalid query bounds and propagates REST, parse, or accounting errors.
    pub async fn query_market_microstructure(
        &self,
        query: &MarketMicrostructureQuery,
    ) -> Result<MarketMicrostructureSnapshot, LabError> {
        query.validate()?;
        let target = query.execution_target()?;
        let orderbook_levels = usize::try_from(query.orderbook_levels)
            .map_err(|_| LabError::InvalidConfig("orderbook_levels out of range".into()))?;
        let trade_limit = usize::try_from(query.trade_limit)
            .map_err(|_| LabError::InvalidConfig("trade_limit out of range".into()))?;

        let resolved_book = self
            .resolve_orderbook_snapshot(&query.market, query.source, None)
            .await?;
        let (orderbook, orderbook_source, liquidity_estimate) = match resolved_book {
            Some((full_book, source)) => {
                let estimate = match target {
                    Some(target) => Some(estimate_orderbook_execution(&full_book, target)?),
                    None => None,
                };
                (
                    Some(full_book.truncated(orderbook_levels)),
                    Some(source),
                    estimate,
                )
            }
            None => (None, None, None),
        };

        let (recent_trades, trades_source) = match query.source {
            MicrostructureSourcePreference::RealtimeOnly => {
                let ticks = self
                    .inner
                    .public_market_feed
                    .as_ref()
                    .map(|feed| feed.recent_ws_trades(&query.market, trade_limit))
                    .unwrap_or_default();
                let source =
                    (!ticks.is_empty()).then_some(MicrostructureDataSource::RealtimeWebsocket);
                (ticks, source)
            }
            MicrostructureSourcePreference::RestOnly => {
                let ticks = self
                    .inner
                    .upbit
                    .fetch_trade_ticks(&query.market, query.trade_limit)
                    .await?;
                if let Some(feed) = &self.inner.public_market_feed {
                    feed.record_rest_trades(&query.market, &ticks);
                }
                (ticks, Some(MicrostructureDataSource::RestSnapshot))
            }
            MicrostructureSourcePreference::RealtimeOrRest => {
                let now = UtcTimestamp::now();
                if let Some(feed) = &self.inner.public_market_feed
                    && let Some(ticks) =
                        feed.recent_realtime_trades_if_active(&query.market, trade_limit, now)
                {
                    (ticks, Some(MicrostructureDataSource::RealtimeWebsocket))
                } else {
                    let ticks = self
                        .inner
                        .upbit
                        .fetch_trade_ticks(&query.market, query.trade_limit)
                        .await?;
                    if let Some(feed) = &self.inner.public_market_feed {
                        feed.record_rest_trades(&query.market, &ticks);
                    }
                    (ticks, Some(MicrostructureDataSource::RestSnapshot))
                }
            }
        };

        let trade_summary = TradeTapeSummary::from_ticks(&recent_trades)?;
        Ok(MarketMicrostructureSnapshot {
            market: query.market.clone(),
            evaluated_at_utc: UtcTimestamp::now(),
            orderbook_source,
            trades_source,
            orderbook,
            recent_trades,
            trade_summary,
            liquidity_estimate,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_orderbook_for_test(&self, snapshot: OrderbookSnapshot) {
        if let Ok(mut guard) = self.inner.seeded_orderbooks.lock() {
            guard.insert(snapshot.market.clone(), snapshot);
        }
    }

    #[cfg(test)]
    pub(crate) fn clear_seeded_orderbooks_for_test(&self) {
        if let Ok(mut guard) = self.inner.seeded_orderbooks.lock() {
            guard.clear();
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_trade_for_test(&self, tick: crate::contracts::TradeTick) {
        if let Ok(mut guard) = self.inner.seeded_trades.lock() {
            guard.insert(tick.market.clone(), tick);
        }
    }

    #[cfg(test)]
    pub(crate) fn clear_seeded_trades_for_test(&self) {
        if let Ok(mut guard) = self.inner.seeded_trades.lock() {
            guard.clear();
        }
    }

    /// Query the full Upbit `KRW-*` spot market catalog with bounded `60s`
    /// caching and optional batch orderbook instrument rule enrichment.
    ///
    /// # Errors
    /// Rejects invalid query bounds and propagates REST transport, decoding,
    /// resource-limit, or cache-lock failures.
    pub async fn query_market_catalog(
        &self,
        query: &MarketCatalogQuery,
    ) -> Result<MarketCatalogSnapshot, LabError> {
        query.validate()?;
        let (entries, observed_at_utc, origin) = self.load_market_catalog().await?;
        let (total_krw_markets, warning_market_count, mut items) =
            filter_market_catalog_entries(&entries, query)?;
        if query.include_instruments && !items.is_empty() {
            let resolved_rules = self
                .resolve_instrument_rules_batch(
                    &items,
                    origin == MarketDataOrigin::SyntheticTestOnly,
                )
                .await?;
            apply_instrument_rules(&mut items, &resolved_rules);
        }
        Ok(MarketCatalogSnapshot {
            observed_at_utc,
            total_krw_markets,
            warning_market_count,
            items,
            origin,
        })
    }

    /// Resolve one listed Upbit `KRW-*` market catalog entry (using test seed
    /// or bounded `60s` catalog cache before querying REST).
    ///
    /// # Errors
    /// Propagates REST transport, decoding, or cache-lock failures.
    pub async fn resolve_market_catalog_entry(
        &self,
        market: &MarketId,
    ) -> Result<Option<UpbitKrwMarketEntry>, LabError> {
        let (entries, _, _) = self.load_market_catalog().await?;
        Ok(entries.into_iter().find(|entry| &entry.market == market))
    }

    /// Resolve the authoritative exact-Decimal orderbook instrument rule for
    /// `market` (using test seed or bounded `60s` per-market cache before REST).
    ///
    /// # Errors
    /// Propagates REST transport, decoding, or cache-lock failures.
    pub async fn resolve_instrument_rule(
        &self,
        market: &MarketId,
    ) -> Result<Option<UpbitInstrumentRule>, LabError> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let seeded = self
                .inner
                .seeded_instrument_rules
                .lock()
                .map_err(|_| LabError::Internal("seeded instrument rule lock poisoned".into()))?
                .get(market)
                .cloned();
            if let Some(rule) = seeded {
                return Ok(Some(rule));
            }
        }
        let now = Instant::now();
        {
            let cache =
                self.inner.instrument_rule_cache.lock().map_err(|_| {
                    LabError::Internal("instrument rule cache lock poisoned".into())
                })?;
            if let Some((rule, cached_at)) = cache.get(market)
                && now.saturating_duration_since(*cached_at) < INSTRUMENT_RULE_CACHE_TTL
            {
                return Ok(Some(rule.clone()));
            }
        }
        let fetched = self
            .inner
            .upbit
            .fetch_orderbook_instruments(std::slice::from_ref(market))
            .await?;
        let fetched_at = Instant::now();
        let mut matched = None;
        {
            let mut cache =
                self.inner.instrument_rule_cache.lock().map_err(|_| {
                    LabError::Internal("instrument rule cache lock poisoned".into())
                })?;
            for rule in fetched {
                if &rule.market == market {
                    matched = Some(rule.clone());
                }
                insert_instrument_rule_entry(&mut cache, rule, fetched_at);
            }
        }
        Ok(matched)
    }

    fn read_fresh_market_catalog(
        &self,
    ) -> Result<Option<(Vec<UpbitKrwMarketEntry>, UtcTimestamp, MarketDataOrigin)>, LabError> {
        let now = Instant::now();
        let cache = self
            .inner
            .market_catalog_cache
            .lock()
            .map_err(|_| LabError::Internal("market catalog cache lock poisoned".into()))?;
        Ok(cache.as_ref().and_then(|cached| {
            (now.saturating_duration_since(cached.cached_at) < MARKET_CATALOG_CACHE_TTL).then(
                || {
                    (
                        cached.entries.clone(),
                        cached.observed_at_utc,
                        cached.origin,
                    )
                },
            )
        }))
    }

    async fn load_market_catalog(
        &self,
    ) -> Result<(Vec<UpbitKrwMarketEntry>, UtcTimestamp, MarketDataOrigin), LabError> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let seeded = self
                .inner
                .seeded_market_catalog
                .lock()
                .map_err(|_| LabError::Internal("seeded market catalog lock poisoned".into()))?
                .clone();
            if let Some((entries, observed_at_utc)) = seeded {
                return Ok((
                    entries,
                    observed_at_utc,
                    MarketDataOrigin::SyntheticTestOnly,
                ));
            }
        }
        if let Some(cached) = self.read_fresh_market_catalog()? {
            return Ok(cached);
        }
        // Single-flight gate prevents cold/expired-cache bursts from issuing N
        // concurrent `/v1/market/all` requests.
        let _refresh_guard = self.inner.market_catalog_refresh_gate.lock().await;
        if let Some(cached) = self.read_fresh_market_catalog()? {
            return Ok(cached);
        }
        let (entries, observed_at_utc) =
            self.inner.upbit.fetch_krw_market_catalog_details().await?;
        let origin = MarketDataOrigin::ExchangeObserved;
        let cached = CachedMarketCatalog {
            entries: entries.clone(),
            observed_at_utc,
            origin,
            cached_at: Instant::now(),
        };
        {
            let mut cache = self
                .inner
                .market_catalog_cache
                .lock()
                .map_err(|_| LabError::Internal("market catalog cache lock poisoned".into()))?;
            *cache = Some(cached);
        }
        Ok((entries, observed_at_utc, origin))
    }

    async fn resolve_instrument_rules_batch(
        &self,
        items: &[UpbitKrwMarketEntry],
        from_test_catalog_seed: bool,
    ) -> Result<BTreeMap<MarketId, UpbitInstrumentRule>, LabError> {
        let mut resolved = BTreeMap::new();
        let mut missing_seen = BTreeSet::new();
        let mut missing = Vec::new();
        let now = Instant::now();

        #[cfg(any(test, feature = "test-support"))]
        let seeded_map = self
            .inner
            .seeded_instrument_rules
            .lock()
            .map_err(|_| LabError::Internal("seeded instrument rule lock poisoned".into()))?
            .clone();

        {
            let cache =
                self.inner.instrument_rule_cache.lock().map_err(|_| {
                    LabError::Internal("instrument rule cache lock poisoned".into())
                })?;
            for item in items {
                #[cfg(any(test, feature = "test-support"))]
                if let Some(rule) = seeded_map.get(&item.market) {
                    resolved.insert(item.market.clone(), rule.clone());
                    continue;
                }
                if let Some((rule, cached_at)) = cache.get(&item.market)
                    && now.saturating_duration_since(*cached_at) < INSTRUMENT_RULE_CACHE_TTL
                {
                    resolved.insert(item.market.clone(), rule.clone());
                    continue;
                }
                if from_test_catalog_seed && item.tick_size_krw.is_some() {
                    continue;
                }
                if missing_seen.insert(item.market.code()) {
                    missing.push(item.market.clone());
                }
            }
        }

        if !missing.is_empty() {
            let fetched = self
                .inner
                .upbit
                .fetch_orderbook_instruments(&missing)
                .await?;
            let fetched_at = Instant::now();
            let mut cache =
                self.inner.instrument_rule_cache.lock().map_err(|_| {
                    LabError::Internal("instrument rule cache lock poisoned".into())
                })?;
            for rule in fetched {
                resolved.insert(rule.market.clone(), rule.clone());
                insert_instrument_rule_entry(&mut cache, rule, fetched_at);
            }
        }
        Ok(resolved)
    }

    fn build_screener_entries(
        eligible_catalog: Vec<UpbitKrwMarketEntry>,
        tickers: Vec<UpbitTickerSnapshot>,
        min_acc_trade_price_24h_krw: Option<QuoteAmount>,
    ) -> Result<Vec<MarketScreenerEntry>, LabError> {
        let ticker_by_market: BTreeMap<MarketId, UpbitTickerSnapshot> = tickers
            .into_iter()
            .map(|snapshot| (snapshot.market.clone(), snapshot))
            .collect();
        let ten_thousand = Decimal::from(10_000);
        let mut items = Vec::new();
        for entry in eligible_catalog {
            let Some(ticker) = ticker_by_market.get(&entry.market) else {
                continue;
            };
            if let Some(min_turnover) = min_acc_trade_price_24h_krw
                && ticker.acc_trade_price_24h_krw.get() < min_turnover.get()
            {
                continue;
            }
            let range_dec = ticker
                .high_price_krw
                .get()
                .checked_sub(ticker.low_price_krw.get())
                .and_then(|diff| diff.checked_mul(ten_thousand))
                .and_then(|num| num.checked_div(ticker.low_price_krw.get()))
                .ok_or_else(|| {
                    LabError::AccountingInvariant("screener intraday_range_bps overflow".into())
                })?;
            let intraday_range_bps = QuoteAmount::new(range_dec.round_dp(4))?;
            items.push(MarketScreenerEntry {
                market: entry.market,
                korean_name: entry.korean_name,
                english_name: entry.english_name,
                investment_warning: entry.investment_warning,
                caution: entry.caution,
                trade_price_krw: ticker.trade_price_krw,
                signed_change_rate: ticker.signed_change_rate,
                intraday_range_bps,
                acc_trade_price_24h_krw: ticker.acc_trade_price_24h_krw,
                acc_trade_volume_24h: ticker.acc_trade_volume_24h,
                spread_bps: None,
                best_bid_krw: None,
                best_ask_krw: None,
            });
        }
        Ok(items)
    }

    /// Query all listed Upbit `KRW-*` markets ranked by 24h quote turnover,
    /// change rate, intraday volatility range, or optional top-of-book spread.
    ///
    /// # Errors
    /// Rejects invalid query bounds and propagates REST, decode, or lock errors.
    pub async fn query_market_screener(
        &self,
        query: &MarketScreenerQuery,
    ) -> Result<MarketScreenerSnapshot, LabError> {
        query.validate()?;
        let (catalog, _, catalog_origin) = self.load_market_catalog().await?;
        let eligible_catalog: Vec<UpbitKrwMarketEntry> = catalog
            .into_iter()
            .filter(|entry| {
                query.include_caution || (!entry.investment_warning && !entry.caution.any_active())
            })
            .collect();
        if eligible_catalog.is_empty() {
            return Ok(MarketScreenerSnapshot {
                observed_at_utc: UtcTimestamp::now(),
                total_candidate_markets: 0,
                returned_count: 0,
                sort_by: query.sort_by,
                items: Vec::new(),
                origin: catalog_origin,
            });
        }
        let all_markets: Vec<MarketId> = eligible_catalog
            .iter()
            .map(|entry| entry.market.clone())
            .collect();
        let (tickers, observed_at_utc, ticker_origin) =
            self.load_market_tickers(&all_markets).await?;
        let mut items = Self::build_screener_entries(
            eligible_catalog,
            tickers,
            query.min_acc_trade_price_24h_krw,
        )?;

        let total_candidate_markets = u32::try_from(items.len()).map_err(|_| {
            LabError::ResourceLimit("market screener candidate count exceeds u32".into())
        })?;

        if query.needs_orderbook_enrichment() && !items.is_empty() {
            let pre_sort = match query.sort_by {
                MarketScreenerSortBy::SpreadBpsAsc => MarketScreenerSortBy::AccTradePrice24hDesc,
                other => other,
            };
            sort_screener_entries(&mut items, pre_sort);
            items.truncate(MAX_SCREENER_ORDERBOOK_MARKETS);
            let books = self.resolve_screener_orderbooks(&items).await?;
            for item in &mut items {
                if let Some(book) = books.get(&item.market) {
                    item.spread_bps = Some(book.spread_bps);
                    item.best_bid_krw = Some(book.best_bid_price);
                    item.best_ask_krw = Some(book.best_ask_price);
                }
            }
            if let Some(max_spread) = query.max_spread_bps {
                items.retain(|item| {
                    item.spread_bps
                        .is_some_and(|spread| spread.get() <= max_spread.get())
                });
            }
        }

        sort_screener_entries(&mut items, query.sort_by);
        let limit = usize::try_from(query.limit)
            .map_err(|_| LabError::InvalidConfig("market screener limit out of range".into()))?;
        items.truncate(limit);
        let returned_count = u32::try_from(items.len()).map_err(|_| {
            LabError::ResourceLimit("market screener returned count exceeds u32".into())
        })?;
        let origin = if catalog_origin == MarketDataOrigin::SyntheticTestOnly
            || ticker_origin == MarketDataOrigin::SyntheticTestOnly
        {
            MarketDataOrigin::SyntheticTestOnly
        } else {
            MarketDataOrigin::ExchangeObserved
        };
        Ok(MarketScreenerSnapshot {
            observed_at_utc,
            total_candidate_markets,
            returned_count,
            sort_by: query.sort_by,
            items,
            origin,
        })
    }

    fn read_fresh_market_tickers(
        &self,
    ) -> Result<Option<(Vec<UpbitTickerSnapshot>, UtcTimestamp, MarketDataOrigin)>, LabError> {
        let now = Instant::now();
        let cache = self
            .inner
            .market_ticker_cache
            .lock()
            .map_err(|_| LabError::Internal("market ticker cache lock poisoned".into()))?;
        Ok(cache.as_ref().and_then(|cached| {
            (now.saturating_duration_since(cached.cached_at) < MARKET_TICKER_CACHE_TTL).then(|| {
                (
                    cached.tickers.clone(),
                    cached.observed_at_utc,
                    cached.origin,
                )
            })
        }))
    }

    async fn load_market_tickers(
        &self,
        markets: &[MarketId],
    ) -> Result<(Vec<UpbitTickerSnapshot>, UtcTimestamp, MarketDataOrigin), LabError> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let seeded = self
                .inner
                .seeded_market_tickers
                .lock()
                .map_err(|_| LabError::Internal("seeded market tickers lock poisoned".into()))?
                .clone();
            if let Some((tickers, observed_at_utc)) = seeded {
                return Ok((
                    tickers,
                    observed_at_utc,
                    MarketDataOrigin::SyntheticTestOnly,
                ));
            }
        }
        if let Some(cached) = self.read_fresh_market_tickers()? {
            let cached_codes: BTreeSet<String> = cached
                .0
                .iter()
                .map(|snapshot| snapshot.market.code())
                .collect();
            if markets
                .iter()
                .all(|market| cached_codes.contains(&market.code()))
            {
                return Ok(cached);
            }
        }
        let _refresh_guard = self.inner.market_ticker_refresh_gate.lock().await;
        if let Some(cached) = self.read_fresh_market_tickers()? {
            let cached_codes: BTreeSet<String> = cached
                .0
                .iter()
                .map(|snapshot| snapshot.market.code())
                .collect();
            if markets
                .iter()
                .all(|market| cached_codes.contains(&market.code()))
            {
                return Ok(cached);
            }
        }
        let (tickers, observed_at_utc) = self.inner.upbit.fetch_krw_tickers(markets).await?;
        let origin = MarketDataOrigin::ExchangeObserved;
        let cached = CachedMarketTickers {
            tickers: tickers.clone(),
            observed_at_utc,
            origin,
            cached_at: Instant::now(),
        };
        {
            let mut cache = self
                .inner
                .market_ticker_cache
                .lock()
                .map_err(|_| LabError::Internal("market ticker cache lock poisoned".into()))?;
            *cache = Some(cached);
        }
        Ok((tickers, observed_at_utc, origin))
    }

    async fn resolve_screener_orderbooks(
        &self,
        items: &[MarketScreenerEntry],
    ) -> Result<BTreeMap<MarketId, OrderbookSnapshot>, LabError> {
        let mut resolved = BTreeMap::new();
        let mut missing = Vec::new();
        let now = UtcTimestamp::now();
        let max_age = i64::from(DEFAULT_ORDERBOOK_MAX_AGE_SECONDS);
        for item in items {
            if let Some((book, _)) = self.peek_realtime_orderbook(&item.market)
                && is_ws_orderbook_fresh(&book, now, max_age)
            {
                resolved.insert(item.market.clone(), book);
            } else {
                missing.push(item.market.clone());
            }
        }
        if !missing.is_empty() {
            let fetched = self.inner.upbit.fetch_orderbooks(&missing).await?;
            for book in fetched {
                if let Some(feed) = &self.inner.public_market_feed {
                    feed.record_rest_orderbook(book.clone());
                }
                resolved.insert(book.market.clone(), book);
            }
        }
        Ok(resolved)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_market_catalog_for_test(&self, mut entries: Vec<UpbitKrwMarketEntry>) {
        entries.sort_by_key(|entry| entry.market.code());
        if let Ok(mut guard) = self.inner.seeded_market_catalog.lock() {
            *guard = Some((entries, UtcTimestamp::now()));
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_market_tickers_for_test(&self, mut tickers: Vec<UpbitTickerSnapshot>) {
        tickers.sort_by_key(|ticker| ticker.market.code());
        if let Ok(mut guard) = self.inner.seeded_market_tickers.lock() {
            *guard = Some((tickers, UtcTimestamp::now()));
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn seed_instrument_rule_for_test(&self, rule: UpbitInstrumentRule) {
        if let Ok(mut guard) = self.inner.seeded_instrument_rules.lock() {
            guard.insert(rule.market.clone(), rule);
        }
    }
}

fn sort_screener_entries(items: &mut [MarketScreenerEntry], sort_by: MarketScreenerSortBy) {
    items.sort_by(|left, right| {
        let primary = match sort_by {
            MarketScreenerSortBy::AccTradePrice24hDesc => right
                .acc_trade_price_24h_krw
                .get()
                .cmp(&left.acc_trade_price_24h_krw.get()),
            MarketScreenerSortBy::ChangeRateDesc => right
                .signed_change_rate
                .get()
                .cmp(&left.signed_change_rate.get()),
            MarketScreenerSortBy::ChangeRateAsc => left
                .signed_change_rate
                .get()
                .cmp(&right.signed_change_rate.get()),
            MarketScreenerSortBy::IntradayRangeBpsDesc => right
                .intraday_range_bps
                .get()
                .cmp(&left.intraday_range_bps.get()),
            MarketScreenerSortBy::SpreadBpsAsc => match (left.spread_bps, right.spread_bps) {
                (Some(a), Some(b)) => a.get().cmp(&b.get()),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            },
        };
        primary.then_with(|| left.market.code().cmp(&right.market.code()))
    });
}
