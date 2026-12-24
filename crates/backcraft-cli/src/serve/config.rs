//! `mcp-serve` configuration: flags, local loopback authentication mode, desktop
//! bootstrap secrets and private exchange credentials, all resolved synchronously
//! before storage opens.

use crate::args::{data_root, flag_flag, flag_value};
use backcraft_cli::contracts::LabError;
use backcraft_interface::mcp;
use backcraft_upbit::upbit::{ExchangeControllers, UpbitExchangeService};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ServerAuth {
    None,
    LocalTrading,
}

impl ServerAuth {
    pub(super) const fn exposure(self) -> mcp::McpExposure {
        match self {
            Self::None => mcp::McpExposure::Local,
            Self::LocalTrading => mcp::McpExposure::Trading,
        }
    }
}

pub(super) struct McpServeConfig {
    pub(super) bind_address: std::net::IpAddr,
    pub(super) port: u16,
    pub(super) desktop_port: Option<u16>,
    pub(super) data_root: PathBuf,
    pub(super) auth: ServerAuth,
    pub(super) desktop_access_token: Option<String>,
    pub(super) trading_mcp: bool,
    pub(super) live_order_control: bool,
    pub(super) live_policy: backcraft_upbit::upbit::execution::LiveExecutionPolicy,
    pub(super) max_model_events: u64,
    pub(super) max_run_events: u64,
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
                if self.desktop_port.is_none() {
                    return Err(LabError::InvalidConfig(
                        "desktop Upbit credentials require a dedicated desktop port".into(),
                    ));
                }
                let (service, controllers) = UpbitExchangeService::init_from_desktop_pipe(
                    desktop_credential_pipe()?,
                    self.live_order_control.then_some(self.live_policy),
                )
                .map_err(|error| {
                    LabError::InvalidConfig(format!("initialize private Upbit service: {error}"))
                })?;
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
        if !bind_address.is_loopback() {
            return Err(LabError::InvalidConfig(
                "mcp-serve binds loopback addresses only (127.0.0.1 or ::1)".into(),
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
        let trading_mcp = flag_flag(args, "--trading-mcp");
        let live_order_control = flag_flag(args, "--live-order-control");
        let live_policy = if live_order_control {
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::OperatorEnabled
        } else {
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::Disabled
        };
        let auth = if trading_mcp {
            ServerAuth::LocalTrading
        } else {
            ServerAuth::None
        };
        let desktop_access_token = startup_desktop_token(bind_address, desktop_port)?;
        if desktop_port.is_some() && desktop_access_token.is_none() {
            return Err(LabError::InvalidConfig(
                "--desktop-port requires SERVICE_DESKTOP_ACCESS_TOKEN in the environment".into(),
            ));
        }
        if live_order_control && !trading_mcp && desktop_access_token.is_none() {
            return Err(LabError::InvalidConfig(
                "--live-order-control requires --trading-mcp or a trusted local desktop capability"
                    .into(),
            ));
        }
        let defaults = backcraft_cli::contracts::default_active_limits();
        let max_model_events = flag_value(args, "--max-model-events")
            .map(|raw| {
                raw.parse::<u64>().map_err(|error| {
                    LabError::InvalidConfig(format!("--max-model-events: {error}"))
                })
            })
            .transpose()?
            .unwrap_or(defaults.model_events);
        let max_run_events = flag_value(args, "--max-run-events")
            .map(|raw| {
                raw.parse::<u64>()
                    .map_err(|error| LabError::InvalidConfig(format!("--max-run-events: {error}")))
            })
            .transpose()?
            .unwrap_or(defaults.run_events);
        backcraft_cli::contracts::validate_configured_event_limits(
            max_model_events,
            max_run_events,
        )?;
        Ok(Self {
            bind_address,
            port,
            desktop_port,
            data_root: data_root(args),
            auth,
            desktop_access_token,
            trading_mcp,
            live_order_control,
            live_policy,
            max_model_events,
            max_run_events,
        })
    }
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

fn startup_desktop_token(
    bind: std::net::IpAddr,
    desktop_port: Option<u16>,
) -> Result<Option<String>, LabError> {
    use std::io::Read as _;

    let Some(marker) = std::env::var_os("SKY_BACKCRAFT_DESKTOP_BOOTSTRAP") else {
        return desktop_access_token_from_env();
    };
    if marker != "stdin-v1"
        || !bind.is_loopback()
        || desktop_port.is_none()
        || std::env::var_os("SERVICE_DESKTOP_ACCESS_TOKEN").is_some()
    {
        return Err(LabError::InvalidConfig(
            "invalid desktop bootstrap configuration".into(),
        ));
    }
    let has_keys = match std::env::var("SKY_BACKCRAFT_UPBIT_SOURCE").as_deref() {
        Ok("stdin") => true,
        Ok("disabled") => false,
        _ => {
            return Err(LabError::InvalidConfig(
                "invalid desktop bootstrap credential source".into(),
            ));
        }
    };
    let mut pipe = desktop_credential_pipe()?;
    let desktop_token = read_bootstrap_secret(&mut pipe)?;
    if !has_keys && !matches!(pipe.read(&mut [0]), Ok(0)) {
        return Err(LabError::InvalidConfig(
            "unexpected desktop bootstrap data".into(),
        ));
    }
    Ok(Some(desktop_token))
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

#[cfg(test)]
mod tests;
