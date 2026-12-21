use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::credentials::{self, CredentialState, ManagedChild};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{AppConfiguration, AuthenticationMode, ConfigurationStore};
use crate::error::HostError;
use crate::log_writer::{BoundedLogWriter, DEFAULT_MAX_LOG_BYTES, read_log_tail};
use crate::secrets::SecretToken;

const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(10);
const KILL_REAP_TIMEOUT: Duration = Duration::from_secs(2);
const QUICK_TUNNEL_TIMEOUT: Duration = Duration::from_secs(20);
const BACKEND_READINESS_TIMEOUT: Duration = Duration::from_secs(60);
const START_BRIEF_WAIT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const MONITOR_POLL_INTERVAL: Duration = Duration::from_millis(100);

pub const ENV_HELPER_BIN: &str = "SKY_BACKCRAFT_HELPER_BIN";
pub const ENV_CLOUDFLARED_BIN: &str = "SKY_BACKCRAFT_CLOUDFLARED_BIN";
pub const ENV_CLOUDFLARED_TUNNEL_TOKEN: &str = "SKY_BACKCRAFT_CLOUDFLARED_TUNNEL_TOKEN";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimePhase {
    Stopped,
    Starting,
    Running,
    Stopping,
    Failed,
}

impl RuntimePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopping => "stopping",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatusDto {
    pub state: String,
    pub public_url: Option<String>,
    pub desktop_port: Option<u16>,
    /// Absolute data root the host passes to the backend as `--data-root` for the
    /// current authentication mode. Derived from the store layout, never persisted.
    #[serde(default)]
    pub data_root: Option<String>,
    #[serde(default)]
    pub data_root_base: Option<PathBuf>,
    pub pid: Option<u32>,
    pub tunnel_running: bool,
    #[serde(default)]
    pub external_tunnel_detected: bool,
    #[serde(default)]
    pub upbit_credentials_configured: bool,
    #[serde(default)]
    pub upbit_credential_state: CredentialState,
    pub oauth_owner_code_available: bool,
    pub last_error: Option<String>,
}

