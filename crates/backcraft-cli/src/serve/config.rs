//! `mcp-serve` configuration: flags, authentication mode, desktop bootstrap secrets and
//! private exchange credentials, all resolved synchronously before storage opens.

use crate::args::{data_root, flag_flag, flag_value, read_config};
use backcraft_cli::contracts::LabError;
use backcraft_interface::mcp;
use backcraft_upbit::upbit::{ExchangeControllers, UpbitExchangeService};
use std::path::PathBuf;

pub(super) fn prepare_server_root(config: &McpServeConfig) -> Result<(), LabError> {
    if !config.auth.exposure().public_no_auth() {
        return Ok(());
    }
    let root = &config.data_root;
    let marker = root.join(".public-no-auth");
    if marker.is_file() {
        if std::fs::read_to_string(&marker)
            .map_err(|e| LabError::InvalidConfig(format!("public marker: {e}")))?
            != "PUBLIC_UPBIT_RESEARCH_ONLY\n"
        {
            return Err(LabError::InvalidConfig(
                "invalid public data-root marker".into(),
            ));
        }
        return Ok(());
    }
    if root.exists()
        && std::fs::read_dir(root)
            .map_err(|e| LabError::InvalidConfig(format!("public root: {e}")))?
            .next()
            .is_some()
    {
        return Err(LabError::InvalidConfig(
            "public mode requires a new empty root or an explicitly marked public root".into(),
        ));
    }
    std::fs::create_dir_all(root)
        .map_err(|e| LabError::InvalidConfig(format!("create public root: {e}")))?;
    std::fs::write(marker, "PUBLIC_UPBIT_RESEARCH_ONLY\n")
        .map_err(|e| LabError::InvalidConfig(format!("write public marker: {e}")))
}

pub(super) enum ServerAuth {
    None,
    PublicNoAuth,
    Bearer(String),
    OAuth(backcraft_interface::oauth::OAuthState),
}

impl ServerAuth {
    pub(super) const fn exposure(&self) -> mcp::McpExposure {
        match self {
            Self::None => mcp::McpExposure::Local,
            Self::PublicNoAuth => mcp::McpExposure::PublicNoAuth,
            Self::Bearer(_) => mcp::McpExposure::Bearer,
            Self::OAuth(_) => mcp::McpExposure::OAuth,
        }
    }
}

pub(super) struct McpServeConfig {
    pub(super) bind_address: std::net::IpAddr,
    pub(super) port: u16,
    pub(super) desktop_port: Option<u16>,
    pub(super) data_root: PathBuf,
    pub(super) allow_hosts: Vec<String>,
    pub(super) auth: ServerAuth,
    pub(super) desktop_access_token: Option<String>,
    pub(super) trading_mcp: bool,
    pub(super) live_order_control: bool,
    pub(super) live_policy: backcraft_upbit::upbit::execution::LiveExecutionPolicy,
}

