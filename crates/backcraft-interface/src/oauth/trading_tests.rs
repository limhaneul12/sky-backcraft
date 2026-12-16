use super::grants::{
    AccessToken, AuthorizationCode, Client, MAX_CLIENTS, MAX_PENDING_APPROVALS,
    MAX_PENDING_APPROVALS_PER_CLIENT, REFRESH_TOKEN_TTL, TOKEN_TTL,
};
use super::live_order_gate::consent_live_order_request_id;
use super::secrets::{random_token, token_sha256_hex};
use super::wire::{parse_form, percent_encode};
use super::*;
use axum::extract::{RawForm, State};
use axum::http::StatusCode;
use backcraft_upbit::upbit::live_order_control::{LiveOrderControlAction, LiveOrderControlRequest};
use std::time::{Duration, Instant};

const PUBLIC_URL: &str = "https://skybackcraft.store";
const REDIRECT_URI: &str = "http://127.0.0.1/callback";
const OWNER_CODE: &str = "owner-approval-code-123456";
const PKCE_VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const PKCE_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const CHATGPT_CLIENT_ID: &str = "8F0StuL0EU12ERL2cVoTZW0ZrvGYB0MJ";
const CHATGPT_CALLBACK: &str = "https://chatgpt.com/connector_platform_oauth_redirect";

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn test_error(message: impl Into<String>) -> std::io::Error {
    std::io::Error::other(message.into())
}

struct OAuthTempRoot(std::path::PathBuf);

impl OAuthTempRoot {
    fn new() -> TestResult<Self> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-oauth-control-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for OAuthTempRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

fn enabled_state() -> TestResult<OAuthState> {
    OAuthState::new_with_trading_scopes(PUBLIC_URL, OWNER_CODE.into())
        .map_err(|error| test_error(error).into())
}

fn full_trading_state() -> TestResult<OAuthState> {
    OAuthState::new_with_full_trading_on_consent(PUBLIC_URL, OWNER_CODE.into())
        .map_err(|error| test_error(error).into())
}

fn chatgpt_client_registry(issuer: &str) -> OAuthClientRegistryConfig {
    OAuthClientRegistryConfig {
        issuer: issuer.into(),
        clients: vec![OAuthClientConfig {
            client_id: CHATGPT_CLIENT_ID.into(),
            redirect_uris: vec![CHATGPT_CALLBACK.into()],
            client_name: "ChatGPT".into(),
        }],
    }
}

fn add_test_client(state: &OAuthState, client_id: &str) {
    let mut grants = state
        .inner
        .grants
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let registration_order = grants.next_registration_order;
    grants.next_registration_order = registration_order.saturating_add(1);
    grants.clients.insert(
        client_id.into(),
        Client {
            redirect_uris: vec![REDIRECT_URI.into()],
            display_name: "OAuth scope test".into(),
            registration_order,
            pinned: false,
        },
    );
}

fn encoded_scope(permissions: OAuthPermissions) -> &'static str {
    match permissions {
        OAuthPermissions::Research => "mcp",
        OAuthPermissions::TradingRead => "mcp%20trading%3Aread",
        OAuthPermissions::TradingControl => "mcp%20trading%3Aread%20trading%3Acontrol",
    }
}

fn authorization_query(client_id: &str, state: &str, encoded_scope: &str) -> String {
    authorization_query_with_redirect(client_id, REDIRECT_URI, state, encoded_scope)
}

fn authorization_query_with_redirect(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    encoded_scope: &str,
) -> String {
    format!(
        "client_id={}&redirect_uri={}&state={}&response_type=code&resource=https%3A%2F%2Fskybackcraft.store%2Fmcp&code_challenge={PKCE_CHALLENGE}&code_challenge_method=S256&scope={encoded_scope}",
        percent_encode(client_id),
        percent_encode(redirect_uri),
        percent_encode(state),
    )
}

fn authorization_query_without_scope(client_id: &str, redirect_uri: &str, state: &str) -> String {
    format!(
        "client_id={}&redirect_uri={}&state={}&response_type=code&resource=https%3A%2F%2Fskybackcraft.store%2Fmcp&code_challenge={PKCE_CHALLENGE}&code_challenge_method=S256",
        percent_encode(client_id),
        percent_encode(redirect_uri),
        percent_encode(state),
    )
}

async fn response_text(response: axum::response::Response) -> TestResult<String> {
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
    Ok(String::from_utf8(bytes.to_vec())?)
}

async fn response_json(response: axum::response::Response) -> TestResult<serde_json::Value> {
    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn authorization_code_form(code: &str, client_id: &str) -> String {
    authorization_code_form_with_redirect(code, client_id, REDIRECT_URI)
}

fn authorization_code_form_with_redirect(
    code: &str,
    client_id: &str,
    redirect_uri: &str,
) -> String {
    authorization_code_form_with_verifier(code, client_id, redirect_uri, PKCE_VERIFIER)
}

fn authorization_code_form_with_verifier(
    code: &str,
    client_id: &str,
    redirect_uri: &str,
    verifier: &str,
) -> String {
    format!(
        "grant_type=authorization_code&code={}&client_id={}&redirect_uri={}&code_verifier={}&resource=https%3A%2F%2Fskybackcraft.store%2Fmcp",
        percent_encode(code),
        percent_encode(client_id),
        percent_encode(redirect_uri),
        percent_encode(verifier),
    )
}

fn refresh_form(refresh_token: &str, client_id: &str, encoded_scope: Option<&str>) -> String {
    let scope = encoded_scope.map_or_else(String::new, |scope| format!("&scope={scope}"));
    format!(
        "grant_type=refresh_token&refresh_token={refresh_token}&client_id={client_id}&resource=https%3A%2F%2Fskybackcraft.store%2Fmcp{scope}"
    )
}

fn bearer_headers(token: &str) -> TestResult<axum::http::HeaderMap> {
    let mut headers = axum::http::HeaderMap::new();
    let authorization = format!("Bearer {token}").parse::<axum::http::HeaderValue>()?;
    headers.insert(axum::http::header::AUTHORIZATION, authorization);
    Ok(headers)
}

fn response_string<'a>(body: &'a serde_json::Value, name: &str) -> TestResult<&'a str> {
    let value = body
        .get(name)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| test_error(format!("OAuth JSON response has string field {name}")))?;
    Ok(value)
}

async fn automation_session_count(
    database: &backcraft_storage::storage::owner::DatabaseHandle,
) -> TestResult<u64> {
    Ok(database
        .call("oauth_managed_consent_session_count", |store| {
            store
                .automation_list_sessions_with_policy(
                    0,
                    1,
                    crate::contracts::UtcTimestamp::now(),
                    backcraft_upbit::upbit::execution::LiveExecutionPolicy::Disabled,
                )
                .map(|page| page.total_count)
        })
        .await?)
}

async fn approve_authorization(
    state: &OAuthState,
    client_id: &str,
    state_param: &str,
    permissions: OAuthPermissions,
) -> TestResult<String> {
    approve_authorization_with_redirect(state, client_id, REDIRECT_URI, state_param, permissions)
        .await
}

async fn approve_authorization_with_redirect(
    state: &OAuthState,
    client_id: &str,
    redirect_uri: &str,
    state_param: &str,
    permissions: OAuthPermissions,
) -> TestResult<String> {
    approve_authorization_with_optional_scope(
        state,
        client_id,
        redirect_uri,
        state_param,
        Some(permissions),
    )
    .await
}

async fn approve_authorization_with_optional_scope(
    state: &OAuthState,
    client_id: &str,
    redirect_uri: &str,
    state_param: &str,
    permissions: Option<OAuthPermissions>,
) -> TestResult<String> {
    let query = permissions.map_or_else(
        || authorization_query_without_scope(client_id, redirect_uri, state_param),
        |permissions| {
            authorization_query_with_redirect(
                client_id,
                redirect_uri,
                state_param,
                encoded_scope(permissions),
            )
        },
    );
    let consent = authorize(
        axum::extract::State(state.clone()),
        axum::extract::RawQuery(Some(query)),
    )
    .await;
    assert_eq!(consent.status(), axum::http::StatusCode::OK);

    let (flow_id, csrf) = {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        grants
            .pending
            .iter()
            .find(|(_, pending)| pending.state == state_param)
            .map(|(flow_id, pending)| (flow_id.clone(), pending.csrf.clone()))
            .ok_or_else(|| test_error(format!("authorization created {state_param}")))?
    };
    let approval = approve(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(format!(
            "flow_id={flow_id}&csrf={csrf}&owner_code={OWNER_CODE}"
        ))),
    )
    .await;
    assert!(approval.status().is_redirection());
    let location = approval
        .headers()
        .get(axum::http::header::LOCATION)
        .ok_or_else(|| test_error("owner approval redirects to the registered callback"))?
        .to_str()?;
    let (_, redirect_query) = location
        .split_once('?')
        .ok_or_else(|| test_error("approval redirect includes the authorization code"))?;
    let mut redirect_params =
        parse_form(redirect_query).map_err(|()| test_error("approval redirect query is valid"))?;
    let code = redirect_params
        .remove("code")
        .ok_or_else(|| test_error("approval redirect contains the one-use code"))?;
    Ok(code)
}

