//! Resource-server bearer authentication and its RFC 6750 diagnostics.

use super::OAuthState;
use super::grants::Grants;
use super::permissions::OAuthPermissions;
use super::secrets::{constant_time_eq, token_sha256_hex};
use axum::http::{HeaderMap, header};
use std::time::Instant;

impl OAuthState {
    #[must_use]
    pub fn permissions_for_headers(&self, headers: &HeaderMap) -> Option<OAuthPermissions> {
        let token = bearer_token(headers)?;
        let mut grants = self.inner.grants.lock().ok()?;
        grants.valid_access_permissions(token, &self.inner.resource, Instant::now())
    }

    /// Inspect request headers and authenticate bearer credentials with RFC 6750 diagnostics.
    ///
    /// # Errors
    ///
    /// Returns [`crate::contracts::McpDiagnosticError`] if the Authorization header is missing,
    /// malformed, or references an invalid or expired token.
    #[allow(clippy::result_large_err)]
    pub fn authenticate_request_headers(
        &self,
        headers: &HeaderMap,
    ) -> Result<OAuthPermissions, crate::contracts::McpDiagnosticError> {
        let _auth_header = match headers.get(axum::http::header::AUTHORIZATION) {
            Some(value) => match value.to_str() {
                Ok(v) => v,
                Err(_) => {
                    return Err(crate::contracts::McpDiagnosticError {
                        error_code: crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
                        rfc_error: "invalid_request".into(),
                        error_description: "Authorization header contains non-ASCII characters"
                            .into(),
                        remediation:
                            "Format Authorization header with standard ASCII: 'Bearer <token>'."
                                .into(),
                        retry_after_secs: None,
                        required_scope: None,
                    });
                }
            },
            None => {
                return Err(crate::contracts::McpDiagnosticError {
                    error_code: crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
                    rfc_error: "invalid_token".into(),
                    error_description: "Missing Authorization header".into(),
                    remediation: "Provide Authorization header with valid Bearer token: 'Authorization: Bearer <token>'.".into(),
                    retry_after_secs: None,
                    required_scope: Some("mcp".into()),
                });
            }
        };

        let Some(token) = bearer_token(headers) else {
            return Err(crate::contracts::McpDiagnosticError {
                error_code: crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
                rfc_error: "invalid_request".into(),
                error_description: "Authorization scheme must be Bearer".into(),
                remediation: "Prefix access token with 'Bearer ': 'Authorization: Bearer <token>'."
                    .into(),
                retry_after_secs: None,
                required_scope: None,
            });
        };

        let Ok(mut grants) = self.inner.grants.lock() else {
            return Err(crate::contracts::McpDiagnosticError {
                error_code: crate::contracts::McpDiagnosticErrorCode::ServerOutage,
                rfc_error: "temporarily_unavailable".into(),
                error_description: "OAuth grant store lock poisoned".into(),
                remediation: "Server internal concurrency error; retry with exponential backoff."
                    .into(),
                retry_after_secs: Some(5),
                required_scope: None,
            });
        };

        grants.check_access_token(token, &self.inner.resource, Instant::now())
    }
}

#[must_use]
pub fn accepts_legacy_bearer(headers: &HeaderMap, expected: &str) -> bool {
    bearer_token(headers)
        .is_some_and(|present| constant_time_eq(present.as_bytes(), expected.as_bytes()))
}

impl Grants {
    fn valid_access_permissions(
        &mut self,
        token: &str,
        resource: &str,
        now: Instant,
    ) -> Option<OAuthPermissions> {
        let token_key = token_sha256_hex(token);
        let access = self.tokens.get(&token_key)?;
        if access.resource == resource && access.expires_at > now {
            return Some(access.permissions);
        }
        self.tokens.remove(&token_key);
        None
    }

