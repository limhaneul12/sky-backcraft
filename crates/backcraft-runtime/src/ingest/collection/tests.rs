use super::*;
use crate::contracts::{DatasetStatus, QualityKind, QualitySeverity, UtcRange};
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use backcraft_storage::storage::owner::DatabaseOwner;
use std::collections::VecDeque;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
type ScriptedResponses = Arc<Mutex<VecDeque<(StatusCode, Vec<u8>)>>>;

struct TempRoot(std::path::PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-collection-{label}-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("create collection test root");
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ignored = fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone)]
struct ScriptedServer {
    responses: ScriptedResponses,
    seen_to: Arc<Mutex<Vec<Option<String>>>>,
}

struct RunningServer {
    base_url: String,
    seen_to: Arc<Mutex<Vec<Option<String>>>>,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
}

async fn scripted_response(
    State(script): State<ScriptedServer>,
    uri: Uri,
) -> (StatusCode, [(&'static str, &'static str); 1], Vec<u8>) {
    let absolute = format!("http://localhost{uri}");
    let to = reqwest::Url::parse(&absolute)
        .expect("local scripted request URI")
        .query_pairs()
        .find(|(key, _)| key == "to")
        .map(|(_, value)| value.into_owned());
    script.seen_to.lock().expect("seen cursor lock").push(to);
    let response = script
        .responses
        .lock()
        .expect("script response lock")
        .pop_front()
        .unwrap_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            b"script exhausted".to_vec(),
        ));
    (
        response.0,
        [("Remaining-Req", "group=candle; min=1800; sec=9")],
        response.1,
    )
}

