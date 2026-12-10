//! Shared fixtures for hermetic integration tests.
//! Strictly hermetic: no live network, no live orders, isolated SQLite storage.

use backcraft_cli::contracts::{
    AssetQuantity, CandleInterval, CandleObservation, CandleRecord, ContentHash, LabError,
    MarketId, ObservationId, PriceKrw, QuoteAmount, UtcTimestamp,
};
use chrono::DateTime;
use rust_decimal::Decimal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Isolated directory for one CLI or storage integration test.
pub struct TestEnvironment {
    pub root: PathBuf,
}

impl TestEnvironment {
    pub fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let count = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let root = std::env::temp_dir().join(format!("sky-backcraft-e2e-{prefix}-{count}-{now}"));
        std::fs::create_dir_all(&root)?;
        Ok(Self { root })
    }
}

impl Drop for TestEnvironment {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The variable `cargo xtask test` sets to the production build of the binary.
const E2E_BINARY_ENV: &str = "BACKCRAFT_E2E_BINARY";

/// The binary under test: the production build `cargo xtask test` passes in
/// `BACKCRAFT_E2E_BINARY`, else the one Cargo built for this test run (which has
/// the dev-dependency `test-support` features unified in).
pub fn backcraft_binary() -> std::ffi::OsString {
    std::env::var_os(E2E_BINARY_ENV).unwrap_or_else(|| env!("CARGO_BIN_EXE_backcraft").into())
}

/// The production build, for tests that assert a refusal. The binary Cargo
/// builds for a test run has the `test-support` features unified in, so a
/// refusal seen there may come from a test seam rather than the production
/// path; these tests refuse to run against it.
///
/// # Panics
///
/// When `BACKCRAFT_E2E_BINARY` is unset.
pub fn production_binary() -> std::ffi::OsString {
    let binary = std::env::var_os(E2E_BINARY_ENV);
    assert!(
        binary.is_some(),
        "{E2E_BINARY_ENV} is unset: this test asserts a production refusal and must run \
         against the production binary; run it through `cargo xtask test`"
    );
    binary.unwrap_or_default()
}

/// Helper to create a `UtcTimestamp` from Unix epoch seconds.
pub fn ts(secs: i64) -> Result<UtcTimestamp, LabError> {
    let dt = DateTime::from_timestamp(secs, 0)
        .ok_or_else(|| LabError::InvalidConfig("invalid timestamp".into()))?;
    Ok(UtcTimestamp(dt))
}

pub fn replay_spec(
    range: backcraft_cli::contracts::UtcRange,
) -> Result<backcraft_cli::contracts::ExperimentSpec, LabError> {
    Ok(serde_json::from_value(serde_json::json!({
        "schema_version": "1.0",
        "dataset_ids": ["dataset-segment-test"],
        "markets": ["KRW-BTC"],
        "range": range,
        "strategies": [{"kind":"BUY_AND_HOLD"}],
        "decision_interval": "m1",
        "execution_resolution": "m1",
        "latency_ms": 0,
        "initial_cash": "1000",
        "costs": {
            "buy_fee_bps":"5", "sell_fee_bps":"5", "maker_fee_bps":"5",
            "half_spread_bps":"0", "slippage_bps":"0", "impact_bps":"0",
            "assumption_label":"hermetic replay fixture"
        },
        "execution": {"kind":"NEXT_BAR_OPEN", "participation_cap":"1"},
        "market_rules": {
            "id":"segment-test-rules", "provenance":"EXPLICIT_SCENARIO",
            "valid_range":range, "observed_at":range.start(), "source_refs":["fixture"],
            "assumption_label":"hermetic replay fixture", "min_notional":"1",
            "quantity_step":"0.0001", "ticks":[{"lower_bound":"0", "tick":"1"}]
        },
        "terminal_policy":"MARK_TO_MARKET",
        "pit_policy":"STRICT_PIT", "evidence_unavailable":"CASH_WITH_MATCHED_CONTROL",
        "report_clock":{"timezone":"UTC", "min_annualization_days":1, "risk_free_annual":0.0},
        "seed":7
    }))?)
}

pub fn segmented_replay_fixture() -> Result<
    (
        backcraft_cli::contracts::ResolvedPlan,
        backcraft_cli::contracts::DatasetSnapshot,
        backcraft_cli::contracts::RunId,
    ),
    LabError,
> {
    use backcraft_cli::contracts::{
        CollectRequest, DatasetManifest, DatasetSnapshot, DatasetStatus, MarketDataOrigin,
        RequestId, RunId, UtcRange,
    };
    let start = 1_735_689_600;
    let range = UtcRange::new(ts(start)?, ts(start + 4 * 60)?)?;
    let mut spec = replay_spec(range)?;
    spec.latency_ms = 120_000;
    let market = &spec.markets[0];
    let observations = (-1..=3)
        .zip([100, 101, 102, 104, 108])
        .map(|(offset, price)| make_candle(market, start + offset * 60, price, 100))
        .collect::<Result<Vec<_>, _>>()?;
    let dataset = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: "1.0".into(),
            id: spec.dataset_ids[0].clone(),
            request: CollectRequest {
                request_id: RequestId::new("request-segment-test")?,
                markets: spec.markets.clone(),
                range,
                data_resolution: CandleInterval::M1,
                warmup_bars: 1,
                completed_only: true,
            },
            coverage: UtcRange::new(ts(start - 60)?, range.end())?,
            status: DatasetStatus::Ready,
            row_count: u64::try_from(observations.len())
                .map_err(|_| LabError::ResourceLimit("fixture row count overflow".into()))?,
            normalizer_version: "fixture-v1".into(),
            gap_policy: "FAIL_CLOSED".into(),
            semantic_digest: ContentHash::of_bytes(b"segment-test-dataset"),
            provenance_digest: ContentHash::of_bytes(b"segment-test-provenance"),
            origin: MarketDataOrigin::SyntheticTestOnly,
            raw_objects: Vec::new(),
            quality_issues: Vec::new(),
            reuse: None,
        },
        observations,
    };
    let plan = backcraft_research::planning::resolve_with_policies(
        &spec,
        std::slice::from_ref(&dataset),
        None,
        &[],
    )?;
    Ok((plan, dataset, RunId::new("run-segment-test")?))
}

// ---------------------------------------------------------------------------
// Synthetic Candle & Feed Generator
// ---------------------------------------------------------------------------

fn make_candle(
    market: &MarketId,
    timestamp_secs: i64,
    price: u64,
    volume: u64,
) -> Result<CandleObservation, LabError> {
    let price_dec = Decimal::from(price);
    let vol_dec = Decimal::from(volume);
    let dt_open = ts(timestamp_secs)?;
    let dt_close = ts(timestamp_secs + 60)?;
    let code = market.code();
    let candle = CandleRecord {
        market: code.clone(),
        interval: CandleInterval::M1,
        open_time_utc: dt_open,
        close_time_utc: dt_close,
        open: PriceKrw::new(price_dec)?,
        high: PriceKrw::new(price_dec)?,
        low: PriceKrw::new(price_dec)?,
        close: PriceKrw::new(price_dec)?,
        volume: AssetQuantity::new(vol_dec)?,
        quote_turnover: QuoteAmount::new(price_dec * vol_dec)?,
        completed: true,
    };
    let obs_id = ObservationId::new(format!("obs-{code}-{timestamp_secs}-{price}"))?;
    let digest = ContentHash::of_bytes(format!("{code}:{timestamp_secs}:{price}").as_bytes());
    Ok(CandleObservation {
        id: obs_id,
        candle,
        content_digest: digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    })
}
