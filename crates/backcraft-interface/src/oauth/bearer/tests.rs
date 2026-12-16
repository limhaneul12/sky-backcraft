use super::*;
use crate::oauth::grants::AccessToken;
use crate::oauth::test_fixtures::{test_access, test_client, test_pending};
use std::time::Duration;

#[test]
fn bearer_lookup_does_not_prune_unrelated_grants() {
    let now = Instant::now();
    let mut grants = Grants::default();
    grants.tokens.insert(
        token_sha256_hex("valid"),
        test_access("client", now + Duration::from_secs(1)),
    );
    grants.tokens.insert(
        token_sha256_hex("expired"),
        test_access(
            "client",
            now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
        ),
    );
    grants.pending.insert(
        "pending".into(),
        test_pending(
            "client",
            now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
        ),
    );

    assert!(
        grants
            .valid_access_permissions("valid", "https://skybackcraft.store/mcp", now)
            .is_some()
    );
    assert!(grants.pending.contains_key("pending"));
    assert!(
        grants
            .valid_access_permissions("expired", "https://skybackcraft.store/mcp", now)
            .is_none()
    );
    assert!(!grants.tokens.contains_key(&token_sha256_hex("expired")));
    assert!(grants.tokens.contains_key(&token_sha256_hex("valid")));
    assert!(!grants.tokens.contains_key("valid"));
}

#[tokio::test]
async fn diagnostic_to_http_response_expired_token_emits_rfc6750_401() {
    let diagnostic = crate::contracts::McpDiagnosticError {
        error_code: crate::contracts::McpDiagnosticErrorCode::TokenExpired,
        rfc_error: "invalid_token".into(),
        error_description: "Access token has expired".into(),
        remediation: "Exchange your refresh token via the OAuth /token endpoint to obtain a new access token.".into(),
        retry_after_secs: Some(0),
        required_scope: None,
    };
    let metadata_url = "https://skybackcraft.store/.well-known/oauth-protected-resource";

    let response = diagnostic_to_http_response(&diagnostic, metadata_url);

    // 1. HTTP Status Code 401 Unauthorized per RFC 6750 Section 3.1
    assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);

    // 2. Content-Type header
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );

    // 3. WWW-Authenticate header matching RFC 6750
    let auth_header = response
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .expect("WWW-Authenticate header must be present")
        .to_str()
        .expect("valid header string");

    assert!(auth_header.starts_with("Bearer "));
    assert!(
        auth_header.contains(
            "resource_metadata=\"https://skybackcraft.store/.well-known/oauth-protected-resource\""
        ),
        "must include resource_metadata attribute"
    );
    assert!(
        auth_header.contains("error=\"invalid_token\""),
        "must include RFC 6750 error=\"invalid_token\""
    );
    assert!(
        auth_header.contains("error_description=\"Access token has expired\""),
        "must include error_description attribute"
    );

    // 4. Retry-After header
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("0")
    );

    // 5. Response body matches structured McpDiagnosticError JSON
    let body_bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read response body");
    let parsed: crate::contracts::McpDiagnosticError = serde_json::from_slice(&body_bytes)
        .expect("response body must deserialize into McpDiagnosticError");
    assert_eq!(parsed, diagnostic);
}

