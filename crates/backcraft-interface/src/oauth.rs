//! Small, bounded OAuth 2.1 authorization server for the MCP HTTP transport.
//!
//! Pending approvals, authorization codes and access tokens stay in process
//! memory. Production composition may persist hashed refresh grants, public DCR client
//! IDs and callback allowlists through `DatabaseOwner`; an optional operator-owned
//! file can additionally pin configured clients across restarts.
//! Managed trading consent opens the shared send gate only after a fresh
//! owner-approved `trading:control` authorization-code exchange completes PKCE;
//! explicit narrower scopes (`mcp`, `mcp trading:read`) and refresh never open or mutate it.

use axum::Router;
use axum::extract::{RawForm, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use backcraft_runtime::control_services::LiveOrderControlService;
use backcraft_storage::storage::owner::DatabaseHandle;
use backcraft_storage::storage::{
    NewOAuthClientRecord, NewOAuthRefreshGrantRecord, StoredOAuthClientRecord,
};
use backcraft_upbit::upbit::auth::DesktopCredentialBinding;
use backcraft_upbit::upbit::live_order_control::{
    LiveOrderControlAction, LiveOrderControlOutcome, LiveOrderControlRequest,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_CLIENTS: usize = 64;
const MAX_PENDING_APPROVALS: usize = 128;
const MAX_PENDING_APPROVALS_PER_CLIENT: usize = 8;
const MAX_CODES: usize = 128;
const MAX_TOKENS: usize = 128;
const APPROVAL_TTL: Duration = Duration::from_mins(10);
const CODE_TTL: Duration = Duration::from_mins(5);
const TOKEN_TTL: Duration = Duration::from_hours(1);
const REFRESH_TOKEN_TTL: Duration = Duration::from_hours(30 * 24);
const MAX_CONSECUTIVE_OWNER_AUTH_FAILURES: u32 = 5;
const OWNER_AUTH_LOCKOUT_DURATION: Duration = Duration::from_mins(5);
const MAX_DCR_REQUESTS_PER_WINDOW: usize = 5;
const DCR_RATE_LIMIT_WINDOW: Duration = Duration::from_mins(1);
const SCOPE: &str = "mcp";
// This must match the private confirmation enforced by LiveOrderControlService.
const LIVE_ORDER_ENABLE_CONFIRMATION: &str = "ENABLE_LIVE_ORDER_SENDING";

/// Scope authority verified by the OAuth transport, never a tool argument.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OAuthPermissions {
    Research,
    TradingRead,
    TradingControl,
}

impl OAuthPermissions {
    fn parse(raw: Option<&str>, trading: bool) -> Option<Self> {
        let mut research = false;
        let mut read = false;
        let mut control = false;
        for scope in raw.unwrap_or(SCOPE).split_ascii_whitespace() {
            match scope {
                "mcp" => research = true,
                "trading:read" if trading => read = true,
                "trading:control" if trading => control = true,
                _ => return None,
            }
        }
        if !research || (control && !read) {
            return None;
        }
        Some(if control {
            Self::TradingControl
        } else if read {
            Self::TradingRead
        } else {
            Self::Research
        })
    }

    #[must_use]
    pub const fn can_read_trading(self) -> bool {
        matches!(self, Self::TradingRead | Self::TradingControl)
    }

    #[must_use]
    pub const fn can_control_trading(self) -> bool {
        matches!(self, Self::TradingControl)
    }

    const fn description(self) -> &'static str {
        match self {
            Self::Research => {
                "전략 연구·백테스트·결과 조회. 실계좌 조회와 거래 제어는 허용하지 않습니다."
            }
            Self::TradingRead => {
                "전략 연구 및 실제 계좌·주문·체결 기록 조회. 거래 제어는 허용하지 않습니다."
            }
            Self::TradingControl => {
                "실제 계좌·주문·체결 기록 조회와 자동매매 시작·일시중단·재개·정지. 실주문 전송 켜기·끄기도 허용합니다. 전송은 기본 OFF이며 별도 확인이 필요하고, 켜기만으로 전략을 시작하지 않습니다."
            }
        }
    }

    const fn scope(self) -> &'static str {
        match self {
            Self::Research => "mcp",
            Self::TradingRead => "mcp trading:read",
            Self::TradingControl => "mcp trading:read trading:control",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OAuthConsentPolicy {
    ResearchOnly,
    RequestedScope,
    FullTradingOnOwnerApproval,
}

impl OAuthConsentPolicy {
    const fn supports_trading_scopes(self) -> bool {
        !matches!(self, Self::ResearchOnly)
    }

    /// Resolve the permissions approved on owner consent for an `/authorize` request.
    ///
    /// Explicit scopes are always honored without broadening: under
    /// `FullTradingOnOwnerApproval`, `"mcp"` stays research-only and `"mcp trading:read"`
    /// stays read-only (never escalating to `trading:control` or opening the shared
    /// live-order send gate). Only an omitted `scope` parameter defaults to
    /// `TradingControl` under `FullTradingOnOwnerApproval`; `ResearchOnly` and
    /// `RequestedScope` default omitted `scope` to `Research`.
    fn approved_permissions(self, raw_scope: Option<&str>) -> Option<OAuthPermissions> {
        match raw_scope {
            None => Some(match self {
                Self::FullTradingOnOwnerApproval => OAuthPermissions::TradingControl,
                Self::ResearchOnly | Self::RequestedScope => OAuthPermissions::Research,
            }),
            Some(explicit_scope) => {
                OAuthPermissions::parse(Some(explicit_scope), self.supports_trading_scopes())
            }
        }
    }

    const fn consent_description(
        self,
        permissions: OAuthPermissions,
        managed_send_gate_bound: bool,
    ) -> &'static str {
        match (self, permissions) {
            (Self::FullTradingOnOwnerApproval, OAuthPermissions::TradingControl)
                if managed_send_gate_bound =>
            {
                "실제 계좌·주문·체결 기록 조회, 자동매매 시작·일시중지·재개·정지, 거래 허용 제어와 실주문 전송을 허용합니다. 운영자 승인 코드와 OAuth PKCE 연결이 완료되면 공유 실주문 전송 스위치가 ON됩니다. 이 승인은 전략을 시작하거나 재개하지 않습니다. 이미 실행 중인 전략이 있으면 실제 주문이 전송될 수 있습니다."
            }
            (Self::FullTradingOnOwnerApproval, OAuthPermissions::TradingControl) => {
                "실제 계좌·주문·체결 기록 조회, 자동매매 시작·일시중지·재개·정지와 거래 허용 제어를 허용합니다. 현재 서버에는 이 OAuth 동의와 연결된 관리형 실주문 전송 제어가 없어 연결 승인만으로 실주문 전송 게이트가 열리지 않습니다."
            }
            (_, permissions) => permissions.description(),
        }
    }

    const fn consent_button_label(
        self,
        permissions: OAuthPermissions,
        managed_send_gate_bound: bool,
    ) -> &'static str {
        match (self, permissions) {
            (Self::FullTradingOnOwnerApproval, OAuthPermissions::TradingControl)
                if managed_send_gate_bound =>
            {
                "실거래 권한 및 전송 허용 승인"
            }
            (Self::FullTradingOnOwnerApproval, OAuthPermissions::TradingControl) => {
                "실거래 권한 승인"
            }
            _ => "승인",
        }
    }
}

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

#[derive(Default)]
struct Grants {
    clients: HashMap<String, Client>,
    next_registration_order: u64,
    reserved_client_evictions: HashSet<String>,
    reserved_token_pairs: usize,
    persisted_refresh_clients: HashMap<String, Instant>,
    pending: HashMap<String, PendingApproval>,
    codes: HashMap<String, AuthorizationCode>,
    tokens: HashMap<String, AccessToken>,
    refresh_tokens: HashMap<String, AccessToken>,
    owner_auth_consecutive_failures: u32,
    owner_auth_locked_until: Option<Instant>,
    dcr_requests: VecDeque<Instant>,
}

/// Sanitized client and active grant summary exposed only to the local Desktop UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthClientGrantInfo {
    pub client_id: String,
    pub client_name: String,
    pub pinned: bool,
    pub redirect_uris: Vec<String>,
    pub active_access_tokens: usize,
    pub active_refresh_tokens: usize,
    pub persisted_refresh_grants: usize,
    pub scopes: Vec<String>,
    pub has_refresh_grant: bool,
    pub has_active_grant: bool,
    pub latest_refresh_expires_at_utc: Option<String>,
}

/// Snapshot of registered OAuth clients and active grant counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthGrantsSnapshot {
    pub oauth_enabled: bool,
    pub issuer: Option<String>,
    pub clients: Vec<OAuthClientGrantInfo>,
    pub total_active_access_tokens: usize,
    pub total_active_refresh_tokens: usize,
    pub total_persisted_refresh_grants: usize,
}

/// Result of an immediate OAuth grant revocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthRevokeOutcome {
    pub client_id: Option<String>,
    pub revoked_access_tokens: usize,
    pub revoked_refresh_tokens: usize,
    pub revoked_persisted_refresh_grants: usize,
    pub revoked_authorization_codes: usize,
    pub revoked_pending_approvals: usize,
    #[serde(default)]
    pub removed_clients: usize,
}

#[derive(Clone)]
struct Client {
    redirect_uris: Vec<String>,
    display_name: String,
    registration_order: u64,
    pinned: bool,
}

/// Operator-owned OAuth client registry. It stores public client identifiers
/// and exact callback allowlists only; authorization grants remain ephemeral.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthClientRegistryConfig {
    pub issuer: String,
    pub clients: Vec<OAuthClientConfig>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub redirect_uris: Vec<String>,
    pub client_name: String,
}

struct PendingApproval {
    permissions: OAuthPermissions,
    client_id: String,
    redirect_uri: String,
    state: String,
    resource: String,
    code_challenge: String,
    csrf: String,
    expires_at: Instant,
}

struct AuthorizationCode {
    permissions: OAuthPermissions,
    client_id: String,
    redirect_uri: String,
    resource: String,
    code_challenge: String,
    expires_at: Instant,
}

struct AccessToken {
    permissions: OAuthPermissions,
    client_id: String,
    resource: String,
    expires_at: Instant,
}

struct ApprovalRedirect {
    redirect_uri: String,
    state: String,
}

#[derive(Clone, Copy)]
enum GrantError {
    InvalidRequest,
    AccessDenied,
    InvalidGrant,
    InvalidScope,
    Capacity,
    LockedOut,
}

#[derive(Deserialize)]
struct RegistrationRequest {
    redirect_uris: Vec<String>,
    #[serde(default)]
    client_name: String,
    #[serde(default)]
    grant_types: Vec<String>,
    #[serde(default)]
    response_types: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_method: String,
    #[serde(default)]
    application_type: String,
}

