use super::*;
use crate::storage::{RawObjectInput, Store};
use backcraft_contracts::{
    AssetQuantity, BasisPoints, CandleRecord, CostPolicy, ExecutionPolicy, MarketDataOrigin,
    MarketId, PaperMarketRuleScenario, PaperMarketStart, PaperSessionWrite, PolicyRevisionRef,
    PriceKrw, QuoteAmount, RawObjectId, RequestId, TickBand, UtcTimestamp, Weight,
    observation_digest,
};
use chrono::Duration;
use rust_decimal::Decimal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_ROOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-paper-shadow-{label}-{}-{}",
            std::process::id(),
            TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("valid test timestamp")
}

fn observation(index: i64, raw_object_id: &RawObjectId) -> Result<CandleObservation, LabError> {
    let open = time("2026-10-01T00:00:00Z");
    let open_time = UtcTimestamp(open.0 + Duration::hours(index));
    let close_time = UtcTimestamp(open_time.0 + CandleInterval::H1.duration());
    let price = PriceKrw::new(Decimal::from(100))?;
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::H1,
        open_time_utc: open_time,
        close_time_utc: close_time,
        open: price,
        high: PriceKrw::new(Decimal::from(101))?,
        low: PriceKrw::new(Decimal::from(99))?,
        close: price,
        volume: AssetQuantity::new(Decimal::from(1_000))?,
        quote_turnover: QuoteAmount::new(Decimal::from(100_000))?,
        completed: true,
    };
    let digest = observation_digest(&candle)?;
    Ok(CandleObservation {
        id: backcraft_contracts::ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: vec![raw_object_id.clone()],
        constituent_ids: Vec::new(),
    })
}

fn costs() -> Result<CostPolicy, LabError> {
    Ok(CostPolicy {
        buy_fee_bps: BasisPoints::new(Decimal::from(10))?,
        sell_fee_bps: BasisPoints::new(Decimal::from(10))?,
        maker_fee_bps: BasisPoints::new(Decimal::from(5))?,
        half_spread_bps: BasisPoints::new(Decimal::ZERO)?,
        slippage_bps: BasisPoints::new(Decimal::ZERO)?,
        impact_bps: BasisPoints::new(Decimal::ZERO)?,
        assumption_label: "SYNTHETIC_TEST_ONLY paper shadow costs".into(),
        dynamic: None,
    })
}

fn market_rules() -> Result<PaperMarketRuleScenario, LabError> {
    Ok(PaperMarketRuleScenario::SimulatedScenario {
        min_notional: QuoteAmount::new(Decimal::ONE)?,
        quantity_step: AssetQuantity::new(Decimal::new(1, 2))?,
        ticks: vec![TickBand {
            lower_bound: QuoteAmount::new(Decimal::ZERO)?,
            tick: PriceKrw::new(Decimal::ONE)?,
        }],
        assumption_label: "SYNTHETIC_TEST_ONLY paper shadow rules".into(),
    })
}

fn durable_state(
    store: &Store,
    session_id: &backcraft_contracts::PaperSessionId,
    sequence: u64,
) -> Result<serde_json::Value, LabError> {
    let session = store.paper_stored_view_json_for_test(session_id)?;
    let checkpoints = store.paper_checkpoint_digests_for_test(session_id)?;
    let review = store.paper_review_events(session_id, None, Some(sequence), 100)?;
    Ok(serde_json::json!({
        "session": session,
        "checkpoints": checkpoints,
        "review": review,
    }))
}

fn start_saved_session(
    store: &mut Store,
) -> Result<
    (
        backcraft_contracts::PaperSessionView,
        PolicyRevisionRef,
        Vec<CandleObservation>,
    ),
    LabError,
