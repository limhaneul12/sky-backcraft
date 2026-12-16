use super::*;
use crate::dispatch;
use crate::test_support::{TempRoot, strings};

#[test]
fn desktop_access_token_requires_exactly_64_hexadecimal_characters() {
    let token = "a".repeat(64);
    assert!(validate_desktop_access_token(&token).is_ok());
    assert!(validate_desktop_access_token("short").is_err());
    assert!(validate_desktop_access_token(&"z".repeat(64)).is_err());
}

#[test]
fn server_auth_modes_reject_conflicts_before_runtime_effects() {
    assert!(server_auth_config(&strings(&["--public-no-auth", "--oauth"]), None).is_err());
    assert!(
        server_auth_config(
            &strings(&["--public-url", "https://skybackcraft.store"]),
            None
        )
        .is_err()
    );
    assert!(
        server_auth_config(
            &strings(&[
                "--oauth",
                "--public-url",
                "https://skybackcraft.store",
                "--allow-host",
                "other.example",
            ]),
            Some("synthetic-owner-code-123456".into())
        )
        .is_err()
    );
    assert!(server_auth_config(&strings(&["--auth-token", "too-short"]), None).is_err());
    assert!(matches!(
        server_auth_config(&strings(&["--auth-token", "long-enough-secret"]), None),
        Ok(ServerAuth::Bearer(_))
    ));
    assert!(
        McpServeConfig::parse(&strings(&["--bind", "0.0.0.0", "--allow-network-bind",])).is_err()
    );
    assert!(
        McpServeConfig::parse(&strings(&[
            "--bind",
            "0.0.0.0",
            "--allow-network-bind",
            "--public-no-auth",
            "--data-root",
            "isolated-public-test-root",
        ]))
        .is_ok()
    );
}

#[test]
fn oauth_client_registry_file_is_optional_and_fails_closed()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempRoot::new("oauth-client-registry")?;
    assert!(read_oauth_client_registry(&temporary.0)?.is_none());

    let registry_path = temporary.0.join("oauth-clients.json");
    std::fs::write(
        &registry_path,
        serde_json::json!({
            "issuer": "https://fixture.invalid",
            "clients": [{
                "client_id": "8F0StuL0EU12ERL2cVoTZW0ZrvGYB0MJ",
                "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
                "client_name": "ChatGPT"
            }]
        })
        .to_string(),
    )?;
    let registry = read_oauth_client_registry(&temporary.0)?
        .ok_or("present oauth-clients.json was ignored")?;
    assert_eq!(registry.issuer, "https://fixture.invalid");
    assert_eq!(registry.clients.len(), 1);

    std::fs::write(&registry_path, b"{")?;
    assert!(read_oauth_client_registry(&temporary.0).is_err());
    std::fs::remove_file(&registry_path)?;
    std::fs::create_dir(&registry_path)?;
    assert!(read_oauth_client_registry(&temporary.0).is_err());
    Ok(())
}

#[test]
fn trading_operator_flags_fail_closed_before_storage_open() -> Result<(), Box<dyn std::error::Error>>
{
    let temporary = TempRoot::new("trading-operator-config")?;
    for flags in [
        vec!["--trading-mcp"],
        vec!["--allow-live-orders"],
        vec!["--live-order-control"],
        vec!["--live-order-control", "--allow-live-orders"],
        vec!["--live-order-control", "--public-no-auth"],
        vec!["--trading-mcp", "--auth-token", "long-enough-secret"],
        vec!["--trading-mcp", "--public-no-auth"],
        vec!["--desktop-port", "0"],
    ] {
        let root = temporary.0.join("unopened");
        let mut args = strings(&["mcp-serve", "--data-root"]);
        args.push(root.to_string_lossy().into_owned());
        args.extend(strings(&flags));
        assert!(dispatch(&args).is_err());
        assert!(!root.exists(), "invalid financial exposure opened storage");
    }
    // Retired setup-gui subcommand must be rejected as an unknown command.
    assert!(dispatch(&strings(&["setup-gui"])).is_err());
    let default_config = McpServeConfig::parse(&strings(&["--auth-token", "long-enough-secret"]))?;
    assert!(!default_config.trading_mcp);
    assert!(!default_config.live_order_control);
    assert!(!default_config.live_policy.is_enabled());
    assert_eq!(default_config.port, 8130);
    // Port 0 binds a port the system assigns.
    assert_eq!(McpServeConfig::parse(&strings(&["--port", "0"]))?.port, 0);
    Ok(())
}