#[test]
fn scope_parsing_requires_research_and_read_before_control() {
    use OAuthPermissions::{Research, TradingControl, TradingRead};

    assert_eq!(OAuthPermissions::parse(None, false), Some(Research));
    assert_eq!(OAuthPermissions::parse(None, true), Some(Research));
    assert_eq!(OAuthPermissions::parse(Some("mcp"), true), Some(Research));
    assert_eq!(
        OAuthPermissions::parse(Some("mcp trading:read"), true),
        Some(TradingRead)
    );
    assert_eq!(
        OAuthPermissions::parse(Some("mcp trading:read trading:control"), true),
        Some(TradingControl)
    );

    assert_eq!(OAuthPermissions::parse(Some("trading:read"), true), None);
    assert_eq!(
        OAuthPermissions::parse(Some("trading:read trading:control"), true),
        None
    );
    assert_eq!(
        OAuthPermissions::parse(Some("mcp trading:control"), true),
        None
    );
    assert_eq!(
        OAuthPermissions::parse(Some("mcp future:scope"), true),
        None
    );
    assert_eq!(
        OAuthPermissions::parse(Some("mcp trading:read"), false),
        None
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one restart journey covers client restore, owner consent, PKCE, and ephemeral grants"
)]
async fn operator_registered_client_survives_restart_without_persisting_grants() -> TestResult {
    let configuration = chatgpt_client_registry(PUBLIC_URL);
    let before_restart = enabled_state()?
        .with_pre_registered_clients(configuration.clone())
        .map_err(test_error)?;
    drop(before_restart);

    let restarted = enabled_state()?
        .with_pre_registered_clients(configuration.clone())
        .map_err(test_error)?;
    let known_client = authorize(
        axum::extract::State(restarted.clone()),
        axum::extract::RawQuery(Some(authorization_query_without_scope(
            CHATGPT_CLIENT_ID,
            CHATGPT_CALLBACK,
            "known-client-default-scope",
        ))),
    )
    .await;
    assert_eq!(known_client.status(), axum::http::StatusCode::OK);
    let consent = response_text(known_client).await?;
    assert!(consent.contains("ChatGPT"));
    assert!(consent.contains(CHATGPT_CALLBACK));
    {
        let grants = restarted
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let client = grants
            .clients
            .get(CHATGPT_CLIENT_ID)
            .ok_or_else(|| test_error("configured client survived restart"))?;
        assert!(client.pinned);
        let pending = grants
            .pending
            .values()
            .find(|pending| pending.state == "known-client-default-scope")
            .ok_or_else(|| test_error("known client created an owner-consent flow"))?;
        assert_eq!(pending.permissions, OAuthPermissions::Research);
        assert!(grants.codes.is_empty());
        assert!(grants.tokens.is_empty());
        assert!(grants.refresh_tokens.is_empty());
    }

    let unknown = authorize(
        axum::extract::State(restarted.clone()),
        axum::extract::RawQuery(Some(authorization_query_with_redirect(
            "unknown-chat-client",
            CHATGPT_CALLBACK,
            "unknown-client",
            encoded_scope(OAuthPermissions::Research),
        ))),
    )
    .await;
    assert_eq!(unknown.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(
        response_string(&response_json(unknown).await?, "error")?,
        "unauthorized_client"
    );

    let changed_callback = authorize(
        axum::extract::State(restarted.clone()),
        axum::extract::RawQuery(Some(authorization_query_with_redirect(
            CHATGPT_CLIENT_ID,
            "https://chatgpt.com/changed-callback",
            "changed-callback",
            encoded_scope(OAuthPermissions::Research),
        ))),
    )
    .await;
    assert_eq!(
        changed_callback.status(),
        axum::http::StatusCode::BAD_REQUEST
    );
    assert_eq!(
        response_string(&response_json(changed_callback).await?, "error")?,
        "invalid_request"
    );

    let code = approve_authorization_with_redirect(
        &restarted,
        CHATGPT_CLIENT_ID,
        CHATGPT_CALLBACK,
        "owner-approved-default-research",
        OAuthPermissions::Research,
    )
    .await?;
    let issued = token(
        axum::extract::State(restarted.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_redirect(&code, CHATGPT_CLIENT_ID, CHATGPT_CALLBACK),
        )),
    )
    .await;
    assert_eq!(issued.status(), axum::http::StatusCode::OK);
    let issued = response_json(issued).await?;
    assert_eq!(response_string(&issued, "scope")?, "mcp");
    let headers = bearer_headers(response_string(&issued, "access_token")?)?;
    assert_eq!(
        restarted.permissions_for_headers(&headers),
        Some(OAuthPermissions::Research)
    );

    let next_restart = enabled_state()?
        .with_pre_registered_clients(configuration)
        .map_err(test_error)?;
    assert_eq!(next_restart.permissions_for_headers(&headers), None);
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one OAuth restart journey verifies durable DCR identity and ephemeral consent state"
)]
async fn dynamically_registered_client_survives_database_owner_restart() -> TestResult {
    let root = OAuthTempRoot::new()?;
    let first_owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let first_state = enabled_state()?
        .with_persistent_clients(first_owner.handle())
        .await?;
    let registration = register(
        axum::extract::State(first_state.clone()),
        serde_json::json!({
            "redirect_uris": [CHATGPT_CALLBACK],
            "client_name": format!("{}Reconnect test client", " ".repeat(120))
        })
        .to_string(),
    )
    .await;
    assert_eq!(registration.status(), axum::http::StatusCode::CREATED);
    let registration = response_json(registration).await?;
    let client_id = response_string(&registration, "client_id")?.to_owned();
    assert_eq!(
        registration
            .get("redirect_uris")
            .and_then(serde_json::Value::as_array)
            .and_then(|uris| uris.first())
            .and_then(serde_json::Value::as_str),
        Some(CHATGPT_CALLBACK)
    );

    let first_consent = authorize(
        axum::extract::State(first_state.clone()),
        axum::extract::RawQuery(Some(authorization_query_with_redirect(
            &client_id,
            CHATGPT_CALLBACK,
            "before-restart-flow",
            encoded_scope(OAuthPermissions::Research),
        ))),
    )
    .await;
    assert_eq!(first_consent.status(), axum::http::StatusCode::OK);
    assert!(
        response_text(first_consent)
            .await?
            .contains("Reconnect test client")
    );
    {
        let mut grants = first_state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let expires_at = std::time::Instant::now() + TOKEN_TTL;
        grants.codes.insert(
            "ephemeral-code-before-restart".into(),
            AuthorizationCode {
                permissions: OAuthPermissions::Research,
                client_id: client_id.clone(),
                redirect_uri: CHATGPT_CALLBACK.into(),
                resource: first_state.inner.resource.clone(),
                code_challenge: PKCE_CHALLENGE.into(),
                expires_at,
            },
        );
        grants.tokens.insert(
            "ephemeral-access-before-restart".into(),
            AccessToken {
                permissions: OAuthPermissions::Research,
                client_id: client_id.clone(),
                resource: first_state.inner.resource.clone(),
                expires_at,
            },
        );
        grants.refresh_tokens.insert(
            "ephemeral-refresh-before-restart".into(),
            AccessToken {
                permissions: OAuthPermissions::Research,
                client_id: client_id.clone(),
                resource: first_state.inner.resource.clone(),
                expires_at: std::time::Instant::now() + REFRESH_TOKEN_TTL,
            },
        );
    }

    drop(first_state);
    first_owner.shutdown()?;

    let second_owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let restarted = enabled_state()?
        .with_persistent_clients(second_owner.handle())
        .await?;
    {
        let grants = restarted
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let client = grants
            .clients
            .get(&client_id)
            .ok_or_else(|| test_error("DCR client survived database owner restart"))?;
        assert_eq!(client.redirect_uris, [CHATGPT_CALLBACK]);
        assert_eq!(client.display_name, "Reconnect test client");
        assert!(!client.pinned);
        assert!(grants.pending.is_empty());
        assert!(grants.codes.is_empty());
        assert!(grants.tokens.is_empty());
        assert!(grants.refresh_tokens.is_empty());
    }

    let mut fresh_flow_ids = std::collections::HashSet::new();
    for state_param in ["after-restart-flow-1", "after-restart-flow-2"] {
        let consent = authorize(
            axum::extract::State(restarted.clone()),
            axum::extract::RawQuery(Some(authorization_query_with_redirect(
                &client_id,
                CHATGPT_CALLBACK,
                state_param,
                encoded_scope(OAuthPermissions::Research),
            ))),
        )
        .await;
        assert_eq!(consent.status(), axum::http::StatusCode::OK);
        assert!(response_text(consent).await?.contains(CHATGPT_CALLBACK));
        let grants = restarted
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (flow_id, pending) = grants
            .pending
            .iter()
            .find(|(_, pending)| pending.state == state_param)
            .ok_or_else(|| test_error("reconnected client created a fresh consent flow"))?;
        assert!(fresh_flow_ids.insert(flow_id.clone()));
        assert_eq!(pending.client_id, client_id);
        assert_eq!(pending.redirect_uri, CHATGPT_CALLBACK);
    }

    let unknown = authorize(
        axum::extract::State(restarted.clone()),
        axum::extract::RawQuery(Some(authorization_query_with_redirect(
            "unknown-dcr-client",
            CHATGPT_CALLBACK,
            "unknown-after-restart",
            encoded_scope(OAuthPermissions::Research),
        ))),
    )
    .await;
    assert_eq!(unknown.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(
        response_string(&response_json(unknown).await?, "error")?,
        "unauthorized_client"
    );

    let wrong_callback = authorize(
        axum::extract::State(restarted.clone()),
        axum::extract::RawQuery(Some(authorization_query_with_redirect(
            &client_id,
            "https://chatgpt.com/changed-callback",
            "wrong-callback-after-restart",
            encoded_scope(OAuthPermissions::Research),
        ))),
    )
    .await;
    assert_eq!(wrong_callback.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(
        response_string(&response_json(wrong_callback).await?, "error")?,
        "invalid_request"
    );

    let bad_pkce = authorization_query_with_redirect(
        &client_id,
        CHATGPT_CALLBACK,
        "bad-pkce-after-restart",
        encoded_scope(OAuthPermissions::Research),
    )
    .replace(PKCE_CHALLENGE, "short");
    let rejected_pkce = authorize(
        axum::extract::State(restarted.clone()),
        axum::extract::RawQuery(Some(bad_pkce)),
    )
    .await;
    assert_eq!(rejected_pkce.status(), axum::http::StatusCode::BAD_REQUEST);

    drop(restarted);
    second_owner.shutdown()?;
    Ok(())
}

#[test]
fn operator_client_registry_rejects_malformed_documents_and_issuer_mismatches() -> TestResult {
    assert!(serde_json::from_str::<OAuthClientRegistryConfig>("{").is_err());
    assert!(
        serde_json::from_value::<OAuthClientRegistryConfig>(serde_json::json!({
            "issuer": PUBLIC_URL,
            "clients": [],
            "unexpected": true
        }))
        .is_err()
    );
    assert!(
        serde_json::from_value::<OAuthClientRegistryConfig>(serde_json::json!({
            "issuer": PUBLIC_URL,
            "clients": [{
                "client_id": CHATGPT_CLIENT_ID,
                "redirect_uris": [CHATGPT_CALLBACK],
                "client_name": "ChatGPT",
                "unexpected": true
            }]
        }))
        .is_err()
    );

    assert!(
        enabled_state()?
            .with_pre_registered_clients(chatgpt_client_registry("https://other.example"))
            .is_err()
    );
    assert!(
        enabled_state()?
            .with_pre_registered_clients(chatgpt_client_registry("https://skybackcraft.store/"))
            .is_err(),
        "issuer comparison must use the exact validated public URL"
    );
    Ok(())
}

#[test]
fn operator_client_registry_rejects_invalid_and_colliding_clients() -> TestResult {
    let mut duplicate_ids = chatgpt_client_registry(PUBLIC_URL);
    duplicate_ids.clients.push(duplicate_ids.clients[0].clone());
    assert!(
        enabled_state()?
            .with_pre_registered_clients(duplicate_ids)
            .is_err()
    );

    let mut invalid_redirect = chatgpt_client_registry(PUBLIC_URL);
    invalid_redirect.clients[0].redirect_uris = vec!["http://example.com/callback".into()];
    assert!(
        enabled_state()?
            .with_pre_registered_clients(invalid_redirect)
            .is_err()
    );

    let mut too_many_clients = chatgpt_client_registry(PUBLIC_URL);
    too_many_clients.clients = (0..=MAX_CLIENTS)
        .map(|index| OAuthClientConfig {
            client_id: format!("configured-{index}"),
            redirect_uris: vec![CHATGPT_CALLBACK.into()],
            client_name: "ChatGPT".into(),
        })
        .collect();
    assert!(
        enabled_state()?
            .with_pre_registered_clients(too_many_clients)
            .is_err()
    );

    let mut too_many_redirects = chatgpt_client_registry(PUBLIC_URL);
    too_many_redirects.clients[0].redirect_uris = vec![CHATGPT_CALLBACK.into(); 9];
    assert!(
        enabled_state()?
            .with_pre_registered_clients(too_many_redirects)
            .is_err()
    );

    let existing = enabled_state()?;
    add_test_client(&existing, CHATGPT_CLIENT_ID);
    assert!(
        existing
            .with_pre_registered_clients(chatgpt_client_registry(PUBLIC_URL))
            .is_err()
    );

    let mut grants = Grants::default();
    assert!(
        grants
            .insert_client_bounded(
                "duplicate-id".into(),
                Client {
                    redirect_uris: vec![REDIRECT_URI.into()],
                    display_name: "Original client".into(),
                    registration_order: 0,
                    pinned: false,
                },
            )
            .is_ok()
    );
    assert!(
        grants
            .insert_client_bounded(
                "duplicate-id".into(),
                Client {
                    redirect_uris: vec![CHATGPT_CALLBACK.into()],
                    display_name: "Conflicting client".into(),
                    registration_order: 0,
                    pinned: false,
                },
            )
            .is_err()
    );
    assert_eq!(
        grants.clients["duplicate-id"].display_name,
        "Original client"
    );
    Ok(())
}

#[test]
fn operator_registered_clients_are_pinned_under_dynamic_registration_pressure() -> TestResult {
    let state = enabled_state()?
        .with_pre_registered_clients(chatgpt_client_registry(PUBLIC_URL))
        .map_err(test_error)?;
    let mut grants = state
        .inner
        .grants
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for index in 0..(MAX_CLIENTS - 1) {
        let registered = grants.insert_client_bounded(
            format!("dynamic-{index}"),
            Client {
                redirect_uris: vec![REDIRECT_URI.into()],
                display_name: format!("Dynamic {index}"),
                registration_order: 0,
                pinned: false,
            },
        );
        assert!(registered.is_ok());
    }
    assert_eq!(grants.clients.len(), MAX_CLIENTS);
    assert!(
        grants
            .insert_client_bounded(
                "dynamic-replacement".into(),
                Client {
                    redirect_uris: vec![REDIRECT_URI.into()],
                    display_name: "Dynamic replacement".into(),
                    registration_order: 0,
                    pinned: false,
                },
            )
            .is_ok()
    );
    assert!(grants.clients.contains_key(CHATGPT_CLIENT_ID));
    assert!(!grants.clients.contains_key("dynamic-0"));
    assert!(grants.clients.contains_key("dynamic-1"));
    assert!(grants.clients.contains_key("dynamic-replacement"));
    assert_eq!(grants.clients.len(), MAX_CLIENTS);
    Ok(())
}

#[tokio::test]
async fn production_full_consent_discloses_all_capabilities_for_supported_requests() -> TestResult {
    let state = full_trading_state()?;
    add_test_client(&state, "full-consent-client");
    for (state_param, requested_scope, expected) in [
        (
            "full-consent-omitted",
            None,
            OAuthPermissions::TradingControl,
        ),
        (
            "full-consent-control",
            Some(encoded_scope(OAuthPermissions::TradingControl)),
            OAuthPermissions::TradingControl,
        ),
        (
            "full-consent-read",
            Some(encoded_scope(OAuthPermissions::TradingRead)),
            OAuthPermissions::TradingRead,
        ),
        (
            "full-consent-research",
            Some(encoded_scope(OAuthPermissions::Research)),
            OAuthPermissions::Research,
        ),
    ] {
        let query = requested_scope.map_or_else(
            || authorization_query_without_scope("full-consent-client", REDIRECT_URI, state_param),
            |scope| {
                authorization_query_with_redirect(
                    "full-consent-client",
                    REDIRECT_URI,
                    state_param,
                    scope,
                )
            },
        );
        let response = authorize(
            axum::extract::State(state.clone()),
            axum::extract::RawQuery(Some(query)),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let consent = response_text(response).await?;
        assert!(consent.contains(&format!("승인 후 부여될 권한: {}", expected.scope())));
        assert!(consent.contains(
            OAuthConsentPolicy::FullTradingOnOwnerApproval.consent_description(expected, false)
        ));
        assert!(!consent.contains("전송 스위치가 ON됩니다"));
        assert!(consent.contains(
            OAuthConsentPolicy::FullTradingOnOwnerApproval.consent_button_label(expected, false)
        ));
        if expected == OAuthPermissions::TradingControl {
            assert!(consent.contains("관리형 실주문 전송 제어가 없어"));
        } else {
            assert!(!consent.contains("trading:control"));
            assert!(!consent.contains("실거래 권한"));
            assert!(consent.contains(">승인</button>"));
        }

        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = grants
            .pending
            .values()
            .find(|pending| pending.state == state_param)
            .ok_or_else(|| test_error("consent flow waits for owner approval"))?;
        assert_eq!(pending.permissions, expected);
        assert!(grants.codes.is_empty());
        assert!(grants.tokens.is_empty());
        assert!(grants.refresh_tokens.is_empty());
    }

    for (index, invalid_scope) in [
        "",
        "trading%3Aread",
        "trading%3Acontrol",
        "mcp%20trading%3Acontrol",
    ]
    .into_iter()
    .enumerate()
    {
        let rejected = authorize(
            axum::extract::State(state.clone()),
            axum::extract::RawQuery(Some(authorization_query_with_redirect(
                "full-consent-client",
                REDIRECT_URI,
                &format!("full-consent-invalid-{index}"),
                invalid_scope,
            ))),
        )
        .await;
        assert_eq!(rejected.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(
            response_string(&response_json(rejected).await?, "error")?,
            "invalid_scope"
        );
    }
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one owner-consent test covers denial, PKCE, token scope and refresh continuity"
)]
async fn production_full_consent_requires_owner_and_pkce_and_refreshes_full_scope() -> TestResult {
    let state = full_trading_state()?;
    add_test_client(&state, "full-consent-client");
    let wrong_owner_query = authorization_query_with_redirect(
        "full-consent-client",
        REDIRECT_URI,
        "full-consent-wrong-owner",
        encoded_scope(OAuthPermissions::TradingControl),
    );
    let consent = authorize(
        axum::extract::State(state.clone()),
        axum::extract::RawQuery(Some(wrong_owner_query)),
    )
    .await;
    assert_eq!(consent.status(), axum::http::StatusCode::OK);
    let (flow_id, csrf) = {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        grants
            .pending
            .iter()
            .find(|(_, pending)| pending.state == "full-consent-wrong-owner")
            .map(|(flow_id, pending)| (flow_id.clone(), pending.csrf.clone()))
            .ok_or_else(|| test_error("owner approval flow exists"))?
    };
    let wrong_owner = approve(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(format!(
            "flow_id={flow_id}&csrf={csrf}&owner_code=wrong-owner-code"
        ))),
    )
    .await;
    assert_eq!(wrong_owner.status(), axum::http::StatusCode::UNAUTHORIZED);
    {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(grants.codes.is_empty());
        assert!(grants.tokens.is_empty());
        assert!(grants.refresh_tokens.is_empty());
    }

    let bad_pkce_code = approve_authorization_with_redirect(
        &state,
        "full-consent-client",
        REDIRECT_URI,
        "full-consent-bad-pkce",
        OAuthPermissions::TradingControl,
    )
    .await?;
    {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let code = grants
            .codes
            .get(&bad_pkce_code)
            .ok_or_else(|| test_error("owner approval creates the authorization code"))?;
        assert_eq!(code.permissions, OAuthPermissions::TradingControl);
    }
    let wrong_verifier = format!("{}A", &PKCE_VERIFIER[..PKCE_VERIFIER.len() - 1]);
    let denied_pkce = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_verifier(
                &bad_pkce_code,
                "full-consent-client",
                REDIRECT_URI,
                &wrong_verifier,
            ),
        )),
    )
    .await;
    assert_eq!(denied_pkce.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(
        response_string(&response_json(denied_pkce).await?, "error")?,
        "invalid_grant"
    );
    {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(grants.codes.is_empty());
        assert!(grants.tokens.is_empty());
        assert!(grants.refresh_tokens.is_empty());
    }

    let code = approve_authorization_with_redirect(
        &state,
        "full-consent-client",
        REDIRECT_URI,
        "full-consent-owner-approved",
        OAuthPermissions::TradingControl,
    )
    .await?;
    let issued = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_redirect(&code, "full-consent-client", REDIRECT_URI),
        )),
    )
    .await;
    assert_eq!(issued.status(), axum::http::StatusCode::OK);
    let issued = response_json(issued).await?;
    assert_eq!(
        response_string(&issued, "scope")?,
        OAuthPermissions::TradingControl.scope()
    );
    let access_token = response_string(&issued, "access_token")?.to_owned();
    let refresh_token = response_string(&issued, "refresh_token")?;
    let headers = bearer_headers(&access_token)?;
    assert_eq!(
        state.permissions_for_headers(&headers),
        Some(OAuthPermissions::TradingControl)
    );

    let refreshed = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            refresh_token,
            "full-consent-client",
            None,
        ))),
    )
    .await;
    assert_eq!(refreshed.status(), axum::http::StatusCode::OK);
    let refreshed = response_json(refreshed).await?;
    assert_eq!(
        response_string(&refreshed, "scope")?,
        OAuthPermissions::TradingControl.scope()
    );
    let refreshed_headers = bearer_headers(response_string(&refreshed, "access_token")?)?;
    assert_eq!(
        state.permissions_for_headers(&refreshed_headers),
        Some(OAuthPermissions::TradingControl)
    );
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "mock integration verifies gate audit, failure paths, refresh behavior and no session effects"
)]
async fn managed_oauth_consent_opens_shared_mock_gate_without_orders_or_sessions() -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
    use backcraft_upbit::upbit::live_order_control::{
        LiveOrderControlAction, LiveOrderControlOutcome, LiveOrderControlRequest,
    };

    let root = OAuthTempRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let database = owner.handle();
    let (exchange, exchange_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            LiveExecutionPolicy::OperatorEnabled,
        );
    let gate = exchange.live_order_send_gate().ok_or("no send gate")?;
    let live_order_control = LiveOrderControlService::for_tests(
        database.clone(),
        exchange.live_execution_policy(),
        exchange_controllers.send(),
        exchange.exchange_read_mode(),
    );
    let state = full_trading_state()?;
    state
        .bind_managed_live_order_control(live_order_control.clone())
        .map_err(test_error)?;
    add_test_client(&state, "managed-consent-client");
    assert!(!gate.is_enabled());

    let managed_consent = authorize(
        axum::extract::State(state.clone()),
        axum::extract::RawQuery(Some(authorization_query(
            "managed-consent-client",
            "managed-consent-disclosure",
            encoded_scope(OAuthPermissions::TradingControl),
        ))),
    )
    .await;
    assert_eq!(managed_consent.status(), axum::http::StatusCode::OK);
    let managed_consent = response_text(managed_consent).await?;
    assert!(managed_consent.contains("공유 실주문 전송 스위치가 ON됩니다"));
    assert!(
        managed_consent.contains("이미 실행 중인 전략이 있으면 실제 주문이 전송될 수 있습니다")
    );
    assert!(managed_consent.contains("전략을 시작하거나 재개하지 않습니다"));

    let unknown = authorize(
        axum::extract::State(state.clone()),
        axum::extract::RawQuery(Some(authorization_query(
            "unknown-managed-client",
            "unknown-before-enable",
            encoded_scope(OAuthPermissions::TradingControl),
        ))),
    )
    .await;
    assert_eq!(unknown.status(), axum::http::StatusCode::BAD_REQUEST);
    assert!(!gate.is_enabled());

    let wrong_owner_consent = authorize(
        axum::extract::State(state.clone()),
        axum::extract::RawQuery(Some(authorization_query(
            "managed-consent-client",
            "wrong-owner-before-enable",
            encoded_scope(OAuthPermissions::TradingControl),
        ))),
    )
    .await;
    assert_eq!(wrong_owner_consent.status(), axum::http::StatusCode::OK);
    let (wrong_flow, wrong_csrf) = {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        grants
            .pending
            .iter()
            .find(|(_, pending)| pending.state == "wrong-owner-before-enable")
            .map(|(flow, pending)| (flow.clone(), pending.csrf.clone()))
            .ok_or_else(|| test_error("wrong-owner consent is pending"))?
    };
    let wrong_owner = approve(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(format!(
            "flow_id={wrong_flow}&csrf={wrong_csrf}&owner_code=wrong-owner-code"
        ))),
    )
    .await;
    assert_eq!(wrong_owner.status(), axum::http::StatusCode::UNAUTHORIZED);
    assert!(!gate.is_enabled());

    let bad_pkce_code = approve_authorization_with_redirect(
        &state,
        "managed-consent-client",
        REDIRECT_URI,
        "bad-pkce-before-enable",
        OAuthPermissions::TradingControl,
    )
    .await?;
    let wrong_verifier = format!("{}A", &PKCE_VERIFIER[..PKCE_VERIFIER.len() - 1]);
    let bad_pkce = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_verifier(
                &bad_pkce_code,
                "managed-consent-client",
                REDIRECT_URI,
                &wrong_verifier,
            ),
        )),
    )
    .await;
    assert_eq!(bad_pkce.status(), axum::http::StatusCode::BAD_REQUEST);
    assert!(!gate.is_enabled());
    assert_eq!(automation_session_count(&database).await?, 0);

    let code = approve_authorization_with_redirect(
        &state,
        "managed-consent-client",
        REDIRECT_URI,
        "managed-owner-approved",
        OAuthPermissions::TradingControl,
    )
    .await?;
    let request_id =
        consent_live_order_request_id("managed-consent-client", &code, &state.inner.resource);
    let issued = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_redirect(&code, "managed-consent-client", REDIRECT_URI),
        )),
    )
    .await;
    assert_eq!(issued.status(), axum::http::StatusCode::OK);
    let issued = response_json(issued).await?;
    assert_eq!(
        response_string(&issued, "scope")?,
        OAuthPermissions::TradingControl.scope()
    );
    assert!(gate.is_enabled());
    assert!(exchange.live_trading_enabled());

    let enable_receipt = live_order_control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Request,
            request_id: Some(request_id.clone()),
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await?
        .receipt
        .ok_or_else(|| test_error("OAuth consent writes a durable live-order receipt"))?;
    assert_eq!(enable_receipt.request_id, request_id);
    assert_eq!(enable_receipt.action, LiveOrderControlAction::Enable);
    assert_eq!(
        enable_receipt.outcome,
        LiveOrderControlOutcome::Acknowledged
    );
    assert_eq!(automation_session_count(&database).await?, 0);

    let sequence_before_noop = live_order_control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await?
        .sequence;
    let already_on_code = approve_authorization_with_redirect(
        &state,
        "managed-consent-client",
        REDIRECT_URI,
        "managed-consent-already-on",
        OAuthPermissions::TradingControl,
    )
    .await?;
    let already_on_request_id = consent_live_order_request_id(
        "managed-consent-client",
        &already_on_code,
        &state.inner.resource,
    );
    let already_on_token = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_redirect(
                &already_on_code,
                "managed-consent-client",
                REDIRECT_URI,
            ),
        )),
    )
    .await;
    assert_eq!(already_on_token.status(), axum::http::StatusCode::OK);
    assert!(gate.is_enabled());
    let sequence_after_noop = live_order_control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await?
        .sequence;
    assert_eq!(sequence_after_noop, sequence_before_noop);
    assert!(
        live_order_control
            .execute(LiveOrderControlRequest {
                action: LiveOrderControlAction::Request,
                request_id: Some(already_on_request_id),
                expected_sequence: None,
                expected_epoch: None,
                confirmation: None,
            })
            .await
            .is_err(),
        "already-on OAuth consent must not create another enable receipt"
    );

    let status = live_order_control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await?;
    let disabled = live_order_control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Disable,
            request_id: Some("operator-disabled-after-oauth".into()),
            expected_sequence: Some(status.sequence),
            expected_epoch: Some(status.boot_epoch),
            confirmation: None,
        })
        .await?;
    assert_eq!(
        disabled.receipt.as_ref().map(|receipt| receipt.outcome),
        Some(LiveOrderControlOutcome::Acknowledged)
    );
    assert!(!gate.is_enabled());
    assert!(!exchange.live_trading_enabled());

    let refresh_token = response_string(&issued, "refresh_token")?;
    let refreshed = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            refresh_token,
            "managed-consent-client",
            None,
        ))),
    )
    .await;
    assert_eq!(refreshed.status(), axum::http::StatusCode::OK);
    let refreshed = response_json(refreshed).await?;
    assert_eq!(
        response_string(&refreshed, "scope")?,
        OAuthPermissions::TradingControl.scope()
    );
    assert!(
        !gate.is_enabled(),
        "refresh must not reopen an operator-disabled gate"
    );

    let fresh_code = approve_authorization_with_redirect(
        &state,
        "managed-consent-client",
        REDIRECT_URI,
        "fresh-consent-after-disable",
        OAuthPermissions::TradingControl,
    )
    .await?;
    let fresh_request_id =
        consent_live_order_request_id("managed-consent-client", &fresh_code, &state.inner.resource);
    assert_ne!(fresh_request_id, request_id);
    let fresh_issued = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_redirect(
                &fresh_code,
                "managed-consent-client",
                REDIRECT_URI,
            ),
        )),
    )
    .await;
    assert_eq!(fresh_issued.status(), axum::http::StatusCode::OK);
    assert!(gate.is_enabled());
    assert!(exchange.live_trading_enabled());
    assert_eq!(automation_session_count(&database).await?, 0);
    owner.shutdown()?;

    let restarted_owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let restarted_database = restarted_owner.handle();
    let (restarted_exchange, restarted_exchange_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            LiveExecutionPolicy::OperatorEnabled,
        );
    let restarted_gate = restarted_exchange
        .live_order_send_gate()
        .ok_or("no send gate")?;
    let restarted_control = LiveOrderControlService::for_tests(
        restarted_database.clone(),
        restarted_exchange.live_execution_policy(),
        restarted_exchange_controllers.send(),
        restarted_exchange.exchange_read_mode(),
    );
    let status = restarted_control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await?;
    assert!(!status.live_trading_enabled);
    assert!(!restarted_gate.is_enabled());

    let restarted_state = full_trading_state()?;
    restarted_state
        .bind_managed_live_order_control(restarted_control)
        .map_err(test_error)?;
    add_test_client(&restarted_state, "managed-consent-client");
    let restarted_code = approve_authorization_with_optional_scope(
        &restarted_state,
        "managed-consent-client",
        REDIRECT_URI,
        "fresh-consent-after-restart",
        None,
    )
    .await?;
    let restarted_token = token(
        axum::extract::State(restarted_state),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_redirect(
                &restarted_code,
                "managed-consent-client",
                REDIRECT_URI,
            ),
        )),
    )
    .await;
    assert_eq!(restarted_token.status(), axum::http::StatusCode::OK);
    let restarted_token = response_json(restarted_token).await?;
    assert_eq!(
        response_string(&restarted_token, "scope")?,
        OAuthPermissions::TradingControl.scope()
    );
    assert!(restarted_gate.is_enabled());
    assert_eq!(automation_session_count(&restarted_database).await?, 0);
    restarted_owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn managed_consent_gate_failure_withholds_tokens_without_retry() -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
    use backcraft_upbit::upbit::live_order_control::{
        LiveOrderControlAction, LiveOrderControlOutcome, LiveOrderControlRequest,
    };

    let root = OAuthTempRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let (exchange, exchange_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            LiveExecutionPolicy::Disabled,
        );
    let gate = exchange.live_order_send_gate().ok_or("no send gate")?;
    let control = LiveOrderControlService::for_tests(
        owner.handle(),
        exchange.live_execution_policy(),
        exchange_controllers.send(),
        exchange.exchange_read_mode(),
    );
    let state = full_trading_state()?;
    state
        .bind_managed_live_order_control(control.clone())
        .map_err(test_error)?;
    add_test_client(&state, "managed-failed-enable-client");

    let code = approve_authorization_with_redirect(
        &state,
        "managed-failed-enable-client",
        REDIRECT_URI,
        "managed-enable-denied",
        OAuthPermissions::TradingControl,
    )
    .await?;
    let request_id =
        consent_live_order_request_id("managed-failed-enable-client", &code, &state.inner.resource);
    let denied = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_redirect(
                &code,
                "managed-failed-enable-client",
                REDIRECT_URI,
            ),
        )),
    )
    .await;
    assert_eq!(denied.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
    assert!(!gate.is_enabled());
    {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(grants.codes.is_empty());
        assert!(grants.tokens.is_empty());
        assert!(grants.refresh_tokens.is_empty());
    }
    let receipt = control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Request,
            request_id: Some(request_id),
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await?
        .receipt
        .ok_or_else(|| test_error("failed gate request remains auditable"))?;
    assert_eq!(receipt.action, LiveOrderControlAction::Enable);
    assert_eq!(receipt.outcome, LiveOrderControlOutcome::Denied);
    assert_eq!(automation_session_count(&owner.handle()).await?, 0);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn authorization_rejects_disabled_trading_and_describes_each_consent_scope() -> TestResult {
    let disabled = OAuthState::new(PUBLIC_URL, OWNER_CODE.into()).map_err(test_error)?;
    let rejected = authorize(
        axum::extract::State(disabled),
        axum::extract::RawQuery(Some(authorization_query(
            "client",
            "disabled-scope",
            encoded_scope(OAuthPermissions::TradingRead),
        ))),
    )
    .await;
    assert_eq!(rejected.status(), axum::http::StatusCode::BAD_REQUEST);
    let rejection = response_json(rejected).await?;
    assert_eq!(response_string(&rejection, "error")?, "invalid_scope");

    let enabled = enabled_state()?;
    add_test_client(&enabled, "client");
    for (index, permissions) in [
        OAuthPermissions::Research,
        OAuthPermissions::TradingRead,
        OAuthPermissions::TradingControl,
    ]
    .into_iter()
    .enumerate()
    {
        let state_param = format!("consent-{index}");
        let response = authorize(
            axum::extract::State(enabled.clone()),
            axum::extract::RawQuery(Some(authorization_query(
                "client",
                &state_param,
                encoded_scope(permissions),
            ))),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let consent = response_text(response).await?;
        assert!(consent.contains(permissions.scope()));
        assert!(consent.contains(permissions.description()));

        let grants = enabled
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            grants
                .pending
                .values()
                .any(|pending| pending.state == state_param && pending.permissions == permissions)
        );
    }
    Ok(())
}

#[tokio::test]
async fn owner_approved_pkce_and_refresh_preserve_each_scope() -> TestResult {
    let state = enabled_state()?;
    for (index, permissions) in [
        OAuthPermissions::Research,
        OAuthPermissions::TradingRead,
        OAuthPermissions::TradingControl,
    ]
    .into_iter()
    .enumerate()
    {
        let client_id = format!("client-{index}");
        let state_param = format!("pkce-{index}");
        add_test_client(&state, &client_id);

        let code = approve_authorization(&state, &client_id, &state_param, permissions).await?;

        let code_form = authorization_code_form(&code, &client_id);
        let issued = token(
            axum::extract::State(state.clone()),
            RawForm(axum::body::Bytes::from(code_form.clone())),
        )
        .await;
        assert_eq!(issued.status(), axum::http::StatusCode::OK);
        let issued = response_json(issued).await?;
        assert_eq!(response_string(&issued, "scope")?, permissions.scope());
        let access_token = response_string(&issued, "access_token")?.to_owned();
        let refresh_token = response_string(&issued, "refresh_token")?.to_owned();
        let access_headers = bearer_headers(&access_token)?;
        assert_eq!(
            state.permissions_for_headers(&access_headers),
            Some(permissions)
        );

        let replayed_code = token(
            axum::extract::State(state.clone()),
            RawForm(axum::body::Bytes::from(code_form)),
        )
        .await;
        assert_eq!(replayed_code.status(), axum::http::StatusCode::BAD_REQUEST);
        let replayed_code = response_json(replayed_code).await?;
        assert_eq!(response_string(&replayed_code, "error")?, "invalid_grant");

        let attempted_scope = match permissions {
            OAuthPermissions::TradingRead => OAuthPermissions::TradingControl,
            OAuthPermissions::Research | OAuthPermissions::TradingControl => {
                OAuthPermissions::TradingRead
            }
        };
        let denied_refresh = token(
            axum::extract::State(state.clone()),
            RawForm(axum::body::Bytes::from(refresh_form(
                &refresh_token,
                &client_id,
                Some(encoded_scope(attempted_scope)),
            ))),
        )
        .await;
        assert_eq!(denied_refresh.status(), axum::http::StatusCode::BAD_REQUEST);
        let denied_refresh = response_json(denied_refresh).await?;
        assert_eq!(response_string(&denied_refresh, "error")?, "invalid_scope");

        let rotated = token(
            axum::extract::State(state.clone()),
            RawForm(axum::body::Bytes::from(refresh_form(
                &refresh_token,
                &client_id,
                None,
            ))),
        )
        .await;
        assert_eq!(rotated.status(), axum::http::StatusCode::OK);
        let rotated = response_json(rotated).await?;
        assert_eq!(response_string(&rotated, "scope")?, permissions.scope());
        let rotated_access = response_string(&rotated, "access_token")?.to_owned();
        let rotated_headers = bearer_headers(&rotated_access)?;
        assert_eq!(
            state.permissions_for_headers(&rotated_headers),
            Some(permissions)
        );

        let replayed_refresh = token(
            axum::extract::State(state.clone()),
            RawForm(axum::body::Bytes::from(refresh_form(
                &refresh_token,
                &client_id,
                None,
            ))),
        )
        .await;
        assert_eq!(
            replayed_refresh.status(),
            axum::http::StatusCode::BAD_REQUEST
        );
        let replayed_refresh = response_json(replayed_refresh).await?;
        assert_eq!(
            response_string(&replayed_refresh, "error")?,
            "invalid_grant"
        );
    }
    Ok(())
}

#[test]
fn bearer_permission_lookup_requires_resource_match_and_unexpired_token() -> TestResult {
    let state = enabled_state()?;
    let now = std::time::Instant::now();
    {
        let mut grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        grants.tokens.insert(
            token_sha256_hex("valid-read"),
            AccessToken {
                permissions: OAuthPermissions::TradingRead,
                client_id: "client".into(),
                resource: state.inner.resource.clone(),
                expires_at: now + TOKEN_TTL,
            },
        );
        grants.tokens.insert(
            token_sha256_hex("wrong-resource"),
            AccessToken {
                permissions: OAuthPermissions::TradingControl,
                client_id: "client".into(),
                resource: "https://other.example/mcp".into(),
                expires_at: now + TOKEN_TTL,
            },
        );
        grants.tokens.insert(
            token_sha256_hex("expired"),
            AccessToken {
                permissions: OAuthPermissions::Research,
                client_id: "client".into(),
                resource: state.inner.resource.clone(),
                expires_at: now,
            },
        );
    }

    let valid_headers = bearer_headers("valid-read")?;
    assert_eq!(
        state.permissions_for_headers(&valid_headers),
        Some(OAuthPermissions::TradingRead)
    );
    let wrong_resource_headers = bearer_headers("wrong-resource")?;
    assert_eq!(state.permissions_for_headers(&wrong_resource_headers), None);
    let expired_headers = bearer_headers("expired")?;
    assert_eq!(state.permissions_for_headers(&expired_headers), None);
    Ok(())
}

#[tokio::test]
async fn realtime_sse_oauth_expiry_releases_admission_without_body_reads() -> TestResult {
    use crate::contracts::{RealtimeFeedStatus, RealtimeStatus, UtcTimestamp};
    use crate::realtime_events::{RealtimeEventAuthorization, RealtimeEventTasks, RealtimeEvents};
    let owner = random_token(32).map_err(|()| test_error("isolated owner entropy"))?;
    let token = random_token(32).map_err(|()| test_error("isolated access entropy"))?;
    let state = OAuthState::new_with_trading_scopes(PUBLIC_URL, owner).map_err(test_error)?;
    let token_key = token_sha256_hex(&token);
    state
        .inner
        .grants
        .lock()
        .map_err(|_| test_error("grant lock"))?
        .tokens
        .insert(
            token_key.clone(),
            AccessToken {
                permissions: OAuthPermissions::TradingRead,
                client_id: "isolated-sse-client".into(),
                resource: state.inner.resource.clone(),
                expires_at: Instant::now() + TOKEN_TTL,
            },
        );
    let status = RealtimeStatus {
        observed_at_utc: UtcTimestamp::now(),
        market: RealtimeFeedStatus::unavailable(),
        private: RealtimeFeedStatus::unavailable(),
    };
    let (_sender, receiver) = tokio::sync::watch::channel(status);
    let stop = tokio_util::sync::CancellationToken::new();
    let budget = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
    let tasks = RealtimeEventTasks::default();
    let app = RealtimeEvents::new(
        receiver,
        RealtimeEventAuthorization::OAuth(state.clone()),
        stop.clone(),
        budget.clone(),
        tasks.clone(),
    )
    .router("/events");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/events", listener.local_addr()?);
    let shutdown = stop.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown.cancelled_owned())
            .await
    });
    let client = reqwest::Client::new();
    let response = client.get(&endpoint).bearer_auth(&token).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(budget.available_permits(), 0);
    state
        .inner
        .grants
        .lock()
        .map_err(|_| test_error("grant lock"))?
        .tokens
        .get_mut(&token_key)
        .ok_or_else(|| test_error("admitted grant"))?
        .expires_at = Instant::now();
    // The client deliberately does not pull any body frame after revocation.
    tokio::time::timeout(Duration::from_secs(3), async {
        while budget.available_permits() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    assert_eq!(
        client
            .get(&endpoint)
            .bearer_auth(&token)
            .send()
            .await?
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    stop.cancel();
    tasks.shutdown().await?;
    drop(response);
    tokio::time::timeout(Duration::from_secs(2), server).await???;
    Ok(())
}

#[tokio::test]
async fn desktop_refresh_grants_are_scoped_to_the_exact_keychain_save() -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::UpbitExchangeService;

    async fn start(database: &DatabaseHandle, frame: Option<&str>) -> TestResult<OAuthState> {
        let mut state = enabled_state()?
            .with_pre_registered_clients(chatgpt_client_registry(PUBLIC_URL))
            .map_err(test_error)?;
        if let Some(frame) = frame {
            let (_, _, binding) =
                UpbitExchangeService::init_from_desktop_pipe(frame.as_bytes(), None)?;
            state
                .bind_desktop_credentials(binding)
                .map_err(test_error)?;
        }
        Ok(state.with_persistent_clients(database.clone()).await?)
    }

    async fn issue(state: &OAuthState) -> TestResult<String> {
        let code = approve_authorization_with_redirect(
            state,
            CHATGPT_CLIENT_ID,
            CHATGPT_CALLBACK,
            "desktop-binding",
            OAuthPermissions::TradingRead,
        )
        .await?;
        let response = token(
            State(state.clone()),
            RawForm(axum::body::Bytes::from(
                authorization_code_form_with_redirect(&code, CHATGPT_CLIENT_ID, CHATGPT_CALLBACK),
            )),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        Ok(response_string(&response_json(response).await?, "refresh_token")?.to_owned())
    }

    async fn refresh(state: &OAuthState, old: &str) -> TestResult<serde_json::Value> {
        let response = token(
            State(state.clone()),
            RawForm(axum::body::Bytes::from(refresh_form(
                old,
                CHATGPT_CLIENT_ID,
                None,
            ))),
        )
        .await;
        response_json(response).await
    }

    let root = OAuthTempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let db = owner.handle();
    let frame = |secret: &str, generation: &str| {
        format!(
            "{}\n{}\n{}\n",
            "a".repeat(32),
            secret.repeat(32),
            generation.repeat(64)
        )
    };
    let original = frame("b", "1");
    let legacy = issue(&start(&db, None).await?).await?;
    let first = start(&db, Some(&original)).await?;
    assert_eq!(refresh(&first, &legacy).await?["error"], "invalid_grant");
    let grant = issue(&first).await?;
    drop(first);

    let changed_key = start(&db, Some(&frame("c", "1"))).await?;
    let resaved_pair = start(&db, Some(&frame("b", "2"))).await?;
    for state in [&changed_key, &resaved_pair] {
        assert_eq!(refresh(state, &grant).await?["error"], "invalid_grant");
    }
    let restarted = start(&db, Some(&original)).await?;
    let rotated = refresh(&restarted, &grant).await?;
    assert_eq!(rotated["scope"], "mcp trading:read");
    let next = response_string(&rotated, "refresh_token")?;
    drop(restarted);
    assert_eq!(
        refresh(&resaved_pair, next).await?["error"],
        "invalid_grant"
    );
    assert_eq!(
        refresh(&start(&db, None).await?, next).await?["error"],
        "invalid_grant"
    );
    assert_eq!(
        refresh(&start(&db, Some(&original)).await?, next).await?["scope"],
        "mcp trading:read"
    );
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn persistent_refresh_grant_survives_database_owner_restart_without_reopening_live_gate()
-> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;

    let root = OAuthTempRoot::new()?;
    let first_owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let first_state = full_trading_state()?
        .with_pre_registered_clients(chatgpt_client_registry(PUBLIC_URL))
        .map_err(test_error)?
        .with_persistent_clients(first_owner.handle())
        .await?;

    let code = approve_authorization_with_redirect(
        &first_state,
        CHATGPT_CLIENT_ID,
        CHATGPT_CALLBACK,
        "restart-refresh-consent",
        OAuthPermissions::TradingControl,
    )
    .await?;
    let issued_resp = token(
        axum::extract::State(first_state.clone()),
        RawForm(axum::body::Bytes::from(
            authorization_code_form_with_redirect(&code, CHATGPT_CLIENT_ID, CHATGPT_CALLBACK),
        )),
    )
    .await;
    assert_eq!(issued_resp.status(), axum::http::StatusCode::OK);
    let issued = response_json(issued_resp).await?;
    let refresh_token = response_string(&issued, "refresh_token")?.to_owned();

    drop(first_state);
    first_owner.shutdown()?;

    let second_owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let (exchange, exchange_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            LiveExecutionPolicy::OperatorEnabled,
        );
    let gate = exchange.live_order_send_gate().ok_or("no send gate")?;
    let live_order_control = LiveOrderControlService::for_tests(
        second_owner.handle(),
        exchange.live_execution_policy(),
        exchange_controllers.send(),
        exchange.exchange_read_mode(),
    );
    let restarted = full_trading_state()?
        .with_pre_registered_clients(chatgpt_client_registry(PUBLIC_URL))
        .map_err(test_error)?
        .with_persistent_clients(second_owner.handle())
        .await?;
    restarted
        .bind_managed_live_order_control(live_order_control)
        .map_err(test_error)?;

    // Requesting trading:control after restart must fail because startup downgraded it to trading:read.
    let denied_control = token(
        axum::extract::State(restarted.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            &refresh_token,
            CHATGPT_CLIENT_ID,
            Some(encoded_scope(OAuthPermissions::TradingControl)),
        ))),
    )
    .await;
    assert_eq!(denied_control.status(), axum::http::StatusCode::BAD_REQUEST);
    let denied_control_json = response_json(denied_control).await?;
    assert_eq!(
        response_string(&denied_control_json, "error")?,
        "invalid_scope"
    );

    let refreshed_resp = token(
        axum::extract::State(restarted.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            &refresh_token,
            CHATGPT_CLIENT_ID,
            None,
        ))),
    )
    .await;
    assert_eq!(refreshed_resp.status(), axum::http::StatusCode::OK);
    let refreshed = response_json(refreshed_resp).await?;
    assert_eq!(response_string(&refreshed, "scope")?, "mcp trading:read");
    let new_access = response_string(&refreshed, "access_token")?;
    let headers = bearer_headers(new_access)?;
    assert_eq!(
        restarted.permissions_for_headers(&headers),
        Some(OAuthPermissions::TradingRead)
    );
    assert!(
        !gate.is_enabled(),
        "refresh across restart must keep live_order_control OFF"
    );

    // Replaying the old refresh token after rotation must fail with invalid_grant.
    let replayed = token(
        axum::extract::State(restarted.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            &refresh_token,
            CHATGPT_CLIENT_ID,
            None,
        ))),
    )
    .await;
    assert_eq!(replayed.status(), axum::http::StatusCode::BAD_REQUEST);

    drop(restarted);
    second_owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn persisted_refresh_grant_protects_dcr_client_from_eviction_after_restart() -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;

    let root = OAuthTempRoot::new()?;
    let first_owner = DatabaseOwner::open(root.0.clone())?;
    let first_state = enabled_state()?
        .with_persistent_clients(first_owner.handle())
        .await?;

    let mut dcr_clients = Vec::with_capacity(MAX_CLIENTS);
    for index in 0..MAX_CLIENTS {
        // Reset the 5/min DCR rate window while seeding the 64-client eviction fixture.
        if let Ok(mut grants) = first_state.inner.grants.lock() {
            grants.dcr_requests.clear();
        }
        let reg = register(
            axum::extract::State(first_state.clone()),
            serde_json::json!({
                "redirect_uris": [REDIRECT_URI],
                "client_name": format!("DCR Client {index}")
            })
            .to_string(),
        )
        .await;
        assert_eq!(reg.status(), axum::http::StatusCode::CREATED);
        let body = response_json(reg).await?;
        dcr_clients.push(response_string(&body, "client_id")?.to_owned());
    }

    let protected_client = &dcr_clients[0];
    let code = approve_authorization(
        &first_state,
        protected_client,
        "dcr-eviction-guard",
        OAuthPermissions::Research,
    )
    .await?;
    let issued_resp = token(
        axum::extract::State(first_state.clone()),
        RawForm(axum::body::Bytes::from(authorization_code_form(
            &code,
            protected_client,
        ))),
    )
    .await;
    assert_eq!(issued_resp.status(), axum::http::StatusCode::OK);
    let issued = response_json(issued_resp).await?;
    let refresh_token = response_string(&issued, "refresh_token")?.to_owned();

    drop(first_state);
    first_owner.shutdown()?;

    let second_owner = DatabaseOwner::open(root.0.clone())?;
    let restarted = enabled_state()?
        .with_persistent_clients(second_owner.handle())
        .await?;

    let extra_reg = register(
        axum::extract::State(restarted.clone()),
        serde_json::json!({
            "redirect_uris": [REDIRECT_URI],
            "client_name": "Post-Restart Challenger"
        })
        .to_string(),
    )
    .await;
    assert_eq!(extra_reg.status(), axum::http::StatusCode::CREATED);

    let refreshed_resp = token(
        axum::extract::State(restarted.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            &refresh_token,
            protected_client,
            None,
        ))),
    )
    .await;
    assert_eq!(
        refreshed_resp.status(),
        axum::http::StatusCode::OK,
        "DCR client with active persisted refresh grant must not be evicted after restart"
    );

    drop(restarted);
    second_owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn pending_approval_flood_is_isolated_per_client() -> TestResult {
    let state = enabled_state()?;
    add_test_client(&state, "honest-client");
    add_test_client(&state, "noisy-client");

    let honest_resp = authorize(
        axum::extract::State(state.clone()),
        axum::extract::RawQuery(Some(authorization_query(
            "honest-client",
            "honest-flow",
            encoded_scope(OAuthPermissions::Research),
        ))),
    )
    .await;
    assert_eq!(honest_resp.status(), axum::http::StatusCode::OK);

    for index in 0..(MAX_PENDING_APPROVALS + 16) {
        let noisy_resp = authorize(
            axum::extract::State(state.clone()),
            axum::extract::RawQuery(Some(authorization_query(
                "noisy-client",
                &format!("noisy-{index}"),
                encoded_scope(OAuthPermissions::Research),
            ))),
        )
        .await;
        assert_eq!(noisy_resp.status(), axum::http::StatusCode::OK);
    }

    let grants = state
        .inner
        .grants
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        grants
            .pending
            .values()
            .any(|p| p.client_id == "honest-client" && p.state == "honest-flow"),
        "honest client's pending approval must survive noisy-client flood"
    );
    let noisy_count = grants
        .pending
        .values()
        .filter(|p| p.client_id == "noisy-client")
        .count();
    assert!(noisy_count <= MAX_PENDING_APPROVALS_PER_CLIENT);
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end test verifies hashed storage, grant listing, single-client revoke and full revoke"
)]
async fn oauth_list_and_immediate_revoke_purges_memory_and_sqlite_grants() -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;

    let root = OAuthTempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let state = enabled_state()?
        .with_persistent_clients(owner.handle())
        .await?;

    let mut client_ids = Vec::new();
    for name in ["Client Alpha", "Client Beta"] {
        let reg = register(
            axum::extract::State(state.clone()),
            serde_json::json!({
                "redirect_uris": [REDIRECT_URI],
                "client_name": name
            })
            .to_string(),
        )
        .await;
        assert_eq!(reg.status(), axum::http::StatusCode::CREATED);
        let body = response_json(reg).await?;
        client_ids.push(response_string(&body, "client_id")?.to_owned());
    }
    let client_a = &client_ids[0];
    let client_b = &client_ids[1];

    let mut tokens = Vec::new();
    for (idx, client_id) in [client_a, client_b].iter().enumerate() {
        let code = approve_authorization(
            &state,
            client_id,
            &format!("revoke-state-{idx}"),
            OAuthPermissions::TradingRead,
        )
        .await?;
        let resp = token(
            axum::extract::State(state.clone()),
            RawForm(axum::body::Bytes::from(authorization_code_form(
                &code, client_id,
            ))),
        )
        .await;
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body = response_json(resp).await?;
        tokens.push((
            response_string(&body, "access_token")?.to_owned(),
            response_string(&body, "refresh_token")?.to_owned(),
        ));
    }

    // Verify in-memory maps store SHA-256 hashes, never plaintext tokens.
    {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (access, refresh) in &tokens {
            assert!(!grants.tokens.contains_key(access));
            assert!(grants.tokens.contains_key(&token_sha256_hex(access)));
            assert!(!grants.refresh_tokens.contains_key(refresh));
            assert!(
                grants
                    .refresh_tokens
                    .contains_key(&token_sha256_hex(refresh))
            );
        }
    }

    let snapshot = state.list_oauth_client_grants().await?;
    assert!(snapshot.oauth_enabled);
    assert_eq!(snapshot.clients.len(), 2);
    assert_eq!(snapshot.total_active_access_tokens, 2);
    assert_eq!(snapshot.total_active_refresh_tokens, 2);
    assert_eq!(snapshot.total_persisted_refresh_grants, 2);

    // Revoke client_a only: immediate invalidation in memory and SQLite, while client_b remains valid.
    let outcome_a = state.revoke_oauth_grants(Some(client_a)).await?;
    assert_eq!(outcome_a.revoked_access_tokens, 1);
    assert_eq!(outcome_a.revoked_refresh_tokens, 1);
    assert_eq!(outcome_a.revoked_persisted_refresh_grants, 1);
    assert!(
        state
            .permissions_for_headers(&bearer_headers(&tokens[0].0)?)
            .is_none()
    );
    let refresh_a = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            &tokens[0].1,
            client_a,
            None,
        ))),
    )
    .await;
    assert_eq!(refresh_a.status(), axum::http::StatusCode::BAD_REQUEST);

    assert_eq!(
        state.permissions_for_headers(&bearer_headers(&tokens[1].0)?),
        Some(OAuthPermissions::TradingRead)
    );

    // Revoke all remaining grants.
    let outcome_all = state.revoke_oauth_grants(None).await?;
    assert_eq!(outcome_all.revoked_access_tokens, 1);
    assert_eq!(outcome_all.revoked_refresh_tokens, 1);
    assert_eq!(outcome_all.revoked_persisted_refresh_grants, 1);
    assert!(
        state
            .permissions_for_headers(&bearer_headers(&tokens[1].0)?)
            .is_none()
    );
    let snapshot_after = state.list_oauth_client_grants().await?;
    assert_eq!(snapshot_after.total_active_access_tokens, 0);
    assert_eq!(snapshot_after.total_active_refresh_tokens, 0);
    assert_eq!(snapshot_after.total_persisted_refresh_grants, 0);

    drop(state);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn revoke_during_code_exchange_persist_leaves_no_usable_grant() -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use futures_util::FutureExt;

    let root = OAuthTempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let state = enabled_state()?
        .with_persistent_clients(database.clone())
        .await?;
    add_test_client(&state, "revoke-race-client");
    let code = approve_authorization(
        &state,
        "revoke-race-client",
        "revoke-race",
        OAuthPermissions::TradingRead,
    )
    .await?;

    // Park the storage owner so the exchange's durable persist queues behind it
    // and the revoke's priority delete preempts that persist on release.
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let blocker = tokio::spawn({
        let database = database.clone();
        async move {
            database
                .call("oauth_revoke_race_blocker", move |_store| {
                    let _ignored = started_tx.send(());
                    release_rx
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|error| crate::contracts::LabError::Internal(error.to_string()))
                })
                .await
        }
    });
    started_rx.await?;

    let mut exchange = Box::pin(token(
        State(state.clone()),
        RawForm(axum::body::Bytes::from(authorization_code_form(
            &code,
            "revoke-race-client",
        ))),
    ));
    assert!((&mut exchange).now_or_never().is_none());
    let mut revoke = Box::pin(state.revoke_oauth_grants(Some("revoke-race-client")));
    assert!((&mut revoke).now_or_never().is_none());
    release_tx.send(())?;
    blocker.await??;
    let issued = exchange.await;
    revoke.await?;

    assert_eq!(issued.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response_string(&response_json(issued).await?, "error")?,
        "invalid_grant"
    );
    assert_eq!(
        state
            .list_oauth_client_grants()
            .await?
            .total_persisted_refresh_grants,
        0
    );
    drop(state);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn revoke_during_restart_refresh_rotation_leaves_no_usable_token() -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use futures_util::FutureExt;

    let root = OAuthTempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let state = enabled_state()?
        .with_persistent_clients(database.clone())
        .await?;
    add_test_client(&state, "refresh-race-client");
    let code = approve_authorization(
        &state,
        "refresh-race-client",
        "refresh-race",
        OAuthPermissions::TradingRead,
    )
    .await?;
    let issued = token(
        State(state.clone()),
        RawForm(axum::body::Bytes::from(authorization_code_form(
            &code,
            "refresh-race-client",
        ))),
    )
    .await;
    assert_eq!(issued.status(), StatusCode::OK);
    let body = response_json(issued).await?;
    let old_refresh = response_string(&body, "refresh_token")?.to_owned();
    // Only the durable grant remains, as after a process restart.
    state
        .inner
        .grants
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .refresh_tokens
        .remove(&token_sha256_hex(&old_refresh));

    let refresh_task = tokio::spawn({
        let state = state.clone();
        async move {
            token(
                State(state),
                RawForm(axum::body::Bytes::from(refresh_form(
                    &old_refresh,
                    "refresh-race-client",
                    None,
                ))),
            )
            .await
        }
    });
    tokio::task::yield_now().await;
    // The FIFO barrier runs only after the queued durable rotation committed;
    // blocking here keeps the refresh task from finalizing before the revoke.
    let (barrier_tx, barrier_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let mut barrier = Box::pin(database.call("oauth_refresh_race_barrier", move |_store| {
        let _ignored = barrier_tx.send(());
        Ok(())
    }));
    assert!((&mut barrier).now_or_never().is_none());
    barrier_rx.recv_timeout(Duration::from_secs(5))?;
    state
        .revoke_oauth_grants(Some("refresh-race-client"))
        .await?;
    barrier.await?;

    let rotated = refresh_task.await?;
    assert_eq!(rotated.status(), StatusCode::OK);
    let body = response_json(rotated).await?;
    let access = response_string(&body, "access_token")?;
    let next_refresh = response_string(&body, "refresh_token")?;
    assert!(
        state
            .permissions_for_headers(&bearer_headers(access)?)
            .is_none()
    );
    let refreshed = token(
        State(state.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            next_refresh,
            "refresh-race-client",
            None,
        ))),
    )
    .await;
    assert_eq!(refreshed.status(), StatusCode::BAD_REQUEST);
    drop(state);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn managed_consent_persist_failure_leaves_live_gate_off() -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;

    let control_root = OAuthTempRoot::new()?;
    let control_owner = DatabaseOwner::open_with_live_order_control(control_root.0.clone(), true)?;
    let (exchange, exchange_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            LiveExecutionPolicy::OperatorEnabled,
        );
    let gate = exchange.live_order_send_gate().ok_or("no send gate")?;
    let control = LiveOrderControlService::for_tests(
        control_owner.handle(),
        exchange.live_execution_policy(),
        exchange_controllers.send(),
        exchange.exchange_read_mode(),
    );
    // A separate OAuth store lets the refresh-grant persist fail while the
    // live-order control service stays available.
    let grant_root = control_root.0.join("separate-oauth-grant-store");
    std::fs::create_dir_all(&grant_root)?;
    let grant_owner = DatabaseOwner::open(grant_root)?;
    let state = full_trading_state()?
        .with_persistent_clients(grant_owner.handle())
        .await?;
    state
        .bind_managed_live_order_control(control)
        .map_err(test_error)?;
    add_test_client(&state, "persist-failure-client");
    let code = approve_authorization(
        &state,
        "persist-failure-client",
        "persist-failure",
        OAuthPermissions::TradingControl,
    )
    .await?;
    grant_owner.shutdown()?;

    let denied = token(
        State(state.clone()),
        RawForm(axum::body::Bytes::from(authorization_code_form(
            &code,
            "persist-failure-client",
        ))),
    )
    .await;
    assert_eq!(denied.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!gate.is_enabled());
    {
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(grants.tokens.is_empty());
        assert!(grants.refresh_tokens.is_empty());
    }
    drop(state);
    control_owner.shutdown()?;
    Ok(())
}

