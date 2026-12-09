//! Seal and compact a run ledger without holding the storage owner for the
//! CPU- and file-heavy work.
//!
//! Phases, each owner step a separate bounded command:
//! 1. owner: classify the run and capture its `SealSnapshot`;
//! 2. owner: load the detail rows section by section (event-keyed sections
//!    in keyset pages), unparsed;
//! 3. blocking worker: parse, sort, gzip, hash, publish and read back every
//!    chunk file;
//! 4. owner, one transaction: compare-and-swap against the snapshot, insert
//!    the chunk rows and set SEALED;
//! 5. owner: list the catalogued chunks of the SEALED run;
//! 6. blocking worker: verify every listed chunk file;
//! 7. owner, one transaction: compare-and-swap state and chunk list,
//!    materialize episode exit details, delete detail rows, set COMPACTED.
//!
//! Readers only use chunk files once a run is COMPACTED, and both state
//! changes are single transactions, so a reader sees the full detail rows or
//! the full sealed chunks, never a mix. Stopping between phases leaves the
//! run DETAIL or SEALED with its rows intact; running this again resumes.
//! Chunk files a refused, failed or stopped attempt published are removed
//! again when no catalog row references them. If that removal cannot run
//! (owner already closed, crash) they stay unreferenced; their bytes embed
//! the run id, so only a re-seal of the same run reuses them.
//!
//! `LedgerResealer` finishes published runs that such an attempt left DETAIL
//! or SEALED: the job runner runs one bounded pass at start-up and one each
//! time it goes idle after a job.

use super::{
    CompactStart, PreparedLedger, RawLedgerRow, RunLedgerSealStats, SEAL_SECTIONS, SealStart,
    SectionPage, build_sealed_chunks, read_section_rows, section_pages_by_seq,
    sweep_stale_chunk_temps, verify_chunk_refs,
};
use crate::contracts::{LabError, LedgerSection, RunId};
use crate::storage::Store;
use crate::storage::owner::{DatabaseHandle, is_command_queue_full};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

/// Rows per owner command while loading an event-keyed section.
const SEAL_PAGE_ROWS: i64 = 4_096;
/// How long an owner step keeps retrying while the normal queue is full.
const QUEUE_FULL_RETRY_BUDGET: Duration = Duration::from_secs(30);

/// Points where the off-owner work starts; observed only by tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SealPhase {
    SealWorker,
    CompactWorker,
}

type PhaseProbe = Arc<dyn Fn(SealPhase) + Send + Sync>;

/// Seal a finalized run, then compact its detail rows, keeping the storage
/// owner free while chunk files are built and verified.
///
/// `stop` is checked between every phase and before every chunk; a stopped
/// call returns `Cancelled` and leaves the run re-sealable.
///
/// # Errors
/// `Cancelled` when stopped; `Conflict` when the run was deleted or changed
/// between load and commit; otherwise the errors of the synchronous
/// `Store::seal_and_compact_run_ledger`, or owner admission failures.
pub(crate) async fn seal_and_compact_run_ledger_off_owner(
    database: &DatabaseHandle,
    run_id: &RunId,
    stop: &CancellationToken,
) -> Result<RunLedgerSealStats, LabError> {
    seal_and_compact_with_probe(database, run_id, stop, Arc::new(|_| {})).await
}

async fn seal_and_compact_with_probe(
    database: &DatabaseHandle,
    run_id: &RunId,
    stop: &CancellationToken,
    probe: PhaseProbe,
) -> Result<RunLedgerSealStats, LabError> {
    let stats = seal_phased(database, run_id, stop, &probe).await?;
    // A published run whose models were all blocked has an empty ledger: it
    // seals to zero chunks and has no detail rows to compact. SEALED is its
    // final state, exactly as the synchronous seal leaves it.
    if stats.chunks == 0 {
        return Ok(stats);
    }
    compact_phased(database, run_id, stop, &probe).await?;
    Ok(stats)
}