#[test]
fn trading_operator_config_child() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("SKY_TEST_TRADING_OPERATOR_CONFIG").is_none() {
        return Ok(());
    }
    let temporary = TempRoot::new("trading-operator-client-registry")?;
    let registry_path = temporary.0.join("oauth-clients.json");
    std::fs::write(
        &registry_path,
        serde_json::json!({
            "issuer": "https://fixture.invalid",
            "clients": [{
                "client_id": "8F0StuL0EU12ERL2cVoTZW0ZrvGYB0MJ",
                "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
                "client_name": "ChatGPT"
            }]
        })
        .to_string(),
    )?;
    let mut args = strings(&[
        "--oauth",
        "--public-url",
        "https://fixture.invalid",
        "--allow-host",
        "fixture.invalid",
        "--trading-mcp",
    ]);
    args.extend(strings(&["--data-root"]));
    args.push(temporary.0.to_string_lossy().into_owned());
    let read_control_only = McpServeConfig::parse(&args)?;
    assert!(read_control_only.trading_mcp);
    assert!(!read_control_only.live_policy.is_enabled());
    assert!(!read_control_only.live_order_control);
    assert!(matches!(read_control_only.auth, ServerAuth::OAuth(_)));
    args.push("--live-order-control".into());
    let managed = McpServeConfig::parse(&args)?;
    assert!(managed.live_order_control);
    assert!(
        managed.live_policy.is_enabled(),
        "managed ceiling requires an independent OFF gate"
    );
    std::fs::write(&registry_path, b"{")?;
    assert!(McpServeConfig::parse(&args).is_err());
    Ok(())
}

#[test]
fn operator_config_requires_separate_explicit_live_opt_in() -> Result<(), Box<dyn std::error::Error>>
{
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "serve::config::tests::trading_operator_config_child",
            "--nocapture",
        ])
        .env_clear()
        .env("SKY_TEST_TRADING_OPERATOR_CONFIG", "1")
        .env("BACKCRAFT_OAUTH_OWNER_CODE", "synthetic-owner-code-123456")
        .output()?;
    assert!(
        output.status.success(),
        "synthetic operator config failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    Ok(())
}

#[test]
fn desktop_bootstrap_child() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(case) = std::env::var("SKY_TEST_BOOTSTRAP") else {
        return Ok(());
    };
    let mut args = strings(&["--data-root", "isolated"]);
    if case != "merged" {
        args.extend(strings(&["--desktop-port", "0"]));
    }
    if case == "network" {
        args.extend(strings(&["--bind", "0.0.0.0", "--allow-network-bind"]));
    }
    if case == "public" {
        args.push("--public-no-auth".into());
    } else {
        args.extend(strings(&[
            "--oauth",
            "--public-url",
            "https://fixture.invalid",
            "--allow-host",
            "fixture.invalid",
        ]));
    }
    let parsed = McpServeConfig::parse(&args);
    if matches!(case.as_str(), "public" | "oauth" | "keys") {
        let mut config = parsed?;
        assert_eq!(config.desktop_access_token, Some("a".repeat(64)));
        assert_eq!(
            matches!(config.auth, ServerAuth::OAuth(_)),
            case != "public"
        );
        let (service, _) = config
            .private_exchange()?
            .ok_or("missing desktop service")?;
        assert_eq!(service.client().is_live(), case == "keys");
    } else {
        let Err(error) = parsed else {
            return Err("invalid desktop bootstrap was accepted".into());
        };
        for secret in ["a".repeat(64), "b".repeat(64), "C".repeat(64)] {
            assert!(!error.to_string().contains(&secret));
        }
    }
    Ok(())
}

