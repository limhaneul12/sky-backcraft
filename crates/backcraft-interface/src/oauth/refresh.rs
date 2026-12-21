//! Refresh-token rotation and the hashed refresh grants persisted through the
//! database owner, including first use after a process restart.

use super::OAuthState;
use super::grants::{
    AccessToken, GrantError, IssuedTokenPair, MAX_TOKENS, REFRESH_TOKEN_TTL, RefreshRequest,
    TOKEN_TTL,
};
use super::permissions::OAuthPermissions;
use super::secrets::{random_token, token_sha256_hex};
use super::wire::{grant_error_response, oauth_error, token_response};
use axum::http::StatusCode;
use axum::response::Response;
use backcraft_storage::storage::NewOAuthRefreshGrantRecord;
use backcraft_storage::storage::owner::DatabaseHandle;
use std::collections::HashMap;
use std::time::Instant;

impl OAuthState {
    fn persistent_refresh_hash(&self, token: &str) -> String {
        self.inner.desktop_binding.as_ref().map_or_else(
            || token_sha256_hex(token),
            |binding| binding.persistent_token_sha256(token),
        )
    }
}

pub(super) async fn refresh_token(
    state: &OAuthState,
    params: &HashMap<String, String>,
) -> Response {
    let requested_permissions = match params.get("scope") {
        Some(scope) => match OAuthPermissions::parse(
            Some(scope),
            state.inner.consent_policy.supports_trading_scopes(),
        ) {
            Some(permissions) => Some(permissions),
            None => return oauth_error(StatusCode::BAD_REQUEST, "invalid_scope"),
        },
        None => None,
    };
    let (Some(refresh_token), Some(client_id), Some(resource)) = (
        params.get("refresh_token"),
        params.get("client_id"),
        resolve_refresh_resource(state, params),
    ) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let (Ok(access_token), Ok(next_refresh)) = (random_token(32), random_token(32)) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let Ok(memory_rotation) = rotate_in_memory_refresh(
        state,
        RefreshRequest {
            requested_permissions,
            refresh_token,
            client_id,
            resource,
            expected_resource: &state.inner.resource,
        },
        &IssuedTokenPair {
            access_token: access_token.clone(),
            refresh_token: next_refresh.clone(),
        },
    ) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let Ok(client_database) = state.inner.client_database.lock().map(|b| b.clone()) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let permissions = match memory_rotation {
        Ok((permissions, previous_grant)) => {
            if let Some(database) = &client_database
                && rotate_persistent_refresh_grant(
                    state,
                    database,
                    refresh_token,
                    &next_refresh,
                    client_id,
                    &state.inner.resource,
                    requested_permissions,
                )
                .await
                .is_err()
            {
                restore_failed_refresh_rotation(
                    state,
                    &access_token,
                    &next_refresh,
                    refresh_token,
                    previous_grant,
                );
                return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
            }
            permissions
        }
        Err(GrantError::InvalidGrant) => {
            let Some(database) = &client_database else {
                return grant_error_response(GrantError::InvalidGrant);
            };
            match rotate_persistent_refresh_after_restart(PersistentRefreshContext {
                state,
                database,
                requested_permissions,
                refresh_token,
                client_id,
                resource,
                access_token: &access_token,
                next_refresh: &next_refresh,
            })
            .await
            {
                Ok(permissions) => permissions,
                Err(error) => return grant_error_response(error),
            }
        }
        Err(error) => return grant_error_response(error),
    };
    token_response(
        StatusCode::OK,
        &serde_json::json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": TOKEN_TTL.as_secs(),
            "scope": permissions.scope(),
            "refresh_token": next_refresh
        }),
    )
}

fn resolve_refresh_resource<'a>(
    state: &'a OAuthState,
    params: &'a HashMap<String, String>,
) -> Option<&'a str> {
    match params.get("resource") {
        Some(explicit) if explicit.is_empty() => None,
        Some(explicit) => Some(explicit.as_str()),
        None => Some(state.inner.resource.as_str()),
    }
}

fn rotate_in_memory_refresh(
    state: &OAuthState,
    request: RefreshRequest<'_>,
    issued: &IssuedTokenPair,
) -> Result<Result<(OAuthPermissions, AccessToken), GrantError>, ()> {
    let mut grants = state.inner.grants.lock().map_err(|_| ())?;
    Ok(grants.rotate_refresh(request, issued, Instant::now()))
}

