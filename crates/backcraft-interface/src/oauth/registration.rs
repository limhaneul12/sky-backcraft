//! Public-client registration: operator-pinned clients, durable DCR clients restored
//! from the database owner, and the dynamic client registration endpoint.

use super::OAuthInner;
use super::OAuthState;
use super::grants::{Client, DCR_RATE_LIMIT_WINDOW, MAX_CLIENTS, REFRESH_TOKEN_TTL};
use super::secrets::random_token;
use super::validation::valid_redirect_uri;
use super::wire::{json_response, oauth_error, oauth_error_with_retry_after};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_storage::storage::{NewOAuthClientRecord, StoredOAuthClientRecord};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Operator-owned OAuth client registry. It stores public client identifiers
/// and exact callback allowlists only; authorization grants remain ephemeral.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthClientRegistryConfig {
    pub issuer: String,
    pub clients: Vec<OAuthClientConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub redirect_uris: Vec<String>,
    pub client_name: String,
}

#[derive(Deserialize)]
struct RegistrationRequest {
    redirect_uris: Vec<String>,
    #[serde(default)]
    client_name: String,
    #[serde(default)]
    grant_types: Vec<String>,
    #[serde(default)]
    response_types: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_method: String,
    #[serde(default)]
    application_type: String,
}

