use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::config::{AppConfiguration, AuthenticationMode};
use crate::runtime::{DesktopBootstrapDto, RuntimeManager, RuntimeStatusDto, copy_to_clipboard};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfigDto {
    pub domain: String,
    #[serde(alias = "port")]
    pub public_port: u16,
    #[serde(alias = "authenticationMode")]
    pub auth_mode: String,
    #[serde(default)]
    pub trading_mcp_enabled: bool,
    #[serde(default)]
    pub balance_privacy_masked: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyCodeResultDto {
    pub copied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLogsDto {
    pub content: String,
    pub log_path: String,
}

#[tauri::command]
pub fn get_desktop_bootstrap(
    runtime: State<'_, Arc<RuntimeManager>>,
) -> Result<DesktopBootstrapDto, String> {
    Ok(runtime.bootstrap())
}

#[tauri::command]
pub fn get_runtime_status(
    runtime: State<'_, Arc<RuntimeManager>>,
) -> Result<RuntimeStatusDto, String> {
    Ok(runtime.status())
}

#[tauri::command]
pub async fn update_runtime_config(
    runtime: State<'_, Arc<RuntimeManager>>,
    config: AppConfigDto,
) -> Result<RuntimeStatusDto, String> {
    let auth_mode = AuthenticationMode::parse(&config.auth_mode).map_err(String::from)?;
    let existing = runtime.current_config();
    let next_config = AppConfiguration {
        domain: config.domain,
        port: config.public_port,
        authentication_mode: auth_mode,
        trading_mcp_enabled: config.trading_mcp_enabled,
        balance_privacy_masked: config
            .balance_privacy_masked
            .unwrap_or(existing.balance_privacy_masked),
    };
    let manager = Arc::clone(runtime.inner());
    let bootstrap =
        tauri::async_runtime::spawn_blocking(move || manager.update_config(next_config))
            .await
            .map_err(|err| format!("configuration update task failed: {err}"))?
            .map_err(String::from)?;
    Ok(bootstrap.runtime)
}

#[tauri::command]
pub async fn control_runtime(
    runtime: State<'_, Arc<RuntimeManager>>,
    action: String,
) -> Result<RuntimeStatusDto, String> {
    let normalized = action.trim().to_ascii_lowercase();
    let manager = Arc::clone(runtime.inner());
    tauri::async_runtime::spawn_blocking(move || match normalized.as_str() {
        "start" => manager.start(),
        "stop" => manager.stop(),
        "restart" => manager.restart(),
        other => Err(crate::error::HostError::Configuration(format!(
            "unsupported runtime action: {other} (expected \"start\", \"stop\", or \"restart\")"
        ))),
    })
    .await
    .map_err(|err| format!("runtime control task failed: {err}"))?
    .map_err(String::from)
}

#[tauri::command]
pub fn copy_oauth_owner_code(
    runtime: State<'_, Arc<RuntimeManager>>,
) -> Result<CopyCodeResultDto, String> {
    let Some(code) = runtime.oauth_owner_code() else {
        return Ok(CopyCodeResultDto { copied: false });
    };
    copy_to_clipboard(&code).map_err(String::from)?;
    Ok(CopyCodeResultDto { copied: true })
}

#[tauri::command]
pub fn read_runtime_logs(
    runtime: State<'_, Arc<RuntimeManager>>,
    max_bytes: Option<usize>,
) -> Result<RuntimeLogsDto, String> {
    let (content, log_path) = runtime.read_logs(max_bytes).map_err(String::from)?;
    Ok(RuntimeLogsDto { content, log_path })
}

#[cfg(test)]
mod tests {
    use super::AppConfigDto;

    #[test]
    fn deserializes_frontend_app_config_dto_and_aliases() {
        let primary = r#"{
            "domain": "skybackcraft.store",
            "publicPort": 8130,
            "authMode": "oauth",
            "tradingMcpEnabled": true,
            "balancePrivacyMasked": false
        }"#;
        let dto: AppConfigDto = serde_json::from_str(primary).expect("primary dto");
        assert_eq!(dto.domain, "skybackcraft.store");
        assert_eq!(dto.public_port, 8130);
        assert_eq!(dto.auth_mode, "oauth");
        assert!(dto.trading_mcp_enabled);
        assert_eq!(dto.balance_privacy_masked, Some(false));

        let alias = r#"{
            "domain": "legacy.example",
            "port": 9000,
            "authenticationMode": "none"
        }"#;
        let alias_dto: AppConfigDto = serde_json::from_str(alias).expect("alias dto");
        assert_eq!(alias_dto.public_port, 9000);
        assert_eq!(alias_dto.auth_mode, "none");
        assert!(!alias_dto.trading_mcp_enabled);
        assert_eq!(alias_dto.balance_privacy_masked, None);
    }
}