#[tokio::test]
async fn diagnostic_to_http_response_insufficient_scope_emits_rfc6750_403() {
    let diagnostic = crate::contracts::McpDiagnosticError {
        error_code: crate::contracts::McpDiagnosticErrorCode::InsufficientPermissions,
        rfc_error: "insufficient_scope".into(),
        error_description:
            "INSUFFICIENT_SCOPE: Trading order execution requires 'trading:control' scope".into(),
        remediation: "Re-authorize with scope 'trading:control' via OAuth.".into(),
        retry_after_secs: None,
        required_scope: Some("trading:control".into()),
    };
    let metadata_url = "https://skybackcraft.store/.well-known/oauth-protected-resource";

    let response = diagnostic_to_http_response(&diagnostic, metadata_url);

    // 1. HTTP Status Code 403 Forbidden per RFC 6750 Section 3.1
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);

    // 2. Content-Type header
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );

    // 3. WWW-Authenticate header matching RFC 6750
    let auth_header = response
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .expect("WWW-Authenticate header must be present")
        .to_str()
        .expect("valid header string");

    assert!(auth_header.starts_with("Bearer "));
    assert!(
        auth_header.contains(
            "resource_metadata=\"https://skybackcraft.store/.well-known/oauth-protected-resource\""
        ),
        "must include resource_metadata attribute"
    );
    assert!(
        auth_header.contains("error=\"insufficient_scope\""),
        "must include RFC 6750 error=\"insufficient_scope\""
    );
    assert!(
        auth_header.contains("error_description=\"INSUFFICIENT_SCOPE: Trading order execution requires 'trading:control' scope\""),
        "must include error_description attribute"
    );
    assert!(
        auth_header.contains("scope=\"trading:control\""),
        "must include scope attribute when required_scope is provided"
    );

    // 4. Retry-After header absent
    assert!(
        response
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .is_none()
    );

    // 5. Response body matches structured McpDiagnosticError JSON
    let body_bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("read response body");
    let parsed: crate::contracts::McpDiagnosticError = serde_json::from_slice(&body_bytes)
        .expect("response body must deserialize into McpDiagnosticError");
    assert_eq!(parsed, diagnostic);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn diagnostic_to_http_response_auth_failed_and_server_outage_variants() {
    let metadata_url = "https://skybackcraft.store/.well-known/oauth-protected-resource";

    // 1. Missing Authorization header: AuthenticationFailed with "Missing" in description
    let missing_diag = crate::contracts::McpDiagnosticError {
        error_code: crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
        rfc_error: "invalid_token".into(),
        error_description: "Missing Authorization header".into(),
        remediation: "Provide Authorization header with valid Bearer token.".into(),
        retry_after_secs: None,
        required_scope: Some("mcp".into()),
    };
    let missing_resp = diagnostic_to_http_response(&missing_diag, metadata_url);
    assert_eq!(missing_resp.status(), axum::http::StatusCode::UNAUTHORIZED);
    let missing_auth = missing_resp
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(
        missing_auth,
        "Bearer resource_metadata=\"https://skybackcraft.store/.well-known/oauth-protected-resource\", scope=\"mcp\""
    );

    // 2. Invalid Token (not missing): AuthenticationFailed without "Missing" in description
    let invalid_diag = crate::contracts::McpDiagnosticError {
        error_code: crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
        rfc_error: "invalid_token".into(),
        error_description: "Access token is unrecognized, revoked, or invalid".into(),
        remediation: "Re-authenticate via OAuth authorization flow.".into(),
        retry_after_secs: None,
        required_scope: None,
    };
    let invalid_resp = diagnostic_to_http_response(&invalid_diag, metadata_url);
    assert_eq!(invalid_resp.status(), axum::http::StatusCode::UNAUTHORIZED);
    let invalid_auth = invalid_resp
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(invalid_auth.contains("error=\"invalid_token\""));
    assert!(
        invalid_auth
            .contains("error_description=\"Access token is unrecognized, revoked, or invalid\"")
    );

    // 3. Server Outage: 503 SERVICE_UNAVAILABLE
    let outage_diag = crate::contracts::McpDiagnosticError {
        error_code: crate::contracts::McpDiagnosticErrorCode::ServerOutage,
        rfc_error: "temporarily_unavailable".into(),
        error_description: "Service temporarily unavailable".into(),
        remediation: "Retry later.".into(),
        retry_after_secs: Some(15),
        required_scope: None,
    };
    let outage_resp = diagnostic_to_http_response(&outage_diag, metadata_url);
    assert_eq!(
        outage_resp.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    let outage_auth = outage_resp
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(outage_auth.contains("error=\"temporarily_unavailable\""));
    assert_eq!(
        outage_resp
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .unwrap()
            .to_str()
            .unwrap(),
        "15"
    );

    // 4. Rate Limit Exceeded: 429 TOO_MANY_REQUESTS
    let rate_diag = crate::contracts::McpDiagnosticError {
        error_code: crate::contracts::McpDiagnosticErrorCode::RateLimitExceeded {
            retry_after_secs: 60,
        },
        rfc_error: "slow_down".into(),
        error_description: "Too many requests".into(),
        remediation: "Back off requests.".into(),
        retry_after_secs: Some(60),
        required_scope: None,
    };
    let rate_resp = diagnostic_to_http_response(&rate_diag, metadata_url);
    assert_eq!(
        rate_resp.status(),
        axum::http::StatusCode::TOO_MANY_REQUESTS
    );
    let rate_auth = rate_resp
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(rate_auth.contains("error=\"slow_down\""));
    assert_eq!(
        rate_resp
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .unwrap()
            .to_str()
            .unwrap(),
        "60"
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn authenticate_request_headers_integrates_with_diagnostic_to_http_response() {
    let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
        .expect("valid OAuthState");
    let now = Instant::now();

    // Register test client and insert an expired access token
    {
        let mut grants = state.inner.grants.lock().expect("lock grants");
        grants.clients.insert("test-client".into(), test_client(0));
        grants.tokens.insert(
            token_sha256_hex("expired-test-token"),
            AccessToken {
                permissions: OAuthPermissions::Research,
                client_id: "test-client".into(),
                resource: state.inner.resource.clone(),
                expires_at: now
                    .checked_sub(Duration::from_secs(60))
                    .expect("valid subtraction"), // Expired 60s ago
            },
        );
    }

    // A. Missing Authorization Header -> 401 with scope="mcp"
    let empty_headers = axum::http::HeaderMap::new();
    let missing_err = state
        .authenticate_request_headers(&empty_headers)
        .expect_err("missing header must error");
    assert_eq!(
        missing_err.error_code,
        crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed
    );
    let missing_resp = diagnostic_to_http_response(&missing_err, &state.resource_metadata_url());
    assert_eq!(missing_resp.status(), axum::http::StatusCode::UNAUTHORIZED);
    let missing_auth = missing_resp
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(missing_auth.contains("scope=\"mcp\""));

    // B. Expired Bearer Token -> 401 with error="invalid_token"
    let mut expired_headers = axum::http::HeaderMap::new();
    expired_headers.insert(
        axum::http::header::AUTHORIZATION,
        "Bearer expired-test-token".parse().unwrap(),
    );
    let expired_err = state
        .authenticate_request_headers(&expired_headers)
        .expect_err("expired token must error");
    assert_eq!(
        expired_err.error_code,
        crate::contracts::McpDiagnosticErrorCode::TokenExpired
    );
    let expired_resp = diagnostic_to_http_response(&expired_err, &state.resource_metadata_url());
    assert_eq!(expired_resp.status(), axum::http::StatusCode::UNAUTHORIZED);
    let expired_auth = expired_resp
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(expired_auth.contains("error=\"invalid_token\""));
    assert!(expired_auth.contains("error_description=\"Access token has expired\""));

    // C. Non-existent Token -> 401 with error="invalid_token"
    let mut invalid_headers = axum::http::HeaderMap::new();
    invalid_headers.insert(
        axum::http::header::AUTHORIZATION,
        "Bearer non-existent-token".parse().unwrap(),
    );
    let invalid_err = state
        .authenticate_request_headers(&invalid_headers)
        .expect_err("non-existent token must error");
    assert_eq!(
        invalid_err.error_code,
        crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed
    );
    let invalid_resp = diagnostic_to_http_response(&invalid_err, &state.resource_metadata_url());
    assert_eq!(invalid_resp.status(), axum::http::StatusCode::UNAUTHORIZED);
    let invalid_auth = invalid_resp
        .headers()
        .get(axum::http::header::WWW_AUTHENTICATE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(invalid_auth.contains("error=\"invalid_token\""));
    assert!(invalid_auth.contains("Access token is unrecognized, revoked, or invalid"));

    // D. Valid Token -> Returns Ok(OAuthPermissions)
    let valid_token = "valid-test-token";
    {
        let mut grants = state.inner.grants.lock().expect("lock grants");
        grants.tokens.insert(
            token_sha256_hex(valid_token),
            AccessToken {
                permissions: OAuthPermissions::TradingRead,
                client_id: "test-client".into(),
                resource: state.inner.resource.clone(),
                expires_at: now + Duration::from_secs(3600),
            },
        );
    }
    let mut valid_headers = axum::http::HeaderMap::new();
    valid_headers.insert(
        axum::http::header::AUTHORIZATION,
        format!("Bearer {valid_token}").parse().unwrap(),
    );
    let permissions = state
        .authenticate_request_headers(&valid_headers)
        .expect("valid token must authenticate");
    assert_eq!(permissions, OAuthPermissions::TradingRead);
}
