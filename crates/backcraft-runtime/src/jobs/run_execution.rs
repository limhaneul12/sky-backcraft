//! Job runner loop, backtest/portfolio/export/verify execution, and fact-batch slicing.

use super::{Inner, JobService, collection_reason};
use crate::contracts::{
    AdmissionStatus, ArtifactId, AttemptId, AttemptState, ContentHash, DatasetSnapshot,
    DatasetStatus, ENGINE_VERSION, FailureRecord, HARD_MAX_RUN_EVENTS, INDICATOR_VERSION,
    JobAttempt, JobOutput, JobPayload, JobProgress, JobRecord, JobStatus, LabError,
    MarketDataOrigin, ModelAdmission, ModelLedger, ModelStatus, ProgressCountUnit,
    ROUNDING_VERSION, ResolvedPlan, RunBundle, RunHeader, RunId, RunManifest, RunRequest,
    SCHEMA_VERSION, UtcTimestamp, ValidationStatus,
};
use backcraft_storage::storage::{AttemptPublication, ModelFactSlices, RootReservation};
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

struct ActiveGuard<'a> {
    inner: &'a Inner,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.active.lock() {
            *guard = None;
        }
    }
}

struct PreparedOutcome {
    output: JobOutput,
    status: JobStatus,
    publication: AttemptPublication,
    reservation: Option<RootReservation>,
}

