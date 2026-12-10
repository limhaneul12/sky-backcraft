//! Pins for the names storage gives itself: the owner thread and the log
//! targets of its events. They must not change when storage changes crates.

use super::log_target;
use super::owner::{DatabaseOwner, OWNER_THREAD_NAME};
use std::sync::{Arc, Mutex};
use tracing_subscriber::layer::SubscriberExt as _;

#[test]
fn storage_names_are_pinned() {
    assert_eq!(OWNER_THREAD_NAME, "backcraft-storage");
    assert_eq!(
        [
            log_target::STORAGE,
            log_target::OWNER,
            log_target::LEDGER_SEAL,
            log_target::LEDGER_SEAL_PHASED,
            log_target::PAPER_STORE,
        ],
        [
            "backcraft::storage",
            "backcraft::storage::owner",
            "backcraft::storage::ledger_seal",
            "backcraft::storage::ledger_seal::phased",
            "backcraft::storage::paper_store",
        ]
    );
}

#[test]
fn the_owner_thread_carries_its_pinned_name() {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-storage-self-naming-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("create root");
    let owner = DatabaseOwner::open(root.clone()).expect("open owner");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let name = runtime
        .block_on(owner.handle().call("test_owner_thread_name", |_| {
            Ok(std::thread::current().name().map(str::to_owned))
        }))
        .expect("call owner");
    assert_eq!(name.as_deref(), Some(OWNER_THREAD_NAME));
    owner.shutdown().expect("shutdown");
    let _ = std::fs::remove_dir_all(root);
}

struct TargetCapture(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for TargetCapture {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        self.0
            .lock()
            .expect("capture lock")
            .push(event.metadata().target().to_owned());
    }
}

#[test]
fn a_storage_event_is_logged_under_its_pinned_target() {
    let targets = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(TargetCapture(Arc::clone(&targets)));
    let limit = 1_000_000;
    tracing::subscriber::with_default(subscriber, || {
        super::classify_storage_pressure(limit * 95 / 100, 0, limit)
    })
    .expect("soft pressure is not refused");
    assert_eq!(
        *targets.lock().expect("capture lock"),
        vec![log_target::STORAGE.to_owned()]
    );
}
