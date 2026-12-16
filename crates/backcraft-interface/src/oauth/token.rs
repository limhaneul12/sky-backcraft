//! Authorization-code exchange with S256 PKCE verification.

use super::OAuthState;
use super::grants::{CodeRedemption, GrantError, IssuedTokenPair, TOKEN_TTL};
use super::live_order_gate::enable_managed_live_order_sending_after_consent;
use super::permissions::OAuthConsentPolicy;
use super::refresh::{persist_refresh_grant, refresh_token};
use super::secrets::{random_token, token_sha256_hex};
use super::validation::is_pkce_verifier_byte;
use super::wire::{grant_error_response, oauth_error, parse_form, token_response};
use axum::extract::{RawForm, State};
use axum::http::StatusCode;
use axum::response::Response;
use sha2::{Digest, Sha256};
use std::time::Instant;

pub(super) async fn token(State(state): State<OAuthState>, RawForm(body): RawForm) -> Response {
    let Ok(text) = std::str::from_utf8(&body) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Ok(params) = parse_form(text) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let _issuance = state.inner.issuance.read().await;
    if params.get("grant_type").map(String::as_str) == Some("refresh_token") {
        return refresh_token(&state, &params).await;
    }
    if params.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type");
    }
    let (Some(code), Some(client_id), Some(redirect_uri), Some(verifier), Some(resource)) = (
        params.get("code"),
        params.get("client_id"),
        params.get("redirect_uri"),
        params.get("code_verifier"),
        params.get("resource"),
    ) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    if !(43..=128).contains(&verifier.len()) || !verifier.bytes().all(is_pkce_verifier_byte) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
    }
    let challenge =
        backcraft_upbit::upbit::auth::base64url_encode(&Sha256::digest(verifier.as_bytes()));
    let Ok(access_token) = random_token(32) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let Ok(refresh_token) = random_token(32) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let permissions = {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        match grants.redeem_code(
            CodeRedemption {
                code,
                client_id,
                redirect_uri,
                resource,
                expected_resource: &state.inner.resource,
                challenge: &challenge,
            },
            &IssuedTokenPair {
                access_token: access_token.clone(),
                refresh_token: refresh_token.clone(),
            },
            Instant::now(),
        ) {
            Ok(permissions) => permissions,
            Err(error) => return grant_error_response(error),
        }
    };
    let Ok(client_database) = state.inner.client_database.lock().map(|b| b.clone()) else {
        discard_unreturned_tokens(&state, &access_token, &refresh_token);
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    if let Some(database) = &client_database
        && persist_refresh_grant(
            &state,
            database,
            client_id,
            &state.inner.resource,
            permissions,
            &refresh_token,
        )
        .await
        .is_err()
    {
        discard_unreturned_tokens(&state, &access_token, &refresh_token);
        return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
    }
    // A revoke since redemption purged the pair; its second pass removes the durable row.
    if !issued_access_token_live(&state, &access_token) {
        discard_unreturned_tokens(&state, &access_token, &refresh_token);
        return grant_error_response(GrantError::InvalidGrant);
    }
    // Last fallible step, so the shared gate opens only for a response that is issued.
    if state.inner.consent_policy == OAuthConsentPolicy::FullTradingOnOwnerApproval
        && permissions.can_control_trading()
        && enable_managed_live_order_sending_after_consent(&state, client_id, code, resource)
            .await
            .is_err()
    {
        discard_unreturned_tokens(&state, &access_token, &refresh_token);
        return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
    }
    token_response(
        StatusCode::OK,
        &serde_json::json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": TOKEN_TTL.as_secs(),
            "scope": permissions.scope(),
            "refresh_token": refresh_token
        }),
    )
}

fn issued_access_token_live(state: &OAuthState, access_token: &str) -> bool {
    state
        .inner
        .grants
        .lock()
        .is_ok_and(|grants| grants.tokens.contains_key(&token_sha256_hex(access_token)))
}

fn discard_unreturned_tokens(state: &OAuthState, access_token: &str, refresh_token: &str) {
    if let Ok(mut grants) = state.inner.grants.lock() {
        grants.tokens.remove(&token_sha256_hex(access_token));
        grants
            .refresh_tokens
            .remove(&token_sha256_hex(refresh_token));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::grants::{AuthorizationCode, CODE_TTL, MAX_TOKENS, REFRESH_TOKEN_TTL};
    use crate::oauth::permissions::OAuthPermissions;
    use crate::oauth::test_fixtures::{test_access, test_client};

    #[test]
    fn base64url_matches_pkce_reference_vector() {
        let digest = Sha256::digest(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(
            backcraft_upbit::upbit::auth::base64url_encode(&digest),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[tokio::test]
    async fn token_capacity_rejection_preserves_code_without_partial_access_token() {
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
            grants.codes.insert(
                "code".into(),
                AuthorizationCode {
                    permissions: OAuthPermissions::Research,
                    client_id: "client".into(),
                    redirect_uri: "http://127.0.0.1/callback".into(),
                    resource: "https://skybackcraft.store/mcp".into(),
                    code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into(),
                    expires_at: now + CODE_TTL,
                },
            );
            for index in 0..MAX_TOKENS {
                grants.refresh_tokens.insert(
                    format!("refresh-{index}"),
                    test_access("other", now + REFRESH_TOKEN_TTL),
                );
            }
        }
        let response = token(
            State(state.clone()),
            RawForm(axum::body::Bytes::from_static(
                concat!(
                    "grant_type=authorization_code&client_id=client&",
                    "redirect_uri=http://127.0.0.1/callback&code=code&",
                    "code_verifier=dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk&",
                    "resource=https://skybackcraft.store/mcp"
                )
                .as_bytes(),
            )),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(grants.codes.contains_key("code"));
        assert!(grants.tokens.is_empty());
    }
}