impl JobService {
    #[expect(
        clippy::too_many_lines,
        reason = "one owned claim, execute, cancellation reconciliation and terminal publication loop"
    )]
    pub(super) async fn run(self) -> Result<(), LabError> {
        let mut poll = tokio::time::interval(std::time::Duration::from_secs(1));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Published runs whose ledger a stopped or refused seal left DETAIL or
        // SEALED are finished by the re-seal pass. It runs only when a claim
        // finds no job (first at start-up, then after each job), and yields
        // to any job that arrives; see `reseal_while_idle`.
        let mut ledger_resealer = backcraft_storage::storage::LedgerResealer::default();
        let mut reseal_when_idle = true;
        loop {
            if self.inner.stop.is_cancelled() {
                break;
            }
            let attempt = match self
                .inner
                .database
                .call("claim_next", |store| store.claim_next(UtcTimestamp::now()))
                .await
            {
                Ok(attempt) => attempt,
                Err(error) if backcraft_storage::storage::owner::is_command_queue_full(&error) => {
                    tracing::warn!(target: crate::log_target::JOBS, event = "job_claim_deferred_queue_full", error = %error);
                    None
                }
                Err(error) => return Err(error),
            };
            let Some(attempt) = attempt else {
                if std::mem::take(&mut reseal_when_idle) {
                    reseal_when_idle = self.reseal_while_idle(&mut ledger_resealer).await;
                    continue;
                }
                tokio::select! { () = self.inner.stop.cancelled() => break, () = self.inner.wake.notified() => {}, _tick = poll.tick() => {} }
                continue;
            };
            reseal_when_idle = true;
            let cancellation = CancellationToken::new();
            *self
                .inner
                .active
                .lock()
                .map_err(|_| LabError::Internal("job control lock poisoned".into()))? =
                Some((attempt.job_id.clone(), cancellation.clone()));
            let active_guard = ActiveGuard { inner: &self.inner };
            // Active token is installed BEFORE re-reading persisted cancellation,
            // closing the claim/cancel race without losing a durable request.
            let job = self.get(attempt.job_id.clone()).await?;
            if self.inner.stop.is_cancelled() {
                let id = job.id.clone();
                self.inner
                    .database
                    .call("cancel_claim_during_shutdown", move |store| {
                        store.request_cancel_owned(&id, UtcTimestamp::now())
                    })
                    .await?;
                cancellation.cancel();
            } else if job.attempts.last().is_some_and(|attempt| {
                matches!(
                    attempt.state,
                    AttemptState::Running {
                        cancel_requested_at: Some(_),
                        ..
                    }
                )
            }) {
                cancellation.cancel();
            }
            let span = tracing::info_span!(target: crate::log_target::JOBS, "job_attempt", job_id = %job.id, attempt_id = %attempt.id);
            let result = self
                .execute(&job, &attempt, &cancellation)
                .instrument(span)
                .await;
            let ended_at = UtcTimestamp::now();
            let (terminal, publication, _reservation) = match result {
                Ok(prepared) => {
                    let mut terminal = terminal_state(prepared.output, prepared.status, ended_at);
                    if let (
                        AttemptState::Blocked { reason, .. },
                        AttemptPublication::Dataset(dataset),
                    ) = (&mut terminal, &prepared.publication)
                    {
                        *reason = collection_reason::collection_blocked_reason(
                            &dataset.manifest.request,
                            &dataset.manifest.quality_issues,
                        );
                    }
                    (terminal, prepared.publication, prepared.reservation)
                }
                Err(LabError::Cancelled(message)) => (
                    AttemptState::Cancelled {
                        ended_at,
                        reason: message,
                    },
                    AttemptPublication::None,
                    None,
                ),
                Err(error) => (
                    AttemptState::Failed {
                        ended_at,
                        error: failure_record(&error),
                    },
                    AttemptPublication::None,
                    None,
                ),
            };
            let sealed_run_id = match &publication {
                AttemptPublication::Run { run_id, .. } => Some(run_id.clone()),
                _ => None,
            };
            let expected_terminal = ContentHash::of_value(&terminal)?;
            let id = attempt.id.clone();
            let finished = self
                .inner
                .database
                .call("finish_attempt", move |store| {
                    store.publish_attempt(&id, terminal, publication)
                })
                .await;
            let finished_ok = match finished {
                Ok(()) => true,
                Err(error) => {
                    let refreshed = self.get(job.id.clone()).await?;
                    let published = refreshed
                        .attempts
                        .last()
                        .filter(|record| record.id == attempt.id && record.state.is_terminal())
                        .map(|record| ContentHash::of_value(&record.state))
                        .transpose()?;
                    if published.as_ref() == Some(&expected_terminal) {
                        tracing::warn!(target: crate::log_target::JOBS, event = "terminal_publication_reconciled", attempt_id = %attempt.id);
                        true
                    } else if refreshed.attempts.last().is_some_and(|a| {
                        matches!(
                            a.state,
                            AttemptState::Running {
                                cancel_requested_at: Some(_),
                                ..
                            }
                        )
                    }) {
                        let id = attempt.id.clone();
                        self.inner
                            .database
                            .call("acknowledge_cancel", move |store| {
                                store.finish_attempt(
                                    &id,
                                    AttemptState::Cancelled {
                                        ended_at: UtcTimestamp::now(),
                                        reason: "cancellation won terminal publication".into(),
                                    },
                                )
                            })
                            .await?;
                        false
                    } else {
                        let id = attempt.id.clone();
                        let failed_terminal = AttemptState::Failed {
                            ended_at: UtcTimestamp::now(),
                            error: failure_record(&error),
                        };
                        let recorded = self
                            .inner
                            .database
                            .call("finish_failed_attempt", move |store| {
                                match store.finish_attempt(&id, failed_terminal) {
                                    Err(LabError::Cancelled(_)) => store.finish_attempt(
                                        &id,
                                        AttemptState::Cancelled {
                                            ended_at: UtcTimestamp::now(),
                                            reason: "cancellation won failed terminal publication"
                                                .into(),
                                        },
                                    ),
                                    other => other,
                                }
                            })
                            .await;
                        if let Err(record_err) = recorded {
                            tracing::error!(
                                target: crate::log_target::JOBS,
                                event = "failed_attempt_publication_unrecorded",
                                attempt_id = %attempt.id,
                                error = %record_err
                            );
                            return Err(record_err);
                        }
                        false
                    }
                }
            };
            // Seal the run's detailed ledger into content-addressed chunks and
            // compact the SQLite rows. Compression, hashing, chunk files and
            // their verification run off the storage owner; only row reads and
            // the two compare-and-swap commits use it, so reads stay served.
            // A failure or shutdown here never invalidates the completed run:
            // it stays DETAIL or SEALED with its detail rows readable, and the
            // re-seal pass (`reseal_while_idle`) resumes it from that state the
            // next time the runner is idle. A failing seal is retried by that
            // pass after a back-off.
            if let Some(run_id) = sealed_run_id.filter(|_| finished_ok) {
                let sealed = backcraft_storage::storage::seal_and_compact_run_ledger_off_owner(
                    &self.inner.database,
                    &run_id,
                    &self.inner.stop,
                )
                .await;
                match sealed {
                    Ok(stats) => tracing::info!(
                        target: crate::log_target::JOBS,
                        event = "run_ledger_sealed",
                        chunks = stats.chunks,
                        events = stats.events,
                        compressed_bytes = stats.compressed_bytes,
                        uncompressed_bytes = stats.uncompressed_bytes,
                    ),
                    Err(error) => tracing::warn!(
                        target: crate::log_target::JOBS,
                        event = "run_ledger_seal_failed",
                        error = %error,
                        outcome = "run_detail_rows_kept"
                    ),
                }
            }
            let completed_attempt_id = attempt.id.clone();
            self.inner
                .database
                .call("release_terminal_job_inputs", move |store| {
                    store.release_terminal_job_input_hold(&completed_attempt_id)
                })
                .await?;
            drop(active_guard);
            tracing::info!(target: crate::log_target::JOBS, event = "job_attempt_finished", job_id = %job.id, attempt_id = %attempt.id);
        }
        Ok(())
    }

    /// Run one re-seal pass while the runner is idle, interrupting it as soon
    /// as a job is submitted (the wake signal) or the runner stops. The pass
    /// also refuses to start a run while any job attempt is queued, so a
    /// job waits at most for the seal step in progress to reach its next
    /// checkpoint. Returns whether another pass should follow at the next
    /// idle moment.
    async fn reseal_while_idle(
        &self,
        resealer: &mut backcraft_storage::storage::LedgerResealer,
    ) -> bool {
        let interrupt = self.inner.stop.child_token();
        let pass = resealer.run_pass(&self.inner.database, &interrupt);
        tokio::pin!(pass);
        let report = loop {
            tokio::select! {
                report = &mut pass => break report,
                () = self.inner.wake.notified(), if !interrupt.is_cancelled() => {
                    interrupt.cancel();
                }
            }
        };
        // The caller claims right after this returns, so a consumed wake
        // loses no job. A pass that yielded to a queued job is not re-armed:
        // that job's completion re-arms it.
        report.deferred || (report.stopped && !self.inner.stop.is_cancelled())
    }

    async fn execute(
        &self,
        job: &JobRecord,
        attempt: &JobAttempt,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        check_cancel(cancellation)?;
        match &job.payload {
            JobPayload::Collect { request } => {
                let dataset = crate::ingest::prepare_collection(
                    &self.inner.upbit,
                    &self.inner.database,
                    request.clone(),
                    cancellation,
                )
                .await?;
                let status = if dataset.manifest.status == DatasetStatus::Ready {
                    JobStatus::Completed
                } else {
                    JobStatus::Blocked
                };
                Ok(PreparedOutcome {
                    output: JobOutput::Dataset {
                        dataset_id: dataset.manifest.id.clone(),
                    },
                    status,
                    publication: AttemptPublication::Dataset(Box::new(dataset)),
                    reservation: None,
                })
            }
            JobPayload::Backtest { request } => {
                self.backtest(job, attempt, request, cancellation).await
            }
            JobPayload::PortfolioBacktest { request } => {
                self.portfolio_backtest(job, attempt, request, cancellation)
                    .await
            }
            JobPayload::Export { run_id, market } => {
                self.export(
                    run_id,
                    market.as_ref().map(|market| market.base.clone()),
                    cancellation,
                )
                .await
            }
            JobPayload::Verify {
                artifact_id,
                replay,
            } => self.verify(artifact_id, *replay, cancellation).await,
        }
    }

    async fn export(
        &self,
        run_id: &RunId,
        asset: Option<crate::contracts::Asset>,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        let id = run_id.clone();
        let bundle = self
            .inner
            .database
            .call("export_input", move |store| store.load_run_bundle(&id))
            .await?
            .ok_or_else(|| LabError::InvalidConfig("unknown run".into()))?;
        let reservation = self
            .inner
            .database
            .call("reserve_export_capacity", |store| {
                store.reserve_root_bytes(backcraft_storage::storage::MAX_EXPORT_RESERVATION_BYTES)
            })
            .await?;
        let root = self.inner.root.join("exports");
        let result = tokio::task::spawn_blocking(move || {
            backcraft_reporting::reporting::export_run(&bundle, &root, asset)
        })
        .await
        .map_err(|_| LabError::Internal("export worker panicked".into()))??;
        check_cancel(cancellation)?;
        let artifacts = result.into_catalog_artifacts()?;
        let artifact_ids = artifacts
            .iter()
            .map(|artifact| artifact.id.clone())
            .collect();
        Ok(PreparedOutcome {
            output: JobOutput::Artifacts { artifact_ids },
            status: JobStatus::Completed,
            publication: AttemptPublication::Artifacts(artifacts),
            reservation: Some(reservation),
        })
    }

    async fn verify(
        &self,
        artifact_id: &ArtifactId,
        replay: bool,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        let id = artifact_id.clone();
        let path = self
            .inner
            .database
            .call("resolve_artifact", move |store| {
                store.resolve_artifact_path(&id)
            })
            .await?;
        let directory = path
            .parent()
            .ok_or_else(|| LabError::DataCorrupt("artifact has no export parent".into()))?
            .to_path_buf();
        let replay_cancellation = cancellation.clone();
        let build_identity = self.inner.build_identity;
        let report = tokio::task::spawn_blocking(move || {
            let package = backcraft_reporting::reporting::export::read_export_package(&directory)?;
            if replay {
                backcraft_reporting::replay::replay_package_with_cancel(
                    &package,
                    build_identity,
                    &|| replay_cancellation.is_cancelled(),
                )
            } else {
                Ok(package.validation)
            }
        })
        .await
        .map_err(|_| LabError::Internal("verification worker panicked".into()))??;
        check_cancel(cancellation)?;
        if report.status != ValidationStatus::Pass {
            return Err(LabError::AccountingInvariant(report.findings.join("; ")));
        }
        Ok(PreparedOutcome {
            output: JobOutput::Validation {
                report: report.clone(),
            },
            status: JobStatus::Completed,
            publication: AttemptPublication::Validation(report),
            reservation: None,
        })
    }

    /// Execute one shared-capital portfolio run and publish it atomically.
    /// # Errors
    /// Rejects unknown plans, mismatched digests, execution or invariant failures.
    async fn portfolio_backtest(
        &self,
        _job: &JobRecord,
        attempt: &JobAttempt,
        request: &crate::contracts::PortfolioRunRequest,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        let id = request.plan_id.clone();
        let stored = self
            .inner
            .database
            .call("portfolio_plan", move |store| store.load_plan(&id))
            .await?
            .ok_or_else(|| LabError::InvalidConfig("unknown plan".into()))?;
        if stored.resolved.input_digest != request.input_digest {
            return Err(LabError::InputHashMismatch("frozen plan mismatch".into()));
        }
        if let Some(split_at) = request.split_at_utc {
            backcraft_research::portfolio::validate_split(&stored.resolved, split_at)?;
        }
        let datasets =
            crate::plan_preparation::load_inputs(&self.inner.database, &stored.resolved.spec)
                .await?;
        let run_id = RunId::from_seed(attempt.id.as_str());
        let plan = stored.resolved.clone();
        let spec = request.portfolio.clone();
        let regime = request.regime.clone();
        let split_at = request.split_at_utc;
        let worker_run = run_id.clone();
        let token = cancellation.clone();
        let (ledger, benchmarks) = tokio::task::spawn_blocking(move || {
            let cancelled = || token.is_cancelled();
            let ledger = if let Some(split_at) = split_at {
                backcraft_research::portfolio::run_portfolio_split_continuous(
                    &plan,
                    &datasets,
                    &spec,
                    regime.as_ref(),
                    &worker_run,
                    1,
                    &cancelled,
                    split_at,
                )?
            } else {
                backcraft_research::portfolio::run_portfolio(
                    &plan,
                    &datasets,
                    &spec,
                    regime.as_ref(),
                    &worker_run,
                    1,
                    &cancelled,
                )?
            };
            let benchmarks = backcraft_research::portfolio::portfolio_benchmarks(
                &plan, &datasets, &spec, &ledger,
            )?;
            Ok::<_, LabError>((
                ledger,
                serde_json::to_value(&benchmarks).map_err(|error| {
                    LabError::Internal(format!("benchmark serialization: {error}"))
                })?,
            ))
        })
        .await
        .map_err(|_| LabError::Internal("portfolio worker panicked".into()))??;
        check_cancel(cancellation)?;
        let published = ledger;
        let fill_count = published.fills.len();
        let rejection_count = published.rejections.len();
        let publish_request = crate::contracts::PortfolioRunRequest {
            request_id: request.request_id.clone(),
            plan_id: request.plan_id.clone(),
            input_digest: request.input_digest.clone(),
            portfolio: published.spec.clone(),
            regime: request.regime.clone(),
            split_at_utc: request.split_at_utc,
        };
        self.inner
            .database
            .call("publish_portfolio", move |store| {
                store.publish_portfolio_run(&publish_request, &published, &benchmarks)
            })
            .await?;
        tracing::info!(
            target: crate::log_target::JOBS,
            event = "portfolio_published",
            run_id = %run_id,
            fills = fill_count,
            rejections = rejection_count
        );
        Ok(PreparedOutcome {
            output: JobOutput::Portfolio {
                run_id: run_id.clone(),
            },
            status: JobStatus::Completed,
            publication: AttemptPublication::None,
            reservation: None,
        })
    }

    #[expect(
        clippy::too_many_lines,
        reason = "ordered model computation and bounded durable publication share one cancellation owner"
    )]
    async fn backtest(
        &self,
        job: &JobRecord,
        attempt: &JobAttempt,
        request: &RunRequest,
        cancellation: &CancellationToken,
    ) -> Result<PreparedOutcome, LabError> {
        let id = request.plan_id.clone();
        let stored = self
            .inner
            .database
            .call("run_plan", move |store| store.load_plan(&id))
            .await?
            .ok_or_else(|| LabError::InvalidConfig("unknown plan".into()))?;
        if stored.resolved.input_digest != request.input_digest {
            return Err(LabError::InputHashMismatch("frozen plan mismatch".into()));
        }
        if let Some(split_at) = request.split_at_utc {
            backcraft_engine::engine::validate_split(&stored.resolved, split_at)?;
        }
        let datasets =
            crate::plan_preparation::load_inputs(&self.inner.database, &stored.resolved.spec)
                .await?;
        let run_id = RunId::from_seed(attempt.id.as_str());
        let manifest = manifest(
            job,
            attempt,
            run_id.clone(),
            datasets[0].manifest.origin,
            self.inner.revision.clone(),
            self.inner.build_identity,
        )?;
        let header = RunHeader {
            manifest: manifest.clone(),
            plan_id: stored.resolved.id.clone(),
            state: JobStatus::Running,
            last_committed_event_seq: 0,
            semantic_digest: None,
        };
        self.inner
            .database
            .call("begin_run", move |store| store.begin_run(&header))
            .await?;
        let plan = Arc::new(stored.resolved);
        let datasets = Arc::new(datasets);
        let prewarm_plan = plan.clone();
        let prewarm_data = datasets.clone();
        let prewarm_token = cancellation.clone();
        let bar_cache = Arc::new(
            tokio::task::spawn_blocking(move || {
                backcraft_engine::policy_engine::PreparedBarCache::prewarm_for_plan(
                    &prewarm_plan,
                    &prewarm_data,
                    &|| prewarm_token.is_cancelled(),
                )
            })
            .await
            .map_err(|_| LabError::Internal("bar prewarm worker panicked".into()))?,
        );
        let mut models = Vec::with_capacity(plan.admissions.len());
        let mut next_seq = 1_u64;
        let mut total_records = 0usize;
        let mut admissions = plan.admissions.iter();
        let mut pending_compute = if let Some(first) = admissions.next() {
            check_cancel(cancellation)?;
            let compute_token = cancellation.child_token();
            let handle = spawn_backtest_model(BacktestComputeJob {
                plan: plan.clone(),
                datasets: datasets.clone(),
                bar_cache: bar_cache.clone(),
                run_id: run_id.clone(),
                admission: first.clone(),
                next_seq,
                split_at: request.split_at_utc,
                token: compute_token.clone(),
            });
            Some((compute_token, handle))
        } else {
            None
        };

        while let Some((_token, compute_handle)) = pending_compute.take() {
            let (model, batches) = compute_handle
                .await
                .map_err(|_| LabError::Internal("model worker panicked".into()))??;
            check_cancel(cancellation)?;
            total_records = total_records
                .checked_add(
                    model.signals.len()
                        + model.orders.len()
                        + model.order_events.len()
                        + model.fills.len()
                        + model.account_marks.len()
                        + model.episodes.len(),
                )
                .ok_or_else(|| LabError::ResourceLimit("run records overflow".into()))?;
            if total_records > HARD_MAX_RUN_EVENTS {
                return Err(LabError::ResourceLimit("run record budget exceeded".into()));
            }
            next_seq = model
                .last_event_seq
                .checked_add(1)
                .ok_or_else(|| LabError::ResourceLimit("run sequence overflow".into()))?;

            // Compute the next admission concurrently once its deterministic
            // seq_start is known while persisting this model's facts to SQLite.
            if let Some(next_admission) = admissions.next() {
                let compute_token = cancellation.child_token();
                let handle = spawn_backtest_model(BacktestComputeJob {
                    plan: plan.clone(),
                    datasets: datasets.clone(),
                    bar_cache: bar_cache.clone(),
                    run_id: run_id.clone(),
                    admission: next_admission.clone(),
                    next_seq,
                    split_at: request.split_at_utc,
                    token: compute_token.clone(),
                });
                pending_compute = Some((compute_token, handle));
            }

            let persist_result = self
                .persist_backtest_model(&run_id, &attempt.id, model, batches, cancellation)
                .await;
            let model = match persist_result {
                Ok(model) => model,
                Err(error) => {
                    if let Some((compute_token, handle)) = pending_compute.take() {
                        compute_token.cancel();
                        let _joined = handle.await;
                    }
                    return Err(error);
                }
            };
            models.push(model);
        }
        check_cancel(cancellation)?;
        let (digest, report, completed, blocked, count, comparisons) =
            tokio::task::spawn_blocking(move || {
                let mut bundle = RunBundle {
                    manifest,
                    plan: Arc::try_unwrap(plan).map_err(|_| {
                        LabError::Internal("plan worker reference remains after join".into())
                    })?,
                    datasets: Arc::try_unwrap(datasets).map_err(|_| {
                        LabError::Internal("dataset worker reference remains after join".into())
                    })?,
                    models,
                    semantic_digest: ContentHash::of_bytes(b"not-published"),
                };
                bundle.semantic_digest = backcraft_reporting::reporting::semantic_digest(&bundle)?;
                let report = backcraft_reporting::reporting::verify_run(&bundle);
                if report.status != ValidationStatus::Pass {
                    return Err(LabError::AccountingInvariant(report.findings.join("; ")));
                }
                let completed = bundle
                    .models
                    .iter()
                    .filter(|m| m.status == ModelStatus::Completed)
                    .count();
                let blocked = bundle.models.len() - completed;
                let count = u64::try_from(bundle.models.len())
                    .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?;
                let causal_digest = backcraft_research::research::causal_input_digest_with_cache(
                    &bundle.plan,
                    &bundle.datasets,
                    Some(bar_cache.as_ref()),
                )?;
                let comparisons =
                    backcraft_reporting::reporting::build_comparisons(&bundle, &causal_digest)?;
                Ok((
                    bundle.semantic_digest,
                    report,
                    completed,
                    blocked,
                    count,
                    comparisons,
                ))
            })
            .await
            .map_err(|_| LabError::Internal("verification worker panicked".into()))??;
        check_cancel(cancellation)?;
        let status = if completed == 0 {
            JobStatus::Blocked
        } else if blocked == 0 {
            JobStatus::Completed
        } else {
            JobStatus::Partial
        };
        let output = JobOutput::Run {
            run_id: run_id.clone(),
            completed_models: u64::try_from(completed)
                .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?,
            blocked_models: u64::try_from(blocked)
                .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?,
        };
        Ok(PreparedOutcome {
            output,
            status,
            publication: AttemptPublication::Run {
                run_id,
                semantic_digest: digest,
                expected_models: count,
                validation: report,
                comparisons,
            },
            reservation: None,
        })
    }

    async fn persist_backtest_model(
        &self,
        run_id: &RunId,
        attempt_id: &AttemptId,
        model: ModelLedger,
        windows: Vec<FactBatchWindow>,
        cancellation: &CancellationToken,
    ) -> Result<ModelLedger, LabError> {
        let model = Arc::new(model);
        let batch_count = windows.len();
        for (index, window) in windows.into_iter().enumerate() {
            check_cancel(cancellation)?;
            let run = run_id.clone();
            let model_ref = Arc::clone(&model);
            let attempt_id = attempt_id.clone();
            // Update durable progress every 8th batch and on each model's final batch.
            let should_update_progress = index + 1 == batch_count || index % 8 == 7;
            self.inner
                .database
                .call("append_facts", move |store| {
                    let slices = ModelFactSlices {
                        signals: &model_ref.signals[window.signals],
                        order_events: &model_ref.order_events[window.order_events],
                        fills: &model_ref.fills[window.fills],
                        account_marks: &model_ref.account_marks[window.account_marks],
                    };
                    let seq = store.append_model_facts_slices(&run, &model_ref.model_id, slices)?;
                    if should_update_progress {
                        store.update_progress(
                            &attempt_id,
                            &JobProgress {
                                stage: "facts_committed".into(),
                                committed_records: Some(seq),
                                count_unit: Some(ProgressCountUnit::LedgerFacts),
                                last_committed_event_seq: Some(seq),
                            },
                        )?;
                    }
                    Ok(seq)
                })
                .await?;
        }
        check_cancel(cancellation)?;
        let model = Arc::try_unwrap(model).unwrap_or_else(|arc| (*arc).clone());
        let run = run_id.clone();
        self.inner
            .database
            .call("finish_model", move |store| {
                store.finish_model(&run, &model)?;
                Ok(model)
            })
            .await
    }
}

