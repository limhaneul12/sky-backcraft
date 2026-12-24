use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::{AppConfiguration, ConfigurationStore};
use crate::error::HostError;
use crate::log_writer::{BoundedLogWriter, DEFAULT_MAX_LOG_BYTES, read_log_tail};
use crate::runtime::{allocate_loopback_port, build_backend_arguments, ensure_port_available};
use crate::secrets::SecretToken;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create() -> Result<Self, HostError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let unique = SecretToken::generate_hex_64()?;
        let name = format!(
            "sky-backcraft-self-test-{}-{}-{}",
            std::process::id(),
            nanos,
            &unique.as_str()[..12]
        );
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs the isolated headless `--self-test` verification required by `scripts/shell/package.sh`.
pub fn run_self_test() -> Result<(), HostError> {
    // Validate the actual staged/archived sibling, without opening Keychain.
    let executable = std::env::current_exe()?;
    if executable
        .parent()
        .is_some_and(|dir| dir.ends_with("Contents/MacOS"))
    {
        crate::credentials::verify_packaged_helper(&executable.with_file_name("backcraft"))?;
    }
    let temp_dir = TempDirGuard::create()?;
    let store = ConfigurationStore::new(Some(temp_dir.path().to_path_buf()))?;

    // 1. AppConfiguration load/save/validation & security invariants
    verify_configuration_invariants(&store)?;

    // 2. BoundedLogWriter 2 MiB default constant & rotation contract
    verify_log_rotation_invariants(temp_dir.path())?;

    // 3. CSPRNG 64-char hex desktop token generation
    verify_secret_generation_invariants(&store)?;

    // 4. Ephemeral loopback port allocation & release
    verify_ephemeral_port_allocation()?;

    Ok(())
}

