use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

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
const MAX_CREDENTIAL_FILE_BYTES: u64 = 65_536;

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
    pub pid: Option<u32>,
    pub tunnel_running: bool,
    #[serde(default)]
    pub external_tunnel_detected: bool,
    #[serde(default)]
    pub upbit_credentials_configured: bool,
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
                    .data_directory(self.config.authentication_mode)
                    .to_string_lossy()
                    .into_owned(),
            ),
            pid: self.pid,
            tunnel_running: self.tunnel_running || external_tunnel,
            external_tunnel_detected: external_tunnel,
            upbit_credentials_configured: has_valid_upbit_credential_file(self.store.support_dir()),
            oauth_owner_code_available: self.owner_code.is_some()
                && matches!(self.phase, RuntimePhase::Running | RuntimePhase::Starting),
            last_error: self.last_error.clone(),
        }
    }

    fn bootstrap_dto(&self) -> DesktopBootstrapDto {
        let (desktop_base_url, desktop_token) =
            match (self.desktop_port, self.desktop_token.as_ref()) {
                (Some(port), Some(token))
                    if matches!(self.phase, RuntimePhase::Running | RuntimePhase::Starting) =>
                {
                    (
                        format!("http://127.0.0.1:{port}"),
                        token.as_str().to_string(),
                    )
                }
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
    lifecycle_lock: Mutex<()>,
    state: Arc<RwLock<RuntimeState>>,
    backend_child: Arc<Mutex<Option<Child>>>,
    tunnel_child: Arc<Mutex<Option<Child>>>,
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
        let log_writer =
            BoundedLogWriter::new(store.log_path().to_path_buf(), DEFAULT_MAX_LOG_BYTES);

        Self {
            store,
            lifecycle_lock: Mutex::new(()),
            state: Arc::new(RwLock::new(RuntimeState {
                generation: 0,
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
        next_config: AppConfiguration,
    ) -> Result<DesktopBootstrapDto, HostError> {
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
            let _ = self.restart()?;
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

        let effective_host = if config.domain.is_empty() {
            match self.start_quick_tunnel_locked(&config, generation) {
                Ok(host) => host,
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
            config.domain.clone()
        };

        let data_root = match self.store.ensure_data_directory(config.authentication_mode) {
            Ok(path) => path,
            Err(err) => {
                self.stop_locked(Some(err.to_string()));
                return Err(err);
            }
        };

        let args =
            match build_backend_arguments(&config, &data_root, desktop_port, Some(&effective_host))
            {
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
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("SERVICE_DESKTOP_ACCESS_TOKEN", desktop_token.as_str());

        if let Some(code) = owner_code.as_ref() {
            command.env("BACKCRAFT_OAUTH_OWNER_CODE", code.as_str());
        } else {
            command.env_remove("BACKCRAFT_OAUTH_OWNER_CODE");
        }

        if std::env::var_os("SERVICE_UPBIT_CREDENTIAL_FILE").is_none()
            && let Some(cred_path) = discover_credential_file(self.store.support_dir())
        {
            command.env("SERVICE_UPBIT_CREDENTIAL_FILE", cred_path);
        }

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(err) => {
                let host_err = HostError::Runtime(format!(
                    "backcraft 프로세스를 시작하지 못했습니다 ({}): {err}",
                    helper_bin.display()
                ));
                self.stop_locked(Some(host_err.to_string()));
                return Err(host_err);
            }
        };

        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        if let Ok(mut slot) = self.backend_child.lock() {
            *slot = Some(child);
        }

        {
            if let Ok(mut guard) = self.state.write() {
                guard.pid = Some(pid);
                guard.desktop_port = Some(desktop_port);
                guard.desktop_token = Some(desktop_token);
                guard.owner_code = owner_code;
                guard.public_url = Some(format!("https://{effective_host}"));
            }
        }
        self.append_log_line(&format!(
            "backcraft 시작: pid={pid}, public=127.0.0.1:{}, desktop=127.0.0.1:{desktop_port}, host={effective_host}",
            config.port
        ));
        self.notify_status();

        let (ready_tx, ready_rx) = mpsc::channel::<bool>();

        if let Some(out) = stdout {
            self.spawn_backend_stream_reader(out, generation, ready_tx.clone());
        }
        if let Some(err_stream) = stderr {
            self.spawn_backend_stream_reader(err_stream, generation, ready_tx);
        }

        self.spawn_child_monitor(ChildRole::Backend, generation);
        self.spawn_readiness_watchdog(generation);

        let _ = ready_rx.recv_timeout(START_BRIEF_WAIT);
        Ok(self.status())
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
            *slot = Some(child);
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
            *slot = Some(child);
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

/// Builds the exact `backcraft mcp-serve` CLI argument list.
///
/// Invariants:
/// - Always binds loopback `127.0.0.1` on both `--port` and `--desktop-port`.
/// - NEVER emits `--allow-live-orders`.
/// - Emits `--trading-mcp --live-order-control` ONLY when `authentication_mode == Oauth`
///   and `trading_mcp_enabled == true`.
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
    if let Some(h) = host {
        args.push("--allow-host".to_string());
        args.push(h.to_string());
    }
    match config.authentication_mode {
        AuthenticationMode::None => {
            args.push("--public-no-auth".to_string());
        }
        AuthenticationMode::Oauth => {
            let Some(h) = host else {
                return Err(HostError::Configuration(
                    "OAuth 모드에는 도메인 또는 Quick Tunnel 호스트가 필요합니다.".to_string(),
                ));
            };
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

fn discover_credential_file(support_dir: &Path) -> Option<PathBuf> {
    let mut candidates = vec![support_dir.join(".env")];
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(".env"));
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(
            home.join("Documents")
                .join("sky-financial-system")
                .join("sky-backcraft")
                .join(".env"),
        );
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn resolve_upbit_credential_candidate(support_dir: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    {
        Some(support_dir.join(".env"))
    }
    #[cfg(not(test))]
    {
        std::env::var_os("SERVICE_UPBIT_CREDENTIAL_FILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| discover_credential_file(support_dir))
    }
}

/// Inspects the resolved Upbit `.env` credential file without storing, returning,
/// or logging any secret values. Enforces non-symlink regular file, Unix `0600`
/// (or stricter) permissions, bounded size (`1..=65536`), and non-empty values for
/// both `SERVICE_UPBIT_PRIVATE_ACCESS_KEY` and `SERVICE_UPBIT_PRIVATE_SECRET_KEY`.
pub fn has_valid_upbit_credential_file(support_dir: &Path) -> bool {
    const KEY_ACCESS: &str = "SERVICE_UPBIT_PRIVATE_ACCESS_KEY";
    const KEY_SECRET: &str = "SERVICE_UPBIT_PRIVATE_SECRET_KEY";

    let Some(path) = resolve_upbit_credential_candidate(support_dir) else {
        return false;
    };

    let Ok(symlink_meta) = std::fs::symlink_metadata(&path) else {
        return false;
    };
    if symlink_meta.file_type().is_symlink() || !symlink_meta.is_file() {
        return false;
    }

    let mut open_options = std::fs::OpenOptions::new();
    open_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_options.custom_flags(libc::O_NOFOLLOW);
    }

    let Ok(file) = open_options.open(&path) else {
        return false;
    };
    let Ok(metadata) = file.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (metadata.mode() & 0o077) != 0 {
            return false;
        }
    }
    if !(1..=MAX_CREDENTIAL_FILE_BYTES).contains(&metadata.len()) {
        return false;
    }

    let initial_cap = usize::try_from(metadata.len())
        .unwrap_or(0)
        .min(MAX_CREDENTIAL_FILE_BYTES as usize);
    let mut bytes = Zeroizing::new(Vec::with_capacity(initial_cap));
    if file
        .take(MAX_CREDENTIAL_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return false;
    }
    if bytes.is_empty() || bytes.len() as u64 > MAX_CREDENTIAL_FILE_BYTES {
        return false;
    }

    let Ok(content) = std::str::from_utf8(&bytes) else {
        return false;
    };

    let mut has_access = false;
    let mut has_secret = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let value = raw_value.trim().trim_matches('"').trim_matches('\'').trim();
        if key == KEY_ACCESS {
            has_access = !value.is_empty();
        } else if key == KEY_SECRET {
            has_secret = !value.is_empty();
        }
    }

    has_access && has_secret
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
        assert!(none_args.contains(&"--public-no-auth".to_string()));
        assert!(none_args.contains(&"--allow-host".to_string()));
        assert!(none_args.contains(&"skybackcraft.store".to_string()));
        assert!(!none_args.contains(&"--trading-mcp".to_string()));
        assert!(!none_args.contains(&"--allow-live-orders".to_string()));

        let oauth_cfg = AppConfiguration {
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
    fn validates_upbit_credential_file_permissions_shape_and_status_projection() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempdir().expect("tempdir");
        let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
        let manager = RuntimeManager::new(store);
        let env_path = dir.path().join(".env");

        // 1. Missing .env -> false
        assert!(!has_valid_upbit_credential_file(dir.path()));
        assert!(!manager.status().upbit_credentials_configured);

        // 2. Permissive 0644 .env with both keys -> false
        let valid_payload = "# Upbit private API credentials\n\
            SERVICE_UPBIT_PRIVATE_ACCESS_KEY=\"test-access-key\"\n\
            SERVICE_UPBIT_PRIVATE_SECRET_KEY='test-secret-key'\n";
        fs::write(&env_path, valid_payload).expect("write 0644 env");
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
        assert!(!has_valid_upbit_credential_file(dir.path()));
        assert!(!manager.status().upbit_credentials_configured);

        // 3. 0600 .env missing one key -> false
        fs::write(
            &env_path,
            "SERVICE_UPBIT_PRIVATE_ACCESS_KEY=only-access\nSERVICE_UPBIT_PRIVATE_SECRET_KEY=\"\"\n",
        )
        .expect("write missing-key env");
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
        assert!(!has_valid_upbit_credential_file(dir.path()));
        assert!(!manager.status().upbit_credentials_configured);

        // 4. 0600 empty .env -> false
        fs::write(&env_path, "").expect("write empty env");
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
        assert!(!has_valid_upbit_credential_file(dir.path()));

        // 5. 0600 oversized .env (> 65536 bytes) -> false
        let oversized = format!("{valid_payload}# {}\n", "x".repeat(66_000));
        fs::write(&env_path, oversized).expect("write oversized env");
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
        assert!(!has_valid_upbit_credential_file(dir.path()));

        // 6. Symlink .env pointing to a valid 0600 target -> false
        let real_target = dir.path().join("real.env");
        fs::write(&real_target, valid_payload).expect("write target env");
        fs::set_permissions(&real_target, fs::Permissions::from_mode(0o600)).expect("chmod target");
        fs::remove_file(&env_path).expect("remove env before symlink");
        symlink(&real_target, &env_path).expect("create symlink");
        assert!(!has_valid_upbit_credential_file(dir.path()));
        assert!(!manager.status().upbit_credentials_configured);

        // 7. Regular 0600 .env with both keys -> true (reflected in manager.status())
        fs::remove_file(&env_path).expect("remove symlink");
        fs::write(&env_path, valid_payload).expect("write valid 0600 env");
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
        assert!(has_valid_upbit_credential_file(dir.path()));
        let status = manager.status();
        assert!(status.upbit_credentials_configured);
        assert!(!status.external_tunnel_detected);
        assert!(manager.bootstrap().runtime.upbit_credentials_configured);

        // 8. Stricter 0400 .env with both keys -> true
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o400)).expect("chmod 0400");
        assert!(has_valid_upbit_credential_file(dir.path()));
        // Restore writable mode for clean teardown
        fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).expect("restore chmod");
    }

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
