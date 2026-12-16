//! Bounded in-memory grant state: clients, pending approvals, one-use codes and
//! token records, with their expiry, capacity and owner-lockout rules.

use super::permissions::OAuthPermissions;
use super::secrets::{constant_time_eq, token_sha256_hex};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

pub(super) const MAX_CLIENTS: usize = 64;
pub(super) const MAX_PENDING_APPROVALS: usize = 128;
pub(super) const MAX_PENDING_APPROVALS_PER_CLIENT: usize = 8;
pub(super) const MAX_CODES: usize = 128;
pub(super) const MAX_TOKENS: usize = 128;
pub(super) const APPROVAL_TTL: Duration = Duration::from_mins(10);
pub(super) const CODE_TTL: Duration = Duration::from_mins(5);
pub(super) const TOKEN_TTL: Duration = Duration::from_hours(1);
pub(super) const REFRESH_TOKEN_TTL: Duration = Duration::from_hours(30 * 24);
const MAX_CONSECUTIVE_OWNER_AUTH_FAILURES: u32 = 5;
pub(super) const OWNER_AUTH_LOCKOUT_DURATION: Duration = Duration::from_mins(5);
pub(super) const MAX_DCR_REQUESTS_PER_WINDOW: usize = 5;
pub(super) const DCR_RATE_LIMIT_WINDOW: Duration = Duration::from_mins(1);

#[derive(Default)]
pub(super) struct Grants {
    pub(super) clients: HashMap<String, Client>,
    pub(super) next_registration_order: u64,
    pub(super) reserved_client_evictions: HashSet<String>,
    pub(super) reserved_token_pairs: usize,
    pub(super) persisted_refresh_clients: HashMap<String, Instant>,
    pub(super) pending: HashMap<String, PendingApproval>,
    pub(super) codes: HashMap<String, AuthorizationCode>,
    pub(super) tokens: HashMap<String, AccessToken>,
    pub(super) refresh_tokens: HashMap<String, AccessToken>,
    pub(super) owner_auth_consecutive_failures: u32,
    pub(super) owner_auth_locked_until: Option<Instant>,
    pub(super) dcr_requests: VecDeque<Instant>,
}

#[derive(Clone)]
pub(super) struct Client {
    pub(super) redirect_uris: Vec<String>,
    pub(super) display_name: String,
    pub(super) registration_order: u64,
    pub(super) pinned: bool,
}

pub(super) struct PendingApproval {
    pub(super) permissions: OAuthPermissions,
    pub(super) client_id: String,
    pub(super) redirect_uri: String,
    pub(super) state: String,
    pub(super) resource: String,
    pub(super) code_challenge: String,
    pub(super) csrf: String,
    pub(super) expires_at: Instant,
}

pub(super) struct AuthorizationCode {
    pub(super) permissions: OAuthPermissions,
    pub(super) client_id: String,
    pub(super) redirect_uri: String,
    pub(super) resource: String,
    pub(super) code_challenge: String,
    pub(super) expires_at: Instant,
}

pub(super) struct AccessToken {
    pub(super) permissions: OAuthPermissions,
    pub(super) client_id: String,
    pub(super) resource: String,
    pub(super) expires_at: Instant,
}

pub(super) struct ApprovalRedirect {
    pub(super) redirect_uri: String,
    pub(super) state: String,
}

#[derive(Clone, Copy)]
pub(super) enum GrantError {
    InvalidRequest,
    AccessDenied,
    InvalidGrant,
    InvalidScope,
    Capacity,
    LockedOut,
}

#[derive(Clone, Copy)]
pub(super) struct ApprovalRequest<'a> {
    pub(super) flow_id: &'a str,
    pub(super) csrf: &'a str,
    pub(super) owner_code: &'a str,
    pub(super) expected_owner: &'a str,
}

#[derive(Clone, Copy)]
pub(super) struct CodeRedemption<'a> {
    pub(super) code: &'a str,
    pub(super) client_id: &'a str,
    pub(super) redirect_uri: &'a str,
    pub(super) resource: &'a str,
    pub(super) expected_resource: &'a str,
    pub(super) challenge: &'a str,
}

#[derive(Clone, Copy)]
pub(super) struct RefreshRequest<'a> {
    pub(super) requested_permissions: Option<OAuthPermissions>,
    pub(super) refresh_token: &'a str,
    pub(super) client_id: &'a str,
    pub(super) resource: &'a str,
    pub(super) expected_resource: &'a str,
}

pub(super) struct IssuedTokenPair {
    pub(super) access_token: String,
    pub(super) refresh_token: String,
}

impl Grants {
    pub(super) fn prune(&mut self, now: Instant) {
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

    pub(super) fn insert_client_bounded(
        &mut self,
        client_id: String,
        mut client: Client,
    ) -> Result<(), ()> {
        let evict = self.client_eviction_candidate(&client_id)?;
        client.registration_order = self.next_registration_order;
        self.apply_client_insert(client_id, client, evict)
    }

    pub(super) fn reserve_client_eviction(
        &mut self,
        client_id: &str,
    ) -> Result<Option<String>, ()> {
        let candidate = self.client_eviction_candidate(client_id)?;
        if let Some(candidate) = &candidate
            && !self.reserved_client_evictions.insert(candidate.clone())
        {
            return Err(());
        }
        Ok(candidate)
    }

    pub(super) fn release_client_eviction(&mut self, candidate: Option<&str>) {
        if let Some(candidate) = candidate {
            self.reserved_client_evictions.remove(candidate);
        }
    }

    pub(super) fn apply_client_insert(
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

    pub(super) fn insert_pending_bounded(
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

    pub(super) fn try_take_dcr_slot(&mut self, now: Instant) -> bool {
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

    pub(super) fn approve_pending(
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

    pub(super) fn redeem_code(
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

    pub(super) fn rotate_refresh(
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth::test_fixtures::{test_client, test_pending};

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
}