#[test]
fn desktop_bootstrap_consumes_only_the_expected_prefix_and_rejects_mixed_sources()
-> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    use std::process::Command;

    let root = TempRoot::new("desktop-bootstrap")?;
    let marker = "SKY_BACKCRAFT_DESKTOP_BOOTSTRAP";
    let source = "SKY_BACKCRAFT_UPBIT_SOURCE";
    let token = "a".repeat(64);
    let prefix = format!("{token}{}", "b".repeat(64));
    for case in [
        "public",
        "oauth",
        "keys",
        "bad-token",
        "bad-owner",
        "short",
        "trailing",
        "marker",
        "source",
        "absent-source",
        "merged",
        "network",
        "env-token",
        "env-owner",
        "file",
    ] {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "--exact",
                "serve::config::tests::desktop_bootstrap_child",
                "--nocapture",
            ])
            .current_dir(&root.0)
            .env_clear()
            .env("SKY_TEST_BOOTSTRAP", case)
            .env(marker, "stdin-v1")
            .env(source, "disabled");
        match case {
            "marker" => command.env(marker, "bad"),
            "source" => command.env(source, "unknown"),
            "keys" => command.env(source, "stdin"),
            "absent-source" => command.env_remove(source),
            "env-token" => command.env("SERVICE_DESKTOP_ACCESS_TOKEN", &token),
            "env-owner" => command.env("BACKCRAFT_OAUTH_OWNER_CODE", &token),
            "file" => {
                let path = root.0.join("synthetic-prefix");
                std::fs::write(&path, &prefix)?;
                command.stdin(std::fs::File::open(path)?)
            }
            _ => &mut command,
        };
        let frame = match case {
            "keys" => format!(
                "{prefix}{}\n{}\n{}\n",
                "d".repeat(32),
                "e".repeat(32),
                "f".repeat(64)
            ),
            "bad-token" => format!("{}{}", "C".repeat(64), "b".repeat(64)),
            "bad-owner" => format!("{token}{}", "C".repeat(64)),
            "short" => prefix[..127].to_owned(),
            "trailing" => format!("{prefix}\n"),
            "public" => token.clone(),
            _ => prefix.clone(),
        };
        if case != "file" {
            // No race with a child refusing malformed metadata before
            // the parent writes its short synthetic frame.
            let (reader, mut writer) = std::io::pipe()?;
            writer.write_all(frame.as_bytes())?;
            command.stdin(reader);
        }
        let output = command.output()?;
        assert!(
            output.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
    Ok(())
}

#[test]
fn desktop_upbit_source_child() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(case) = std::env::var("SKY_TEST_UPBIT_PIPE") else {
        return Ok(());
    };
    let mut args = strings(&[
        "--oauth",
        "--public-url",
        "https://fixture.invalid",
        "--allow-host",
        "fixture.invalid",
    ]);
    if case == "registered" {
        // Both refusals happen before consuming the one-shot frame.
        assert!(McpServeConfig::parse(&args)?.private_exchange().is_err());
        assert!(
            McpServeConfig::parse(&strings(&[
                "--desktop-port",
                "0",
                "--public-no-auth",
                "--data-root",
                "public",
            ]))?
            .private_exchange()
            .is_err()
        );
    }
    args.extend(strings(&["--desktop-port", "0"]));
    if case != "read-only" {
        args.push("--live-order-control".into());
    }
    let mut config = McpServeConfig::parse(&args)?;
    match case.as_str() {
        "registered" | "disabled" => {
            let (service, controllers) = config.private_exchange()?.ok_or("desktop service")?;
            assert_eq!(service.client().is_live(), case == "registered");
            assert!(
                !controllers
                    .send()
                    .ok_or("send controller")?
                    .gate()
                    .is_enabled()
            );
            if case == "disabled" {
                args.push("--trading-mcp".into());
                assert!(McpServeConfig::parse(&args)?.private_exchange().is_err());
            }
        }
        "read-only" => {
            let (service, controllers) = config.private_exchange()?.ok_or("desktop service")?;
            assert!(service.client().is_live());
            assert!(!service.live_execution_policy().is_enabled());
            assert!(controllers.send().is_none());
        }
        _ => {
            let Err(error) = config.private_exchange() else {
                return Err("bad desktop input silently selected another source".into());
            };
            assert!(!error.to_string().contains("invalid-value"));
            let expected = if case == "malformed" {
                "invalid desktop Upbit credential payload"
            } else {
                "unknown desktop Upbit source"
            };
            assert!(error.to_string().contains(expected));
        }
    }
    Ok(())
}

