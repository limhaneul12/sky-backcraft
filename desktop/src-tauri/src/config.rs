use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::HostError;

pub const DEFAULT_DOMAIN: &str = "skybackcraft.store";
pub const DEFAULT_PORT: u16 = 8130;
const APP_SUPPORT_DIR_NAME: &str = "Sky Backcraft";
const FORBIDDEN_LIVE_ORDER_KEYS: [&str; 4] = [
    "liveOrderSending",
    "live_order_sending",
    "allowLiveOrders",
    "allow_live_orders",
];

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthenticationMode {
    Oauth,
    None,
}

impl AuthenticationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oauth => "oauth",
            Self::None => "none",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, HostError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "oauth" => Ok(Self::Oauth),
            "none" => Ok(Self::None),
            other => Err(HostError::Configuration(format!(
                "unsupported authentication mode: {other} (expected \"oauth\" or \"none\")"
            ))),
        }
    }
}

fn default_balance_privacy_masked() -> bool {
    true
}

/// Persisted desktop host configuration (`settings.json`).
///
/// By invariant, live order sending is NEVER a persisted configuration field;
/// live order emission is strictly an explicit runtime gate managed inside
/// `backcraft` (`live_order_control`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfiguration {
    /// The native picker owns this setting, never a path supplied by the WebView.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_root_base: Option<PathBuf>,
    pub domain: String,
    #[serde(alias = "publicPort")]
    pub port: u16,
    #[serde(alias = "authMode")]
    pub authentication_mode: AuthenticationMode,
    #[serde(default)]
    pub trading_mcp_enabled: bool,
    #[serde(default = "default_balance_privacy_masked")]
    pub balance_privacy_masked: bool,
}

impl Default for AppConfiguration {
    fn default() -> Self {
        Self {
            data_root_base: None,
            domain: DEFAULT_DOMAIN.to_string(),
            port: DEFAULT_PORT,
            authentication_mode: AuthenticationMode::None,
            trading_mcp_enabled: false,
            balance_privacy_masked: true,
        }
    }
}

impl AppConfiguration {
    pub fn validated(&self) -> Result<Self, HostError> {
        if let Some(path) = &self.data_root_base {
            crate::data_root::validate_path(path)?;
        }
        let normalized_domain = self.domain.trim().to_ascii_lowercase();
        if self.trading_mcp_enabled && self.authentication_mode != AuthenticationMode::Oauth {
            return Err(HostError::Configuration(
                "MCP 계좌 조회·전략 제어를 사용하려면 OAuth 인증을 선택하세요.".to_string(),
            ));
        }
        if self.port == 0 {
            return Err(HostError::Configuration(
                "포트는 1부터 65535 사이여야 합니다.".to_string(),
            ));
        }
        if !normalized_domain.is_empty() && !is_valid_hostname(&normalized_domain) {
            return Err(HostError::Configuration(
                "도메인에는 호스트 이름만 입력하세요.".to_string(),
            ));
        }
        Ok(Self {
            data_root_base: self.data_root_base.clone(),
            domain: normalized_domain,
            port: self.port,
            authentication_mode: self.authentication_mode,
            trading_mcp_enabled: self.trading_mcp_enabled,
            balance_privacy_masked: self.balance_privacy_masked,
        })
    }

    /// Returns `true` when any network, authentication, or trading exposure
    /// parameter changed, requiring a `backcraft` restart.
    pub fn network_or_exposure_changed(&self, other: &Self) -> bool {
        self.domain != other.domain
            || self.port != other.port
            || self.authentication_mode != other.authentication_mode
            || self.trading_mcp_enabled != other.trading_mcp_enabled
    }
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.contains("..") {
        return false;
    }
    let bytes = host.as_bytes();
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_alnum(first) || !is_alnum(last) {
        return false;
    }
    bytes.iter().all(|&b| is_alnum(b) || b == b'.' || b == b'-')
}

#[derive(Debug, Clone)]
pub struct ConfigurationStore {
    support_dir: PathBuf,
    config_path: PathBuf,
    logs_dir: PathBuf,
    log_path: PathBuf,
    data_dir: PathBuf,
    public_data_dir: PathBuf,
}

impl ConfigurationStore {
    pub fn new(support_dir: Option<PathBuf>) -> Result<Self, HostError> {
        let base = match support_dir {
            Some(path) => path,
            None => default_support_directory()?,
        };
        let logs_dir = base.clone();
        let data_dir = base.join("research");
        let public_data_dir = base.join("public-research");
        fs::create_dir_all(&base)?;
        Ok(Self {
            config_path: base.join("settings.json"),
            log_path: base.join("sky-backcraft.log"),
            support_dir: base,
            logs_dir,
            data_dir,
            public_data_dir,
        })
    }