    #[allow(clippy::result_large_err)]
    fn check_access_token(
        &mut self,
        token: &str,
        resource: &str,
        now: Instant,
    ) -> Result<OAuthPermissions, crate::contracts::McpDiagnosticError> {
        let token_key = token_sha256_hex(token);
        let Some(access) = self.tokens.get(&token_key) else {
            return Err(crate::contracts::McpDiagnosticError {
                error_code: crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
                rfc_error: "invalid_token".into(),
                error_description: "Access token is unrecognized, revoked, or invalid".into(),
                remediation:
                    "Re-authenticate via OAuth authorization flow to obtain a valid access token."
                        .into(),
                retry_after_secs: None,
                required_scope: None,
            });
        };

        if access.resource != resource {
            return Err(crate::contracts::McpDiagnosticError {
                error_code: crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
                rfc_error: "invalid_token".into(),
                error_description: "Access token was issued for a different resource server".into(),
                remediation: "Request an access token specifically targeting this server resource."
                    .into(),
                retry_after_secs: None,
                required_scope: None,
            });
        }

        if access.expires_at <= now {
            self.tokens.remove(&token_key);
            return Err(crate::contracts::McpDiagnosticError {
                error_code: crate::contracts::McpDiagnosticErrorCode::TokenExpired,
                rfc_error: "invalid_token".into(),
                error_description: "Access token has expired".into(),
                remediation: "Exchange your refresh token via the OAuth /token endpoint to obtain a new access token.".into(),
                retry_after_secs: Some(0),
                required_scope: None,
            });
        }

        Ok(access.permissions)
    }
}

/// Convert diagnostic error into RFC 6750-compliant HTTP response with structured JSON body.
pub fn diagnostic_to_http_response(
    diagnostic: &crate::contracts::McpDiagnosticError,
    resource_metadata_url: &str,
) -> axum::response::Response {
    let is_missing = diagnostic.error_description.contains("Missing");
    let desc = &diagnostic.error_description;
    let rfc_err = &diagnostic.rfc_error;
    let (status, www_auth) = match diagnostic.error_code {
        crate::contracts::McpDiagnosticErrorCode::TokenExpired => (
            axum::http::StatusCode::UNAUTHORIZED,
            format!(
                "Bearer resource_metadata=\"{resource_metadata_url}\", error=\"invalid_token\", error_description=\"{desc}\""
            ),
        ),
        crate::contracts::McpDiagnosticErrorCode::AuthenticationFailed => {
            if is_missing {
                (
                    axum::http::StatusCode::UNAUTHORIZED,
                    format!("Bearer resource_metadata=\"{resource_metadata_url}\", scope=\"mcp\""),
                )
            } else {
                (
                    axum::http::StatusCode::UNAUTHORIZED,
                    format!(
                        "Bearer resource_metadata=\"{resource_metadata_url}\", error=\"{rfc_err}\", error_description=\"{desc}\""
                    ),
                )
            }
        }
        crate::contracts::McpDiagnosticErrorCode::InsufficientPermissions => {
            let scope_clause = diagnostic
                .required_scope
                .as_deref()
                .map_or(String::new(), |s| format!(", scope=\"{s}\""));
            (
                axum::http::StatusCode::FORBIDDEN,
                format!(
                    "Bearer resource_metadata=\"{resource_metadata_url}\", error=\"insufficient_scope\", error_description=\"{desc}\"{scope_clause}"
                ),
            )
        }
        crate::contracts::McpDiagnosticErrorCode::ServerOutage => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "Bearer resource_metadata=\"{resource_metadata_url}\", error=\"temporarily_unavailable\", error_description=\"{desc}\""
            ),
        ),
        crate::contracts::McpDiagnosticErrorCode::RateLimitExceeded { .. } => (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            format!(
                "Bearer resource_metadata=\"{}\", error=\"slow_down\", error_description=\"{}\"",
                resource_metadata_url, diagnostic.error_description
            ),
        ),
        crate::contracts::McpDiagnosticErrorCode::ToolMismatch
        | crate::contracts::McpDiagnosticErrorCode::ReconnectNeeded => (
            axum::http::StatusCode::BAD_REQUEST,
            format!(
                "Bearer resource_metadata=\"{}\", error=\"invalid_request\", error_description=\"{}\"",
                resource_metadata_url, diagnostic.error_description
            ),
        ),
    };

    let body_json = serde_json::to_string_pretty(diagnostic).unwrap_or_else(|_| "{}".to_string());
    let mut builder = axum::http::Response::builder()
        .status(status)
        .header(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )
        .header(axum::http::header::WWW_AUTHENTICATE, www_auth);

    if let Some(retry_after) = diagnostic.retry_after_secs {
        builder = builder.header(axum::http::header::RETRY_AFTER, retry_after.to_string());
    }

    builder
        .body(axum::body::Body::from(body_json))
        .unwrap_or_else(|_| axum::response::Response::default())
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests;