async fn seal_phased(
    database: &DatabaseHandle,
    run_id: &RunId,
    stop: &CancellationToken,
    probe: &PhaseProbe,
) -> Result<RunLedgerSealStats, LabError> {
    let id = run_id.clone();
    let start = owner_step(database, stop, "ledger_seal_start", move |store| {
        store.ledger_seal_start(&id)
    })
    .await?;
    let (snapshot, chunk_root) = match start {
        SealStart::AlreadySealed(stats) => return Ok(stats),
        SealStart::Detail {
            snapshot,
            chunk_root,
        } => (snapshot, chunk_root),
    };
    let mut sections = Vec::with_capacity(SEAL_SECTIONS.len());
    for section in SEAL_SECTIONS {
        sections.push(load_section(database, stop, run_id, section).await?);
    }

    check_stop(stop)?;
    let worker_stop = stop.clone();
    let worker_probe = Arc::clone(probe);
    let worker_snapshot = snapshot.clone();
    let (built, published) = tokio::task::spawn_blocking(move || {
        worker_probe(SealPhase::SealWorker);
        let mut published = Vec::new();
        let built = build_sealed_chunks(
            &chunk_root,
            &worker_snapshot,
            sections,
            &mut || check_stop(&worker_stop),
            &mut published,
        );
        (built, published)
    })
    .await
    .map_err(|error| LabError::Internal(format!("ledger seal worker failed: {error}")))?;

    let committed = match built {
        Ok(prepared) => {
            let prepared: Arc<PreparedLedger> = Arc::new(prepared);
            let id = run_id.clone();
            match check_stop(stop) {
                Ok(()) => {
                    owner_step(database, stop, "commit_ledger_seal", move |store| {
                        store.commit_ledger_seal(&id, &snapshot, &prepared)
                    })
                    .await
                }
                Err(stopped) => Err(stopped),
            }
        }
        Err(error) => Err(error),
    };
    if committed.is_err() && !published.is_empty() {
        discard_published(database, run_id, published).await;
    }
    committed
}

/// Remove the chunk files a failed, refused or stopped seal published and no
/// catalog row references. Deliberately ignores `stop`: shutdown cancels the
/// runner before the owner closes, so this single owner command still runs.
/// If it cannot run, the files stay until a re-seal of the same run reuses them.
async fn discard_published(database: &DatabaseHandle, run_id: &RunId, published: Vec<String>) {
    let id = run_id.clone();
    let files = published.len();
    match database
        .call("discard_unreferenced_chunk_files", move |store| {
            Ok(store.discard_unreferenced_chunk_files(&id, &published))
        })
        .await
    {
        Ok(removed) => tracing::info!(
            target: crate::storage::log_target::LEDGER_SEAL_PHASED,
            event = "ledger_chunks_discarded",
            run_id = %run_id,
            published = files,
            removed,
        ),
        Err(error) => tracing::warn!(
            target: crate::storage::log_target::LEDGER_SEAL_PHASED,
            event = "ledger_chunk_discard_failed",
            run_id = %run_id,
            published = files,
            error = %error,
            outcome = "kept_for_reseal_reuse",
        ),
    }
}

async fn load_section(
    database: &DatabaseHandle,
    stop: &CancellationToken,
    run_id: &RunId,
    section: LedgerSection,
) -> Result<Vec<RawLedgerRow>, LabError> {
    if !section_pages_by_seq(section) {
        let id = run_id.clone();
        return owner_step(database, stop, "load_ledger_section", move |store| {
            read_section_rows(store, &id, section, SectionPage::Whole)
        })
        .await;
    }
    let mut rows: Vec<RawLedgerRow> = Vec::new();
    let mut after_seq = i64::MIN;
    loop {
        let id = run_id.clone();
        let page = SectionPage::After {
            after_seq,
            limit: SEAL_PAGE_ROWS,
        };
        let batch = owner_step(database, stop, "load_ledger_section_page", move |store| {
            read_section_rows(store, &id, section, page)
        })
        .await?;
        let full_page = i64::try_from(batch.len()).is_ok_and(|len| len >= SEAL_PAGE_ROWS);
        if let Some(last) = batch.last() {
            after_seq = last.event_seq();
        }
        rows.extend(batch);
        if !full_page {
            return Ok(rows);
        }
    }
}

async fn compact_phased(
    database: &DatabaseHandle,
    run_id: &RunId,
    stop: &CancellationToken,
    probe: &PhaseProbe,
) -> Result<u64, LabError> {
    let id = run_id.clone();
    let start = owner_step(database, stop, "ledger_compaction_start", move |store| {
        store.ledger_compaction_start(&id)
    })
    .await?;
    let (chunks, chunk_root) = match start {
        CompactStart::AlreadyCompacted => return Ok(0),
        CompactStart::Sealed { chunks, chunk_root } => (Arc::new(chunks), chunk_root),
    };

    check_stop(stop)?;
    let worker_stop = stop.clone();
    let worker_probe = Arc::clone(probe);
    let worker_chunks = Arc::clone(&chunks);
    tokio::task::spawn_blocking(move || {
        worker_probe(SealPhase::CompactWorker);
        verify_chunk_refs(&chunk_root, &worker_chunks, &mut || {
            check_stop(&worker_stop)
        })
    })
    .await
    .map_err(|error| LabError::Internal(format!("ledger compaction worker failed: {error}")))??;

    check_stop(stop)?;
    let id = run_id.clone();
    owner_step(database, stop, "commit_ledger_compaction", move |store| {
        store.commit_ledger_compaction(&id, &chunks)
    })
    .await
}

