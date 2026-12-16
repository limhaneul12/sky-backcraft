//! OAuth wire helpers: JSON and consent responses with their cache and framing
//! headers, the strict form codec and HTML escaping.

use super::grants::{GrantError, OWNER_AUTH_LOCKOUT_DURATION};
use axum::http::{StatusCode, header};
use axum::response::Response;
use serde::Serialize;
use std::collections::HashMap;

pub(super) fn oauth_error(status: StatusCode, error: &'static str) -> Response {
    json_response(status, &serde_json::json!({ "error": error }))
}

pub(super) fn oauth_error_with_retry_after(
    status: StatusCode,
    error: &'static str,
    retry_after_secs: u64,
) -> Response {
    let mut response = oauth_error(status, error);
    if let Ok(value) = axum::http::HeaderValue::from_str(&retry_after_secs.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

pub(super) fn grant_error_response(error: GrantError) -> Response {
    match error {
        GrantError::InvalidRequest => oauth_error(StatusCode::BAD_REQUEST, "invalid_request"),
        GrantError::AccessDenied => oauth_error(StatusCode::FORBIDDEN, "access_denied"),
        GrantError::InvalidGrant => oauth_error(StatusCode::BAD_REQUEST, "invalid_grant"),
        GrantError::InvalidScope => oauth_error(StatusCode::BAD_REQUEST, "invalid_scope"),
        GrantError::Capacity => {
            oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable")
        }
        GrantError::LockedOut => oauth_error_with_retry_after(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_requests",
            OWNER_AUTH_LOCKOUT_DURATION.as_secs(),
        ),
    }
}

pub(super) fn token_response(status: StatusCode, value: &impl Serialize) -> Response {
    let mut response = json_response(status, value);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response.headers_mut().insert(
        header::PRAGMA,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    response
}

pub(super) fn consent_response(body: String) -> Response {
    consent_response_with_status(StatusCode::OK, body)
}

pub(super) fn consent_response_with_status(status: StatusCode, body: String) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::PRAGMA, "no-cache")
        .header("x-frame-options", "DENY")
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "same-origin")
        .header(
            "content-security-policy",
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self' https: http:; frame-ancestors 'none'; base-uri 'none'",
        )
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| Response::new(axum::body::Body::empty()))
}

pub(super) fn json_response(status: StatusCode, value: &impl Serialize) -> Response {
    let body =
        serde_json::to_vec(&value).unwrap_or_else(|_| b"{\"error\":\"server_error\"}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-content-type-options", "nosniff")
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| Response::new(axum::body::Body::empty()))
}

pub(super) fn parse_form(input: &str) -> Result<HashMap<String, String>, ()> {
    let mut values = HashMap::new();
    for pair in input.split('&') {
        let (key, value) = pair.split_once('=').ok_or(())?;
        let key = percent_decode(key)?;
        let value = percent_decode(value)?;
        if values.insert(key, value).is_some() {
            return Err(());
        }
    }
    Ok(values)
}

fn percent_decode(input: &str) -> Result<String, ()> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => decoded.push(b' '),
            b'%' => {
                let pair = bytes
                    .get(index + 1..index + 3)
                    .filter(|pair| pair.iter().all(u8::is_ascii_hexdigit))
                    .ok_or(())?;
                let pair = std::str::from_utf8(pair).map_err(|_| ())?;
                decoded.push(u8::from_str_radix(pair, 16).map_err(|_| ())?);
                index += 2;
            }
            byte => decoded.push(byte),
        }
        index += 1;
    }
    String::from_utf8(decoded).map_err(|_| ())
}

pub(super) fn append_query(base: &str, values: &[(&str, &str)]) -> String {
    let separator = if base.contains('?') { '&' } else { '?' };
    let mut result = format!("{base}{separator}");
    for (index, (key, value)) in values.iter().enumerate() {
        if index > 0 {
            result.push('&');
        }
        result.push_str(key);
        result.push('=');
        result.push_str(&percent_encode(value));
    }
    result
}

pub(super) fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

pub(super) fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_parser_rejects_duplicates_and_bad_encoding() {
        assert_eq!(
            parse_form("state=a%2Bb")
                .ok()
                .and_then(|form| form.get("state").cloned())
                .as_deref(),
            Some("a+b")
        );
        assert!(parse_form("code=one&code=two").is_err());
        assert!(parse_form("code=%zz").is_err());
        // `from_str_radix` accepts a sign, so `%+f` once decoded to 0x0F.
        assert!(parse_form("code=%+f").is_err());
    }

    #[test]
    fn token_responses_forbid_storage() {
        let response = token_response(StatusCode::OK, &serde_json::json!({ "token": "secret" }));
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL),
            Some(&axum::http::HeaderValue::from_static("no-store"))
        );
        assert_eq!(
            response.headers().get(header::PRAGMA),
            Some(&axum::http::HeaderValue::from_static("no-cache"))
        );
    }

    #[test]
    fn consent_response_cannot_be_framed_or_cached() {
        let response = consent_response("<form></form>".into());
        assert_eq!(
            response.headers().get("x-frame-options"),
            Some(&axum::http::HeaderValue::from_static("DENY"))
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL),
            Some(&axum::http::HeaderValue::from_static("no-store"))
        );
        assert!(
            response
                .headers()
                .get("content-security-policy")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("frame-ancestors 'none'"))
        );
        assert_eq!(
            response.headers().get("x-content-type-options"),
            Some(&axum::http::HeaderValue::from_static("nosniff"))
        );
    }
}