> {
    let started_at = time("2026-10-01T00:00:00Z");
    let builtins = backcraft_contracts::builtin_policy_definitions()?;
    store.seed_builtin_policies_once(&builtins, started_at)?;
    let baseline = store
        .paper_start_options()?
        .policy_options
        .into_iter()
        .find(|option| option.family == backcraft_contracts::StrategyKind::BuyAndHold)
        .ok_or_else(|| LabError::DataCorrupt("built-in BuyAndHold policy is missing".into()))?
        .reference;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let write = PaperSessionWrite::Start {
        request_id: RequestId::new("shadow-store-fixture")?,
        policy_ref: baseline.clone(),
        decision_interval: CandleInterval::H1,
        execution_resolution: CandleInterval::H1,
        latency_ms: 0,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        markets: vec![PaperMarketStart {
            market: market.clone(),
            initial_cash: QuoteAmount::new(Decimal::from(10_000))?,
            costs: costs()?,
            market_rules: market_rules()?,
        }],
    };
    let session_id = store.paper_write(&write, started_at)?.session.session_id;
    let raw = store.publish_raw(RawObjectInput {
        source_url: "https://api.upbit.com/v1/candles/minutes/60?market=KRW-BTC".into(),
        fetched_at: started_at,
        persisted_at: started_at,
        http_status: 200,
        remaining_req: Some("group=candle; sec=9".into()),
        origin: MarketDataOrigin::ExchangeObserved,
        body: b"SYNTHETIC_TEST_ONLY finalized PAPER candle page".to_vec(),
    })?;
    store.catalog_raw(&raw.object)?;
    let bars = vec![
        observation(0, &raw.object.id)?,
        observation(1, &raw.object.id)?,
        observation(2, &raw.object.id)?,
    ];
    let cutoff = bars
        .last()
        .map(|bar| bar.candle.close_time_utc)
        .ok_or_else(|| LabError::Internal("test bar fixture is empty".into()))?;
    let session =
        store.step_paper_session_bars(&session_id, &market, &bars, &BTreeMap::new(), cutoff)?;
    Ok((session, baseline, bars))
}

#[test]
fn saved_paper_shadow_fences_are_read_only_and_replay_uses_virtual_fills()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TestRoot::new("read-only-fence")?;
    let mut store = Store::open(&root.0)?;
    let (session, baseline_ref, bars) = start_saved_session(&mut store)?;
    let cutoff = bars
        .last()
        .map(|bar| bar.candle.close_time_utc)
        .ok_or("missing cutoff")?;
    assert!(session.sequence > 0);
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let request = PaperShadowRequest {
        session_id: session.session_id.clone(),
        market,
        expected_session_sequence: session.sequence,
        expected_baseline_policy_ref: baseline_ref.clone(),
        candidate_policy_ref: baseline_ref,
        cutoff,
    };
    let before = durable_state(&store, &session.session_id, session.sequence)?;

    let mut stale_sequence = request.clone();
    stale_sequence.expected_session_sequence += 1;
    assert!(matches!(
        store.paper_shadow_context(&stale_sequence),
        Err(LabError::Conflict(_))
    ));
    let mut stale_cutoff = request.clone();
    stale_cutoff.cutoff = UtcTimestamp(cutoff.0 - Duration::hours(1));
    assert!(matches!(
        store.paper_shadow_context(&stale_cutoff),
        Err(LabError::Conflict(_))
    ));
    assert_eq!(
        before,
        durable_state(&store, &session.session_id, session.sequence)?
    );

    let context = store.paper_shadow_context(&request)?;
    let plan = backcraft_paper::paper::shadow::prepare(context)?;
    let input = store.paper_shadow_observations(plan)?;
    let report = backcraft_paper::paper::shadow::evaluate(input)?;
    assert!(report.baseline.fill_count > 0);
    assert!(report.baseline.cumulative_fees.get() > Decimal::ZERO);
    assert_eq!(
        report.baseline.cumulative_fees,
        report.candidate.cumulative_fees
    );
    assert_eq!(report.baseline.fill_count, report.candidate.fill_count);
    assert_eq!(report.real_orders_emitted, 0);
    assert!(!report.promotion_applied);
    assert_eq!(
        before,
        durable_state(&store, &session.session_id, session.sequence)?
    );
    Ok(())
}

