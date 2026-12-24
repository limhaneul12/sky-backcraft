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
    assert_eq!(chosen.data_root.as_deref(), base.join("research").to_str());
    assert!(!base.join("research").exists());
    let trading = AppConfiguration {
        trading_mcp_enabled: true,
        ..Default::default()
    };
    let current = manager
        .update_config(trading)
        .expect("save network settings");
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
    assert!(store.load().expect("trading").trading_mcp_enabled);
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
fn builds_backend_arguments_for_loopback_modes_without_allow_live_orders() {
    let dir = tempdir().expect("tempdir");
    let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");

    let no_keys_args = build_backend_arguments(
        &AppConfiguration {
            trading_mcp_enabled: true,
            ..AppConfiguration::default()
        },
        store.data_directory(),
        49152,
        false,
    )
    .expect("no-keys args");
    assert!(no_keys_args.contains(&"mcp-serve".to_string()));
    assert!(no_keys_args.contains(&"--desktop-port".to_string()));
    assert!(no_keys_args.contains(&"49152".to_string()));
    for absent in [
        "--public-no-auth",
        "--allow-host",
        "skybackcraft.store",
        "--oauth",
        "--public-url",
        "--trading-mcp",
        "--live-order-control",
        "--allow-live-orders",
    ] {
        assert!(!no_keys_args.contains(&absent.to_string()), "{absent}");
    }

    let desktop_only_keys = build_backend_arguments(
        &AppConfiguration {
            trading_mcp_enabled: false,
            ..AppConfiguration::default()
        },
        store.data_directory(),
        49153,
        true,
    )
    .expect("desktop-only keys args");
    assert!(desktop_only_keys.contains(&"--live-order-control".to_string()));
    assert!(!desktop_only_keys.contains(&"--trading-mcp".to_string()));
    assert!(!desktop_only_keys.contains(&"--oauth".to_string()));
    assert!(!desktop_only_keys.contains(&"--allow-live-orders".to_string()));

    let trading_args = build_backend_arguments(
        &AppConfiguration {
            trading_mcp_enabled: true,
            ..AppConfiguration::default()
        },
        store.data_directory(),
        49154,
        true,
    )
    .expect("trading args");
    assert!(trading_args.contains(&"--trading-mcp".to_string()));
    assert!(trading_args.contains(&"--live-order-control".to_string()));
    assert!(!trading_args.contains(&"--oauth".to_string()));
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
            port: public_port,
            trading_mcp_enabled: false,
            balance_privacy_masked: true,
        })
        .expect("save config");

    let manager = Arc::new(RuntimeManager::with_overrides(
        store,
        Some(fake_helper),
        Duration::from_secs(5),
        Duration::from_secs(3),
    ));

    let status = manager.start().expect("start");
    assert_eq!(status.state, "running");
    assert_eq!(status.desktop_port, Some(54321));
    assert!(status.pid.is_some());

    let bootstrap = manager.bootstrap();
    assert_eq!(bootstrap.desktop_base_url, "http://127.0.0.1:54321");
    assert_eq!(bootstrap.desktop_token.len(), 64);

    let stopped = manager.stop().expect("stop");
    assert_eq!(stopped.state, "stopped");
    assert!(stopped.pid.is_none());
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
            port: public_port,
            trading_mcp_enabled: true,
            balance_privacy_masked: true,
        })
        .expect("save config");

    let manager = Arc::new(RuntimeManager::with_overrides(
        store.clone(),
        Some(fake_helper),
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
    assert!(!args.contains("--oauth"));
    assert!(!args.contains("--trading-mcp"));
    assert!(!args.contains("--live-order-control"));
    assert!(store.load().expect("reload").trading_mcp_enabled);
    assert!(manager.bootstrap().trading_mcp_enabled);

    manager.stop().expect("stop");
    assert!(store.load().expect("reload").trading_mcp_enabled);
}

#[cfg(unix)]
#[test]
fn loopback_launch_never_emits_legacy_oauth_or_tunnel_flags() {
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
    store
        .save(&AppConfiguration {
            port: allocate_loopback_port().expect("free port"),
            ..AppConfiguration::default()
        })
        .expect("save config");

    let manager = Arc::new(RuntimeManager::with_overrides(
        store,
        Some(fake_helper),
        Duration::from_secs(5),
        Duration::from_secs(3),
    ));

    let status = manager.start().expect("start loopback");
    assert_eq!(status.state, "running");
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
            port: public_port,
            trading_mcp_enabled: false,
            balance_privacy_masked: true,
        })
        .expect("save config");

    let manager = Arc::new(RuntimeManager::with_overrides(
        store,
        Some(fake_helper),
        Duration::from_secs(5),
        Duration::from_secs(3),
    ));

    let started = manager.start().expect("start");
    assert_eq!(started.state, "running");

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
fn status_projects_the_single_research_data_root() {
    let dir = tempdir().expect("tempdir");
    let store = ConfigurationStore::new(Some(dir.path().to_path_buf())).expect("store");
    let research_root = store.data_directory().to_string_lossy().into_owned();
    store
        .save(&AppConfiguration::default())
        .expect("save config");
    let manager = RuntimeManager::new(store);
    let status = manager.status();
    assert_eq!(status.data_root.as_deref(), Some(research_root.as_str()));
    assert_eq!(
        manager.bootstrap().runtime.data_root.as_deref(),
        Some(research_root.as_str())
    );
    assert_eq!(
        serde_json::to_value(&status).expect("serialize")["dataRoot"],
        Value::String(research_root)
    );
}

#[test]
fn runtime_status_dto_serializes_camel_case_and_ignores_legacy_fields() {
    let legacy_json = r#"{
        "state": "running",
        "publicUrl": "https://skybackcraft.store",
        "desktopPort": 54321,
        "pid": 1234,
        "tunnelRunning": false,
        "oauthOwnerCodeAvailable": true,
        "lastError": null
    }"#;
    let parsed: RuntimeStatusDto = serde_json::from_str(legacy_json).expect("legacy status json");
    assert!(!parsed.upbit_credentials_configured);
    assert_eq!(parsed.data_root, None);

    let serialized = serde_json::to_value(&parsed).expect("serialize status");
    assert!(serialized.get("tunnelRunning").is_none());
    assert!(serialized.get("oauthOwnerCodeAvailable").is_none());
    assert_eq!(
        serialized.get("upbitCredentialsConfigured"),
        Some(&Value::Bool(false))
    );
}