impl RuntimeStatusDto {
    pub fn menu_title(&self) -> String {
        match self.state.as_str() {
            "stopped" => "MCP: 중지됨".to_string(),
            "starting" => "MCP: 시작 중…".to_string(),
            "stopping" => "MCP: 중지 중…".to_string(),
            "running" => match self.public_url.as_deref() {
                Some(url) => {
                    let host = url.strip_prefix("https://").unwrap_or(url);
                    format!("MCP: 실행 중 ({host})")
                }
                None => "MCP: 실행 중".to_string(),
            },
            "failed" => match self.last_error.as_deref() {
                Some(err) => format!("MCP 오류: {}", truncate_chars(err, 48)),
                None => "MCP 오류".to_string(),
            },
            other => format!("MCP: {other}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopBootstrapDto {
    pub desktop_base_url: String,
    pub desktop_token: String,
    pub public_port: u16,
    pub domain: String,
    pub auth_mode: String,
    pub trading_mcp_enabled: bool,
    pub balance_privacy_masked: bool,
    pub runtime: RuntimeStatusDto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildRole {
    Backend,
    Tunnel,
}

type StatusListener = Arc<dyn Fn(RuntimeStatusDto) + Send + Sync>;

struct RuntimeState {
    generation: u64,
    credential_state: CredentialState,
    phase: RuntimePhase,
    config: AppConfiguration,
    store: ConfigurationStore,
    public_url: Option<String>,
    desktop_port: Option<u16>,
    pid: Option<u32>,
    tunnel_running: bool,
    desktop_token: Option<SecretToken>,
    owner_code: Option<SecretToken>,
    last_error: Option<String>,
    status_listener: Option<StatusListener>,
}

impl RuntimeState {
    fn status_dto(&self) -> RuntimeStatusDto {
        let external_tunnel = !self.tunnel_running
            && matches!(self.phase, RuntimePhase::Running)
            && detect_external_cloudflared_daemon();
        RuntimeStatusDto {
            state: self.phase.as_str().to_string(),
            public_url: self.public_url.clone(),
            desktop_port: self.desktop_port,
            data_root: Some(
                self.store
                    .resolved_root(&self.config)
                    .to_string_lossy()
                    .into_owned(),
            ),
            data_root_base: self.config.data_root_base.clone(),
            pid: self.pid,
            tunnel_running: self.tunnel_running || external_tunnel,
            external_tunnel_detected: external_tunnel,
            upbit_credentials_configured: self.credential_state == CredentialState::Stored,
            upbit_credential_state: self.credential_state,
            oauth_owner_code_available: self.owner_code.is_some()
                && matches!(self.phase, RuntimePhase::Running | RuntimePhase::Starting),
            last_error: self.last_error.clone(),
        }
    }

    fn bootstrap_dto(&self) -> DesktopBootstrapDto {
        let (desktop_base_url, desktop_token) =
            match (self.desktop_port, self.desktop_token.as_ref()) {
                (Some(port), Some(token)) if self.phase == RuntimePhase::Running => (
                    format!("http://127.0.0.1:{port}"),
                    token.as_str().to_string(),
                ),
                _ => (String::new(), String::new()),
            };

        DesktopBootstrapDto {
            desktop_base_url,
            desktop_token,
            public_port: self.config.port,
            domain: self.config.domain.clone(),
            auth_mode: self.config.authentication_mode.as_str().to_string(),
            trading_mcp_enabled: self.config.trading_mcp_enabled,
            balance_privacy_masked: self.config.balance_privacy_masked,
            runtime: self.status_dto(),
        }
    }
}

pub struct RuntimeManager {
    store: ConfigurationStore,
    // App copies share the same login Keychain item. Only the owner can
    // start a backend or change keys, even if a second launch failed.
    desktop_owner: Option<std::fs::File>,
    settings_prompt: Mutex<()>,
    lifecycle_lock: Mutex<()>,
    state: Arc<RwLock<RuntimeState>>,
    backend_child: Arc<Mutex<Option<ManagedChild>>>,
    tunnel_child: Arc<Mutex<Option<ManagedChild>>>,
    log_writer: Arc<Mutex<BoundedLogWriter>>,
    helper_override: Option<PathBuf>,
    cloudflared_override: Option<PathBuf>,
    readiness_timeout: Duration,
    stop_timeout: Duration,
}

impl RuntimeManager {
    pub fn new(store: ConfigurationStore) -> Self {
        let (config, initial_error) = match store.load() {
            Ok(cfg) => (cfg, None),
            Err(err) => (AppConfiguration::default(), Some(err.to_string())),
        };
        let initial_phase = if initial_error.is_some() {
            RuntimePhase::Failed
        } else {
            RuntimePhase::Stopped
        };
        let state_store = store.clone();
        let desktop_owner = std::fs::File::open(store.support_dir())
            .ok()
            .filter(|directory| directory.try_lock().is_ok());
        let log_writer =
            BoundedLogWriter::new(store.log_path().to_path_buf(), DEFAULT_MAX_LOG_BYTES);

        Self {
            store,
            desktop_owner,
            settings_prompt: Mutex::new(()),
            lifecycle_lock: Mutex::new(()),
            state: Arc::new(RwLock::new(RuntimeState {
                generation: 0,
                credential_state: credentials::state(),
                phase: initial_phase,
                config,
                store: state_store,
                public_url: None,
                desktop_port: None,
                pid: None,
                tunnel_running: false,
                desktop_token: None,
                owner_code: None,
                last_error: initial_error,
                status_listener: None,
            })),
            backend_child: Arc::new(Mutex::new(None)),
            tunnel_child: Arc::new(Mutex::new(None)),
            log_writer: Arc::new(Mutex::new(log_writer)),
            helper_override: None,
            cloudflared_override: None,
            readiness_timeout: BACKEND_READINESS_TIMEOUT,
            stop_timeout: GRACEFUL_STOP_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_overrides(
        store: ConfigurationStore,
        helper_override: Option<PathBuf>,
        cloudflared_override: Option<PathBuf>,
        readiness_timeout: Duration,
        stop_timeout: Duration,
    ) -> Self {
        let mut mgr = Self::new(store);
        mgr.helper_override = helper_override;
        mgr.cloudflared_override = cloudflared_override;
        mgr.readiness_timeout = readiness_timeout;
        mgr.stop_timeout = stop_timeout;
        mgr
    }

    pub fn set_status_listener(&self, listener: StatusListener) {
        if let Ok(mut guard) = self.state.write() {
            guard.status_listener = Some(listener);
        }
    }

    pub fn store(&self) -> &ConfigurationStore {
        &self.store
    }

    pub fn status(&self) -> RuntimeStatusDto {
        self.state
            .read()
            .map(|guard| guard.status_dto())
            .unwrap_or_else(|poisoned| poisoned.into_inner().status_dto())
    }

    fn require_owner(&self) -> Result<(), HostError> {
        self.desktop_owner.as_ref().map(|_| ()).ok_or_else(||
            HostError::Runtime("앱 데이터 폴더를 잠글 수 없습니다. 다른 Sky Backcraft를 종료한 뒤 앱을 다시 여세요.".into()))
    }

    fn stopped_generation(&self) -> Result<u64, HostError> {
        self.require_owner()?;
        let busy = || HostError::Runtime("서버를 완전히 중지한 뒤 다시 시도하세요.".into());
        let state = self.state.read().map_err(|_| busy())?;
        if !matches!(state.phase, RuntimePhase::Stopped | RuntimePhase::Failed)
            || state.pid.is_some()
        {
            return Err(busy());
        }
        let generation = state.generation;
        drop(state);
        if self.backend_child.lock().map_err(|_| busy())?.is_some() {
            return Err(busy());
        }
        Ok(generation)
    }

    pub(crate) fn edit_credentials(
        &self,
        prompt: impl FnOnce(bool) -> Result<Option<credentials::Change>, HostError>,
    ) -> Result<Option<CredentialState>, HostError> {
        let busy =
            || HostError::Runtime("다른 작업이 진행 중입니다. 잠시 후 다시 시도하세요.".into());
        let _dialog = self.settings_prompt.try_lock().map_err(|_| busy())?;
        let generation = {
            let _guard = self.lifecycle_lock.try_lock().map_err(|_| busy())?;
            self.stopped_generation()?
        };
        let before = credentials::state();
        if before == CredentialState::Unavailable {
            return Err(credentials::unavailable());
        }
        // Never hold a runtime lock while waiting for a person or the AppKit event loop.
        let Some(change) = prompt(before == CredentialState::Stored)? else {
            return Ok(None);
        };
        let _guard = self.lifecycle_lock.try_lock().map_err(|_| busy())?;
        if self.stopped_generation()? != generation || credentials::state() != before {
            return Err(busy());
        }
        let updated = credentials::apply(change)?;
        self.state.write().map_err(|_| busy())?.credential_state = updated;
        self.notify_status();
        Ok(Some(updated))
    }

    pub(crate) fn edit_data_root(
        &self,
        prompt: impl FnOnce(&AppConfiguration, &Path) -> Result<crate::data_root::Selection, HostError>,
    ) -> Result<RuntimeStatusDto, HostError> {
        let busy = || HostError::Runtime("다른 작업이 진행 중입니다. 다시 시도하세요.".into());
        let _dialog = self.settings_prompt.try_lock().map_err(|_| busy())?;
        let (generation, old) = {
            let _guard = self.lifecycle_lock.try_lock().map_err(|_| busy())?;
            (self.stopped_generation()?, self.store.load()?)
        };
        let selection = prompt(&old, self.store.support_dir())?;
        let selected = match selection {
            crate::data_root::Selection::Cancel => return Ok(self.status()),
            crate::data_root::Selection::Default => None,
            crate::data_root::Selection::Custom(base) => {
                crate::data_root::check_base(&base)?;
                Some(base)
            }
        };
        let _guard = self.lifecycle_lock.try_lock().map_err(|_| busy())?;
        if self.stopped_generation()? != generation || self.store.load()? != old {
            return Err(busy());
        }
        let config = self.store.save(&AppConfiguration {
            data_root_base: selected,
            ..old
        })?;
        self.state.write().map_err(|_| busy())?.config = config;
        self.notify_status();
        Ok(self.status())
    }

    pub fn bootstrap(&self) -> DesktopBootstrapDto {
        self.state
            .read()
            .map(|guard| guard.bootstrap_dto())
            .unwrap_or_else(|poisoned| poisoned.into_inner().bootstrap_dto())
    }

    pub fn current_config(&self) -> AppConfiguration {
        self.state
            .read()
            .map(|guard| guard.config.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().config.clone())
    }

    pub fn oauth_owner_code(&self) -> Option<String> {
        self.state.read().ok().and_then(|guard| {
            if matches!(guard.phase, RuntimePhase::Running | RuntimePhase::Starting) {
                guard
                    .owner_code
                    .as_ref()
                    .map(|token| token.as_str().to_string())
            } else {
                None
            }
        })
    }

    pub fn read_logs(&self, max_bytes: Option<usize>) -> Result<(String, String), HostError> {
        let content = read_log_tail(self.store.log_path(), max_bytes)?;
        let log_path = self.store.log_path().to_string_lossy().into_owned();
        Ok((content, log_path))
    }

    pub fn update_config(
        self: &Arc<Self>,
        mut next_config: AppConfiguration,
    ) -> Result<DesktopBootstrapDto, HostError> {
        self.require_owner()?;
        let _guard = self
            .lifecycle_lock
            .lock()
            .map_err(|_| HostError::Runtime("runtime lifecycle lock poisoned".into()))?;
        // A network/settings save cannot change the root, including from a stale form.
        let saved = self.store.load()?;
        if saved != self.current_config() {
            return Err(HostError::Configuration(
                "저장된 설정이 변경됐습니다. 앱을 다시 열어 확인하세요.".into(),
            ));
        }
        next_config.data_root_base = saved.data_root_base;
        let validated = self.store.save(&next_config)?;
        let (needs_restart, is_active) = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| HostError::Runtime("runtime state lock poisoned".to_string()))?;
            let changed = guard.config.network_or_exposure_changed(&validated);
            guard.config = validated;
            let active = matches!(
                guard.phase,
                RuntimePhase::Running | RuntimePhase::Starting | RuntimePhase::Failed
            );
            (changed, active)
        };

        if needs_restart && is_active {
            self.stop_locked(None);
            self.start_locked()?;
        }
        Ok(self.bootstrap())
    }

    pub fn start(self: &Arc<Self>) -> Result<RuntimeStatusDto, HostError> {
        let _guard = self
            .lifecycle_lock
            .lock()
            .map_err(|_| HostError::Runtime("runtime lifecycle lock poisoned".to_string()))?;
        self.start_locked()
    }

    pub fn stop(self: &Arc<Self>) -> Result<RuntimeStatusDto, HostError> {
        let _guard = self
            .lifecycle_lock
            .lock()
            .map_err(|_| HostError::Runtime("runtime lifecycle lock poisoned".to_string()))?;
        self.stop_locked(None);
        Ok(self.status())
    }

    pub fn restart(self: &Arc<Self>) -> Result<RuntimeStatusDto, HostError> {
        let _guard = self
            .lifecycle_lock
            .lock()
            .map_err(|_| HostError::Runtime("runtime lifecycle lock poisoned".to_string()))?;
        self.stop_locked(None);
        self.start_locked()
    }

    pub fn shutdown(self: &Arc<Self>) {
        if let Ok(_guard) = self.lifecycle_lock.lock() {
            self.stop_locked(None);
        }
    }

    fn start_locked(self: &Arc<Self>) -> Result<RuntimeStatusDto, HostError> {
        if let Err(err) = self.require_owner() {
            self.mark_failed_immediate(&err.to_string());
            return Err(err);
        }
        {
            let guard = self
                .state
                .read()
                .map_err(|_| HostError::Runtime("runtime state lock poisoned".to_string()))?;
            if matches!(guard.phase, RuntimePhase::Running | RuntimePhase::Starting) {
                return Ok(guard.status_dto());
            }
        }

        let config = match self.store.load() {
            Ok(cfg) => {
                if let Ok(mut guard) = self.state.write() {
                    guard.config = cfg.clone();
                }
                cfg
            }
            Err(err) => {
                self.mark_failed_immediate(&err.to_string());
                return Err(err);
            }
        };

        if let Err(err) = ensure_port_available(config.port) {
            self.mark_failed_immediate(&err.to_string());
            return Err(err);
        }

        let desktop_port = match allocate_loopback_port_excluding(config.port) {
            Ok(port) => port,
            Err(err) => {
                self.mark_failed_immediate(&err.to_string());
                return Err(err);
            }
        };

        let helper_bin = match self.resolve_backcraft_binary() {
            Ok(path) => path,
            Err(err) => {
                self.mark_failed_immediate(&err.to_string());
                return Err(err);
            }
        };

        if let Ok(mut writer) = self.log_writer.lock() {
            let _ = writer.open();
        }

        let generation = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| HostError::Runtime("runtime state lock poisoned".to_string()))?;
            guard.generation = guard.generation.wrapping_add(1);
            guard.phase = RuntimePhase::Starting;
            guard.public_url = None;
            guard.desktop_port = Some(desktop_port);
            guard.pid = None;
            guard.tunnel_running = false;
            guard.desktop_token = None;
            guard.owner_code = None;
            guard.last_error = None;
            guard.generation
        };
        self.notify_status();

        // Local None is a loopback-only server: no tunnel and no public URL.
        let effective_host = if config.authentication_mode == AuthenticationMode::None {
            None
        } else if config.domain.is_empty() {
            match self.start_quick_tunnel_locked(&config, generation) {
                Ok(host) => Some(host),
                Err(err) => {
                    self.stop_locked(Some(err.to_string()));
                    return Err(err);
                }
            }
        } else {
            // If an explicit tunnel token is supplied via env, manage cloudflared alongside backcraft.
            if let Ok(token) = std::env::var(ENV_CLOUDFLARED_TUNNEL_TOKEN)
                && !token.trim().is_empty()
                && let Err(err) = self.start_named_tunnel_locked(token.trim(), generation)
            {
                self.stop_locked(Some(err.to_string()));
                return Err(err);
            }
            Some(config.domain.clone())
        };

        let data_root = match self.store.ensure_data_directory(&config) {
            Ok(path) => path,
            Err(err) => {
                self.stop_locked(Some(err.to_string()));
                return Err(err);
            }
        };

        let pair = match self.load_launch_credentials(&config) {
            Ok(pair) => pair,
            Err(err) => {
                self.stop_locked(Some(err.to_string()));
                return Err(err);
            }
        };
        // This launch only: the stored setting keeps the owner's choice.
        let launch_config = AppConfiguration {
            trading_mcp_enabled: config.trading_mcp_enabled && pair.is_some(),
            ..config.clone()
        };
        let args = match build_backend_arguments(
            &launch_config,
            &data_root,
            desktop_port,
            effective_host.as_deref(),
        ) {
            Ok(args) => args,
            Err(err) => {
                self.stop_locked(Some(err.to_string()));
                return Err(err);
            }
        };

        let desktop_token = match SecretToken::generate_hex_64() {
            Ok(token) => token,
            Err(err) => {
                self.stop_locked(Some(err.to_string()));
                return Err(err);
            }
        };
        let owner_code = if config.authentication_mode == AuthenticationMode::Oauth {
            match SecretToken::generate_hex_64() {
                Ok(code) => Some(code),
                Err(err) => {
                    self.stop_locked(Some(err.to_string()));
                    return Err(err);
                }
            }
        } else {
            None
        };

        let mut command = Command::new(&helper_bin);
        if let Err(err) = credentials::prepare(&mut command, pair.as_ref()) {
            self.stop_locked(Some(err.to_string()));
            return Err(err);
        }
        command.args(&args);
        let (child, stdout, stderr) =
            match credentials::launch(&command, &desktop_token, owner_code.as_ref(), pair) {
                Ok(child) => child,
                Err(err) => {
                    self.stop_locked(Some(err.to_string()));
                    return Err(err);
                }
            };
        let pid = child.id();

        if let Ok(mut slot) = self.backend_child.lock() {
            *slot = Some(child);
        }

        {
            if let Ok(mut guard) = self.state.write() {
                guard.pid = Some(pid);
                guard.desktop_port = Some(desktop_port);
                guard.desktop_token = Some(desktop_token);
                guard.owner_code = owner_code;
                guard.public_url = effective_host.as_ref().map(|h| format!("https://{h}"));
            }
        }
        self.append_log_line(&format!(
            "backcraft 시작: pid={pid}, public=127.0.0.1:{}, desktop=127.0.0.1:{desktop_port}, host={}",
            config.port,
            effective_host.as_deref().unwrap_or("loopback")
        ));
        self.notify_status();

        let (ready_tx, ready_rx) = mpsc::channel::<bool>();

        self.spawn_backend_stream_reader(stdout, generation, ready_tx.clone());
        self.spawn_backend_stream_reader(stderr, generation, ready_tx);

        self.spawn_child_monitor(ChildRole::Backend, generation);
        self.spawn_readiness_watchdog(generation);

        let _ = ready_rx.recv_timeout(START_BRIEF_WAIT);
        Ok(self.status())
    }

    /// A missing or unreadable key starts the backend without trading for this
    /// launch only; public data and paper sessions need no key.
    fn load_launch_credentials(
        &self,
        config: &AppConfiguration,
    ) -> Result<Option<credentials::Pair>, HostError> {
        let loaded = if config.authentication_mode == AuthenticationMode::Oauth {
            credentials::load()
        } else {
            Ok(None)
        };
        let (pair, state) = launch_credentials(loaded, credentials::state);
        self.state
            .write()
            .map_err(|_| HostError::Runtime("runtime state lock poisoned".into()))?
            .credential_state = state;
        let pair = pair?;
        let degraded = (config.trading_mcp_enabled && pair.is_none()).then(|| {
            if state == CredentialState::Unavailable {
                "키체인에서 업비트 키를 읽을 수 없어 실거래 연동 없이 시작했습니다. 키체인을 잠금 해제하거나 키를 다시 등록한 뒤 앱을 다시 시작하면 연동이 켜집니다."
            } else {
                "업비트 키를 찾을 수 없어 실거래 연동 없이 시작했습니다. 키를 등록한 뒤 앱을 다시 시작하면 연동이 켜집니다."
            }
        });
        if let Some(reason) = degraded {
            // Running phase never renders last_error as a failure; it carries the reason.
            if let Ok(mut guard) = self.state.write() {
                guard.last_error = Some(reason.to_string());
            }
            self.append_log_line(reason);
        }
        Ok(pair)
    }

    fn start_quick_tunnel_locked(
        self: &Arc<Self>,
        config: &AppConfiguration,
        generation: u64,
    ) -> Result<String, HostError> {
        let bin = self.resolve_cloudflared_binary().ok_or_else(|| {
            HostError::Runtime("Quick Tunnel을 사용하려면 cloudflared가 필요합니다.".to_string())
        })?;

        let mut cmd = Command::new(&bin);
        cmd.args([
            "tunnel",
            "--url",
            &format!("http://127.0.0.1:{}", config.port),
            "--no-autoupdate",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        apply_sanitized_tunnel_env(&mut cmd);

        let mut child = cmd.spawn().map_err(|err| {
            HostError::Runtime(format!(
                "cloudflared Quick Tunnel을 시작하지 못했습니다 ({}): {err}",
                bin.display()
            ))
        })?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        if let Ok(mut slot) = self.tunnel_child.lock() {
            *slot = Some(ManagedChild::Tunnel(child));
        }
        if let Ok(mut guard) = self.state.write() {
            guard.tunnel_running = true;
        }
        self.append_log_line("cloudflared Quick Tunnel 시작");
        self.notify_status();

        let (host_tx, host_rx) = mpsc::channel::<String>();
        let accumulator = Arc::new(Mutex::new(TunnelUrlAccumulator::new(8_192)));

        if let Some(out) = stdout {
            self.spawn_tunnel_stream_reader(out, Arc::clone(&accumulator), Some(host_tx.clone()));
        }
        if let Some(err_stream) = stderr {
            self.spawn_tunnel_stream_reader(err_stream, accumulator, Some(host_tx));
        }

        self.spawn_child_monitor(ChildRole::Tunnel, generation);

        let deadline = Instant::now() + QUICK_TUNNEL_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(HostError::Runtime(
                    "Quick Tunnel 주소를 20초 안에 받지 못했습니다.".to_string(),
                ));
            }
            match host_rx.recv_timeout(remaining.min(POLL_INTERVAL)) {
                Ok(host) => return Ok(host),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !self.is_generation_active(generation) {
                        return Err(HostError::Runtime(
                            "Quick Tunnel 시작이 취소되었습니다.".to_string(),
                        ));
                    }
                    let tunnel_alive = self
                        .tunnel_child
                        .lock()
                        .ok()
                        .and_then(|slot| slot.as_ref().map(|_| true))
                        .unwrap_or(false);
                    if !tunnel_alive {
                        return Err(HostError::Runtime(
                            "Quick Tunnel 프로세스가 주소를 반환하기 전에 종료되었습니다."
                                .to_string(),
                        ));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(HostError::Runtime(
                        "Quick Tunnel 출력 스트림이 예상치 못하게 닫혔습니다.".to_string(),
                    ));
                }
            }
        }
    }

    fn start_named_tunnel_locked(
        self: &Arc<Self>,
        token: &str,
        generation: u64,
    ) -> Result<(), HostError> {
        let bin = self.resolve_cloudflared_binary().ok_or_else(|| {
            HostError::Runtime(
                "Cloudflare Tunnel을 시작하려면 cloudflared가 필요합니다.".to_string(),
            )
        })?;

        let mut cmd = Command::new(&bin);
        cmd.args(["tunnel", "--no-autoupdate", "run"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_sanitized_tunnel_env(&mut cmd);
        cmd.env("TUNNEL_TOKEN", token);

        let mut child = cmd.spawn().map_err(|err| {
            HostError::Runtime(format!(
                "cloudflared Tunnel을 시작하지 못했습니다 ({}): {err}",
                bin.display()
            ))
        })?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        if let Ok(mut slot) = self.tunnel_child.lock() {
            *slot = Some(ManagedChild::Tunnel(child));
        }
        if let Ok(mut guard) = self.state.write() {
            guard.tunnel_running = true;
        }
        self.append_log_line("cloudflared named tunnel 시작");

        let accumulator = Arc::new(Mutex::new(TunnelUrlAccumulator::new(1_024)));
        if let Some(out) = stdout {
            self.spawn_tunnel_stream_reader(out, Arc::clone(&accumulator), None);
        }
        if let Some(err_stream) = stderr {
            self.spawn_tunnel_stream_reader(err_stream, accumulator, None);
        }

        self.spawn_child_monitor(ChildRole::Tunnel, generation);
        Ok(())
    }

    fn stop_locked(&self, failure_reason: Option<String>) {
        let has_children = self.backend_child.lock().ok().is_some_and(|s| s.is_some())
            || self.tunnel_child.lock().ok().is_some_and(|s| s.is_some());

        {
            if let Ok(mut guard) = self.state.write() {
                guard.generation = guard.generation.wrapping_add(1);
                if has_children {
                    guard.phase = RuntimePhase::Stopping;
                }
            }
        }
        if has_children {
            self.notify_status();
            self.terminate_all_children();
        }

        if let Ok(mut writer) = self.log_writer.lock() {
            if let Some(reason) = failure_reason.as_deref() {
                let _ = writer.write_line(&format!("오류: {reason}"));
            }
            let _ = writer.close();
        }

        {
            if let Ok(mut guard) = self.state.write() {
                guard.pid = None;
                guard.desktop_port = None;
                guard.public_url = None;
                guard.tunnel_running = false;
                guard.desktop_token = None;
                guard.owner_code = None;
                match failure_reason {
                    Some(reason) => {
                        guard.phase = RuntimePhase::Failed;
                        guard.last_error = Some(reason);
                    }
                    None => {
                        guard.phase = RuntimePhase::Stopped;
                        guard.last_error = None;
                    }
                }
            }
        }
        self.notify_status();
    }

    fn terminate_all_children(&self) {
        let slots = [&self.backend_child, &self.tunnel_child];

        for slot in slots {
            if let Ok(mut guard) = slot.lock()
                && let Some(child) = guard.as_mut()
            {
                let pid = child.id();
                send_sigterm(pid);
            }
        }

        let deadline = Instant::now() + self.stop_timeout;
        while Instant::now() < deadline {
            if self.reap_exited_children() == 0 {
                return;
            }
            thread::sleep(POLL_INTERVAL);
        }

        if self.reap_exited_children() > 0 {
            self.append_log_line("SIGTERM 대기 시간(10초)을 초과하여 SIGKILL을 전송합니다.");
            for slot in slots {
                if let Ok(mut guard) = slot.lock()
                    && let Some(child) = guard.as_mut()
                {
                    let pid = child.id();
                    send_sigkill(pid);
                    let _ = child.kill();
                }
            }
            let kill_deadline = Instant::now() + KILL_REAP_TIMEOUT;
            while Instant::now() < kill_deadline {
                if self.reap_exited_children() == 0 {
                    return;
                }
                thread::sleep(POLL_INTERVAL);
            }
        }
    }

    fn reap_exited_children(&self) -> usize {
        let mut alive = 0;
        for slot in [&self.backend_child, &self.tunnel_child] {
            if let Ok(mut guard) = slot.lock() {
                let exited = match guard.as_mut() {
                    Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
                    None => false,
                };
                if exited {
                    *guard = None;
                } else if guard.is_some() {
                    alive += 1;
                }
            }
        }
        alive
    }

    fn spawn_backend_stream_reader<R: Read + Send + 'static>(
        self: &Arc<Self>,
        stream: R,
        generation: u64,
        ready_tx: mpsc::Sender<bool>,
    ) {
        let manager = Arc::clone(self);
        thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if let Ok(mut writer) = manager.log_writer.lock() {
                            let _ = writer.write(&line);
                        }
                        if !manager.is_generation_active(generation) {
                            continue;
                        }
                        let text = String::from_utf8_lossy(&line);
                        if let Some(port) = parse_desktop_listening_port(&text)
                            && let Ok(mut guard) = manager.state.write()
                            && guard.generation == generation
                        {
                            guard.desktop_port = Some(port);
                        }
                        if is_mcp_listening_line(&text) {
                            let transitioned = {
                                if let Ok(mut guard) = manager.state.write()
                                    && guard.generation == generation
                                    && guard.phase == RuntimePhase::Starting
                                {
                                    guard.phase = RuntimePhase::Running;
                                    true
                                } else {
                                    false
                                }
                            };
                            if transitioned {
                                manager.notify_status();
                                let _ = ready_tx.send(true);
                            }
                        }
                    }
                }
            }
        });
    }

    fn spawn_tunnel_stream_reader<R: Read + Send + 'static>(
        self: &Arc<Self>,
        stream: R,
        accumulator: Arc<Mutex<TunnelUrlAccumulator>>,
        host_tx: Option<mpsc::Sender<String>>,
    ) {
        let log_writer = Arc::clone(&self.log_writer);
        thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut buf = [0u8; 2048];
            let mut delivered = false;
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if let Ok(mut writer) = log_writer.lock() {
                            let _ = writer.write(chunk);
                        }
                        if !delivered
                            && let Some(tx) = host_tx.as_ref()
                            && let Ok(mut acc) = accumulator.lock()
                            && let Some(host) = acc.append(chunk)
                        {
                            delivered = true;
                            let _ = tx.send(host);
                        }
                    }
                }
            }
        });
    }

    fn spawn_child_monitor(self: &Arc<Self>, role: ChildRole, generation: u64) {
        let manager = Arc::clone(self);
        thread::spawn(move || {
            let slot = match role {
                ChildRole::Backend => Arc::clone(&manager.backend_child),
                ChildRole::Tunnel => Arc::clone(&manager.tunnel_child),
            };
            loop {
                if !manager.is_generation_active(generation) {
                    return;
                }
                let exited_status: Option<Result<ExitStatus, std::io::Error>> = {
                    if let Ok(mut guard) = slot.lock() {
                        match guard.as_mut() {
                            Some(child) => match child.try_wait() {
                                Ok(Some(status)) => {
                                    *guard = None;
                                    Some(Ok(status))
                                }
                                Ok(None) => None,
                                Err(err) => {
                                    *guard = None;
                                    Some(Err(err))
                                }
                            },
                            None => return,
                        }
                    } else {
                        return;
                    }
                };

                if let Some(status_result) = exited_status {
                    manager.handle_unexpected_exit(role, generation, status_result);
                    return;
                }
                thread::sleep(MONITOR_POLL_INTERVAL);
            }
        });
    }

    fn spawn_readiness_watchdog(self: &Arc<Self>, generation: u64) {
        let manager = Arc::clone(self);
        let timeout = self.readiness_timeout;
        thread::spawn(move || {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                let still_starting = manager.state.read().ok().is_some_and(|g| {
                    g.generation == generation && g.phase == RuntimePhase::Starting
                });
                if !still_starting {
                    return;
                }
                thread::sleep(MONITOR_POLL_INTERVAL);
            }
            if let Ok(_guard) = manager.lifecycle_lock.lock() {
                let still_starting = manager.state.read().ok().is_some_and(|g| {
                    g.generation == generation && g.phase == RuntimePhase::Starting
                });
                if still_starting {
                    manager.stop_locked(Some(
                        "MCP가 준비 제한 시간 안에 응답하지 않았습니다. 로그를 확인하세요."
                            .to_string(),
                    ));
                }
            }
        });
    }

    fn handle_unexpected_exit(
        self: &Arc<Self>,
        role: ChildRole,
        generation: u64,
        status: Result<ExitStatus, std::io::Error>,
    ) {
        if let Ok(_guard) = self.lifecycle_lock.lock() {
            if !self.is_generation_active(generation) {
                return;
            }
            let detail = match status {
                Ok(exit) => match exit.code() {
                    Some(code) => format!("코드 {code}"),
                    None => "시그널 종료".to_string(),
                },
                Err(err) => err.to_string(),
            };
            let message = match role {
                ChildRole::Backend => format!("backcraft가 예기치 않게 종료되었습니다 ({detail})."),
                ChildRole::Tunnel => format!("cloudflared 터널이 종료되었습니다 ({detail})."),
            };
            self.stop_locked(Some(message));
        }
    }

    fn is_generation_active(&self, generation: u64) -> bool {
        self.state.read().ok().is_some_and(|guard| {
            guard.generation == generation
                && matches!(guard.phase, RuntimePhase::Starting | RuntimePhase::Running)
        })
    }

    fn mark_failed_immediate(&self, message: &str) {
        self.append_log_line(&format!("오류: {message}"));
        if let Ok(mut guard) = self.state.write() {
            guard.phase = RuntimePhase::Failed;
            guard.last_error = Some(message.to_string());
        }
        self.notify_status();
    }

    fn append_log_line(&self, line: &str) {
        if let Ok(mut writer) = self.log_writer.lock() {
            let _ = writer.write_line(line);
        }
    }

    fn notify_status(&self) {
        let (listener, dto) = match self.state.read() {
            Ok(guard) => (guard.status_listener.clone(), guard.status_dto()),
            Err(_) => return,
        };
        if let Some(callback) = listener {
            callback(dto);
        }
    }

    fn resolve_backcraft_binary(&self) -> Result<PathBuf, HostError> {
        if let Some(path) = self.helper_override.as_ref() {
            return verify_executable(path);
        }
        resolve_backcraft_binary()
    }

    fn resolve_cloudflared_binary(&self) -> Option<PathBuf> {
        if let Some(path) = self.cloudflared_override.as_ref() {
            return verify_executable(path).ok();
        }
        resolve_cloudflared_binary()
    }
}

