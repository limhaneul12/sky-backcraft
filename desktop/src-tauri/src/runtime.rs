use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::credentials::{self, CredentialState, ManagedChild};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{AppConfiguration, ConfigurationStore};
use crate::error::HostError;
use crate::log_writer::{BoundedLogWriter, DEFAULT_MAX_LOG_BYTES, read_log_tail};
use crate::secrets::SecretToken;

mod resolve;

pub use resolve::{allocate_loopback_port, ensure_port_available};
use resolve::{allocate_loopback_port_excluding, resolve_backcraft_binary, verify_executable};

const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(10);
const KILL_REAP_TIMEOUT: Duration = Duration::from_secs(2);
const BACKEND_READINESS_TIMEOUT: Duration = Duration::from_secs(60);
const START_BRIEF_WAIT: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const MONITOR_POLL_INTERVAL: Duration = Duration::from_millis(100);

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
    pub desktop_port: Option<u16>,
    /// Absolute data root the host passes to the backend as `--data-root`.
    /// Derived from the store layout, never persisted.
    #[serde(default)]
    pub data_root: Option<String>,
    #[serde(default)]
    pub data_root_base: Option<PathBuf>,
    pub pid: Option<u32>,
    #[serde(default)]
    pub upbit_credentials_configured: bool,
    #[serde(default)]
    pub upbit_credential_state: CredentialState,
    #[serde(default)]
    pub sleep_prevented: bool,
    pub last_error: Option<String>,
}

impl RuntimeStatusDto {
    pub fn menu_title(&self) -> String {
        match self.state.as_str() {
            "stopped" => "MCP: 중지됨".to_string(),
            "starting" => "MCP: 시작 중…".to_string(),
            "stopping" => "MCP: 중지 중…".to_string(),
            "running" => "MCP: 실행 중 (127.0.0.1)".to_string(),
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
    pub trading_mcp_enabled: bool,
    pub balance_privacy_masked: bool,
    pub max_model_events: u64,
    pub max_run_events: u64,
    pub runtime: RuntimeStatusDto,
}

type StatusListener = Arc<dyn Fn(RuntimeStatusDto) + Send + Sync>;

struct RuntimeState {
    generation: u64,
    credential_state: CredentialState,
    phase: RuntimePhase,
    config: AppConfiguration,
    store: ConfigurationStore,
    desktop_port: Option<u16>,
    pid: Option<u32>,
    desktop_token: Option<SecretToken>,
    sleep_prevented: bool,
    last_error: Option<String>,
    status_listener: Option<StatusListener>,
}

impl RuntimeState {
    fn status_dto(&self) -> RuntimeStatusDto {
        RuntimeStatusDto {
            state: self.phase.as_str().to_string(),
            desktop_port: self.desktop_port,
            data_root: Some(
                self.store
                    .resolved_root(&self.config)
                    .to_string_lossy()
                    .into_owned(),
            ),
            data_root_base: self.config.data_root_base.clone(),
            pid: self.pid,
            upbit_credentials_configured: self.credential_state == CredentialState::Stored,
            upbit_credential_state: self.credential_state,
            sleep_prevented: self.sleep_prevented,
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
            trading_mcp_enabled: self.config.trading_mcp_enabled,
            balance_privacy_masked: self.config.balance_privacy_masked,
            max_model_events: self.config.max_model_events,
            max_run_events: self.config.max_run_events,
            runtime: self.status_dto(),
        }
    }
}

/// Zero-`unsafe` macOS idle/system sleep assertion tied to this host process via
/// `/usr/bin/caffeinate -i -s -w <pid>`. Automatically releases when dropped or
/// when the host exits.
#[derive(Default)]
struct DesktopSleepGuard {
    #[cfg(target_os = "macos")]
    child: Option<std::process::Child>,
}

impl DesktopSleepGuard {
    fn set_active(&mut self, active: bool) -> bool {
        #[cfg(target_os = "macos")]
        {
            if active {
                if let Some(child) = self.child.as_mut()
                    && matches!(child.try_wait(), Ok(Some(_)) | Err(_))
                {
                    self.child = None;
                }
                if self.child.is_none() {
                    let pid = std::process::id().to_string();
                    if let Ok(child) = Command::new("/usr/bin/caffeinate")
                        .args(["-i", "-s", "-w", &pid])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                    {
                        self.child = Some(child);
                    }
                }
                self.child.is_some()
            } else {
                self.stop();
                false
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = active;
            false
        }
    }

    #[cfg(target_os = "macos")]
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for DesktopSleepGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        self.stop();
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
    sleep_guard: Arc<Mutex<DesktopSleepGuard>>,
    log_writer: Arc<Mutex<BoundedLogWriter>>,
    helper_override: Option<PathBuf>,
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
                desktop_port: None,
                pid: None,
                desktop_token: None,
                sleep_prevented: false,
                last_error: initial_error,
                status_listener: None,
            })),
            backend_child: Arc::new(Mutex::new(None)),
            sleep_guard: Arc::new(Mutex::new(DesktopSleepGuard::default())),
            log_writer: Arc::new(Mutex::new(log_writer)),
            helper_override: None,
            readiness_timeout: BACKEND_READINESS_TIMEOUT,
            stop_timeout: GRACEFUL_STOP_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_overrides(
        store: ConfigurationStore,
        helper_override: Option<PathBuf>,
        readiness_timeout: Duration,
        stop_timeout: Duration,
    ) -> Self {
        let mut mgr = Self::new(store);
        mgr.helper_override = helper_override;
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
            guard.desktop_port = Some(desktop_port);
            guard.pid = None;
            guard.desktop_token = None;
            guard.last_error = None;
            guard.generation
        };
        self.notify_status();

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
        let has_upbit_keys = pair.is_some();
        let args = match build_backend_arguments(&config, &data_root, desktop_port, has_upbit_keys)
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

