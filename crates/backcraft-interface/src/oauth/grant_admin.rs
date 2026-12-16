//! Desktop-only inspection and immediate revocation of OAuth clients and grants.

use super::OAuthState;
use super::grants::Client;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

/// Sanitized client and active grant summary exposed only to the local Desktop UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthClientGrantInfo {
    pub client_id: String,
    pub client_name: String,
    pub pinned: bool,
    pub redirect_uris: Vec<String>,
    pub active_access_tokens: usize,
    pub active_refresh_tokens: usize,
    pub persisted_refresh_grants: usize,
    pub scopes: Vec<String>,
    pub has_refresh_grant: bool,
    pub has_active_grant: bool,
    pub latest_refresh_expires_at_utc: Option<String>,
}

/// Snapshot of registered OAuth clients and active grant counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthGrantsSnapshot {
    pub oauth_enabled: bool,
    pub issuer: Option<String>,
    pub clients: Vec<OAuthClientGrantInfo>,
    pub total_active_access_tokens: usize,
    pub total_active_refresh_tokens: usize,
    pub total_persisted_refresh_grants: usize,
}

/// Result of an immediate OAuth grant revocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthRevokeOutcome {
    pub client_id: Option<String>,
    pub revoked_access_tokens: usize,
    pub revoked_refresh_tokens: usize,
    pub revoked_persisted_refresh_grants: usize,
    pub revoked_authorization_codes: usize,
    pub revoked_pending_approvals: usize,
    #[serde(default)]
    pub removed_clients: usize,
}

impl OAuthState {
    /// Return sanitized metadata and active grant counts for all registered OAuth clients.
    ///
    /// # Errors
    /// Reports poisoned lock or SQLite read failures.
    pub async fn list_oauth_client_grants(
        &self,
    ) -> Result<OAuthGrantsSnapshot, crate::contracts::LabError> {
        let database = self
            .inner
            .client_database
            .lock()
            .map_err(|_| {
                crate::contracts::LabError::Internal("OAuth client store lock poisoned".into())
            })?
            .clone();
        let now_secs = chrono::Utc::now().timestamp();
        let persisted_summaries = if let Some(database) = database {
            let issuer = self.inner.public_url.clone();
            database
                .call("oauth_list_refresh_grants", move |store| {
                    store.list_oauth_refresh_grant_summaries(&issuer, now_secs)
                })
                .await?
        } else {
            Vec::new()
        };
        let persisted_by_client: HashMap<
            String,
            backcraft_storage::storage::StoredOAuthRefreshGrantSummary,
        > = persisted_summaries
            .into_iter()
            .map(|summary| (summary.client_id.clone(), summary))
            .collect();

        let now = Instant::now();
        let mut grants = self.inner.grants.lock().map_err(|_| {
            crate::contracts::LabError::Internal("OAuth grant lock poisoned".into())
        })?;
        grants.prune(now);

        let mut ordered_clients: Vec<(&String, &Client)> = grants.clients.iter().collect();
        ordered_clients.sort_by(|(left_id, left), (right_id, right)| {
            left.registration_order
                .cmp(&right.registration_order)
                .then_with(|| left_id.cmp(right_id))
        });

        let mut total_active_access_tokens = 0_usize;
        let mut total_active_refresh_tokens = 0_usize;
        let mut total_persisted_refresh_grants = 0_usize;
        let mut clients = Vec::with_capacity(ordered_clients.len());

        for (client_id, client) in ordered_clients {
            let mut scopes: BTreeSet<String> = BTreeSet::new();
            let mut access_count = 0_usize;
            for token in grants.tokens.values() {
                if &token.client_id == client_id {
                    access_count = access_count.saturating_add(1);
                    scopes.insert(token.permissions.scope().to_owned());
                }
            }
            let mut refresh_count = 0_usize;
            for token in grants.refresh_tokens.values() {
                if &token.client_id == client_id {
                    refresh_count = refresh_count.saturating_add(1);
                    scopes.insert(token.permissions.scope().to_owned());
                }
            }
            let persisted = persisted_by_client.get(client_id);
            let persisted_count = persisted.map_or(0, |summary| summary.grant_count);
            if let Some(summary) = persisted {
                for scope in &summary.scopes {
                    scopes.insert(scope.clone());
                }
            }
            let latest_refresh_expires_at_utc = persisted.and_then(|summary| {
                chrono::DateTime::from_timestamp(summary.latest_expires_at_epoch_secs, 0)
                    .map(|dt| crate::contracts::UtcTimestamp(dt).to_rfc3339())
            });
            total_active_access_tokens = total_active_access_tokens.saturating_add(access_count);
            total_active_refresh_tokens = total_active_refresh_tokens.saturating_add(refresh_count);
            total_persisted_refresh_grants =
                total_persisted_refresh_grants.saturating_add(persisted_count);

            clients.push(OAuthClientGrantInfo {
                client_id: client_id.clone(),
                client_name: client.display_name.clone(),
                pinned: client.pinned,
                redirect_uris: client.redirect_uris.clone(),
                active_access_tokens: access_count,
                active_refresh_tokens: refresh_count,
                persisted_refresh_grants: persisted_count,
                scopes: scopes.into_iter().collect(),
                has_refresh_grant: refresh_count > 0 || persisted_count > 0,
                has_active_grant: access_count > 0 || refresh_count > 0 || persisted_count > 0,
                latest_refresh_expires_at_utc,
            });
        }
        drop(grants);

        Ok(OAuthGrantsSnapshot {
            oauth_enabled: true,
            issuer: Some(self.inner.public_url.clone()),
            clients,
            total_active_access_tokens,
            total_active_refresh_tokens,
            total_persisted_refresh_grants,
        })
    }