#[derive(Serialize)]
struct RegistrationResponse {
    client_id: String,
    redirect_uris: Vec<String>,
    client_name: String,
    grant_types: [&'static str; 2],
    response_types: [&'static str; 1],
    token_endpoint_auth_method: &'static str,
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

    fn persistent_refresh_hash(&self, token: &str) -> String {
        self.inner.desktop_binding.as_ref().map_or_else(
            || token_sha256_hex(token),
            |binding| binding.persistent_token_sha256(token),
        )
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

    /// Pin an issuer-matched, operator-pre-registered public OAuth client set.
    ///
    /// This restores client IDs and callback allowlists after restart without
    /// persisting or granting approvals, codes, access tokens or refresh tokens.
    /// Dynamic registration remains enabled for other clients.
    ///
    /// # Errors
    /// Returns an error for an issuer mismatch, invalid or duplicate client,
    /// client collision, or a registry that exceeds the bounded client table.
    pub fn with_pre_registered_clients(
        self,
        configuration: OAuthClientRegistryConfig,
    ) -> Result<Self, String> {
        if configuration.issuer != self.inner.public_url {
            return Err(
                "oauth-clients.json issuer must exactly match the validated OAuth issuer".into(),
            );
        }
        if configuration.clients.len() > MAX_CLIENTS {
            return Err(format!(
                "oauth-clients.json supports at most {MAX_CLIENTS} clients"
            ));
        }

        let mut configured_ids = HashSet::with_capacity(configuration.clients.len());
        let mut clients = Vec::with_capacity(configuration.clients.len());
        for configured in configuration.clients {
            if configured.client_id.is_empty()
                || configured.client_id.len() > 256
                || configured
                    .client_id
                    .chars()
                    .any(|character| character.is_whitespace() || character.is_control())
                || !configured_ids.insert(configured.client_id.clone())
            {
                return Err("oauth-clients.json contains an invalid or duplicate client_id".into());
            }
            if configured.redirect_uris.is_empty()
                || configured.redirect_uris.len() > 8
                || configured
                    .redirect_uris
                    .iter()
                    .any(|uri| !valid_redirect_uri(uri))
            {
                return Err(format!(
                    "oauth-clients.json client {} has invalid redirect_uris",
                    configured.client_id
                ));
            }
            if configured.client_name.trim().is_empty()
                || configured.client_name.chars().count() > 120
                || configured.client_name.chars().any(char::is_control)
            {
                return Err(format!(
                    "oauth-clients.json client {} has an invalid client_name",
                    configured.client_id
                ));
            }
            clients.push((
                configured.client_id,
                Client {
                    redirect_uris: configured.redirect_uris,
                    display_name: configured.client_name,
                    registration_order: 0,
                    pinned: true,
                },
            ));
        }

        let mut grants = self
            .inner
            .grants
            .lock()
            .map_err(|_| "OAuth client registry is unavailable".to_owned())?;
        if grants.clients.len() + clients.len() > MAX_CLIENTS {
            return Err("oauth-clients.json exceeds the remaining OAuth client capacity".into());
        }
        if clients
            .iter()
            .any(|(client_id, _)| grants.clients.contains_key(client_id))
        {
            return Err("oauth-clients.json client_id collides with an existing client".into());
        }
        for (client_id, mut client) in clients {
            client.registration_order = grants.next_registration_order;
            grants.next_registration_order = grants.next_registration_order.saturating_add(1);
            grants.clients.insert(client_id, client);
        }
        drop(grants);
        Ok(self)
    }

    /// Restore public DCR metadata from the application's single SQLite owner.
    ///
    /// Only client IDs, exact callback allowlists, names and registration ordering are loaded.
    /// Pending approvals, codes and tokens remain ephemeral. The listener is composed only
    /// after this startup read succeeds.
    ///
    /// # Errors
    /// Rejects corrupt metadata, issuer/static-client conflicts, capacity overflow or storage
    /// failures.
    pub async fn with_persistent_clients(
        self,
        database: DatabaseHandle,
    ) -> Result<Self, crate::contracts::LabError> {
        {
            let bound = self.inner.client_database.lock().map_err(|_| {
                crate::contracts::LabError::Internal("OAuth client store lock poisoned".into())
            })?;
            if bound.is_some() {
                return Err(crate::contracts::LabError::Conflict(
                    "OAuth client store was already bound".into(),
                ));
            }
        }
        let stored_clients = database
            .call("oauth_load_public_clients", {
                let issuer = self.inner.public_url.clone();
                move |store| store.load_oauth_clients(&issuer, MAX_CLIENTS)
            })
            .await?;
        let now_secs = chrono::Utc::now().timestamp();
        let active_refresh_clients = self
            .load_startup_refresh_clients(&database, now_secs)
            .await?;

        let mut restored = Vec::with_capacity(stored_clients.len());
        let mut previous_sequence = 0_u64;
        for stored in stored_clients {
            validate_stored_oauth_client(&stored, &self.inner.public_url)?;
            if stored.registration_sequence <= previous_sequence {
                return Err(crate::contracts::LabError::DataCorrupt(
                    "stored OAuth client order is not strictly increasing".into(),
                ));
            }
            previous_sequence = stored.registration_sequence;
            restored.push(stored);
        }

        let now_instant = Instant::now();
        let mut grants = self.inner.grants.lock().map_err(|_| {
            crate::contracts::LabError::Internal("OAuth grant lock poisoned".into())
        })?;
        let mut additions = Vec::with_capacity(restored.len());
        for stored in restored {
            if let Some(configured) = grants.clients.get(&stored.client_id) {
                if configured.pinned
                    && configured.redirect_uris == stored.redirect_uris
                    && configured.display_name == stored.client_name
                {
                    continue;
                }
                return Err(crate::contracts::LabError::DataCorrupt(
                    "stored OAuth client conflicts with configured client identity".into(),
                ));
            }
            additions.push((
                stored.client_id,
                Client {
                    redirect_uris: stored.redirect_uris,
                    display_name: stored.client_name,
                    registration_order: stored.registration_sequence,
                    pinned: false,
                },
            ));
        }
        if grants.clients.len().saturating_add(additions.len()) > MAX_CLIENTS {
            return Err(crate::contracts::LabError::ResourceLimit(
                "configured and persisted OAuth clients exceed the 64-client limit".into(),
            ));
        }
        for (client_id, client) in additions {
            grants.next_registration_order = grants
                .next_registration_order
                .max(client.registration_order.saturating_add(1));
            grants.clients.insert(client_id, client);
        }
        for (client_id, expires_at_epoch_secs) in active_refresh_clients {
            if grants.clients.contains_key(&client_id) {
                let remaining_secs =
                    u64::try_from(expires_at_epoch_secs.saturating_sub(now_secs)).unwrap_or(0);
                if remaining_secs > 0 {
                    let duration = Duration::from_secs(remaining_secs).min(REFRESH_TOKEN_TTL);
                    grants
                        .persisted_refresh_clients
                        .insert(client_id, now_instant + duration);
                }
            }
        }
        drop(grants);

        let mut bound = self.inner.client_database.lock().map_err(|_| {
            crate::contracts::LabError::Internal("OAuth client store lock poisoned".into())
        })?;
        if bound.is_some() {
            return Err(crate::contracts::LabError::Conflict(
                "OAuth client store was already bound".into(),
            ));
        }
        *bound = Some(database);
        drop(bound);
        Ok(self)
    }

    async fn load_startup_refresh_clients(
        &self,
        database: &DatabaseHandle,
        now_secs: i64,
    ) -> Result<Vec<(String, i64)>, crate::contracts::LabError> {
        let issuer = self.inner.public_url.clone();
        let downgraded_control_grants = database
            .call("oauth_downgrade_control_grants_on_startup", {
                let issuer = issuer.clone();
                move |store| store.downgrade_oauth_control_grants_on_startup(&issuer, now_secs)
            })
            .await?;
        if downgraded_control_grants > 0 {
            tracing::info!(
                target: "backcraft::security",
                event = "oauth_startup_control_grants_downgraded",
                downgraded_count = downgraded_control_grants,
            );
        }
        database
            .call("oauth_load_active_refresh_clients", move |store| {
                store.load_oauth_active_refresh_client_expiries(&issuer, now_secs)
            })
            .await
    }

    /// Bind the process-owned durable control service used after fresh,
    /// owner-approved OAuth authorization-code exchanges.
    ///
    /// This is available only under the production full-consent policy and may
    /// be bound once. The service retains the existing database and shared
    /// order-send gate authority; OAuth stores no gate state.
    ///
    /// # Errors
    /// Returns an error if the state uses another consent policy, the service
    /// is already bound, or its owner mutex has been poisoned.
    pub fn bind_managed_live_order_control(
        &self,
        service: LiveOrderControlService,
    ) -> Result<(), String> {
        if self.inner.consent_policy != OAuthConsentPolicy::FullTradingOnOwnerApproval {
            return Err("managed OAuth order sending requires full-trading owner consent".into());
        }
        let mut bound = self
            .inner
            .managed_live_order_control
            .lock()
            .map_err(|_| "managed OAuth order control is unavailable".to_owned())?;
        if bound.is_some() {
            return Err("managed OAuth order control was already bound".into());
        }
        *bound = Some(service);
        Ok(())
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

    #[must_use]
    pub fn accepts_bearer(&self, headers: &HeaderMap) -> bool {
        self.permissions_for_headers(headers).is_some()
    }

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

    /// Return sanitized metadata and active grant counts for all registered OAuth clients.
    ///
    /// # Errors
    /// Reports poisoned lock or SQLite read failures.
    pub async fn list_oauth_client_grants(
        &self,
    ) -> Result<OAuthGrantsSnapshot, crate::contracts::LabError> {
        let database = self
            .inner
            .client_database
            .lock()
            .map_err(|_| {
                crate::contracts::LabError::Internal("OAuth client store lock poisoned".into())
            })?
            .clone();
        let now_secs = chrono::Utc::now().timestamp();
        let persisted_summaries = if let Some(database) = database {
            let issuer = self.inner.public_url.clone();
            database
                .call("oauth_list_refresh_grants", move |store| {
                    store.list_oauth_refresh_grant_summaries(&issuer, now_secs)
                })
                .await?
        } else {
            Vec::new()
        };
        let persisted_by_client: HashMap<
            String,
            backcraft_storage::storage::StoredOAuthRefreshGrantSummary,
        > = persisted_summaries
            .into_iter()
            .map(|summary| (summary.client_id.clone(), summary))
            .collect();

        let now = Instant::now();
        let mut grants = self.inner.grants.lock().map_err(|_| {
            crate::contracts::LabError::Internal("OAuth grant lock poisoned".into())
        })?;
        grants.prune(now);

        let mut ordered_clients: Vec<(&String, &Client)> = grants.clients.iter().collect();
        ordered_clients.sort_by(|(left_id, left), (right_id, right)| {
            left.registration_order
                .cmp(&right.registration_order)
                .then_with(|| left_id.cmp(right_id))
        });

        let mut total_active_access_tokens = 0_usize;
        let mut total_active_refresh_tokens = 0_usize;
        let mut total_persisted_refresh_grants = 0_usize;
        let mut clients = Vec::with_capacity(ordered_clients.len());

        for (client_id, client) in ordered_clients {
            let mut scopes: BTreeSet<String> = BTreeSet::new();
            let mut access_count = 0_usize;
            for token in grants.tokens.values() {
                if &token.client_id == client_id {
                    access_count = access_count.saturating_add(1);
                    scopes.insert(token.permissions.scope().to_owned());
                }
            }
            let mut refresh_count = 0_usize;
            for token in grants.refresh_tokens.values() {
                if &token.client_id == client_id {
                    refresh_count = refresh_count.saturating_add(1);
                    scopes.insert(token.permissions.scope().to_owned());
                }
            }
            let persisted = persisted_by_client.get(client_id);
            let persisted_count = persisted.map_or(0, |summary| summary.grant_count);
            if let Some(summary) = persisted {
                for scope in &summary.scopes {
                    scopes.insert(scope.clone());
                }
            }
            let latest_refresh_expires_at_utc = persisted.and_then(|summary| {
                chrono::DateTime::from_timestamp(summary.latest_expires_at_epoch_secs, 0)
                    .map(|dt| crate::contracts::UtcTimestamp(dt).to_rfc3339())
            });
            total_active_access_tokens = total_active_access_tokens.saturating_add(access_count);
            total_active_refresh_tokens = total_active_refresh_tokens.saturating_add(refresh_count);
            total_persisted_refresh_grants =
                total_persisted_refresh_grants.saturating_add(persisted_count);

            clients.push(OAuthClientGrantInfo {
                client_id: client_id.clone(),
                client_name: client.display_name.clone(),
                pinned: client.pinned,
                redirect_uris: client.redirect_uris.clone(),
                active_access_tokens: access_count,
                active_refresh_tokens: refresh_count,
                persisted_refresh_grants: persisted_count,
                scopes: scopes.into_iter().collect(),
                has_refresh_grant: refresh_count > 0 || persisted_count > 0,
                has_active_grant: access_count > 0 || refresh_count > 0 || persisted_count > 0,
                latest_refresh_expires_at_utc,
            });
        }
        drop(grants);

        Ok(OAuthGrantsSnapshot {
            oauth_enabled: true,
            issuer: Some(self.inner.public_url.clone()),
            clients,
            total_active_access_tokens,
            total_active_refresh_tokens,
            total_persisted_refresh_grants,
        })
    }

    /// Immediately revoke active access tokens, refresh tokens, pending approvals,
    /// authorization codes, and durable SQLite refresh grants for one client or all clients.
    ///
    /// # Errors
    /// Reports poisoned locks or priority SQLite revocation failures.
    pub async fn revoke_oauth_grants(
        &self,
        client_id: Option<&str>,
    ) -> Result<OAuthRevokeOutcome, crate::contracts::LabError> {
        self.revoke_oauth_grants_with_options(client_id, false)
            .await
    }

    /// Immediately revoke grants and optionally delete unpinned DCR client registrations
    /// from both memory and SQLite.
    ///
    /// # Errors
    /// Reports poisoned locks or priority SQLite revocation failures.
    #[expect(
        clippy::too_many_lines,
        reason = "single atomic OAuth revocation coordinates in-memory token/client purge and priority SQLite deletion"
    )]
    pub async fn revoke_oauth_grants_with_options(
        &self,
        client_id: Option<&str>,
        purge_clients: bool,
    ) -> Result<OAuthRevokeOutcome, crate::contracts::LabError> {
        let (
            revoked_access_tokens,
            revoked_refresh_tokens,
            revoked_authorization_codes,
            revoked_pending_approvals,
            purged_client_ids,
        ) = {
            let mut grants = self.inner.grants.lock().map_err(|_| {
                crate::contracts::LabError::Internal("OAuth grant lock poisoned".into())
            })?;
            let before_tokens = grants.tokens.len();
            let before_refresh = grants.refresh_tokens.len();
            let before_codes = grants.codes.len();
            let before_pending = grants.pending.len();
            let mut purged_ids = Vec::new();
            if let Some(target) = client_id {
                grants.tokens.retain(|_, grant| grant.client_id != target);
                grants
                    .refresh_tokens
                    .retain(|_, grant| grant.client_id != target);
                grants.codes.retain(|_, grant| grant.client_id != target);
                grants.pending.retain(|_, grant| grant.client_id != target);
                grants.persisted_refresh_clients.remove(target);
                if purge_clients
                    && grants
                        .clients
                        .get(target)
                        .is_some_and(|client| !client.pinned)
                {
                    grants.clients.remove(target);
                    grants.reserved_client_evictions.remove(target);
                    purged_ids.push(target.to_owned());
                }
            } else {
                grants.tokens.clear();
                grants.refresh_tokens.clear();
                grants.codes.clear();
                grants.pending.clear();
                grants.persisted_refresh_clients.clear();
                if purge_clients {
                    grants.clients.retain(|id, client| {
                        if client.pinned {
                            true
                        } else {
                            purged_ids.push(id.clone());
                            false
                        }
                    });
                    for id in &purged_ids {
                        grants.reserved_client_evictions.remove(id);
                    }
                }
            }
            (
                before_tokens.saturating_sub(grants.tokens.len()),
                before_refresh.saturating_sub(grants.refresh_tokens.len()),
                before_codes.saturating_sub(grants.codes.len()),
                before_pending.saturating_sub(grants.pending.len()),
                purged_ids,
            )
        };

        let database = self
            .inner
            .client_database
            .lock()
            .map_err(|_| {
                crate::contracts::LabError::Internal("OAuth client store lock poisoned".into())
            })?
            .clone();
        let (revoked_persisted_refresh_grants, removed_clients) = if let Some(database) = database {
            let issuer = self.inner.public_url.clone();
            let target = client_id.map(str::to_owned);
            let ids_to_delete = purged_client_ids.clone();
            database
                .call_priority("oauth_revoke_grants", move |store| {
                    let revoked = store.revoke_oauth_refresh_grants(&issuer, target.as_deref())?;
                    let deleted = if ids_to_delete.is_empty() {
                        0
                    } else {
                        store.delete_oauth_public_clients(&issuer, &ids_to_delete)?
                    };
                    Ok((revoked, deleted))
                })
                .await?
        } else {
            (0, purged_client_ids.len())
        };

        tracing::warn!(
            target: "backcraft::security",
            event = "oauth_grants_revoked",
            client_id = ?client_id,
            purge_clients,
            revoked_access_tokens,
            revoked_refresh_tokens,
            revoked_persisted_refresh_grants,
            removed_clients,
        );

        Ok(OAuthRevokeOutcome {
            client_id: client_id.map(str::to_owned),
            revoked_access_tokens,
            revoked_refresh_tokens,
            revoked_persisted_refresh_grants,
            revoked_authorization_codes,
            revoked_pending_approvals,
            removed_clients,
        })
    }

    fn supported_scopes(&self) -> Vec<&'static str> {
        if self.inner.consent_policy.supports_trading_scopes() {
            vec![SCOPE, "trading:read", "trading:control"]
        } else {
            vec![SCOPE]
        }
    }
}

/// Hash the one-use, owner-approved code into a fresh durable CAS identity.
/// The authorization code and bearer tokens never appear in the request ID.
fn validate_stored_oauth_client(
    client: &StoredOAuthClientRecord,
    expected_issuer: &str,
) -> Result<(), crate::contracts::LabError> {
    let valid_client_id = !client.client_id.is_empty()
        && client.client_id.len() <= 256
        && !client
            .client_id
            .chars()
            .any(|character| character.is_whitespace() || character.is_control());
    let valid_name = !client.client_name.trim().is_empty()
        && client.client_name.chars().count() <= 120
        && !client.client_name.chars().any(char::is_control);
    if client.issuer != expected_issuer
        || !valid_client_id
        || !valid_name
        || client.redirect_uris.is_empty()
        || client.redirect_uris.len() > 8
        || client
            .redirect_uris
            .iter()
            .any(|uri| !valid_redirect_uri(uri))
        || crate::contracts::UtcTimestamp::parse_rfc3339(&client.registered_at_utc).is_err()
    {
        return Err(crate::contracts::LabError::DataCorrupt(
            "stored OAuth client metadata violates the issuer or callback contract".into(),
        ));
    }
    Ok(())
}

fn consent_live_order_request_id(client_id: &str, code: &str, resource: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"sky-backcraft-oauth-live-order-consent-v1\0");
    digest.update(client_id.as_bytes());
    digest.update([0]);
    digest.update(resource.as_bytes());
    digest.update([0]);
    digest.update(code.as_bytes());
    format!(
        "oauth-consent-{}",
        backcraft_upbit::upbit::auth::base64url_encode(&digest.finalize())
    )
}

