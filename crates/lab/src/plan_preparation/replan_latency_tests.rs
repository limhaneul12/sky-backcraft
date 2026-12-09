//! Re-planning a stored spec with a rounded-up latency keeps the stored plan
//! bytes, so it never conflicts, and the plan response still carries the note.

use crate::contracts::{PlanRequest, RequestId};
use backcraft_storage::storage::Store;
use backcraft_storage::storage::owner::DatabaseOwner;
use backcraft_storage::storage::test_support::{
    materialize_storage_fixture_inputs, seed_fixture_dataset,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-{label}-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("create test root");
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn replanning_a_stored_rounded_latency_spec_succeeds_and_returns_the_note() {
    let root = TempRoot::new("replan-latency");
    let mut bundle = backcraft_reporting::reporting::test_support::multi_market_fixture();
    bundle.plan.spec.latency_ms = 60_000;
    let request = PlanRequest {
        request_id: RequestId::new("replan-latency-plan").expect("plan request id"),
        spec: bundle.plan.spec.clone(),
    };
    let stored = {
        let mut store = Store::open(&root.0).expect("open store");
        materialize_storage_fixture_inputs(&store, &mut bundle);
        for dataset in &bundle.datasets {
            seed_fixture_dataset(&mut store, dataset);
        }
        let request = PlanRequest {
            spec: bundle.plan.spec.clone(),
            ..request.clone()
        };
        let mut stored = backcraft_research::planning::resolve_with_policies(
            &request.spec,
            &bundle.datasets,
            None,
            &bundle.plan.policy_revisions,
        )
        .expect("resolve stored plan");
        // The row as written before any latency note existed.
        stored
            .warnings
            .retain(|warning| !warning.contains("latency_ms"));
        store.save_plan(&request, &stored).expect("store plan row");
        (request, stored)
    };
    let (request, stored) = stored;

    let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
    let handle = owner.handle();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime");
    let replanned = runtime
        .block_on(crate::plan_preparation::prepare(&handle, request))
        .expect("re-planning the stored spec succeeds");
    assert_eq!(replanned.id, stored.id);
    assert_eq!(
        replanned
            .warnings
            .iter()
            .filter(|warning| warning.starts_with("LATENCY_ROUNDED_UP: requested latency_ms 60000"))
            .count(),
        1
    );
    let plan_id = stored.id.clone();
    let reloaded = handle
        .call_blocking("load_replanned", move |store| store.load_plan(&plan_id))
        .expect("load plan")
        .expect("stored plan");
    assert_eq!(reloaded.resolved.warnings, stored.warnings);
    drop(runtime);
    owner.shutdown().expect("shutdown owner");
}
