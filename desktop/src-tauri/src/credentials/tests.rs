use super::*;
use crate::{config::ConfigurationStore, runtime::RuntimeManager};
use tempfile::tempdir;

#[test]
#[ignore = "requires a local, unlocked macOS test session"]
fn disposable_keychain_item_round_trip() {
    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = macos::apply(Change::Delete);
        }
    }
    assert_eq!(macos::state(), CredentialState::Missing);
    let _cleanup = Cleanup;
    for value in ["a", "b"] {
        let pair = Pair::new(&value.repeat(40), &"s".repeat(40)).expect("synthetic pair");
        let expected = pair.0.clone();
        assert_eq!(
            macos::apply(Change::Save(pair)).expect("write fixture"),
            CredentialState::Stored
        );
        assert_eq!(macos::state(), CredentialState::Stored);
        assert!(
            macos::load()
                .expect("read fixture")
                .is_some_and(|p| p.0 == expected)
        );
    }
    macos::apply(Change::Delete).expect("remove fixture");
    assert!(macos::load().expect("empty keychain slot").is_none());
    assert_eq!(macos::state(), CredentialState::Missing);
}

#[test]
fn new_saves_rotate_consent_and_malformed_records_are_rejected() {
    let access = "a".repeat(40);
    let secret = "b".repeat(40);
    let first = Pair::new(&access, &secret).expect("valid");
    let second = Pair::new(&access, &secret).expect("valid");
    assert!(first.0 != second.0);
    assert!(Pair::from_keychain(first.0.to_vec()).is_ok());
    let mut corrupt = first.0.to_vec();
    corrupt.push(b'\n');
    assert!(Pair::from_keychain(corrupt).is_err());
    for value in [
        "",
        "tiny",
        &access,
        &format!("{secret}\n"),
        &"z".repeat(257),
        &"한".repeat(30),
    ] {
        let Err(err) = Pair::new(&access, value) else {
            panic!("invalid pair accepted")
        };
        assert!(!err.to_string().contains(&access));
        assert!(!err.to_string().contains(&secret));
    }
}

#[test]
fn only_the_exact_packaged_helper_is_eligible() {
    let root = tempdir().expect("fixture");
    let dir = root.path().join("Contents/MacOS");
    std::fs::create_dir_all(&dir).expect("fixture");
    let exe = dir.join("SkyBackcraft");
    let helper = dir.join("backcraft");
    std::fs::write(&helper, b"abc").expect("helper");
    let pin = Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    verify_helper(&helper, &exe, pin).expect("pinned sibling");
    assert!(verify_helper(&helper, &exe, None).is_err());
    let other = root.path().join("backcraft");
    std::fs::rename(&helper, &other).expect("alternate path");
    assert!(verify_helper(&other, &exe, pin).is_err());
    std::os::unix::fs::symlink(&other, &helper).expect("symlink");
    assert!(verify_helper(&helper, &exe, pin).is_err());
    std::fs::remove_file(&helper).expect("remove symlink");
    std::fs::write(&helper, b"unexpected binary").expect("changed");
    assert!(verify_helper(&helper, &exe, pin).is_err());
}

#[test]
fn disabled_child_cannot_inherit_legacy_keys_or_loader_overrides() {
    let mut cmd = Command::new("/usr/bin/true");
    for name in [
        "SERVICE_UPBIT_PRIVATE_ACCESS_KEY",
        "SERVICE_UPBIT_PRIVATE_SECRET_KEY",
        "SERVICE_UPBIT_CREDENTIAL_FILE",
        "SERVICE_DESKTOP_ACCESS_TOKEN",
        "BACKCRAFT_OAUTH_OWNER_CODE",
        "DYLD_INSERT_LIBRARIES",
    ] {
        cmd.env(name, "dummy");
    }
    prepare(&mut cmd, None).expect("disable");
    let env: std::collections::HashMap<_, _> = cmd.get_envs().collect();
    assert_eq!(
        env.get(std::ffi::OsStr::new("SKY_BACKCRAFT_UPBIT_SOURCE")),
        Some(&Some(std::ffi::OsStr::new("disabled")))
    );
    assert!(
        env.values()
            .all(|value| *value != Some(std::ffi::OsStr::new("dummy")))
    );
}

