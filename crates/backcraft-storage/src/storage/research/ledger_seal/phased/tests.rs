use super::*;
use crate::storage::Store;
use crate::storage::owner::DatabaseOwner;
use crate::storage::research::ledger_seal::RunLedgerState;
use crate::storage::research::ledger_seal::tests::{
    ScaledRunConfig, TempRoot, seed_scaled_multi_model_run,
};
use backcraft_contracts::{LedgerSection, ResultQuery};
use rusqlite::params;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

/// Fixture shape: two models with the given per-model section sizes.
#[derive(Debug, Clone, Copy)]
struct Shape<'a> {
    run: &'a str,
    signals: usize,
    roundtrips: usize,
    marks: usize,
}

impl<'a> Shape<'a> {
    /// 2 models x (20 signals + 5 round trips x 2 legs x (order event +
    /// order + fill) + 5,000 marks) = 10,100 lines: two chunks, and three
    /// 4,096-row pages of account marks.
    fn two_chunks(run: &'a str) -> Self {
        Self {
            run,
            signals: 20,
            roundtrips: 5,
            marks: 5_000,
        }
    }

    fn small(run: &'a str) -> Self {
        Self {
            run,
            signals: 20,
            roundtrips: 5,
            marks: 50,
        }
    }

    fn config(self) -> ScaledRunConfig<'a> {
        ScaledRunConfig {
            run_id: self.run,
            completed_models: 2,
            signals_per_model: self.signals,
            roundtrips_per_model: self.roundtrips,
            marks_per_model: self.marks,
            include_blocked_model: false,
        }
    }
}

fn no_probe() -> PhaseProbe {
    Arc::new(|_| {})
}

/// A probe that parks the worker at `at` until the test releases it.
fn gate(
    at: SealPhase,
) -> (
    PhaseProbe,
    UnboundedReceiver<SealPhase>,
    std::sync::mpsc::Sender<()>,
) {
    let (entered_tx, entered_rx) = unbounded_channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let probe: PhaseProbe = Arc::new(move |phase| {
        if phase == at {
            let _sent = entered_tx.send(phase);
            let _released = release_rx
                .lock()
                .expect("gate release lock")
                .recv_timeout(Duration::from_secs(20));
        }
    });
    (probe, entered_rx, release_tx)
}

async fn seeded_owner(label: &str, run: &'static str) -> (TempRoot, DatabaseOwner, RunId) {
    seeded_owner_shaped(label, Shape::two_chunks(run), None).await
}

/// Detail-row edit applied identically to every root of an identity case.
type FixtureEdit = fn(&rusqlite::Connection, &RunId);

async fn seeded_owner_shaped(
    label: &str,
    shape: Shape<'static>,
    edit: Option<FixtureEdit>,
) -> (TempRoot, DatabaseOwner, RunId) {
    let root = TempRoot::new(label);
    let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
    let run_id = owner
        .handle()
        .call("seed_phased_seal_fixture", move |store| {
            let run_id = seed_scaled_multi_model_run(store, &shape.config()).run_id;
            if let Some(edit) = edit {
                edit(&store.connection, &run_id);
            }
            Ok(run_id)
        })
        .await
        .expect("seed fixture");
    (root, owner, run_id)
}

async fn ledger_state(database: &DatabaseHandle, run_id: &RunId) -> RunLedgerState {
    let id = run_id.clone();
    database
        .call("read_ledger_state", move |store| {
            store.run_ledger_state(&id)
        })
        .await
        .expect("read ledger state")
}

async fn count(database: &DatabaseHandle, sql: &'static str, run_id: &RunId) -> i64 {
    let id = run_id.clone();
    database
        .call("count_rows", move |store| {
            store
                .connection
                .query_row(sql, [id.as_str()], |row| row.get(0))
                .map_err(crate::storage::sql_error)
        })
        .await
        .expect("count rows")
}

const CHUNK_ROWS: &str = "SELECT COUNT(*) FROM run_ledger_chunks WHERE run_id=?1";
const SIGNAL_ROWS: &str = "SELECT COUNT(*) FROM signals WHERE run_id=?1";

fn chunk_files(root: &Path) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    let ledgers = root.join("ledgers");
    let Ok(prefixes) = std::fs::read_dir(&ledgers) else {
        return files;
    };
    for prefix in prefixes {
        let prefix = prefix.expect("ledger prefix entry").path();
        for file in std::fs::read_dir(&prefix).expect("read ledger prefix") {
            let path = file.expect("ledger file entry").path();
            let relative = path
                .strip_prefix(root)
                .expect("chunk under root")
                .to_string_lossy()
                .into_owned();
            files.insert(relative);
        }
    }
    files
}

