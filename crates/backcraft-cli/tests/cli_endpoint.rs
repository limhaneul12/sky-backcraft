//! End-to-end contract for the loopback CLI endpoint: a real `mcp-serve` process
//! on a temporary data root driven by the built `backcraft` thin-client commands.

use std::error::Error;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type TestResult = Result<(), Box<dyn Error>>;

/// The binary under test: the production build `cargo xtask test` passes in
/// `BACKCRAFT_E2E_BINARY`, else the one Cargo built for this test run (which has
/// the dev-dependency `test-support` features unified in).
fn bin() -> std::ffi::OsString {
    std::env::var_os(E2E_BINARY_ENV).unwrap_or_else(|| env!("CARGO_BIN_EXE_backcraft").into())
}

const E2E_BINARY_ENV: &str = "BACKCRAFT_E2E_BINARY";

/// A test that asserts a production refusal (authentication, origin and host
/// gates, private tools, a stale endpoint) calls this first. A refusal seen in
/// the feature-unified test build may come from a test seam, so such a test
/// refuses to run without the production binary.
///
/// # Panics
///
/// When `BACKCRAFT_E2E_BINARY` is unset.
fn require_production_binary() {
    assert!(
        std::env::var_os(E2E_BINARY_ENV).is_some(),
        "{E2E_BINARY_ENV} is unset: this test asserts a production refusal and must run \
         against the production binary; run it through `cargo xtask test`"
    );
}
const DESCRIPTOR: &str = ".cli-endpoint.json";
static SERVER_SEQUENCE: AtomicU64 = AtomicU64::new(0);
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
const DATA_ROOT_ENV: &str = "BACKCRAFT_DATA_ROOT";
/// `HOME` for thin-client children, so the desktop-root fallback never reaches
/// the real `~/Library/Application Support/Sky Backcraft/research`.
const ISOLATED_HOME: &str = "/nonexistent/backcraft-cli-test-home";
/// Authoring/maintenance tools that only the desktop and CLI lanes serve.
const CLI_ONLY_TOOLS: [&str; 12] = [
    "collection_schedule",
    "daily_debrief_receipt",
    "paper_review_query",
    "paper_session_write",
    "plan_backtest",
    "policy_write",
    "portfolio_backtest",
    "preflight_backtest",
    "research_suite",
    "resource_delete_preview",
    "resource_hard_delete",
    "storage_maintenance",
];
const INITIALIZE_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"cli-endpoint-e2e","version":"0"}}}"#;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "backcraft-cli-e2e-{label}-{}-{}-{nonce}",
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
        let log = workspace.0.join(format!(
            "server-{}.log",
            SERVER_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut command = Command::new(bin());
        command
            .current_dir(&workspace.0)
            .arg("mcp-serve")
            .arg("--data-root")
            .arg(root)
            // The server binds a port the system assigns and reports it in
            // its `mcp_listening` startup event.
            .args(["--port", "0"])
            .args(extra)
            .env_remove("SERVICE_DESKTOP_ACCESS_TOKEN")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log)?);
        for name in PROXY_VARIABLES {
            command.env_remove(name);
        }
        command.envs(env.iter().copied());
        let mut server = Self {
            child: command.spawn()?,
            port: 0,
            log,
        };
        server.port = server.wait_for_listening_port()?;
        Ok(server)
    }

    /// The port from the server's `mcp_listening` startup event.
    fn wait_for_listening_port(&mut self) -> Result<u16, Box<dyn Error>> {
        let started = Instant::now();
        while started.elapsed() < STARTUP_DEADLINE {
            self.ensure_running()?;
            let port = self
                .log()
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .find(|event| event["event"] == "mcp_listening")
                .and_then(|event| event["port"].as_u64());
            if let Some(port) = port {
                return Ok(u16::try_from(port)?);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(format!("no mcp_listening event: {}", self.log()).into())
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
    let mut command = cli_command(args, &[]);
    command.arg("--data-root").arg(root);
    run_cli(command, stdin)
}

/// Thin-client command with proxy variables and `BACKCRAFT_DATA_ROOT` cleared and
/// `HOME` isolated, then `env` applied; no `--data-root` is added.
fn cli_command(args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut command = Command::new(bin());
    command
        .args(args)
        .env_remove(DATA_ROOT_ENV)
        .env("HOME", ISOLATED_HOME);
    for name in PROXY_VARIABLES {
        command.env_remove(name);
    }
    command.envs(env.iter().copied());
    command
}

fn run_cli(mut command: Command, stdin: Option<&str>) -> Result<Output, Box<dyn Error>> {
    command
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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
    Ok(http_post(port, host, headers, INITIALIZE_BODY)?.0)
}

/// Raw HTTP/1.1 POST to `/mcp`; returns the status and the de-chunked body.
fn http_post(
    port: u16,
    host: &str,
    headers: &[(&str, String)],
    body: &str,
) -> Result<(u16, String), Box<dyn Error>> {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    let mut request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-06-18\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(name);
        request.push_str(": ");
        request.push_str(value);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes())?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;
    let response = text(&response);
    let status = response
        .split_whitespace()
        .nth(1)
        .ok_or("empty HTTP response")?
        .parse()?;
    let (head, payload) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    let chunked = head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked");
    Ok((
        status,
        if chunked {
            dechunk(payload)?
        } else {
            payload.to_owned()
        },
    ))
}

fn dechunk(mut payload: &str) -> Result<String, Box<dyn Error>> {
    let mut body = String::new();
    loop {
        let (size, rest) = payload.split_once("\r\n").ok_or("truncated chunk header")?;
        let size = usize::from_str_radix(size.trim(), 16)?;
        if size == 0 {
            return Ok(body);
        }
        body.push_str(rest.get(..size).ok_or("truncated chunk")?);
        payload = rest.get(size + 2..).ok_or("truncated chunk trailer")?;
    }
}

/// Names in a raw `tools/list` JSON-RPC response body.
fn listed_names(body: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let listed: serde_json::Value = serde_json::from_str(body)?;
    Ok(listed["result"]["tools"]
        .as_array()
        .ok_or("tools/list result")?
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect())
}

/// Exactly one line of JSON on a stream (the compact default output).
fn single_json_line(bytes: &[u8]) -> Result<serde_json::Value, Box<dyn Error>> {
    let output = text(bytes);
    assert!(output.ends_with('\n'), "output must end with a newline");
    assert_eq!(
        output.trim_end().lines().count(),
        1,
        "not one line: {output}"
    );
    Ok(serde_json::from_str(&output)?)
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
    require_production_binary();
    let workspace = Workspace::new("local")?;
    // Like the desktop's `~/Library/Application Support/Sky Backcraft/research`.
    std::fs::create_dir_all(workspace.0.join("Sky Backcraft"))?;
    let root = workspace.0.join("Sky Backcraft").join("research");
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
            ![
                "automation_adoption_write",
                "automation_capital_write",
                "automation_session_query",
                "automation_session_write",
                "live_order_control",
                "live_status",
                "portfolio_overview",
                "realtime_status",
                "trading_control",
                "upbit_account_balances",
                "upbit_order_chance",
                "upbit_order_get",
                "upbit_order_reconcile",
                "upbit_orders_closed",
                "upbit_orders_open",
            ]
            .contains(&fields[0]),
            "private tool listed: {line}"
        );
        assert!(
            !line.contains('{'),
            "listing must not carry schemas: {line}"
        );
    }
    for moved in CLI_ONLY_TOOLS {
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with(&format!("{moved}\t"))),
            "CLI listing omitted {moved}"
        );
    }

    let schema_output = cli(&root, &["tool-schema", "policy_write"], None)?;
    assert!(
        schema_output.status.success(),
        "{}",
        text(&schema_output.stderr)
    );
    let schema = single_json_line(&schema_output.stdout)?;
    assert!(schema.is_object());
    assert!(schema.to_string().contains("properties"));
    let pretty = cli(&root, &["tool-schema", "policy_write", "--pretty"], None)?;
    assert!(pretty.status.success(), "{}", text(&pretty.stderr));
    assert!(text(&pretty.stdout).lines().count() > 1);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&pretty.stdout)?,
        schema
    );
    let create = cli(
        &root,
        &["tool-schema", "policy_write", "--action", "create"],
        None,
    )?;
    assert!(create.status.success(), "{}", text(&create.stderr));
    let create_schema = single_json_line(&create.stdout)?;
    assert_eq!(create_schema["oneOf"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        create_schema["oneOf"][0]["properties"]["action"]["const"],
        "create"
    );
    assert!(create.stdout.len() < schema_output.stdout.len());
    let unknown_action = cli(
        &root,
        &["tool-schema", "policy_write", "--action", "not_an_action"],
        None,
    )?;
    assert_eq!(unknown_action.status.code(), Some(1));
    assert!(unknown_action.stdout.is_empty());
    let message = text(&unknown_action.stderr);
    assert!(message.contains("its actions are: "), "{message}");
    assert!(message.contains("create"), "{message}");
    let hidden = cli(&root, &["tool-schema", "live_order_control"], None)?;
    assert_eq!(hidden.status.code(), Some(1));
    assert!(hidden.stdout.is_empty());

    let status = cli(&root, &["call", "lab_status", "--request", "-"], Some("{}"))?;
    assert_eq!(status.status.code(), Some(0), "{}", text(&status.stderr));
    let status_json = single_json_line(&status.stdout)?;
    assert_eq!(status_json["transport"]["auth"], "cli_bearer");
    assert_eq!(status_json["cli_only_tools"], serde_json::json!([]));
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
    let refusal = single_json_line(&invalid.stderr)?;
    assert_eq!(refusal["tool"], "policy_query", "{refusal}");
    assert_eq!(refusal["code"], -32602, "{refusal}");
    assert!(refusal["error"].is_string(), "{refusal}");
    assert_eq!(refusal["hint"]["error_code"], "CONTRACT_PARSE", "{refusal}");

    // A moved authoring tool runs end to end through the CLI lane.
    let created = cli(
        &root,
        &["call", "policy_write", "--request", "-"],
        Some(
            r#"{"action":"create","request_id":"cli-e2e-policy","definition":{"schema_version":"1.0","name":"CLI e2e policy","description":"loopback CLI authoring","program":{"kind":"RULES","program":{"indicators":[],"states":[],"rules":[],"fallback":{"kind":"WEIGHT","value":{"op":"CONSTANT","value":1.0}},"signal_expiry":{"kind":"END_OF_RANGE"}}}}}"#,
        ),
    )?;
    assert_eq!(created.status.code(), Some(0), "{}", text(&created.stderr));
    let created = single_json_line(&created.stdout)?;
    assert!(
        created["snapshot"]["reference"]["policy_id"].is_string(),
        "{created}"
    );

    // The main Local MCP lane neither lists nor routes the authoring tools and
    // tells clients where they went.
    let main_host = format!("127.0.0.1:{}", server.port);
    let (initialized_status, initialized) =
        http_post(server.port, &main_host, &[], INITIALIZE_BODY)?;
    assert_eq!(initialized_status, 200);
    let initialized: serde_json::Value = serde_json::from_str(&initialized)?;
    let instructions = initialized["result"]["instructions"]
        .as_str()
        .unwrap_or_default();
    assert!(
        instructions.contains("backcraft call <tool> --request <file>"),
        "{instructions}"
    );
    let (listed_status, listed) = http_post(
        server.port,
        &main_host,
        &[],
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    )?;
    assert_eq!(listed_status, 200);
    eprintln!("main Local tools/list body bytes: {}", listed.len());
    let main_names = listed_names(&listed)?;
    // Local `/mcp` serves only `realtime_status`; `lab_status` ran above on the CLI lane.
    assert_eq!(main_names, ["realtime_status"]);
    let (_, routed) = http_post(
        server.port,
        &main_host,
        &[],
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"policy_write","arguments":{}}}"#,
    )?;
    assert!(routed.contains("tool not found"), "{routed}");

    // The data root may come from BACKCRAFT_DATA_ROOT; --data-root still wins and
    // an empty value falls back to `data` (absent in this working directory).
    let root_text = root.display().to_string();
    let mut from_env = cli_command(&["tools"], &[(DATA_ROOT_ENV, &root_text)]);
    from_env.current_dir(&workspace.0);
    let from_env = run_cli(from_env, None)?;
    assert!(from_env.status.success(), "{}", text(&from_env.stderr));
    assert_eq!(from_env.stdout, tools.stdout);
    let elsewhere = workspace.0.join("elsewhere").display().to_string();
    let mut flag_wins = cli_command(&["tools"], &[(DATA_ROOT_ENV, &elsewhere)]);
    flag_wins
        .current_dir(&workspace.0)
        .arg("--data-root")
        .arg(&root);
    let flag_wins = run_cli(flag_wins, None)?;
    assert!(flag_wins.status.success(), "{}", text(&flag_wins.stderr));
    let mut empty_env = cli_command(&["tools"], &[(DATA_ROOT_ENV, "")]);
    empty_env.current_dir(&workspace.0);
    let empty_env = run_cli(empty_env, None)?;
    assert_eq!(empty_env.status.code(), Some(1));
    assert!(
        text(&empty_env.stderr).contains("owns data root data"),
        "{}",
        text(&empty_env.stderr)
    );

    // A proxy in the environment never receives the request or the token:
    // `NO_PROXY=*` does not exempt an IP host in the pinned matcher, so the
    // client refuses; an exact loopback exemption goes direct.
    let proxy = std::net::TcpListener::bind("127.0.0.1:0")?;
    proxy.set_nonblocking(true)?;
    let proxy_url = format!("http://{}", proxy.local_addr()?);
    for variable in ["HTTP_PROXY", "ALL_PROXY"] {
        let mut proxied = cli_command(&["tools"], &[(variable, &proxy_url), ("NO_PROXY", "*")]);
        proxied.arg("--data-root").arg(&root);
        let proxied = run_cli(proxied, None)?;
        assert_eq!(proxied.status.code(), Some(1), "{variable}");
        assert!(proxied.stdout.is_empty());
        assert!(
            text(&proxied.stderr).contains("NO_PROXY"),
            "{}",
            text(&proxied.stderr)
        );
    }
    let mut exempt = cli_command(
        &["tools"],
        &[("HTTP_PROXY", &proxy_url), ("NO_PROXY", "127.0.0.1")],
    );
    exempt.arg("--data-root").arg(&root);
    let exempt = run_cli(exempt, None)?;
    assert!(exempt.status.success(), "{}", text(&exempt.stderr));
    assert!(
        matches!(proxy.accept(), Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock),
        "the proxy listener received a connection"
    );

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
        text(&automation.stderr).contains("local trading bearer token"),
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
    // Gate rejections are not logged per request (as on the desktop gate).
    assert!(!log.contains("cli_request_rejected"), "{log}");
    assert!(
        !root.join(DESCRIPTOR).exists(),
        "descriptor survived shutdown"
    );

    let stopped = cli(&root, &["tools"], None)?;
    assert_eq!(stopped.status.code(), Some(1));
    assert!(stopped.stdout.is_empty());
    let message = text(&stopped.stderr);
    assert!(
        message.contains("no running backcraft server owns data root"),
        "{message}"
    );
    assert!(
        message.contains("backcraft mcp-serve --data-root"),
        "{message}"
    );
    assert_eq!(message.trim().lines().count(), 1, "{message}");
    Ok(())
}

