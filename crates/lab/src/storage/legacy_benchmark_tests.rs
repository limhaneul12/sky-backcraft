//! Stored portfolio benchmarks are never recomputed; a summary whose
//! benchmarks predate the recorded drawdown method says so when it is read.

use super::*;

fn insert_run(store: &Store, run_id: &str, benchmarks_json: &str) {
    store
        .connection
        .execute(
            "INSERT INTO portfolio_runs(id,request_id,plan_id,input_digest,spec_json,status,\
             created_at_ms,completed_at_ms,error_json,totals_json,benchmarks_json) \
             VALUES (?1,?2,'plan-fixture','digest-fixture','{}','completed',0,0,NULL,'{}',?3)",
            rusqlite::params![run_id, format!("request-{run_id}"), benchmarks_json],
        )
        .expect("insert portfolio run row");
}

#[test]
fn summary_warns_when_stored_benchmarks_lack_the_drawdown_method() {
    let root = TempRoot::new("legacy-benchmark-warning");
    let store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .expect("disable fixture foreign keys");
    insert_run(
        &store,
        "legacy-run",
        r#"[{"kind":"CASH","market":null,"terminal_equity":"1000","total_return":"0","max_drawdown":"0"}]"#,
    );
    insert_run(
        &store,
        "current-run",
        r#"[{"kind":"CASH","market":null,"terminal_equity":"1000","total_return":"0","max_drawdown":"0","drawdown_method":"HELD_VALUE_AT_STRATEGY_MARKS"}]"#,
    );

    let legacy = store
        .portfolio_run_summary(&RunId::new("legacy-run").expect("run id"))
        .expect("read legacy summary")
        .expect("legacy summary");
    assert_eq!(legacy.warnings.len(), 1);
    assert!(legacy.warnings[0].starts_with("LEGACY_BENCHMARK_DRAWDOWN:"));
    assert!(legacy.warnings[0].contains("new request_id"));

    let current = store
        .portfolio_run_summary(&RunId::new("current-run").expect("run id"))
        .expect("read current summary")
        .expect("current summary");
    assert!(current.warnings.is_empty());
    let encoded = serde_json::to_value(&current).expect("encode summary");
    assert!(encoded.get("warnings").is_none());
}
