//! The verifier that issues operator approvals for trading-control commands.
//!
//! It holds the process's approval issuer in a private field and issues an
//! approval only after it has checked the request's evidence itself:
//!
//! - desktop exposure: the request carries a [`DesktopGateAttestation`], which
//!   the binary's desktop gate inserts after it has checked the Host header and
//!   the desktop bearer token of the loopback desktop listener;
//! - OAuth exposure with remote trading enabled: the request carries the OAuth
//!   grant the OAuth layer verified, and that grant has `trading:control`.
//!
//! Every other exposure, and a verifier built without the issuer, issues none.

use super::McpExposure;
use crate::oauth::OAuthPermissions;
use backcraft_runtime::control_services::{
    ApprovalEvidence, OperatorApproval, OperatorApprovalIssuer,
};
use rmcp::RoleServer;
use rmcp::service::RequestContext;
use std::sync::Arc;

/// Marks a request that passed the desktop listener's gate: its Host header
/// named the desktop listener and it presented the desktop bearer token. Only
/// the gate inserts it, as a request extension, before the request reaches the
/// MCP service.
#[derive(Clone, Copy, Debug)]
pub struct DesktopGateAttestation {
    _checked: (),
}

impl DesktopGateAttestation {
    /// For the desktop gate, after its Host and bearer-token checks passed.
    #[must_use]
    pub const fn after_gate_checks() -> Self {
        Self { _checked: () }
    }
}

#[derive(Clone, Default)]
pub(super) struct OperatorApprover {
    issuer: Option<Arc<OperatorApprovalIssuer>>,
}

impl OperatorApprover {
    pub(super) const fn new(issuer: Arc<OperatorApprovalIssuer>) -> Self {
        Self {
            issuer: Some(issuer),
        }
    }

    /// An approval for one command, when this request's evidence holds.
    pub(super) fn approve(
        &self,
        exposure: McpExposure,
        remote_trading_enabled: bool,
        context: &RequestContext<RoleServer>,
    ) -> Option<OperatorApproval> {
        let issuer = self.issuer.as_ref()?;
        let request = context.extensions.get::<axum::http::request::Parts>()?;
        let evidence = match exposure {
            McpExposure::Desktop
                if request.extensions.get::<DesktopGateAttestation>().is_some() =>
            {
                ApprovalEvidence::DesktopGate
            }
            McpExposure::OAuth
                if remote_trading_enabled
                    && request
                        .extensions
                        .get::<OAuthPermissions>()
                        .is_some_and(|grant| grant.can_control_trading()) =>
            {
                ApprovalEvidence::OAuthTradingControl
            }
            _ => return None,
        };
        Some(issuer.approve(evidence))
    }
}