async fn referenced_chunk_files(database: &DatabaseHandle) -> BTreeSet<String> {
    database
        .call("referenced_chunk_files", |store| {
            let mut statement = store
                .connection
                .prepare("SELECT relative_path FROM run_ledger_chunks")
                .map_err(crate::storage::sql_error)?;
            let paths = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(crate::storage::sql_error)?
                .collect::<Result<BTreeSet<_>, _>>()
                .map_err(crate::storage::sql_error)?;
            Ok(paths)
        })
        .await
        .expect("referenced chunk files")
}

async fn shutdown(owner: DatabaseOwner) -> Duration {
    let started = Instant::now();
    tokio::task::spawn_blocking(move || owner.shutdown())
        .await
        .expect("join owner shutdown")
        .expect("owner shutdown");
    started.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_serves_reads_while_seal_work_runs_off_owner() {
    let (_root, owner, run_id) = seeded_owner("phased-read", "run-phased-read").await;
    let database = owner.handle();
    let (probe, mut entered, release) = gate(SealPhase::SealWorker);
    let stop = CancellationToken::new();
    let seal = tokio::spawn({
        let database = database.clone();
        let run_id = run_id.clone();
        let stop = stop.clone();
        async move { seal_and_compact_with_probe(&database, &run_id, &stop, probe).await }
    });
    tokio::time::timeout(Duration::from_secs(20), entered.recv())
        .await
        .expect("seal worker reached")
        .expect("gate open");

    let id = run_id.clone();
    let read = tokio::time::timeout(
        Duration::from_secs(2),
        database.call("read_during_seal", move |store| {
            let state = store.run_ledger_state(&id)?;
            let page = store.query_result(&ResultQuery {
                run_id: id.clone(),
                model_id: None,
                section: LedgerSection::Signals,
                range: None,
                limit: 5,
                cursor: None,
            })?;
            Ok((state, page))
        }),
    )
    .await;
    release.send(()).expect("release worker");
    let (state_during_seal, _page) = read
        .expect("owner read must not wait for the off-owner seal work")
        .expect("read during seal");
    assert_eq!(
        state_during_seal,
        RunLedgerState::Detail,
        "readers see detail rows until commit"
    );

    let stats = seal.await.expect("join seal").expect("phased seal");
    assert_eq!(stats.chunks, 2);
    assert_eq!(stats.events, 10_100);
    assert!(!stats.already_sealed);
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Compacted
    );
    drop(database);
    shutdown(owner).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seal_commit_refuses_a_changed_or_deleted_run_and_leaves_orphans_unreferenced() {
    for deleted in [false, true] {
        let label = if deleted {
            "phased-cas-deleted"
        } else {
            "phased-cas-changed"
        };
        let run = if deleted {
            "run-cas-deleted"
        } else {
            "run-cas-changed"
        };
        let (root, owner, run_id) = seeded_owner(label, run).await;
        let database = owner.handle();
        let (probe, mut entered, release) = gate(SealPhase::SealWorker);
        let stop = CancellationToken::new();
        let seal = tokio::spawn({
            let database = database.clone();
            let run_id = run_id.clone();
            let stop = stop.clone();
            async move { seal_and_compact_with_probe(&database, &run_id, &stop, probe).await }
        });
        tokio::time::timeout(Duration::from_secs(20), entered.recv())
            .await
            .expect("seal worker reached")
            .expect("gate open");
        let id = run_id.clone();
        let mutated = tokio::time::timeout(
            Duration::from_secs(5),
            database.call("mutate_run_during_seal", move |store| {
                let connection = &store.connection;
                if deleted {
                    // Stand-in for a hard delete landing between load and commit.
                    connection
                        .execute_batch("PRAGMA foreign_keys=OFF;")
                        .map_err(crate::storage::sql_error)?;
                    connection
                        .execute("DELETE FROM runs WHERE id=?1", params![id.as_str()])
                        .map_err(crate::storage::sql_error)?;
                    connection
                        .execute_batch("PRAGMA foreign_keys=ON;")
                        .map_err(crate::storage::sql_error)?;
                } else {
                    connection
                        .execute(
                            "DELETE FROM account_marks WHERE run_id=?1 AND event_seq=\
                             (SELECT MAX(event_seq) FROM account_marks WHERE run_id=?1)",
                            params![id.as_str()],
                        )
                        .map_err(crate::storage::sql_error)?;
                }
                Ok(())
            }),
        )
        .await;
        release.send(()).expect("release worker");
        mutated
            .expect("mutation not blocked by seal")
            .expect("mutate run");

        let refused = seal.await.expect("join seal");
        assert!(
            matches!(refused, Err(LabError::Conflict(_))),
            "commit must refuse a run that changed after loading: {refused:?}"
        );
        assert_eq!(
            count(&database, CHUNK_ROWS, &run_id).await,
            0,
            "no chunk rows"
        );
        if !deleted {
            assert_eq!(
                ledger_state(&database, &run_id).await,
                RunLedgerState::Detail
            );
        }
        let prefix_directories = std::fs::read_dir(root.0.join("ledgers"))
            .expect("the refused attempt published chunk files")
            .count();
        assert!(prefix_directories > 0, "chunk files were published");
        let on_disk = chunk_files(&root.0);
        assert!(
            on_disk.is_empty(),
            "the refused attempt's unreferenced chunk files are discarded: {on_disk:?}"
        );
        assert!(referenced_chunk_files(&database).await.is_empty());

        if !deleted {
            // The changed ledger is still DETAIL and seals cleanly afterwards.
            let stats = seal_and_compact_with_probe(&database, &run_id, &stop, no_probe())
                .await
                .expect("reseal changed run");
            assert_eq!(stats.events, 10_099);
            assert_eq!(
                ledger_state(&database, &run_id).await,
                RunLedgerState::Compacted
            );
        }
        drop(database);
        shutdown(owner).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_between_phases_returns_promptly_and_the_run_stays_resealable() {
    // Stop while the seal worker is off the owner: nothing is catalogued.
    let (_root, owner, run_id) = seeded_owner("phased-stop-seal", "run-stop-seal").await;
    let database = owner.handle();
    let (probe, mut entered, release) = gate(SealPhase::SealWorker);
    let stop = CancellationToken::new();
    let seal = tokio::spawn({
        let database = database.clone();
        let run_id = run_id.clone();
        let stop = stop.clone();
        async move { seal_and_compact_with_probe(&database, &run_id, &stop, probe).await }
    });
    tokio::time::timeout(Duration::from_secs(20), entered.recv())
        .await
        .expect("seal worker reached")
        .expect("gate open");
    stop.cancel();
    release.send(()).expect("release worker");
    let stopped = tokio::time::timeout(Duration::from_secs(2), seal)
        .await
        .expect("stopped seal returns promptly")
        .expect("join seal");
    assert!(
        matches!(stopped, Err(LabError::Cancelled(_))),
        "{stopped:?}"
    );
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Detail
    );
    assert_eq!(count(&database, CHUNK_ROWS, &run_id).await, 0);
    let stats =
        seal_and_compact_with_probe(&database, &run_id, &CancellationToken::new(), no_probe())
            .await
            .expect("reseal after stop");
    assert!(!stats.already_sealed);
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Compacted
    );

    // Stop after the seal commit, before compaction: SEALED with rows intact.
    let (_root2, owner2, run_id2) = seeded_owner("phased-stop-compact", "run-stop-compact").await;
    let database2 = owner2.handle();
    let stop2 = CancellationToken::new();
    let stop_in_probe = stop2.clone();
    let probe: PhaseProbe = Arc::new(move |phase| {
        if phase == SealPhase::CompactWorker {
            stop_in_probe.cancel();
        }
    });
    let stopped = seal_and_compact_with_probe(&database2, &run_id2, &stop2, probe).await;
    assert!(
        matches!(stopped, Err(LabError::Cancelled(_))),
        "{stopped:?}"
    );
    assert_eq!(
        ledger_state(&database2, &run_id2).await,
        RunLedgerState::Sealed
    );
    assert!(
        count(&database2, SIGNAL_ROWS, &run_id2).await > 0,
        "detail rows kept"
    );
    let stats =
        seal_and_compact_with_probe(&database2, &run_id2, &CancellationToken::new(), no_probe())
            .await
            .expect("compaction resumes");
    assert!(stats.already_sealed);
    assert_eq!(stats.chunks, 2);
    assert_eq!(
        ledger_state(&database2, &run_id2).await,
        RunLedgerState::Compacted
    );

    drop(database);
    drop(database2);
    shutdown(owner).await;
    shutdown(owner2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_shutdown_does_not_wait_for_off_owner_seal_and_restart_reseals() {
    let (root, owner, run_id) = seeded_owner("phased-shutdown", "run-phased-shutdown").await;
    let database = owner.handle();
    let (probe, mut entered, release) = gate(SealPhase::SealWorker);
    let stop = CancellationToken::new();
    let seal = tokio::spawn({
        let database = database.clone();
        let run_id = run_id.clone();
        let stop = stop.clone();
        async move { seal_and_compact_with_probe(&database, &run_id, &stop, probe).await }
    });
    tokio::time::timeout(Duration::from_secs(20), entered.recv())
        .await
        .expect("seal worker reached")
        .expect("gate open");
    let shutdown_task = tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        owner.shutdown().map(|()| started.elapsed())
    });
    let elapsed = tokio::time::timeout(Duration::from_secs(5), shutdown_task).await;
    release.send(()).expect("release worker");
    let elapsed = elapsed
        .expect("owner shutdown must not wait for the off-owner seal")
        .expect("join shutdown")
        .expect("owner shutdown");
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown took {elapsed:?}"
    );
    let abandoned = seal.await.expect("join seal");
    assert!(abandoned.is_err(), "commit cannot reach a closed owner");
    drop(database);

    // Restart: the run is still DETAIL and readable, and seals again.
    let reopened = DatabaseOwner::open(root.0.clone()).expect("reopen owner");
    let database = reopened.handle();
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Detail
    );
    assert_eq!(count(&database, CHUNK_ROWS, &run_id).await, 0);
    assert!(count(&database, SIGNAL_ROWS, &run_id).await > 0);
    let stats =
        seal_and_compact_with_probe(&database, &run_id, &CancellationToken::new(), no_probe())
            .await
            .expect("seal after restart");
    assert_eq!(stats.chunks, 2);
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Compacted
    );
    drop(database);
    shutdown(reopened).await;
}

