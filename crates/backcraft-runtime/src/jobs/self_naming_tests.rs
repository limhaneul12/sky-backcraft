//! Pins for the names the runtime gives itself on the wire and in its logs.
//! They must not change when the runtime changes crates.

use crate::contracts::{CandleInterval, JobPayload, JobSubmission, LabError, MarketId, RequestId};
use crate::log_target;
use crate::realtime::{HEARTBEAT_PAYLOAD, PUBLIC_TICKET_PREFIX};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing_subscriber::layer::SubscriberExt as _;

#[test]
fn runtime_log_targets_are_pinned() {
    assert_eq!(
        [
            log_target::JOBS,
            log_target::AUTOMATION_SERVICE,
            log_target::COORDINATOR,
            log_target::SCHEDULE_RECOVERY,
            log_target::REALTIME_RUNTIME,
            log_target::RESEARCH_CONTROL,
            log_target::REALTIME,
            log_target::REALTIME_SOCKET,
            log_target::INGEST_COLLECTION,
        ],
        [
            "backcraft::jobs",
            "backcraft::jobs::automation_service",
            "backcraft::jobs::coordinator",
            "backcraft::jobs::coordinator::schedule_recovery",
            "backcraft::jobs::realtime_runtime",
            "backcraft::jobs::research_control",
            "backcraft::realtime",
            "backcraft::realtime::runtime",
            "backcraft::ingest::collection",
        ]
    );
}

#[test]
fn public_socket_wire_names_are_pinned() {
    assert_eq!(PUBLIC_TICKET_PREFIX, "spot-lab-public-");
    assert_eq!(HEARTBEAT_PAYLOAD, b"spot-lab-heartbeat");
}

fn runtime_sources(path: &Path, files: &mut Vec<PathBuf>) {
    if path.is_dir() {
        let mut entries = std::fs::read_dir(path)
            .expect("read runtime source directory")
            .map(|entry| entry.expect("runtime source entry").path())
            .collect::<Vec<_>>();
        entries.sort();
        for entry in entries {
            runtime_sources(&entry, files);
        }
    } else if path.extension().is_some_and(|extension| extension == "rs") {
        files.push(path.to_owned());
    }
}

/// An event without an explicit target would take the module path of the
/// crate it is compiled in.
#[test]
fn every_runtime_event_names_its_target() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    for module in [
        "jobs",
        "jobs.rs",
        "control_services",
        "control_services.rs",
        "realtime",
        "realtime.rs",
        "plan_preparation",
        "plan_preparation.rs",
        "ingest",
        "ingest.rs",
    ] {
        runtime_sources(&source.join(module), &mut files);
    }
    assert!(files.len() > 20, "runtime sources were not found");
    let macros = ["trace", "debug", "info", "warn", "error", "event", "span"];
    let mut missing = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).expect("read runtime source");
        let lines = text.lines().collect::<Vec<_>>();
        for (index, line) in lines.iter().enumerate() {
            let Some(start) = line.find("tracing::") else {
                continue;
            };
            let call = &line[start + "tracing::".len()..];
            let Some(bang) = call.find("!(") else {
                continue;
            };
            let name = &call[..bang];
            if !macros
                .iter()
                .any(|kind| name == *kind || name == format!("{kind}_span"))
            {
                continue;
            }
            let rest = &call[bang + 2..];
            let next = lines.get(index + 1).copied().unwrap_or_default();
            let named = if rest.trim().is_empty() {
                next.trim_start().starts_with("target: crate::log_target::")
            } else {
                rest.trim_start().starts_with("target: crate::log_target::")
            };
            if !named {
                missing.push(format!("{}:{}", file.display(), index + 1));
            }
        }
    }
    assert!(missing.is_empty(), "events without a target: {missing:?}");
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

/// Tracing caches per-callsite interest across the whole test process, so a
/// thread-scoped capture misses events whose callsites other tests hit
/// first. The capture runs alone in a child test process.
#[test]
fn a_job_event_is_logged_under_its_pinned_target() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "--test-threads=1",
            "jobs::self_naming_tests::capture_a_job_event_target",
        ])
        .output()?;
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    Ok(())
}

#[test]
#[ignore = "runs in its own process from a_job_event_is_logged_under_its_pinned_target"]
fn capture_a_job_event_target() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "backcraft-runtime-self-naming-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let targets = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(TargetCapture(Arc::clone(&targets)));
    let _default = tracing::subscriber::set_default(subscriber);
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let jobs = super::JobRuntime::start(
            owner.handle(),
            backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:9")?,
            root.clone(),
            None,
        )
        .await?;
        let request_id = RequestId::new("self-naming-job")?;
        let at = |text| crate::contracts::UtcTimestamp::parse_rfc3339(text);
        jobs.service()
            .submit(JobSubmission {
                request_id: request_id.clone(),
                payload: JobPayload::Collect {
                    request: crate::contracts::CollectRequest {
                        request_id,
                        markets: vec![MarketId::parse_upbit("KRW-BTC")?],
                        range: crate::contracts::UtcRange::new(
                            at("2024-01-01T00:00:00Z")?,
                            at("2024-01-01T01:00:00Z")?,
                        )?,
                        data_resolution: CandleInterval::H1,
                        warmup_bars: 0,
                        completed_only: true,
                    },
                },
            })
            .await?;
        jobs.shutdown().await?;
        Ok::<(), LabError>(())
    });
    drop(runtime);
    owner.shutdown()?;
    let _ = std::fs::remove_dir_all(&root);
    result?;
    let targets = targets.lock().map_err(|_| "capture lock")?;
    assert!(
        targets.iter().any(|target| target == log_target::JOBS),
        "{targets:?}"
    );
    assert!(
        targets
            .iter()
            .filter(|target| target.starts_with("backcraft::"))
            .all(|target| target.starts_with("backcraft::storage")
                || [
                    log_target::JOBS,
                    log_target::AUTOMATION_SERVICE,
                    log_target::COORDINATOR,
                    log_target::SCHEDULE_RECOVERY,
                    log_target::REALTIME_RUNTIME,
                    log_target::RESEARCH_CONTROL,
                    log_target::REALTIME,
                    log_target::REALTIME_SOCKET,
                    log_target::INGEST_COLLECTION,
                ]
                .contains(&target.as_str())),
        "{targets:?}"
    );
    Ok(())
}

#[test]
fn a_second_different_build_identity_is_refused() {
    const OTHER: backcraft_reporting::reporting::BuildIdentity =
        backcraft_reporting::reporting::BuildIdentity {
            git_revision: "other",
            source_sha256: "3333333333333333333333333333333333333333333333333333333333333333",
            lockfile_sha256: "4444444444444444444444444444444444444444444444444444444444444444",
            toolchain: "other-toolchain",
        };
    // Tests share one process: install the identity tests already fall back
    // to, then try a different one.
    let current = *super::build_identity::build_identity().expect("test identity");
    let leaked: &'static backcraft_reporting::reporting::BuildIdentity =
        Box::leak(Box::new(current));
    assert!(super::install_build_identity(leaked).is_ok());
    assert!(super::install_build_identity(leaked).is_ok());
    assert!(matches!(
        super::install_build_identity(&OTHER),
        Err(LabError::Conflict(_))
    ));
}
