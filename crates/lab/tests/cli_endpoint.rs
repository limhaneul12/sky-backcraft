//! End-to-end contract for the loopback CLI endpoint: a real `mcp-serve` process
//! on a temporary data root driven by the built `spot-lab` thin-client commands.

use std::error::Error;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type TestResult = Result<(), Box<dyn Error>>;

const BIN: &str = env!("CARGO_BIN_EXE_spot-lab");
const DESCRIPTOR: &str = ".cli-endpoint.json";
const STARTUP_DEADLINE: Duration = Duration::from_secs(90);
const PROXY_VARIABLES: [&str; 8] = [
    "ALL_PROXY",
    "all_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
];
const INITIALIZE_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"cli-endpoint-e2e","version":"0"}}}"#;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "spot-lab-cli-e2e-{label}-{}-{}-{nonce}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

struct Server {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Server {
    fn spawn(
        workspace: &Workspace,
        root: &Path,
        extra: &[&str],
        env: &[(&str, &str)],
    ) -> Result<Self, Box<dyn Error>> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let log = workspace.0.join(format!("server-{port}.log"));
        let mut command = Command::new(BIN);
        command
            .current_dir(&workspace.0)
            .arg("mcp-serve")
            .arg("--data-root")
            .arg(root)
            .args(["--port", &port.to_string()])
            .args(extra)
            .env_remove("SERVICE_DESKTOP_ACCESS_TOKEN")
            .env_remove("SPOT_LAB_OAUTH_OWNER_CODE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log)?);
        for name in PROXY_VARIABLES {
            command.env_remove(name);
        }
        command.envs(env.iter().copied());
        Ok(Self {
            child: command.spawn()?,
            port,
            log,
        })
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn ensure_running(&mut self) -> TestResult {
        if let Some(status) = self.child.try_wait()? {
            return Err(format!("server exited early ({status}): {}", self.log()).into());
        }
        Ok(())
    }

    fn wait_for_descriptor(&mut self, root: &Path) -> Result<serde_json::Value, Box<dyn Error>> {
        let started = Instant::now();
        while started.elapsed() < STARTUP_DEADLINE {
            self.ensure_running()?;
            if let Ok(bytes) = std::fs::read(root.join(DESCRIPTOR)) {
                return Ok(serde_json::from_slice(&bytes)?);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!("no CLI endpoint descriptor: {}", self.log()).into())
    }

    /// The main listener answers HTTP only after every lane was composed.
    fn wait_for_main_http(&mut self) -> TestResult {
        let started = Instant::now();
        while started.elapsed() < STARTUP_DEADLINE {
            self.ensure_running()?;
            if http_status(self.port, &format!("127.0.0.1:{}", self.port), &[]).is_ok() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!("main listener never answered: {}", self.log()).into())
    }

    /// SIGTERM and SIGINT are both graceful shutdown paths.
    fn stop_gracefully(mut self, signal: &str) -> Result<String, Box<dyn Error>> {
        let signalled = Command::new("kill")
            .args([signal, &self.child.id().to_string()])
            .status()?;
        assert!(signalled.success());
        let started = Instant::now();
        while started.elapsed() < STARTUP_DEADLINE {
            if let Some(status) = self.child.try_wait()? {
                let log = self.log();
                assert!(
                    status.success(),
                    "graceful shutdown failed ({status}): {log}"
                );
                return Ok(log);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!("server did not stop: {}", self.log()).into())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ignored = self.child.kill();
            let _ignored = self.child.wait();
        }
    }
}

fn cli(root: &Path, args: &[&str], stdin: Option<&str>) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .arg("--data-root")
        .arg(root)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in PROXY_VARIABLES {
        command.env_remove(name);
    }
    let mut child = command.spawn()?;
    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(input.as_bytes())?;
    }
    Ok(child.wait_with_output()?)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Raw HTTP/1.1 POST of an MCP initialize request; returns the status code.
fn http_status(port: u16, host: &str, headers: &[(&str, String)]) -> Result<u16, Box<dyn Error>> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    let mut request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n",
        INITIALIZE_BODY.len()
    );
    for (name, value) in headers {
        request.push_str(name);
        request.push_str(": ");
        request.push_str(value);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(INITIALIZE_BODY);
    stream.write_all(request.as_bytes())?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    let response = text(&response);
    let status = response
        .split_whitespace()
        .nth(1)
        .ok_or("empty HTTP response")?;
    Ok(status.parse()?)
}

fn descriptor_port(descriptor: &serde_json::Value) -> Result<u16, Box<dyn Error>> {
    let url = descriptor["url"].as_str().ok_or("descriptor url")?;
    let port = url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.strip_suffix("/mcp"))
        .ok_or("descriptor url is not loopback /mcp")?;
    Ok(port.parse()?)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one real server journey covers listing, schema, call, errors, gate and shutdown"
)]
fn cli_commands_drive_a_running_server_through_the_loopback_endpoint() -> TestResult {
    let workspace = Workspace::new("local")?;
    let root = workspace.0.join("data");
    let mut server = Server::spawn(&workspace, &root, &[], &[])?;
    let descriptor = server.wait_for_descriptor(&root)?;
    let token = descriptor["token"]
        .as_str()
        .ok_or("descriptor token")?
        .to_owned();
    let cli_port = descriptor_port(&descriptor)?;
    assert_ne!(cli_port, server.port);
    assert_eq!(
        std::fs::metadata(root.join(DESCRIPTOR))?
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    server.wait_for_main_http()?;

    let tools = cli(&root, &["tools"], None)?;
    assert!(tools.status.success(), "{}", text(&tools.stderr));
    let listing = text(&tools.stdout);
    let lines = listing.lines().collect::<Vec<_>>();
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("policy_write\twrite\t"))
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("lab_status\tread\t"))
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("resource_hard_delete\tdestructive\t"))
    );
    for line in &lines {
        let fields = line.split('\t').collect::<Vec<_>>();
        assert_eq!(fields.len(), 3, "malformed listing line {line}");
        assert!(["read", "write", "destructive"].contains(&fields[1]));
        assert!(
            !fields[0].starts_with("upbit_"),
            "private tool listed: {line}"
        );
        assert!(
            !line.contains('{'),
            "listing must not carry schemas: {line}"
        );
    }
    for private in [
        "live_order_control",
        "trading_control",
        "automation_session_write",
    ] {
        assert!(
            !lines
                .iter()
                .any(|line| line.starts_with(&format!("{private}\t"))),
            "{private} listed"
        );
    }

    let schema = cli(&root, &["tool-schema", "policy_write"], None)?;
    assert!(schema.status.success(), "{}", text(&schema.stderr));
    let schema: serde_json::Value = serde_json::from_slice(&schema.stdout)?;
    assert!(schema.is_object());
    assert!(schema.to_string().contains("properties"));
    let hidden = cli(&root, &["tool-schema", "live_order_control"], None)?;
    assert_eq!(hidden.status.code(), Some(1));
    assert!(hidden.stdout.is_empty());

    let status = cli(&root, &["call", "lab_status", "--request", "-"], Some("{}"))?;
    assert_eq!(status.status.code(), Some(0), "{}", text(&status.stderr));
    let status_json: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(status_json["transport"]["auth"], "cli_bearer");
    assert_eq!(
        status_json["scope"]["private_api"],
        "UNAVAILABLE_ON_THIS_EXPOSURE"
    );
    // A back-to-back shell loop over `call` stays inside the CLI request limit.
    for _ in 0..10 {
        let looped = cli(&root, &["call", "lab_status", "--request", "-"], Some("{}"))?;
        assert_eq!(looped.status.code(), Some(0), "{}", text(&looped.stderr));
    }
    std::fs::write(workspace.0.join("empty.json"), b"{}")?;
    let from_file = cli(
        &root,
        &[
            "call",
            "lab_status",
            "--request",
            &workspace.0.join("empty.json").display().to_string(),
        ],
        None,
    )?;
    assert!(from_file.status.success(), "{}", text(&from_file.stderr));

    let invalid = cli(
        &root,
        &["call", "policy_query", "--request", "-"],
        Some(r#"{"action":"not_an_action"}"#),
    )?;
    assert_eq!(invalid.status.code(), Some(1));
    assert!(invalid.stdout.is_empty(), "{}", text(&invalid.stdout));
    assert!(text(&invalid.stderr).contains("policy_query"));

    let automation = cli(
        &root,
        &["call", "decision_analysis_query", "--request", "-"],
        Some(
            r#"{"action":"overview","population":{"source":{"family":"automation","session_id":"cli-e2e"},"period":{"start":"2026-10-01T00:00:00Z","end":"2026-11-01T00:00:00Z"}}}"#,
        ),
    )?;
    assert_eq!(automation.status.code(), Some(1));
    assert!(automation.stdout.is_empty());
    assert!(
        text(&automation.stderr).contains("explicitly scoped OAuth trading grant"),
        "{}",
        text(&automation.stderr)
    );

    let private = cli(
        &root,
        &["call", "live_order_control", "--request", "-"],
        Some("{}"),
    )?;
    assert_eq!(private.status.code(), Some(1));
    assert!(private.stdout.is_empty());

    let host = format!("127.0.0.1:{cli_port}");
    let bearer = format!("Bearer {token}");
    assert_eq!(http_status(cli_port, &host, &[])?, 401);
    assert_eq!(
        http_status(
            cli_port,
            &host,
            &[("Authorization", format!("Bearer {}", "0".repeat(64)))]
        )?,
        401
    );
    assert_eq!(
        http_status(
            cli_port,
            &host,
            &[
                ("Authorization", bearer.clone()),
                ("Origin", format!("http://127.0.0.1:{cli_port}")),
            ],
        )?,
        403
    );
    assert_eq!(
        http_status(
            cli_port,
            &format!("evil.example:{cli_port}"),
            &[("Authorization", bearer.clone())]
        )?,
        403
    );
    assert_eq!(
        http_status(
            cli_port,
            &format!("127.0.0.1:{}", server.port),
            &[("Authorization", bearer.clone())]
        )?,
        403
    );
    assert_eq!(
        http_status(cli_port, &host, &[("Authorization", bearer)])?,
        200
    );

    for output in [&tools, &status, &invalid, &automation, &private] {
        assert!(!text(&output.stdout).contains(&token));
        assert!(!text(&output.stderr).contains(&token));
    }

    let log = server.stop_gracefully("-TERM")?;
    assert!(!log.contains(&token), "server log contains the CLI token");
    assert!(
        !root.join(DESCRIPTOR).exists(),
        "descriptor survived shutdown"
    );

    let stopped = cli(&root, &["tools"], None)?;
    assert_eq!(stopped.status.code(), Some(1));
    assert!(stopped.stdout.is_empty());
    let message = text(&stopped.stderr);
    assert!(
        message.contains("no running spot-lab server owns data root"),
        "{message}"
    );
    assert!(
        message.contains("spot-lab mcp-serve --data-root"),
        "{message}"
    );
    assert_eq!(message.trim().lines().count(), 1, "{message}");
    Ok(())
}