/// Stop a seal of `run_id` at `phase`, leaving DETAIL (seal worker) or
/// SEALED (compaction worker).
async fn stop_seal_at(database: &DatabaseHandle, run_id: &RunId, phase: SealPhase) {
    let stop = CancellationToken::new();
    let stop_in_probe = stop.clone();
    let probe: PhaseProbe = Arc::new(move |reached| {
        if reached == phase {
            stop_in_probe.cancel();
        }
    });
    let stopped = seal_and_compact_with_probe(database, run_id, &stop, probe).await;
    assert!(
        matches!(stopped, Err(LabError::Cancelled(_))),
        "{stopped:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reseal_pass_finishes_published_runs_a_stopped_seal_left_behind() {
    for (phase, left) in [
        (SealPhase::SealWorker, RunLedgerState::Detail),
        (SealPhase::CompactWorker, RunLedgerState::Sealed),
    ] {
        let (_root, owner, run_id) =
            seeded_owner_shaped("reseal-left", Shape::small("run-reseal-left"), None).await;
        let database = owner.handle();
        stop_seal_at(&database, &run_id, phase).await;
        assert_eq!(ledger_state(&database, &run_id).await, left);

        let mut resealer = LedgerResealer::default();
        let report = resealer
            .run_pass(&database, &CancellationToken::new())
            .await;
        assert_eq!(
            report,
            ResealPassReport {
                attempted: 1,
                sealed: 1,
                ..ResealPassReport::default()
            },
            "{left:?}"
        );
        assert_eq!(
            ledger_state(&database, &run_id).await,
            RunLedgerState::Compacted
        );
        assert_eq!(count(&database, SIGNAL_ROWS, &run_id).await, 0);
        // Nothing is left for a second pass.
        let again = resealer
            .run_pass(&database, &CancellationToken::new())
            .await;
        assert_eq!(again, ResealPassReport::default());
        drop(database);
        shutdown(owner).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reseal_pass_ignores_never_published_runs_and_honours_stop() {
    // A failed or cancelled attempt's run was never published.
    let (_root, owner, run_id) = seeded_owner_shaped(
        "reseal-unpublished",
        Shape::small("run-reseal-unpublished"),
        Some(|connection, run_id| {
            connection
                .execute(
                    "UPDATE runs SET semantic_digest=NULL,state='CANCELLED' WHERE id=?1",
                    params![run_id.as_str()],
                )
                .expect("unpublish run");
        }),
    )
    .await;
    let database = owner.handle();
    let report = LedgerResealer::default()
        .run_pass(&database, &CancellationToken::new())
        .await;
    assert_eq!(report, ResealPassReport::default());
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Detail
    );
    drop(database);
    shutdown(owner).await;

    // A stopped pass seals nothing; the run stays DETAIL for the next pass.
    let (_root, owner, run_id) =
        seeded_owner_shaped("reseal-stop", Shape::small("run-reseal-stop"), None).await;
    let database = owner.handle();
    let stop = CancellationToken::new();
    stop.cancel();
    let mut resealer = LedgerResealer::default();
    let report = resealer.run_pass(&database, &stop).await;
    assert!(report.stopped, "{report:?}");
    assert_eq!(report.attempted, 0);
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Detail
    );
    let report = resealer
        .run_pass(&database, &CancellationToken::new())
        .await;
    assert_eq!(report.sealed, 1);
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Compacted
    );
    drop(database);
    shutdown(owner).await;
}

