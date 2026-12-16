//! Capability boundary of one adapter: which tools each exposure serves, the
//! OAuth scopes a route declares, and the grant a private trading call needs.

use super::tool_result::tool_error;
use super::{
    CLI_ONLY_TOOL_NAMES, CLI_TOOL_NAMES, DESKTOP_TOOL_NAMES, LabMcpService,
    TRADING_ACCESS_DENIED_MESSAGE,
};
use crate::contracts::{LabError, McpDiagnosticError, McpDiagnosticErrorCode};
use crate::oauth::OAuthPermissions;
use rmcp::{
    ErrorData as McpError, RoleServer,
    handler::server::router::tool::ToolRouter,
    model::{CallToolResult, ContentBlock, MetaObject},
    service::RequestContext,
};

/// Credential-free projection of the transport owner's authentication decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpExposure {
    Local,
    Desktop,
    PublicNoAuth,
    Bearer,
    OAuth,
    /// Loopback-only listener for the local `backcraft call` thin client.
    Cli,
}

impl McpExposure {
    /// Stable wire name used by `lab_status.transport.auth`.
    #[must_use]
    pub const fn auth_name(self) -> &'static str {
        match self {
            Self::Local | Self::PublicNoAuth => "none",
            Self::Desktop => "desktop_bearer",
            Self::Bearer => "bearer",
            Self::OAuth => "oauth",
            Self::Cli => "cli_bearer",
        }
    }

    /// Whether the server owns an explicitly isolated public research root.
    #[must_use]
    pub const fn public_no_auth(self) -> bool {
        matches!(self, Self::PublicNoAuth)
    }
}

/// Local, public no-auth, Bearer and OAuth exposures do not serve
/// [`CLI_ONLY_TOOL_NAMES`]; the desktop and the CLI endpoint do.
pub(super) const fn removes_cli_only_tools(exposure: McpExposure) -> bool {
    !matches!(exposure, McpExposure::Desktop | McpExposure::Cli)
}

pub(super) fn apply_tool_exposure_policy(
    exposure: McpExposure,
    tool_router: &mut ToolRouter<LabMcpService>,
) {
    if matches!(exposure, McpExposure::Desktop) {
        tool_router
            .map
            .retain(|name, _route| DESKTOP_TOOL_NAMES.contains(&name.as_ref()));
    } else {
        tool_router.map.remove("realtime_private_restart");
    }
    if removes_cli_only_tools(exposure) {
        tool_router
            .map
            .retain(|name, _route| !CLI_ONLY_TOOL_NAMES.contains(&name.as_ref()));
    }
    if matches!(exposure, McpExposure::Cli) {
        tool_router
            .map
            .retain(|name, _route| CLI_TOOL_NAMES.contains(&name.as_ref()));
    }
    if matches!(exposure, McpExposure::OAuth) {
        for route in tool_router.map.values_mut() {
            declare_oauth_tool_scopes(route, &["mcp"]);
        }
    }
}

/// Append the CLI pointer for the authoring/maintenance tools this exposure removed.
pub(super) fn server_instructions(exposure: McpExposure, base: &str) -> String {
    if !removes_cli_only_tools(exposure) {
        return base.to_owned();
    }
    let tools = CLI_ONLY_TOOL_NAMES.join(", ");
    if exposure.public_no_auth() {
        format!(
            "{base} Authoring and maintenance tools ({tools}) are not served on this public no-auth exposure; a server started without --public-no-auth runs them with `backcraft call <tool> --request <file>` on its own machine, listed by `backcraft tools` and described by `backcraft tool-schema <tool>`."
        )
    } else {
        format!(
            "{base} Authoring and maintenance tools ({tools}) are not served over this MCP endpoint: run them with `backcraft call <tool> --request <file>` on the machine that runs this server, list them with `backcraft tools` and show a schema with `backcraft tool-schema <tool>`."
        )
    }
}

pub(super) fn declare_oauth_tool_scopes<S>(
    route: &mut rmcp::handler::server::router::tool::ToolRoute<S>,
    scopes: &[&str],
) {
    let meta = route.attr.meta.get_or_insert_with(MetaObject::new);
    meta.0.insert(
        "securitySchemes".to_owned(),
        serde_json::json!([{ "type": "oauth2", "scopes": scopes }]),
    );
}