impl McpServeConfig {
    /// Resolve credentials synchronously, before opening the DB or binding any
    /// listener. A managed desktop launch opts out of all ambient CLI sources.
    pub(super) fn private_exchange(
        &mut self,
    ) -> Result<Option<(UpbitExchangeService, ExchangeControllers)>, LabError> {
        let source = std::env::var_os("SKY_BACKCRAFT_UPBIT_SOURCE");
        if self.desktop_access_token.is_none() {
            if source.is_some() {
                return Err(LabError::InvalidConfig(
                    "desktop Upbit source requires desktop authentication".into(),
                ));
            }
            if !self.trading_mcp {
                return Ok(None);
            }
        }
        let root = Some(self.data_root.as_path());
        let exchange = match source.as_deref() {
            Some(mode) if mode == "stdin" => {
                let (ServerAuth::OAuth(oauth), Some(_)) = (&mut self.auth, self.desktop_port)
                else {
                    return Err(LabError::InvalidConfig(
                        "desktop Upbit credentials require OAuth and a dedicated desktop port"
                            .into(),
                    ));
                };
                let (service, controllers, binding) = UpbitExchangeService::init_from_desktop_pipe(
                    desktop_credential_pipe()?,
                    self.live_order_control.then_some(self.live_policy),
                )
                .map_err(|error| {
                    LabError::InvalidConfig(format!("initialize private Upbit service: {error}"))
                })?;
                oauth
                    .bind_desktop_credentials(binding)
                    .map_err(LabError::InvalidConfig)?;
                return Ok(Some((service, controllers)));
            }
            Some(mode) if mode == "disabled" => {
                if self.trading_mcp {
                    return Err(LabError::InvalidConfig(
                        "trading MCP requires registered Upbit credentials".into(),
                    ));
                }
                Ok(if self.live_order_control {
                    UpbitExchangeService::new_mock_with_policy_and_send_gate(self.live_policy)
                } else {
                    UpbitExchangeService::credential_free_mock()
                })
            }
            Some(_) => {
                return Err(LabError::InvalidConfig(
                    "unknown desktop Upbit source".into(),
                ));
            }
            None if self.live_order_control && self.trading_mcp => {
                UpbitExchangeService::init_from_env_with_policy_and_send_gate(
                    root,
                    self.live_policy,
                )
            }
            None if self.live_order_control => {
                UpbitExchangeService::init_from_env_or_mock_with_policy_and_send_gate(
                    root,
                    self.live_policy,
                )
            }
            None if self.trading_mcp => UpbitExchangeService::init_from_env_read_only(root),
            None => UpbitExchangeService::init_from_env_or_mock(root),
        }
        .map_err(|error| {
            LabError::InvalidConfig(format!("initialize private Upbit service: {error}"))
        })?;
        Ok(Some(exchange))
    }

    pub(super) fn parse(args: &[String]) -> Result<Self, LabError> {
        let bind_address: std::net::IpAddr = flag_value(args, "--bind")
            .unwrap_or_else(|| "127.0.0.1".into())
            .parse()
            .map_err(|_| LabError::InvalidConfig("--bind must be an IP address".into()))?;
        if !bind_address.is_loopback() && !flag_flag(args, "--allow-network-bind") {
            return Err(LabError::InvalidConfig(
                "non-loopback bind requires explicit --allow-network-bind; publish container ports on loopback unless public exposure is intended".into(),
            ));
        }
        let port = flag_value(args, "--port")
            .map(|raw| {
                raw.parse::<u16>()
                    .map_err(|error| LabError::InvalidConfig(format!("--port: {error}")))
            })
            .transpose()?
            .unwrap_or(8130);
        let desktop_port = flag_value(args, "--desktop-port")
            .map(|raw| {
                raw.parse::<u16>()
                    .map_err(|error| LabError::InvalidConfig(format!("--desktop-port: {error}")))
            })
            .transpose()?;
        if desktop_port == Some(port) {
            return Err(LabError::InvalidConfig(
                "--desktop-port must differ from --port".into(),
            ));
        }
        let allow_hosts = parse_allow_hosts(args)?;
        let trading_mcp = flag_flag(args, "--trading-mcp");
        let live_order_control = flag_flag(args, "--live-order-control");
        if trading_mcp && !flag_flag(args, "--oauth") {
            return Err(LabError::InvalidConfig("--trading-mcp requires OAuth; anonymous and legacy bearer transports cannot gain trading access".into()));
        }
        let live_policy = if live_order_control {
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::OperatorEnabled
        } else {
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::Disabled
        };
        let (auth, desktop_access_token) = startup_auth(args, bind_address, desktop_port)?;
        if desktop_port.is_some() && desktop_access_token.is_none() {
            return Err(LabError::InvalidConfig(
                "--desktop-port requires SERVICE_DESKTOP_ACCESS_TOKEN in the environment".into(),
            ));
        }
        if live_order_control
            && (!trading_mcp && desktop_access_token.is_none()
                || matches!(auth, ServerAuth::PublicNoAuth | ServerAuth::Bearer(_)))
        {
            return Err(LabError::InvalidConfig("--live-order-control requires scoped OAuth trading configuration or a trusted local desktop capability".into()));
        }
        if !bind_address.is_loopback() && matches!(auth, ServerAuth::None) {
            return Err(LabError::InvalidConfig(
                "non-loopback bind requires --public-no-auth, --auth-token, or --oauth".into(),
            ));
        }
        if !allow_hosts.is_empty()
            && !matches!(auth, ServerAuth::PublicNoAuth | ServerAuth::OAuth(_))
        {
            return Err(LabError::InvalidConfig(
                "additional hosts require explicit --public-no-auth or --oauth".into(),
            ));
        }
        if auth.exposure().public_no_auth() && flag_value(args, "--data-root").is_none() {
            return Err(LabError::InvalidConfig(
                "public mode requires an explicit isolated --data-root".into(),
            ));
        }
        Ok(Self {
            bind_address,
            port,
            desktop_port,
            data_root: data_root(args),
            allow_hosts,
            auth,
            desktop_access_token,
            trading_mcp,
            live_order_control,
            live_policy,
        })
    }
}