#[test]
fn desktop_upbit_source_preempts_environment_and_never_downgrades_bad_input()
-> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    let temporary = TempRoot::new("desktop-credentials")?;
    std::fs::write(temporary.0.join(".env"), b"not credentials")?;
    for (case, mode) in [
        ("registered", "stdin"),
        ("read-only", "stdin"),
        ("malformed", "stdin"),
        ("disabled", "disabled"),
        ("unknown", "invalid-value"),
    ] {
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "serve::config::tests::desktop_upbit_source_child",
                "--nocapture",
            ])
            .current_dir(&temporary.0)
            .env_clear()
            .env("SKY_TEST_UPBIT_PIPE", case)
            .env("SKY_BACKCRAFT_UPBIT_SOURCE", mode)
            .env("SERVICE_DESKTOP_ACCESS_TOKEN", "a".repeat(64))
            .env("BACKCRAFT_OAUTH_OWNER_CODE", "synthetic-owner-code-123456")
            // A partial legacy pair would force normal CLI discovery to fail.
            .env("SERVICE_UPBIT_PRIVATE_ACCESS_KEY", "synthetic-partial")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        if mode == "stdin" {
            let mut pipe = child.stdin.take().ok_or("missing pipe")?;
            if case == "malformed" {
                pipe.write_all(b"invalid-value\n")?;
            } else {
                writeln!(
                    pipe,
                    "{}\n{}\n{}",
                    "a".repeat(32),
                    "b".repeat(32),
                    "c".repeat(64)
                )?;
            }
        }
        let output = child.wait_with_output()?;
        assert!(
            output.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
    Ok(())
}

#[test]
fn managed_desktop_config_child() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("SKY_TEST_MANAGED_DESKTOP_CONFIG").is_none() {
        return Ok(());
    }
    let config = McpServeConfig::parse(&strings(&["--live-order-control", "--desktop-port", "0"]))?;
    assert!(config.live_order_control);
    assert_eq!(config.desktop_port, Some(0));
    assert!(!config.trading_mcp);
    assert!(config.desktop_access_token.is_some());
    assert!(
        McpServeConfig::parse(&strings(&["--port", "8130", "--desktop-port", "8130"])).is_err()
    );
    assert!(
        McpServeConfig::parse(&strings(&[
            "--live-order-control",
            "--auth-token",
            "long-enough-secret"
        ]))
        .is_err()
    );
    assert!(
        McpServeConfig::parse(&strings(&[
            "--live-order-control",
            "--public-no-auth",
            "--data-root",
            "unused"
        ]))
        .is_err()
    );
    Ok(())
}

#[test]
fn managed_mode_requires_trusted_transport() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "serve::config::tests::managed_desktop_config_child",
            "--nocapture",
        ])
        .env_clear()
        .env("SKY_TEST_MANAGED_DESKTOP_CONFIG", "1")
        .env("SERVICE_DESKTOP_ACCESS_TOKEN", "a".repeat(64))
        .output()?;
    assert!(
        output.status.success(),
        "managed config failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    Ok(())
}
