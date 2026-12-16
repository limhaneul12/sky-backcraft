//! Request gates: loopback Host/Origin allowlists, the desktop and CLI bearer gates,
//! desktop CORS and the public Host/Origin middleware.

use backcraft_interface::mcp;

pub(super) fn apply_cli_access_layer(
    router: axum::Router,
    cli_port: u16,
    expected_token: std::sync::Arc<str>,
) -> axum::Router {
    router.layer(axum::middleware::from_fn(
        move |request: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
            let expected_token = expected_token.clone();
            async move {
                // Like the desktop gate, a rejection writes no per-request log line,
                // so a local process without the token cannot flood the server log.
                match cli_request_rejection(request.headers(), cli_port, &expected_token) {
                    None => next.run(request).await,
                    Some(status) => axum::http::Response::builder()
                        .status(status)
                        .body(axum::body::Body::empty())
                        .unwrap_or_else(|_| axum::response::Response::default()),
                }
            }
        },
    ))
}

/// CLI gate: no browser Origin, loopback Host with this listener's port, and the
/// exact bearer token through the shared constant-time comparison.
fn cli_request_rejection(
    headers: &axum::http::HeaderMap,
    cli_port: u16,
    expected_token: &str,
) -> Option<axum::http::StatusCode> {
    if headers.contains_key(axum::http::header::ORIGIN) || !desktop_host_allowed(headers, cli_port)
    {
        return Some(axum::http::StatusCode::FORBIDDEN);
    }
    if !backcraft_interface::oauth::accepts_legacy_bearer(headers, expected_token) {
        return Some(axum::http::StatusCode::UNAUTHORIZED);
    }
    None
}

pub(super) fn apply_desktop_access_layer(
    router: axum::Router,
    desktop_port: u16,
    expected_token: String,
) -> axum::Router {
    router.layer(axum::middleware::from_fn(
        move |request: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
            let expected_token = expected_token.clone();
            async move { handle_desktop_gate(request, next, desktop_port, &expected_token).await }
        },
    ))
}

pub(super) fn apply_public_host_origin_and_desktop_gate(
    router: axum::Router,
    allowed_hosts: std::sync::Arc<[String]>,
    allowed_origins: std::sync::Arc<[String]>,
    port: u16,
    merged_desktop_token: Option<String>,
) -> axum::Router {
    let merged_desktop_token = merged_desktop_token.map(std::sync::Arc::<str>::from);
    router.layer(axum::middleware::from_fn(
        move |request: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
            let allowed_hosts = allowed_hosts.clone();
            let allowed_origins = allowed_origins.clone();
            let merged_desktop_token = merged_desktop_token.clone();
            async move {
                let path = request.uri().path();
                if path.starts_with("/desktop/") {
                    if let Some(expected_token) = merged_desktop_token.as_deref() {
                        return handle_desktop_gate(request, next, port, expected_token).await;
                    }
                    if !desktop_host_allowed(request.headers(), port) {
                        return axum::http::Response::builder()
                            .status(axum::http::StatusCode::FORBIDDEN)
                            .body(axum::body::Body::empty())
                            .unwrap_or_else(|_| axum::response::Response::default());
                    }
                }

                if public_host_origin_allowed(
                    request.method(),
                    path,
                    request.headers(),
                    &allowed_hosts,
                    &allowed_origins,
                ) {
                    next.run(request).await
                } else {
                    let host = request
                        .headers()
                        .get(axum::http::header::HOST)
                        .and_then(|value| value.to_str().ok());
                    let origin = request
                        .headers()
                        .get(axum::http::header::ORIGIN)
                        .and_then(|value| value.to_str().ok());
                    tracing::warn!(
                        event = "host_or_origin_rejected",
                        host = ?host,
                        origin = ?origin,
                        path = %path,
                        target = "backcraft::security"
                    );
                    axum::http::Response::builder()
                        .status(axum::http::StatusCode::FORBIDDEN)
                        .header(
                            axum::http::header::CONTENT_TYPE,
                            "text/plain; charset=utf-8",
                        )
                        .body(axum::body::Body::from(
                            "접근 거부: 허용되지 않은 Host 또는 Origin입니다.",
                        ))
                        .unwrap_or_else(|_| axum::response::Response::default())
                }
            }
        },
    ))
}