struct ManagedGateFixture<'a> {
    state: &'a OAuthState,
    control: &'a LiveOrderControlService,
    gate: &'a backcraft_upbit::upbit::execution::LiveOrderSendGate,
    exchange: &'a backcraft_upbit::upbit::UpbitExchangeService,
}

async fn live_order_gate_sequence(control: &LiveOrderControlService) -> TestResult<u64> {
    Ok(control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await?
        .sequence)
}

async fn assert_non_control_consent_and_issue(
    fixture: &ManagedGateFixture<'_>,
    client_id: &str,
    state_prefix: &str,
    expected: OAuthPermissions,
    expected_gate_enabled: bool,
) -> TestResult<(String, u64)> {
    assert!(!expected.can_control_trading());
    let sequence_before = live_order_gate_sequence(fixture.control).await?;
    assert_eq!(fixture.gate.is_enabled(), expected_gate_enabled);
    assert_eq!(
        fixture.exchange.live_trading_enabled(),
        expected_gate_enabled
    );

    let consent = authorize(
        axum::extract::State(fixture.state.clone()),
        axum::extract::RawQuery(Some(authorization_query(
            client_id,
            &format!("{state_prefix}-consent"),
            encoded_scope(expected),
        ))),
    )
    .await;
    assert_eq!(consent.status(), axum::http::StatusCode::OK);
    let consent_html = response_text(consent).await?;
    assert!(consent_html.contains(&format!("승인 후 부여될 권한: {}", expected.scope())));
    assert!(consent_html.contains(expected.description()));
    assert!(consent_html.contains(">승인</button>"));
    assert!(!consent_html.contains("trading:control"));
    assert!(!consent_html.contains("실거래 권한"));
    assert!(!consent_html.contains("전송 스위치가 ON됩니다"));

    let code = approve_authorization(
        fixture.state,
        client_id,
        &format!("{state_prefix}-approve"),
        expected,
    )
    .await?;
    let request_id = consent_live_order_request_id(client_id, &code, &fixture.state.inner.resource);
    let issued = token(
        axum::extract::State(fixture.state.clone()),
        RawForm(axum::body::Bytes::from(authorization_code_form(
            &code, client_id,
        ))),
    )
    .await;
    assert_eq!(issued.status(), axum::http::StatusCode::OK);
    let issued = response_json(issued).await?;
    assert_eq!(response_string(&issued, "scope")?, expected.scope());
    let issued_permissions = fixture
        .state
        .permissions_for_headers(&bearer_headers(response_string(&issued, "access_token")?)?)
        .ok_or_else(|| test_error("issued access token is valid"))?;
    assert_eq!(issued_permissions, expected);
    assert_eq!(
        issued_permissions.can_read_trading(),
        expected.can_read_trading()
    );
    assert!(!issued_permissions.can_control_trading());
    assert_eq!(fixture.gate.is_enabled(), expected_gate_enabled);
    assert_eq!(
        fixture.exchange.live_trading_enabled(),
        expected_gate_enabled
    );
    assert_eq!(
        live_order_gate_sequence(fixture.control).await?,
        sequence_before
    );
    assert!(
        fixture
            .control
            .execute(LiveOrderControlRequest {
                action: LiveOrderControlAction::Request,
                request_id: Some(request_id),
                expected_sequence: None,
                expected_epoch: None,
                confirmation: None,
            })
            .await
            .is_err(),
        "non-control OAuth exchange must not create any live-order control receipt"
    );

    Ok((
        response_string(&issued, "refresh_token")?.to_owned(),
        sequence_before,
    ))
}