#[derive(Serialize)]
struct RegistrationResponse {
    client_id: String,
    redirect_uris: Vec<String>,
    client_name: String,
    grant_types: [&'static str; 2],
    response_types: [&'static str; 1],
    token_endpoint_auth_method: &'static str,
}

impl OAuthState {
    /// Pin an issuer-matched, operator-pre-registered public OAuth client set.
    ///
    /// This restores client IDs and callback allowlists after restart without
    /// persisting or granting approvals, codes, access tokens or refresh tokens.
    /// Dynamic registration remains enabled for other clients.
    ///
    /// # Errors
    /// Returns an error for an issuer mismatch, invalid or duplicate client,
    /// client collision, or a registry that exceeds the bounded client table.
    pub fn with_pre_registered_clients(
        self,
        configuration: OAuthClientRegistryConfig,
    ) -> Result<Self, String> {
        if configuration.issuer != self.inner.public_url {
            return Err(
                "oauth-clients.json issuer must exactly match the validated OAuth issuer".into(),
            );
        }
        if configuration.clients.len() > MAX_CLIENTS {
            return Err(format!(
                "oauth-clients.json supports at most {MAX_CLIENTS} clients"
            ));
        }

        let mut configured_ids = HashSet::with_capacity(configuration.clients.len());
        let mut clients = Vec::with_capacity(configuration.clients.len());
        for configured in configuration.clients {
            if !valid_client_id(&configured.client_id)
                || !configured_ids.insert(configured.client_id.clone())
            {
                return Err("oauth-clients.json contains an invalid or duplicate client_id".into());
            }
            if !valid_redirect_uris(&configured.redirect_uris) {
                return Err(format!(
                    "oauth-clients.json client {} has invalid redirect_uris",
                    configured.client_id
                ));
            }
            if !valid_client_name(&configured.client_name) {
                return Err(format!(
                    "oauth-clients.json client {} has an invalid client_name",
                    configured.client_id
                ));
            }
            clients.push((
                configured.client_id,
                Client {
                    redirect_uris: configured.redirect_uris,
                    display_name: configured.client_name,
                    registration_order: 0,
                    pinned: true,
                },
            ));
        }

        let mut grants = self
            .inner
            .grants
            .lock()
            .map_err(|_| "OAuth client registry is unavailable".to_owned())?;
        if grants.clients.len() + clients.len() > MAX_CLIENTS {
            return Err("oauth-clients.json exceeds the remaining OAuth client capacity".into());
        }
        if clients
            .iter()
            .any(|(client_id, _)| grants.clients.contains_key(client_id))
        {
            return Err("oauth-clients.json client_id collides with an existing client".into());
        }
        for (client_id, mut client) in clients {
            client.registration_order = grants.next_registration_order;
            grants.next_registration_order = grants.next_registration_order.saturating_add(1);
            grants.clients.insert(client_id, client);
        }
        drop(grants);
        Ok(self)
    }

    /// Restore public DCR metadata from the application's single SQLite owner.
    ///
    /// Only client IDs, exact callback allowlists, names and registration ordering are loaded.
    /// Pending approvals, codes and tokens remain ephemeral. The listener is composed only
    /// after this startup read succeeds.
    ///
    /// # Errors
    /// Rejects corrupt metadata, issuer/static-client conflicts, capacity overflow or storage
    /// failures.
    pub async fn with_persistent_clients(
        self,
        database: DatabaseHandle,
    ) -> Result<Self, crate::contracts::LabError> {
        {
            let bound = self.inner.client_database.lock().map_err(|_| {
                crate::contracts::LabError::Internal("OAuth client store lock poisoned".into())
            })?;
            if bound.is_some() {
                return Err(crate::contracts::LabError::Conflict(
                    "OAuth client store was already bound".into(),
                ));
            }
        }
        let stored_clients = database
            .call("oauth_load_public_clients", {
                let issuer = self.inner.public_url.clone();
                move |store| store.load_oauth_clients(&issuer, MAX_CLIENTS)
            })
            .await?;
        let now_secs = chrono::Utc::now().timestamp();
        let active_refresh_clients = self
            .load_startup_refresh_clients(&database, now_secs)
            .await?;

        let mut restored = Vec::with_capacity(stored_clients.len());
        let mut previous_sequence = 0_u64;
        for stored in stored_clients {
            validate_stored_oauth_client(&stored, &self.inner.public_url)?;
            if stored.registration_sequence <= previous_sequence {
                return Err(crate::contracts::LabError::DataCorrupt(
                    "stored OAuth client order is not strictly increasing".into(),
                ));
            }
            previous_sequence = stored.registration_sequence;
            restored.push(stored);
        }

        let now_instant = Instant::now();
        let mut grants = self.inner.grants.lock().map_err(|_| {
            crate::contracts::LabError::Internal("OAuth grant lock poisoned".into())
        })?;
        let mut additions = Vec::with_capacity(restored.len());
        for stored in restored {
            if let Some(configured) = grants.clients.get(&stored.client_id) {
                if configured.pinned
                    && configured.redirect_uris == stored.redirect_uris
                    && configured.display_name == stored.client_name
                {
                    continue;
                }
                return Err(crate::contracts::LabError::DataCorrupt(
                    "stored OAuth client conflicts with configured client identity".into(),
                ));
            }
            additions.push((
                stored.client_id,
                Client {
                    redirect_uris: stored.redirect_uris,
                    display_name: stored.client_name,
                    registration_order: stored.registration_sequence,
                    pinned: false,
                },
            ));
        }
        if grants.clients.len().saturating_add(additions.len()) > MAX_CLIENTS {
            return Err(crate::contracts::LabError::ResourceLimit(
                "configured and persisted OAuth clients exceed the 64-client limit".into(),
            ));
        }
        for (client_id, client) in additions {
            grants.next_registration_order = grants
                .next_registration_order
                .max(client.registration_order.saturating_add(1));
            grants.clients.insert(client_id, client);
        }
        for (client_id, expires_at_epoch_secs) in active_refresh_clients {
            if grants.clients.contains_key(&client_id) {
                let remaining_secs =
                    u64::try_from(expires_at_epoch_secs.saturating_sub(now_secs)).unwrap_or(0);
                if remaining_secs > 0 {
                    let duration = Duration::from_secs(remaining_secs).min(REFRESH_TOKEN_TTL);
                    grants
                        .persisted_refresh_clients
                        .insert(client_id, now_instant + duration);
                }
            }
        }
        drop(grants);

        let mut bound = self.inner.client_database.lock().map_err(|_| {
            crate::contracts::LabError::Internal("OAuth client store lock poisoned".into())
        })?;
        if bound.is_some() {
            return Err(crate::contracts::LabError::Conflict(
                "OAuth client store was already bound".into(),
            ));
        }
        *bound = Some(database);
        drop(bound);
        Ok(self)
    }

    async fn load_startup_refresh_clients(
        &self,
        database: &DatabaseHandle,
        now_secs: i64,
    ) -> Result<Vec<(String, i64)>, crate::contracts::LabError> {
        let issuer = self.inner.public_url.clone();
        let downgraded_control_grants = database
            .call("oauth_downgrade_control_grants_on_startup", {
                let issuer = issuer.clone();
                move |store| store.downgrade_oauth_control_grants_on_startup(&issuer, now_secs)
            })
            .await?;
        if downgraded_control_grants > 0 {
            tracing::info!(
                target: "backcraft::security",
                event = "oauth_startup_control_grants_downgraded",
                downgraded_count = downgraded_control_grants,
            );
        }
        database
            .call("oauth_load_active_refresh_clients", move |store| {
                store.load_oauth_active_refresh_client_expiries(&issuer, now_secs)
            })
            .await
    }
}

fn validate_stored_oauth_client(
    client: &StoredOAuthClientRecord,
    expected_issuer: &str,
) -> Result<(), crate::contracts::LabError> {
    if client.issuer != expected_issuer
        || !valid_client_id(&client.client_id)
        || !valid_client_name(&client.client_name)
        || !valid_redirect_uris(&client.redirect_uris)
        || crate::contracts::UtcTimestamp::parse_rfc3339(&client.registered_at_utc).is_err()
    {
        return Err(crate::contracts::LabError::DataCorrupt(
            "stored OAuth client metadata violates the issuer or callback contract".into(),
        ));
    }
    Ok(())
}

/// Client metadata rules shared by operator-pinned and restored clients; DCR
/// shares the redirect rule.
fn valid_client_id(client_id: &str) -> bool {
    !client_id.is_empty()
        && client_id.len() <= 256
        && !client_id
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

fn valid_client_name(client_name: &str) -> bool {
    !client_name.trim().is_empty()
        && client_name.chars().count() <= 120
        && !client_name.chars().any(char::is_control)
}

fn valid_redirect_uris(redirect_uris: &[String]) -> bool {
    !redirect_uris.is_empty()
        && redirect_uris.len() <= 8
        && redirect_uris.iter().all(|uri| valid_redirect_uri(uri))
}

async fn register_persistent_client(
    inner: Arc<OAuthInner>,
    database: &DatabaseHandle,
    record: NewOAuthClientRecord,
) -> Result<(), crate::contracts::LabError> {
    database
        .call("oauth_register_public_client", move |store| {
            let grants = &inner.grants;
            // The storage owner serializes registration. Reserve under a brief grants lock,
            // release it for SQL, then publish memory only after the durable commit.
            let eviction = {
                let mut grants = grants.lock().map_err(|_| {
                    crate::contracts::LabError::Internal("OAuth grant lock poisoned".into())
                })?;
                grants.prune(Instant::now());
                grants
                    .reserve_client_eviction(&record.client_id)
                    .map_err(|()| {
                        crate::contracts::LabError::ResourceLimit(
                            "OAuth client registry is at capacity".into(),
                        )
                    })?
            };
            let registration_order = match store.register_oauth_client(&record, eviction.clone()) {
                Ok(order) => order,
                Err(error) => {
                    if let Ok(mut grants) = grants.lock() {
                        grants.release_client_eviction(eviction.as_deref());
                    }
                    return Err(error);
                }
            };
            let mut grants = grants.lock().map_err(|_| {
                crate::contracts::LabError::Internal(
                    "OAuth grant lock poisoned after commit".into(),
                )
            })?;
            let client = Client {
                redirect_uris: record.redirect_uris,
                display_name: record.client_name,
                registration_order,
                pinned: false,
            };
            if grants
                .apply_client_insert(record.client_id, client, eviction.clone())
                .is_err()
            {
                grants.release_client_eviction(eviction.as_deref());
                return Err(crate::contracts::LabError::DataCorrupt(
                    "OAuth memory registry changed during durable client registration".into(),
                ));
            }
            Ok(())
        })
        .await
}

pub(super) async fn register(State(state): State<OAuthState>, body: String) -> Response {
    {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        if !grants.try_take_dcr_slot(Instant::now()) {
            tracing::warn!(target: "backcraft::security", event = "oauth_dcr_rate_limited");
            return oauth_error_with_retry_after(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                DCR_RATE_LIMIT_WINDOW.as_secs(),
            );
        }
    }
    let Ok(request) = serde_json::from_str::<RegistrationRequest>(&body) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    };
    if !valid_redirect_uris(&request.redirect_uris)
        || (!request.grant_types.is_empty()
            && (!request
                .grant_types
                .iter()
                .any(|grant| grant == "authorization_code")
                || request.grant_types.iter().any(|grant| {
                    !matches!(grant.as_str(), "authorization_code" | "refresh_token")
                })))
        || (!request.response_types.is_empty() && request.response_types != ["code".to_owned()])
        || (!request.token_endpoint_auth_method.is_empty()
            && request.token_endpoint_auth_method != "none")
        || (!request.application_type.is_empty()
            && !matches!(request.application_type.as_str(), "native" | "web"))
    {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    let Ok(client_id) = random_token(24) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let name = if request.client_name.trim().is_empty() {
        "MCP client".to_owned()
    } else {
        request.client_name.trim().chars().take(120).collect()
    };
    if name.chars().any(char::is_control) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    let database = match state.inner.client_database.lock() {
        Ok(bound) => bound.clone(),
        Err(_) => return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    if let Some(database) = database {
        let record = NewOAuthClientRecord {
            issuer: state.inner.public_url.clone(),
            client_id: client_id.clone(),
            redirect_uris: request.redirect_uris.clone(),
            client_name: name.clone(),
            registered_at_utc: crate::contracts::UtcTimestamp::now().to_rfc3339(),
        };
        let registered =
            register_persistent_client(Arc::clone(&state.inner), &database, record).await;
        if registered.is_err() {
            return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        }
    } else {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        grants.prune(Instant::now());
        if grants
            .insert_client_bounded(
                client_id.clone(),
                Client {
                    redirect_uris: request.redirect_uris.clone(),
                    display_name: name.clone(),
                    registration_order: 0,
                    pinned: false,
                },
            )
            .is_err()
        {
            return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        }
    }
    json_response(
        StatusCode::CREATED,
        &RegistrationResponse {
            client_id,
            redirect_uris: request.redirect_uris,
            client_name: name,
            grant_types: ["authorization_code", "refresh_token"],
            response_types: ["code"],
            token_endpoint_auth_method: "none",
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::grants::MAX_DCR_REQUESTS_PER_WINDOW;
    use axum::http::header;

    #[tokio::test]
    async fn dcr_register_is_rate_limited_to_five_per_minute() {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .expect("valid OAuthState");
        for index in 0..MAX_DCR_REQUESTS_PER_WINDOW {
            let response = register(
                State(state.clone()),
                serde_json::json!({
                    "redirect_uris": ["http://127.0.0.1/callback"],
                    "client_name": format!("Rate Client {index}")
                })
                .to_string(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::CREATED);
        }
        let limited = register(
            State(state.clone()),
            serde_json::json!({
                "redirect_uris": ["http://127.0.0.1/callback"],
                "client_name": "Sixth Client"
            })
            .to_string(),
        )
        .await;
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(limited.headers().contains_key(header::RETRY_AFTER));
    }
}
