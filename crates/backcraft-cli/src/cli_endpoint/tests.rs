use super::*;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let path = std::env::temp_dir().join(format!(
            "backcraft-cli-endpoint-{label}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn descriptor(&self) -> PathBuf {
        self.0.join(ENDPOINT_FILE_NAME)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

fn mode(path: &Path) -> Result<u32, std::io::Error> {
    Ok(std::fs::symlink_metadata(path)?.permissions().mode() & 0o777)
}

fn write_mode(path: &Path, bytes: &[u8], permissions: u32) -> Result<(), std::io::Error> {
    std::fs::write(path, bytes)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(permissions))
}

fn record(url: &str, token: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema_version": ENDPOINT_SCHEMA_VERSION,
        "url": url,
        "token": token,
        "pid": 42,
    }))
    .unwrap_or_default()
}

#[test]
fn published_endpoint_is_private_atomic_exact_and_removed_on_shutdown()
-> Result<(), Box<dyn std::error::Error>> {
    let root = TempRoot::new("publish")?;
    // A stale, world-readable descriptor from a crashed owner is replaced.
    write_mode(&root.descriptor(), b"{\"stale\":true}", 0o644)?;

    let published = PublishedEndpoint::publish(&root.0, 43_210)?;
    assert_eq!(mode(&root.descriptor())?, 0o600);
    let stored: serde_json::Value = serde_json::from_slice(&std::fs::read(root.descriptor())?)?;
    let object = stored.as_object().ok_or("descriptor is an object")?;
    let mut keys = object.keys().map(String::as_str).collect::<Vec<_>>();
    keys.sort_unstable();
    assert_eq!(keys, ["pid", "schema_version", "token", "url"]);
    assert_eq!(stored["schema_version"], ENDPOINT_SCHEMA_VERSION);
    assert_eq!(stored["url"], "http://127.0.0.1:43210/mcp");
    assert_eq!(stored["pid"], std::process::id());
    assert_eq!(stored["token"], published.token());
    assert!(is_hex_token(published.token()));
    // Only the descriptor remains; the temporary file was renamed into place.
    assert_eq!(std::fs::read_dir(&root.0)?.count(), 1);

    let loaded = CliEndpoint::load(&root.0)?;
    assert_eq!(loaded.url(), "http://127.0.0.1:43210/mcp");
    assert_eq!(loaded.token(), published.token());
    for debug in [format!("{published:?}"), format!("{loaded:?}")] {
        assert!(!debug.contains(published.token()), "token leaked: {debug}");
    }

    let second = PublishedEndpoint::publish(&root.0, 43_211)?;
    assert_ne!(
        second.token(),
        published.token(),
        "tokens are per publication"
    );
    drop(published);
    // Dropping a superseded publication is best-effort cleanup of the same path.
    assert!(!root.descriptor().exists());
    let third = PublishedEndpoint::publish(&root.0, 43_212)?;
    drop(second);
    assert!(!root.descriptor().exists());
    let fourth = PublishedEndpoint::publish(&root.0, 43_213)?;
    third.remove()?;
    assert!(!root.descriptor().exists());
    fourth.remove()?;
    assert!(PublishedEndpoint::publish(&root.0, 0).is_err());
    Ok(())
}

#[test]
fn endpoint_temporary_file_is_0600_from_creation() -> Result<(), Box<dyn std::error::Error>> {
    let root = TempRoot::new("temporary")?;
    let temporary = root.0.join("probe.tmp");
    let file = create_private(&temporary)?;
    assert_eq!(mode(&temporary)?, 0o600);
    drop(file);
    // create_new never reuses or follows an existing path.
    let target = root.0.join("target");
    std::fs::write(&target, b"keep")?;
    let link = root.0.join("link.tmp");
    symlink(&target, &link)?;
    assert!(create_private(&link).is_err());
    assert_eq!(std::fs::read(&target)?, b"keep");
    Ok(())
}