async fn assert_non_control_refresh_rotation(
    fixture: &ManagedGateFixture<'_>,
    client_id: &str,
    refresh_token: &str,
    expected: OAuthPermissions,
    expected_gate_enabled: bool,
    sequence_before: u64,
) -> TestResult<String> {
    let escalation_attempt = token(
        axum::extract::State(fixture.state.clone()),
        RawForm(axum::body::Bytes::from(refresh_form(
            refresh_token,
            client_id,
            Some(encoded_scope(OAuthPermissions::TradingControl)),
        ))),
    )
    .await;
    assert_eq!(
        escalation_attempt.status(),
        axum::http::StatusCode::BAD_REQUEST
    );
    assert_eq!(
        response_string(&response_json(escalation_attempt).await?, "error")?,
        "invalid_scope"
    );

    let mut current_refresh = refresh_token.to_owned();
    for requested_scope in [None, Some(encoded_scope(expected))] {
        let rotated = token(
            axum::extract::State(fixture.state.clone()),
            RawForm(axum::body::Bytes::from(refresh_form(
                &current_refresh,
                client_id,
                requested_scope,
            ))),
        )
        .await;
        assert_eq!(rotated.status(), axum::http::StatusCode::OK);
        let rotated = response_json(rotated).await?;
        assert_eq!(response_string(&rotated, "scope")?, expected.scope());
        let permissions = fixture
            .state
            .permissions_for_headers(&bearer_headers(response_string(&rotated, "access_token")?)?)
            .ok_or_else(|| test_error("refreshed access token is valid"))?;
        assert_eq!(permissions, expected);
        assert_eq!(permissions.can_read_trading(), expected.can_read_trading());
        assert!(!permissions.can_control_trading());
        assert_eq!(fixture.gate.is_enabled(), expected_gate_enabled);
        assert_eq!(
            fixture.exchange.live_trading_enabled(),
            expected_gate_enabled
        );
        assert_eq!(
            live_order_gate_sequence(fixture.control).await?,
            sequence_before
        );
        current_refresh = response_string(&rotated, "refresh_token")?.to_owned();
    }

    Ok(current_refresh)
}