fn restore_failed_refresh_rotation(
    state: &OAuthState,
    access_token: &str,
    next_refresh: &str,
    refresh_token: &str,
    previous_grant: AccessToken,
) {
    if let Ok(mut grants) = state.inner.grants.lock() {
        grants.tokens.remove(&token_sha256_hex(access_token));
        grants
            .refresh_tokens
            .remove(&token_sha256_hex(next_refresh));
        if grants.clients.contains_key(&previous_grant.client_id)
            && grants
                .refresh_tokens
                .len()
                .saturating_add(grants.reserved_token_pairs)
                < MAX_TOKENS
        {
            grants
                .refresh_tokens
                .insert(token_sha256_hex(refresh_token), previous_grant);
        }
    }
}

fn epoch_now_and_refresh_expiry() -> (i64, i64) {
    let now = chrono::Utc::now().timestamp();
    let ttl = i64::try_from(REFRESH_TOKEN_TTL.as_secs()).unwrap_or(30 * 24 * 3_600);
    (now, now.saturating_add(ttl))
}

pub(super) async fn persist_refresh_grant(
    state: &OAuthState,
    database: &DatabaseHandle,
    client_id: &str,
    resource: &str,
    permissions: OAuthPermissions,
    refresh_token: &str,
) -> Result<(), crate::contracts::LabError> {
    let (now_secs, expires_at_epoch_secs) = epoch_now_and_refresh_expiry();
    let record = NewOAuthRefreshGrantRecord {
        issuer: state.inner.public_url.clone(),
        token_sha256: state.persistent_refresh_hash(refresh_token),
        client_id: client_id.into(),
        resource: resource.into(),
        scope: permissions.scope().into(),
        expires_at_epoch_secs,
    };
    database
        .call("oauth_store_refresh_grant", move |store| {
            store.store_oauth_refresh_grant(&record, now_secs, MAX_TOKENS)
        })
        .await?;
    if let Ok(mut grants) = state.inner.grants.lock()
        && grants.clients.contains_key(client_id)
    {
        grants
            .persisted_refresh_clients
            .insert(client_id.into(), Instant::now() + REFRESH_TOKEN_TTL);
    }
    Ok(())
}

async fn rotate_persistent_refresh_grant(
    state: &OAuthState,
    database: &DatabaseHandle,
    old_refresh: &str,
    next_refresh: &str,
    client_id: &str,
    resource: &str,
    requested_permissions: Option<OAuthPermissions>,
) -> Result<
    Option<backcraft_storage::storage::StoredOAuthRefreshGrantRecord>,
    crate::contracts::LabError,
> {
    let (now_secs, expires_at_epoch_secs) = epoch_now_and_refresh_expiry();
    let issuer = state.inner.public_url.clone();
    let old_sha = state.persistent_refresh_hash(old_refresh);
    let requested_scope = requested_permissions.map(|perm| perm.scope().to_owned());
    let next = NewOAuthRefreshGrantRecord {
        issuer: issuer.clone(),
        token_sha256: state.persistent_refresh_hash(next_refresh),
        client_id: client_id.into(),
        resource: resource.into(),
        scope: String::new(),
        expires_at_epoch_secs,
    };
    database
        .call("oauth_rotate_refresh_grant", move |store| {
            store.rotate_oauth_refresh_grant(
                &issuer,
                &old_sha,
                &next,
                requested_scope.as_deref(),
                now_secs,
            )
        })
        .await
}

struct PersistentRefreshContext<'a> {
    state: &'a OAuthState,
    database: &'a DatabaseHandle,
    requested_permissions: Option<OAuthPermissions>,
    refresh_token: &'a str,
    client_id: &'a str,
    resource: &'a str,
    access_token: &'a str,
    next_refresh: &'a str,
}