    /// Immediately revoke active access tokens, refresh tokens, pending approvals,
    /// authorization codes, and durable SQLite refresh grants for one client or all clients.
    ///
    /// # Errors
    /// Reports poisoned locks or priority SQLite revocation failures.
    pub async fn revoke_oauth_grants(
        &self,
        client_id: Option<&str>,
    ) -> Result<OAuthRevokeOutcome, crate::contracts::LabError> {
        self.revoke_oauth_grants_with_options(client_id, false)
            .await
    }

    /// Immediately revoke grants and optionally delete unpinned DCR client registrations
    /// from both memory and SQLite.
    ///
    /// # Errors
    /// Reports poisoned locks or priority SQLite revocation failures.
    pub async fn revoke_oauth_grants_with_options(
        &self,
        client_id: Option<&str>,
        purge_clients: bool,
    ) -> Result<OAuthRevokeOutcome, crate::contracts::LabError> {
        let first = self.revoke_pass(client_id, purge_clients).await?;
        // The first pass is immediate. The guard then waits out in-flight exchanges
        // and keeps new ones out while a second pass removes what they issued.
        let late = {
            let _issuance = self.inner.issuance.write().await;
            self.revoke_pass(client_id, purge_clients).await?
        };
        let outcome = OAuthRevokeOutcome {
            client_id: client_id.map(str::to_owned),
            revoked_access_tokens: first
                .revoked_access_tokens
                .saturating_add(late.revoked_access_tokens),
            revoked_refresh_tokens: first
                .revoked_refresh_tokens
                .saturating_add(late.revoked_refresh_tokens),
            revoked_persisted_refresh_grants: first
                .revoked_persisted_refresh_grants
                .saturating_add(late.revoked_persisted_refresh_grants),
            revoked_authorization_codes: first
                .revoked_authorization_codes
                .saturating_add(late.revoked_authorization_codes),
            revoked_pending_approvals: first
                .revoked_pending_approvals
                .saturating_add(late.revoked_pending_approvals),
            removed_clients: first.removed_clients.saturating_add(late.removed_clients),
        };

        tracing::warn!(
            target: "backcraft::security",
            event = "oauth_grants_revoked",
            client_id = ?client_id,
            purge_clients,
            revoked_access_tokens = outcome.revoked_access_tokens,
            revoked_refresh_tokens = outcome.revoked_refresh_tokens,
            revoked_persisted_refresh_grants = outcome.revoked_persisted_refresh_grants,
            removed_clients = outcome.removed_clients,
        );
        Ok(outcome)
    }

