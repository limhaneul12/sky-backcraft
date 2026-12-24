//! Shared fixtures for hermetic integration tests.
//! Strictly hermetic: no live network, no live orders, isolated SQLite storage.

use backcraft_cli::contracts::{LabError, UtcTimestamp};
use chrono::DateTime;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Isolated directory for one CLI integration test.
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
        "schema_version": "2.0",
        "dataset_ids": ["dataset-segment-test"],
        "markets": ["KRW-BTC"],
        "range": range,
        "policy_selections": [{
            "policy_id": "policy-segment-test",
            "revision_id": "rev-segment-test",
            "definition_digest": "0000000000000000000000000000000000000000000000000000000000000000"
        }],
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
        "report_clock":{"timezone":"UTC", "min_annualization_days":1, "risk_free_annual":0.0},
        "seed":7
    }))?)
}
