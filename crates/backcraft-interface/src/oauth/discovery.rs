//! RFC 9728 protected-resource and RFC 8414 authorization-server metadata.

use super::OAuthState;
use super::permissions::SCOPE;
use super::wire::json_response;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;

impl OAuthState {
    fn supported_scopes(&self) -> Vec<&'static str> {
        if self.inner.consent_policy.supports_trading_scopes() {
            vec![SCOPE, "trading:read", "trading:control"]
        } else {
            vec![SCOPE]
        }
    }
}

pub(super) async fn protected_resource(State(state): State<OAuthState>) -> Response {
    json_response(
        StatusCode::OK,
        &serde_json::json!({
            "resource": state.inner.resource,
            "authorization_servers": [state.inner.public_url],
            "scopes_supported": state.supported_scopes(),
            "bearer_methods_supported": ["header"],
            "resource_name": "Sky Backcraft MCP"
        }),
    )
}

pub(super) async fn authorization_server(State(state): State<OAuthState>) -> Response {
    let issuer = &state.inner.public_url;
    json_response(
        StatusCode::OK,
        &serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "registration_endpoint": format!("{issuer}/register"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "scopes_supported": state.supported_scopes(),
            "authorization_response_iss_parameter_supported": true
        }),
    )
}