async fn handle_desktop_gate(
    request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
    desktop_port: u16,
    expected_token: &str,
) -> axum::response::Response {
    if request.method() == axum::http::Method::OPTIONS {
        return desktop_preflight_response(request.headers(), desktop_port);
    }
    if !desktop_host_allowed(request.headers(), desktop_port) {
        return axum::http::Response::builder()
            .status(axum::http::StatusCode::FORBIDDEN)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| axum::response::Response::default());
    }
    if !desktop_request_allowed(request.headers(), desktop_port, expected_token) {
        return axum::http::Response::builder()
            .status(axum::http::StatusCode::UNAUTHORIZED)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| axum::response::Response::default());
    }
    let allowed_origin = request
        .headers()
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    // The evidence the desktop exposure's operator approval requires.
    let mut request = request;
    request
        .extensions_mut()
        .insert(mcp::DesktopGateAttestation::after_gate_checks());
    let mut response = next.run(request).await;
    if let Some(origin) = allowed_origin {
        apply_desktop_cors_headers(&mut response, &origin);
    }
    response
}

fn authority_matches(candidate: &str, allowed: &str) -> bool {
    candidate == allowed
        || candidate.strip_suffix(":443").is_some_and(|h| h == allowed)
        || candidate.strip_suffix(":80").is_some_and(|h| h == allowed)
        || allowed.strip_suffix(":443").is_some_and(|h| h == candidate)
        || allowed.strip_suffix(":80").is_some_and(|h| h == candidate)
}

fn public_host_origin_allowed(
    method: &axum::http::Method,
    path: &str,
    headers: &axum::http::HeaderMap,
    allowed_hosts: &[String],
    allowed_origins: &[String],
) -> bool {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok());

    let host_ok = host.is_some_and(|h| {
        allowed_hosts
            .iter()
            .any(|allowed| authority_matches(h, allowed))
    });
    // Only GET /authorize is exempted from Origin matching (browser redirect from OAuth client).
    // POST /authorize/approve must match an allowed origin whenever Origin is present, except
    // when a browser privacy policy emits `Origin: null` on a verified `Sec-Fetch-Site: same-origin`
    // form submission (cross-site sandboxed iframes emit `Sec-Fetch-Site: cross-site` and are rejected).
    let is_oauth_authorize_get = *method == axum::http::Method::GET && path == "/authorize";
    let is_same_origin_null_form_post = *method == axum::http::Method::POST
        && path == "/authorize/approve"
        && headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
            == Some("same-origin");
    let origin_ok = origin.is_none_or(|orig| {
        is_oauth_authorize_get
            || (orig == "null" && is_same_origin_null_form_post)
            || allowed_origins
                .iter()
                .any(|allowed| authority_matches(orig, allowed))
    });
    host_ok && origin_ok
}

pub(super) fn desktop_allowed_hosts(port: u16) -> Vec<String> {
    vec![
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
}

pub(super) fn desktop_allowed_origins(port: u16) -> Vec<String> {
    vec![
        "tauri://localhost".to_owned(),
        "http://tauri.localhost".to_owned(),
        "http://localhost:5173".to_owned(),
        "http://127.0.0.1:5173".to_owned(),
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ]
}

fn desktop_host_allowed(headers: &axum::http::HeaderMap, port: u16) -> bool {
    headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| {
            desktop_allowed_hosts(port)
                .iter()
                .any(|allowed| allowed == host)
        })
}

fn desktop_origin_allowed(origin: &str, port: u16) -> bool {
    desktop_allowed_origins(port)
        .iter()
        .any(|allowed| allowed == origin)
}

