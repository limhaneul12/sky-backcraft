//! Collection runs: fetch missing grid segments from the exchange, publish
//! every raw response before parsing it, commit pages durably and assemble
//! the dataset with the pure `collection` functions.

use crate::contracts::{
    CandleInterval, CandleObservation, CollectRequest, CollectionPage, ContentHash,
    DatasetSnapshot, LabError, MAX_COLLECTION_CALLS, MarketId, ObservationId, RawObjectRef,
    RequestId, UtcTimestamp, observation_digest,
};
use backcraft_market::collection::{ReuseInputs, assemble_dataset, missing_segments};
use backcraft_market::market_data::{CandleResponse, UpbitClient, parse_market_catalog};
use backcraft_market::upbit_candles::decode_candles;
use backcraft_storage::storage::RawObjectInput;
use backcraft_storage::storage::owner::DatabaseHandle;
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Collect exactly the requested grid, recording gaps instead of filling them.
/// Stored observations overlapping the coverage are reused; only missing grid
/// segments are fetched. Resume continues from durably committed pages.
/// # Errors
/// Reports invalid inputs, bounded network failures, cancellation or persistence failure.
/// Admitted DB operations are always awaited; cancellation is checked between pages.
#[expect(
    clippy::too_many_lines,
    reason = "one resumable collection cursor and publication lifecycle"
)]
pub async fn prepare_collection(
    client: &UpbitClient,
    database: &DatabaseHandle,
    request: CollectRequest,
    cancellation: &CancellationToken,
) -> Result<DatasetSnapshot, LabError> {
    request.validate(UtcTimestamp::now())?;
    let deadline = Instant::now() + Duration::from_mins(30);
    let mut calls = 0_u32;
    // Admission gate: every requested market must exist in the live Upbit
    // market catalog, so typo'd or non-listed symbols fail with a clear
    // rejection instead of an empty dataset. Counts against the collection
    // call budget like any other exchange request.
    check_cancel(cancellation)?;
    if calls >= MAX_COLLECTION_CALLS {
        return Err(LabError::ResourceLimit(format!(
            "collection_api_calls exhausted at stage=market_catalog_validation: \
             allowed={MAX_COLLECTION_CALLS} unit=exchange_calls used={calls}"
        )));
    }
    calls += 1;
    let catalog = fetch_market_catalog(client, deadline, cancellation).await?;
    for market in &request.markets {
        if !catalog.contains(&market.code()) {
            return Err(LabError::InvalidConfig(format!(
                "unknown or non-KRW Upbit market {} (validated against the live market catalog); \
                 check the symbol or pick a listed market",
                market.code()
            )));
        }
    }
    let registered = request.clone();
    database
        .call("begin_collection", move |store| {
            store.begin_collection(&registered)
        })
        .await?;
    let coverage = request
        .range
        .with_warmup(request.warmup_bars, request.data_resolution)?;
    let mut all_pages = Vec::new();
    let mut reused_observations: Vec<CandleObservation> = Vec::new();
    let mut reused_raw: Vec<RawObjectRef> = Vec::new();
    let mut revised: Vec<CandleObservation> = Vec::new();
    for market in &request.markets {
        check_cancel(cancellation)?;
        let request_id = request.request_id.clone();
        let queried_market = market.clone();
        let mut pages = database
            .call("resume_collection", move |store| {
                store.load_collection_pages(&request_id, &queried_market)
            })
            .await?;
        let reuse_markets = vec![market.clone()];
        let reuse_interval = request.data_resolution;
        let (stored, stored_raw) = database
            .call("load_reusable_data", move |store| {
                let observations = store.load_reusable_observations(
                    &reuse_markets,
                    reuse_interval,
                    coverage.start(),
                    coverage.end(),
                )?;
                let raw = store.load_reusable_raw_objects(
                    &reuse_markets,
                    reuse_interval,
                    coverage.start(),
                    coverage.end(),
                )?;
                Ok((observations, raw))
            })
            .await?;
        let covered: BTreeSet<UtcTimestamp> = stored
            .iter()
            .map(|observation| observation.candle.open_time_utc)
            .collect();
        let stored_values: BTreeSet<(UtcTimestamp, &ContentHash)> = stored
            .iter()
            .map(|observation| {
                (
                    observation.candle.open_time_utc,
                    &observation.content_digest,
                )
            })
            .collect();
        let segments = missing_segments(&coverage, request.data_resolution, &covered)?;
        for (segment_start, segment_end) in segments {
            let mut cursor = Some(segment_end);
            while let Some(to) = cursor.filter(|to| *to > segment_start) {
                check_cancel(cancellation)?;
                let published = fetch_published(
                    client,
                    database,
                    &request.request_id,
                    market,
                    request.data_resolution,
                    to,
                    deadline,
                    cancellation,
                    &mut calls,
                )
                .await?;
                let mut candles = decode_candles(
                    &published.body,
                    market,
                    request.data_resolution,
                    published.object.fetched_at,
                )?;
                candles.sort_by_key(|candle| candle.open_time_utc);
                if candles.iter().any(|candle| candle.open_time_utc >= to) {
                    return Err(LabError::ContractParse(
                        "Upbit exclusive cursor returned a candle at/after to".into(),
                    ));
                }
                let next_to = candles.first().map(|candle| candle.open_time_utc);
                if next_to.is_some_and(|next| next >= to) {
                    return Err(LabError::ContractParse(
                        "Upbit cursor did not advance".into(),
                    ));
                }
                let mut observations = Vec::with_capacity(candles.len());
                for candle in candles {
                    if !coverage.contains(candle.open_time_utc) {
                        continue;
                    }
                    let digest = observation_digest(&candle)?;
                    let opened = candle.open_time_utc;
                    let observation = CandleObservation {
                        id: ObservationId::from_seed(digest.as_str()),
                        candle,
                        content_digest: digest,
                        raw_object_ids: vec![published.object.id.clone()],
                        constituent_ids: Vec::new(),
                    };
                    // Count-based pages overrun into stored slots; persisting a differing
                    // value there would leave two rows for one slot in later reuse.
                    if covered.contains(&opened)
                        && !stored_values.contains(&(opened, &observation.content_digest))
                    {
                        revised.push(observation);
                    } else {
                        observations.push(observation);
                    }
                }
                let page = CollectionPage {
                    request_id: request.request_id.clone(),
                    market: market.clone(),
                    requested_to: to,
                    next_to,
                    raw_object: published.object,
                    observations,
                    page_index: u32::try_from(pages.len())
                        .map_err(|_| LabError::ResourceLimit("page index overflow".into()))?,
                };
                let committed = page.clone();
                database
                    .call("commit_collection_page", move |store| {
                        store.commit_page(&committed)
                    })
                    .await?;
                cursor = page.next_to;
                pages.push(page);
                tracing::info!(target: crate::log_target::INGEST_COLLECTION, event = "collection_page_committed", request_id = %request.request_id,
                    market = %market, pages = pages.len(), calls);
            }
        }
        reused_observations.extend(stored);
        reused_raw.extend(stored_raw);
        all_pages.extend(pages);
    }
    check_cancel(cancellation)?;
    let request_id = request.request_id.clone();
    let raw_objects = database
        .call("collection_raw_provenance", move |store| {
            store.load_collection_raw_objects(&request_id)
        })
        .await?;
    let reuse = ReuseInputs {
        observations: &reused_observations,
        raw_objects: &reused_raw,
        api_calls: calls,
        revised: &revised,
    };
    assemble_dataset(request, &all_pages, &raw_objects, &reuse)
}