    /// Purge memory, then enqueue the priority durable delete in the same poll.
    async fn revoke_pass(
        &self,
        client_id: Option<&str>,
        purge_clients: bool,
    ) -> Result<OAuthRevokeOutcome, crate::contracts::LabError> {
        let MemoryPurge {
            access: revoked_access_tokens,
            refresh: revoked_refresh_tokens,
            codes: revoked_authorization_codes,
            pending: revoked_pending_approvals,
            client_ids: purged_client_ids,
        } = self.purge_memory_grants(client_id, purge_clients)?;

        let database = self
            .inner
            .client_database
            .lock()
            .map_err(|_| {
                crate::contracts::LabError::Internal("OAuth client store lock poisoned".into())
            })?
            .clone();
        let (revoked_persisted_refresh_grants, removed_clients) = if let Some(database) = database {
            let issuer = self.inner.public_url.clone();
            let target = client_id.map(str::to_owned);
            let ids_to_delete = purged_client_ids.clone();
            database
                .call_priority("oauth_revoke_grants", move |store| {
                    let revoked = store.revoke_oauth_refresh_grants(&issuer, target.as_deref())?;
                    let deleted = if ids_to_delete.is_empty() {
                        0
                    } else {
                        store.delete_oauth_public_clients(&issuer, &ids_to_delete)?
                    };
                    Ok((revoked, deleted))
                })
                .await?
        } else {
            (0, purged_client_ids.len())
        };
        Ok(OAuthRevokeOutcome {
            client_id: client_id.map(str::to_owned),
            revoked_access_tokens,
            revoked_refresh_tokens,
            revoked_persisted_refresh_grants,
            revoked_authorization_codes,
            revoked_pending_approvals,
            removed_clients,
        })
    }

    fn purge_memory_grants(
        &self,
        client_id: Option<&str>,
        purge_clients: bool,
    ) -> Result<MemoryPurge, crate::contracts::LabError> {
        let mut grants = self.inner.grants.lock().map_err(|_| {
            crate::contracts::LabError::Internal("OAuth grant lock poisoned".into())
        })?;
        let before_tokens = grants.tokens.len();
        let before_refresh = grants.refresh_tokens.len();
        let before_codes = grants.codes.len();
        let before_pending = grants.pending.len();
        let mut purged_ids = Vec::new();
        if let Some(target) = client_id {
            grants.tokens.retain(|_, grant| grant.client_id != target);
            grants
                .refresh_tokens
                .retain(|_, grant| grant.client_id != target);
            grants.codes.retain(|_, grant| grant.client_id != target);
            grants.pending.retain(|_, grant| grant.client_id != target);
            grants.persisted_refresh_clients.remove(target);
            if purge_clients
                && grants
                    .clients
                    .get(target)
                    .is_some_and(|client| !client.pinned)
            {
                grants.clients.remove(target);
                grants.reserved_client_evictions.remove(target);
                purged_ids.push(target.to_owned());
            }
        } else {
            grants.tokens.clear();
            grants.refresh_tokens.clear();
            grants.codes.clear();
            grants.pending.clear();
            grants.persisted_refresh_clients.clear();
            if purge_clients {
                grants.clients.retain(|id, client| {
                    if client.pinned {
                        true
                    } else {
                        purged_ids.push(id.clone());
                        false
                    }
                });
                for id in &purged_ids {
                    grants.reserved_client_evictions.remove(id);
                }
            }
        }
        Ok(MemoryPurge {
            access: before_tokens.saturating_sub(grants.tokens.len()),
            refresh: before_refresh.saturating_sub(grants.refresh_tokens.len()),
            codes: before_codes.saturating_sub(grants.codes.len()),
            pending: before_pending.saturating_sub(grants.pending.len()),
            client_ids: purged_ids,
        })
    }
}

struct MemoryPurge {
    access: usize,
    refresh: usize,
    codes: usize,
    pending: usize,
    client_ids: Vec<String>,
}
