//! `max_points` bounds the selection; when the response byte budget binds
//! instead, the projection says so rather than silently returning fewer marks.

use super::super::MAX_SERIALIZED_PROJECTION_BYTES;
use super::{TempRoot, fixture_store, mark_for};
use crate::storage::Store;
use backcraft_contracts::{ModelId, ObservationId, RunId};
use rusqlite::params;

const RUN: &str = "run-93ef30183010e08749cce18d1478db8659db68fb808a1f4b4a2ea8ad46833340";
const MODEL: &str = "model-2a7dce758f6b98a549a02ae7fd3a0e321f6aede74df554f34d4509213185d7d1";

/// One model whose marks are long enough that 600 of them exceed the budget.
fn wide_mark_store(root: &TempRoot, total_marks: u64) -> Store {
    let store = Store::open(&root.0).expect("open fixture store");
    store
        .connection
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .expect("disable fixture foreign keys");
    let count = i64::try_from(total_marks).expect("mark count");
    store
        .connection
        .execute(
            "INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,\
             last_committed_event_seq,semantic_digest,manifest_json) \
             VALUES (?1,'job-fixture','attempt-fixture','plan-fixture','COMPLETED',0,?2,NULL,'{}')",
            params![RUN, count],
        )
        .expect("insert fixture run");
    store
        .connection
        .execute(
            "INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json,\
             status,last_committed_event_seq,account_mark_count) \
             VALUES (?1,?2,'KRW-BTC','BUY_HOLD','{}','COMPLETED',?3,?3)",
            params![RUN, MODEL, count],
        )
        .expect("insert fixture model");
    for seq in 1..=total_marks {
        let mut record = mark_for(MODEL, seq, "299850.074962518740629685", "0.0123456789");
        record.context.run_id = RunId::new(RUN).expect("run id");
        record.source_bar_id = ObservationId::new(format!("obs-{seq:064x}")).expect("bar id");
        store
            .connection
            .execute(
                "INSERT INTO account_marks(run_id,model_id,event_seq,kind,\
                 cash_total_decimal,cash_free_decimal,cash_reserved_decimal,qty_decimal,\
                 price_basis_decimal,cumulative_fees_decimal,equity_decimal,source_bar_id,record_json) \
                 VALUES (?1,?2,?3,'EXECUTION_CLOSE','100','100','0','0','0','0',?4,?5,?6)",
                params![
                    RUN,
                    MODEL,
                    i64::try_from(seq).expect("seq"),
                    record.equity.get().to_string(),
                    record.source_bar_id.as_str(),
                    serde_json::to_string(&record).expect("serialize mark")
                ],
            )
            .expect("insert mark");
    }
    store
}

#[test]
fn byte_budget_that_overrides_max_points_is_reported() {
    let root = TempRoot::new();
    let total_marks = 600_u64;
    let store = wide_mark_store(&root, total_marks);
    let projection = store
        .equity_chart_projection(
            &RunId::new(RUN).expect("run id"),
            &ModelId::new(MODEL).expect("model id"),
            4_096,
        )
        .expect("projection within the byte budget");
    assert_eq!(projection.total_count, total_marks);
    assert!(projection.sample_count < total_marks);
    assert!(projection.byte_budget_limited);
    let encoded = serde_json::to_value(&projection).expect("encode projection");
    assert_eq!(encoded["byte_budget_limited"], serde_json::json!(true));
    assert_eq!(
        projection.records.first().expect("first").context.event_seq,
        1
    );
    assert_eq!(
        projection.records.last().expect("last").context.event_seq,
        total_marks
    );
}

#[test]
fn byte_budget_keeps_as_many_marks_as_fit() {
    let root = TempRoot::new();
    let total_marks = 600_u64;
    let store = wide_mark_store(&root, total_marks);
    let projection = store
        .equity_chart_projection(
            &RunId::new(RUN).expect("run id"),
            &ModelId::new(MODEL).expect("model id"),
            4_096,
        )
        .expect("projection within the byte budget");
    assert!(projection.byte_budget_limited);
    let encoded = serde_json::to_vec(&projection).expect("encode projection");
    let widest_mark = projection
        .records
        .iter()
        .map(|mark| serde_json::to_vec(mark).expect("encode mark").len())
        .max()
        .expect("marks");
    // The unused budget cannot hold one more mark and its separating comma.
    assert!(encoded.len() <= MAX_SERIALIZED_PROJECTION_BYTES);
    assert!(
        MAX_SERIALIZED_PROJECTION_BYTES - encoded.len() <= widest_mark,
        "{} marks leave {} of {MAX_SERIALIZED_PROJECTION_BYTES} bytes unused",
        projection.sample_count,
        MAX_SERIALIZED_PROJECTION_BYTES - encoded.len()
    );
}

#[test]
fn max_points_within_the_budget_is_not_flagged() {
    let root = TempRoot::new();
    let store = fixture_store(&root);
    let projection = store
        .equity_chart_projection(
            &RunId::new("run-equity-chart").expect("run id"),
            &ModelId::new("model-selected").expect("model id"),
            4,
        )
        .expect("small projection");
    assert_eq!(projection.total_count, 6);
    assert_eq!(projection.sample_count, 4);
    assert!(!projection.byte_budget_limited);
    let encoded = serde_json::to_value(&projection).expect("encode projection");
    assert!(encoded.get("byte_budget_limited").is_none());
}
