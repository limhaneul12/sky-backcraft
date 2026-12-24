//! Single-trip policy revision detail endpoint for the Desktop UI.

use crate::contracts::{LabError, PolicyId, PolicyRevisionId, RunId};
use crate::mcp::desktop_api::{DesktopApiState, error_response, json_response, lab_error_response};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response};
use serde::Deserialize;

/// Request payload for `POST /desktop/ui/policy-detail`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyDetailRequest {
    pub policy_id: PolicyId,
    #[serde(default)]
    pub run_id: Option<RunId>,
    /// Exact revision of `policy_id`; takes precedence over `run_id` and never falls back.
    #[serde(default)]
    pub revision_id: Option<PolicyRevisionId>,
}

/// `POST /desktop/ui/policy-detail`: load the requested, run-bound or head `PolicyRevision` in
/// 1 DB call.
pub(in crate::mcp::desktop_api) async fn policy_detail(
    State(state): State<DesktopApiState>,
    body: Bytes,
) -> Response {
    let request: PolicyDetailRequest = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "INVALID_REQUEST",
                &format!("invalid policy-detail payload: {error}"),
            );
        }
    };
    let policy_id = request.policy_id;
    let run_id = request.run_id;
    let revision_id = request.revision_id;
    let result = state
        .database
        .call("desktop_ui_policy_detail", move |store| {
            if let Some(revision_id) = revision_id {
                return store
                    .load_policy_revision_of(&policy_id, &revision_id)?
                    .ok_or_else(|| {
                        LabError::InvalidConfig(format!(
                            "unknown policy revision: {policy_id} {revision_id}"
                        ))
                    });
            }
            if let Some(run_id) = run_id
                && let Some(header) = store.load_run_header(&run_id)?
                && let Some(plan) = store.load_plan(&header.plan_id)?
                && let Some(matched) = plan
                    .resolved
                    .policy_revisions
                    .iter()
                    .find(|revision| revision.reference.policy_id == policy_id)
                && let Some(revision) = store.load_policy_revision(&matched.reference)?
            {
                return Ok(revision);
            }
            store
                .load_head_policy_revision(&policy_id)?
                .ok_or_else(|| LabError::InvalidConfig(format!("unknown policy ID: {policy_id}")))
        })
        .await;
    match result {
        Ok(revision) => json_response(StatusCode::OK, &revision),
        Err(error) => lab_error_response(&error),
    }
}