#[test]
fn stale_or_missing_endpoint_reports_one_line_without_touching_storage() -> TestResult {
    let workspace = Workspace::new("stale")?;
    let root = workspace.0.join("data");
    std::fs::create_dir_all(&root)?;

    let missing = cli(&root, &["call", "lab_status", "--request", "-"], Some("{}"))?;
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    let message = text(&missing.stderr);
    assert!(message.contains(&root.display().to_string()), "{message}");
    assert!(
        message.contains("spot-lab mcp-serve --data-root"),
        "{message}"
    );
    assert_eq!(message.trim().lines().count(), 1, "{message}");

    let closed_port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let token = "c".repeat(64);
    let descriptor = root.join(DESCRIPTOR);
    std::fs::write(
        &descriptor,
        serde_json::to_vec(&serde_json::json!({
            "schema_version": "spot-lab-cli-endpoint-v1",
            "url": format!("http://127.0.0.1:{closed_port}/mcp"),
            "token": token,
            "pid": 1,
        }))?,
    )?;
    std::fs::set_permissions(&descriptor, std::fs::Permissions::from_mode(0o600))?;
    let stale = cli(&root, &["tools"], None)?;
    assert_eq!(stale.status.code(), Some(1));
    assert!(stale.stdout.is_empty());
    let message = text(&stale.stderr);
    assert!(
        message.contains("no running spot-lab server owns data root"),
        "{message}"
    );
    assert!(message.contains("stale"), "{message}");
    assert!(!message.contains(&token), "{message}");
    assert_eq!(message.trim().lines().count(), 1, "{message}");

    // Neither command opened storage or took the owner lock.
    let entries = std::fs::read_dir(&root)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(entries, [std::ffi::OsString::from(DESCRIPTOR)]);
    Ok(())
}