fn discard_unreturned_tokens(state: &OAuthState, access_token: &str, refresh_token: &str) {
    if let Ok(mut grants) = state.inner.grants.lock() {
        grants.tokens.remove(&token_sha256_hex(access_token));
        grants
            .refresh_tokens
            .remove(&token_sha256_hex(refresh_token));
    }
}

async fn enable_managed_live_order_sending_after_consent(
    state: &OAuthState,
    client_id: &str,
    code: &str,
    resource: &str,
) -> Result<(), ()> {
    let service = {
        let bound = state
            .inner
            .managed_live_order_control
            .lock()
            .map_err(|_| ())?;
        bound.clone()
    };
    let Some(service) = service else {
        // Standalone OAuth without the managed gate remains operator hard-off.
        return Ok(());
    };
    let status = service
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await
        .map_err(|_| ())?;
    if !status.live_order_control_available || !status.confirmation_required {
        return Err(());
    }
    if status.live_trading_enabled {
        return Ok(());
    }

    let request_id = consent_live_order_request_id(client_id, code, resource);
    let request = LiveOrderControlRequest {
        action: LiveOrderControlAction::Enable,
        request_id: Some(request_id.clone()),
        expected_sequence: Some(status.sequence),
        expected_epoch: Some(status.boot_epoch),
        confirmation: Some(LIVE_ORDER_ENABLE_CONFIRMATION.to_owned()),
    };
    match service.execute(request).await {
        Ok(response) if response.live_order_control_available && response.live_trading_enabled => {
            Ok(())
        }
        Ok(_) => Err(()),
        Err(_) => {
            // Reconcile one uncertain result by its exact durable ID. Never
            // retry the mutation from an authorization/token request.
            let readback = service
                .execute(LiveOrderControlRequest {
                    action: LiveOrderControlAction::Request,
                    request_id: Some(request_id.clone()),
                    expected_sequence: None,
                    expected_epoch: None,
                    confirmation: None,
                })
                .await
                .map_err(|_| ())?;
            let acknowledged = readback.receipt.as_ref().is_some_and(|receipt| {
                receipt.request_id == request_id
                    && receipt.action == LiveOrderControlAction::Enable
                    && receipt.outcome == LiveOrderControlOutcome::Acknowledged
            });
            if readback.live_order_control_available
                && readback.live_trading_enabled
                && acknowledged
            {
                Ok(())
            } else {
                Err(())
            }
        }
    }
}