fn check_stop(stop: &CancellationToken) -> Result<(), LabError> {
    if stop.is_cancelled() {
        Err(LabError::Cancelled(
            "run ledger sealing stopped; the run keeps its detail rows and can be sealed again"
                .into(),
        ))
    } else {
        Ok(())
    }
}

/// Run one bounded owner command. A full normal queue rejects before
/// admission, so the step is retried with backoff until it is admitted, the
/// caller stops, or the retry budget is spent.
async fn owner_step<T, W>(
    database: &DatabaseHandle,
    stop: &CancellationToken,
    operation: &'static str,
    work: W,
) -> Result<T, LabError>
where
    T: Send + 'static,
    W: FnOnce(&mut Store) -> Result<T, LabError> + Clone + Send + 'static,
{
    let deadline = tokio::time::Instant::now() + QUEUE_FULL_RETRY_BUDGET;
    let mut backoff = Duration::from_millis(10);
    loop {
        check_stop(stop)?;
        match database.call(operation, work.clone()).await {
            Err(error)
                if is_command_queue_full(&error) && tokio::time::Instant::now() < deadline =>
            {
                tokio::select! {
                    () = stop.cancelled() => {}
                    () = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(Duration::from_millis(250));
            }
            other => return other,
        }
    }
}

/// Published runs handled per pass; later runs wait for the next pass.
const RESEAL_MAX_RUNS_PER_PASS: usize = 4;
/// No further run is started once a pass has run this long.
const RESEAL_PASS_BUDGET: Duration = Duration::from_secs(60);
/// A run whose seal failed is skipped by passes for this long.
const RESEAL_FAILURE_BACKOFF: Duration = Duration::from_mins(15);
/// Chunk temp files older than this belong to no live seal.
const STALE_CHUNK_TEMP_AGE: Duration = Duration::from_hours(1);

/// Seals and compacts published runs whose ledger an earlier attempt left
/// DETAIL or SEALED (stopped, refused, or failed seal; crash).
///
/// Owned by the job runner and run only while it is idle, so it never seals
/// beside a running job and yields as soon as a job is queued. Each pass is
/// bounded: at most `RESEAL_MAX_RUNS_PER_PASS` runs, no new run after
/// `RESEAL_PASS_BUDGET`, interrupt honoured before each run and at every
/// seal checkpoint. A run whose seal
/// fails keeps its state, is warned about once and skipped for
/// `RESEAL_FAILURE_BACKOFF`, so it neither spins nor blocks newer runs.
#[derive(Debug, Default)]
pub(crate) struct LedgerResealer {
    failed_at: HashMap<String, Instant>,
    swept_stale_temps: bool,
}

/// What one pass did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResealPassReport {
    pub attempted: usize,
    pub sealed: usize,
    pub failed: usize,
    pub skipped_in_backoff: usize,
    /// Candidates remained when the run or time bound was reached.
    pub deferred: bool,
    pub stopped: bool,
    pub yielded_to_job: bool,
}

impl LedgerResealer {
    /// Run one bounded pass. Never fails: problems are logged and the
    /// affected runs keep their readable state for a later pass.
    ///
    /// `interrupt` is the runner's stop token or a child of it that the
    /// runner also cancels when a job arrives. It is honoured before each
    /// run and at every seal checkpoint, exactly like a stop, so an
    /// interrupted run is left DETAIL or SEALED and re-sealable. Before each
    /// run the pass also yields if any job attempt is queued.
    pub(crate) async fn run_pass(
        &mut self,
        database: &DatabaseHandle,
        interrupt: &CancellationToken,
    ) -> ResealPassReport {
        self.run_pass_with_probe(database, interrupt, Arc::new(|_| {}))
            .await
    }

