//! Durable deletion: the one runtime entry point for every hard delete.
//!
//! Preview, journal, protection and readback rules live in storage's delete
//! store. The interface and CLI layers reach those writes only through this
//! module; reads (previews, readbacks, queries) stay direct storage calls.

use crate::contracts::{
    DeleteOutcome, HardDeleteRequest, LabError, PolicyDeleteReadback, PolicyDeleteWriteError,
    PolicyDeleteWriteRequest, UtcTimestamp,
};
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_storage::storage::{DirectResourceDeleteOutcome, PolicyDeleteAdmission, Store};

/// What a policy-deletion write returns when it does not fail.
#[derive(Debug)]
pub enum PolicyDeleteWriteOutcome {
    /// The request was refused before any item was admitted.
    Rejected(PolicyDeleteWriteError),
    /// The durable readback of the request.
    Readback(PolicyDeleteReadback),
}

/// Applies deletions through the database owner.
#[derive(Clone)]
pub struct DeletionService {
    database: DatabaseHandle,
}

impl DeletionService {
    #[must_use]
    pub fn new(database: DatabaseHandle) -> Self {
        Self { database }
    }

    /// Admit a policy-deletion request, process each admitted policy once in
    /// policy-id order and read the request back.
    ///
    /// An admitted item is never retried: when one fails, the request is read
    /// back and returned if it is found, otherwise the item's error is.
    ///
    /// # Errors
    /// Admission, item and readback failures.
    pub async fn write_policy_delete(
        &self,
        request: PolicyDeleteWriteRequest,
    ) -> Result<PolicyDeleteWriteOutcome, LabError> {
        let admission_request = request.clone();
        let admission = self
            .database
            .call("policy_delete_request_admit", move |store| {
                store.begin_policy_delete_request(&admission_request)
            })
            .await?;
        match admission {
            PolicyDeleteAdmission::Rejected(error) => Ok(PolicyDeleteWriteOutcome::Rejected(error)),
            PolicyDeleteAdmission::Existing(readback) => {
                Ok(PolicyDeleteWriteOutcome::Readback(readback))
            }
            PolicyDeleteAdmission::Started => {
                let mut policy_ids = request
                    .items
                    .iter()
                    .map(|item| item.policy_id.clone())
                    .collect::<Vec<_>>();
                policy_ids.sort_unstable();
                for policy_id in policy_ids {
                    let request_id = request.request_id.clone();
                    if let Err(error) = self
                        .database
                        .call("policy_delete_item", move |store| {
                            store.apply_policy_delete_item(&request_id, &policy_id)
                        })
                        .await
                    {
                        // Do not retry an admitted item. The owner queue orders this
                        // typed readback after the uncertain operation if it is live.
                        let request_id = request.request_id.clone();
                        return match self
                            .database
                            .call("policy_delete_readback", move |store| {
                                store.policy_delete_readback(&request_id)
                            })
                            .await
                        {
                            Ok(readback) if readback.found => {
                                Ok(PolicyDeleteWriteOutcome::Readback(readback))
                            }
                            _ => Err(error),
                        };
                    }
                }
                let request_id = request.request_id;
                self.database
                    .call("policy_delete_readback", move |store| {
                        store.policy_delete_readback(&request_id)
                    })
                    .await
                    .map(PolicyDeleteWriteOutcome::Readback)
            }
        }
    }

    /// Execute one previewed hard delete.
    ///
    /// # Errors
    /// The delete store's preview, protection, journal and SQLite failures.
    pub async fn hard_delete(&self, request: HardDeleteRequest) -> Result<DeleteOutcome, LabError> {
        self.database
            .call("resource_hard_delete", move |store| {
                store.execute_hard_delete(&request, UtcTimestamp::now())
            })
            .await
    }

    /// Execute the desktop's single-round-trip deletion of one resource.
    ///
    /// # Errors
    /// Unsupported kinds, unknown ids and protected references.
    pub async fn delete_resource_directly(
        &self,
        kind: String,
        id: String,
    ) -> Result<DirectResourceDeleteOutcome, LabError> {
        self.database
            .call("desktop_ui_resource_delete", move |store| {
                store.direct_delete_resource(&kind, &id, UtcTimestamp::now())
            })
            .await
    }

    /// Execute a previewed batch for the offline CLI, where no job runner is
    /// admitting work.
    ///
    /// # Errors
    /// The delete store's batch bounds and each resource's preview,
    /// protection and journal checks.
    pub async fn hard_delete_batch_offline(
        &self,
        requests: Vec<HardDeleteRequest>,
    ) -> Result<Vec<DeleteOutcome>, LabError> {
        self.database
            .call("hard_delete_batch_cli", move |store| {
                hard_delete_batch(requests)(store)
            })
            .await
    }
}

/// The owner-thread work of a previewed batch, for callers that run it inside
/// their own admission gate (the job runner's storage maintenance).
pub(crate) fn hard_delete_batch(
    requests: Vec<HardDeleteRequest>,
) -> impl FnOnce(&mut Store) -> Result<Vec<DeleteOutcome>, LabError> + Send + 'static {
    move |store| store.execute_hard_delete_batch(&requests, UtcTimestamp::now())
}
