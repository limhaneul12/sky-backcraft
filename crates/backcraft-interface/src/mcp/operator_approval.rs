//! The verifier that issues operator approvals for trading-control commands.
//!
//! It holds the process's approval issuer in a private field and issues an
//! approval only after it has checked the request's evidence itself:
//!
//! - desktop exposure: the request carries a [`DesktopGateAttestation`], which
//!   the binary's desktop gate inserts after it has checked the Host header and
//!   the desktop bearer token of the loopback desktop listener;
//! - local trading exposure with local trading enabled: the request carries the
//!   [`LocalTradingRole`] that the loopback auth gate verified, and that role
//!   has `Control` capability.
//!
//! Every other exposure, and a verifier built without the issuer, issues none.

use super::McpExposure;
use crate::local_auth::LocalTradingRole;
use backcraft_runtime::control_services::{OperatorApproval, OperatorApprovalIssuer};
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
        trading_enabled: bool,
        context: &RequestContext<RoleServer>,
    ) -> Option<OperatorApproval> {
        let issuer = self.issuer.as_ref()?;
        let request = context.extensions.get::<axum::http::request::Parts>()?;
        let evidence_holds = match exposure {
            McpExposure::Desktop => request.extensions.get::<DesktopGateAttestation>().is_some(),
            McpExposure::Trading => {
                trading_enabled
                    && request
                        .extensions
                        .get::<LocalTradingRole>()
                        .is_some_and(|role| role.can_control_trading())
            }
            _ => false,
        };
        evidence_holds.then(|| issuer.approve())
    }
}