/// Collect and publish a standalone local snapshot without a durable job attempt.
/// Job orchestration uses `prepare_collection` and atomically publishes its output.
/// # Errors
/// Preserves collection, cancellation and storage publication failures.
pub async fn collect(
    client: &UpbitClient,
    database: &DatabaseHandle,
    request: CollectRequest,
    cancellation: &CancellationToken,
) -> Result<DatasetSnapshot, LabError> {
    let snapshot = prepare_collection(client, database, request, cancellation).await?;
    check_cancel(cancellation)?;
    database
        .call("freeze_dataset", move |store| {
            store.finish_dataset(&snapshot)?;
            Ok(snapshot)
        })
        .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "one bounded network/persistence operation context"
)]
async fn fetch_published(
    client: &UpbitClient,
    database: &DatabaseHandle,
    request_id: &RequestId,
    market: &MarketId,
    interval: CandleInterval,
    to: UtcTimestamp,
    deadline: Instant,
    cancellation: &CancellationToken,
    calls: &mut u32,
) -> Result<backcraft_storage::storage::PublishedRaw, LabError> {
    for attempt in 0..3 {
        check_cancel(cancellation)?;
        if *calls >= MAX_COLLECTION_CALLS {
            return Err(LabError::ResourceLimit(format!(
                "collection_api_calls exhausted at stage=page_fetch: \
                 allowed={MAX_COLLECTION_CALLS} unit=exchange_calls used={calls} \
                 scope=this_collection_request; remedy: split the range, raise the \
                 data_resolution, or submit a fresh request_id (reuse skips stored rows)"
            )));
        }
        *calls += 1;
        let response = match client
            .collect_page(market, interval, to, deadline, cancellation)
            .await
        {
            Ok(response) => response,
            Err(failure) if failure.retryable && attempt < 2 => {
                retry_delay(deadline, cancellation).await?;
                continue;
            }
            Err(failure) => return Err(failure.error),
        };
        let status = response.http_status;
        let published = publish_response(database, request_id, response).await?;
        if (200..300).contains(&status) {
            return Ok(published);
        }
        if status == 418 {
            return Err(LabError::TemporarilyBlocked(format!(
                "Upbit HTTP418; inspect raw {} and wait the full provider ban; collection stopped",
                published.object.id
            )));
        }
        if (status == 429 || (500..600).contains(&status)) && attempt < 2 {
            retry_delay(deadline, cancellation).await?;
            continue;
        }
        return Err(if status == 429 {
            LabError::RateLimited(format!(
                "Upbit HTTP429 after bounded attempts; raw {}",
                published.object.id
            ))
        } else {
            LabError::NetworkUnavailable(format!("Upbit HTTP{status}; raw {}", published.object.id))
        });
    }
    Err(LabError::NetworkUnavailable(
        "collection retry budget exhausted".into(),
    ))
}