struct BacktestComputeJob {
    plan: Arc<ResolvedPlan>,
    datasets: Arc<Vec<DatasetSnapshot>>,
    bar_cache: Arc<backcraft_engine::policy_engine::PreparedBarCache>,
    run_id: RunId,
    admission: ModelAdmission,
    next_seq: u64,
    split_at: Option<UtcTimestamp>,
    token: CancellationToken,
}

fn spawn_backtest_model(
    job: BacktestComputeJob,
) -> JoinHandle<Result<(ModelLedger, Vec<FactBatchWindow>), LabError>> {
    tokio::task::spawn_blocking(move || {
        let BacktestComputeJob {
            plan,
            datasets,
            bar_cache,
            run_id,
            admission,
            next_seq,
            split_at,
            token,
        } = job;
        let cancelled = || token.is_cancelled();
        let cache = Some(bar_cache.as_ref());
        let model = if let Some(split_at) =
            split_at.filter(|_| admission.status == AdmissionStatus::Eligible)
        {
            backcraft_engine::engine::run_model_split_with_cache(
                &plan, &datasets, &run_id, &admission, next_seq, split_at, &cancelled, cache,
            )?
            .1
        } else {
            backcraft_engine::engine::run_model_with_cache(
                &plan, &datasets, &run_id, &admission, next_seq, &cancelled, cache,
            )?
        };
        let windows = fact_batch_windows(&model)?;
        Ok((model, windows))
    })
}

