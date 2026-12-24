//! Loopback bearer authentication and role enforcement for local MCP trading access.

use axum::http::{HeaderMap, header};
use sha2::{Digest as _, Sha256};
use std::sync::Arc;

/// Role granted to a local loopback MCP caller authenticated via `.mcp-endpoint.json`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalTradingRole {
    Read,
    Control,
}

impl LocalTradingRole {
    #[must_use]
    pub const fn can_read_trading(self) -> bool {
        true
    }

    #[must_use]
    pub const fn can_control_trading(self) -> bool {
        matches!(self, Self::Control)
    }

    #[must_use]
    pub const fn cli_name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Control => "control",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Read => "This operation requires the local trading read role.",
            Self::Control => "This operation requires the local trading control role.",
        }
    }
}

/// Process-local pair of loopback bearer tokens for read vs. control MCP roles.
/// Intentionally omits `Debug` to prevent accidental token logging.
#[derive(Clone)]
pub struct LocalTradingTokens {
    read_token: Arc<str>,
    control_token: Arc<str>,
}

impl LocalTradingTokens {
    /// Construct a validated token pair from two distinct 64-character lowercase hex tokens.
    ///
    /// # Errors
    /// Returns a reason when either token is not 64 lowercase hex characters or both tokens match.
    pub fn new(read_token: String, control_token: String) -> Result<Self, String> {
        if !is_valid_hex_token(&read_token) {
            return Err("read_token must be 64 lowercase hex characters".into());
        }
        if !is_valid_hex_token(&control_token) {
            return Err("control_token must be 64 lowercase hex characters".into());
        }
        if constant_time_eq(read_token.as_bytes(), control_token.as_bytes()) {
            return Err("read_token and control_token must be distinct".into());
        }
        Ok(Self {
            read_token: Arc::from(read_token),
            control_token: Arc::from(control_token),
        })
    }

    /// Authenticate request headers against both tokens in constant time without short-circuiting.
    #[must_use]
    pub fn authenticate_headers(&self, headers: &HeaderMap) -> Option<LocalTradingRole> {
        let token = bearer_token(headers)?;
        let bytes = token.as_bytes();
        let is_read = constant_time_eq(bytes, self.read_token.as_bytes());
        let is_control = constant_time_eq(bytes, self.control_token.as_bytes());
        if is_control {
            Some(LocalTradingRole::Control)
        } else if is_read {
            Some(LocalTradingRole::Read)
        } else {
            None
        }
    }
}

/// Returns `true` when `token` is 64 lowercase ASCII hexadecimal characters.
#[must_use]
pub fn is_valid_hex_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validate a single expected bearer token from `Authorization: Bearer <token>` in constant time.
#[must_use]
pub fn accepts_bearer(headers: &HeaderMap, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    bearer_token(headers)
        .is_some_and(|present| constant_time_eq(present.as_bytes(), expected.as_bytes()))
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() {
        return None;
    }
    Some(token)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let left_digest = Sha256::digest(left);
    let right_digest = Sha256::digest(right);
    let mut difference = u8::from(left.len() != right.len());
    for (left_byte, right_byte) in left_digest.iter().zip(right_digest.iter()) {
        difference |= std::hint::black_box(*left_byte ^ *right_byte);
    }
    std::hint::black_box(difference) == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn auth_headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(value).expect("valid header"),
        );
        headers
    }

    #[test]
    fn accepts_bearer_enforces_scheme_non_empty_and_constant_time_equality() {
        assert!(accepts_bearer(&auth_headers("Bearer secret-1"), "secret-1"));
        assert!(accepts_bearer(&auth_headers("bearer secret-1"), "secret-1"));
        assert!(!accepts_bearer(&auth_headers("Basic secret-1"), "secret-1"));
        assert!(!accepts_bearer(&auth_headers("Bearer "), "secret-1"));
        assert!(!accepts_bearer(
            &auth_headers("Bearer secret-2"),
            "secret-1"
        ));
        assert!(!accepts_bearer(&auth_headers("Bearer secret-1"), ""));
        assert!(!accepts_bearer(&HeaderMap::new(), "secret-1"));
    }

    #[test]
    fn local_trading_tokens_validate_format_distinctness_and_roles() {
        let read = "a".repeat(64);
        let control = "b".repeat(64);
        assert!(LocalTradingTokens::new("short".into(), control.clone()).is_err());
        assert!(LocalTradingTokens::new("A".repeat(64), control.clone()).is_err());
        assert!(LocalTradingTokens::new(read.clone(), read.clone()).is_err());

        let tokens = LocalTradingTokens::new(read.clone(), control.clone()).expect("valid tokens");
        assert_eq!(
            tokens.authenticate_headers(&auth_headers(&format!("Bearer {read}"))),
            Some(LocalTradingRole::Read)
        );
        assert_eq!(
            tokens.authenticate_headers(&auth_headers(&format!("Bearer {control}"))),
            Some(LocalTradingRole::Control)
        );
        assert_eq!(
            tokens.authenticate_headers(&auth_headers(&format!("Bearer {}", "c".repeat(64)))),
            None
        );
        assert!(LocalTradingRole::Read.can_read_trading());
        assert!(!LocalTradingRole::Read.can_control_trading());
        assert!(LocalTradingRole::Control.can_read_trading());
        assert!(LocalTradingRole::Control.can_control_trading());
    }
}
