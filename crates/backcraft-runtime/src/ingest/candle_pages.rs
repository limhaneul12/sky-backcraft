//! Candle page fetches that publish each raw provider response through the
//! database owner before it is parsed: interactive probes, paper-session polls
//! and public-feed recovery pages.

use crate::contracts::{
    CandleInterval, ContentHash, LabError, MarketId, ProbeCount, ProbeReport, UtcTimestamp,
};
use backcraft_market::market_data::{
    CandleResponse, UpbitClient, http_error, parse_candle_bytes, validate_continuity,
};
use backcraft_market::upbit_candles::decode_candles;
use backcraft_storage::storage::RawObjectInput;
use backcraft_storage::storage::owner::DatabaseHandle;
use tokio_util::sync::CancellationToken;

/// One real network probe. Requests one extra candle so that the newest,
/// possibly still-forming candle can be dropped while still returning
/// `completed_count` completed candles.
///
/// # Errors
///
/// [`LabError::NetworkUnavailable`] on transport or HTTP-level failures,
/// [`LabError::ContractParse`] when the wire payload violates the candle
/// contract, [`LabError::DataGap`] when fewer than `completed_count`
/// completed candles exist in the response, and [`LabError::Internal`]
/// when the raw response cannot be persisted.
pub async fn fetch_completed_candles(
    client: &UpbitClient,
    market: &MarketId,
    interval: CandleInterval,
    completed_count: ProbeCount,
    database: Option<&DatabaseHandle>,
) -> Result<ProbeReport, LabError> {
    // The page keeps the in-flight probe slot reserved until publish and parse end.
    client
        .request_probe_page(market, interval, completed_count)
        .await?
        .consume(async |response, fetched_at| {
            publish_probe(
                response,
                fetched_at,
                market,
                interval,
                completed_count,
                database,
            )
            .await
        })
        .await
}

/// Publish one probe response when a database is given, then check and parse it.
async fn publish_probe(
    response: CandleResponse,
    fetched_at: UtcTimestamp,
    market: &MarketId,
    interval: CandleInterval,
    completed_count: ProbeCount,
    database: Option<&DatabaseHandle>,
) -> Result<ProbeReport, LabError> {
    let source_url = response.source_url.clone();
    let http_status = response.http_status;
    let remaining_req = response.remaining_req.clone();
    let origin = response.origin;
    let raw_sha256 = ContentHash::of_bytes(&response.body).to_string();
    let (raw, raw_file) = if let Some(database) = database {
        let published = database
            .call("publish_probe_raw", move |store| {
                let result = store.publish_raw(RawObjectInput {
                    source_url: response.source_url,
                    fetched_at: response.fetched_at,
                    persisted_at: UtcTimestamp::now(),
                    http_status: response.http_status,
                    remaining_req: response.remaining_req,
                    origin: response.origin,
                    body: response.body,
                })?;
                store.catalog_raw(&result.object)?;
                Ok(result)
            })
            .await?;
        (
            published.body,
            Some(format!("{}/body.json.gz", published.object.relative_path)),
        )
    } else {
        (response.body, None)
    };
    if !(200..300).contains(&http_status) {
        return Err(http_error(http_status, &raw_sha256, raw_file.as_deref()));
    }
    let mut candles = parse_candle_bytes(&raw, market, interval, fetched_at)?;
    let requested = usize::try_from(completed_count.get())
        .map_err(|_| LabError::InvalidConfig("completed_count out of range".to_owned()))?;
    candles.retain(|record| record.completed);
    candles.truncate(requested);
    if candles.len() < requested {
        return Err(LabError::DataGap(format!(
            "requested {} completed candles, wire contained only {} at fetched_at={fetched_at} (Upbit omits candles with no trades); raw_sha256={raw_sha256}",
            completed_count.get(),
            candles.len()
        )));
    }
    validate_continuity(&candles, interval)?;

    Ok(ProbeReport {
        market: market.code().clone(),
        interval,
        requested_completed_count: completed_count.get(),
        fetched_at,
        source_url,
        http_status,
        raw_sha256,
        raw_file,
        remaining_req,
        origin,
        candles,
    })
}