#[test]
fn stale_chunk_temp_sweep_removes_only_old_temp_files() {
    let root = TempRoot::new("chunk-temp-sweep");
    let prefix = root.0.join("ledgers").join("ab");
    std::fs::create_dir_all(&prefix).expect("create prefix");
    let old = std::time::SystemTime::now() - Duration::from_hours(3);
    let write = |name: &str, modified: Option<std::time::SystemTime>| {
        let path = prefix.join(name);
        let file = std::fs::File::create(&path).expect("create file");
        if let Some(modified) = modified {
            file.set_modified(modified).expect("age file");
        }
        path
    };
    let stale_temp = write(".tmp-chunk-1-1", Some(old));
    let live_temp = write(".tmp-chunk-1-2", None);
    let old_chunk = write("ab00.json.gz", Some(old));
    assert_eq!(sweep_stale_chunk_temps(&root.0, Duration::from_hours(1)), 1);
    assert!(!stale_temp.exists());
    assert!(
        live_temp.exists(),
        "a recent temp may belong to a live seal"
    );
    assert!(old_chunk.exists(), "chunk files are never swept");
}

#[test]
fn backup_tree_copy_skips_in_flight_temp_files() {
    let source = TempRoot::new("copy-tree-source");
    let destination = TempRoot::new("copy-tree-destination");
    let prefix = source.0.join("ab");
    std::fs::create_dir_all(&prefix).expect("create prefix");
    std::fs::write(prefix.join("ab01.json.gz"), b"chunk").expect("write chunk");
    std::fs::write(prefix.join(".tmp-chunk-9-9"), b"partial").expect("write temp");
    let target = destination.0.join("ledgers");
    crate::storage::fs_guard::copy_tree(&source.0, &target).expect("copy tree");
    assert_eq!(
        std::fs::read(target.join("ab").join("ab01.json.gz")).expect("copied chunk"),
        b"chunk"
    );
    assert!(
        !target.join("ab").join(".tmp-chunk-9-9").exists(),
        "in-flight temp files are not part of a backup"
    );
}