        let mut command = Command::new(&helper_bin);
        if let Err(err) = credentials::prepare(&mut command, pair.as_ref()) {
            self.stop_locked(Some(err.to_string()));
            return Err(err);
        }
        command.args(&args);
        let (child, stdout, stderr) = match credentials::launch(&command, &desktop_token, pair) {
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
            }
        }
        self.append_log_line(&format!(
            "backcraft 시작: pid={pid}, loopback=127.0.0.1:{}, desktop=127.0.0.1:{desktop_port}, trading_mcp={}",
            config.port,
            config.trading_mcp_enabled && has_upbit_keys,
        ));
        self.notify_status();

        let (ready_tx, ready_rx) = mpsc::channel::<bool>();

        self.spawn_backend_stream_reader(stdout, generation, has_upbit_keys, ready_tx.clone());
        self.spawn_backend_stream_reader(stderr, generation, has_upbit_keys, ready_tx);

        self.spawn_backend_monitor(generation);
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
        let (pair, state) = launch_credentials(credentials::load(), credentials::state);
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

    fn stop_locked(&self, failure_reason: Option<String>) {
        let has_child = self.backend_child.lock().ok().is_some_and(|s| s.is_some());

        {
            if let Ok(mut guard) = self.state.write() {
                guard.generation = guard.generation.wrapping_add(1);
                if has_child {
                    guard.phase = RuntimePhase::Stopping;
                }
            }
        }
        if has_child {
            self.notify_status();
            self.terminate_backend_child();
        }
        self.release_sleep_guard();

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
                guard.desktop_token = None;
                guard.sleep_prevented = false;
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

    fn terminate_backend_child(&self) {
        if let Ok(mut guard) = self.backend_child.lock()
            && let Some(child) = guard.as_mut()
        {
            let _ = child.terminate();
        }

        let deadline = Instant::now() + self.stop_timeout;
        while Instant::now() < deadline {
            if self.reap_exited_backend() == 0 {
                return;
            }
            thread::sleep(POLL_INTERVAL);
        }

        if self.reap_exited_backend() > 0 {
            self.append_log_line("SIGTERM 대기 시간(10초)을 초과하여 SIGKILL을 전송합니다.");
            if let Ok(mut guard) = self.backend_child.lock()
                && let Some(child) = guard.as_mut()
            {
                let _ = child.kill();
            }
            let kill_deadline = Instant::now() + KILL_REAP_TIMEOUT;
            while Instant::now() < kill_deadline {
                if self.reap_exited_backend() == 0 {
                    return;
                }
                thread::sleep(POLL_INTERVAL);
            }
        }
    }

    fn reap_exited_backend(&self) -> usize {
        if let Ok(mut guard) = self.backend_child.lock() {
            let exited = match guard.as_mut() {
                Some(child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
                None => false,
            };
            if exited {
                *guard = None;
                return 0;
            }
            return usize::from(guard.is_some());
        }
        0
    }

    fn spawn_backend_stream_reader<R: Read + Send + 'static>(
        self: &Arc<Self>,
        stream: R,
        generation: u64,
        has_upbit_keys: bool,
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
                        let still_starting = manager.state.read().is_ok_and(|guard| {
                            guard.generation == generation
                                && (guard.phase == RuntimePhase::Starting
                                    || guard.desktop_port.is_none())
                        });
                        if still_starting {
                            let text = String::from_utf8_lossy(&line);
                            if let Some(port) = parse_desktop_listening_port(&text)
                                && let Ok(mut guard) = manager.state.write()
                                && guard.generation == generation
                            {
                                guard.desktop_port = Some(port);
                            }
                            if is_mcp_listening_line(&text) {
                                let sleep_prevented = if has_upbit_keys {
                                    manager.engage_sleep_guard()
                                } else {
                                    false
                                };
                                let transitioned = {
                                    if let Ok(mut guard) = manager.state.write()
                                        && guard.generation == generation
                                        && guard.phase == RuntimePhase::Starting
                                    {
                                        guard.phase = RuntimePhase::Running;
                                        guard.sleep_prevented = sleep_prevented;
                                        true
                                    } else {
                                        false
                                    }
                                };
                                if transitioned {
                                    manager.notify_status();
                                    let _ = ready_tx.send(true);
                                } else if sleep_prevented {
                                    manager.release_sleep_guard();
                                }
                            }
                        }
                        if line.capacity() > 16 * 1024 {
                            line.clear();
                            line.shrink_to(16 * 1024);
                        }
                    }
                }
            }
        });
    }

    fn engage_sleep_guard(&self) -> bool {
        self.sleep_guard
            .lock()
            .map(|mut guard| guard.set_active(true))
            .unwrap_or(false)
    }

    fn release_sleep_guard(&self) {
        if let Ok(mut guard) = self.sleep_guard.lock() {
            let _ = guard.set_active(false);
        }
    }

    fn spawn_backend_monitor(self: &Arc<Self>, generation: u64) {
        let manager = Arc::clone(self);
        thread::spawn(move || {
            let slot = Arc::clone(&manager.backend_child);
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
                    manager.handle_unexpected_exit(generation, status_result);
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
            let message = format!("backcraft가 예기치 않게 종료되었습니다 ({detail}).");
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
}

impl Drop for RuntimeManager {
    fn drop(&mut self) {
        self.terminate_backend_child();
        self.release_sleep_guard();
    }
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
/// - NEVER emits `--allow-live-orders`, `--oauth`, `--public-url`, `--allow-host`, or `--allow-network-bind`.
/// - Emits `--live-order-control` whenever Upbit keys are stored in Keychain (send gate still starts OFF).
/// - Emits `--trading-mcp` ONLY when `trading_mcp_enabled == true` AND Upbit keys are stored.
pub fn build_backend_arguments(
    configuration: &AppConfiguration,
    data_directory: &Path,
    desktop_port: u16,
    has_upbit_keys: bool,
) -> Result<Vec<String>, HostError> {
    let config = configuration.validated()?;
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
        "--max-model-events".to_string(),
        config.max_model_events.to_string(),
        "--max-run-events".to_string(),
        config.max_run_events.to_string(),
    ];
    if has_upbit_keys {
        args.push("--live-order-control".to_string());
        if config.trading_mcp_enabled {
            args.push("--trading-mcp".to_string());
        }
    }
    Ok(args)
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

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests;