    async fn run_pass_with_probe(
        &mut self,
        database: &DatabaseHandle,
        stop: &CancellationToken,
        probe: PhaseProbe,
    ) -> ResealPassReport {
        let mut report = ResealPassReport::default();
        if !std::mem::replace(&mut self.swept_stale_temps, true) {
            sweep_stale_temps(database, stop).await;
        }
        let started = Instant::now();
        self.failed_at
            .retain(|_, failed| failed.elapsed() < RESEAL_FAILURE_BACKOFF);
        let limit = RESEAL_MAX_RUNS_PER_PASS + self.failed_at.len();
        let candidates = match owner_step(
            database,
            stop,
            "list_runs_awaiting_ledger_seal",
            move |store| store.runs_awaiting_ledger_seal(limit),
        )
        .await
        {
            Ok(candidates) => candidates,
            Err(LabError::Cancelled(_)) => {
                report.stopped = true;
                return report;
            }
            Err(error) => {
                tracing::warn!(
                    target: crate::storage::log_target::LEDGER_SEAL_PHASED,
                    event = "ledger_reseal_pass_failed",
                    error = %error
                );
                return report;
            }
        };
        for run_id in candidates {
            if self.failed_at.contains_key(run_id.as_str()) {
                report.skipped_in_backoff += 1;
                continue;
            }
            if stop.is_cancelled() {
                report.stopped = true;
                break;
            }
            if report.attempted >= RESEAL_MAX_RUNS_PER_PASS
                || started.elapsed() >= RESEAL_PASS_BUDGET
            {
                report.deferred = true;
                break;
            }
            if must_yield_before_run(database, stop, &mut report).await {
                break;
            }
            report.attempted += 1;
            match seal_and_compact_with_probe(database, &run_id, stop, Arc::clone(&probe)).await {
                Ok(stats) => {
                    report.sealed += 1;
                    tracing::info!(
                        target: crate::storage::log_target::LEDGER_SEAL_PHASED,
                        event = "run_ledger_resealed",
                        run_id = %run_id,
                        chunks = stats.chunks,
                        events = stats.events,
                        already_sealed = stats.already_sealed,
                    );
                }
                Err(LabError::Cancelled(_)) => {
                    report.stopped = true;
                    break;
                }
                Err(error) => {
                    report.failed += 1;
                    tracing::warn!(
                        target: crate::storage::log_target::LEDGER_SEAL_PHASED,
                        event = "run_ledger_reseal_failed",
                        run_id = %run_id,
                        error = %error,
                        outcome = "run_detail_rows_kept",
                        retry_after_secs = RESEAL_FAILURE_BACKOFF.as_secs(),
                    );
                    self.failed_at
                        .insert(run_id.as_str().to_owned(), Instant::now());
                }
            }
        }
        if report.attempted > 0 || report.deferred {
            tracing::info!(
                target: crate::storage::log_target::LEDGER_SEAL_PHASED,
                event = "ledger_reseal_pass",
                attempted = report.attempted,
                sealed = report.sealed,
                failed = report.failed,
                deferred = report.deferred,
                stopped = report.stopped,
                yielded_to_job = report.yielded_to_job,
            );
        }
        report
    }
}

/// True when the pass must not start another run: a job attempt is queued
/// (recorded as `yielded_to_job`), the pass was interrupted, or the queue
/// check itself failed (logged; the next pass retries).
async fn must_yield_before_run(
    database: &DatabaseHandle,
    stop: &CancellationToken,
    report: &mut ResealPassReport,
) -> bool {
    match owner_step(database, stop, "has_queued_job_attempt", |store| {
        store.has_queued_job_attempt()
    })
    .await
    {
        Ok(false) => false,
        Ok(true) => {
            report.yielded_to_job = true;
            true
        }
        Err(LabError::Cancelled(_)) => {
            report.stopped = true;
            true
        }
        Err(error) => {
            tracing::warn!(
                target: crate::storage::log_target::LEDGER_SEAL_PHASED,
                event = "ledger_reseal_pass_failed",
                error = %error
            );
            true
        }
    }
}

/// Remove chunk temp files a crashed seal left behind. Runs once, at the
/// runner's first pass, before this runner starts any seal.
async fn sweep_stale_temps(database: &DatabaseHandle, stop: &CancellationToken) {
    let Ok(chunk_root) = owner_step(database, stop, "ledger_chunk_root", |store| {
        Ok(store.raw.root.clone())
    })
    .await
    else {
        return;
    };
    match tokio::task::spawn_blocking(move || {
        sweep_stale_chunk_temps(&chunk_root, STALE_CHUNK_TEMP_AGE)
    })
    .await
    {
        Ok(0) => {}
        Ok(removed) => {
            tracing::info!(
                target: crate::storage::log_target::LEDGER_SEAL_PHASED,
                event = "stale_ledger_chunk_temps_removed",
                removed
            );
        }
        Err(error) => {
            tracing::warn!(
                target: crate::storage::log_target::LEDGER_SEAL_PHASED,
                event = "stale_ledger_chunk_temp_sweep_failed",
                error = %error
            );
        }
    }
}

#[cfg(test)]
mod tests;