fn terminal_state(output: JobOutput, status: JobStatus, ended_at: UtcTimestamp) -> AttemptState {
    match status {
        JobStatus::Completed => AttemptState::Completed { ended_at, output },
        JobStatus::Partial => AttemptState::Partial {
            ended_at,
            output,
            warnings: vec![
                "some requested models are blocked or failed; inspect per-model states".into(),
            ],
        },
        JobStatus::Blocked => AttemptState::Blocked {
            ended_at,
            output: Some(output),
            reason: FailureRecord {
                code: "BLOCKED_INPUT".into(),
                message: "no admitted completed result".into(),
            },
        },
        _ => AttemptState::Failed {
            ended_at,
            error: FailureRecord {
                code: "INTERNAL".into(),
                message: "worker returned nonterminal outcome".into(),
            },
        },
    }
}

fn manifest(
    job: &JobRecord,
    attempt: &JobAttempt,
    run_id: RunId,
    origin: MarketDataOrigin,
    revision: Option<String>,
    build: &backcraft_reporting::reporting::BuildIdentity,
) -> Result<RunManifest, LabError> {
    Ok(RunManifest { schema_version: SCHEMA_VERSION.into(), run_id, job_id: job.id.clone(), attempt_id: attempt.id.clone(),
        created_at: UtcTimestamp::now(), code_revision: revision,
        source_digest: ContentHash::try_from(build.source_sha256.to_owned())?,
        lockfile_digest: ContentHash::try_from(build.lockfile_sha256.to_owned())?, toolchain: build.toolchain.into(),
        engine_version: ENGINE_VERSION.into(), indicator_version: INDICATOR_VERSION.into(), rounding_version: ROUNDING_VERSION.into(),
        mode: "HISTORICAL_REPLAY".into(), historical_availability_model: "BAR_CLOSE_ASSUMED".into(), execution_origin: "SIMULATED_ONLY".into(),
        fill_observed: false, origin, numeric_tolerance: crate::contracts::NUMERIC_TOLERANCE.to_string(), metric_tolerance: 1e-10,
        start_policy: "START_FROM_CASH".into(), account_mode: "INDEPENDENT_ASSET_STRATEGY".into(),
        assumptions: vec!["fees, spread, slippage, impact and rules are explicit experiment inputs".into(),
            "DECISION_MARK_FIXED_BASE_QUANTITY / next-bar-open-v2-decision-mark-fixed-base-quantity; conservative rounding; no observed fills".into()] })
}