fn reserve_persistent_refresh_slot(state: &OAuthState, client_id: &str) -> Result<(), GrantError> {
    let mut grants = state
        .inner
        .grants
        .lock()
        .map_err(|_| GrantError::Capacity)?;
    grants.prune(Instant::now());
    if !grants.clients.contains_key(client_id) {
        return Err(GrantError::InvalidGrant);
    }
    if grants
        .tokens
        .len()
        .saturating_add(grants.reserved_token_pairs)
        >= MAX_TOKENS
        || grants
            .refresh_tokens
            .len()
            .saturating_add(grants.reserved_token_pairs)
            >= MAX_TOKENS
    {
        return Err(GrantError::Capacity);
    }
    grants.reserved_token_pairs = grants.reserved_token_pairs.saturating_add(1);
    Ok(())
}

async fn rotate_persistent_refresh_after_restart(
    ctx: PersistentRefreshContext<'_>,
) -> Result<OAuthPermissions, GrantError> {
    if ctx.resource != ctx.state.inner.resource {
        return Err(GrantError::InvalidGrant);
    }
    reserve_persistent_refresh_slot(ctx.state, ctx.client_id)?;
    let rotation_result = rotate_persistent_refresh_grant(
        ctx.state,
        ctx.database,
        ctx.refresh_token,
        ctx.next_refresh,
        ctx.client_id,
        ctx.resource,
        ctx.requested_permissions,
    )
    .await;
    finalize_persistent_refresh_after_restart(&ctx, rotation_result)
}