async fn publish_response(
    database: &DatabaseHandle,
    request_id: &RequestId,
    response: CandleResponse,
) -> Result<backcraft_storage::storage::PublishedRaw, LabError> {
    let request_id = request_id.clone();
    database
        .call("publish_collection_raw", move |store| {
            let used = store.collection_raw_bytes(&request_id)?;
            let incoming = u64::try_from(response.body.len())
                .map_err(|_| LabError::ResourceLimit("response length overflow".into()))?;
            if used
                .checked_add(incoming)
                .is_none_or(|total| total > backcraft_storage::storage::MAX_COLLECTION_BYTES)
            {
                return Err(LabError::ResourceLimit(format!(
                    "collection_raw_bytes exhausted at stage=raw_publication: \
                     allowed={} unit=bytes used={used} incoming={incoming} \
                     scope=this_collection_request; remedy: shrink the range or raise \
                     the data_resolution; deleting datasets restores shared file space \
                     but not this per-request budget",
                    backcraft_storage::storage::MAX_COLLECTION_BYTES
                )));
            }
            let published = store.publish_raw(RawObjectInput {
                source_url: response.source_url,
                fetched_at: response.fetched_at,
                persisted_at: UtcTimestamp::now(),
                http_status: response.http_status,
                remaining_req: response.remaining_req,
                origin: response.origin,
                body: response.body,
            })?;
            // Rejected-response evidence is also discoverable by raw identity.
            store.catalog_collection_raw(&request_id, &published.object)?;
            Ok(published)
        })
        .await
}

/// Fetch and parse the live Upbit market catalog with the same bounded
/// retry semantics as candle pages.
async fn fetch_market_catalog(
    client: &UpbitClient,
    deadline: Instant,
    cancellation: &CancellationToken,
) -> Result<std::collections::BTreeSet<String>, LabError> {
    for attempt in 0..3 {
        check_cancel(cancellation)?;
        let response = match client.fetch_market_catalog(deadline, cancellation).await {
            Ok(response) => response,
            Err(failure) if failure.retryable && attempt < 2 => {
                retry_delay(deadline, cancellation).await?;
                continue;
            }
            Err(failure) => return Err(failure.error),
        };
        let status = response.http_status;
        if (200..300).contains(&status) {
            let markets = parse_market_catalog(&response.body)?;
            return Ok(markets.into_iter().collect());
        }
        if status == 418 {
            return Err(LabError::TemporarilyBlocked(
                "Upbit HTTP418 while validating the market catalog; wait out the ban before retrying"
                    .into(),
            ));
        }
        if status == 429 || (500..600).contains(&status) {
            retry_delay(deadline, cancellation).await?;
            continue;
        }
        return Err(LabError::NetworkUnavailable(format!(
            "Upbit HTTP{status} while validating the market catalog"
        )));
    }
    Err(LabError::NetworkUnavailable(
        "market catalog retry budget exhausted".into(),
    ))
}

async fn retry_delay(deadline: Instant, cancellation: &CancellationToken) -> Result<(), LabError> {
    tokio::select! {
        () = cancellation.cancelled() => Err(LabError::Cancelled("collection cancelled between retries".into())),
        () = tokio::time::sleep_until(deadline) => Err(LabError::NetworkUnavailable("collection deadline elapsed".into())),
        () = tokio::time::sleep(Duration::from_secs(1)) => Ok(()),
    }
}

fn check_cancel(token: &CancellationToken) -> Result<(), LabError> {
    if token.is_cancelled() {
        Err(LabError::Cancelled(
            "collection cancelled at checkpoint".into(),
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
