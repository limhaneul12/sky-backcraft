//! Upbit public market data: request, raw preservation, time normalization.
//!
//! Batch A path only: fetch completed candles, preserve the raw response
//! byte-exact with its hash and fetch timestamp. Completed means
//! `close_time <= fetched_at`; a still-forming candle is never reported.

use backcraft_contracts::{
    CandleInterval, CandleRecord, LabError, MAX_INSTRUMENT_QUERY_MARKETS, MAX_ORDERBOOK_UNITS,
    MAX_TICKER_QUERY_MARKETS, MAX_TRADE_LIMIT, MarketDataOrigin, MarketId, OrderbookSnapshot,
    ProbeCount, TradeTick, UpbitInstrumentRule, UpbitKrwMarketEntry, UpbitTickerSnapshot,
    UtcTimestamp,
};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Semaphore};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use crate::upbit_candles::decode_candles;
use crate::upbit_catalog::{
    decode_krw_tickers, decode_orderbook_instruments, parse_krw_market_catalog_details,
};
use crate::upbit_microstructure::{decode_orderbooks, decode_trade_ticks};

pub const UPBIT_PUBLIC_BASE: &str = "https://api.upbit.com";

// A probe has at most 200 wire candles. This permits >5 KiB per candle while
// imposing a hard receive-buffer ceiling, including chunked responses.
const MAX_RESPONSE_BYTES: usize = 1_048_576;
// Conservative per-process spacing; other programs on the IP share Upbit's quota.
const PROBE_SPACING: Duration = Duration::from_millis(101);
// Hard ceiling on concurrent callers waiting behind the public paced JSON slot.
const MAX_INFLIGHT_PUBLIC_JSON_WAITERS: usize = 8;
// Maximum wait time for acquiring the shared pacing slot before rejecting.
const PUBLIC_PACING_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

#[non_exhaustive]
pub struct CandleResponse {
    pub source_url: String,
    pub fetched_at: UtcTimestamp,
    pub http_status: u16,
    pub remaining_req: Option<String>,
    pub body: Vec<u8>,
    pub origin: MarketDataOrigin,
}

/// One probe response together with the reserved in-flight probe slot. The
/// response is reachable only through [`ProbePage::consume`], so the slot
/// cannot be released before the caller has finished with the response.
pub struct ProbePage<'a> {
    response: CandleResponse,
    fetched_at: UtcTimestamp,
    slot: tokio::sync::MutexGuard<'a, Instant>,
}

impl ProbePage<'_> {
    /// Hand the response and its completion cutoff to `consume` and keep the
    /// probe slot reserved until `consume` has finished. Dropping the returned
    /// future releases the slot, as dropping a probe always has.
    pub async fn consume<T>(
        self,
        consume: impl AsyncFnOnce(CandleResponse, UtcTimestamp) -> T,
    ) -> T {
        let Self {
            response,
            fetched_at,
            slot,
        } = self;
        let output = consume(response, fetched_at).await;
        drop(slot);
        output
    }
}

#[non_exhaustive]
pub struct FetchFailure {
    pub error: LabError,
    pub retryable: bool,
}
impl FetchFailure {
    fn permanent(error: LabError) -> Self {
        Self {
            error,
            retryable: false,
        }
    }
}

/// Unparsed `v1/market/all` response: a validation gate input, never
/// archived as raw evidence.
#[non_exhaustive]
pub struct MarketCatalogResponse {
    pub http_status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Deserialize)]
struct UpbitMarketWire {
    market: String,
}

/// Parse the `v1/market/all` catalog response into market codes.
///
/// # Errors
///
/// [`LabError::ContractParse`] on malformed catalog JSON.
pub fn parse_market_catalog(body: &[u8]) -> Result<Vec<String>, LabError> {
    let entries: Vec<UpbitMarketWire> = serde_json::from_slice(body)?;
    Ok(entries.into_iter().map(|entry| entry.market).collect())
}