async fn assert_non_control_grant_leaves_live_gate_unchanged(
    fixture: &ManagedGateFixture<'_>,
    client_id: &str,
    state_prefix: &str,
    expected: OAuthPermissions,
    expected_gate_enabled: bool,
) -> TestResult<String> {
    let (refresh_token, sequence_before) = assert_non_control_consent_and_issue(
        fixture,
        client_id,
        state_prefix,
        expected,
        expected_gate_enabled,
    )
    .await?;
    assert_non_control_refresh_rotation(
        fixture,
        client_id,
        &refresh_token,
        expected,
        expected_gate_enabled,
        sequence_before,
    )
    .await
}

fn debrief_client_registry() -> OAuthClientRegistryConfig {
    OAuthClientRegistryConfig {
        issuer: PUBLIC_URL.into(),
        clients: vec![OAuthClientConfig {
            client_id: "debrief-agent".into(),
            redirect_uris: vec![REDIRECT_URI.into()],
            client_name: "Debrief Agent".into(),
        }],
    }
}

async fn assert_post_restart_read_only_refresh_keeps_gate_off(
    root_path: std::path::PathBuf,
    persisted_read_refresh: &str,
) -> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;

    let restarted_owner = DatabaseOwner::open_with_live_order_control(root_path, true)?;
    let (restarted_exchange, restarted_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            LiveExecutionPolicy::OperatorEnabled,
        );
    let restarted_gate = restarted_exchange
        .live_order_send_gate()
        .ok_or("no send gate")?;
    let restarted_control = LiveOrderControlService::for_tests(
        restarted_owner.handle(),
        restarted_exchange.live_execution_policy(),
        restarted_controllers.send(),
        restarted_exchange.exchange_read_mode(),
    );
    let restarted_state = full_trading_state()?
        .with_pre_registered_clients(debrief_client_registry())
        .map_err(test_error)?
        .with_persistent_clients(restarted_owner.handle())
        .await?;
    restarted_state
        .bind_managed_live_order_control(restarted_control.clone())
        .map_err(test_error)?;
    let seq_after_restart = live_order_gate_sequence(&restarted_control).await?;
    assert!(!restarted_gate.is_enabled());

    let fixture = ManagedGateFixture {
        state: &restarted_state,
        control: &restarted_control,
        gate: &restarted_gate,
        exchange: &restarted_exchange,
    };
    let _rotated = assert_non_control_refresh_rotation(
        &fixture,
        "debrief-agent",
        persisted_read_refresh,
        OAuthPermissions::TradingRead,
        false,
        seq_after_restart,
    )
    .await?;

    drop(restarted_state);
    restarted_owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn full_trading_policy_read_only_and_research_never_escalate_or_mutate_live_gate()
-> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;

    let root = OAuthTempRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let (exchange, exchange_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            LiveExecutionPolicy::OperatorEnabled,
        );
    let gate = exchange.live_order_send_gate().ok_or("no send gate")?;
    let control = LiveOrderControlService::for_tests(
        owner.handle(),
        exchange.live_execution_policy(),
        exchange_controllers.send(),
        exchange.exchange_read_mode(),
    );
    let state = full_trading_state()?
        .with_pre_registered_clients(debrief_client_registry())
        .map_err(test_error)?
        .with_persistent_clients(owner.handle())
        .await?;
    state
        .bind_managed_live_order_control(control.clone())
        .map_err(test_error)?;
    let fixture = ManagedGateFixture {
        state: &state,
        control: &control,
        gate: &gate,
        exchange: &exchange,
    };

    // Gate OFF stays OFF for both trading:read and mcp-only grants across issue and refresh.
    let persisted_read_refresh = assert_non_control_grant_leaves_live_gate_unchanged(
        &fixture,
        "debrief-agent",
        "gate-off-read",
        OAuthPermissions::TradingRead,
        false,
    )
    .await?;
    let _research_refresh = assert_non_control_grant_leaves_live_gate_unchanged(
        &fixture,
        "debrief-agent",
        "gate-off-research",
        OAuthPermissions::Research,
        false,
    )
    .await?;

    // Full trading:control owner approval still enables the shared send gate.
    let control_code = approve_authorization(
        &state,
        "debrief-agent",
        "full-control-enable",
        OAuthPermissions::TradingControl,
    )
    .await?;
    let control_issued = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(authorization_code_form(
            &control_code,
            "debrief-agent",
        ))),
    )
    .await;
    assert_eq!(control_issued.status(), axum::http::StatusCode::OK);
    let control_issued = response_json(control_issued).await?;
    assert_eq!(
        response_string(&control_issued, "scope")?,
        OAuthPermissions::TradingControl.scope()
    );
    assert!(gate.is_enabled());
    assert!(exchange.live_trading_enabled());

    // Gate ON stays ON and sequence stays unchanged for trading:read and mcp-only grants.
    let _read_while_on = assert_non_control_grant_leaves_live_gate_unchanged(
        &fixture,
        "debrief-agent",
        "gate-on-read",
        OAuthPermissions::TradingRead,
        true,
    )
    .await?;
    let _research_while_on = assert_non_control_grant_leaves_live_gate_unchanged(
        &fixture,
        "debrief-agent",
        "gate-on-research",
        OAuthPermissions::Research,
        true,
    )
    .await?;

    drop(state);
    owner.shutdown()?;

    assert_post_restart_read_only_refresh_keeps_gate_off(root.0.clone(), &persisted_read_refresh)
        .await
}