fn finalize_persistent_refresh_after_restart(
    ctx: &PersistentRefreshContext<'_>,
    rotation_result: Result<
        Option<backcraft_storage::storage::StoredOAuthRefreshGrantRecord>,
        crate::contracts::LabError,
    >,
) -> Result<OAuthPermissions, GrantError> {
    let now = Instant::now();
    let mut grants = ctx
        .state
        .inner
        .grants
        .lock()
        .map_err(|_| GrantError::Capacity)?;
    grants.reserved_token_pairs = grants.reserved_token_pairs.saturating_sub(1);
    grants.prune(now);
    let stored = match rotation_result {
        Ok(Some(stored)) => stored,
        Ok(None) => {
            if !grants
                .refresh_tokens
                .values()
                .any(|grant| grant.client_id == ctx.client_id)
            {
                grants.persisted_refresh_clients.remove(ctx.client_id);
            }
            return Err(GrantError::InvalidGrant);
        }
        Err(_) => return Err(GrantError::Capacity),
    };
    let Some(permissions) = OAuthPermissions::parse(
        Some(&stored.scope),
        ctx.state.inner.consent_policy.supports_trading_scopes(),
    ) else {
        return Err(GrantError::InvalidGrant);
    };
    if ctx
        .requested_permissions
        .is_some_and(|req| req != permissions)
    {
        return Err(GrantError::InvalidScope);
    }
    if !grants.clients.contains_key(ctx.client_id) {
        return Err(GrantError::InvalidGrant);
    }
    if grants
        .tokens
        .len()
        .saturating_add(grants.reserved_token_pairs)
        >= MAX_TOKENS
        || grants
            .refresh_tokens
            .len()
            .saturating_add(grants.reserved_token_pairs)
            >= MAX_TOKENS
    {
        return Err(GrantError::Capacity);
    }
    grants
        .persisted_refresh_clients
        .insert(ctx.client_id.into(), now + REFRESH_TOKEN_TTL);
    grants.tokens.insert(
        token_sha256_hex(ctx.access_token),
        AccessToken {
            permissions,
            client_id: ctx.client_id.into(),
            resource: ctx.state.inner.resource.clone(),
            expires_at: now + TOKEN_TTL,
        },
    );
    grants.refresh_tokens.insert(
        token_sha256_hex(ctx.next_refresh),
        AccessToken {
            permissions,
            client_id: ctx.client_id.into(),
            resource: ctx.state.inner.resource.clone(),
            expires_at: now + REFRESH_TOKEN_TTL,
        },
    );
    Ok(permissions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::test_fixtures::{test_access, test_client};
    use crate::oauth::wire::parse_form;

    #[tokio::test]
    async fn access_capacity_rejection_preserves_refresh_token() {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .unwrap_or_else(|error| unreachable!("valid test state: {error}"));
        let now = Instant::now();
        {
            let mut grants = state
                .inner
                .grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            grants.clients.insert("client".into(), test_client(0));
            grants.refresh_tokens.insert(
                token_sha256_hex("refresh"),
                test_access("client", now + REFRESH_TOKEN_TTL),
            );
            for index in 0..MAX_TOKENS {
                grants.tokens.insert(
                    token_sha256_hex(&format!("access-{index}")),
                    test_access("other", now + TOKEN_TTL),
                );
            }
        }
        let params = parse_form(concat!(
            "grant_type=refresh_token&client_id=client&refresh_token=refresh&",
            "resource=https://skybackcraft.store/mcp"
        ))
        .unwrap_or_else(|()| unreachable!("valid test form"));
        let response = refresh_token(&state, &params).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            grants
                .refresh_tokens
                .contains_key(&token_sha256_hex("refresh"))
        );
    }

    async fn response_json(
        response: Response,
    ) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    #[tokio::test]
    async fn refresh_token_defaults_omitted_resource_and_rejects_empty_or_mismatched_resource()
    -> Result<(), Box<dyn std::error::Error>> {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())?;
        let now = Instant::now();
        {
            let mut grants = state
                .inner
                .grants
                .lock()
                .map_err(|_| "grants lock poisoned")?;
            grants.clients.insert("agy-client".into(), test_client(0));
            grants.refresh_tokens.insert(
                token_sha256_hex("refresh-init"),
                test_access("agy-client", now + REFRESH_TOKEN_TTL),
            );
        }

        // Omitting `resource` (as golang.org/x/oauth2 does on refresh) defaults to the server resource.
        let omitted_params =
            parse_form("grant_type=refresh_token&client_id=agy-client&refresh_token=refresh-init")
                .map_err(|()| "parse omitted form")?;
        let omitted_resp = refresh_token(&state, &omitted_params).await;
        assert_eq!(omitted_resp.status(), StatusCode::OK);
        let body = response_json(omitted_resp).await?;
        let access_token = body["access_token"]
            .as_str()
            .filter(|val| !val.is_empty())
            .ok_or("missing access_token")?;
        let next_refresh = body["refresh_token"]
            .as_str()
            .filter(|val| !val.is_empty())
            .ok_or("missing refresh_token")?
            .to_owned();
        {
            let grants = state
                .inner
                .grants
                .lock()
                .map_err(|_| "grants lock poisoned")?;
            assert!(
                grants
                    .tokens
                    .get(&token_sha256_hex(access_token))
                    .is_some_and(|token| token.resource == state.inner.resource)
            );
            assert!(
                !grants
                    .refresh_tokens
                    .contains_key(&token_sha256_hex("refresh-init"))
            );
            assert!(
                grants
                    .refresh_tokens
                    .contains_key(&token_sha256_hex(&next_refresh))
            );
        }

        // Explicit empty `resource=` must fail with invalid_request without consuming the refresh grant.
        let empty_params = parse_form(&format!(
            "grant_type=refresh_token&client_id=agy-client&refresh_token={next_refresh}&resource="
        ))
        .map_err(|()| "parse empty form")?;
        let empty_resp = refresh_token(&state, &empty_params).await;
        assert_eq!(empty_resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(empty_resp).await?["error"], "invalid_request");
        {
            let grants = state
                .inner
                .grants
                .lock()
                .map_err(|_| "grants lock poisoned")?;
            assert!(
                grants
                    .refresh_tokens
                    .contains_key(&token_sha256_hex(&next_refresh))
            );
        }

        // Explicit mismatched `resource` must fail with invalid_grant and consume the refresh grant.
        let wrong_params = parse_form(&format!(
            "grant_type=refresh_token&client_id=agy-client&refresh_token={next_refresh}&resource=https://wrong.example/mcp"
        ))
        .map_err(|()| "parse wrong form")?;
        let wrong_resp = refresh_token(&state, &wrong_params).await;
        assert_eq!(wrong_resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response_json(wrong_resp).await?["error"], "invalid_grant");
        {
            let grants = state
                .inner
                .grants
                .lock()
                .map_err(|_| "grants lock poisoned")?;
            assert!(
                !grants
                    .refresh_tokens
                    .contains_key(&token_sha256_hex(&next_refresh))
            );
        }
        Ok(())
    }
}