    pub fn support_dir(&self) -> &Path {
        &self.support_dir
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    pub fn data_directory(&self, mode: AuthenticationMode) -> &Path {
        match mode {
            AuthenticationMode::Oauth => &self.data_dir,
            AuthenticationMode::None => &self.public_data_dir,
        }
    }

    pub fn resolved_root(&self, config: &AppConfiguration) -> PathBuf {
        match &config.data_root_base {
            Some(base) => crate::data_root::directory(base, config.authentication_mode),
            None => self.data_directory(config.authentication_mode).to_owned(),
        }
    }

    pub fn ensure_data_directory(&self, config: &AppConfiguration) -> Result<PathBuf, HostError> {
        let dir = self.resolved_root(config);
        if let Some(base) = &config.data_root_base {
            crate::data_root::ensure(base, config.authentication_mode)?;
        } else {
            fs::create_dir_all(&dir)?;
        }
        Ok(dir)
    }

    pub fn load(&self) -> Result<AppConfiguration, HostError> {
        match fs::symlink_metadata(&self.config_path) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(AppConfiguration::default());
            }
            Ok(meta) if meta.is_file() => {}
            _ => {
                return Err(HostError::Configuration(
                    "설정 파일을 안전하게 열 수 없습니다.".into(),
                ));
            }
        }
        let raw = fs::read(&self.config_path).map_err(|err| {
            HostError::Configuration(format!("저장된 설정을 읽을 수 없습니다: {err}"))
        })?;
        let value: Value = serde_json::from_slice(&raw).map_err(|err| {
            HostError::Configuration(format!(
                "저장된 설정 JSON을 해석할 수 없습니다. 설정을 확인하고 다시 저장하세요: {err}"
            ))
        })?;
        reject_persisted_live_order_sending(&value)?;
        let decoded: AppConfiguration = serde_json::from_value(value).map_err(|err| {
            HostError::Configuration(format!(
                "저장된 설정 형식이 올바르지 않습니다. 설정을 확인하고 다시 저장하세요: {err}"
            ))
        })?;
        decoded.validated()
    }

    pub fn save(&self, configuration: &AppConfiguration) -> Result<AppConfiguration, HostError> {
        let validated = configuration.validated()?;
        fs::create_dir_all(&self.support_dir)?;
        let mut payload = serde_json::to_vec_pretty(&validated)?;
        payload.push(b'\n');

        let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_name = format!(".settings.json.tmp.{}.{}", std::process::id(), counter);
        let temp_path = self.support_dir.join(temp_name);

        let write_result = (|| -> Result<(), HostError> {
            let mut file = create_restricted_file(&temp_path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            drop(file);
            set_file_mode_0600(&temp_path)?;
            fs::rename(&temp_path, &self.config_path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&temp_path);
        }
        write_result?;
        Ok(validated)
    }
}

fn reject_persisted_live_order_sending(value: &Value) -> Result<(), HostError> {
    if let Some(map) = value.as_object() {
        for key in FORBIDDEN_LIVE_ORDER_KEYS {
            if let Some(entry) = map.get(key) {
                let enabled = match entry {
                    Value::Bool(flag) => *flag,
                    Value::String(text) => matches!(
                        text.trim().to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on" | "enabled"
                    ),
                    Value::Number(num) => num.as_i64().unwrap_or(0) != 0,
                    _ => false,
                };
                if enabled {
                    return Err(HostError::Configuration(format!(
                        "보안 불변식 위반: 설정 파일에 `{key}` 활성화 상태를 영속할 수 없습니다."
                    )));
                }
            }
        }
    }
    Ok(())
}

fn default_support_directory() -> Result<PathBuf, HostError> {
    if let Some(base) = dirs::data_local_dir() {
        return Ok(base.join(APP_SUPPORT_DIR_NAME));
    }
    if let Some(home) = std::env::var_os("HOME") {
        return Ok(PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join(APP_SUPPORT_DIR_NAME));
    }
    Err(HostError::Configuration(
        "Application Support 디렉터리 경로를 확인할 수 없습니다.".to_string(),
    ))
}

fn create_restricted_file(path: &Path) -> Result<fs::File, HostError> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

pub(crate) fn set_file_mode_0600(path: &Path) -> Result<(), HostError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn default_load_and_roundtrip_save() {
        let dir = tempdir().expect("tempdir");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        assert_eq!(
            store.load().expect("default load"),
            AppConfiguration::default()
        );
        assert!(AppConfiguration::default().balance_privacy_masked);
        assert!(!AppConfiguration::default().trading_mcp_enabled);

        let oauth_cfg = AppConfiguration {
            data_root_base: None,
            domain: "  Example.COM  ".to_string(),
            port: 8443,
            authentication_mode: AuthenticationMode::Oauth,
            trading_mcp_enabled: true,
            balance_privacy_masked: false,
        };
        let saved = store.save(&oauth_cfg).expect("save");
        assert_eq!(saved.domain, "example.com");
        assert_eq!(store.load().expect("reload"), saved);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.config_path())
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn validates_domain_port_and_trading_oauth_requirement() {
        assert!(
            AppConfiguration {
                domain: "https://bad".to_string(),
                ..AppConfiguration::default()
            }
            .validated()
            .is_err()
        );

        assert!(
            AppConfiguration {
                domain: "bad..example".to_string(),
                ..AppConfiguration::default()
            }
            .validated()
            .is_err()
        );

        assert!(
            AppConfiguration {
                domain: "-leading.example".to_string(),
                ..AppConfiguration::default()
            }
            .validated()
            .is_err()
        );

        assert!(
            AppConfiguration {
                port: 0,
                ..AppConfiguration::default()
            }
            .validated()
            .is_err()
        );

        assert!(
            AppConfiguration {
                authentication_mode: AuthenticationMode::None,
                trading_mcp_enabled: true,
                ..AppConfiguration::default()
            }
            .validated()
            .is_err()
        );

        // Empty domain is valid (triggers Quick Tunnel)
        assert!(
            AppConfiguration {
                domain: String::new(),
                ..AppConfiguration::default()
            }
            .validated()
            .is_ok()
        );
    }

    #[test]
    fn rejects_persisted_live_order_sending_and_corrupt_oauth_config() {
        let dir = tempdir().expect("tempdir");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");

        fs::write(
            store.config_path(),
            r#"{"domain":"oauth.example","port":8130,"authenticationMode":"oauth","liveOrderSending":true}"#,
        )
        .expect("write");
        assert!(store.load().is_err());

        fs::write(
            store.config_path(),
            r#"{"domain":"oauth.example","port":0,"authenticationMode":"oauth"}"#,
        )
        .expect("write");
        assert!(store.load().is_err());

        // Legacy JSON missing tradingMcpEnabled and balancePrivacyMasked defaults safely
        fs::write(
            store.config_path(),
            r#"{"domain":"legacy.example","port":8130,"authenticationMode":"oauth"}"#,
        )
        .expect("write");
        let loaded = store.load().expect("legacy load");
        assert!(!loaded.trading_mcp_enabled);
        assert!(loaded.balance_privacy_masked);
    }

    /// `mcp-serve --port 0` binds a port the system assigns, which only tests
    /// use. The packaged app passes its configured port to the server, so this
    /// validation is what keeps the app off a random port: a port of 0 is
    /// refused when validated, saved and loaded, each time for the port itself.
    #[test]
    fn port_zero_is_refused_on_validate_save_and_load() {
        const PORT_REFUSAL: &str = "포트는 1부터 65535 사이여야 합니다.";
        let is_port_refusal = |result: Result<AppConfiguration, HostError>| matches!(result, Err(HostError::Configuration(ref message)) if message == PORT_REFUSAL);
        let zero = AppConfiguration {
            port: 0,
            ..AppConfiguration::default()
        };
        assert!(is_port_refusal(zero.validated()));

        let dir = tempdir().expect("tempdir");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        assert!(is_port_refusal(store.save(&zero)));
        assert!(
            !store.config_path().exists(),
            "a refused save wrote the file"
        );

        fs::write(
            store.config_path(),
            r#"{"domain":"","port":0,"authenticationMode":"none"}"#,
        )
        .expect("write");
        assert!(is_port_refusal(store.load()));
    }

    #[test]
    fn isolates_data_directories_by_auth_mode() {
        let dir = tempdir().expect("tempdir");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        assert_eq!(
            store.data_directory(AuthenticationMode::Oauth),
            dir.path().join("research")
        );
        assert_eq!(
            store.data_directory(AuthenticationMode::None),
            dir.path().join("public-research")
        );
    }
}