fn check_cancel(token: &CancellationToken) -> Result<(), LabError> {
    if token.is_cancelled() {
        Err(LabError::Cancelled(
            "job cancelled at a safe checkpoint".into(),
        ))
    } else {
        Ok(())
    }
}

pub(super) fn failure_record(error: &LabError) -> FailureRecord {
    let code = match error {
        LabError::InvalidConfig(_) => "INVALID_CONFIG",
        LabError::InsufficientWarmup(_) => "INSUFFICIENT_WARMUP",
        LabError::DataGap(_) => "DATA_GAP",
        LabError::InputHashMismatch(_) => "INPUT_HASH_MISMATCH",
        LabError::BlockedEvidence(_) => "BLOCKED_EVIDENCE",
        LabError::NetworkUnavailable(_) => "NETWORK_UNAVAILABLE",
        LabError::RateLimited(_) => "RATE_LIMITED",
        LabError::TemporarilyBlocked(_) => "TEMPORARILY_BLOCKED",
        LabError::CapacityExceeded(_) => "CAPACITY_EXCEEDED",
        LabError::Conflict(_) => "CONFLICT",
        LabError::DataCorrupt(_) => "DATA_CORRUPT",
        LabError::ResourceLimit(_) | LabError::RequestLimit(_) => "RESOURCE_LIMIT",
        LabError::StoragePressure(_) => "STORAGE_PRESSURE",
        LabError::Cancelled(_) => "CANCELLED",
        LabError::UnverifiedMarketRules(_) => "UNVERIFIED_MARKET_RULES",
        LabError::AccountingInvariant(_) => "ACCOUNTING_INVARIANT_FAILURE",
        LabError::OutcomeUnknown(_) => "OUTCOME_UNKNOWN",
        LabError::ContractParse(_) => "CONTRACT_PARSE",
        LabError::Internal(_) => "INTERNAL",
        LabError::Refused(refusal) => refusal.category().label(),
    };
    // Durable local diagnostic; MCP projects the category and bounded message.
    FailureRecord {
        code: code.into(),
        message: error.to_string().chars().take(1024).collect(),
    }
}