#[must_use]
pub fn accepts_legacy_bearer(headers: &HeaderMap, expected: &str) -> bool {
    bearer_token(headers)
        .is_some_and(|present| constant_time_eq(present.as_bytes(), expected.as_bytes()))
}

impl Grants {
    fn prune(&mut self, now: Instant) {
        self.pending.retain(|_, value| value.expires_at > now);
        self.codes.retain(|_, value| value.expires_at > now);
        self.tokens.retain(|_, value| value.expires_at > now);
        self.refresh_tokens
            .retain(|_, value| value.expires_at > now);
        self.persisted_refresh_clients
            .retain(|_, expires_at| *expires_at > now);
    }

    fn client_eviction_candidate(&self, client_id: &str) -> Result<Option<String>, ()> {
        if self.clients.contains_key(client_id) {
            return Err(());
        }
        if self.clients.len() < MAX_CLIENTS {
            return Ok(None);
        }
        self.clients
            .iter()
            .filter(|(candidate, registered)| {
                !registered.pinned
                    && !self.reserved_client_evictions.contains(*candidate)
                    && !self.client_has_issued_grant(candidate)
            })
            .min_by(|(left_id, left), (right_id, right)| {
                left.registration_order
                    .cmp(&right.registration_order)
                    .then_with(|| left_id.cmp(right_id))
            })
            .map(|(candidate, _)| candidate.clone())
            .map(Some)
            .ok_or(())
    }

    fn insert_client_bounded(&mut self, client_id: String, mut client: Client) -> Result<(), ()> {
        let evict = self.client_eviction_candidate(&client_id)?;
        client.registration_order = self.next_registration_order;
        self.apply_client_insert(client_id, client, evict)
    }

    fn reserve_client_eviction(&mut self, client_id: &str) -> Result<Option<String>, ()> {
        let candidate = self.client_eviction_candidate(client_id)?;
        if let Some(candidate) = &candidate
            && !self.reserved_client_evictions.insert(candidate.clone())
        {
            return Err(());
        }
        Ok(candidate)
    }

    fn release_client_eviction(&mut self, candidate: Option<&str>) {
        if let Some(candidate) = candidate {
            self.reserved_client_evictions.remove(candidate);
        }
    }

    fn apply_client_insert(
        &mut self,
        client_id: String,
        client: Client,
        evict_client_id: Option<String>,
    ) -> Result<(), ()> {
        if self.clients.contains_key(&client_id) {
            return Err(());
        }
        if self.clients.len() >= MAX_CLIENTS && evict_client_id.is_none() {
            return Err(());
        }
        if let Some(evict_client_id) = evict_client_id {
            let Some(evict) = self.clients.get(&evict_client_id) else {
                return Err(());
            };
            if evict.pinned || self.client_has_issued_grant(&evict_client_id) {
                return Err(());
            }
            self.clients.remove(&evict_client_id);
            self.reserved_client_evictions.remove(&evict_client_id);
            self.persisted_refresh_clients.remove(&evict_client_id);
            self.pending
                .retain(|_, pending| pending.client_id != evict_client_id);
        }
        self.next_registration_order = self
            .next_registration_order
            .max(client.registration_order.saturating_add(1));
        self.clients.insert(client_id, client);
        Ok(())
    }

    fn client_has_issued_grant(&self, client_id: &str) -> bool {
        self.codes
            .values()
            .any(|grant| grant.client_id == client_id)
            || self
                .tokens
                .values()
                .any(|grant| grant.client_id == client_id)
            || self
                .refresh_tokens
                .values()
                .any(|grant| grant.client_id == client_id)
            || self
                .persisted_refresh_clients
                .get(client_id)
                .is_some_and(|&expires_at| expires_at > Instant::now())
    }

    fn insert_pending_bounded(
        &mut self,
        flow_id: String,
        pending: PendingApproval,
    ) -> Result<(), ()> {
        if !self.clients.contains_key(&pending.client_id) {
            return Err(());
        }
        let client_pending_count = self
            .pending
            .values()
            .filter(|approval| approval.client_id == pending.client_id)
            .count();
        if client_pending_count >= MAX_PENDING_APPROVALS_PER_CLIENT
            && let Some(oldest_same_client) = self
                .pending
                .iter()
                .filter(|(_, approval)| approval.client_id == pending.client_id)
                .min_by_key(|(_, approval)| approval.expires_at)
                .map(|(id, _)| id.clone())
        {
            self.pending.remove(&oldest_same_client);
        }
        if self.pending.len() >= MAX_PENDING_APPROVALS {
            let mut counts_by_client: HashMap<&str, usize> = HashMap::new();
            for approval in self.pending.values() {
                *counts_by_client
                    .entry(approval.client_id.as_str())
                    .or_insert(0) += 1;
            }
            if let Some(evict_id) = self
                .pending
                .iter()
                .max_by(|(left_id, left), (right_id, right)| {
                    let left_count = counts_by_client
                        .get(left.client_id.as_str())
                        .copied()
                        .unwrap_or(0);
                    let right_count = counts_by_client
                        .get(right.client_id.as_str())
                        .copied()
                        .unwrap_or(0);
                    left_count
                        .cmp(&right_count)
                        .then_with(|| right.expires_at.cmp(&left.expires_at))
                        .then_with(|| right_id.cmp(left_id))
                })
                .map(|(id, _)| id.clone())
            {
                self.pending.remove(&evict_id);
            }
        }
        self.pending.insert(flow_id, pending);
        Ok(())
    }

    fn try_take_dcr_slot(&mut self, now: Instant) -> bool {
        while self
            .dcr_requests
            .front()
            .is_some_and(|started_at| now.duration_since(*started_at) >= DCR_RATE_LIMIT_WINDOW)
        {
            self.dcr_requests.pop_front();
        }
        if self.dcr_requests.len() >= MAX_DCR_REQUESTS_PER_WINDOW {
            return false;
        }
        self.dcr_requests.push_back(now);
        true
    }

    fn approve_pending(
        &mut self,
        request: ApprovalRequest<'_>,
        code: String,
        now: Instant,
    ) -> Result<ApprovalRedirect, GrantError> {
        self.prune(now);
        if let Some(locked_until) = self.owner_auth_locked_until {
            if now < locked_until {
                return Err(GrantError::LockedOut);
            }
            self.owner_auth_locked_until = None;
            self.owner_auth_consecutive_failures = 0;
        }
        let Some(pending) = self.pending.get(request.flow_id) else {
            return Err(GrantError::InvalidRequest);
        };
        if !constant_time_eq(request.csrf.as_bytes(), pending.csrf.as_bytes()) {
            self.pending.remove(request.flow_id);
            return Err(GrantError::AccessDenied);
        }
        if !constant_time_eq(
            request.owner_code.as_bytes(),
            request.expected_owner.as_bytes(),
        ) {
            self.pending.remove(request.flow_id);
            self.owner_auth_consecutive_failures =
                self.owner_auth_consecutive_failures.saturating_add(1);
            if self.owner_auth_consecutive_failures >= MAX_CONSECUTIVE_OWNER_AUTH_FAILURES {
                self.owner_auth_locked_until = Some(now + OWNER_AUTH_LOCKOUT_DURATION);
                tracing::warn!(
                    target: "backcraft::security",
                    event = "oauth_owner_code_lockout",
                    consecutive_failures = self.owner_auth_consecutive_failures,
                    lockout_seconds = OWNER_AUTH_LOCKOUT_DURATION.as_secs(),
                );
            }
            return Err(GrantError::AccessDenied);
        }
        self.owner_auth_consecutive_failures = 0;
        self.owner_auth_locked_until = None;
        if self.reserved_client_evictions.contains(&pending.client_id) {
            return Err(GrantError::Capacity);
        }
        if self.codes.len() >= MAX_CODES {
            return Err(GrantError::Capacity);
        }
        let Some(pending) = self.pending.remove(request.flow_id) else {
            return Err(GrantError::InvalidRequest);
        };
        let redirect = ApprovalRedirect {
            redirect_uri: pending.redirect_uri.clone(),
            state: pending.state,
        };
        self.codes.insert(
            code,
            AuthorizationCode {
                permissions: pending.permissions,
                client_id: pending.client_id,
                redirect_uri: pending.redirect_uri,
                resource: pending.resource,
                code_challenge: pending.code_challenge,
                expires_at: now + CODE_TTL,
            },
        );
        Ok(redirect)
    }

    fn redeem_code(
        &mut self,
        request: CodeRedemption<'_>,
        issued: &IssuedTokenPair,
        now: Instant,
    ) -> Result<OAuthPermissions, GrantError> {
        self.prune(now);
        let Some(grant) = self.codes.get(request.code) else {
            return Err(GrantError::InvalidGrant);
        };
        if grant.client_id != request.client_id
            || grant.redirect_uri != request.redirect_uri
            || grant.resource != request.resource
            || grant.resource != request.expected_resource
            || !constant_time_eq(
                request.challenge.as_bytes(),
                grant.code_challenge.as_bytes(),
            )
        {
            self.codes.remove(request.code);
            return Err(GrantError::InvalidGrant);
        }
        if self.tokens.len().saturating_add(self.reserved_token_pairs) >= MAX_TOKENS
            || self
                .refresh_tokens
                .len()
                .saturating_add(self.reserved_token_pairs)
                >= MAX_TOKENS
        {
            return Err(GrantError::Capacity);
        }
        let Some(grant) = self.codes.remove(request.code) else {
            return Err(GrantError::InvalidGrant);
        };
        self.tokens.insert(
            token_sha256_hex(&issued.access_token),
            AccessToken {
                permissions: grant.permissions,
                client_id: request.client_id.into(),
                resource: grant.resource,
                expires_at: now + TOKEN_TTL,
            },
        );
        self.refresh_tokens.insert(
            token_sha256_hex(&issued.refresh_token),
            AccessToken {
                permissions: grant.permissions,
                client_id: request.client_id.into(),
                resource: request.expected_resource.into(),
                expires_at: now + REFRESH_TOKEN_TTL,
            },
        );
        Ok(grant.permissions)
    }