async fn start_server(
    responses: Vec<(StatusCode, Vec<u8>)>,
) -> Result<RunningServer, std::io::Error> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let seen_to = Arc::new(Mutex::new(Vec::new()));
    let state = ScriptedServer {
        responses: Arc::new(Mutex::new(responses.into())),
        seen_to: seen_to.clone(),
    };
    let app = axum::Router::new()
        .fallback(scripted_response)
        .with_state(state);
    let (stop_tx, stop_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ignored = stop_rx.await;
            })
            .await
    });
    Ok(RunningServer {
        base_url: format!("http://{address}"),
        seen_to,
        stop: stop_tx,
        task: server,
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one journey covers retry, raw preservation, durable resume and slim format storage"
)]
fn pagination_retry_raw_before_parse_and_durable_resume_cover_more_than_200_rows()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempRoot::new("resume");
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let request = collection_request("request-pagination");
    let request_id = request.request_id.clone();
    let market = request.markets[0].clone();
    let outcome: Result<(), Box<dyn std::error::Error>> = runtime.block_on(async {
        let first_page = wire_page(1, 201);
        let retry_body = b"{\"error\":\"temporary\"}".to_vec();
        let malformed_body = b"not-json-after-retry".to_vec();
        // The catalog admission gate issues one market/all request before the
        // first candle page of every collect call.
        let catalog_body = br#"[{"market":"KRW-BTC"}]"#.to_vec();
        let first_server = start_server(vec![
            (StatusCode::OK, catalog_body.clone()),
            (StatusCode::OK, first_page),
            (StatusCode::INTERNAL_SERVER_ERROR, retry_body.clone()),
            (StatusCode::OK, malformed_body.clone()),
        ])
        .await?;
        let first_seen = first_server.seen_to.clone();
        let client = UpbitClient::synthetic_local(&first_server.base_url)?;
        let interrupted = tokio::time::timeout(
            Duration::from_secs(10),
            collect(
                &client,
                &database,
                request.clone(),
                &CancellationToken::new(),
            ),
        )
        .await;
        drop(client);
        let _ignored = first_server.stop.send(());
        let stopped = tokio::time::timeout(Duration::from_secs(2), first_server.task)
            .await
            .map_err(|_| "first scripted server did not stop")?;
        stopped??;
        let error = interrupted
            .map_err(|_| "interrupted collection exceeded test deadline")?
            .expect_err("malformed retry must stop collection");
        assert!(matches!(error, LabError::ContractParse(_)));

        let inspect_request = request_id.clone();
        let inspect_market = market.clone();
        let (pages, raw_bodies) = database
            .call("inspect_interrupted_collection", move |store| {
                let pages = store.load_collection_pages(&inspect_request, &inspect_market)?;
                let raw = store.load_collection_raw_objects(&inspect_request)?;
                let bodies = raw
                    .iter()
                    .map(|object| store.raw_objects().read_verified(object))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((pages, bodies))
            })
            .await?;
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].observations.len(), 200);
        assert_eq!(raw_bodies.len(), 3);
        assert_eq!(raw_bodies[1], retry_body);
        assert_eq!(raw_bodies[2], malformed_body);

        let resume_server = start_server(vec![
            (StatusCode::OK, catalog_body),
            (StatusCode::OK, wire_page(0, 1)),
        ])
        .await?;
        let resume_seen = resume_server.seen_to.clone();
        let resume_client = UpbitClient::synthetic_local(&resume_server.base_url)?;
        let resumed_result = tokio::time::timeout(
            Duration::from_secs(10),
            collect(
                &resume_client,
                &database,
                request.clone(),
                &CancellationToken::new(),
            ),
        )
        .await;
        drop(resume_client);
        let _ignored = resume_server.stop.send(());
        let stopped = tokio::time::timeout(Duration::from_secs(2), resume_server.task)
            .await
            .map_err(|_| "resume scripted server did not stop")?;
        stopped??;
        let resumed = resumed_result.map_err(|_| "resumed collection exceeded test deadline")??;
        assert_eq!(resumed.manifest.status, DatasetStatus::Ready);
        assert_eq!(resumed.observations.len(), 201);
        assert_eq!(resumed.manifest.raw_objects.len(), 4);

        let first_cursors = first_seen.lock().expect("first cursor lock").clone();
        let resume_cursors = resume_seen.lock().expect("resume cursor lock").clone();
        // Cursor 0 is the catalog request (no `to`); the retry repeats the
        // same `to` as its first attempt.
        assert_eq!(first_cursors.len(), 4);
        assert_eq!(first_cursors[2], first_cursors[3]);
        assert_eq!(resume_cursors, vec![None, first_cursors[2].clone()]);
        Ok(())
    });
    owner.shutdown()?;
    let connection = rusqlite::Connection::open_with_flags(
        root.0.join("lab.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let rows = connection
        .prepare(
            "SELECT page_index, length(page_json), instr(page_json, 'slim_v1') \
             FROM collection_pages ORDER BY page_index",
        )?
        .query_map([], |row| {
            Ok((
                row.get::<_, u32>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(rows.len(), 2);
    for (page_index, json_bytes, slim_mark) in rows {
        assert!(
            slim_mark > 0,
            "page {page_index} must store the slim header"
        );
        assert!(
            json_bytes < 2048,
            "page {page_index} stored {json_bytes} bytes; slim headers stay under 2 KiB"
        );
    }
    outcome
}

async fn collect_scripted(
    database: &DatabaseHandle,
    request: CollectRequest,
    page: Vec<u8>,
) -> Result<DatasetSnapshot, Box<dyn std::error::Error>> {
    let server = start_server(vec![
        (StatusCode::OK, br#"[{"market":"KRW-BTC"}]"#.to_vec()),
        (StatusCode::OK, page),
    ])
    .await?;
    let client = UpbitClient::synthetic_local(&server.base_url)?;
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        collect(&client, database, request, &CancellationToken::new()),
    )
    .await;
    drop(client);
    let _ignored = server.stop.send(());
    tokio::time::timeout(Duration::from_secs(2), server.task)
        .await
        .map_err(|_| "scripted server did not stop")???;
    Ok(result.map_err(|_| "collection exceeded test deadline")??)
}

#[test]
fn consecutive_overrunning_collections_keep_one_stored_row_per_slot()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempRoot::new("overrun");
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let ranged = |id: &str, end: i64| CollectRequest {
        range: UtcRange::new(time(0), time(end)).expect("range"),
        ..collection_request(id)
    };
    let outcome: Result<(), Box<dyn std::error::Error>> = runtime.block_on(async {
        let first = collect_scripted(&database, ranged("overrun-1", 10), wire_page(0, 10)).await?;
        assert_eq!(first.manifest.status, DatasetStatus::Ready);
        let stored_digest = first.observations[7].content_digest.clone();
        // Count-based pages run past each missing segment into stored hour 7,
        // whose exchange value was revised between collections.
        for (id, end, opening) in [("overrun-2", 20, 101), ("overrun-3", 30, 102)] {
            let page = wire_page_revised(5, end, Some((7, opening)));
            let snapshot = collect_scripted(&database, ranged(id, end), page).await?;
            assert_eq!(snapshot.manifest.status, DatasetStatus::Ready, "{id}");
            let warnings: Vec<_> = snapshot
                .manifest
                .quality_issues
                .iter()
                .filter(|issue| issue.kind == QualityKind::DuplicateConflict)
                .collect();
            assert_eq!(warnings.len(), 1, "{id}");
            assert_eq!(warnings[0].severity, QualitySeverity::Warning, "{id}");
            assert_eq!(
                snapshot.observations[7].content_digest, stored_digest,
                "{id}"
            );
        }
        Ok(())
    });
    owner.shutdown()?;
    outcome?;
    let connection = rusqlite::Connection::open_with_flags(
        root.0.join("lab.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let duplicated_slots: i64 = connection.query_row(
        "SELECT COUNT(*) FROM (SELECT 1 FROM candle_observations \
         GROUP BY market, interval, open_time_ms HAVING COUNT(*) > 1)",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(duplicated_slots, 0);
    Ok(())
}

fn collection_request(id: &str) -> CollectRequest {
    CollectRequest {
        request_id: RequestId::new(id).expect("request ID"),
        markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
        range: UtcRange::new(time(0), time(201)).expect("range"),
        data_resolution: CandleInterval::H1,
        warmup_bars: 0,
        completed_only: true,
    }
}

fn wire_page(start: i64, end: i64) -> Vec<u8> {
    wire_page_revised(start, end, None)
}

fn wire_page_revised(start: i64, end: i64, revised: Option<(i64, i64)>) -> Vec<u8> {
    let rows: Vec<_> = (start..end)
        .rev()
        .map(|hour| {
            let opened = time(hour)
                .0
                .naive_utc()
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string();
            serde_json::json!({
                "market": "KRW-BTC",
                "candle_date_time_utc": opened,
                "opening_price": revised
                    .filter(|(revised_hour, _)| *revised_hour == hour)
                    .map_or(100, |(_, opening)| opening),
                "high_price": 110,
                "low_price": 90,
                "trade_price": 105,
                "candle_acc_trade_volume": 2,
                "candle_acc_trade_price": 210
            })
        })
        .collect();
    serde_json::to_vec(&rows).expect("serialize wire page")
}

fn time(hour: i64) -> UtcTimestamp {
    UtcTimestamp(
        UtcTimestamp::parse_rfc3339("2024-01-01T00:00:00Z")
            .expect("base time")
            .0
            .checked_add_signed(chrono::Duration::hours(hour))
            .expect("fixture time"),
    )
}