#[test]
fn chunk_temp_creation_recreates_a_directory_removed_under_it() {
    let root = TempRoot::new("chunk-temp-recreate");
    let prefix = root.0.join("ledgers").join("cd");
    std::fs::create_dir_all(&prefix).expect("create prefix");
    // Hard delete removed the empty prefix directory after the seal created it.
    std::fs::remove_dir(&prefix).expect("remove prefix");
    let temporary = prefix.join(".tmp-chunk-1-3");
    super::super::write_chunk_temp(&root.0, &temporary, b"bytes").expect("create temp");
    assert_eq!(std::fs::read(&temporary).expect("temp bytes"), b"bytes");
}

/// Queue (or finish) one job attempt, as a submission would.
async fn set_queued_job(database: &DatabaseHandle, queued: bool) {
    database
        .call("set_queued_job", move |store| {
            let connection = &store.connection;
            if queued {
                connection
                    .execute_batch(
                        "INSERT INTO jobs(id,request_id,normalized_input_digest,payload_kind,\
                         payload_json,current_attempt_number,current_status,created_at_ms) \
                         VALUES ('job-pending','req-job-pending','digest','BACKTEST','{}',1,\
                         'QUEUED',0);\
                         INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,\
                         state_json,progress_stage,committed_records,last_committed_event_seq,\
                         queued_at_ms) VALUES ('att-pending','job-pending',1,'digest','QUEUED',\
                         '{}','queued',0,0,0);",
                    )
                    .map_err(crate::storage::sql_error)
            } else {
                connection
                    .execute_batch(
                        "UPDATE job_attempts SET status='COMPLETED' WHERE id='att-pending';",
                    )
                    .map_err(crate::storage::sql_error)
            }
        })
        .await
        .expect("set queued job");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reseal_pass_starts_no_seal_while_a_job_is_queued() {
    let (_root, owner, run_id) =
        seeded_owner_shaped("reseal-yield", Shape::small("run-reseal-yield"), None).await;
    let database = owner.handle();
    set_queued_job(&database, true).await;
    let mut resealer = LedgerResealer::default();
    let report = resealer
        .run_pass(&database, &CancellationToken::new())
        .await;
    assert_eq!(report.attempted, 0, "{report:?}");
    assert!(report.yielded_to_job, "{report:?}");
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Detail
    );

    set_queued_job(&database, false).await;
    let report = resealer
        .run_pass(&database, &CancellationToken::new())
        .await;
    assert_eq!(report.sealed, 1, "{report:?}");
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Compacted
    );
    drop(database);
    shutdown(owner).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupting_a_pass_mid_seal_leaves_the_run_resealable() {
    let (_root, owner, run_id) = seeded_owner_shaped(
        "reseal-interrupt",
        Shape::small("run-reseal-interrupt"),
        None,
    )
    .await;
    let database = owner.handle();
    let (probe, mut entered, release) = gate(SealPhase::SealWorker);
    let interrupt = CancellationToken::new();
    let pass = tokio::spawn({
        let database = database.clone();
        let interrupt = interrupt.clone();
        async move {
            let mut resealer = LedgerResealer::default();
            let report = resealer
                .run_pass_with_probe(&database, &interrupt, probe)
                .await;
            (resealer, report)
        }
    });
    tokio::time::timeout(Duration::from_secs(20), entered.recv())
        .await
        .expect("seal worker reached")
        .expect("gate open");
    // A job arrived: the runner interrupts the pass.
    interrupt.cancel();
    release.send(()).expect("release worker");
    let (mut resealer, report) = tokio::time::timeout(Duration::from_secs(5), pass)
        .await
        .expect("interrupted pass returns promptly")
        .expect("join pass");
    assert_eq!(report.attempted, 1, "{report:?}");
    assert_eq!(report.sealed, 0, "{report:?}");
    assert_eq!(report.failed, 0, "an interruption is not a failure");
    assert!(report.stopped, "{report:?}");
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Detail
    );
    assert_eq!(count(&database, CHUNK_ROWS, &run_id).await, 0);

    let report = resealer
        .run_pass(&database, &CancellationToken::new())
        .await;
    assert_eq!(report.sealed, 1, "{report:?}");
    assert_eq!(
        ledger_state(&database, &run_id).await,
        RunLedgerState::Compacted
    );
    drop(database);
    shutdown(owner).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn empty_published_ledger_seals_like_legacy_and_is_not_retried() {
    // Every model blocked: the run is published with an empty ledger.
    let config = || ScaledRunConfig {
        run_id: "run-empty-ledger",
        completed_models: 0,
        signals_per_model: 0,
        roundtrips_per_model: 0,
        marks_per_model: 0,
        include_blocked_model: true,
    };
    let root = TempRoot::new("empty-phased");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open owner");
    let database = owner.handle();
    let run_id = database
        .call("seed_empty", move |store| {
            Ok(seed_scaled_multi_model_run(store, &config()).run_id)
        })
        .await
        .expect("seed empty run");
    let stats =
        seal_and_compact_run_ledger_off_owner(&database, &run_id, &CancellationToken::new())
            .await
            .expect("an empty ledger seals without a compaction error");
    let phased = database
        .call("read_empty_outcome", {
            let run_id = run_id.clone();
            move |store| Ok(sealed_outcome(store, &run_id, stats))
        })
        .await
        .expect("phased outcome");
    assert_eq!(phased.state, RunLedgerState::Sealed);
    assert!(phased.chunks.is_empty());
    assert_eq!(outcome_digest(&phased), PRE_PHASING_EMPTY_DIGEST);

    // Sealed with nothing to compact is final: no pass picks it up again.
    let report = LedgerResealer::default()
        .run_pass(&database, &CancellationToken::new())
        .await;
    assert_eq!(report, ResealPassReport::default());
    drop(database);
    shutdown(owner).await;
}