    fn rotate_refresh(
        &mut self,
        request: RefreshRequest<'_>,
        issued: &IssuedTokenPair,
        now: Instant,
    ) -> Result<(OAuthPermissions, AccessToken), GrantError> {
        self.prune(now);
        if !self.clients.contains_key(request.client_id) {
            return Err(GrantError::InvalidGrant);
        }
        let refresh_key = token_sha256_hex(request.refresh_token);
        let Some(grant) = self.refresh_tokens.get(&refresh_key) else {
            return Err(GrantError::InvalidGrant);
        };
        if grant.client_id != request.client_id
            || grant.resource != request.resource
            || grant.resource != request.expected_resource
        {
            self.refresh_tokens.remove(&refresh_key);
            return Err(GrantError::InvalidGrant);
        }
        if request
            .requested_permissions
            .is_some_and(|permissions| permissions != grant.permissions)
        {
            return Err(GrantError::InvalidScope);
        }
        if self.tokens.len().saturating_add(self.reserved_token_pairs) >= MAX_TOKENS {
            return Err(GrantError::Capacity);
        }
        let Some(grant) = self.refresh_tokens.remove(&refresh_key) else {
            return Err(GrantError::InvalidGrant);
        };
        let permissions = grant.permissions;
        self.tokens.insert(
            token_sha256_hex(&issued.access_token),
            AccessToken {
                permissions,
                client_id: request.client_id.into(),
                resource: request.expected_resource.into(),
                expires_at: now + TOKEN_TTL,
            },
        );
        self.refresh_tokens.insert(
            token_sha256_hex(&issued.refresh_token),
            AccessToken {
                permissions,
                client_id: request.client_id.into(),
                resource: request.expected_resource.into(),
                expires_at: now + REFRESH_TOKEN_TTL,
            },
        );
        Ok((permissions, grant))
    }

    #[cfg(test)]
    fn valid_access_token(&mut self, token: &str, resource: &str, now: Instant) -> bool {
        self.valid_access_permissions(token, resource, now)
            .is_some()
    }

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
    pub(crate) fn check_access_token(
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

#[derive(Clone, Copy)]
struct ApprovalRequest<'a> {
    flow_id: &'a str,
    csrf: &'a str,
    owner_code: &'a str,
    expected_owner: &'a str,
}

#[derive(Clone, Copy)]
struct CodeRedemption<'a> {
    code: &'a str,
    client_id: &'a str,
    redirect_uri: &'a str,
    resource: &'a str,
    expected_resource: &'a str,
    challenge: &'a str,
}

#[derive(Clone, Copy)]
struct RefreshRequest<'a> {
    requested_permissions: Option<OAuthPermissions>,
    refresh_token: &'a str,
    client_id: &'a str,
    resource: &'a str,
    expected_resource: &'a str,
}

struct IssuedTokenPair {
    access_token: String,
    refresh_token: String,
}