/// Fetch completed candles for an active `RUNNING` paper session and return
/// the published raw object and ascending `CandleObservation`s.
pub(crate) async fn poll_paper_observations(
    client: &UpbitClient,
    market: &MarketId,
    interval: CandleInterval,
    completed_count: ProbeCount,
    database: &DatabaseHandle,
) -> Result<
    (
        crate::contracts::RawObjectRef,
        Vec<crate::contracts::CandleObservation>,
    ),
    LabError,
> {
    let (response, fetched_at) = client
        .request_paper_poll_page(market, interval, completed_count)
        .await?;
    let http_status = response.http_status;
    let raw_sha256 = ContentHash::of_bytes(&response.body).to_string();
    let published = database
        .call("publish_paper_poll_raw", move |store| {
            let result = store.publish_raw(RawObjectInput {
                source_url: response.source_url,
                fetched_at: response.fetched_at,
                persisted_at: UtcTimestamp::now(),
                http_status: response.http_status,
                remaining_req: response.remaining_req,
                origin: response.origin,
                body: response.body,
            })?;
            store.catalog_raw(&result.object)?;
            Ok(result)
        })
        .await?;
    let raw_file = format!("{}/body.json.gz", published.object.relative_path);
    if !(200..300).contains(&http_status) {
        return Err(http_error(http_status, &raw_sha256, Some(&raw_file)));
    }
    let mut candles = parse_candle_bytes(&published.body, market, interval, fetched_at)?;
    let requested = usize::try_from(completed_count.get())
        .map_err(|_| LabError::InvalidConfig("completed_count out of range".to_owned()))?;
    candles.retain(|record| record.completed);
    candles.truncate(requested);
    candles.reverse();
    let mut observations = Vec::with_capacity(candles.len());
    for candle in candles {
        let digest = crate::contracts::observation_digest(&candle)?;
        observations.push(crate::contracts::CandleObservation {
            id: crate::contracts::ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: vec![published.object.id.clone()],
            constituent_ids: Vec::new(),
        });
    }
    Ok((published.object, observations))
}

/// Fetch and preserve one complete 200-row public recovery page. Unlike the
/// legacy bootstrap projection, this retains every completed row from the raw
/// page so absence validation cannot overlook an inner provider candle.
///
/// # Errors
/// Propagates cancellation, network/HTTP, raw-storage, parse and persistence errors.
pub(crate) async fn poll_paper_observation_page(
    client: &UpbitClient,
    market: &MarketId,
    interval: CandleInterval,
    to: Option<UtcTimestamp>,
    cancellation: Option<&CancellationToken>,
    database: &DatabaseHandle,
) -> Result<
    (
        crate::contracts::RawObjectRef,
        Vec<crate::contracts::CandleObservation>,
    ),
    LabError,
> {
    let (response, fetched_at) = client
        .request_recovery_page(market, interval, to, cancellation)
        .await?;
    let raw_sha256 = ContentHash::of_bytes(&response.body);
    let status = response.http_status;
    let published = database
        .call("publish_public_feed_recovery_raw", move |store| {
            let published = store.publish_raw(RawObjectInput {
                source_url: response.source_url,
                fetched_at: response.fetched_at,
                persisted_at: UtcTimestamp::now(),
                http_status: response.http_status,
                remaining_req: response.remaining_req,
                origin: response.origin,
                body: response.body,
            })?;
            store.catalog_raw(&published.object)?;
            Ok(published)
        })
        .await?;
    if !(200..300).contains(&status) {
        return Err(http_error(
            status,
            raw_sha256.as_str(),
            Some(&format!("{}/body.json.gz", published.object.relative_path)),
        ));
    }
    let candles = decode_candles(&published.body, market, interval, fetched_at)?;
    let mut observations = Vec::with_capacity(candles.len());
    for candle in candles.into_iter().filter(|candle| candle.completed).rev() {
        let content_digest = crate::contracts::observation_digest(&candle)?;
        observations.push(crate::contracts::CandleObservation {
            id: crate::contracts::ObservationId::from_seed(content_digest.as_str()),
            candle,
            content_digest,
            raw_object_ids: vec![published.object.id.clone()],
            constituent_ids: Vec::new(),
        });
    }
    Ok((published.object, observations))
}

#[cfg(test)]
mod tests;