fn parse_allow_hosts(args: &[String]) -> Result<Vec<String>, LabError> {
    args.windows(2)
        .filter(|window| window[0] == "--allow-host")
        .map(|window| {
            let authority = window[1]
                .parse::<axum::http::uri::Authority>()
                .map_err(|_| {
                    LabError::InvalidConfig("--allow-host must be an HTTP authority".into())
                })?;
            if authority.as_str().contains('@')
                || authority.host().is_empty()
                || authority
                    .port()
                    .is_some_and(|_| authority.port_u16().is_none_or(|port| port == 0))
            {
                return Err(LabError::InvalidConfig(
                    "invalid --allow-host authority".into(),
                ));
            }
            Ok(window[1].clone())
        })
        .collect()
}

/// Read the shared pipe directly. `StdinLock` would retain a copy in the
/// global stdio buffer and could consume the following Upbit frame.
fn desktop_credential_pipe() -> Result<std::fs::File, LabError> {
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;

    let fd = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|_| LabError::InvalidConfig("cannot open desktop credential pipe".into()))?;
    let pipe = std::fs::File::from(fd);
    if !pipe.metadata().is_ok_and(|meta| meta.file_type().is_fifo()) {
        return Err(LabError::InvalidConfig(
            "desktop credentials require a pipe".into(),
        ));
    }
    Ok(pipe)
}

