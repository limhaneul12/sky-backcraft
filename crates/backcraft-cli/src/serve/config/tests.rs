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
fn server_auth_modes_reject_legacy_flags_and_non_loopback_binds_before_runtime_effects() {
    // Retired network, OAuth, Bearer, and public-no-auth flags are rejected before parsing.
    for flag in [
        "--auth-token",
        "--public-no-auth",
        "--oauth",
        "--public-url",
        "--allow-host",
        "--allow-network-bind",
    ] {
        assert!(matches!(
            dispatch(&strings(&["mcp-serve", flag, "value"])),
            Err(LabError::InvalidConfig(message))
                if message == format!("unknown option or positional argument: {flag}")
        ));
    }
    // Loopback-only invariant: non-loopback bind addresses fail closed unconditionally.
    assert!(McpServeConfig::parse(&strings(&["--bind", "0.0.0.0"])).is_err());
    assert!(McpServeConfig::parse(&strings(&["--bind", "192.168.1.10"])).is_err());
    assert!(McpServeConfig::parse(&strings(&["--bind", "127.0.0.1"])).is_ok());
    assert!(McpServeConfig::parse(&strings(&["--bind", "::1"])).is_ok());
}

#[test]
fn trading_operator_flags_fail_closed_before_storage_open() -> Result<(), Box<dyn std::error::Error>>
{
    let temporary = TempRoot::new("trading-operator-config")?;
    for flags in [
        vec!["--allow-live-orders"],
        vec!["--live-order-control"],
        vec!["--live-order-control", "--allow-live-orders"],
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
    let default_config = McpServeConfig::parse(&[])?;
    assert!(!default_config.trading_mcp);
    assert!(!default_config.live_order_control);
    assert!(!default_config.live_policy.is_enabled());
    assert_eq!(default_config.auth, ServerAuth::None);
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
    let temporary = TempRoot::new("trading-operator-local-config")?;
    let mut args = strings(&["--trading-mcp", "--data-root"]);
    args.push(temporary.0.to_string_lossy().into_owned());
    let read_control_only = McpServeConfig::parse(&args)?;
    assert!(read_control_only.trading_mcp);
    assert!(!read_control_only.live_policy.is_enabled());
    assert!(!read_control_only.live_order_control);
    assert_eq!(read_control_only.auth, ServerAuth::LocalTrading);
    args.push("--live-order-control".into());
    let managed = McpServeConfig::parse(&args)?;
    assert!(managed.live_order_control);
    assert!(
        managed.live_policy.is_enabled(),
        "managed ceiling requires an independent OFF gate"
    );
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
        args.extend(strings(&["--bind", "0.0.0.0"]));
    }
    if case == "trading-keys" {
        args.push("--trading-mcp".into());
    }
    let parsed = McpServeConfig::parse(&args);
    if matches!(case.as_str(), "local" | "keys" | "trading-keys") {
        let mut config = parsed?;
        assert_eq!(config.desktop_access_token, Some("a".repeat(64)));
        assert_eq!(
            config.auth,
            if case == "trading-keys" {
                ServerAuth::LocalTrading
            } else {
                ServerAuth::None
            }
        );
        let (service, _) = config
            .private_exchange()?
            .ok_or("missing desktop service")?;
        assert_eq!(service.client().is_live(), case != "local");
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
    for case in [
        "local",
        "keys",
        "trading-keys",
        "bad-token",
        "short",
        "trailing",
        "marker",
        "source",
        "absent-source",
        "merged",
        "network",
        "env-token",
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
            "keys" | "trading-keys" => command.env(source, "stdin"),
            "absent-source" => command.env_remove(source),
            "env-token" => command.env("SERVICE_DESKTOP_ACCESS_TOKEN", &token),
            "file" => {
                let path = root.0.join("synthetic-prefix");
                std::fs::write(&path, &token)?;
                command.stdin(std::fs::File::open(path)?)
            }
            _ => &mut command,
        };
        let frame = match case {
            "keys" | "trading-keys" => format!(
                "{token}{}\n{}\n{}\n",
                "d".repeat(32),
                "e".repeat(32),
                "f".repeat(64)
            ),
            "bad-token" => "C".repeat(64),
            "short" => token[..63].to_owned(),
            "trailing" => format!("{token}\n"),
            _ => token.clone(),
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
    let mut args = strings(&["--data-root", "local"]);
    if case == "registered" {
        // Refusal without --desktop-port happens before consuming the one-shot frame.
        assert!(McpServeConfig::parse(&args)?.private_exchange().is_err());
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