/// Outcome digest (stats, chunk rows, chunk file bytes, episodes, remaining
/// detail rows, ledger state) the retired pre-phasing seal produced for the
/// empty ledger; the identity cases pass theirs to `assert_seal_identity`.
/// All were captured from that implementation before it was removed: never
/// re-derive them from the code under test.
///
/// The pins cover gzip-compressed bytes (chunk files and the sha256, size and
/// hash-named path of each chunk row), so they depend on the compressor:
/// flate2 1.1.10 with `rust_backend` (`miniz_oxide` 0.9.1, per `Cargo.lock`). After
/// a compressor upgrade, re-derive them by running the pre-phasing reference
/// (`git show 02a6802:crates/backcraft-storage/src/storage/ledger_seal/legacy_seal.rs`)
/// on the same fixtures with the new compressor.
const PRE_PHASING_EMPTY_DIGEST: &str =
    "8e050de572eafba59cc16e41f21d6075bd32627f2965f721e9c80b607b57ed68";

type ChunkRow = (i64, i64, i64, i64, String, i64, i64, String, String);
type EpisodeRow = (String, String, String, String, Option<String>);

struct SealedOutcome {
    stats: RunLedgerSealStats,
    chunks: Vec<ChunkRow>,
    files: Vec<(String, Vec<u8>)>,
    episodes: Vec<EpisodeRow>,
    remaining_detail_rows: i64,
    state: RunLedgerState,
}