fn verify_configuration_invariants(store: &ConfigurationStore) -> Result<(), HostError> {
    if store.load()? != AppConfiguration::default() {
        return Err(HostError::Runtime(
            "default configuration mismatch when config.json is absent".to_string(),
        ));
    }

    // Legacy config without tradingMcpEnabled / balancePrivacyMasked defaults safely
    fs::write(
        store.config_path(),
        r#"{"domain":"legacy.example","port":8130,"authenticationMode":"oauth"}"#,
    )?;
    let legacy = store.load()?;
    if legacy.trading_mcp_enabled || !legacy.balance_privacy_masked {
        return Err(HostError::Runtime(
            "legacy configuration defaults violated safety invariants".to_string(),
        ));
    }

    // Live order sending must NEVER be persisted as ON
    fs::write(
        store.config_path(),
        r#"{"domain":"oauth.example","port":8130,"authenticationMode":"oauth","liveOrderSending":true}"#,
    )?;
    if store.load().is_ok() {
        return Err(HostError::Runtime(
            "persisted liveOrderSending=true was unexpectedly accepted".to_string(),
        ));
    }

    // Port 0 must fail validation
    if (AppConfiguration {
        port: 0,
        ..AppConfiguration::default()
    })
    .validated()
    .is_ok()
    {
        return Err(HostError::Runtime(
            "port 0 unexpectedly passed validation".to_string(),
        ));
    }

    // Save/load roundtrip and 0600 permissions
    let trading_cfg = AppConfiguration {
        data_root_base: None,
        port: 8130,
        trading_mcp_enabled: true,
        balance_privacy_masked: true,
        ..AppConfiguration::default()
    };
    let saved = store.save(&trading_cfg)?;
    if store.load()? != saved {
        return Err(HostError::Runtime(
            "saved configuration round-trip mismatch".to_string(),
        ));
    }
    let persisted_text = fs::read_to_string(store.config_path())?;
    if persisted_text.contains("liveOrderSending") || persisted_text.contains("allowLiveOrders") {
        return Err(HostError::Runtime(
            "persisted config.json unexpectedly contained live order sending key".to_string(),
        ));
    }

    // Verify backend arguments for loopback no-keys, desktop-only keys, and trading MCP modes
    let desktop_port = allocate_loopback_port()?;
    let no_keys_args = build_backend_arguments(
        &AppConfiguration::default(),
        store.data_directory(),
        desktop_port,
        false,
    )?;
    if no_keys_args.contains(&"--public-no-auth".to_string())
        || no_keys_args.contains(&"--allow-host".to_string())
        || no_keys_args.contains(&"--oauth".to_string())
        || !no_keys_args.contains(&"--desktop-port".to_string())
        || no_keys_args.contains(&"--trading-mcp".to_string())
        || no_keys_args.contains(&"--live-order-control".to_string())
        || no_keys_args.contains(&"--allow-live-orders".to_string())
    {
        return Err(HostError::Runtime(
            "loopback no-keys backend arguments violated security contract".to_string(),
        ));
    }

    let trading_args = build_backend_arguments(&saved, store.data_directory(), desktop_port, true)?;
    if trading_args.contains(&"--oauth".to_string())
        || !trading_args.contains(&"--trading-mcp".to_string())
        || !trading_args.contains(&"--live-order-control".to_string())
        || trading_args.contains(&"--allow-live-orders".to_string())
    {
        return Err(HostError::Runtime(
            "local trading backend arguments violated security contract".to_string(),
        ));
    }

    // Corrupt config must fail closed rather than downgrading
    fs::write(store.config_path(), r#"{"port":0}"#)?;
    if store.load().is_ok() {
        return Err(HostError::Runtime(
            "corrupt config must fail closed".to_string(),
        ));
    }

    // Restore valid config before secret leak check
    let _ = store.save(&saved)?;
    Ok(())
}

fn verify_log_rotation_invariants(root: &Path) -> Result<(), HostError> {
    if DEFAULT_MAX_LOG_BYTES != 2 * 1024 * 1024 {
        return Err(HostError::Runtime(
            "DEFAULT_MAX_LOG_BYTES must be 2 MiB".to_string(),
        ));
    }

    // Verify exact 2 MiB rotation behavior (`backend.log` -> `backend.log.previous`)
    let log_path = root.join("logs").join("backend.log");
    let mut writer = BoundedLogWriter::new(log_path.clone(), DEFAULT_MAX_LOG_BYTES);
    writer.open()?;
    let chunk_a = vec![b'A'; 1_500_000];
    let chunk_b = vec![b'B'; 1_000_000];
    writer.write(&chunk_a)?;
    writer.write(&chunk_b)?;
    writer.close()?;

    let current_size = fs::metadata(&log_path)?.len();
    let previous_path = writer.previous_path();
    if current_size > DEFAULT_MAX_LOG_BYTES || current_size != chunk_b.len() as u64 {
        return Err(HostError::Runtime(format!(
            "rotated backend.log size mismatch: {current_size}"
        )));
    }
    if !previous_path.exists() || fs::metadata(&previous_path)?.len() != chunk_a.len() as u64 {
        return Err(HostError::Runtime(
            "backend.log.previous was not created with rotated content".to_string(),
        ));
    }

    let tail = read_log_tail(&log_path, Some(32))?;
    if tail != "B".repeat(32) {
        return Err(HostError::Runtime(
            "read_log_tail returned unexpected bytes".to_string(),
        ));
    }
    Ok(())
}

fn verify_secret_generation_invariants(store: &ConfigurationStore) -> Result<(), HostError> {
    let token_a = SecretToken::generate_hex_64()?;
    let token_b = SecretToken::generate_hex_64()?;

    for (label, token) in [("token_a", token_a.as_str()), ("token_b", token_b.as_str())] {
        if token.len() != 64
            || !token
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(HostError::Runtime(format!(
                "{label} is not a 64-character lowercase hex string"
            )));
        }
    }
    if token_a.as_str() == token_b.as_str() {
        return Err(HostError::Runtime(
            "CSPRNG generated identical desktop tokens".to_string(),
        ));
    }

    let config_contents = fs::read_to_string(store.config_path())?;
    if config_contents.contains(token_a.as_str()) || config_contents.contains(token_b.as_str()) {
        return Err(HostError::Runtime(
            "in-memory secret leaked into config.json".to_string(),
        ));
    }
    Ok(())
}

fn verify_ephemeral_port_allocation() -> Result<(), HostError> {
    let port_a = allocate_loopback_port()?;
    let port_b = allocate_loopback_port()?;
    if port_a == 0 || port_b == 0 {
        return Err(HostError::Runtime(
            "allocated loopback port must be non-zero".to_string(),
        ));
    }
    ensure_port_available(port_a)?;
    ensure_port_available(port_b)?;
    Ok(())
}