#[test]
fn derived_shadow_source_availability_uses_latest_constituent_not_union_raw_minimum()
-> Result<(), Box<dyn std::error::Error>> {
    let connection = rusqlite::Connection::open_in_memory()?;
    connection.execute_batch(
        "CREATE TABLE raw_objects(id TEXT PRIMARY KEY, object_json TEXT NOT NULL);\
         CREATE TABLE candle_observations(id TEXT PRIMARY KEY, observation_json TEXT NOT NULL);",
    )?;
    let early = time("2026-10-01T00:01:00Z");
    let late = time("2026-10-01T00:09:00Z");
    let first_raw = raw_object("shadow-raw-first", early)?;
    let second_raw = raw_object("shadow-raw-second", late)?;
    for raw in [&first_raw, &second_raw] {
        connection.execute(
            "INSERT INTO raw_objects(id, object_json) VALUES (?1, ?2)",
            rusqlite::params![raw.id.as_str(), serde_json::to_string(raw)?],
        )?;
    }
    let first = provenance_observation(
        "shadow-constituent-first",
        vec![first_raw.id.clone()],
        Vec::new(),
    )?;
    let second = provenance_observation(
        "shadow-constituent-second",
        vec![second_raw.id.clone()],
        Vec::new(),
    )?;
    let derived = provenance_observation(
        "shadow-derived",
        vec![first_raw.id.clone(), second_raw.id.clone()],
        vec![first.id.clone(), second.id.clone()],
    )?;
    for observation in [&first, &second, &derived] {
        connection.execute(
            "INSERT INTO candle_observations(id, observation_json) VALUES (?1, ?2)",
            rusqlite::params![observation.id.as_str(), serde_json::to_string(observation)?],
        )?;
    }
    let available_at = observation_available_at(
        &connection,
        &derived,
        &mut BTreeMap::new(),
        0,
        &mut BTreeSet::new(),
    )?;
    assert_eq!(available_at, Some(late));
    Ok(())
}

fn raw_object(id: &str, persisted_at: UtcTimestamp) -> Result<RawObjectRef, LabError> {
    let digest = backcraft_contracts::ContentHash::of_bytes(id.as_bytes());
    Ok(RawObjectRef {
        id: RawObjectId::new(id)?,
        relative_path: format!("raw/test/{id}"),
        source_url: "https://api.upbit.com/test".into(),
        fetched_at: persisted_at,
        persisted_at,
        http_status: 200,
        remaining_req: None,
        raw_sha256: digest.clone(),
        compressed_sha256: digest,
        raw_bytes: 1,
        compressed_bytes: 1,
        origin: MarketDataOrigin::ExchangeObserved,
        transport: None,
    })
}

fn provenance_observation(
    id: &str,
    raw_object_ids: Vec<RawObjectId>,
    constituent_ids: Vec<ObservationId>,
) -> Result<CandleObservation, LabError> {
    let open_time = time("2026-10-01T00:00:00Z");
    let open = PriceKrw::new(Decimal::from(100))?;
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::H1,
        open_time_utc: open_time,
        close_time_utc: UtcTimestamp(open_time.0 + Duration::hours(1)),
        open,
        high: PriceKrw::new(Decimal::from(101))?,
        low: PriceKrw::new(Decimal::from(99))?,
        close: open,
        volume: AssetQuantity::new(Decimal::ONE)?,
        quote_turnover: QuoteAmount::new(Decimal::from(100))?,
        completed: true,
    };
    Ok(CandleObservation {
        id: ObservationId::new(id)?,
        content_digest: backcraft_contracts::ContentHash::of_bytes(id.as_bytes()),
        candle,
        raw_object_ids,
        constituent_ids,
    })
}
