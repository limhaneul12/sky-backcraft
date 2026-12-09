//! A result summary states the latency rounding of its frozen plan, so a
//! reader who never saw the plan response still learns about it.

use super::*;

fn published_summary(label: &str, latency_ms: u64) -> RunResultSummary {
    let root = TempRoot::new(label);
    let mut store = Store::open(&root.0).expect("open store");
    let mut expected = backcraft_reporting::reporting::test_support::multi_market_fixture();
    expected.plan.spec.latency_ms = latency_ms;
    materialize_storage_fixture_inputs(&store, &mut expected);
    for model in &mut expected.models {
        model
            .account_marks
            .last_mut()
            .expect("final account mark")
            .kind = backcraft_contracts::MarkKind::Terminal;
    }
    for dataset in &expected.datasets {
        store
            .begin_collection(&dataset.manifest.request)
            .expect("register fixture collection");
        let prepared = PreparedDatasetPublication {
            digests: dataset_digests(dataset).expect("fixture dataset digests"),
        };
        let transaction = store.connection.transaction().expect("dataset transaction");
        insert_dataset_rows(&transaction, dataset, &prepared, None)
            .expect("persist fixture dataset");
        transaction.commit().expect("commit fixture dataset");
    }
    store
        .save_plan(
            &PlanRequest {
                request_id: RequestId::new(format!("{label}-plan")).expect("plan request id"),
                spec: expected.plan.spec.clone(),
            },
            &expected.plan,
        )
        .expect("persist fixture plan");
    let job = store
        .submit_job(
            &JobSubmission {
                request_id: RequestId::new(format!("{label}-job")).expect("job request id"),
                payload: JobPayload::Backtest {
                    request: RunRequest {
                        request_id: RequestId::new(format!("{label}-run")).expect("run request id"),
                        plan_id: expected.plan.id.clone(),
                        input_digest: expected.plan.input_digest.clone(),
                        split_at_utc: None,
                    },
                },
            },
            time("2024-01-02T00:00:00Z"),
        )
        .expect("submit fixture run");
    let attempt = store
        .claim_next(time("2024-01-02T00:00:01Z"))
        .expect("claim fixture run")
        .expect("running fixture attempt");
    expected.manifest.job_id = job.id;
    expected.manifest.attempt_id = attempt.id;
    store
        .begin_run(&RunHeader {
            manifest: expected.manifest.clone(),
            plan_id: expected.plan.id.clone(),
            state: JobStatus::Running,
            last_committed_event_seq: 0,
            semantic_digest: None,
        })
        .expect("begin fixture run");
    for model in &expected.models {
        store
            .append_model_facts(
                &expected.manifest.run_id,
                &model.model_id,
                &ModelFactBatch {
                    signals: model.signals.clone(),
                    order_events: model.order_events.clone(),
                    fills: model.fills.clone(),
                    account_marks: model.account_marks.clone(),
                },
            )
            .expect("append fixture facts");
        store
            .finish_model(&expected.manifest.run_id, model)
            .expect("finish fixture model");
    }
    store
        .load_run_summary(&expected.manifest.run_id)
        .expect("load summary")
        .expect("summary")
}

#[test]
fn rounded_latency_run_summary_carries_the_warning_and_zero_latency_has_none() {
    let rounded = published_summary("summary-latency-rounded", 60_000);
    // The same note the plan response carries for this spec, byte for byte.
    let mut spec = backcraft_reporting::reporting::test_support::multi_market_fixture()
        .plan
        .spec;
    spec.latency_ms = 60_000;
    let plan_note = backcraft_research::planning::latency_rounding_warning(&spec)
        .expect("a sub-bar latency is rounded");
    assert_eq!(rounded.warnings, vec![plan_note]);

    let immediate = published_summary("summary-latency-zero", 0);
    assert!(immediate.warnings.is_empty());
    let encoded = serde_json::to_value(&immediate).expect("encode summary");
    assert!(encoded.get("warnings").is_none());
}