fn desktop_request_allowed(
    headers: &axum::http::HeaderMap,
    port: u16,
    expected_token: &str,
) -> bool {
    if !desktop_host_allowed(headers, port) {
        return false;
    }
    let origin_ok = match headers.get(axum::http::header::ORIGIN) {
        None => true,
        Some(value) => value
            .to_str()
            .is_ok_and(|origin| desktop_origin_allowed(origin, port)),
    };
    origin_ok && backcraft_interface::oauth::accepts_legacy_bearer(headers, expected_token)
}

fn desktop_preflight_response(
    headers: &axum::http::HeaderMap,
    port: u16,
) -> axum::response::Response {
    if !desktop_host_allowed(headers, port) {
        return axum::http::Response::builder()
            .status(axum::http::StatusCode::FORBIDDEN)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| axum::response::Response::default());
    }
    let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .filter(|origin| desktop_origin_allowed(origin, port))
    else {
        return axum::http::Response::builder()
            .status(axum::http::StatusCode::FORBIDDEN)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| axum::response::Response::default());
    };
    let mut response = axum::http::Response::builder()
        .status(axum::http::StatusCode::NO_CONTENT)
        .header(
            axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, DELETE, OPTIONS",
        )
        .header(
            axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
            "Authorization, Content-Type, Accept, Cache-Control, Mcp-Session-Id, Last-Event-ID",
        )
        .header(axum::http::header::ACCESS_CONTROL_MAX_AGE, "600")
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| axum::response::Response::default());
    apply_desktop_cors_headers(&mut response, origin);
    response
}