fn test_binary_pin() -> String {
    let output = Command::new("/usr/bin/codesign")
        .args(["--display", "--verbose=4"])
        .arg(std::env::current_exe().expect("test binary"))
        .output()
        .expect("inspect signature");
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|line| line.strip_prefix("CDHash="))
        .expect("signed macOS test executable")
        .to_owned()
}

#[test]
fn private_pipe_delivers_one_frame_and_eof_without_key_arguments() {
    const CHILD: &str = "SKY_BACKCRAFT_TEST_PIPE_CHILD";
    if let Ok(mode) = std::env::var(CHILD) {
        for name in [
            "SERVICE_DESKTOP_ACCESS_TOKEN",
            "BACKCRAFT_OAUTH_OWNER_CODE",
            "SERVICE_UPBIT_PRIVATE_ACCESS_KEY",
            "SERVICE_UPBIT_PRIVATE_SECRET_KEY",
            "SERVICE_UPBIT_CREDENTIAL_FILE",
        ] {
            assert!(std::env::var_os(name).is_none());
        }
        assert!(std::env::var("SKY_BACKCRAFT_DESKTOP_BOOTSTRAP").as_deref() == Ok("stdin-v1"));
        let mut frame = Zeroizing::new(Vec::new());
        std::io::stdin()
            .take(1024)
            .read_to_end(&mut frame)
            .expect("EOF");
        let prefix_len = if mode == "public" { 64 } else { 128 };
        assert!(
            frame[..prefix_len]
                .iter()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
        let digest = format!("{:?}", Sha256::digest(&frame[..prefix_len]).as_slice());
        assert!(std::env::var("TEST_PREFIX_DIGEST").as_deref() == Ok(digest.as_str()));
        let source = std::env::var("SKY_BACKCRAFT_UPBIT_SOURCE").expect("source");
        if mode == "keys" {
            assert_eq!(source, "stdin");
            assert!(Pair::from_keychain(frame[prefix_len..].to_vec()).is_ok());
        } else {
            assert_eq!(source, "disabled");
            assert_eq!(frame.len(), prefix_len);
        }
        println!("synthetic bootstrap received");
        return;
    }
    let pin = test_binary_pin();
    for mode in ["public", "oauth", "keys"] {
        let token = SecretToken::generate_hex_64().expect("token");
        let owner = (mode != "public").then(|| SecretToken::generate_hex_64().expect("owner"));
        let pair =
            (mode == "keys").then(|| Pair::new(&"A".repeat(40), &"S".repeat(40)).expect("valid"));
        let mut digest = Sha256::new();
        digest.update(token.as_str().as_bytes());
        if let Some(code) = &owner {
            digest.update(code.as_str().as_bytes());
        }
        let mut command = Command::new(std::env::current_exe().expect("test binary"));
        command
            .env("SERVICE_DESKTOP_ACCESS_TOKEN", "dummy")
            .env("BACKCRAFT_OAUTH_OWNER_CODE", "dummy");
        configure_protocol(&mut command, pair.is_some());
        command
            .env(CHILD, mode)
            .env(
                "TEST_PREFIX_DIGEST",
                format!("{:?}", digest.finalize().as_slice()),
            )
            .args([
                "--exact",
                "credentials::tests::private_pipe_delivers_one_frame_and_eof_without_key_arguments",
                "--nocapture",
            ]);
        let child = process::spawn(&command).expect("suspended signed fixture");
        let (mut child, mut output, _error) =
            deliver_to_signed_child(child, &token, owner.as_ref(), pair, Some(&pin))
                .expect("delivery");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(status) = child.try_wait().expect("pipe reader") {
                assert!(status.success());
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "helper did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut text = String::new();
        output.read_to_string(&mut text).expect("fixture result");
        assert!(text.contains("synthetic bootstrap received"));
    }
}

#[test]
fn swapped_process_receives_no_frame_even_when_original_path_is_restored() {
    let pin = test_binary_pin();
    let token = SecretToken::generate_hex_64().expect("token");
    let owner = SecretToken::generate_hex_64().expect("owner");
    let pair = Pair::new(&"A".repeat(40), &"S".repeat(40)).expect("valid");
    for (code, keys) in [
        (None, None),
        (Some(&owner), None),
        (Some(&owner), Some(pair)),
    ] {
        assert_no_delivery_to_swapped_child(&pin, &token, code, keys);
    }
}

fn assert_no_delivery_to_swapped_child(
    pin: &str,
    token: &SecretToken,
    owner: Option<&SecretToken>,
    pair: Option<Pair>,
) {
    let root = tempdir().expect("fixture");
    let dir = root.path().join("Contents/MacOS");
    std::fs::create_dir_all(&dir).expect("fixture");
    let helper = dir.join("backcraft");
    let host = dir.join("SkyBackcraft");
    // Simulate replacement between the static file check and spawn.
    std::fs::write(&helper, b"abc").expect("pinned fixture");
    let sha = Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    verify_helper(&helper, &host, sha).expect("preflight");
    std::fs::remove_file(&helper).expect("remove pinned fixture");
    let marker = root.path().join("unauthorized-execution");
    std::os::unix::fs::symlink("/usr/bin/touch", &helper).expect("swap");
    let child = process::spawn(Command::new(&helper).arg(&marker)).expect("suspended marker");
    let pid = child.pid().to_string();
    let state = Command::new("/bin/ps")
        .args(["-p", &pid, "-o", "state="])
        .output()
        .expect("ps");
    assert!(state.status.success());
    assert!(
        String::from_utf8_lossy(&state.stdout)
            .trim()
            .starts_with('T')
    );
    std::fs::remove_file(&helper).expect("remove swap");
    std::fs::write(&helper, b"abc").expect("restore");
    verify_helper(&helper, &host, sha).expect("a path recheck alone would pass");
    assert!(deliver_to_signed_child(child, token, owner, pair, Some(pin)).is_err());
    assert!(!marker.exists());
    let reaped = Command::new("/bin/ps")
        .args(["-p", &pid, "-o", "state="])
        .output()
        .expect("ps");
    assert!(!reaped.status.success() && reaped.stdout.is_empty());
}

#[test]
fn missing_or_malformed_process_pin_is_rejected() {
    for invalid in [None, Some(""), Some(&"0".repeat(39)), Some(&"x".repeat(40))] {
        assert!(requirement(invalid).is_err());
    }
}

#[test]
fn packaged_static_check_rejects_a_stale_process_pin() {
    let exe = std::env::current_exe().expect("signed fixture");
    let pin = test_binary_pin();
    verify_static_identity(&exe, Some(&pin)).expect("valid ad-hoc identity");
    assert!(verify_static_identity(&exe, Some(&"a".repeat(40))).is_err());
}

#[test]
fn no_dialog_from_a_second_host_and_no_secret_in_dtos() {
    let root = tempdir().expect("root");
    std::fs::write(
        root.path().join(".env"),
        "SERVICE_UPBIT_PRIVATE_ACCESS_KEY=ignored\nSERVICE_UPBIT_PRIVATE_SECRET_KEY=ignored",
    )
    .expect("legacy");
    let store = ConfigurationStore::new(Some(root.path().to_owned())).expect("store");
    let first = RuntimeManager::new(store.clone());
    let second = std::sync::Arc::new(RuntimeManager::new(store));
    assert!(second.update_config(Default::default()).is_err());
    assert!(!root.path().join("settings.json").exists());
    assert!(
        second
            .edit_credentials(|_| panic!("second app should not prompt"))
            .is_err()
    );
    assert_eq!(
        first
            .edit_credentials(|stored| {
                assert!(!stored);
                Ok(None)
            })
            .expect("cancel"),
        None
    );
    let dto = serde_json::to_value(first.bootstrap()).expect("bootstrap");
    assert_eq!(dto["runtime"]["upbitCredentialState"], "missing");
    assert_eq!(dto["runtime"]["upbitCredentialsConfigured"], false);
    assert!(!dto.to_string().contains("ignored"));
}