fn sealed_outcome(store: &Store, run_id: &RunId, stats: RunLedgerSealStats) -> SealedOutcome {
    let chunks: Vec<ChunkRow> = store
        .connection
        .prepare(
            "SELECT chunk_index,event_seq_start,event_seq_end,event_count,sha256,\
             uncompressed_bytes,compressed_bytes,format_version,relative_path \
             FROM run_ledger_chunks WHERE run_id=?1 ORDER BY chunk_index",
        )
        .expect("prepare chunk rows")
        .query_map([run_id.as_str()], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
            ))
        })
        .expect("query chunk rows")
        .collect::<Result<_, _>>()
        .expect("chunk rows");
    let files = chunks
        .iter()
        .map(|chunk| {
            let bytes = std::fs::read(store.raw.root.join(&chunk.8)).expect("read chunk file");
            (chunk.8.clone(), bytes)
        })
        .collect();
    let episodes: Vec<EpisodeRow> = store
        .connection
        .prepare(
            "SELECT model_id,episode_id,status,record_json,exit_details_json FROM episodes \
             WHERE run_id=?1 ORDER BY model_id,episode_id",
        )
        .expect("prepare episodes")
        .query_map([run_id.as_str()], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .expect("query episodes")
        .collect::<Result<_, _>>()
        .expect("episodes");
    let remaining_detail_rows = store
        .connection
        .query_row(
            "SELECT (SELECT COUNT(*) FROM signals WHERE run_id=?1)\
             +(SELECT COUNT(*) FROM orders WHERE run_id=?1)\
             +(SELECT COUNT(*) FROM order_events WHERE run_id=?1)\
             +(SELECT COUNT(*) FROM fills WHERE run_id=?1)\
             +(SELECT COUNT(*) FROM account_marks WHERE run_id=?1)\
             +(SELECT COUNT(*) FROM run_events WHERE run_id=?1)",
            [run_id.as_str()],
            |row| row.get(0),
        )
        .expect("remaining detail rows");
    SealedOutcome {
        stats,
        chunks,
        files,
        episodes,
        remaining_detail_rows,
        state: store.run_ledger_state(run_id).expect("ledger state"),
    }
}

/// SHA-256 over every compared part of a sealed outcome.
fn outcome_digest(outcome: &SealedOutcome) -> String {
    let mut bytes = format!(
        "{:?}",
        (
            &outcome.stats,
            &outcome.chunks,
            &outcome.episodes,
            outcome.remaining_detail_rows,
            &outcome.state,
        )
    )
    .into_bytes();
    for (path, file) in &outcome.files {
        bytes.extend_from_slice(path.as_bytes());
        bytes.extend_from_slice(file);
    }
    backcraft_contracts::ContentHash::of_bytes(&bytes)
        .as_str()
        .to_owned()
}

fn assert_same_outcome(label: &str, expected: &SealedOutcome, actual: &SealedOutcome) {
    assert_eq!(expected.stats, actual.stats, "{label}: stats");
    assert_eq!(expected.chunks, actual.chunks, "{label}: chunk rows");
    assert_eq!(expected.files, actual.files, "{label}: chunk file bytes");
    assert_eq!(expected.episodes, actual.episodes, "{label}: episode rows");
    assert_eq!(
        expected.remaining_detail_rows, actual.remaining_detail_rows,
        "{label}: remaining detail rows"
    );
    assert_eq!(expected.state, actual.state, "{label}: ledger state");
}

