//! Small, bounded OAuth 2.1 authorization server for the MCP HTTP transport.
//!
//! Pending approvals, authorization codes and access tokens stay in process
//! memory. Production composition may persist hashed refresh grants, public DCR client
//! IDs and callback allowlists through `DatabaseOwner`; an optional operator-owned
//! file can additionally pin configured clients across restarts.
//! Managed trading consent opens the shared send gate only after a fresh
//! owner-approved `trading:control` authorization-code exchange completes PKCE;
//! explicit narrower scopes (`mcp`, `mcp trading:read`) and refresh never open or mutate it.

mod authorize;
mod bearer;
mod discovery;
mod grant_admin;
mod grants;
mod live_order_gate;
mod permissions;
mod refresh;
mod registration;
mod secrets;
#[cfg(test)]
mod test_fixtures;
mod token;
mod validation;
mod wire;

pub use bearer::{accepts_legacy_bearer, diagnostic_to_http_response};
pub use grant_admin::{OAuthClientGrantInfo, OAuthGrantsSnapshot, OAuthRevokeOutcome};
pub use permissions::OAuthPermissions;
pub use registration::{OAuthClientConfig, OAuthClientRegistryConfig};

use authorize::{approve, approve_get, authorize};
use axum::Router;
use axum::routing::{get, post};
use backcraft_runtime::control_services::LiveOrderControlService;
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_upbit::upbit::auth::DesktopCredentialBinding;
use discovery::{authorization_server, protected_resource};
use grants::Grants;
use permissions::OAuthConsentPolicy;
use registration::register;
use std::sync::{Arc, Mutex};
use token::token;
use validation::parse_public_origin;

#[derive(Clone)]
pub struct OAuthState {
    inner: Arc<OAuthInner>,
}

struct OAuthInner {
    desktop_binding: Option<DesktopCredentialBinding>,
    consent_policy: OAuthConsentPolicy,
    public_url: String,
    public_host: String,
    resource: String,
    owner_code: String,
    grants: Mutex<Grants>,
    /// Token exchanges hold a read guard from grant lookup through their last
    /// memory and durable write; revocation holds the write guard through its
    /// durable delete, so an in-flight exchange cannot outlive a revoke.
    /// Acquired before `grants`, which is never held across `.await`.
    issuance: tokio::sync::RwLock<()>,
    client_database: Mutex<Option<DatabaseHandle>>,
    managed_live_order_control: Mutex<Option<LiveOrderControlService>>,
}

impl Drop for OAuthInner {
    fn drop(&mut self) {
        self.owner_code
            .replace_range(.., &"\0".repeat(self.owner_code.len()));
        std::hint::black_box(self.owner_code.as_str());
    }
}

impl OAuthState {
    /// Scope durable refresh to this specific desktop Keychain registration.
    /// Must run during startup, before sharing the state with any listener.
    ///
    /// # Errors
    /// Rejects an already shared or already bound OAuth state.
    pub fn bind_desktop_credentials(
        &mut self,
        binding: DesktopCredentialBinding,
    ) -> Result<(), String> {
        let inner =
            Arc::get_mut(&mut self.inner).ok_or_else(|| "OAuth state already shared".to_owned())?;
        if inner.desktop_binding.is_some() {
            return Err("OAuth desktop credentials already bound".into());
        }
        inner.desktop_binding = Some(binding);
        Ok(())
    }

    /// Builds an isolated in-memory OAuth state for one HTTPS MCP origin.
    /// Hermetic callers may use it directly; production servers bind persistent
    /// public-client metadata before exposing the OAuth router.
    ///
    /// # Errors
    ///
    /// Returns an error when the public URL is not an HTTPS origin or the
    /// owner approval code does not satisfy the bounded secret contract.
    pub fn new(public_url: &str, owner_code: String) -> Result<Self, String> {
        Self::create(public_url, owner_code, OAuthConsentPolicy::ResearchOnly)
    }

    /// Explicit operator opt-in to financial scopes; order sending is separate.
    ///
    /// # Errors
    /// Returns the same origin/owner-secret validation errors as `new`.
    pub fn new_with_trading_scopes(public_url: &str, owner_code: String) -> Result<Self, String> {
        Self::create(public_url, owner_code, OAuthConsentPolicy::RequestedScope)
    }

    /// Use the production trading consent policy.
    ///
    /// Explicit scopes (`mcp`, `mcp trading:read`, `mcp trading:read trading:control`)
    /// are honored without silent broadening; only an omitted `scope` parameter defaults
    /// to full trading (`mcp trading:read trading:control`) on the owner consent page.
    ///
    /// Each request must still pass client, callback, audience and PKCE checks, and only
    /// a fresh owner-approved `trading:control` authorization-code exchange may enable
    /// the bound managed live-order send gate.
    ///
    /// # Errors
    /// Returns the same origin/owner-secret validation errors as `new`.
    pub fn new_with_full_trading_on_consent(
        public_url: &str,
        owner_code: String,
    ) -> Result<Self, String> {
        Self::create(
            public_url,
            owner_code,
            OAuthConsentPolicy::FullTradingOnOwnerApproval,
        )
    }

    fn create(
        public_url: &str,
        owner_code: String,
        consent_policy: OAuthConsentPolicy,
    ) -> Result<Self, String> {
        let public_url = public_url.trim_end_matches('/').to_owned();
        let public_host = parse_public_origin(&public_url).ok_or_else(|| {
            "--public-url must be an https origin without a path, query, or fragment".to_owned()
        })?;
        if owner_code.len() < 16 || owner_code.len() > 256 {
            return Err("BACKCRAFT_OAUTH_OWNER_CODE must contain 16..=256 characters".into());
        }
        Ok(Self {
            inner: Arc::new(OAuthInner {
                desktop_binding: None,
                consent_policy,
                resource: format!("{public_url}/mcp"),
                public_url,
                public_host,
                owner_code,
                grants: Mutex::new(Grants::default()),
                issuance: tokio::sync::RwLock::new(()),
                client_database: Mutex::new(None),
                managed_live_order_control: Mutex::new(None),
            }),
        })
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route(
                "/.well-known/oauth-protected-resource",
                get(protected_resource),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(protected_resource),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(authorization_server),
            )
            .route("/register", post(register))
            .route("/authorize", get(authorize))
            .route("/authorize/approve", post(approve).get(approve_get))
            .route("/token", post(token))
            .with_state(self.clone())
    }

    #[must_use]
    pub fn resource_metadata_url(&self) -> String {
        format!(
            "{}/.well-known/oauth-protected-resource",
            self.inner.public_url
        )
    }

    #[must_use]
    pub fn public_host(&self) -> &str {
        &self.inner.public_host
    }
}

#[cfg(test)]
mod trading_tests;
#[cfg(test)]
mod wire_pins_tests;