struct FactBatchWindow {
    signals: std::ops::Range<usize>,
    order_events: std::ops::Range<usize>,
    fills: std::ops::Range<usize>,
    account_marks: std::ops::Range<usize>,
}

fn ensure_strictly_ascending<T>(items: &[T], seq_of: impl Fn(&T) -> u64) -> Result<(), LabError> {
    if items
        .windows(2)
        .any(|pair| seq_of(&pair[0]) >= seq_of(&pair[1]))
    {
        return Err(LabError::AccountingInvariant(
            "model facts are not strictly ascending by event_seq".into(),
        ));
    }
    Ok(())
}

fn fact_batch_windows(model: &ModelLedger) -> Result<Vec<FactBatchWindow>, LabError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FactKind {
        Signal,
        Order,
        Fill,
        Mark,
    }
    let total_facts = model.signals.len()
        + model.order_events.len()
        + model.fills.len()
        + model.account_marks.len();
    if total_facts == 0 {
        return Ok(Vec::new());
    }
    ensure_strictly_ascending(&model.signals, |r| r.context.event_seq)?;
    ensure_strictly_ascending(&model.order_events, |r| r.context.event_seq)?;
    ensure_strictly_ascending(&model.fills, |r| r.context.event_seq)?;
    ensure_strictly_ascending(&model.account_marks, |r| r.context.event_seq)?;

    let mut windows = Vec::with_capacity(total_facts.div_ceil(256));
    let mut step_buf: Vec<(u64, FactKind, usize)> = Vec::with_capacity(256);
    let (mut s, mut o, mut f, mut m) = (0usize, 0usize, 0usize, 0usize);
    let (s_len, o_len, f_len, m_len) = (
        model.signals.len(),
        model.order_events.len(),
        model.fills.len(),
        model.account_marks.len(),
    );

    while s < s_len || o < o_len || f < f_len || m < m_len {
        let (s0, o0, f0, m0) = (s, o, f, m);
        step_buf.clear();
        while step_buf.len() < 256 {
            let mut next: Option<(u64, FactKind, usize)> = None;
            if s < s_len {
                next = Some((model.signals[s].context.event_seq, FactKind::Signal, s));
            }
            if o < o_len {
                let seq = model.order_events[o].context.event_seq;
                if next.is_none_or(|(best, _, _)| seq < best) {
                    next = Some((seq, FactKind::Order, o));
                }
            }
            if f < f_len {
                let seq = model.fills[f].context.event_seq;
                if next.is_none_or(|(best, _, _)| seq < best) {
                    next = Some((seq, FactKind::Fill, f));
                }
            }
            if m < m_len {
                let seq = model.account_marks[m].context.event_seq;
                if next.is_none_or(|(best, _, _)| seq < best) {
                    next = Some((seq, FactKind::Mark, m));
                }
            }
            let Some((seq, kind, idx)) = next else {
                break;
            };
            match kind {
                FactKind::Signal => s += 1,
                FactKind::Order => o += 1,
                FactKind::Fill => f += 1,
                FactKind::Mark => m += 1,
            }
            step_buf.push((seq, kind, idx));
        }

        let mut end = step_buf.len();
        loop {
            let boundary = step_buf[end - 1].0;
            let crossing = step_buf[..end].iter().position(|&(_, kind, idx)| {
                kind == FactKind::Fill && model.fills[idx].accounting_mark_seq > boundary
            });
            let Some(offset) = crossing else {
                break;
            };
            end = offset;
            if end == 0 {
                return Err(LabError::AccountingInvariant(
                    "fill/accounting pair exceeds bounded fact batch".into(),
                ));
            }
        }
        for &(_, kind, _) in &step_buf[end..] {
            match kind {
                FactKind::Signal => s -= 1,
                FactKind::Order => o -= 1,
                FactKind::Fill => f -= 1,
                FactKind::Mark => m -= 1,
            }
        }
        windows.push(FactBatchWindow {
            signals: s0..s,
            order_events: o0..o,
            fills: f0..f,
            account_marks: m0..m,
        });
    }
    Ok(windows)
}