async fn protected_resource(State(state): State<OAuthState>) -> Response {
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

async fn authorization_server(State(state): State<OAuthState>) -> Response {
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

async fn register_persistent_client(
    inner: Arc<OAuthInner>,
    database: &DatabaseHandle,
    record: NewOAuthClientRecord,
) -> Result<(), crate::contracts::LabError> {
    database
        .call("oauth_register_public_client", move |store| {
            let grants = &inner.grants;
            // The storage owner serializes registration. Reserve under a brief grants lock,
            // release it for SQL, then publish memory only after the durable commit.
            let eviction = {
                let mut grants = grants.lock().map_err(|_| {
                    crate::contracts::LabError::Internal("OAuth grant lock poisoned".into())
                })?;
                grants.prune(Instant::now());
                grants
                    .reserve_client_eviction(&record.client_id)
                    .map_err(|()| {
                        crate::contracts::LabError::ResourceLimit(
                            "OAuth client registry is at capacity".into(),
                        )
                    })?
            };
            let registration_order = match store.register_oauth_client(&record, eviction.clone()) {
                Ok(order) => order,
                Err(error) => {
                    if let Ok(mut grants) = grants.lock() {
                        grants.release_client_eviction(eviction.as_deref());
                    }
                    return Err(error);
                }
            };
            let mut grants = grants.lock().map_err(|_| {
                crate::contracts::LabError::Internal(
                    "OAuth grant lock poisoned after commit".into(),
                )
            })?;
            let client = Client {
                redirect_uris: record.redirect_uris,
                display_name: record.client_name,
                registration_order,
                pinned: false,
            };
            if grants
                .apply_client_insert(record.client_id, client, eviction.clone())
                .is_err()
            {
                grants.release_client_eviction(eviction.as_deref());
                return Err(crate::contracts::LabError::DataCorrupt(
                    "OAuth memory registry changed during durable client registration".into(),
                ));
            }
            Ok(())
        })
        .await
}

async fn register(State(state): State<OAuthState>, body: String) -> Response {
    {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        if !grants.try_take_dcr_slot(Instant::now()) {
            tracing::warn!(target: "backcraft::security", event = "oauth_dcr_rate_limited");
            return oauth_error_with_retry_after(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                DCR_RATE_LIMIT_WINDOW.as_secs(),
            );
        }
    }
    let Ok(request) = serde_json::from_str::<RegistrationRequest>(&body) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    };
    if request.redirect_uris.is_empty()
        || request.redirect_uris.len() > 8
        || request
            .redirect_uris
            .iter()
            .any(|uri| !valid_redirect_uri(uri))
        || (!request.grant_types.is_empty()
            && (!request
                .grant_types
                .iter()
                .any(|grant| grant == "authorization_code")
                || request.grant_types.iter().any(|grant| {
                    !matches!(grant.as_str(), "authorization_code" | "refresh_token")
                })))
        || (!request.response_types.is_empty() && request.response_types != ["code".to_owned()])
        || (!request.token_endpoint_auth_method.is_empty()
            && request.token_endpoint_auth_method != "none")
        || (!request.application_type.is_empty()
            && !matches!(request.application_type.as_str(), "native" | "web"))
    {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    let Ok(client_id) = random_token(24) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let name = if request.client_name.trim().is_empty() {
        "MCP client".to_owned()
    } else {
        request.client_name.trim().chars().take(120).collect()
    };
    if name.chars().any(char::is_control) {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_client_metadata");
    }
    let database = match state.inner.client_database.lock() {
        Ok(bound) => bound.clone(),
        Err(_) => return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    };
    if let Some(database) = database {
        let record = NewOAuthClientRecord {
            issuer: state.inner.public_url.clone(),
            client_id: client_id.clone(),
            redirect_uris: request.redirect_uris.clone(),
            client_name: name.clone(),
            registered_at_utc: crate::contracts::UtcTimestamp::now().to_rfc3339(),
        };
        let registered =
            register_persistent_client(Arc::clone(&state.inner), &database, record).await;
        if registered.is_err() {
            return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        }
    } else {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        grants.prune(Instant::now());
        if grants
            .insert_client_bounded(
                client_id.clone(),
                Client {
                    redirect_uris: request.redirect_uris.clone(),
                    display_name: name.clone(),
                    registration_order: 0,
                    pinned: false,
                },
            )
            .is_err()
        {
            return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        }
    }
    json_response(
        StatusCode::CREATED,
        &RegistrationResponse {
            client_id,
            redirect_uris: request.redirect_uris,
            client_name: name,
            grant_types: ["authorization_code", "refresh_token"],
            response_types: ["code"],
            token_endpoint_auth_method: "none",
        },
    )
}

async fn authorize(State(state): State<OAuthState>, RawQuery(query): RawQuery) -> Response {
    let Some(query) = query else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Ok(params) = parse_form(&query) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let required = |name: &str| params.get(name).filter(|value| !value.is_empty());
    let (Some(client_id), Some(redirect_uri), Some(state_param), Some(resource), Some(challenge)) = (
        required("client_id"),
        required("redirect_uri"),
        required("state"),
        required("resource"),
        required("code_challenge"),
    ) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    if params.get("response_type").map(String::as_str) != Some("code")
        || params.get("code_challenge_method").map(String::as_str) != Some("S256")
        || resource != &state.inner.resource
        || challenge.len() != 43
        || !challenge.bytes().all(is_base64url_byte)
    {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Some(permissions) = state
        .inner
        .consent_policy
        .approved_permissions(params.get("scope").map(String::as_str))
    else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_scope");
    };
    let (client_name, redirect_registered) = {
        let Ok(grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        if grants.reserved_client_evictions.contains(client_id) {
            return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
        }
        match grants.clients.get(client_id) {
            Some(client) => (
                client.display_name.clone(),
                client.redirect_uris.iter().any(|uri| uri == redirect_uri),
            ),
            None => return oauth_error(StatusCode::BAD_REQUEST, "unauthorized_client"),
        }
    };
    if !redirect_registered {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Ok(flow_id) = random_token(24) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let Ok(csrf) = random_token(24) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let pending = PendingApproval {
        permissions,
        client_id: client_id.clone(),
        redirect_uri: redirect_uri.clone(),
        state: state_param.clone(),
        resource: resource.clone(),
        code_challenge: challenge.clone(),
        csrf: csrf.clone(),
        expires_at: Instant::now() + APPROVAL_TTL,
    };
    {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        grants.prune(Instant::now());
        if grants
            .insert_pending_bounded(flow_id.clone(), pending)
            .is_err()
        {
            return oauth_error(StatusCode::BAD_REQUEST, "unauthorized_client");
        }
    }
    let managed_send_gate_bound = state
        .inner
        .managed_live_order_control
        .lock()
        .is_ok_and(|service| service.is_some());
    consent_response(consent_page(
        &client_name,
        redirect_uri,
        &flow_id,
        &csrf,
        permissions,
        state.inner.consent_policy,
        managed_send_gate_bound,
    ))
}

async fn approve(State(state): State<OAuthState>, RawForm(body): RawForm) -> Response {
    let Ok(text) = std::str::from_utf8(&body) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Ok(params) = parse_form(text) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let (Some(flow_id), Some(csrf), Some(raw_owner_code)) = (
        params.get("flow_id"),
        params.get("csrf"),
        params.get("owner_code"),
    ) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let owner_code = raw_owner_code.trim();
    let Ok(code) = random_token(32) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let redirect = {
        let Ok(mut grants) = state.inner.grants.lock() else {
            return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
        };
        match grants.approve_pending(
            ApprovalRequest {
                flow_id,
                csrf,
                owner_code,
                expected_owner: &state.inner.owner_code,
            },
            code.clone(),
            Instant::now(),
        ) {
            Ok(redirect) => redirect,
            Err(GrantError::AccessDenied) => {
                return consent_response_with_status(
                    StatusCode::UNAUTHORIZED,
                    r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>승인 실패</title></head>
<body style="font-family:-apple-system,sans-serif;max-width:560px;margin:60px auto;padding:0 20px;line-height:1.6">
<h2 style="color:#d32f2f">승인 코드가 올바르지 않습니다</h2>
<p>입력하신 운영자 승인 코드가 현재 실행 중인 Sky Backcraft 앱의 코드와 일치하지 않습니다.</p>
<ol style="padding-left:20px">
<li>macOS 상단 메뉴 막대의 <strong>Sky Backcraft 아이콘</strong>을 클릭하세요.</li>
<li><strong>'OAuth 로그인 코드 복사'</strong>를 클릭하여 최신 코드를 복사하세요.</li>
<li>연결하려는 프로그램(ChatGPT, Cursor, Claude Desktop 등)에서 다시 연결을 시도하여 열리는 새 승인 창에 붙여넣으세요.</li>
</ol>
<p style="color:#888;font-size:13px">※ 앱이 재시작되면 보안을 위해 승인 코드가 새로 생성됩니다.</p>
</body></html>"#
                        .into(),
                );
            }
            Err(GrantError::LockedOut) => {
                let mut response = consent_response_with_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>승인 일시 차단</title></head>
<body style="font-family:-apple-system,sans-serif;max-width:560px;margin:60px auto;padding:0 20px;line-height:1.6">
<h2 style="color:#d32f2f">연속 승인 실패로 일시 차단되었습니다</h2>
<p>운영자 승인 코드가 5회 연속 일치하지 않아 보안을 위해 5분 동안 승인 요청이 차단됩니다.</p>
<p>잠시 후 Sky Backcraft 앱에서 최신 승인 코드를 확인해 다시 시도하세요.</p>
</body></html>"#
                        .into(),
                );
                if let Ok(value) = axum::http::HeaderValue::from_str(
                    &OWNER_AUTH_LOCKOUT_DURATION.as_secs().to_string(),
                ) {
                    response.headers_mut().insert(header::RETRY_AFTER, value);
                }
                return response;
            }
            Err(error) => return grant_error_response(error),
        }
    };
    let location = append_query(
        &redirect.redirect_uri,
        &[
            ("code", &code),
            ("state", &redirect.state),
            ("iss", &state.inner.public_url),
        ],
    );
    let mut response = Redirect::to(&location).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    headers.insert(
        header::PRAGMA,
        axum::http::HeaderValue::from_static("no-cache"),
    );
    headers.insert(
        header::HeaderName::from_static("referrer-policy"),
        axum::http::HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("x-content-type-options"),
        axum::http::HeaderValue::from_static("nosniff"),
    );
    response
}

async fn approve_get() -> Response {
    consent_response_with_status(
        StatusCode::OK,
        r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>Sky Backcraft 승인 안내</title></head>
<body style="font-family:-apple-system,sans-serif;max-width:560px;margin:60px auto;padding:0 20px;line-height:1.6">
<h2>새로고침되었거나 만료된 승인 페이지입니다</h2>
<p>이 주소는 일회용 승인 처리 페이지이므로 직접 접속하거나 새로고침할 수 없습니다.</p>
<ol style="padding-left:20px">
<li>현재 브라우저 탭을 닫아주세요.</li>
<li>연결하려는 프로그램(ChatGPT, Cursor, Claude Desktop 등)에서 다시 <strong>Connect</strong>를 눌러 새로운 승인 창을 띄워주세요.</li>
<li>macOS 상단 메뉴 막대의 Sky Backcraft 아이콘 &gt; <strong>'OAuth 로그인 코드 복사'</strong>를 클릭하여 복사된 64자리 코드를 새 창에 붙여넣어 주세요.</li>
</ol>
</body></html>"#
            .into(),
    )
}

async fn token(State(state): State<OAuthState>, RawForm(body): RawForm) -> Response {
    let Ok(text) = std::str::from_utf8(&body) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Ok(params) = parse_form(text) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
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
    if state.inner.consent_policy == OAuthConsentPolicy::FullTradingOnOwnerApproval
        && permissions.can_control_trading()
        && enable_managed_live_order_sending_after_consent(&state, client_id, code, resource)
            .await
            .is_err()
    {
        discard_unreturned_tokens(&state, &access_token, &refresh_token);
        return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
    }
    let Ok(client_database) = state
        .inner
        .client_database
        .lock()
        .map(|bound| bound.clone())
    else {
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

async fn refresh_token(state: &OAuthState, params: &HashMap<String, String>) -> Response {
    let requested_permissions = match params.get("scope") {
        Some(scope) => match OAuthPermissions::parse(
            Some(scope),
            state.inner.consent_policy.supports_trading_scopes(),
        ) {
            Some(permissions) => Some(permissions),
            None => return oauth_error(StatusCode::BAD_REQUEST, "invalid_scope"),
        },
        None => None,
    };
    let (Some(refresh_token), Some(client_id), Some(resource)) = (
        params.get("refresh_token"),
        params.get("client_id"),
        params.get("resource"),
    ) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let (Ok(access_token), Ok(next_refresh)) = (random_token(32), random_token(32)) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let Ok(memory_rotation) = rotate_in_memory_refresh(
        state,
        RefreshRequest {
            requested_permissions,
            refresh_token,
            client_id,
            resource,
            expected_resource: &state.inner.resource,
        },
        &IssuedTokenPair {
            access_token: access_token.clone(),
            refresh_token: next_refresh.clone(),
        },
    ) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let Ok(client_database) = state.inner.client_database.lock().map(|b| b.clone()) else {
        return oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error");
    };
    let permissions = match memory_rotation {
        Ok((permissions, previous_grant)) => {
            if let Some(database) = &client_database
                && rotate_persistent_refresh_grant(
                    state,
                    database,
                    refresh_token,
                    &next_refresh,
                    client_id,
                    &state.inner.resource,
                    requested_permissions,
                )
                .await
                .is_err()
            {
                restore_failed_refresh_rotation(
                    state,
                    &access_token,
                    &next_refresh,
                    refresh_token,
                    previous_grant,
                );
                return oauth_error(StatusCode::SERVICE_UNAVAILABLE, "temporarily_unavailable");
            }
            permissions
        }
        Err(GrantError::InvalidGrant) => {
            let Some(database) = &client_database else {
                return grant_error_response(GrantError::InvalidGrant);
            };
            match rotate_persistent_refresh_after_restart(PersistentRefreshContext {
                state,
                database,
                requested_permissions,
                refresh_token,
                client_id,
                resource,
                access_token: &access_token,
                next_refresh: &next_refresh,
            })
            .await
            {
                Ok(permissions) => permissions,
                Err(error) => return grant_error_response(error),
            }
        }
        Err(error) => return grant_error_response(error),
    };
    token_response(
        StatusCode::OK,
        &serde_json::json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": TOKEN_TTL.as_secs(),
            "scope": permissions.scope(),
            "refresh_token": next_refresh
        }),
    )
}

fn rotate_in_memory_refresh(
    state: &OAuthState,
    request: RefreshRequest<'_>,
    issued: &IssuedTokenPair,
) -> Result<Result<(OAuthPermissions, AccessToken), GrantError>, ()> {
    let mut grants = state.inner.grants.lock().map_err(|_| ())?;
    Ok(grants.rotate_refresh(request, issued, Instant::now()))
}

fn restore_failed_refresh_rotation(
    state: &OAuthState,
    access_token: &str,
    next_refresh: &str,
    refresh_token: &str,
    previous_grant: AccessToken,
) {
    if let Ok(mut grants) = state.inner.grants.lock() {
        grants.tokens.remove(&token_sha256_hex(access_token));
        grants
            .refresh_tokens
            .remove(&token_sha256_hex(next_refresh));
        if grants.clients.contains_key(&previous_grant.client_id)
            && grants
                .refresh_tokens
                .len()
                .saturating_add(grants.reserved_token_pairs)
                < MAX_TOKENS
        {
            grants
                .refresh_tokens
                .insert(token_sha256_hex(refresh_token), previous_grant);
        }
    }
}

fn token_sha256_hex(token: &str) -> String {
    crate::contracts::ContentHash::of_bytes(token.as_bytes())
        .as_str()
        .to_owned()
}

fn epoch_now_and_refresh_expiry() -> (i64, i64) {
    let now = chrono::Utc::now().timestamp();
    let ttl = i64::try_from(REFRESH_TOKEN_TTL.as_secs()).unwrap_or(30 * 24 * 3_600);
    (now, now.saturating_add(ttl))
}

async fn persist_refresh_grant(
    state: &OAuthState,
    database: &DatabaseHandle,
    client_id: &str,
    resource: &str,
    permissions: OAuthPermissions,
    refresh_token: &str,
) -> Result<(), crate::contracts::LabError> {
    let (now_secs, expires_at_epoch_secs) = epoch_now_and_refresh_expiry();
    let record = NewOAuthRefreshGrantRecord {
        issuer: state.inner.public_url.clone(),
        token_sha256: state.persistent_refresh_hash(refresh_token),
        client_id: client_id.into(),
        resource: resource.into(),
        scope: permissions.scope().into(),
        expires_at_epoch_secs,
    };
    database
        .call("oauth_store_refresh_grant", move |store| {
            store.store_oauth_refresh_grant(&record, now_secs, MAX_TOKENS)
        })
        .await?;
    if let Ok(mut grants) = state.inner.grants.lock()
        && grants.clients.contains_key(client_id)
    {
        grants
            .persisted_refresh_clients
            .insert(client_id.into(), Instant::now() + REFRESH_TOKEN_TTL);
    }
    Ok(())
}

async fn rotate_persistent_refresh_grant(
    state: &OAuthState,
    database: &DatabaseHandle,
    old_refresh: &str,
    next_refresh: &str,
    client_id: &str,
    resource: &str,
    requested_permissions: Option<OAuthPermissions>,
) -> Result<
    Option<backcraft_storage::storage::StoredOAuthRefreshGrantRecord>,
    crate::contracts::LabError,
> {
    let (now_secs, expires_at_epoch_secs) = epoch_now_and_refresh_expiry();
    let issuer = state.inner.public_url.clone();
    let old_sha = state.persistent_refresh_hash(old_refresh);
    let requested_scope = requested_permissions.map(|perm| perm.scope().to_owned());
    let next = NewOAuthRefreshGrantRecord {
        issuer: issuer.clone(),
        token_sha256: state.persistent_refresh_hash(next_refresh),
        client_id: client_id.into(),
        resource: resource.into(),
        scope: String::new(),
        expires_at_epoch_secs,
    };
    database
        .call("oauth_rotate_refresh_grant", move |store| {
            store.rotate_oauth_refresh_grant(
                &issuer,
                &old_sha,
                &next,
                requested_scope.as_deref(),
                now_secs,
            )
        })
        .await
}

struct PersistentRefreshContext<'a> {
    state: &'a OAuthState,
    database: &'a DatabaseHandle,
    requested_permissions: Option<OAuthPermissions>,
    refresh_token: &'a str,
    client_id: &'a str,
    resource: &'a str,
    access_token: &'a str,
    next_refresh: &'a str,
}

fn reserve_persistent_refresh_slot(state: &OAuthState, client_id: &str) -> Result<(), GrantError> {
    let mut grants = state
        .inner
        .grants
        .lock()
        .map_err(|_| GrantError::Capacity)?;
    grants.prune(Instant::now());
    if !grants.clients.contains_key(client_id) {
        return Err(GrantError::InvalidGrant);
    }
    if grants
        .tokens
        .len()
        .saturating_add(grants.reserved_token_pairs)
        >= MAX_TOKENS
        || grants
            .refresh_tokens
            .len()
            .saturating_add(grants.reserved_token_pairs)
            >= MAX_TOKENS
    {
        return Err(GrantError::Capacity);
    }
    grants.reserved_token_pairs = grants.reserved_token_pairs.saturating_add(1);
    Ok(())
}

async fn rotate_persistent_refresh_after_restart(
    ctx: PersistentRefreshContext<'_>,
) -> Result<OAuthPermissions, GrantError> {
    if ctx.resource != ctx.state.inner.resource {
        return Err(GrantError::InvalidGrant);
    }
    reserve_persistent_refresh_slot(ctx.state, ctx.client_id)?;
    let rotation_result = rotate_persistent_refresh_grant(
        ctx.state,
        ctx.database,
        ctx.refresh_token,
        ctx.next_refresh,
        ctx.client_id,
        ctx.resource,
        ctx.requested_permissions,
    )
    .await;
    finalize_persistent_refresh_after_restart(&ctx, rotation_result)
}

fn finalize_persistent_refresh_after_restart(
    ctx: &PersistentRefreshContext<'_>,
    rotation_result: Result<
        Option<backcraft_storage::storage::StoredOAuthRefreshGrantRecord>,
        crate::contracts::LabError,
    >,
) -> Result<OAuthPermissions, GrantError> {
    let now = Instant::now();
    let mut grants = ctx
        .state
        .inner
        .grants
        .lock()
        .map_err(|_| GrantError::Capacity)?;
    grants.reserved_token_pairs = grants.reserved_token_pairs.saturating_sub(1);
    grants.prune(now);
    let stored = match rotation_result {
        Ok(Some(stored)) => stored,
        Ok(None) => {
            if !grants
                .refresh_tokens
                .values()
                .any(|grant| grant.client_id == ctx.client_id)
            {
                grants.persisted_refresh_clients.remove(ctx.client_id);
            }
            return Err(GrantError::InvalidGrant);
        }
        Err(_) => return Err(GrantError::Capacity),
    };
    let Some(permissions) = OAuthPermissions::parse(
        Some(&stored.scope),
        ctx.state.inner.consent_policy.supports_trading_scopes(),
    ) else {
        return Err(GrantError::InvalidGrant);
    };
    if ctx
        .requested_permissions
        .is_some_and(|req| req != permissions)
    {
        return Err(GrantError::InvalidScope);
    }
    if !grants.clients.contains_key(ctx.client_id) {
        return Err(GrantError::InvalidGrant);
    }
    if grants
        .tokens
        .len()
        .saturating_add(grants.reserved_token_pairs)
        >= MAX_TOKENS
        || grants
            .refresh_tokens
            .len()
            .saturating_add(grants.reserved_token_pairs)
            >= MAX_TOKENS
    {
        return Err(GrantError::Capacity);
    }
    grants
        .persisted_refresh_clients
        .insert(ctx.client_id.into(), now + REFRESH_TOKEN_TTL);
    grants.tokens.insert(
        token_sha256_hex(ctx.access_token),
        AccessToken {
            permissions,
            client_id: ctx.client_id.into(),
            resource: ctx.state.inner.resource.clone(),
            expires_at: now + TOKEN_TTL,
        },
    );
    grants.refresh_tokens.insert(
        token_sha256_hex(ctx.next_refresh),
        AccessToken {
            permissions,
            client_id: ctx.client_id.into(),
            resource: ctx.state.inner.resource.clone(),
            expires_at: now + REFRESH_TOKEN_TTL,
        },
    );
    Ok(permissions)
}

fn consent_page(
    client_name: &str,
    redirect_uri: &str,
    flow_id: &str,
    csrf: &str,
    permissions: OAuthPermissions,
    consent_policy: OAuthConsentPolicy,
    managed_send_gate_bound: bool,
) -> String {
    format!(
        "<!doctype html><html lang=\"ko\"><head><meta charset=\"utf-8\"><title>Sky Backcraft 승인</title></head>\
         <body style=\"font-family:-apple-system,sans-serif;max-width:560px;margin:60px auto;padding:0 20px;line-height:1.6\">\
         <h2>Sky Backcraft MCP 연결 승인</h2><p><strong>{}</strong> 앱이 Sky Backcraft MCP에 접근하려고 합니다.</p>\
         <p>승인 후 부여될 권한: {}</p><p>{}</p>\
         <p style=\"word-break:break-all;color:#555\">돌아갈 주소: {}</p>\
         <form method=\"post\" action=\"/authorize/approve\">\
         <input type=\"hidden\" name=\"flow_id\" value=\"{}\"><input type=\"hidden\" name=\"csrf\" value=\"{}\">\
         <label for=\"owner_code\" style=\"font-weight:600\">앱에 표시된 운영자 승인 코드</label>\
         <p style=\"font-size:13px;color:#666;margin:4px 0 8px 0\">macOS 상단 메뉴 막대 아이콘 &gt; <strong>'OAuth 로그인 코드 복사'</strong>를 클릭하여 복사된 64자리 코드를 붙여넣으세요.</p>\
         <input id=\"owner_code\" name=\"owner_code\" type=\"password\" autocomplete=\"one-time-code\" required style=\"display:block;width:100%;padding:10px;margin:8px 0;box-sizing:border-box\">\
         <button type=\"submit\" style=\"padding:10px 18px;cursor:pointer\">{}</button></form></body></html>",
        html_escape(client_name),
        html_escape(permissions.scope()),
        html_escape(consent_policy.consent_description(permissions, managed_send_gate_bound)),
        html_escape(redirect_uri),
        html_escape(flow_id),
        html_escape(csrf),
        html_escape(consent_policy.consent_button_label(permissions, managed_send_gate_bound))
    )
}

fn oauth_error(status: StatusCode, error: &'static str) -> Response {
    json_response(status, &serde_json::json!({ "error": error }))
}

fn oauth_error_with_retry_after(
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

fn grant_error_response(error: GrantError) -> Response {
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

fn token_response(status: StatusCode, value: &impl Serialize) -> Response {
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

fn consent_response(body: String) -> Response {
    consent_response_with_status(StatusCode::OK, body)
}

fn consent_response_with_status(status: StatusCode, body: String) -> Response {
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

fn json_response(status: StatusCode, value: &impl Serialize) -> Response {
    let body =
        serde_json::to_vec(&value).unwrap_or_else(|_| b"{\"error\":\"server_error\"}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-content-type-options", "nosniff")
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| Response::new(axum::body::Body::empty()))
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .filter(|value| !value.is_empty())
}

fn parse_public_origin(value: &str) -> Option<String> {
    let uri = value.parse::<Uri>().ok()?;
    if uri.scheme_str() != Some("https") || uri.query().is_some() || uri.path() != "/" {
        return None;
    }
    let authority = uri.authority()?;
    valid_authority(authority).then(|| authority.as_str().to_owned())
}

fn valid_redirect_uri(value: &str) -> bool {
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

fn parse_form(input: &str) -> Result<HashMap<String, String>, ()> {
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
                let pair = bytes.get(index + 1..index + 3).ok_or(())?;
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

fn append_query(base: &str, values: &[(&str, &str)]) -> String {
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

fn percent_encode(value: &str) -> String {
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

fn random_token(byte_count: usize) -> Result<String, ()> {
    let mut bytes = vec![0_u8; byte_count];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|_| ())?;
    Ok(backcraft_upbit::upbit::auth::base64url_encode(&bytes))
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

fn is_base64url_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

fn is_pkce_verifier_byte(byte: u8) -> bool {
    is_base64url_byte(byte) || matches!(byte, b'.' | b'~')
}

fn html_escape(value: &str) -> String {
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

    fn test_client(registration_order: u64) -> Client {
        Client {
            redirect_uris: vec!["http://127.0.0.1/callback".into()],
            display_name: "Test client".into(),
            registration_order,
            pinned: false,
        }
    }

    fn test_pending(client_id: &str, expires_at: Instant) -> PendingApproval {
        PendingApproval {
            permissions: OAuthPermissions::Research,
            client_id: client_id.into(),
            redirect_uri: "http://127.0.0.1/callback".into(),
            state: "state".into(),
            resource: "https://skybackcraft.store/mcp".into(),
            code_challenge: "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into(),
            csrf: "csrf".into(),
            expires_at,
        }
    }

    fn test_access(client_id: &str, expires_at: Instant) -> AccessToken {
        AccessToken {
            permissions: OAuthPermissions::Research,
            client_id: client_id.into(),
            resource: "https://skybackcraft.store/mcp".into(),
            expires_at,
        }
    }

    #[test]
    fn base64url_matches_pkce_reference_vector() {
        let digest = Sha256::digest(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(
            backcraft_upbit::upbit::auth::base64url_encode(&digest),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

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
    }

    #[test]
    fn constant_time_comparison_checks_length_and_content() {
        assert!(constant_time_eq(b"owner-code", b"owner-code"));
        assert!(!constant_time_eq(b"owner-code", b"owner-codf"));
        assert!(!constant_time_eq(b"owner-code", b"owner-code-long"));
    }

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

        assert!(grants.valid_access_token("valid", "https://skybackcraft.store/mcp", now));
        assert!(grants.pending.contains_key("pending"));
        assert!(!grants.valid_access_token("expired", "https://skybackcraft.store/mcp", now));
        assert!(!grants.tokens.contains_key(&token_sha256_hex("expired")));
        assert!(grants.tokens.contains_key(&token_sha256_hex("valid")));
        assert!(!grants.tokens.contains_key("valid"));
    }

    #[test]
    fn invalid_approval_and_pkce_consume_their_one_use_grants() {
        let now = Instant::now();
        let mut grants = Grants::default();
        grants
            .pending
            .insert("flow".into(), test_pending("client", now + APPROVAL_TTL));
        let denied = grants.approve_pending(
            ApprovalRequest {
                flow_id: "flow",
                csrf: "csrf",
                owner_code: "wrong-owner-code",
                expected_owner: "owner-code-123456",
            },
            "unused-code".into(),
            now,
        );
        assert!(matches!(denied, Err(GrantError::AccessDenied)));
        assert!(!grants.pending.contains_key("flow"));

        grants.codes.insert(
            "code".into(),
            AuthorizationCode {
                permissions: OAuthPermissions::Research,
                client_id: "client".into(),
                redirect_uri: "http://127.0.0.1/callback".into(),
                resource: "https://skybackcraft.store/mcp".into(),
                code_challenge: "expected-challenge".into(),
                expires_at: now + CODE_TTL,
            },
        );
        let denied = grants.redeem_code(
            CodeRedemption {
                code: "code",
                client_id: "client",
                redirect_uri: "http://127.0.0.1/callback",
                resource: "https://skybackcraft.store/mcp",
                expected_resource: "https://skybackcraft.store/mcp",
                challenge: "wrong-challenge",
            },
            &IssuedTokenPair {
                access_token: "unused-access".into(),
                refresh_token: "unused-refresh".into(),
            },
            now,
        );
        assert!(matches!(denied, Err(GrantError::InvalidGrant)));
        assert!(!grants.codes.contains_key("code"));
        assert!(grants.tokens.is_empty());
        assert!(grants.refresh_tokens.is_empty());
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

    #[test]
    fn client_capacity_evicts_oldest_unused_but_preserves_live_grants() {
        let now = Instant::now();
        let mut grants = Grants::default();
        for index in 0..MAX_CLIENTS {
            let inserted = grants.insert_client_bounded(
                format!("client-{index}"),
                Client {
                    redirect_uris: vec!["http://127.0.0.1/callback".into()],
                    display_name: format!("Client {index}"),
                    registration_order: 0,
                    pinned: false,
                },
            );
            assert!(inserted.is_ok());
        }
        grants.refresh_tokens.insert(
            "active-refresh".into(),
            AccessToken {
                permissions: OAuthPermissions::Research,
                client_id: "client-0".into(),
                resource: "https://skybackcraft.store/mcp".into(),
                expires_at: now + Duration::from_hours(1),
            },
        );

        assert!(
            grants
                .insert_client_bounded(
                    "new-client".into(),
                    Client {
                        redirect_uris: vec!["http://127.0.0.1/callback".into()],
                        display_name: "New client".into(),
                        registration_order: 0,
                        pinned: false,
                    },
                )
                .is_ok()
        );
        assert_eq!(grants.clients.len(), MAX_CLIENTS);
        assert!(grants.clients.contains_key("client-0"));
        assert!(!grants.clients.contains_key("client-1"));
        assert!(grants.clients.contains_key("new-client"));
    }

    #[tokio::test]
    async fn code_capacity_rejection_preserves_pending_approval() {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .unwrap_or_else(|error| unreachable!("valid test state: {error}"));
        let now = Instant::now();
        {
            let mut grants = state
                .inner
                .grants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            grants
                .pending
                .insert("flow".into(), test_pending("client", now + APPROVAL_TTL));
            for index in 0..MAX_CODES {
                grants.codes.insert(
                    format!("code-{index}"),
                    AuthorizationCode {
                        permissions: OAuthPermissions::Research,
                        client_id: "other".into(),
                        redirect_uri: "http://127.0.0.1/callback".into(),
                        resource: "https://skybackcraft.store/mcp".into(),
                        code_challenge: "challenge".into(),
                        expires_at: now + CODE_TTL,
                    },
                );
            }
        }
        let response = approve(
            State(state.clone()),
            RawForm(axum::body::Bytes::from_static(
                b"flow_id=flow&csrf=csrf&owner_code=owner-code-123456",
            )),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(grants.pending.contains_key("flow"));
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

    #[tokio::test]
    async fn access_capacity_rejection_preserves_refresh_token() {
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
            grants.refresh_tokens.insert(
                token_sha256_hex("refresh"),
                test_access("client", now + REFRESH_TOKEN_TTL),
            );
            for index in 0..MAX_TOKENS {
                grants.tokens.insert(
                    token_sha256_hex(&format!("access-{index}")),
                    test_access("other", now + TOKEN_TTL),
                );
            }
        }
        let params = parse_form(concat!(
            "grant_type=refresh_token&client_id=client&refresh_token=refresh&",
            "resource=https://skybackcraft.store/mcp"
        ))
        .unwrap_or_else(|()| unreachable!("valid test form"));
        let response = refresh_token(&state, &params).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            grants
                .refresh_tokens
                .contains_key(&token_sha256_hex("refresh"))
        );
    }

    #[test]
    fn registration_pressure_evicts_pending_only_client_but_preserves_issued_client() {
        let now = Instant::now();
        let mut grants = Grants::default();
        for index in 0..MAX_CLIENTS {
            let client_id = format!("client-{index}");
            grants.clients.insert(
                client_id.clone(),
                test_client(u64::try_from(index).unwrap_or(u64::MAX)),
            );
            grants.pending.insert(
                format!("flow-{index}"),
                test_pending(&client_id, now + APPROVAL_TTL),
            );
        }
        grants.next_registration_order = u64::try_from(MAX_CLIENTS).unwrap_or(u64::MAX);
        grants.codes.insert(
            "issued-code".into(),
            AuthorizationCode {
                permissions: OAuthPermissions::Research,
                client_id: "client-0".into(),
                redirect_uri: "http://127.0.0.1/callback".into(),
                resource: "https://skybackcraft.store/mcp".into(),
                code_challenge: "challenge".into(),
                expires_at: now + CODE_TTL,
            },
        );

        assert!(
            grants
                .insert_client_bounded("new-client".into(), test_client(0))
                .is_ok()
        );
        assert!(grants.clients.contains_key("client-0"));
        assert!(grants.pending.contains_key("flow-0"));
        assert!(!grants.clients.contains_key("client-1"));
        assert!(!grants.pending.contains_key("flow-1"));
        assert!(grants.clients.contains_key("new-client"));
    }

    #[tokio::test]
    async fn pending_capacity_replaces_oldest_unapproved_flow() {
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
            for index in 0..MAX_PENDING_APPROVALS {
                grants.pending.insert(
                    format!("flow-{index}"),
                    test_pending(
                        "other",
                        now + Duration::from_mins(1)
                            + Duration::from_secs(u64::try_from(index).unwrap_or(u64::MAX)),
                    ),
                );
            }
        }
        let query = concat!(
            "response_type=code&client_id=client&",
            "redirect_uri=http://127.0.0.1/callback&state=new-state&",
            "resource=https://skybackcraft.store/mcp&",
            "code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&",
            "code_challenge_method=S256"
        );
        let response = authorize(State(state.clone()), RawQuery(Some(query.into()))).await;
        assert_eq!(response.status(), StatusCode::OK);
        let grants = state
            .inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(grants.pending.len(), MAX_PENDING_APPROVALS);
        assert!(!grants.pending.contains_key("flow-0"));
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
            auth_header.contains("resource_metadata=\"https://skybackcraft.store/.well-known/oauth-protected-resource\""),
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
                "INSUFFICIENT_SCOPE: Trading order execution requires 'trading:control' scope"
                    .into(),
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
            auth_header.contains("resource_metadata=\"https://skybackcraft.store/.well-known/oauth-protected-resource\""),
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
            invalid_auth.contains(
                "error_description=\"Access token is unrecognized, revoked, or invalid\""
            )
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
        let missing_resp =
            diagnostic_to_http_response(&missing_err, &state.resource_metadata_url());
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
        let expired_resp =
            diagnostic_to_http_response(&expired_err, &state.resource_metadata_url());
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
        let invalid_resp =
            diagnostic_to_http_response(&invalid_err, &state.resource_metadata_url());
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

    #[tokio::test]
    async fn owner_code_lockout_blocks_after_five_consecutive_failures_and_resets_on_success() {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .expect("valid OAuthState");
        let now = Instant::now();

        // 4 failures followed by 1 valid approval must reset the consecutive counter.
        {
            let mut grants = state.inner.grants.lock().expect("lock grants");
            for attempt in 0..4 {
                let flow_id = format!("reset-fail-{attempt}");
                grants
                    .pending
                    .insert(flow_id.clone(), test_pending("client", now + APPROVAL_TTL));
                let result = grants.approve_pending(
                    ApprovalRequest {
                        flow_id: &flow_id,
                        csrf: "csrf",
                        owner_code: "wrong-code",
                        expected_owner: &state.inner.owner_code,
                    },
                    format!("unused-{attempt}"),
                    now,
                );
                assert!(matches!(result, Err(GrantError::AccessDenied)));
            }
            grants.pending.insert(
                "reset-ok".into(),
                test_pending("client", now + APPROVAL_TTL),
            );
            let ok = grants.approve_pending(
                ApprovalRequest {
                    flow_id: "reset-ok",
                    csrf: "csrf",
                    owner_code: "owner-code-123456",
                    expected_owner: &state.inner.owner_code,
                },
                "valid-code".into(),
                now,
            );
            assert!(ok.is_ok());
            assert_eq!(grants.owner_auth_consecutive_failures, 0);
            assert!(grants.owner_auth_locked_until.is_none());
        }

        // 5 consecutive failures arm the 5-minute lockout; subsequent attempts return 429 even with valid code.
        for attempt in 0..5 {
            let flow_id = format!("lock-fail-{attempt}");
            {
                let mut grants = state.inner.grants.lock().expect("lock grants");
                grants
                    .pending
                    .insert(flow_id.clone(), test_pending("client", now + APPROVAL_TTL));
            }
            let response = approve(
                State(state.clone()),
                RawForm(axum::body::Bytes::from(format!(
                    "flow_id={flow_id}&csrf=csrf&owner_code=wrong-owner-code"
                ))),
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }

        {
            let mut grants = state.inner.grants.lock().expect("lock grants");
            grants.pending.insert(
                "locked-valid".into(),
                test_pending("client", now + APPROVAL_TTL),
            );
        }
        let locked = approve(
            State(state.clone()),
            RawForm(axum::body::Bytes::from_static(
                b"flow_id=locked-valid&csrf=csrf&owner_code=owner-code-123456",
            )),
        )
        .await;
        assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(locked.headers().contains_key(header::RETRY_AFTER));
    }

    #[tokio::test]
    async fn dcr_register_is_rate_limited_to_five_per_minute() {
        let state = OAuthState::new("https://skybackcraft.store", "owner-code-123456".into())
            .expect("valid OAuthState");
        for index in 0..MAX_DCR_REQUESTS_PER_WINDOW {
            let response = register(
                State(state.clone()),
                serde_json::json!({
                    "redirect_uris": ["http://127.0.0.1/callback"],
                    "client_name": format!("Rate Client {index}")
                })
                .to_string(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::CREATED);
        }
        let limited = register(
            State(state.clone()),
            serde_json::json!({
                "redirect_uris": ["http://127.0.0.1/callback"],
                "client_name": "Sixth Client"
            })
            .to_string(),
        )
        .await;
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(limited.headers().contains_key(header::RETRY_AFTER));
    }
}

#[cfg(test)]
mod trading_tests;
#[cfg(test)]
mod wire_pins_tests;