/// Thin client over Upbit's public (unauthenticated) REST API only. Private
/// exchange API surfaces are out of scope by contract.
#[derive(Clone)]
pub struct UpbitClient {
    http: reqwest::Client,
    base_url: String,
    next_probe: Arc<Mutex<Instant>>,
    paced_json_permits: Arc<Semaphore>,
    origin: MarketDataOrigin,
}

impl UpbitClient {
    /// Build a client pinned to the `Upbit` public base URL. `user_agent` is the
    /// wire identity of the calling program; this crate never derives it.
    ///
    /// # Errors
    ///
    /// [`LabError::InvalidConfig`] when the underlying HTTP client cannot be
    /// constructed (TLS backend failure).
    pub fn new(user_agent: &str) -> Result<Self, LabError> {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(user_agent)
            .build()
            .map_err(|error| LabError::InvalidConfig(format!("http client build: {error}")))?;
        Ok(Self {
            http,
            base_url: UPBIT_PUBLIC_BASE.to_owned(),
            next_probe: Arc::new(Mutex::new(Instant::now())),
            paced_json_permits: Arc::new(Semaphore::new(MAX_INFLIGHT_PUBLIC_JSON_WAITERS)),
            origin: MarketDataOrigin::ExchangeObserved,
        })
    }

    /// Test-only client for a loopback HTTP server. Its responses are marked
    /// `SYNTHETIC_TEST_ONLY`. The base URL must be plain `http` to a literal
    /// loopback IP (`127.0.0.1` or `[::1]`, as the parsed URL reports its host;
    /// never a name that needs DNS), with an optional port and nothing else:
    /// no userinfo, no path beyond `/`, no query and no fragment.
    ///
    /// # Errors
    /// Rejects any other base URL and HTTP client build failures.
    #[cfg(any(test, feature = "test-support"))]
    pub fn synthetic_local(base_url: &str) -> Result<Self, LabError> {
        let parsed = reqwest::Url::parse(base_url)
            .map_err(|error| LabError::InvalidConfig(format!("test base URL: {error}")))?;
        if parsed.scheme() != "http"
            || !matches!(parsed.host_str(), Some("127.0.0.1" | "[::1]"))
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(LabError::InvalidConfig(
                "test base URL must be http to a literal loopback IP with no path".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|error| LabError::InvalidConfig(format!("test HTTP client build: {error}")))?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            next_probe: Arc::new(Mutex::new(Instant::now())),
            paced_json_permits: Arc::new(Semaphore::new(MAX_INFLIGHT_PUBLIC_JSON_WAITERS)),
            origin: MarketDataOrigin::SyntheticTestOnly,
        })
    }

    /// Request one probe page of `completed_count + 1` candles. The returned page
    /// holds the single in-flight probe slot until [`ProbePage::consume`] has
    /// finished, so the slot covers the whole probe.
    ///
    /// # Errors
    /// Rejects a concurrent or too-early probe without sending, and reports
    /// transport failures.
    pub async fn request_probe_page(
        &self,
        market: &MarketId,
        interval: CandleInterval,
        completed_count: ProbeCount,
    ) -> Result<ProbePage<'_>, LabError> {
        // No queued probes: clones (including MCP sessions) share one in-flight
        // slot and a monotonic request clock. Dropping the future releases it.
        let mut next_probe = self.next_probe.try_lock().map_err(|_| {
            LabError::CapacityExceeded("another Upbit probe is in flight; no request sent".into())
        })?;
        let now = Instant::now();
        if now < *next_probe {
            return Err(LabError::RateLimited(format!(
                "local candle pacing; try again in {} ms; no request sent",
                (*next_probe - now).as_millis()
            )));
        }
        *next_probe = now + PROBE_SPACING;
        // Freeze the completion cutoff before requesting: a response crossing a
        // candle boundary must not promote an observation fetched while forming.
        let fetched_at = UtcTimestamp::now();
        let response = self
            .request_page(
                market,
                interval,
                completed_count.get() + 1,
                None,
                fetched_at,
                &mut next_probe,
            )
            .await
            .map_err(|failure| failure.error)?;
        Ok(ProbePage {
            response,
            fetched_at,
            slot: next_probe,
        })
    }

    /// Request one paced paper-session poll page of `completed_count + 1`
    /// candles and return it with its completion cutoff.
    ///
    /// # Errors
    /// Reports transport failures.
    pub async fn request_paper_poll_page(
        &self,
        market: &MarketId,
        interval: CandleInterval,
        completed_count: ProbeCount,
    ) -> Result<(CandleResponse, UtcTimestamp), LabError> {
        let scheduled_probe = {
            let mut next_probe = self.next_probe.lock().await;
            let scheduled = Instant::now().max(*next_probe);
            *next_probe = scheduled + PROBE_SPACING;
            scheduled
        };
        tokio::time::sleep_until(scheduled_probe).await;
        let fetched_at = UtcTimestamp::now();
        let mut next_probe_after_response = scheduled_probe + PROBE_SPACING;
        let response = self
            .request_page(
                market,
                interval,
                completed_count.get() + 1,
                None,
                fetched_at,
                &mut next_probe_after_response,
            )
            .await;
        if next_probe_after_response > scheduled_probe + PROBE_SPACING {
            let mut next_probe = self.next_probe.lock().await;
            *next_probe = (*next_probe).max(next_probe_after_response);
        }
        let response = response.map_err(|failure| failure.error)?;
        Ok((response, fetched_at))
    }

    /// Request one paced, cancellable 200-row public recovery page and return it
    /// with its completion cutoff.
    ///
    /// # Errors
    /// Propagates cancellation and network errors.
    pub async fn request_recovery_page(
        &self,
        market: &MarketId,
        interval: CandleInterval,
        to: Option<UtcTimestamp>,
        cancellation: Option<&CancellationToken>,
    ) -> Result<(CandleResponse, UtcTimestamp), LabError> {
        let scheduled_probe = {
            let mut next_probe = self.next_probe.lock().await;
            let scheduled = Instant::now().max(*next_probe);
            *next_probe = scheduled + PROBE_SPACING;
            scheduled
        };
        if let Some(cancellation) = cancellation {
            tokio::select! {
                () = cancellation.cancelled() => {
                    return Err(LabError::Cancelled("public candle page cancelled before request".into()));
                }
                () = tokio::time::sleep_until(scheduled_probe) => {}
            }
        } else {
            tokio::time::sleep_until(scheduled_probe).await;
        }
        let fetched_at = UtcTimestamp::now();
        let mut next_probe_after_response = scheduled_probe + PROBE_SPACING;
        let response = if let Some(cancellation) = cancellation {
            tokio::select! {
                () = cancellation.cancelled() => {
                    return Err(LabError::Cancelled("public candle page request cancelled".into()));
                }
                response = self.request_page(
                    market,
                    interval,
                    200,
                    to,
                    fetched_at,
                    &mut next_probe_after_response,
                ) => response,
            }
        } else {
            self.request_page(
                market,
                interval,
                200,
                to,
                fetched_at,
                &mut next_probe_after_response,
            )
            .await
        };
        if next_probe_after_response > scheduled_probe + PROBE_SPACING {
            let mut next_probe = self.next_probe.lock().await;
            *next_probe = (*next_probe).max(next_probe_after_response);
        }
        let response = response.map_err(|failure| failure.error)?;
        Ok((response, fetched_at))
    }

    /// Fetch the live Upbit market catalog (`v1/market/all`). Validation
    /// gate only: the response is bounded and never archived as raw
    /// evidence. Shares the request pacing gate with candle requests.
    ///
    /// # Errors
    /// Reports cancellation, an elapsed deadline and transport failures, with
    /// whether a retry may succeed.
    pub async fn fetch_market_catalog(
        &self,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<MarketCatalogResponse, FetchFailure> {
        let operation = async {
            let mut next_probe = self.next_probe.lock().await;
            tokio::time::sleep_until(*next_probe).await;
            *next_probe = Instant::now() + PROBE_SPACING;
            let url = format!("{}/v1/market/all?isDetails=false", self.base_url);
            let response = self
                .http
                .get(&url)
                .send()
                .await
                .map_err(|error| FetchFailure {
                    retryable: error.is_timeout(),
                    error: LabError::NetworkUnavailable(format!(
                        "upbit market catalog request: {error}"
                    )),
                })?;
            let http_status = response.status().as_u16();
            let _ = extract_remaining_req_and_apply_cooldown(
                response.headers(),
                http_status,
                &mut next_probe,
            );
            let body = read_body(response).await.map_err(FetchFailure::permanent)?;
            Ok(MarketCatalogResponse { http_status, body })
        };
        tokio::select! {
            () = cancellation.cancelled() => Err(FetchFailure::permanent(LabError::Cancelled("market catalog request cancelled".into()))),
            result = tokio::time::timeout_at(deadline, operation) => result.unwrap_or_else(|_| Err(FetchFailure::permanent(
                LabError::NetworkUnavailable("market catalog deadline elapsed".into())
            ))),
        }
    }

    /// Fetch live Upbit public orderbooks (`GET /v1/orderbook?markets=...`) for
    /// `1..=30` unique `KRW` markets, sharing the process-wide `next_probe`
    /// pacing gate and `MAX_RESPONSE_BYTES` receive cap.
    ///
    /// # Errors
    ///
    /// - [`LabError::InvalidConfig`] when `markets` is empty, exceeds 30 items,
    ///   or contains duplicate markets.
    /// - [`LabError::RateLimited`], [`LabError::TemporarilyBlocked`],
    ///   [`LabError::NetworkUnavailable`], [`LabError::CapacityExceeded`], or
    ///   [`LabError::ContractParse`] on HTTP/transport/decode failure.
    pub async fn fetch_orderbooks(
        &self,
        markets: &[MarketId],
    ) -> Result<Vec<OrderbookSnapshot>, LabError> {
        let market_query = validate_unique_market_batch(markets, MAX_ORDERBOOK_UNITS, "orderbook")?;
        let url = format!("{}/v1/orderbook?markets={market_query}", self.base_url);
        let (body, observed_at) = self.fetch_public_paced_json(&url, "orderbook").await?;
        decode_orderbooks(&body, markets, observed_at, self.origin)
    }

    /// Fetch recent Upbit public trade ticks (`GET /v1/trades/ticks?market=...&count=...`)
    /// ordered newest-first (`sequential_id` descending), sharing the
    /// process-wide `next_probe` pacing gate and `MAX_RESPONSE_BYTES` receive cap.
    ///
    /// # Errors
    ///
    /// - [`LabError::InvalidConfig`] when `count` is outside `1..=200`.
    /// - [`LabError::RateLimited`], [`LabError::TemporarilyBlocked`],
    ///   [`LabError::NetworkUnavailable`], [`LabError::CapacityExceeded`], or
    ///   [`LabError::ContractParse`] on HTTP/transport/decode failure.
    pub async fn fetch_trade_ticks(
        &self,
        market: &MarketId,
        count: u32,
    ) -> Result<Vec<TradeTick>, LabError> {
        if !(1..=MAX_TRADE_LIMIT).contains(&count) {
            return Err(LabError::InvalidConfig(format!(
                "trade tick count must be in 1..={MAX_TRADE_LIMIT}, got {count}"
            )));
        }
        let max_count = usize::try_from(count)
            .map_err(|_| LabError::InvalidConfig("trade tick count exceeds usize".into()))?;
        let url = format!(
            "{}/v1/trades/ticks?market={}&count={count}",
            self.base_url,
            market.code()
        );
        let (body, observed_at) = self.fetch_public_paced_json(&url, "trades/ticks").await?;
        decode_trade_ticks(&body, market, max_count, observed_at, self.origin)
    }

    /// Fetch the full live Upbit `KRW-*` market catalog with investment warning
    /// and caution flags (`GET /v1/market/all?isDetails=true`), sharing the
    /// process-wide `next_probe` pacing gate and `MAX_RESPONSE_BYTES` receive cap.
    ///
    /// # Errors
    ///
    /// [`LabError::RateLimited`], [`LabError::TemporarilyBlocked`],
    /// [`LabError::NetworkUnavailable`], [`LabError::CapacityExceeded`], or
    /// [`LabError::ContractParse`] on HTTP/transport/decode failure.
    pub async fn fetch_krw_market_catalog_details(
        &self,
    ) -> Result<(Vec<UpbitKrwMarketEntry>, UtcTimestamp), LabError> {
        let url = format!("{}/v1/market/all?isDetails=true", self.base_url);
        let (body, observed_at) = self.fetch_public_paced_json(&url, "market/all").await?;
        let entries = parse_krw_market_catalog_details(&body)?;
        Ok((entries, observed_at))
    }

    /// Fetch exact-Decimal 24h ticker snapshots (`GET /v1/ticker?markets=...`)
    /// for unique `KRW` markets in bounded chunks of at most 100 markets per
    /// paced request.
    ///
    /// # Errors
    /// Rejects empty or duplicate market lists and propagates HTTP/transport/decode errors.
    pub async fn fetch_krw_tickers(
        &self,
        markets: &[MarketId],
    ) -> Result<(Vec<UpbitTickerSnapshot>, UtcTimestamp), LabError> {
        if markets.is_empty() {
            return Err(LabError::InvalidConfig(
                "ticker request requires at least one KRW market".into(),
            ));
        }
        let mut unique = BTreeSet::new();
        for market in markets {
            let code = market.code();
            if !unique.insert(code.clone()) {
                return Err(LabError::InvalidConfig(format!(
                    "duplicate market in ticker request: {code}"
                )));
            }
        }
        let mut all = Vec::with_capacity(markets.len());
        let mut last_observed = UtcTimestamp::now();
        for chunk in markets.chunks(MAX_TICKER_QUERY_MARKETS) {
            let query = chunk
                .iter()
                .map(MarketId::code)
                .collect::<Vec<_>>()
                .join(",");
            let url = format!("{}/v1/ticker?markets={query}", self.base_url);
            let (body, observed_at) = self.fetch_public_paced_json(&url, "ticker").await?;
            last_observed = observed_at;
            all.extend(decode_krw_tickers(&body, observed_at)?);
        }
        all.sort_by_key(|snapshot| snapshot.market.code());
        Ok((all, last_observed))
    }

    /// Fetch exact-Decimal orderbook instrument rules
    /// (`GET /v1/orderbook/instruments?markets=...`) for `1..=30` unique `KRW`
    /// markets, sharing the process-wide `next_probe` pacing gate and
    /// `MAX_RESPONSE_BYTES` receive cap.
    ///
    /// # Errors
    ///
    /// - [`LabError::InvalidConfig`] when `markets` is empty, exceeds 30 items,
    ///   or contains duplicate markets.
    /// - [`LabError::RateLimited`], [`LabError::TemporarilyBlocked`],
    ///   [`LabError::NetworkUnavailable`], [`LabError::CapacityExceeded`], or
    ///   [`LabError::ContractParse`] on HTTP/transport/decode failure.
    pub async fn fetch_orderbook_instruments(
        &self,
        markets: &[MarketId],
    ) -> Result<Vec<UpbitInstrumentRule>, LabError> {
        let market_query = validate_unique_market_batch(
            markets,
            MAX_INSTRUMENT_QUERY_MARKETS,
            "orderbook instruments",
        )?;
        let url = format!(
            "{}/v1/orderbook/instruments?markets={market_query}",
            self.base_url
        );
        let (body, _observed_at) = self
            .fetch_public_paced_json(&url, "orderbook/instruments")
            .await?;
        decode_orderbook_instruments(&body, markets)
    }

    async fn acquire_public_json_pacing_slot(
        &self,
        label: &str,
        wait_timeout: Duration,
    ) -> Result<
        (
            tokio::sync::SemaphorePermit<'_>,
            tokio::sync::MutexGuard<'_, Instant>,
        ),
        LabError,
    > {
        let permit = self.paced_json_permits.try_acquire().map_err(|_| {
            LabError::CapacityExceeded(
                "public Upbit request queue saturated; try again shortly".into(),
            )
        })?;
        let next_probe = tokio::time::timeout(wait_timeout, async {
            let guard = self.next_probe.lock().await;
            tokio::time::sleep_until(*guard).await;
            guard
        })
        .await
        .map_err(|_| {
            LabError::RateLimited(format!(
                "upbit {label} pacing wait exceeded {} ms; try again shortly",
                wait_timeout.as_millis()
            ))
        })?;
        Ok((permit, next_probe))
    }

    async fn fetch_public_paced_json(
        &self,
        url: &str,
        label: &str,
    ) -> Result<(Vec<u8>, UtcTimestamp), LabError> {
        let (_permit, mut next_probe) = self
            .acquire_public_json_pacing_slot(label, PUBLIC_PACING_WAIT_TIMEOUT)
            .await?;
        *next_probe = Instant::now() + PROBE_SPACING;
        let response = self.http.get(url).send().await.map_err(|error| {
            LabError::NetworkUnavailable(format!("upbit {label} request: {error}"))
        })?;
        let http_status = response.status().as_u16();
        let _ = extract_remaining_req_and_apply_cooldown(
            response.headers(),
            http_status,
            &mut next_probe,
        );
        let body = read_body(response).await?;
        let observed_at = UtcTimestamp::now();
        drop(next_probe);
        if !(200..300).contains(&http_status) {
            return Err(match http_status {
                429 => LabError::RateLimited(format!(
                    "upbit {label} HTTP 429; public quota exhausted; wait before retrying"
                )),
                418 => LabError::TemporarilyBlocked(format!(
                    "upbit {label} HTTP 418; repeated limit violations; wait out the ban"
                )),
                _ => LabError::NetworkUnavailable(format!("upbit {label} HTTP {http_status}")),
            });
        }
        Ok((body, observed_at))
    }

    /// Bounded collection request. Waiting only occurs in the single job runner;
    /// interactive probes still reject immediately. No persistence happens here.
    ///
    /// # Errors
    /// Reports cancellation, an elapsed deadline and transport failures, with
    /// whether a retry may succeed.
    pub async fn collect_page(
        &self,
        market: &MarketId,
        interval: CandleInterval,
        to: UtcTimestamp,
        deadline: Instant,
        cancellation: &CancellationToken,
    ) -> Result<CandleResponse, FetchFailure> {
        let operation = async {
            let mut next_probe = self.next_probe.lock().await;
            tokio::time::sleep_until(*next_probe).await;
            *next_probe = Instant::now() + PROBE_SPACING;
            self.request_page(
                market,
                interval,
                200,
                Some(to),
                UtcTimestamp::now(),
                &mut next_probe,
            )
            .await
        };
        tokio::select! {
            () = cancellation.cancelled() => Err(FetchFailure::permanent(LabError::Cancelled("collection request cancelled".into()))),
            result = tokio::time::timeout_at(deadline, operation) => result.unwrap_or_else(|_| Err(FetchFailure::permanent(
                LabError::NetworkUnavailable("collection deadline elapsed".into())
            ))),
        }
    }

    async fn request_page(
        &self,
        market: &MarketId,
        interval: CandleInterval,
        count: u32,
        to: Option<UtcTimestamp>,
        fetched_at: UtcTimestamp,
        next_probe: &mut Instant,
    ) -> Result<CandleResponse, FetchFailure> {
        let mut url = format!(
            "{}/{}?market={}&count={count}",
            self.base_url,
            interval.upbit_endpoint(),
            market.code()
        );
        if let Some(to) = to {
            use std::fmt::Write as _;
            let _ = write!(url, "&to={}", to.to_rfc3339());
        }
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|error| FetchFailure {
                retryable: error.is_timeout(),
                error: LabError::NetworkUnavailable(format!("upbit request: {error}")),
            })?;
        let http_status = response.status().as_u16();
        let remaining_req =
            extract_remaining_req_and_apply_cooldown(response.headers(), http_status, next_probe);
        let body = read_body(response).await.map_err(FetchFailure::permanent)?;
        Ok(CandleResponse {
            source_url: url,
            fetched_at,
            http_status,
            remaining_req,
            body,
            origin: self.origin,
        })
    }
}