#[tokio::test]
async fn full_trading_policy_non_control_grants_succeed_when_live_execution_policy_is_disabled()
-> TestResult {
    use backcraft_storage::storage::owner::DatabaseOwner;
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;

    let root = OAuthTempRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let (exchange, exchange_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
            LiveExecutionPolicy::Disabled,
        );
    let gate = exchange.live_order_send_gate().ok_or("no send gate")?;
    let control = LiveOrderControlService::for_tests(
        owner.handle(),
        exchange.live_execution_policy(),
        exchange_controllers.send(),
        exchange.exchange_read_mode(),
    );
    let state = full_trading_state()?;
    state
        .bind_managed_live_order_control(control.clone())
        .map_err(test_error)?;
    add_test_client(&state, "read-only-disabled-policy");
    let fixture = ManagedGateFixture {
        state: &state,
        control: &control,
        gate: &gate,
        exchange: &exchange,
    };

    for (label, expected) in [
        ("disabled-policy-read", OAuthPermissions::TradingRead),
        ("disabled-policy-research", OAuthPermissions::Research),
    ] {
        let _refresh = assert_non_control_grant_leaves_live_gate_unchanged(
            &fixture,
            "read-only-disabled-policy",
            label,
            expected,
            false,
        )
        .await?;
    }

    // Omitted scope under FullTradingOnOwnerApproval still defaults to TradingControl and
    // fails closed when the managed live-order gate rejects enablement.
    let omitted_code = approve_authorization_with_optional_scope(
        &state,
        "read-only-disabled-policy",
        REDIRECT_URI,
        "disabled-policy-omitted-control",
        None,
    )
    .await?;
    let denied = token(
        axum::extract::State(state.clone()),
        RawForm(axum::body::Bytes::from(authorization_code_form(
            &omitted_code,
            "read-only-disabled-policy",
        ))),
    )
    .await;
    assert_eq!(denied.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
    assert!(!gate.is_enabled());

    drop(state);
    owner.shutdown()?;
    Ok(())
}