fn apply_desktop_cors_headers(response: &mut axum::response::Response, origin: &str) {
    let headers = response.headers_mut();
    if let Ok(value) = axum::http::HeaderValue::from_str(origin) {
        headers.insert(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
    }
    headers.insert(
        axum::http::header::VARY,
        axum::http::HeaderValue::from_static("Origin"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_EXPOSE_HEADERS,
        axum::http::HeaderValue::from_static("Mcp-Session-Id, X-Request-Id"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_access_requires_exact_token_loopback_host_and_allowed_origin()
    -> Result<(), Box<dyn std::error::Error>> {
        let token = "a".repeat(64);

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_static("127.0.0.1:8130"),
        );
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}"))?,
        );
        // Absent Origin is allowed.
        assert!(desktop_request_allowed(&headers, 8130, &token));

        // Tauri webview, Vite dev, and exact desktop loopback origins are allowed with valid Bearer.
        for allowed_origin in [
            "tauri://localhost",
            "http://tauri.localhost",
            "http://localhost:5173",
            "http://127.0.0.1:5173",
            "http://127.0.0.1:8130",
            "http://localhost:8130",
        ] {
            headers.insert(
                axum::http::header::ORIGIN,
                axum::http::HeaderValue::from_str(allowed_origin)?,
            );
            assert!(
                desktop_request_allowed(&headers, 8130, &token),
                "expected allowed desktop origin {allowed_origin}"
            );
        }

        // Arbitrary web origins and mismatched local ports must be rejected.
        for denied_origin in [
            "https://evil.example",
            "http://127.0.0.1:9999",
            "http://localhost:9999",
            "null",
        ] {
            headers.insert(
                axum::http::header::ORIGIN,
                axum::http::HeaderValue::from_str(denied_origin)?,
            );
            assert!(
                !desktop_request_allowed(&headers, 8130, &token),
                "expected denied desktop origin {denied_origin}"
            );
        }

        headers.remove(axum::http::header::ORIGIN);
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_static("example.invalid:8130"),
        );
        assert!(!desktop_request_allowed(&headers, 8130, &token));
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_static("localhost:8130"),
        );
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_static("Bearer wrong"),
        );
        assert!(!desktop_request_allowed(&headers, 8130, &token));
        Ok(())
    }

    #[test]
    fn public_origin_middleware_exempts_only_get_authorize_and_guards_approve_post() {
        use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, header};
        let allowed_hosts = vec!["skybackcraft.store".to_owned(), "127.0.0.1:8130".to_owned()];
        let allowed_origins = vec![
            "https://skybackcraft.store".to_owned(),
            "http://127.0.0.1:8130".to_owned(),
        ];
        let check = |method: Method, path: &str, headers: &HeaderMap| {
            public_host_origin_allowed(&method, path, headers, &allowed_hosts, &allowed_origins)
        };

        let mut foreign = HeaderMap::new();
        foreign.insert(header::HOST, HeaderValue::from_static("skybackcraft.store"));
        foreign.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert!(check(Method::GET, "/authorize", &foreign));
        assert!(!check(Method::POST, "/authorize/approve", &foreign));
        assert!(!check(Method::POST, "/authorize", &foreign));

        let mut matching = HeaderMap::new();
        matching.insert(header::HOST, HeaderValue::from_static("skybackcraft.store"));
        matching.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://skybackcraft.store"),
        );
        assert!(check(Method::POST, "/authorize/approve", &matching));

        let mut absent = HeaderMap::new();
        absent.insert(header::HOST, HeaderValue::from_static("skybackcraft.store"));
        assert!(check(Method::POST, "/authorize/approve", &absent));

        let mut null_same_origin = HeaderMap::new();
        null_same_origin.insert(header::HOST, HeaderValue::from_static("skybackcraft.store"));
        null_same_origin.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!check(
            Method::POST,
            "/authorize/approve",
            &null_same_origin
        ));
        null_same_origin.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_static("cross-site"),
        );
        assert!(!check(
            Method::POST,
            "/authorize/approve",
            &null_same_origin
        ));
        null_same_origin.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_static("same-origin"),
        );
        assert!(check(Method::POST, "/authorize/approve", &null_same_origin));
    }

    #[test]
    fn cli_gate_requires_exact_token_loopback_port_host_and_no_origin()
    -> Result<(), Box<dyn std::error::Error>> {
        use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

        let token = "d".repeat(64);
        let request = |host: &str, authorization: Option<String>, origin: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(host)?);
            if let Some(value) = authorization {
                headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&value)?);
            }
            if let Some(value) = origin {
                headers.insert(header::ORIGIN, HeaderValue::from_str(value)?);
            }
            Ok::<_, axum::http::header::InvalidHeaderValue>(headers)
        };
        let bearer = || Some(format!("Bearer {token}"));
        for host in ["127.0.0.1:41000", "localhost:41000", "[::1]:41000"] {
            assert_eq!(
                cli_request_rejection(&request(host, bearer(), None)?, 41_000, &token),
                None
            );
        }
        for (authorization, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some("Bearer wrong".to_owned()), StatusCode::UNAUTHORIZED),
            (
                Some(format!("Bearer {}", "e".repeat(64))),
                StatusCode::UNAUTHORIZED,
            ),
            (Some(format!("Basic {token}")), StatusCode::UNAUTHORIZED),
        ] {
            assert_eq!(
                cli_request_rejection(
                    &request("127.0.0.1:41000", authorization, None)?,
                    41_000,
                    &token
                ),
                Some(expected)
            );
        }
        for host in [
            "127.0.0.1:41001",
            "127.0.0.1",
            "example.invalid:41000",
            "0.0.0.0:41000",
        ] {
            assert_eq!(
                cli_request_rejection(&request(host, bearer(), None)?, 41_000, &token),
                Some(StatusCode::FORBIDDEN),
                "{host}"
            );
        }
        // No Origin is acceptable on this endpoint, not even its own loopback origin.
        for origin in [
            "http://127.0.0.1:41000",
            "tauri://localhost",
            "null",
            "https://evil.example",
        ] {
            assert_eq!(
                cli_request_rejection(
                    &request("127.0.0.1:41000", bearer(), Some(origin))?,
                    41_000,
                    &token
                ),
                Some(StatusCode::FORBIDDEN),
                "{origin}"
            );
        }
        Ok(())
    }
}