#[test]
fn client_refuses_unsafe_or_foreign_endpoint_files() -> Result<(), Box<dyn std::error::Error>> {
    let root = TempRoot::new("client")?;
    let token = "a".repeat(64);
    let good = record("http://127.0.0.1:43210/mcp", &token);

    let missing = CliEndpoint::load(&root.0)
        .err()
        .ok_or("missing must fail")?;
    assert!(matches!(missing, LabError::NetworkUnavailable(_)));
    let message = missing.to_string();
    assert!(message.contains(&root.0.display().to_string()));
    assert!(message.contains("backcraft mcp-serve --data-root"));

    write_mode(&root.descriptor(), &good, 0o600)?;
    assert!(CliEndpoint::load(&root.0).is_ok());
    std::fs::set_permissions(root.descriptor(), std::fs::Permissions::from_mode(0o400))?;
    assert!(CliEndpoint::load(&root.0).is_ok());

    for permissive in [0o644, 0o640, 0o604, 0o700, 0o660] {
        std::fs::set_permissions(
            root.descriptor(),
            std::fs::Permissions::from_mode(permissive),
        )?;
        let refused = CliEndpoint::load(&root.0)
            .err()
            .ok_or("permissive descriptor must fail")?;
        assert!(
            refused.to_string().contains("0600"),
            "mode {permissive:o}: {refused}"
        );
    }
    std::fs::remove_file(root.descriptor())?;

    let oversized = [&good[..], &vec![b' '; 4_096]].concat();
    write_mode(&root.descriptor(), &oversized, 0o600)?;
    assert!(CliEndpoint::load(&root.0).is_err());
    std::fs::remove_file(root.descriptor())?;

    let target = root.0.join("target.json");
    write_mode(&target, &good, 0o600)?;
    symlink(&target, root.descriptor())?;
    assert!(
        CliEndpoint::load(&root.0)
            .err()
            .is_some_and(|error| error.to_string().contains("symlink"))
    );
    std::fs::remove_file(root.descriptor())?;

    std::fs::create_dir(root.descriptor())?;
    assert!(
        CliEndpoint::load(&root.0)
            .err()
            .is_some_and(|error| error.to_string().contains("regular file"))
    );
    std::fs::remove_dir(root.descriptor())?;

    for url in [
        "http://localhost:43210/mcp",
        "http://0.0.0.0:43210/mcp",
        "http://192.168.0.10:43210/mcp",
        "http://[::1]:43210/mcp",
        "https://127.0.0.1:43210/mcp",
        "http://127.0.0.1.example.com:43210/mcp",
        "http://user@127.0.0.1:43210/mcp",
        "http://127.0.0.1:0/mcp",
        "http://127.0.0.1:043210/mcp",
        "http://127.0.0.1:43210/mcp?x=1",
        "http://127.0.0.1:43210/other",
        "http://127.0.0.1/mcp",
    ] {
        write_mode(&root.descriptor(), &record(url, &token), 0o600)?;
        assert!(CliEndpoint::load(&root.0).is_err(), "accepted {url}");
        std::fs::remove_file(root.descriptor())?;
    }

    for bad_token in ["short".to_owned(), "z".repeat(64)] {
        write_mode(
            &root.descriptor(),
            &record("http://127.0.0.1:43210/mcp", &bad_token),
            0o600,
        )?;
        let refused = CliEndpoint::load(&root.0)
            .err()
            .ok_or("bad token must fail")?;
        assert!(!refused.to_string().contains(&bad_token));
        std::fs::remove_file(root.descriptor())?;
    }

    let mut extra: serde_json::Value = serde_json::from_slice(&good)?;
    extra["admin"] = serde_json::json!(true);
    write_mode(&root.descriptor(), &serde_json::to_vec(&extra)?, 0o600)?;
    assert!(CliEndpoint::load(&root.0).is_err());
    let mut version: serde_json::Value = serde_json::from_slice(&good)?;
    version["schema_version"] = serde_json::json!("spot-lab-cli-endpoint-v0");
    write_mode(&root.descriptor(), &serde_json::to_vec(&version)?, 0o600)?;
    assert!(CliEndpoint::load(&root.0).is_err());
    Ok(())
}

/// Run `load` on another thread so a blocking open fails the test instead of hanging it.
fn load_within(root: &Path) -> Result<Result<CliEndpoint, LabError>, String> {
    let root = root.to_path_buf();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ignored = sender.send(CliEndpoint::load(&root));
    });
    receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| "descriptor load blocked".to_owned())
}

#[test]
fn fifo_or_symlink_descriptor_fails_fast_without_blocking() -> Result<(), Box<dyn std::error::Error>>
{
    let root = TempRoot::new("fifo")?;
    let made = std::process::Command::new("mkfifo")
        .arg(root.descriptor())
        .status()?;
    assert!(made.success(), "mkfifo failed");
    let refused = load_within(&root.0)?
        .err()
        .ok_or("a FIFO descriptor must be refused")?;
    assert!(refused.to_string().contains("regular file"), "{refused}");

    // The opener itself never blocks on a FIFO, so a FIFO swapped in after the
    // type check cannot hang the client either.
    let fifo = root.descriptor();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ignored = sender.send(open_descriptor(&fifo).and_then(|file| file.metadata()));
    });
    let opened = receiver.recv_timeout(std::time::Duration::from_secs(5))??;
    assert!(!opened.is_file());
    std::fs::remove_file(root.descriptor())?;

    let target = root.0.join("target.json");
    write_mode(
        &target,
        &record("http://127.0.0.1:43210/mcp", &"a".repeat(64)),
        0o600,
    )?;
    symlink(&target, root.descriptor())?;
    assert!(
        open_descriptor(&root.descriptor()).is_err(),
        "O_NOFOLLOW must refuse a symlink"
    );
    let refused = load_within(&root.0)?
        .err()
        .ok_or("a symlinked descriptor must be refused")?;
    assert!(refused.to_string().contains("symlink"), "{refused}");
    Ok(())
}