fn extract_remaining_req_and_apply_cooldown(
    headers: &reqwest::header::HeaderMap,
    http_status: u16,
    next_probe: &mut Instant,
) -> Option<String> {
    let remaining_req = headers
        .get("Remaining-Req")
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned());
    if matches!(http_status, 429 | 418)
        || remaining_req.as_deref().is_some_and(|header| {
            header
                .split(';')
                .any(|part| part.trim().split_once('=') == Some(("sec", "0")))
        })
    {
        *next_probe = (*next_probe).max(Instant::now() + Duration::from_secs(1));
    }
    remaining_req
}

fn validate_unique_market_batch(
    markets: &[MarketId],
    max: usize,
    context: &str,
) -> Result<String, LabError> {
    if markets.is_empty() || markets.len() > max {
        return Err(LabError::InvalidConfig(format!(
            "{context} market count must be in 1..={max}, got {}",
            markets.len()
        )));
    }
    let mut unique = BTreeSet::new();
    let mut codes = Vec::with_capacity(markets.len());
    for market in markets {
        let code = market.code();
        if !unique.insert(code.clone()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate market in {context} request: {code}"
            )));
        }
        codes.push(code);
    }
    Ok(codes.join(","))
}

/// Classify a non-success HTTP status of a preserved raw response.
#[must_use]
pub fn http_error(status: u16, hash: &str, raw_file: Option<&str>) -> LabError {
    let detail = format!(
        "upbit HTTP {status}; raw_sha256={hash}; raw_file={}",
        raw_file.unwrap_or("disabled")
    );
    match status {
        429 => LabError::RateLimited(format!(
            "{detail}; candle/IP quota exhausted; wait until the next second before retrying"
        )),
        418 => LabError::TemporarilyBlocked(format!(
            "{detail}; repeated limit violations; inspect the preserved response and wait out the ban before retrying"
        )),
        _ => LabError::NetworkUnavailable(detail),
    }
}

async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>, LabError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| LabError::NetworkUnavailable(format!("upbit body read: {error}")))?
    {
        if chunk.len() > MAX_RESPONSE_BYTES - bytes.len() {
            return Err(LabError::CapacityExceeded(format!(
                "Upbit response exceeds {MAX_RESPONSE_BYTES} bytes; incomplete body not archived"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Check that completed candles form one contiguous run at `interval`.
///
/// # Errors
/// [`LabError::DataGap`] when a candle is missing between two returned ones.
pub fn validate_continuity(
    candles: &[CandleRecord],
    interval: CandleInterval,
) -> Result<(), LabError> {
    for pair in candles.windows(2) {
        let distance = pair[0].open_time_utc.0 - pair[1].open_time_utc.0;
        if distance != interval.duration() {
            return Err(LabError::DataGap(format!(
                "missing candle interval between {} and {} (Upbit omits candles with no trades)",
                pair[1].open_time_utc, pair[0].open_time_utc
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
