//! Storage maintenance and deletion tools: previewed hard deletes, confirmed
//! policy deletion with durable read-back, and physical maintenance.

use super::LabMcpService;
use super::schema::tagged_schema;
use super::tool_result::{
    invalid_params, parse_arguments, result_or_error, text_result, tool_error, typed_tool_error,
};
use crate::contracts::{
    DeleteResource, HardDeleteRequest, LabError, PolicyDeleteQueryRequest, PolicyDeleteWriteRequest,
};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, JsonObject},
    tool, tool_router,
};

#[tool_router(router = storage_tool_router, vis = "pub(super)")]
impl LabMcpService {
    #[tool(
        description = "Delete only explicitly confirmed USER policies whose current policy and owned-revision scope is unreferenced; every submitted item is revalidated and durably read back. Each item echoes a resource_delete_preview taken on the desktop or via `backcraft call`",
        input_schema = tagged_schema::<PolicyDeleteWriteRequest>(),
        annotations(
            title = "Policy Delete Write",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn policy_delete_write(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "destructive operations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
        let request: PolicyDeleteWriteRequest = parse_arguments("policy_delete_write", arguments)?;
        match backcraft_runtime::control_services::DeletionService::new(self.database.clone())
            .write_policy_delete(request)
            .await
        {
            Ok(backcraft_runtime::control_services::PolicyDeleteWriteOutcome::Rejected(error)) => {
                typed_tool_error(&error)
            }
            Ok(backcraft_runtime::control_services::PolicyDeleteWriteOutcome::Readback(
                readback,
            )) => text_result(&readback),
            Err(error) => tool_error(&error),
        }
    }

    #[tool(
        description = "Read one policy-deletion request by its durable request ID without resuming work",
        input_schema = tagged_schema::<PolicyDeleteQueryRequest>(),
        annotations(
            title = "Policy Delete Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn policy_delete_query(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let request: PolicyDeleteQueryRequest = parse_arguments("policy_delete_query", arguments)?;
        let readback = self
            .database
            .call("policy_delete_readback", move |store| {
                store.policy_delete_readback(&request.request_id)
            })
            .await;
        result_or_error(readback)
    }

    #[tool(
        description = "Preview the exact irreversible hard-delete scope of one registered resource (policy, dataset, job, run, evidence snapshot, artifact, suite, schedule, backup, paper_session): blockers, cascade dependents, retained shared rows, reclaimable files, expiring confirmation token",
        input_schema = tagged_schema::<DeleteResource>(),
        annotations(
            title = "Delete Preview",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn resource_delete_preview(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let resource: DeleteResource = parse_arguments("resource_delete_preview", arguments)?;
        let result = self
            .database
            .call("resource_delete_preview", move |store| {
                store.delete_preview(&resource, crate::contracts::UtcTimestamp::now())
            })
            .await;
        result_or_error(result)
    }

    #[tool(
        description = "Execute the previewed hard delete before its token expires: business rows and exclusive files are really removed, live references refuse without cascade, queued/running jobs always refuse, and every caller of this instance shares the same contract",
        input_schema = tagged_schema::<HardDeleteRequest>(),
        annotations(
            title = "Hard Delete",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn resource_hard_delete(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let request: HardDeleteRequest = parse_arguments("resource_hard_delete", arguments)?;
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "destructive operations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
        let result =
            backcraft_runtime::control_services::DeletionService::new(self.database.clone())
                .hard_delete(request)
                .await;
        result_or_error(result)
    }

    #[tool(
        description = "Inspect storage capacity, health and growth, list backup receipts, or preview retention candidates. For growth, supply a previous sample from the same storage root to compare observations. Create backup, checkpoint, compact and hard_delete_batch change local storage. Hard deletion requires exact prior previews. Filesystem paths are not accepted.",
        input_schema = tagged_schema::<crate::contracts::StorageMaintenanceAction>(),
        annotations(title = "Storage Maintenance", read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    pub(super) async fn storage_maintenance(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let action: crate::contracts::StorageMaintenanceAction =
            parse_arguments("storage_maintenance", arguments)?;
        if self.exposure.public_no_auth()
            && !matches!(
                &action,
                crate::contracts::StorageMaintenanceAction::Usage
                    | crate::contracts::StorageMaintenanceAction::HealthDiagnostics
                    | crate::contracts::StorageMaintenanceAction::Growth { .. }
                    | crate::contracts::StorageMaintenanceAction::ListBackups
                    | crate::contracts::StorageMaintenanceAction::RetentionCandidates { .. }
            )
        {
            return tool_error(&LabError::Conflict(
                "destructive or physical maintenance operations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
        if let crate::contracts::StorageMaintenanceAction::RetentionCandidates { limit, .. } =
            &action
        {
            crate::contracts::validate_research_page(*limit).map_err(|e| invalid_params(&e))?;
        }
        result_or_error(self.jobs.storage_maintenance(action).await)
    }
}