/// Seal one fixture through the synchronous path and the phased path, each in
/// its own root, and require both to match the pinned pre-phasing outcome.
async fn assert_seal_identity(
    case: &str,
    shape: Shape<'static>,
    edit: Option<FixtureEdit>,
    expected_events: u64,
    pre_phasing_digest: &str,
) {
    let sync_root = TempRoot::new(&format!("identity-sync-{case}"));
    let synchronous = {
        let mut store = Store::open(&sync_root.0).expect("open sync store");
        let run_id = seed_scaled_multi_model_run(&mut store, &shape.config()).run_id;
        if let Some(edit) = edit {
            edit(&store.connection, &run_id);
        }
        let stats = store
            .seal_and_compact_run_ledger(&run_id)
            .expect("sync seal");
        sealed_outcome(&store, &run_id, stats)
    };
    assert_eq!(synchronous.stats.events, expected_events, "{case}: events");
    assert_eq!(synchronous.state, RunLedgerState::Compacted, "{case}");
    assert_eq!(synchronous.remaining_detail_rows, 0, "{case}");
    assert_eq!(
        outcome_digest(&synchronous),
        pre_phasing_digest,
        "{case}: synchronous"
    );

    let (_phased_root, owner, run_id) =
        seeded_owner_shaped(&format!("identity-phased-{case}"), shape, edit).await;
    let database = owner.handle();
    let stats =
        seal_and_compact_with_probe(&database, &run_id, &CancellationToken::new(), no_probe())
            .await
            .expect("phased seal");
    let phased = database
        .call("read_phased_outcome", move |store| {
            Ok(sealed_outcome(store, &run_id, stats))
        })
        .await
        .expect("phased outcome");
    assert_same_outcome(&format!("{case}: phased"), &synchronous, &phased);
    drop(database);
    shutdown(owner).await;
}

/// Give every model-00 order the same event sequence, so orders tie on
/// `(event_seq, model_id)` and their relative order is the SQL row order.
fn share_order_sequence(connection: &rusqlite::Connection, run_id: &RunId) {
    let changed = connection
        .execute(
            "UPDATE orders SET event_seq=(SELECT MIN(event_seq) FROM orders \
             WHERE run_id=?1 AND model_id='model-00') \
             WHERE run_id=?1 AND model_id='model-00'",
            params![run_id.as_str()],
        )
        .expect("share order sequence");
    assert!(changed > 1, "several orders now share one sequence");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn phased_and_synchronous_seal_are_byte_identical_to_the_pre_phasing_seal() {
    // Two chunks; account marks span three pages.
    assert_seal_identity(
        "two-chunks",
        Shape::two_chunks("run-seal-identity"),
        None,
        10_100,
        "a0cc6e4ebf5349fc3c1a21487e425ea38a31dd6bb75b199c9a06d4f8ff64d617",
    )
    .await;
    // Empty account-mark section; signals (4,200) and order events and
    // fills (4,120 each) cross a page boundary.
    assert_seal_identity(
        "page-crossing",
        Shape {
            run: "run-seal-identity-pages",
            signals: 2_100,
            roundtrips: 1_030,
            marks: 0,
        },
        None,
        4_200 + 3 * 4_120,
        "5eebe92b437d331315f1b5ba454f29e30ef2d83334990f3f04fafd7e737bbf44",
    )
    .await;
    // Signals and account marks are exactly one full page each (4,096),
    // so the paged read ends on an empty page.
    assert_seal_identity(
        "exact-pages",
        Shape {
            run: "run-seal-identity-exact",
            signals: 2_048,
            roundtrips: 5,
            marks: 2_048,
        },
        None,
        2 * 4_096 + 60,
        "375bb1193a380bc92b8e9a1461d947fa1a4feb79ad02f4e740c199aac8f8e1b7",
    )
    .await;
    // Orders tie on (event_seq, model_id).
    assert_seal_identity(
        "shared-order-seq",
        Shape::small("run-seal-identity-ties"),
        Some(share_order_sequence),
        2 * (20 + 30 + 50),
        "098b2b98f62a5f48cd0d9a715a0f71cd9764b13a8c8ac1e6244b714eea0b0640",
    )
    .await;
}