fn read_bootstrap_secret(pipe: &mut std::fs::File) -> Result<String, LabError> {
    use std::io::Read as _;

    // Transfer ownership of the allocation to the existing token owner.
    let mut bytes = vec![0_u8; 64];
    if pipe.read_exact(&mut bytes).is_err()
        || !bytes
            .iter()
            .all(|&b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        bytes.fill(0);
        std::hint::black_box(&bytes);
        return Err(LabError::InvalidConfig(
            "invalid desktop bootstrap secret".into(),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| LabError::InvalidConfig("invalid desktop bootstrap encoding".into()))
}

fn startup_auth(
    args: &[String],
    bind: std::net::IpAddr,
    desktop_port: Option<u16>,
) -> Result<(ServerAuth, Option<String>), LabError> {
    use std::io::Read as _;

    let Some(marker) = std::env::var_os("SKY_BACKCRAFT_DESKTOP_BOOTSTRAP") else {
        let owner_code = if flag_flag(args, "--oauth") {
            std::env::var("BACKCRAFT_OAUTH_OWNER_CODE").ok()
        } else {
            None
        };
        return Ok((
            server_auth_config(args, owner_code)?,
            desktop_access_token_from_env()?,
        ));
    };
    if marker != "stdin-v1"
        || !bind.is_loopback()
        || desktop_port.is_none()
        || flag_value(args, "--auth-token").is_some()
        || std::env::var_os("SERVICE_DESKTOP_ACCESS_TOKEN").is_some()
        || std::env::var_os("BACKCRAFT_OAUTH_OWNER_CODE").is_some()
    {
        return Err(LabError::InvalidConfig(
            "invalid desktop bootstrap configuration".into(),
        ));
    }
    let oauth = flag_flag(args, "--oauth");
    let has_keys = match std::env::var("SKY_BACKCRAFT_UPBIT_SOURCE").as_deref() {
        Ok("stdin") if oauth => true,
        Ok("disabled") => false,
        _ => {
            return Err(LabError::InvalidConfig(
                "invalid desktop bootstrap credential source".into(),
            ));
        }
    };
    let mut pipe = desktop_credential_pipe()?;
    let desktop_token = read_bootstrap_secret(&mut pipe)?;
    let owner_code = oauth
        .then(|| read_bootstrap_secret(&mut pipe))
        .transpose()?;
    if !has_keys && !matches!(pipe.read(&mut [0]), Ok(0)) {
        return Err(LabError::InvalidConfig(
            "unexpected desktop bootstrap data".into(),
        ));
    }
    Ok((server_auth_config(args, owner_code)?, Some(desktop_token)))
}

fn desktop_access_token_from_env() -> Result<Option<String>, LabError> {
    let Some(token) = std::env::var_os("SERVICE_DESKTOP_ACCESS_TOKEN") else {
        return Ok(None);
    };
    let token = token.into_string().map_err(|_| {
        LabError::InvalidConfig("SERVICE_DESKTOP_ACCESS_TOKEN must be valid UTF-8".into())
    })?;
    validate_desktop_access_token(&token)?;
    Ok(Some(token))
}

fn validate_desktop_access_token(token: &str) -> Result<(), LabError> {
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(LabError::InvalidConfig(
            "SERVICE_DESKTOP_ACCESS_TOKEN must contain exactly 64 hexadecimal characters".into(),
        ));
    }
    Ok(())
}

fn server_auth_config(args: &[String], owner_code: Option<String>) -> Result<ServerAuth, LabError> {
    let public = flag_flag(args, "--public-no-auth");
    let oauth = flag_flag(args, "--oauth");
    let auth_token = flag_value(args, "--auth-token");
    let public_url = flag_value(args, "--public-url");
    if usize::from(public) + usize::from(oauth) + usize::from(auth_token.is_some()) > 1 {
        return Err(LabError::InvalidConfig(
            "--public-no-auth, --oauth, and --auth-token are mutually exclusive".into(),
        ));
    }
    if !oauth && public_url.is_some() {
        return Err(LabError::InvalidConfig(
            "--public-url requires --oauth".into(),
        ));
    }
    if public {
        return Ok(ServerAuth::PublicNoAuth);
    }
    if let Some(token) = auth_token {
        if token.len() < 16 {
            return Err(LabError::InvalidConfig(
                "--auth-token must contain at least 16 characters".into(),
            ));
        }
        return Ok(ServerAuth::Bearer(token));
    }
    if !oauth {
        return Ok(ServerAuth::None);
    }
    let public_url = public_url.ok_or_else(|| {
        LabError::InvalidConfig("--oauth requires --public-url https://HOST".into())
    })?;
    let owner_code = owner_code.ok_or_else(|| {
        LabError::InvalidConfig(
            "--oauth requires BACKCRAFT_OAUTH_OWNER_CODE in the environment".into(),
        )
    })?;
    let mut oauth = if flag_flag(args, "--trading-mcp") {
        backcraft_interface::oauth::OAuthState::new_with_full_trading_on_consent(
            &public_url,
            owner_code,
        )
    } else {
        backcraft_interface::oauth::OAuthState::new(&public_url, owner_code)
    }
    .map_err(LabError::InvalidConfig)?;
    if !args
        .windows(2)
        .any(|window| window[0] == "--allow-host" && window[1] == oauth.public_host())
    {
        return Err(LabError::InvalidConfig(
            "--oauth requires --allow-host matching the --public-url host".into(),
        ));
    }
    if let Some(registry) = read_oauth_client_registry(&data_root(args))? {
        oauth = oauth
            .with_pre_registered_clients(registry)
            .map_err(LabError::InvalidConfig)?;
    }
    Ok(ServerAuth::OAuth(oauth))
}

/// Load only operator-owned public client IDs and callback allowlists.
/// Dynamic clients are restored from the issuer-scoped SQLite registry; invalid or unreadable
/// operator config still fails startup.
fn read_oauth_client_registry(
    data_root: &std::path::Path,
) -> Result<Option<backcraft_interface::oauth::OAuthClientRegistryConfig>, LabError> {
    let path = data_root.join("oauth-clients.json");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(LabError::InvalidConfig(format!(
                "inspect OAuth client registry: {error}"
            )));
        }
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(LabError::InvalidConfig(
                "oauth-clients.json must be a regular file".into(),
            ));
        }
        Ok(_) => {}
    }
    let path = path.to_str().ok_or_else(|| {
        LabError::InvalidConfig("oauth-clients.json path must be valid UTF-8".into())
    })?;
    read_config(path).map(Some)
}

#[cfg(test)]
mod tests;