pub(super) fn estimate_plan_sqlite_bytes(
    plan: &crate::contracts::ResolvedPlan,
) -> Result<u64, LabError> {
    let span = plan
        .spec
        .range
        .end()
        .0
        .signed_duration_since(plan.spec.range.start().0)
        .num_seconds();
    let span_secs = u64::try_from(span.max(0)).unwrap_or(0);
    let exec_secs = u64::try_from(
        plan.spec
            .execution_resolution
            .duration()
            .num_seconds()
            .max(1),
    )
    .unwrap_or(1);
    let dec_secs =
        u64::try_from(plan.spec.decision_interval.duration().num_seconds().max(1)).unwrap_or(1);
    let bars = span_secs
        .div_ceil(exec_secs)
        .max(span_secs.div_ceil(dec_secs));
    let eligible_policies = u64::try_from(
        plan.admissions
            .iter()
            .filter(|admission| admission.status == crate::contracts::AdmissionStatus::Eligible)
            .count(),
    )
    .unwrap_or(u64::MAX);
    bars.checked_mul(eligible_policies)
        .and_then(|units| {
            units.checked_mul(backcraft_storage::storage::BACKTEST_BYTES_PER_BAR_POLICY)
        })
        .ok_or_else(|| {
            LabError::StoragePressure(
                "DB_STORAGE_PRESSURE: estimated backtest SQLite footprint overflow".into(),
            )
        })
}