impl Drop for RuntimeManager {
    fn drop(&mut self) {
        self.terminate_all_children();
    }
}

/// Resolves the `backcraft` helper binary:
/// 1. `SKY_BACKCRAFT_HELPER_BIN` environment variable (fail-closed if set to an invalid path).
/// 2. Sibling executable `<current_exe_dir>/backcraft` (`Contents/MacOS/backcraft`).
pub fn resolve_backcraft_binary() -> Result<PathBuf, HostError> {
    if let Some(raw) = std::env::var_os(ENV_HELPER_BIN) {
        let path = PathBuf::from(raw);
        if !path.as_os_str().is_empty() {
            return verify_executable(&path).map_err(|err| {
                HostError::Runtime(format!(
                    "{ENV_HELPER_BIN} 경로에서 실행 가능한 backcraft를 찾을 수 없습니다 ({}): {err}",
                    path.display()
                ))
            });
        }
    }

    let current_exe = std::env::current_exe().map_err(|err| {
        HostError::Runtime(format!("현재 실행 파일 경로를 확인할 수 없습니다: {err}"))
    })?;
    let sibling = current_exe
        .parent()
        .ok_or_else(|| HostError::Runtime("실행 파일의 부모 디렉터리가 없습니다.".to_string()))?
        .join("backcraft");

    verify_executable(&sibling).map_err(|_| {
        HostError::Runtime(format!(
            "앱 번들에서 backcraft 실행 파일을 찾지 못했습니다 ({}). {ENV_HELPER_BIN} 또는 번들 구성을 확인하세요.",
            sibling.display()
        ))
    })
}