#[derive(Clone, Copy)]
pub(super) enum TradingScope {
    Read,
    Control,
}

impl TradingScope {
    const fn required(self) -> &'static str {
        match self {
            Self::Read => "mcp trading:read",
            Self::Control => "mcp trading:read trading:control",
        }
    }

    const fn description(self) -> &'static str {
        match self {
            Self::Read => "This operation requires trading:read.",
            Self::Control => "This operation requires trading:control.",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum TradingPermissionError {
    Unavailable,
    InsufficientScope(TradingScope),
}

fn insufficient_scope_tool_error(
    resource_metadata_url: &str,
    scope: TradingScope,
) -> CallToolResult {
    let diagnostic = McpDiagnosticError {
        error_code: McpDiagnosticErrorCode::InsufficientPermissions,
        rfc_error: "insufficient_scope".into(),
        error_description: format!("INSUFFICIENT_SCOPE: {}", scope.description()),
        remediation: format!("Re-authorize with scope '{}' via OAuth.", scope.required()),
        retry_after_secs: None,
        required_scope: Some(scope.required().into()),
    };
    let challenge = format!(
        "Bearer resource_metadata=\"{resource_metadata_url}\", error=\"insufficient_scope\", error_description=\"{}\", scope=\"{}\"",
        scope.description(),
        scope.required(),
    );
    let json_text = serde_json::to_string_pretty(&diagnostic)
        .unwrap_or_else(|_| format!("INSUFFICIENT_SCOPE: {TRADING_ACCESS_DENIED_MESSAGE}"));
    let mut meta = MetaObject::new();
    meta.0.insert(
        "mcp/www_authenticate".to_owned(),
        serde_json::json!([challenge]),
    );
    meta.0.insert(
        "diagnostic".to_owned(),
        serde_json::to_value(&diagnostic).unwrap_or_default(),
    );
    CallToolResult::error(vec![ContentBlock::text(json_text)]).with_meta(Some(meta))
}

impl LabMcpService {
    pub(super) fn require_trading_read(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<(), TradingPermissionError> {
        self.require_trading_permission(context, false)
    }

    pub(super) fn require_trading_permission(
        &self,
        context: &RequestContext<RoleServer>,
        control: bool,
    ) -> Result<(), TradingPermissionError> {
        if matches!(self.exposure, McpExposure::Desktop) {
            return Ok(());
        }
        let permissions = context
            .extensions
            .get::<axum::http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<OAuthPermissions>())
            .copied();
        if self.remote_trading_enabled && matches!(self.exposure, McpExposure::OAuth) {
            if permissions.is_some_and(|grant| {
                if control {
                    grant.can_control_trading()
                } else {
                    grant.can_read_trading()
                }
            }) {
                return Ok(());
            }
            return Err(TradingPermissionError::InsufficientScope(if control {
                TradingScope::Control
            } else {
                TradingScope::Read
            }));
        }
        Err(TradingPermissionError::Unavailable)
    }

    pub(super) fn trading_permission_error(
        &self,
        error: TradingPermissionError,
    ) -> Result<CallToolResult, McpError> {
        match error {
            TradingPermissionError::Unavailable => {
                tool_error(&LabError::Conflict(TRADING_ACCESS_DENIED_MESSAGE.into()))
            }
            TradingPermissionError::InsufficientScope(scope) => {
                let Some(resource_metadata_url) = self.oauth_resource_metadata_url.as_deref()
                else {
                    return tool_error(&LabError::Conflict(TRADING_ACCESS_DENIED_MESSAGE.into()));
                };
                Ok(insufficient_scope_tool_error(resource_metadata_url, scope))
            }
        }
    }

    pub(super) fn require_private_exchange_access(&self) -> Result<(), LabError> {
        if matches!(self.exposure, McpExposure::Desktop) {
            Ok(())
        } else {
            Err(LabError::Conflict(
                "private Upbit account, order and control tools require the native desktop capability".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests;
