//! Grant records shared by the OAuth unit tests.

use super::grants::{AccessToken, Client, PendingApproval};
use super::permissions::OAuthPermissions;
use std::time::Instant;

pub(super) fn test_client(registration_order: u64) -> Client {
    Client {
        redirect_uris: vec!["http://127.0.0.1/callback".into()],
        display_name: "Test client".into(),
        registration_order,
        pinned: false,
    }
}

pub(super) fn test_pending(client_id: &str, expires_at: Instant) -> PendingApproval {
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

pub(super) fn test_access(client_id: &str, expires_at: Instant) -> AccessToken {
    AccessToken {
        permissions: OAuthPermissions::Research,
        client_id: client_id.into(),
        resource: "https://skybackcraft.store/mcp".into(),
        expires_at,
    }
}