#[test]
fn stale_or_missing_endpoint_reports_one_line_without_touching_storage() -> TestResult {
    require_production_binary();
    let workspace = Workspace::new("stale")?;
    let root = workspace.0.join("data");
    std::fs::create_dir_all(&root)?;

    let missing = cli(&root, &["call", "lab_status", "--request", "-"], Some("{}"))?;
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    let message = text(&missing.stderr);
    assert!(message.contains(&root.display().to_string()), "{message}");
    assert!(
        message.contains("backcraft mcp-serve --data-root"),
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
        message.contains("no running backcraft server owns data root"),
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
#[expect(
    clippy::too_many_lines,
    reason = "single real-process E2E verifies .mcp-endpoint.json permissions, read/control stdio roles, and Desktop-only live_order_control enable"
)]
fn local_trading_mcp_endpoint_and_stdio_bridge_enforce_roles_and_desktop_only_live_enable()
-> TestResult {
    require_production_binary();
    let workspace = Workspace::new("local-trading-mcp")?;
    let root = workspace.0.join("data");
    let mut server = Server::spawn(
        &workspace,
        &root,
        &["--trading-mcp", "--live-order-control"],
        &[
            ("SERVICE_UPBIT_PRIVATE_ACCESS_KEY", &"a".repeat(32)),
            ("SERVICE_UPBIT_PRIVATE_SECRET_KEY", &"b".repeat(32)),
        ],
    )?;
    let cli_descriptor = server.wait_for_descriptor(&root)?;
    let cli_token = cli_descriptor["token"]
        .as_str()
        .ok_or("cli descriptor token")?
        .to_owned();
    server.wait_for_main_http()?;

    let mcp_path = root.join(".mcp-endpoint.json");
    let mcp_mode = std::fs::symlink_metadata(&mcp_path)?.permissions().mode() & 0o777;
    assert_eq!(mcp_mode, 0o600, ".mcp-endpoint.json must be 0600");
    let mcp_descriptor: serde_json::Value = serde_json::from_slice(&std::fs::read(&mcp_path)?)?;
    assert_eq!(
        mcp_descriptor["schema_version"],
        "backcraft-mcp-endpoint-v1"
    );
    assert_eq!(
        mcp_descriptor["url"],
        format!("http://127.0.0.1:{}/mcp", server.port)
    );
    let read_token = mcp_descriptor["read_token"]
        .as_str()
        .ok_or("read_token")?
        .to_owned();
    let control_token = mcp_descriptor["control_token"]
        .as_str()
        .ok_or("control_token")?
        .to_owned();
    assert_ne!(read_token, control_token);

    let status = cli(&root, &["call", "lab_status", "--request", "-"], Some("{}"))?;
    assert_eq!(status.status.code(), Some(0), "{}", text(&status.stderr));
    let status: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    assert_eq!(status["transport"]["auth"], "cli_bearer");

    let main_host = format!("127.0.0.1:{}", server.port);
    assert_eq!(http_status(server.port, &main_host, &[])?, 401);
    // The CLI token is not accepted on the local trading MCP lane.
    assert_eq!(
        http_status(
            server.port,
            &main_host,
            &[("Authorization", format!("Bearer {cli_token}"))]
        )?,
        401
    );

    let run_stdio = |role: &str,
                     frames: &[serde_json::Value]|
     -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
        let mut input = String::new();
        for frame in frames {
            input.push_str(&serde_json::to_string(frame)?);
            input.push('\n');
        }
        let output = cli(&root, &["mcp-stdio", "--role", role], Some(&input))?;
        assert_eq!(
            output.status.code(),
            Some(0),
            "mcp-stdio --role {role} failed: {}",
            text(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "mcp-stdio must emit nothing on stderr: {}",
            text(&output.stderr)
        );
        let mut responses = Vec::new();
        for line in text(&output.stdout).lines() {
            if !line.trim().is_empty() {
                responses.push(serde_json::from_str::<serde_json::Value>(line)?);
            }
        }
        Ok(responses)
    };

    let init_frame = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "cli-e2e-test", "version": "1.0" }
        }
    });
    let initialized_notification = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });

    // 1. Read role: reads succeed, control mutations fail with INSUFFICIENT_ROLE.
    let read_responses = run_stdio(
        "read",
        &[
            init_frame.clone(),
            initialized_notification.clone(),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "realtime_status", "arguments": {} }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                "params": { "name": "live_order_control", "arguments": { "action": "status" } }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {
                    "name": "trading_control",
                    "arguments": { "action": "pause", "request_id": "stdio-read-pause", "expected_sequence": 0 }
                }
            }),
        ],
    )?;
    assert_eq!(
        read_responses.len(),
        5,
        "notification yields no stdout line"
    );
    let listed_tools = read_responses[1]["result"]["tools"]
        .as_array()
        .ok_or("tools/list array")?;
    assert_eq!(listed_tools.len(), 14);
    let rt_json: serde_json::Value = serde_json::from_str(
        read_responses[2]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("rt text")?,
    )?;
    assert_eq!(rt_json["caller"]["auth"], "local_bearer");
    assert_eq!(rt_json["caller"]["private_api"], "LOCAL_TRADING_READ");
    let gate_json: serde_json::Value = serde_json::from_str(
        read_responses[3]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("gate text")?,
    )?;
    assert_eq!(gate_json["live_order_control_available"], true);
    assert_eq!(gate_json["live_trading_enabled"], false);
    assert_eq!(read_responses[4]["result"]["isError"], true);
    assert!(
        read_responses[4]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("INSUFFICIENT_ROLE")
    );

    // 2. Control role: live_order_control(enable) is refused as Desktop-only;
    //    disable and emergency_stop succeed.
    let control_responses = run_stdio(
        "control",
        &[
            init_frame,
            initialized_notification,
            serde_json::json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": { "name": "realtime_status", "arguments": {} }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {
                    "name": "live_order_control",
                    "arguments": {
                        "action": "enable",
                        "request_id": "stdio-control-enable-denied",
                        "expected_sequence": gate_json["sequence"],
                        "expected_epoch": gate_json["boot_epoch"],
                        "confirmation": "ENABLE_LIVE_ORDER_SENDING"
                    }
                }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": {
                    "name": "live_order_control",
                    "arguments": {
                        "action": "disable",
                        "request_id": "stdio-control-disable",
                        "expected_sequence": gate_json["sequence"],
                        "expected_epoch": gate_json["boot_epoch"]
                    }
                }
            }),
            serde_json::json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": {
                    "name": "trading_control",
                    "arguments": {
                        "action": "emergency_stop",
                        "request_id": "stdio-control-estop",
                        "expected_sequence": 0
                    }
                }
            }),
        ],
    )?;
    assert_eq!(control_responses.len(), 5);
    let ctrl_rt: serde_json::Value = serde_json::from_str(
        control_responses[1]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("ctrl rt text")?,
    )?;
    assert_eq!(
        ctrl_rt["caller"]["private_api"],
        "LOCAL_TRADING_READ_AND_CONTROL"
    );
    assert_eq!(control_responses[2]["result"]["isError"], true);
    assert!(
        control_responses[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("requires the owner on the Desktop app")
    );
    assert_ne!(control_responses[3]["result"]["isError"], true);
    let disabled_json: serde_json::Value = serde_json::from_str(
        control_responses[3]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("disable text")?,
    )?;
    assert_eq!(disabled_json["live_trading_enabled"], false);
    assert_ne!(control_responses[4]["result"]["isError"], true);
    let estop_json: serde_json::Value = serde_json::from_str(
        control_responses[4]["result"]["content"][0]["text"]
            .as_str()
            .ok_or("estop text")?,
    )?;
    assert_eq!(estop_json["state"], "EMERGENCY_STOP_ACTIVE");

    let log = server.stop_gracefully("-INT")?;
    assert!(!log.contains(&cli_token));
    assert!(!log.contains(&read_token));
    assert!(!log.contains(&control_token));
    assert!(!root.join(DESCRIPTOR).exists());
    assert!(!mcp_path.exists());
    Ok(())
}

/// Output written after the reader closed (`backcraft tools | head`) ends the
/// command with status 0 and nothing on stderr.
#[test]
fn closed_output_reader_is_a_silent_normal_end() -> TestResult {
    let workspace = Workspace::new("pipe")?;
    let root = workspace.0.join("data");
    let mut server = Server::spawn(&workspace, &root, &[], &[])?;
    server.wait_for_descriptor(&root)?;
    server.wait_for_main_http()?;
    for (args, stdin) in [
        (vec!["tools"], None),
        (vec!["tool-schema", "policy_write", "--pretty"], None),
        (vec!["call", "lab_status", "--request", "-"], Some("{}")),
    ] {
        let mut command = cli_command(&args, &[]);
        command
            .arg("--data-root")
            .arg(&root)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        // Close the read end before the command can write its output.
        drop(child.stdout.take());
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input.as_bytes())?;
        }
        let output = child.wait_with_output()?;
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{args:?}: {}",
            text(&output.stderr)
        );
    }
    server.stop_gracefully("-TERM")?;
    Ok(())
}
