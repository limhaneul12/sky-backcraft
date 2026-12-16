//! Trust-boundary syntax checks: the HTTPS issuer origin, exact redirect URIs and
//! the base64url and PKCE verifier alphabets.

use axum::http::Uri;

pub(super) fn parse_public_origin(value: &str) -> Option<String> {
    let uri = value.parse::<Uri>().ok()?;
    if uri.scheme_str() != Some("https") || uri.query().is_some() || uri.path() != "/" {
        return None;
    }
    let authority = uri.authority()?;
    valid_authority(authority).then(|| authority.as_str().to_owned())
}

pub(super) fn valid_redirect_uri(value: &str) -> bool {
    if value
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        || value.contains('#')
    {
        return false;
    }
    let Ok(uri) = value.parse::<Uri>() else {
        return false;
    };
    let Some(authority) = uri
        .authority()
        .filter(|authority| valid_authority(authority))
    else {
        return false;
    };
    match uri.scheme_str() {
        Some("https") => true,
        Some("http") => matches!(authority.host(), "localhost" | "127.0.0.1" | "[::1]"),
        _ => false,
    }
}

fn valid_authority(authority: &axum::http::uri::Authority) -> bool {
    let has_port_suffix = authority.as_str().len() != authority.host().len();
    !authority.host().is_empty()
        && !authority.as_str().contains('@')
        && (!has_port_suffix || authority.port_u16().is_some_and(|port| port != 0))
}

pub(super) fn is_base64url_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

pub(super) fn is_pkce_verifier_byte(byte: u8) -> bool {
    is_base64url_byte(byte) || matches!(byte, b'.' | b'~')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::OAuthState;

    #[test]
    fn public_and_redirect_urls_fail_closed() {
        let state = OAuthState::new(
            "https://skybackcraft.store:8443",
            "owner-code-123456".into(),
        )
        .unwrap_or_else(|error| unreachable!("valid test state: {error}"));
        assert_eq!(state.public_host(), "skybackcraft.store:8443");
        assert!(OAuthState::new("http://skybackcraft.store", "owner-code-123456".into()).is_err());
        assert!(
            OAuthState::new(
                "https://skybackcraft.store:not-a-port",
                "owner-code-123456".into()
            )
            .is_err()
        );
        assert!(valid_redirect_uri(
            "https://chatgpt.com/connector/oauth/callback"
        ));
        assert!(valid_redirect_uri("http://127.0.0.1:49152/callback"));
        assert!(!valid_redirect_uri("http://example.com/callback"));
        assert!(!valid_redirect_uri("http://localhost.evil/callback"));
        assert!(!valid_redirect_uri("https://"));
        assert!(!valid_redirect_uri("https://user@example.com/callback"));
        assert!(!valid_redirect_uri(
            "https://example.com/callback\r\nX-Injected: value"
        ));
        assert!(!valid_redirect_uri("https://example.com/callback#fragment"));
    }
}
