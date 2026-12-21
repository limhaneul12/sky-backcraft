//! Capability boundary of one adapter: which tools each exposure serves, the
//! OAuth scopes a route declares, and the grant a private trading call needs.

use super::tool_result::tool_error;
use super::{
    DESKTOP_ONLY_TOOL_NAMES, DESKTOP_TOOL_NAMES, LabMcpService, PRIVATE_FEED_TOOL_NAME,
    TRADING_ACCESS_DENIED_MESSAGE, TRADING_CONTROL_TOOL_NAMES, TRADING_READ_TOOL_NAMES,
};
use crate::contracts::{
    LabError, McpDiagnosticError, McpDiagnosticErrorCode, PRIVATE_EXCHANGE_DESKTOP_ONLY_MESSAGE,
};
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
    OAuth,
    /// Loopback-only listener for the local `backcraft call` thin client.
    Cli,
}

impl McpExposure {
    /// Stable wire name used by `lab_status.transport.auth`.
    #[must_use]
    pub const fn auth_name(self) -> &'static str {
        match self {
            Self::Local => "none",
            Self::Desktop => "desktop_bearer",
            Self::OAuth => "oauth",
            Self::Cli => "cli_bearer",
        }
    }
}

/// Local and OAuth exposures leave the authoring and maintenance tools to the
/// desktop and the CLI endpoint.
pub(super) const fn removes_cli_only_tools(exposure: McpExposure) -> bool {
    !matches!(exposure, McpExposure::Desktop | McpExposure::Cli)
}

fn needs_trading_grant(name: &str) -> bool {
    TRADING_READ_TOOL_NAMES.contains(&name) || TRADING_CONTROL_TOOL_NAMES.contains(&name)
}

/// Whether `exposure` serves the tool `name`. One function lives on one endpoint:
/// the MCP lanes of a server that publishes the CLI endpoint (OAuth, Local) serve
/// only what needs the verified trading grant or shows the private feed, and the
/// CLI lane serves every other tool but the desktop-only ones. The grant tools are
/// listed only on OAuth with `remote_trading`; everywhere else but the desktop they
/// always refuse.
pub(super) fn serves(exposure: McpExposure, remote_trading: bool, name: &str) -> bool {
    let feed = name == PRIVATE_FEED_TOOL_NAME;
    match exposure {
        McpExposure::Desktop => DESKTOP_TOOL_NAMES.contains(&name),
        McpExposure::OAuth => feed || (remote_trading && needs_trading_grant(name)),
        McpExposure::Local => feed,
        McpExposure::Cli => {
            !feed && !needs_trading_grant(name) && !DESKTOP_ONLY_TOOL_NAMES.contains(&name)
        }
    }
}

/// The tools the CLI lane serves and `exposure` does not, sorted.
pub(super) fn cli_only_tool_names(exposure: McpExposure) -> Vec<String> {
    // The registry is fixed per process; building the router for it is not free.
    static REGISTRY: std::sync::LazyLock<Vec<String>> = std::sync::LazyLock::new(|| {
        let mut names = LabMcpService::tool_router()
            .map
            .into_keys()
            .map(String::from)
            .collect::<Vec<_>>();
        names.sort_unstable();
        names
    });
    REGISTRY
        .iter()
        .filter(|name| serves(McpExposure::Cli, false, name) && !serves(exposure, true, name))
        .cloned()
        .collect()
}

pub(super) fn apply_tool_exposure_policy(
    exposure: McpExposure,
    remote_trading: bool,
    tool_router: &mut ToolRouter<LabMcpService>,
) {
    tool_router
        .map
        .retain(|name, _route| serves(exposure, remote_trading, name));
    if matches!(exposure, McpExposure::OAuth) {
        for route in tool_router.map.values_mut() {
            declare_oauth_tool_scopes(route, &["mcp"]);
        }
    }
}

/// Append the CLI pointer for the tools this exposure leaves to the CLI lane.
pub(super) fn server_instructions(exposure: McpExposure, base: &str) -> String {
    let count = cli_only_tool_names(exposure).len();
    if count == 0 {
        return base.to_owned();
    }
    format!(
        "{base} This MCP endpoint serves only the tools that need the verified trading grant or show the private feed. The other {count} tools, lab_status included, are CLI-only: on the machine that runs this server, list them with `backcraft tools`, show a tool's actions with `backcraft tool-schema <tool> --actions` and run one with `backcraft call <tool> --request <file>`."
    )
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
                PRIVATE_EXCHANGE_DESKTOP_ONLY_MESSAGE.into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests;
