//! `plan`, `job`, `job-control` and `evidence-register` requests; job work runs on an
//! owned job runtime that is shut down before the command returns.

use crate::args::read_config;
use crate::print_json;
use backcraft_cli::contracts::{LabError, UtcTimestamp};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::DatabaseHandle;
use std::path::PathBuf;

pub(super) enum LocalRequest {
    Plan(Box<backcraft_cli::contracts::PlanRequest>),
    Job(backcraft_cli::contracts::JobSubmission),
    Control(backcraft_cli::contracts::JobControl),
    Evidence(backcraft_cli::contracts::EvidenceImport),
}

pub(super) fn parse_local_request(command: &str, path: &str) -> Result<LocalRequest, LabError> {
    match command {
        "plan" => read_config(path).map(Box::new).map(LocalRequest::Plan),
        "job" => read_config(path).map(LocalRequest::Job),
        "job-control" => read_config(path).map(LocalRequest::Control),
        "evidence-register" => read_config(path).map(LocalRequest::Evidence),
        _ => Err(LabError::InvalidConfig(
            "unknown local request command".into(),
        )),
    }
}

pub(super) async fn run_local_request(
    request: LocalRequest,
    database: DatabaseHandle,
    upbit: UpbitClient,
    root: PathBuf,
    revision: Option<String>,
) -> Result<(), LabError> {
    use backcraft_cli::contracts::{AttemptState, JobControl};
    match request {
        LocalRequest::Plan(request) => {
            print_json(&backcraft_runtime::plan_preparation::prepare(&database, *request).await?)
        }
        LocalRequest::Evidence(import) => {
            let snapshot = backcraft_engine::evidence::build_snapshot(import)?;
            let saved = snapshot.clone();
            database
                .call("register_evidence", move |store| {
                    store.register_evidence_snapshot(&saved)
                })
                .await?;
            print_json(&snapshot)
        }
        LocalRequest::Control(JobControl::Get { job_id }) => {
            let job = database
                .call("get_job", move |store| store.get_job(&job_id))
                .await?
                .ok_or_else(|| LabError::InvalidConfig("unknown job ID".into()))?;
            print_json(&job)
        }
        LocalRequest::Control(JobControl::Cancel { job_id }) => {
            let job = database
                .call("cancel_job", move |store| {
                    store.request_cancel(&job_id, UtcTimestamp::now())
                })
                .await?;
            print_json(&job)
        }
        request => {
            let runtime =
                backcraft_runtime::jobs::JobRuntime::start(database, upbit, root, revision).await?;
            let service = runtime.service();
            let outcome = async {
                let mut job = match request {
                    LocalRequest::Job(submission) => service.submit(submission).await?,
                    LocalRequest::Control(control) => service.control(control).await?,
                    LocalRequest::Plan(_) | LocalRequest::Evidence(_) => {
                        return Err(LabError::Internal("invalid local dispatch".into()));
                    }
                };
                // Submitted and controlled jobs always retain the process until a
                // terminal attempt; `--wait` adds nothing for these commands.
                let deadline = tokio::time::Instant::now() + crate::CLI_WAIT_DEADLINE;
                loop {
                    let attempt = job
                        .attempts
                        .last()
                        .ok_or_else(|| LabError::DataCorrupt("job has no attempt".into()))?;
                    if attempt.state.is_terminal() {
                        break;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        service
                            .control(JobControl::Cancel {
                                job_id: job.id.clone(),
                            })
                            .await?;
                        return Err(LabError::ResourceLimit(
                            "CLI wait expired; cancellation requested".into(),
                        ));
                    }
                    tokio::time::sleep(crate::CLI_WAIT_POLL).await;
                    job = service
                        .control(JobControl::Get {
                            job_id: job.id.clone(),
                        })
                        .await?;
                }
                print_json(&job)?;
                if job.attempts.last().is_some_and(|a| {
                    matches!(
                        a.state,
                        AttemptState::Failed { .. }
                            | AttemptState::Cancelled { .. }
                            | AttemptState::Interrupted { .. }
                    )
                }) {
                    return Err(LabError::BlockedEvidence(
                        "job did not complete; inspect typed output".into(),
                    ));
                }
                Ok(())
            }
            .await;
            let shutdown = runtime.shutdown().await;
            outcome.and(shutdown)
        }
    }
}
