//! Public projection of durable job records: bounded attempts, redacted
//! failure text and, for a completed export, its artifact catalog.

use super::tool_result::{text_result, tool_error};
use crate::contracts::{AttemptState, JobAttempt, JobPayload, JobRecord, LabError};
use backcraft_storage::storage::owner::DatabaseHandle;
use rmcp::{ErrorData as McpError, model::CallToolResult};
use serde::Serialize;

pub(super) const MAX_PUBLIC_JOB_ATTEMPTS: usize = 32;

#[derive(Debug, Serialize)]
pub(super) struct PublicJobRecord {
    pub(super) job: JobRecord,
    total_attempts: u64,
    truncated_reason: Option<String>,
    artifacts: Vec<crate::contracts::ArtifactDescriptor>,
    artifact_catalog_query: Option<crate::contracts::ArtifactQuery>,
}

fn sanitize_attempt(attempt: &mut JobAttempt) {
    match &mut attempt.state {
        AttemptState::Failed { error, .. } => {
            // RESOURCE_LIMIT records carry the server-generated structured limit
            // report (limit name, unit, allowed bytes, stage, remedy) and
            // INVALID_CONFIG records echo only the caller's own rejected input
            // with fixed guidance text; masking either would hide exactly the
            // diagnosis a caller needs, so both pass through bounded.
            // ACCOUNTING_INVARIANT_FAILURE carries invariant name, event seq,
            // and diagnostic findings required for auditing.
            error.message = if matches!(
                error.code.as_str(),
                "RESOURCE_LIMIT" | "INVALID_CONFIG" | "ACCOUNTING_INVARIANT_FAILURE"
            ) {
                error.message.chars().take(512).collect()
            } else {
                public_failure_message(&error.code)
            };
        }
        AttemptState::Blocked { reason, .. } => {
            // BLOCKED_INPUT is written only at the sites listed in
            // `mcp::public_job::tests::BLOCKED_INPUT_SITES`: the job
            // runner's fixed text and, for a collection, the caller's request
            // and its dataset's public quality issues. That test fails when a
            // new writer appears, so none is published unreviewed.
            reason.message = if matches!(
                reason.code.as_str(),
                "RESOURCE_LIMIT"
                    | "INVALID_CONFIG"
                    | "ACCOUNTING_INVARIANT_FAILURE"
                    | "BLOCKED_INPUT"
            ) {
                reason.message.chars().take(512).collect()
            } else {
                public_failure_message(&reason.code)
            };
        }
        AttemptState::Cancelled { reason, .. } => *reason = "job cancelled".into(),
        AttemptState::Interrupted { reason, .. } => *reason = "job interrupted".into(),
        AttemptState::Queued { .. }
        | AttemptState::Running { .. }
        | AttemptState::Completed { .. }
        | AttemptState::Partial { .. } => {}
    }
}

fn public_failure_message(code: &str) -> String {
    match code {
        "INVALID_CONFIG" => "job input was invalid",
        "INSUFFICIENT_WARMUP" => "job input has insufficient warmup",
        "DATA_GAP" => "required market data is incomplete",
        "INPUT_HASH_MISMATCH" => "frozen input identity changed",
        "BLOCKED_EVIDENCE" | "BLOCKED_INPUT" => "required input is unavailable",
        "NETWORK_UNAVAILABLE" => "Upbit public data request failed",
        "RATE_LIMITED" => "Upbit public rate limit was reached",
        "TEMPORARILY_BLOCKED" => "Upbit temporarily blocked public requests",
        "CAPACITY_EXCEEDED" | "RESOURCE_LIMIT" => "configured resource limit was reached",
        "CONFLICT" => "durable state conflicts with this request",
        "DATA_CORRUPT" => "stored data failed integrity checks",
        "CANCELLED" => "job was cancelled",
        "UNVERIFIED_MARKET_RULES" => "market rule coverage is unverified",
        "ACCOUNTING_INVARIANT_FAILURE" => "independent accounting verification failed",
        "OUTCOME_UNKNOWN" => "durable outcome requires ID read-back",
        "CONTRACT_PARSE" => "upstream response violated the data contract",
        _ => "internal job failure",
    }
    .to_owned()
}

pub(super) fn public_job(mut job: JobRecord) -> Result<PublicJobRecord, LabError> {
    let total_attempts = u64::try_from(job.attempts.len()).map_err(|_| {
        LabError::ResourceLimit("job attempt count exceeds platform capacity".into())
    })?;
    for attempt in &mut job.attempts {
        sanitize_attempt(attempt);
    }
    let truncated_reason = if job.attempts.len() > MAX_PUBLIC_JOB_ATTEMPTS {
        let remove = job.attempts.len() - MAX_PUBLIC_JOB_ATTEMPTS;
        job.attempts.drain(..remove);
        Some(format!(
            "older attempts omitted; latest {MAX_PUBLIC_JOB_ATTEMPTS} returned"
        ))
    } else {
        None
    };
    let artifact_catalog_query = match &job.payload {
        JobPayload::Export { run_id, .. } => Some(crate::contracts::ArtifactQuery::List {
            run_id: run_id.clone(),
        }),
        _ => None,
    };
    Ok(PublicJobRecord {
        job,
        total_attempts,
        truncated_reason,
        artifacts: Vec::new(),
        artifact_catalog_query,
    })
}

pub(super) async fn public_job_result(
    result: Result<JobRecord, LabError>,
    database: &DatabaseHandle,
) -> Result<CallToolResult, McpError> {
    let mut public = match result.and_then(public_job) {
        Ok(job) => job,
        Err(error) => return tool_error(&error),
    };
    if let Some(crate::contracts::ArtifactQuery::List { run_id }) = &public.artifact_catalog_query {
        let ids = public
            .job
            .attempts
            .last()
            .and_then(|attempt| match &attempt.state {
                AttemptState::Completed {
                    output: crate::contracts::JobOutput::Artifacts { artifact_ids },
                    ..
                }
                | AttemptState::Partial {
                    output: crate::contracts::JobOutput::Artifacts { artifact_ids },
                    ..
                } => Some(artifact_ids.clone()),
                _ => None,
            });
        if let Some(ids) = ids {
            let run = run_id.clone();
            let result = database
                .call("export_artifact_metadata", move |store| {
                    let mut artifacts = store.artifact_catalog(&run)?;
                    artifacts.retain(|artifact| ids.contains(&artifact.artifact_id));
                    if artifacts.len() != ids.len() {
                        return Err(LabError::DataCorrupt(
                            "completed export artifact catalog differs from output".into(),
                        ));
                    }
                    Ok(artifacts)
                })
                .await;
            public.artifacts = match result {
                Ok(value) => value,
                Err(error) => return tool_error(&error),
            };
        }
    }
    text_result(&public)
}

#[cfg(test)]
mod tests;