pub fn resolve_cloudflared_binary() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os(ENV_CLOUDFLARED_BIN) {
        let path = PathBuf::from(raw);
        if !path.as_os_str().is_empty() {
            return verify_executable(&path).ok();
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let sibling = parent.join("cloudflared");
        if verify_executable(&sibling).is_ok() {
            return Some(sibling);
        }
    }
    for candidate in [
        "/opt/homebrew/bin/cloudflared",
        "/usr/local/bin/cloudflared",
        "/usr/bin/cloudflared",
    ] {
        let path = PathBuf::from(candidate);
        if verify_executable(&path).is_ok() {
            return Some(path);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("cloudflared");
            if verify_executable(&candidate).is_ok() {
                return Some(candidate);
            }
        }
    }
    None
}

fn verify_executable(path: &Path) -> Result<PathBuf, HostError> {
    let meta = std::fs::metadata(path).map_err(|err| {
        HostError::Runtime(format!(
            "파일에 접근할 수 없습니다 ({}): {err}",
            path.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(HostError::Runtime(format!(
            "실행 파일이 아닙니다: {}",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(HostError::Runtime(format!(
                "실행 권한이 없습니다: {}",
                path.display()
            )));
        }
    }
    Ok(path.to_path_buf())
}

/// Allocates an ephemeral loopback port (`127.0.0.1:0`) and releases the listener
/// immediately so `backcraft` can bind it via `--desktop-port`.
pub fn allocate_loopback_port() -> Result<u16, HostError> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|err| {
        HostError::Runtime(format!("루프백 임시 포트를 할당하지 못했습니다: {err}"))
    })?;
    let port = listener.local_addr()?.port();
    drop(listener);
    if port == 0 {
        return Err(HostError::Runtime(
            "OS가 유효한 루프백 포트를 반환하지 않았습니다.".to_string(),
        ));
    }
    Ok(port)
}

fn allocate_loopback_port_excluding(excluded: u16) -> Result<u16, HostError> {
    for _ in 0..8 {
        let port = allocate_loopback_port()?;
        if port != excluded {
            return Ok(port);
        }
    }
    Err(HostError::Runtime(
        "공개 포트와 겹치지 않는 전용 Desktop 루프백 포트를 할당하지 못했습니다.".to_string(),
    ))
}

pub fn ensure_port_available(port: u16) -> Result<(), HostError> {
    if port == 0 {
        return Err(HostError::Configuration(
            "포트는 1부터 65535 사이여야 합니다.".to_string(),
        ));
    }
    let listener = TcpListener::bind(("127.0.0.1", port)).map_err(|_| {
        HostError::Runtime(format!("포트 {port}을 이미 다른 프로세스가 사용 중입니다."))
    })?;
    drop(listener);
    Ok(())
}

/// Maps a Keychain read to the pair this launch may use and the state to show.
/// A malformed record stays fatal; an unreadable Keychain launches without a key.
fn launch_credentials(
    loaded: Result<Option<credentials::Pair>, HostError>,
    metadata_state: impl FnOnce() -> CredentialState,
) -> (
    Result<Option<credentials::Pair>, HostError>,
    CredentialState,
) {
    match loaded {
        Ok(Some(pair)) => (Ok(Some(pair)), CredentialState::Stored),
        // Malformed records must be replaceable even after an OAuth
        // autostart failure. Metadata lookup never reads the key bytes.
        Ok(None) => (Ok(None), metadata_state()),
        Err(err @ HostError::Configuration(_)) => (Err(err), metadata_state()),
        Err(_) => (Ok(None), CredentialState::Unavailable),
    }
}

/// Builds the exact `backcraft mcp-serve` CLI argument list.
///
/// Invariants:
/// - Always binds loopback `127.0.0.1` on both `--port` and `--desktop-port`.
/// - NEVER emits `--allow-live-orders`.
/// - Emits `--trading-mcp --live-order-control` ONLY when `authentication_mode == Oauth`
///   and `trading_mcp_enabled == true`.
/// - `None` is a plain loopback Local server: no auth flag and no `--allow-host`.
pub fn build_backend_arguments(
    configuration: &AppConfiguration,
    data_directory: &Path,
    desktop_port: u16,
    effective_host: Option<&str>,
) -> Result<Vec<String>, HostError> {
    let config = configuration.validated()?;
    let host = if config.domain.is_empty() {
        effective_host.map(str::trim).filter(|h| !h.is_empty())
    } else {
        Some(config.domain.as_str())
    };
    let mut args = vec![
        "mcp-serve".to_string(),
        "--bind".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        config.port.to_string(),
        "--desktop-port".to_string(),
        desktop_port.to_string(),
        "--data-root".to_string(),
        data_directory.to_string_lossy().into_owned(),
    ];
    match config.authentication_mode {
        AuthenticationMode::None => {}
        AuthenticationMode::Oauth => {
            let Some(h) = host else {
                return Err(HostError::Configuration(
                    "OAuth 모드에는 도메인 또는 Quick Tunnel 호스트가 필요합니다.".to_string(),
                ));
            };
            args.push("--allow-host".to_string());
            args.push(h.to_string());
            args.push("--oauth".to_string());
            args.push("--public-url".to_string());
            args.push(format!("https://{h}"));
            if config.trading_mcp_enabled {
                args.push("--trading-mcp".to_string());
                args.push("--live-order-control".to_string());
            }
        }
    }
    Ok(args)
}

fn detect_external_cloudflared_daemon() -> bool {
    #[cfg(all(unix, not(test)))]
    {
        matches!(
            Command::new("/usr/bin/pgrep")
                .args(["-x", "cloudflared"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
            Ok(status) if status.success()
        )
    }
    #[cfg(any(not(unix), test))]
    {
        false
    }
}

fn apply_sanitized_tunnel_env(command: &mut Command) {
    let allowed: HashSet<&str> = [
        "PATH",
        "HOME",
        "TMPDIR",
        "USER",
        "LOGNAME",
        "SHELL",
        "LANG",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "all_proxy",
    ]
    .into_iter()
    .collect();

    command.env_clear();
    for (key, value) in std::env::vars_os() {
        if let Some(key_str) = key.to_str()
            && (allowed.contains(key_str)
                || key_str.starts_with("LC_")
                || key_str.starts_with("XPC_")
                || key_str.starts_with("__CF"))
        {
            command.env(key, value);
        }
    }
}

/// Copies `text` to the macOS system pasteboard via `/usr/bin/pbcopy` stdin
/// without exposing the secret in command-line arguments or environment variables.
pub fn copy_to_clipboard(text: &str) -> Result<(), HostError> {
    #[cfg(target_os = "macos")]
    {
        let mut child = Command::new("/usr/bin/pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| HostError::Runtime(format!("pbcopy 실행 실패: {err}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        let status = child.wait()?;
        if !status.success() {
            return Err(HostError::Runtime(format!(
                "pbcopy가 오류로 종료되었습니다: {status}"
            )));
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
        Err(HostError::Runtime(
            "clipboard copy is only supported on macOS".to_string(),
        ))
    }
}

/// Opens a directory in macOS Finder via `/usr/bin/open`.
pub fn open_directory_in_finder(dir: &Path) -> Result<(), HostError> {
    std::fs::create_dir_all(dir)?;
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| HostError::Runtime(format!("로그 폴더 열기 실패: {err}")))?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        Ok(())
    }
}

pub fn parse_desktop_listening_port(line: &str) -> Option<u16> {
    if let Ok(value) = serde_json::from_str::<Value>(line.trim()) {
        let event = value
            .get("event")
            .or_else(|| value.get("fields").and_then(|f| f.get("event")))
            .and_then(Value::as_str);
        if event == Some("desktop_mcp_listening") {
            let port_val = value
                .get("desktop_port")
                .or_else(|| value.get("fields").and_then(|f| f.get("desktop_port")))
                .and_then(Value::as_u64);
            if let Some(port) = port_val.and_then(|p| u16::try_from(p).ok())
                && port > 0
            {
                return Some(port);
            }
        }
    }
    if line.contains("desktop_mcp_listening")
        && let Some(idx) = line.find("desktop_port")
    {
        let rest = &line[idx + "desktop_port".len()..];
        let digits: String = rest
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(port) = digits.parse::<u16>()
            && port > 0
        {
            return Some(port);
        }
    }
    None
}

pub fn is_mcp_listening_line(line: &str) -> bool {
    if let Ok(value) = serde_json::from_str::<Value>(line.trim()) {
        let event = value
            .get("event")
            .or_else(|| value.get("fields").and_then(|f| f.get("event")))
            .and_then(Value::as_str);
        if let Some(ev) = event {
            return ev == "mcp_listening";
        }
    }
    // Fallback for plain text logs without matching `desktop_mcp_listening`.
    let bytes = line.as_bytes();
    let needle = b"mcp_listening";
    let mut offset = 0;
    while let Some(pos) = line[offset..].find("mcp_listening") {
        let abs = offset + pos;
        let preceded_by_ident = abs > 0 && {
            let prev = bytes[abs - 1];
            prev.is_ascii_alphanumeric() || prev == b'_'
        };
        let followed_by_ident = abs + needle.len() < bytes.len() && {
            let next = bytes[abs + needle.len()];
            next.is_ascii_alphanumeric() || next == b'_'
        };
        if !preceded_by_ident && !followed_by_ident {
            return true;
        }
        offset = abs + needle.len();
    }
    false
}

pub struct TunnelUrlAccumulator {
    max_bytes: usize,
    buffer: Vec<u8>,
}

impl TunnelUrlAccumulator {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(64),
            buffer: Vec::new(),
        }
    }

    pub fn append(&mut self, chunk: &[u8]) -> Option<String> {
        self.buffer.extend_from_slice(chunk);
        if self.buffer.len() > self.max_bytes {
            let drop_count = self.buffer.len() - self.max_bytes;
            self.buffer.drain(..drop_count);
        }
        let text = String::from_utf8_lossy(&self.buffer);
        if let Some(host) = extract_trycloudflare_host(&text) {
            self.buffer.clear();
            return Some(host);
        }
        None
    }
}

pub fn extract_trycloudflare_host(text: &str) -> Option<String> {
    const SUFFIX: &str = ".trycloudflare.com";
    let mut start = 0;
    while let Some(rel) = text[start..].find(SUFFIX) {
        let suffix_idx = start + rel;
        let prefix = &text[..suffix_idx];
        let sub_start = prefix
            .rfind(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
            .map_or(0, |idx| idx + 1);
        let subdomain = &prefix[sub_start..];
        if !subdomain.is_empty() && !subdomain.starts_with('-') && !subdomain.ends_with('-') {
            return Some(format!("{subdomain}{SUFFIX}"));
        }
        start = suffix_idx + SUFFIX.len();
    }
    None
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(unix)]
fn send_sigterm(pid: u32) {
    send_signal(pid, libc::SIGTERM);
}

#[cfg(not(unix))]
fn send_sigterm(_pid: u32) {}

#[cfg(unix)]
fn send_sigkill(pid: u32) {
    send_signal(pid, libc::SIGKILL);
}

#[cfg(not(unix))]
fn send_sigkill(_pid: u32) {}

#[cfg(unix)]
fn send_signal(pid: u32, signal: libc::c_int) {
    if let Ok(signed_pid) = libc::pid_t::try_from(pid)
        && signed_pid > 0
    {
        // SAFETY: `signed_pid > 0` targets only the specific child process PID
        // owned by this RuntimeManager, never process group 0 or -1.
        unsafe {
            libc::kill(signed_pid, signal);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn settings_save_never_overwrites_a_broken_or_externally_changed_root() {
        let tmp = tempdir().expect("fixture");
        let store = ConfigurationStore::new(Some(tmp.path().into())).expect("store");
        let manager = Arc::new(RuntimeManager::new(store.clone()));
        fs::write(store.config_path(), b"{broken").expect("malformed fixture");
        assert!(manager.update_config(AppConfiguration::default()).is_err());
        assert_eq!(fs::read(store.config_path()).expect("original"), b"{broken");
        let changed = AppConfiguration {
            data_root_base: Some(tmp.path().canonicalize().expect("existing parent")),
            ..AppConfiguration::default()
        };
        store.save(&changed).expect("external change");
        assert!(manager.update_config(AppConfiguration::default()).is_err());
        assert_eq!(store.load().expect("read"), changed);
    }

    #[test]
    fn bootstrap_waits_for_listener_before_giving_the_webview_a_token() {
        let dir = tempdir().expect("temporary root");
        let manager = RuntimeManager::new(
            ConfigurationStore::new(Some(dir.path().into())).expect("configuration"),
        );
        {
            let mut state = manager.state.write().expect("state");
            state.phase = RuntimePhase::Starting;
            state.desktop_port = Some(54321);
            state.desktop_token = Some(SecretToken::generate_hex_64().expect("fixture token"));
        }
        let starting = manager.bootstrap();
        assert!(starting.desktop_base_url.is_empty() && starting.desktop_token.is_empty());
        manager.state.write().expect("state").phase = RuntimePhase::Running;
        let ready = manager.bootstrap();
        assert_eq!(ready.desktop_base_url, "http://127.0.0.1:54321");
        assert_eq!(ready.desktop_token.len(), 64);
    }

    #[test]
    fn root_choice_is_stopped_only_and_survives_settings_reload_and_reset() {
        use crate::data_root::Selection;
        let home = tempdir().expect("support");
        let parent = tempdir().expect("external location");
        let base = parent.path().canonicalize().expect("canonical folder");
        let store = ConfigurationStore::new(Some(home.path().to_owned())).expect("store");
        let manager = Arc::new(RuntimeManager::new(store.clone()));
        assert!(
            manager
                .edit_data_root(|_, _| Ok(Selection::Cancel))
                .expect("cancel")
                .data_root_base
                .is_none()
        );
        assert!(!store.config_path().exists());
        manager.state.write().expect("state").phase = RuntimePhase::Running;
        assert!(
            manager
                .edit_data_root(|_, _| panic!("running server must not present the picker"))
                .is_err()
        );
        manager.state.write().expect("state").phase = RuntimePhase::Stopped;
        assert!(
            manager
                .edit_data_root(|_, _| {
                    manager.state.write().expect("state").generation += 1;
                    Ok(Selection::Custom(base.clone()))
                })
                .is_err()
        );
        assert!(!store.config_path().exists());
        let chosen = manager
            .edit_data_root(|_, _| Ok(Selection::Custom(base.clone())))
            .expect("select");
        assert_eq!(chosen.data_root_base.as_deref(), Some(base.as_path()));
        assert_eq!(
            chosen.data_root.as_deref(),
            base.join("public-research").to_str()
        );
        assert!(!base.join("public-research").exists());
        let oauth = AppConfiguration {
            authentication_mode: AuthenticationMode::Oauth,
            ..Default::default()
        };
        let current = manager.update_config(oauth).expect("save network settings");
        assert_eq!(current.runtime.state, "stopped");
        assert_eq!(
            current.runtime.data_root.as_deref(),
            base.join("research").to_str()
        );
        let saved = store.load().expect("persisted");
        assert_eq!(saved.data_root_base, Some(base.clone()));
        let data = store.ensure_data_directory(&saved).expect("new root");
        assert_eq!(data, base.join("research"));
        fs::write(data.join("keep"), "original").expect("fixture");
        let reset = manager
            .edit_data_root(|_, _| Ok(Selection::Default))
            .expect("reset");
        assert_eq!(
            reset.data_root.as_deref(),
            home.path().join("research").to_str()
        );
        assert!(store.load().expect("default").data_root_base.is_none());
        assert_eq!(
            fs::read_to_string(data.join("keep")).expect("preserved"),
            "original"
        );
        assert_eq!(
            store.load().expect("mode").authentication_mode,
            AuthenticationMode::Oauth
        );
    }

    #[test]
    fn credential_change_is_rechecked_after_the_native_prompt() {
        let dir = tempdir().expect("tempdir");
        let store = ConfigurationStore::new(Some(dir.path().to_owned())).expect("store");
        let manager = RuntimeManager::new(store);
        let result = manager.edit_credentials(|_| {
            assert!(
                manager
                    .edit_credentials(|_| panic!("nested prompt"))
                    .is_err()
            );
            manager.state.write().expect("state").generation += 1;
            Ok(Some(credentials::Change::Delete))
        });
        assert!(result.is_err());
        for phase in [
            RuntimePhase::Starting,
            RuntimePhase::Running,
            RuntimePhase::Stopping,
        ] {
            manager.state.write().expect("state").phase = phase;
            assert!(
                manager
                    .edit_credentials(|_| panic!("active server prompted"))
                    .is_err()
            );
        }
        manager.state.write().expect("state").phase = RuntimePhase::Failed;
        manager.state.write().expect("state").pid = Some(1);
        assert!(
            manager
                .edit_credentials(|_| panic!("live pid prompted"))
                .is_err()
        );
    }

    #[test]
    fn builds_backend_arguments_for_all_modes_without_allow_live_orders() {
        let dir = tempdir().expect("tempdir");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");

        let none_args = build_backend_arguments(
            &AppConfiguration::default(),
            store.data_directory(AuthenticationMode::None),
            49152,
            None,
        )
        .expect("none args");
        assert!(none_args.contains(&"mcp-serve".to_string()));
        assert!(none_args.contains(&"--desktop-port".to_string()));
        assert!(none_args.contains(&"49152".to_string()));
        for absent in [
            "--public-no-auth",
            "--allow-host",
            "skybackcraft.store",
            "--oauth",
            "--public-url",
        ] {
            assert!(!none_args.contains(&absent.to_string()), "{absent}");
        }
        assert!(!none_args.contains(&"--trading-mcp".to_string()));
        assert!(!none_args.contains(&"--allow-live-orders".to_string()));

        let oauth_cfg = AppConfiguration {
            data_root_base: None,
            domain: "oauth.example".to_string(),
            port: 8130,
            authentication_mode: AuthenticationMode::Oauth,
            trading_mcp_enabled: false,
            balance_privacy_masked: true,
        };
        let oauth_args = build_backend_arguments(
            &oauth_cfg,
            store.data_directory(AuthenticationMode::Oauth),
            49153,
            None,
        )
        .expect("oauth args");
        assert!(oauth_args.contains(&"--oauth".to_string()));
        assert!(oauth_args.contains(&"https://oauth.example".to_string()));
        assert!(oauth_args.contains(&"--allow-host".to_string()));
        assert!(oauth_args.contains(&"oauth.example".to_string()));
        assert!(!oauth_args.contains(&"--public-no-auth".to_string()));
        assert!(!oauth_args.contains(&"--trading-mcp".to_string()));
        assert!(!oauth_args.contains(&"--live-order-control".to_string()));
        assert!(!oauth_args.contains(&"--allow-live-orders".to_string()));

        let trading_cfg = AppConfiguration {
            trading_mcp_enabled: true,
            ..oauth_cfg
        };
        let trading_args = build_backend_arguments(
            &trading_cfg,
            store.data_directory(AuthenticationMode::Oauth),
            49154,
            None,
        )
        .expect("trading args");
        assert!(trading_args.contains(&"--oauth".to_string()));
        assert!(trading_args.contains(&"--trading-mcp".to_string()));
        assert!(trading_args.contains(&"--live-order-control".to_string()));
        assert!(!trading_args.contains(&"--allow-live-orders".to_string()));
    }

    #[test]
    fn parses_listening_logs_and_distinguishes_desktop_from_main() {
        let desktop_line = r#"{"timestamp":"2026-12-06T00:00:00Z","level":"INFO","fields":{"event":"desktop_mcp_listening","bind":"127.0.0.1","desktop_port":55123}}"#;
        assert_eq!(parse_desktop_listening_port(desktop_line), Some(55123));
        assert!(!is_mcp_listening_line(desktop_line));

        let main_line = r#"{"timestamp":"2026-12-06T00:00:00Z","level":"INFO","fields":{"event":"mcp_listening","bind":"127.0.0.1","port":8130}}"#;
        assert_eq!(parse_desktop_listening_port(main_line), None);
        assert!(is_mcp_listening_line(main_line));

        assert!(!is_mcp_listening_line(
            "INFO desktop_mcp_listening desktop_port=55124"
        ));
        assert_eq!(
            parse_desktop_listening_port("INFO desktop_mcp_listening desktop_port=55124"),
            Some(55124)
        );
        assert!(is_mcp_listening_line("INFO event=mcp_listening port=8130"));
    }

    #[test]
    fn extracts_trycloudflare_host_across_chunks() {
        let mut acc = TunnelUrlAccumulator::new(256);
        assert_eq!(acc.append(b"INF | https://alpha-beta-12"), None);
        assert_eq!(
            acc.append(b"3.trycloudflare.com |\n"),
            Some("alpha-beta-123.trycloudflare.com".to_string())
        );
    }

    #[test]
    fn allocates_and_releases_ephemeral_loopback_port() {
        let port = allocate_loopback_port().expect("ephemeral port");
        assert!(port > 0);
        ensure_port_available(port).expect("port should be immediately reusable");
    }

    #[cfg(unix)]
    #[test]
    fn lifecycle_start_ready_and_graceful_sigterm_stop() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let fake_helper = dir.path().join("fake-backcraft.sh");
        let marker = dir.path().join("sigterm.marker");
        let script = format!(
            "#!/bin/sh\n\
             trap 'echo caught > \"{}\"; exit 0' TERM\n\
             echo '{{\"fields\":{{\"event\":\"desktop_mcp_listening\",\"desktop_port\":54321}}}}' >&2\n\
             echo '{{\"fields\":{{\"event\":\"mcp_listening\",\"port\":8130}}}}' >&2\n\
             while true; do sleep 1; done\n",
            marker.display()
        );
        fs::write(&fake_helper, script).expect("write helper");
        fs::set_permissions(&fake_helper, fs::Permissions::from_mode(0o755)).expect("chmod");

        let public_port = allocate_loopback_port().expect("free port");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        store
            .save(&AppConfiguration {
                data_root_base: None,
                domain: "local.test".to_string(),
                port: public_port,
                authentication_mode: AuthenticationMode::Oauth,
                trading_mcp_enabled: false,
                balance_privacy_masked: true,
            })
            .expect("save config");

        let manager = Arc::new(RuntimeManager::with_overrides(
            store,
            Some(fake_helper),
            None,
            Duration::from_secs(5),
            Duration::from_secs(3),
        ));

        let status = manager.start().expect("start");
        assert_eq!(status.state, "running");
        assert_eq!(status.desktop_port, Some(54321));
        assert!(status.pid.is_some());
        assert!(status.oauth_owner_code_available);
        assert_eq!(status.public_url.as_deref(), Some("https://local.test"));

        let bootstrap = manager.bootstrap();
        assert_eq!(bootstrap.desktop_base_url, "http://127.0.0.1:54321");
        assert_eq!(bootstrap.desktop_token.len(), 64);

        let stopped = manager.stop().expect("stop");
        assert_eq!(stopped.state, "stopped");
        assert!(stopped.pid.is_none());
        assert!(!stopped.oauth_owner_code_available);
        assert!(marker.exists(), "helper should have received SIGTERM");

        let bootstrap_after = manager.bootstrap();
        assert!(bootstrap_after.desktop_token.is_empty());
        assert!(bootstrap_after.desktop_base_url.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn missing_key_launches_without_trading_and_keeps_stored_choice() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let fake_helper = dir.path().join("fake-backcraft-nokey.sh");
        let args_file = dir.path().join("args.txt");
        let script = format!(
            "#!/bin/sh\n\
             echo \"$@\" > \"{}\"\n\
             trap 'exit 0' TERM\n\
             echo '{{\"fields\":{{\"event\":\"desktop_mcp_listening\",\"desktop_port\":54323}}}}' >&2\n\
             echo '{{\"fields\":{{\"event\":\"mcp_listening\",\"port\":8130}}}}' >&2\n\
             while true; do sleep 1; done\n",
            args_file.display()
        );
        fs::write(&fake_helper, script).expect("write helper");
        fs::set_permissions(&fake_helper, fs::Permissions::from_mode(0o755)).expect("chmod");

        let public_port = allocate_loopback_port().expect("free port");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        store
            .save(&AppConfiguration {
                data_root_base: None,
                domain: "local.test".to_string(),
                port: public_port,
                authentication_mode: AuthenticationMode::Oauth,
                trading_mcp_enabled: true,
                balance_privacy_masked: true,
            })
            .expect("save config");

        let manager = Arc::new(RuntimeManager::with_overrides(
            store.clone(),
            Some(fake_helper),
            None,
            Duration::from_secs(5),
            Duration::from_secs(3),
        ));

        // cfg!(test) makes credentials::load() return Ok(None): no stored key.
        let status = manager.start().expect("start without a key");
        assert_eq!(status.state, "running");
        assert_eq!(status.upbit_credential_state, CredentialState::Missing);
        assert!(
            status
                .last_error
                .as_deref()
                .is_some_and(|reason| reason.contains("업비트 키를 찾을 수 없어"))
        );
        let args = fs::read_to_string(&args_file).expect("helper args");
        assert!(args.contains("--oauth"));
        assert!(!args.contains("--trading-mcp"));
        assert!(!args.contains("--live-order-control"));
        assert!(store.load().expect("reload").trading_mcp_enabled);
        assert!(manager.bootstrap().trading_mcp_enabled);

        manager.stop().expect("stop");
        assert!(store.load().expect("reload").trading_mcp_enabled);
    }

    #[cfg(unix)]
    #[test]
    fn local_none_starts_plain_loopback_server_without_tunnel_or_public_url() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let fake_helper = dir.path().join("fake-backcraft-local.sh");
        let args_file = dir.path().join("args.txt");
        let script = format!(
            "#!/bin/sh\n\
             echo \"$@\" > \"{}\"\n\
             trap 'exit 0' TERM\n\
             echo '{{\"fields\":{{\"event\":\"desktop_mcp_listening\",\"desktop_port\":54324}}}}' >&2\n\
             echo '{{\"fields\":{{\"event\":\"mcp_listening\",\"port\":8130}}}}' >&2\n\
             while true; do sleep 1; done\n",
            args_file.display()
        );
        fs::write(&fake_helper, script).expect("write helper");
        fs::set_permissions(&fake_helper, fs::Permissions::from_mode(0o755)).expect("chmod");

        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        // An empty domain used to start a Quick Tunnel even in None mode.
        store
            .save(&AppConfiguration {
                domain: String::new(),
                port: allocate_loopback_port().expect("free port"),
                ..AppConfiguration::default()
            })
            .expect("save config");

        let manager = Arc::new(RuntimeManager::with_overrides(
            store,
            Some(fake_helper),
            None,
            Duration::from_secs(5),
            Duration::from_secs(3),
        ));

        let status = manager.start().expect("start local none");
        assert_eq!(status.state, "running");
        assert!(status.public_url.is_none());
        assert!(!status.tunnel_running);
        assert!(!status.oauth_owner_code_available);
        let args = fs::read_to_string(&args_file).expect("helper args");
        for absent in [
            "--public-no-auth",
            "--allow-host",
            "--oauth",
            "--public-url",
        ] {
            assert!(!args.contains(absent), "{absent} in {args}");
        }
        assert!(args.contains("mcp-serve"));
        assert!(args.contains("--desktop-port"));

        manager.stop().expect("stop");
    }

    #[test]
    fn keychain_error_degrades_but_malformed_key_stays_fatal() {
        let (pair, state) =
            launch_credentials(Err(HostError::Runtime("keychain locked".into())), || {
                CredentialState::Missing
            });
        assert!(pair.expect("unavailable keychain degrades").is_none());
        assert_eq!(state, CredentialState::Unavailable);

        let (pair, state) =
            launch_credentials(Err(HostError::Configuration("malformed".into())), || {
                CredentialState::Stored
            });
        assert!(matches!(pair, Err(HostError::Configuration(_))));
        assert_eq!(state, CredentialState::Stored);
    }

    #[cfg(unix)]
    #[test]
    fn shutdown_reaps_running_child_and_is_idempotent() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempdir().expect("tempdir");
        let fake_helper = dir.path().join("fake-backcraft-shutdown.sh");
        let marker = dir.path().join("shutdown-sigterm.marker");
        let script = format!(
            "#!/bin/sh\n\
             trap 'echo caught > \"{}\"; exit 0' TERM\n\
             echo '{{\"fields\":{{\"event\":\"desktop_mcp_listening\",\"desktop_port\":54322}}}}' >&2\n\
             echo '{{\"fields\":{{\"event\":\"mcp_listening\",\"port\":8130}}}}' >&2\n\
             while true; do sleep 1; done\n",
            marker.display()
        );
        fs::write(&fake_helper, script).expect("write helper");
        fs::set_permissions(&fake_helper, fs::Permissions::from_mode(0o755)).expect("chmod");

        let public_port = allocate_loopback_port().expect("free port");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        store
            .save(&AppConfiguration {
                data_root_base: None,
                domain: "local.test".to_string(),
                port: public_port,
                authentication_mode: AuthenticationMode::None,
                trading_mcp_enabled: false,
                balance_privacy_masked: true,
            })
            .expect("save config");

        let manager = Arc::new(RuntimeManager::with_overrides(
            store,
            Some(fake_helper),
            None,
            Duration::from_secs(5),
            Duration::from_secs(3),
        ));

        let started = manager.start().expect("start");
        assert_eq!(started.state, "running");
        assert!(!started.external_tunnel_detected);
        assert!(!started.tunnel_running);

        manager.shutdown();
        manager.shutdown();

        let status = manager.status();
        assert_eq!(status.state, "stopped");
        assert!(status.pid.is_none());
        assert!(
            marker.exists(),
            "helper should have received SIGTERM on shutdown"
        );
    }

    #[cfg(unix)]
    #[test]
    fn status_projects_the_data_root_passed_to_the_backend_for_the_current_mode() {
        let dir = tempdir().expect("tempdir");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        let oauth_root = store
            .data_directory(AuthenticationMode::Oauth)
            .to_string_lossy()
            .into_owned();
        let none_root = store
            .data_directory(AuthenticationMode::None)
            .to_string_lossy()
            .into_owned();
        assert_ne!(oauth_root, none_root);

        store
            .save(&AppConfiguration {
                authentication_mode: AuthenticationMode::Oauth,
                ..AppConfiguration::default()
            })
            .expect("save oauth config");
        let manager = RuntimeManager::new(store);
        let status = manager.status();
        assert_eq!(status.data_root.as_deref(), Some(oauth_root.as_str()));
        assert_eq!(
            manager.bootstrap().runtime.data_root.as_deref(),
            Some(oauth_root.as_str())
        );
        assert_eq!(
            serde_json::to_value(&status).expect("serialize")["dataRoot"],
            Value::String(oauth_root.clone())
        );

        manager
            .state
            .write()
            .expect("state")
            .config
            .authentication_mode = AuthenticationMode::None;
        assert_eq!(
            manager.status().data_root.as_deref(),
            Some(none_root.as_str())
        );
    }

    #[test]
    fn runtime_status_dto_serializes_camel_case_and_defaults_new_fields() {
        let legacy_json = r#"{
            "state": "running",
            "publicUrl": "https://skybackcraft.store",
            "desktopPort": 54321,
            "pid": 1234,
            "tunnelRunning": false,
            "oauthOwnerCodeAvailable": true,
            "lastError": null
        }"#;
        let parsed: RuntimeStatusDto =
            serde_json::from_str(legacy_json).expect("legacy status json");
        assert!(!parsed.external_tunnel_detected);
        assert!(!parsed.upbit_credentials_configured);
        assert_eq!(parsed.data_root, None);

        let serialized = serde_json::to_value(&parsed).expect("serialize status");
        assert_eq!(
            serialized.get("externalTunnelDetected"),
            Some(&Value::Bool(false))
        );
        assert_eq!(
            serialized.get("upbitCredentialsConfigured"),
            Some(&Value::Bool(false))
        );
    }
}