#[test]
fn oauth_server_keeps_main_mcp_protected_while_cli_endpoint_uses_its_file_token() -> TestResult {
    let workspace = Workspace::new("oauth")?;
    let root = workspace.0.join("data");
    let mut server = Server::spawn(
        &workspace,
        &root,
        &[
            "--oauth",
            "--public-url",
            "https://cli-endpoint.invalid",
            "--allow-host",
            "cli-endpoint.invalid",
        ],
        &[("SPOT_LAB_OAUTH_OWNER_CODE", "owner-code-1234567890")],
    )?;
    let descriptor = server.wait_for_descriptor(&root)?;
    let token = descriptor["token"]
        .as_str()
        .ok_or("descriptor token")?
        .to_owned();
    server.wait_for_main_http()?;

    let status = cli(&root, &["call", "lab_status", "--request", "-"], Some("{}"))?;
    assert_eq!(status.status.code(), Some(0), "{}", text(&status.stderr));
    let status: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(status["transport"]["auth"], "cli_bearer");

    let main_host = format!("127.0.0.1:{}", server.port);
    assert_eq!(http_status(server.port, &main_host, &[])?, 401);
    // The CLI token is not an OAuth credential on the main port.
    assert_eq!(
        http_status(
            server.port,
            &main_host,
            &[("Authorization", format!("Bearer {token}"))]
        )?,
        401
    );

    let log = server.stop_gracefully("-INT")?;
    assert!(!log.contains(&token));
    assert!(!root.join(DESCRIPTOR).exists());
    Ok(())
}

#[test]
fn public_no_auth_server_never_publishes_a_cli_endpoint() -> TestResult {
    let workspace = Workspace::new("public")?;
    let root = workspace.0.join("public-root");
    let mut server = Server::spawn(&workspace, &root, &["--public-no-auth"], &[])?;
    server.wait_for_main_http()?;
    assert!(!root.join(DESCRIPTOR).exists());
    let tools = cli(&root, &["tools"], None)?;
    assert_eq!(tools.status.code(), Some(1));
    assert!(text(&tools.stderr).contains("no running spot-lab server owns data root"));
    server.stop_gracefully("-TERM")?;
    Ok(())
}
