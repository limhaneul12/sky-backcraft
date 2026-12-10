use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

mod source_rules;
mod tracked_paths;

const NORMAL_RULES: &[&str] = &[
    "README.md",
    "00-overview.md",
    "01-boundary.md",
    "02-workspace-crate-rules.md",
    concat!("03-deterministic-state-", "machine-rules.md"),
    "04-ffi-interop-boundary-rules.md",
    "05-error-panic-rules.md",
    "06-testing-verification-rules.md",
    "07-performance-memory-rules.md",
    "08-observability-operations-rules.md",
    "09-module-layout-rules.md",
];

const TYPE_RULES: &[&str] = &[
    "README.md",
    "01-domain-newtype-invariant-rules.md",
    "02-enum-state-sum-type-rules.md",
    "03-option-result-outcome-rules.md",
    "04-trait-generic-bound-rules.md",
    "05-ownership-borrow-lifetime-rules.md",
    concat!("06-smart-pointer-interior-", "mutability-rules.md"),
    concat!("07-send-sync-thread-safety-", "type-rules.md"),
    "08-conversion-parsing-cast-rules.md",
    concat!("09-public-api-type-", "evolution-rules.md"),
    "10-unsafe-type-invariant-rules.md",
];

const ASYNC_RULES: &[&str] = &[
    "README.md",
    "01-execution-model-runtime-rules.md",
    concat!("02-task-ownership-", "structured-concurrency-rules.md"),
    "03-cancellation-timeout-select-rules.md",
    concat!("04-bounded-concurrency-", "backpressure-rules.md"),
    "05-shared-state-lock-channel-rules.md",
    "06-blocking-cpu-parallelism-rules.md",
    "07-send-sync-local-task-rules.md",
    "08-async-error-shutdown-rules.md",
    "09-async-testing-verification-rules.md",
    concat!("10-async-observability-", "performance-rules.md"),
];

#[derive(Clone, Debug, Eq, PartialEq)]
struct ToolchainPolicy {
    channel: Option<String>,
}

impl ToolchainPolicy {
    fn load(root: &Path) -> Result<Self, String> {
        let path = root.join("rust-toolchain.toml");
        if !path.is_file() {
            return Ok(Self { channel: None });
        }
        let manifest = read_toml(&path)?;
        let channel = manifest
            .get("toolchain")
            .and_then(toml::Value::as_table)
            .and_then(|table| table.get("channel"))
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("{} must define [toolchain].channel", path.display()))?;
        Ok(Self {
            channel: Some(channel.to_owned()),
        })
    }

    fn command(&self, program: &str) -> Command {
        match &self.channel {
            Some(channel) => {
                let mut command = Command::new("rustup");
                command.args(["run", channel, program]);
                command
            }
            None => Command::new(program),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum RustVersionPolicy {
    CurrentStable,
    Msrv(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum UnsafePolicy {
    Forbid,
    ApprovedCrates(BTreeSet<String>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HarnessPolicyOrigin {
    PortableBaseline,
    PrivateHarness,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HarnessPolicy {
    origin: HarnessPolicyOrigin,
    rust_version: RustVersionPolicy,
    supply_chain: bool,
    unsafe_policy: UnsafePolicy,
}

impl HarnessPolicy {
    fn load(root: &Path) -> Result<Self, String> {
        let agents = root.join(".agents");
        match fs::metadata(&agents) {
            Ok(metadata) if !metadata.is_dir() => {
                return Err(format!("{} must be a directory", agents.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    origin: HarnessPolicyOrigin::PortableBaseline,
                    rust_version: RustVersionPolicy::CurrentStable,
                    supply_chain: false,
                    unsafe_policy: UnsafePolicy::Forbid,
                });
            }
            Err(error) => {
                return Err(format!(
                    "failed to inspect private harness bundle {}: {error}",
                    agents.display()
                ));
            }
        }

        let config = read_toml(&harness_root(root).join("HARNESS.toml"))?;
        let toolchain = required_table(&config, "toolchain")?;
        let rust_version = match required_str(toolchain, "policy")? {
            "current-stable" => RustVersionPolicy::CurrentStable,
            "msrv" => RustVersionPolicy::Msrv(required_str(toolchain, "msrv")?.to_owned()),
            other => return Err(format!("unsupported toolchain.policy: {other}")),
        };

        let verification = required_table(&config, "verification")?;
        let supply_chain = required_bool(verification, "supply_chain")?;

        let unsafe_table = required_table(&config, "unsafe")?;
        let unsafe_policy = match required_str(unsafe_table, "mode")? {
            "forbid" => UnsafePolicy::Forbid,
            "approved-crates" => {
                let values = unsafe_table
                    .get("approved_crates")
                    .and_then(toml::Value::as_array)
                    .ok_or_else(|| "unsafe.approved_crates must be an array".to_owned())?;
                let crates = values
                    .iter()
                    .map(|value| {
                        value.as_str().map(str::to_owned).ok_or_else(|| {
                            "unsafe.approved_crates entries must be strings".to_owned()
                        })
                    })
                    .collect::<Result<BTreeSet<_>, _>>()?;
                if crates.is_empty() {
                    return Err(
                        "unsafe.mode=approved-crates requires at least one approved crate"
                            .to_owned(),
                    );
                }
                UnsafePolicy::ApprovedCrates(crates)
            }
            other => return Err(format!("unsupported unsafe.mode: {other}")),
        };

        Ok(Self {
            origin: HarnessPolicyOrigin::PrivateHarness,
            rust_version,
            supply_chain,
            unsafe_policy,
        })
    }
}

fn main() {
    let command = std::env::args().nth(1).unwrap_or_else(|| "help".to_owned());
    let result = match command.as_str() {
        "rules" => rules(),
        "fmt" => fmt(),
        "check" => check(),
        "test" => test(),
        "ci" => ci(),
        "deps" => deps(),
        "doctor" => doctor(),
        "extended" => extended(),
        "perf" => perf(),
        "help" | "-h" | "--help" => {
            help();
            Ok(())
        }
        other => Err(format!("unknown xtask command: {other}")),
    };
    if let Err(error) = result {
        eprintln!("xtask: {error}");
        std::process::exit(1);
    }
}

fn help() {
    println!("cargo xtask <rules|fmt|check|test|ci|deps|doctor|extended|perf>");
}

fn workspace_root() -> Result<PathBuf, String> {
    let current_dir = std::env::current_dir()
        .map_err(|error| format!("failed to read current directory: {error}"))?;
    for ancestor in current_dir.ancestors() {
        let path = ancestor.join("Cargo.toml");
        if path.is_file() && read_toml(&path)?.get("workspace").is_some() {
            return Ok(ancestor.to_path_buf());
        }
    }
    Err(format!(
        "could not locate workspace root from {}",
        current_dir.display()
    ))
}

fn harness_root(root: &Path) -> PathBuf {
    root.join(".agents").join("rust_dev_harness")
}

fn read_toml(path: &Path) -> Result<toml::Value, String> {
    let source = fs::read_to_string(path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    toml::from_str(&source).map_err(|error| format!("invalid TOML {}: {error}", path.display()))
}

fn required_table<'a>(
    value: &'a toml::Value,
    name: &str,
) -> Result<&'a toml::value::Table, String> {
    value
        .get(name)
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("missing [{name}] table"))
}

fn required_str<'a>(table: &'a toml::value::Table, name: &str) -> Result<&'a str, String> {
    table
        .get(name)
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("missing/non-string field {name}"))
}

fn required_bool(table: &toml::value::Table, name: &str) -> Result<bool, String> {
    table
        .get(name)
        .and_then(toml::Value::as_bool)
        .ok_or_else(|| format!("missing/non-boolean field {name}"))
}

fn require_file(path: &Path) -> Result<(), String> {
    if path.is_file() {
        Ok(())
    } else {
        Err(format!("missing required file: {}", path.display()))
    }
}

fn verify_group(root: &Path, directory: &str, files: &[&str]) -> Result<(), String> {
    let directory = root.join("rules").join(directory);
    for file in files {
        require_file(&directory.join(file))?;
    }
    Ok(())
}

fn tool_version(root: &Path, policy: &ToolchainPolicy, program: &str) -> Result<String, String> {
    let mut command = policy.command(program);
    command.arg("--version").current_dir(root);
    output_line(&mut command, &format!("declared {program} --version"))
}

fn ambient_tool_version(root: &Path, program: &str) -> Result<String, String> {
    let mut command = Command::new(program);
    command.arg("--version").current_dir(root);
    output_line(&mut command, &format!("ambient {program} --version"))
}

fn output_line(command: &mut Command, label: &str) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|error| format!("failed to execute {label}: {error}"))?;
    if !output.status.success() {
        return Err(format!("{label} failed with status {}", output.status));
    }
    String::from_utf8(output.stdout)
        .map(|value| value.trim().to_owned())
        .map_err(|error| format!("{label} returned non-UTF8 output: {error}"))
}

fn verify_declared_toolchain_available(
    root: &Path,
    policy: &ToolchainPolicy,
) -> Result<(), String> {
    if policy.channel.is_some() {
        let _ = tool_version(root, policy, "rustc")?;
        let _ = tool_version(root, policy, "cargo")?;
    }
    Ok(())
}

fn rules() -> Result<(), String> {
    let root = workspace_root()?;
    let harness = harness_root(&root);
    let toolchain = ToolchainPolicy::load(&root)?;
    let policy = HarnessPolicy::load(&root)?;

    if policy.origin == HarnessPolicyOrigin::PrivateHarness {
        for required in [
            "PROJECT_PROFILE.md",
            "HARNESS.toml",
            "rules/README.md",
            "skills/rust-engineering/SKILL.md",
        ] {
            require_file(&harness.join(required))?;
        }
        verify_group(&harness, "normal_dev_rules", NORMAL_RULES)?;
        verify_group(&harness, "type_dev_rules", TYPE_RULES)?;
        verify_group(&harness, "async_dev_rules", ASYNC_RULES)?;
    } else {
        println!("xtask rules: private harness absent; using portable baseline");
    }
    verify_declared_toolchain_available(&root, &toolchain)?;
    verify_cargo_baseline(&root, &policy)?;
    let metadata = cargo_metadata(&root, &toolchain)?;
    let packages = metadata_packages(&metadata)?;
    verify_workspace_members(packages, &policy)?;
    let source_roots = member_roots(packages)?;
    source_rules::verify_bounded_channels(&root, &source_roots)?;
    source_rules::verify_trusted_coverage_callers(&root, &source_roots)?;
    tracked_paths::verify_tracked_paths(&root)?;
    println!("xtask rules: PASS");
    Ok(())
}

fn lint_level<'a>(table: &'a toml::value::Table, name: &str) -> Option<&'a str> {
    match table.get(name)? {
        toml::Value::String(value) => Some(value.as_str()),
        toml::Value::Table(value) => value.get("level").and_then(toml::Value::as_str),
        _ => None,
    }
}

fn verify_cargo_baseline(root: &Path, policy: &HarnessPolicy) -> Result<(), String> {
    let manifest = read_toml(&root.join("Cargo.toml"))?;
    let workspace = required_table(&manifest, "workspace")?;
    if workspace.get("resolver").and_then(toml::Value::as_str) != Some("3") {
        return Err("workspace.resolver must be \"3\"".to_owned());
    }
    let package = workspace
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| "root Cargo.toml must define [workspace.package]".to_owned())?;
    if package.get("edition").and_then(toml::Value::as_str) != Some("2024") {
        return Err("workspace.package.edition must be \"2024\"".to_owned());
    }
    if let RustVersionPolicy::Msrv(expected) = &policy.rust_version {
        let actual = package
            .get("rust-version")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| {
                "toolchain.policy=msrv requires workspace.package.rust-version".to_owned()
            })?;
        if actual != expected {
            return Err(format!(
                "MSRV mismatch: HARNESS.toml={expected:?}, Cargo.toml={actual:?}"
            ));
        }
    }

    let lints = workspace
        .get("lints")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| "root Cargo.toml must define [workspace.lints]".to_owned())?;
    let rust = lints
        .get("rust")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| "root Cargo.toml must define [workspace.lints.rust]".to_owned())?;
    if lint_level(rust, "warnings") != Some("deny") {
        return Err("workspace rust warnings must be deny".to_owned());
    }
    if lint_level(rust, "unsafe_code") != Some("forbid") {
        return Err("workspace unsafe_code must be forbid for safe members".to_owned());
    }
    let clippy = lints
        .get("clippy")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| "root Cargo.toml must define [workspace.lints.clippy]".to_owned())?;
    if lint_level(clippy, "all") != Some("deny") {
        return Err("workspace Clippy all group must be deny".to_owned());
    }
    Ok(())
}

fn cargo_metadata(root: &Path, policy: &ToolchainPolicy) -> Result<serde_json::Value, String> {
    let mut command = policy.command("cargo");
    command
        .args(["metadata", "--locked", "--format-version", "1", "--no-deps"])
        .current_dir(root);
    let output = command
        .output()
        .map_err(|error| format!("failed to run cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed with status {}",
            output.status
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("cargo metadata returned invalid JSON: {error}"))
}

fn metadata_packages(metadata: &serde_json::Value) -> Result<&[serde_json::Value], String> {
    metadata
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| "cargo metadata has no packages array".to_owned())
}

fn package_str<'a>(package: &'a serde_json::Value, field: &str) -> Result<&'a str, String> {
    package
        .get(field)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("cargo metadata package missing {field}"))
}

/// Source roots of the workspace members: each package's manifest directory.
fn member_roots(packages: &[serde_json::Value]) -> Result<Vec<PathBuf>, String> {
    packages
        .iter()
        .map(|package| {
            let manifest_path = package_str(package, "manifest_path")?;
            Path::new(manifest_path)
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("manifest path has no directory: {manifest_path}"))
        })
        .collect()
}

/// normal 02: current code uses Rust Edition 2024; the project profile records
/// no compatibility exception, so every member must resolve to it.
fn verify_member_edition(package: &serde_json::Value) -> Result<(), String> {
    let name = package_str(package, "name")?;
    let edition = package_str(package, "edition")?;
    if edition == "2024" {
        Ok(())
    } else {
        Err(format!(
            "workspace member {name:?} uses edition {edition:?}; normal 02 requires \"2024\""
        ))
    }
}

fn verify_workspace_members(
    packages: &[serde_json::Value],
    policy: &HarnessPolicy,
) -> Result<(), String> {
    let expected_approved = match &policy.unsafe_policy {
        UnsafePolicy::Forbid => BTreeSet::new(),
        UnsafePolicy::ApprovedCrates(crates) => crates.clone(),
    };
    let mut seen_approved = BTreeSet::new();

    for package in packages {
        verify_member_edition(package)?;
        let name = package_str(package, "name")?;
        let manifest_path = package_str(package, "manifest_path")?;
        let manifest = read_toml(Path::new(manifest_path))?;

        if expected_approved.contains(name) {
            verify_approved_unsafe_crate(name, &manifest)?;
            seen_approved.insert(name.to_owned());
            continue;
        }

        let inherited = manifest
            .get("lints")
            .and_then(toml::Value::as_table)
            .and_then(|table| table.get("workspace"))
            .and_then(toml::Value::as_bool);
        if inherited != Some(true) {
            return Err(format!(
                "safe workspace member must use [lints] workspace = true: {manifest_path}"
            ));
        }
    }

    if seen_approved != expected_approved {
        let missing = expected_approved
            .difference(&seen_approved)
            .collect::<Vec<_>>();
        return Err(format!(
            "HARNESS.toml approved unsafe crates not found in workspace: {missing:?}"
        ));
    }
    Ok(())
}

fn verify_approved_unsafe_crate(name: &str, manifest: &toml::Value) -> Result<(), String> {
    let lints = manifest
        .get("lints")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("approved unsafe crate {name:?} must define local [lints]"))?;
    if lints.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
        return Err(format!(
            "approved unsafe crate {name:?} must not inherit workspace unsafe_code=forbid"
        ));
    }
    let rust = lints
        .get("rust")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("approved unsafe crate {name:?} must define [lints.rust]"))?;
    for (lint, expected) in [
        ("warnings", "deny"),
        ("unsafe_code", "allow"),
        ("unsafe_op_in_unsafe_fn", "deny"),
    ] {
        if lint_level(rust, lint) != Some(expected) {
            return Err(format!(
                "approved unsafe crate {name:?} must set {lint}={expected}"
            ));
        }
    }
    Ok(())
}

fn cargo_command(root: &Path) -> Result<Command, String> {
    Ok(ToolchainPolicy::load(root)?.command("cargo"))
}

fn status(command: &mut Command, label: &str) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|error| format!("failed to execute {label}: {error}"))?;
    require_success(status, label)
}

fn require_success(status: ExitStatus, label: &str) -> Result<(), String> {
    if status.success() {
        Ok(())
    } else {
        Err(format!("{label} failed with status {status}"))
    }
}

fn fmt() -> Result<(), String> {
    let root = workspace_root()?;
    let mut command = cargo_command(&root)?;
    command
        .args(["fmt", "--all", "--", "--check"])
        .current_dir(&root);
    status(&mut command, "cargo fmt")
}

fn check() -> Result<(), String> {
    let root = workspace_root()?;
    let mut command = cargo_command(&root)?;
    command
        .args(["check", "--locked", "--workspace", "--all-targets"])
        .current_dir(&root);
    status(&mut command, "cargo check")?;

    // `--all-targets` unifies dev-only `test-support` features onto library
    // code, so a production use of a test-support item would pass above.
    // Check the shipped targets again without test targets.
    let mut command = cargo_command(&root)?;
    command
        .args(["check", "--locked", "--workspace", "--lib", "--bins"])
        .current_dir(&root);
    status(&mut command, "cargo check (production targets)")?;

    let mut command = cargo_command(&root)?;
    command
        .args(["clippy", "--locked", "--workspace", "--all-targets"])
        .current_dir(&root);
    status(&mut command, "cargo clippy")
}

/// The environment variable through which the binary-spawning integration
/// tests receive the production `backcraft` binary.
const E2E_BINARY_ENV: &str = "BACKCRAFT_E2E_BINARY";

fn test() -> Result<(), String> {
    let root = workspace_root()?;
    let production_binary = build_production_binary(&root)?;
    let mut command = cargo_command(&root)?;
    command
        .args(["test", "--locked", "--workspace", "--all-targets"])
        .env(E2E_BINARY_ENV, &production_binary)
        .current_dir(&root);
    status(&mut command, "cargo test")
}

/// Build `backcraft` with its normal dependency features only and copy it
/// aside. `cargo test` rebuilds `<target>/debug/backcraft` with the
/// dev-dependency `test-support` features unified in; the integration tests
/// that spawn the binary run the copy instead, so they exercise the
/// production refusals.
fn build_production_binary(root: &Path) -> Result<PathBuf, String> {
    let mut command = cargo_command(root)?;
    command
        .args([
            "build",
            "--locked",
            "--package",
            "backcraft-cli",
            "--bin",
            "backcraft",
            "--message-format=json-render-diagnostics",
        ])
        .stderr(std::process::Stdio::inherit())
        .current_dir(root);
    let output = command
        .output()
        .map_err(|error| format!("failed to execute cargo build --bin backcraft: {error}"))?;
    require_success(output.status, "cargo build --bin backcraft")?;
    let mut built = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if message["reason"] == "compiler-artifact"
            && message["target"]["name"] == "backcraft"
            && let Some(executable) = message["executable"].as_str()
        {
            built = Some(PathBuf::from(executable));
        }
    }
    let built = built.ok_or("cargo build --bin backcraft reported no executable")?;
    let directory = built
        .parent()
        .ok_or("backcraft executable has no parent directory")?
        .join("production-e2e");
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("create {}: {error}", directory.display()))?;
    let copy = directory.join(
        built
            .file_name()
            .ok_or("backcraft executable has no file name")?,
    );
    std::fs::copy(&built, &copy)
        .map_err(|error| format!("copy {} to {}: {error}", built.display(), copy.display()))?;
    Ok(copy)
}

fn ci() -> Result<(), String> {
    rules()?;
    fmt()?;
    check()?;
    test()
}

fn deps() -> Result<(), String> {
    let root = workspace_root()?;
    require_file(&root.join("deny.toml"))?;
    let mut command = cargo_command(&root)?;
    command.args(["deny", "check"]).current_dir(&root);
    status(&mut command, "cargo deny check")
}

fn doctor() -> Result<(), String> {
    let root = workspace_root()?;
    let policy = ToolchainPolicy::load(&root)?;
    println!("workspace: {}", root.display());
    println!(
        "declared toolchain: {}",
        policy
            .channel
            .as_deref()
            .unwrap_or("ambient/project-profile policy")
    );
    for program in ["rustc", "cargo"] {
        let ambient = ambient_tool_version(&root, program)?;
        println!("ambient {program}: {ambient}");
        if policy.channel.is_some() {
            let declared = tool_version(&root, &policy, program)?;
            println!("declared {program}: {declared}");
            if declared != ambient {
                println!(
                    "WARNING: ambient {program} differs from declared toolchain; xtask commands still use the declared toolchain"
                );
            }
        }
    }
    verify_declared_toolchain_available(&root, &policy)?;
    rules()
}

fn extended() -> Result<(), String> {
    ci()?;
    let root = workspace_root()?;
    if HarnessPolicy::load(&root)?.supply_chain {
        deps()?;
    }

    let mut command = cargo_command(&root)?;
    command
        .args(["test", "--workspace", "--doc"])
        .current_dir(&root);
    status(&mut command, "cargo test --doc")?;

    let mut command = cargo_command(&root)?;
    command
        .args([
            "--config",
            "build.rustdocflags=[\"-D\",\"warnings\"]",
            "doc",
            "--workspace",
            "--no-deps",
        ])
        .current_dir(&root);
    status(&mut command, "cargo doc")
}

fn perf() -> Result<(), String> {
    let root = workspace_root()?;
    let mut command = cargo_command(&root)?;
    command.args(["bench", "--workspace"]).current_dir(&root);
    status(&mut command, "cargo bench")
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn temporary_test_root(name: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock must be after Unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "sky-backcraft-xtask-{name}-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn command_uses_the_declared_toolchain_or_ambient_cargo() {
        for (channel, program, arguments) in [
            (Some("1.98.0"), "rustup", &["run", "1.98.0", "cargo"][..]),
            (None, "cargo", &[][..]),
        ] {
            let command = ToolchainPolicy {
                channel: channel.map(str::to_owned),
            }
            .command("cargo");
            assert_eq!(command.get_program(), std::ffi::OsStr::new(program));
            assert_eq!(
                command.get_args().collect::<Vec<_>>(),
                arguments
                    .iter()
                    .map(std::ffi::OsStr::new)
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn private_harness_falls_back_only_when_agents_bundle_is_absent() {
        let root = temporary_test_root("portable-harness");
        fs::create_dir(&root).expect("test root should be created");

        assert_eq!(
            HarnessPolicy::load(&root),
            Ok(HarnessPolicy {
                origin: HarnessPolicyOrigin::PortableBaseline,
                rust_version: RustVersionPolicy::CurrentStable,
                supply_chain: false,
                unsafe_policy: UnsafePolicy::Forbid,
            })
        );

        fs::create_dir(root.join(".agents")).expect("partial agents bundle should be created");
        let partial_error =
            HarnessPolicy::load(&root).expect_err("partial bundle must fail closed");
        assert!(partial_error.contains("HARNESS.toml"));

        let harness = harness_root(&root);
        fs::create_dir_all(&harness).expect("harness directory should be created");
        fs::write(harness.join("HARNESS.toml"), "not valid TOML = [")
            .expect("malformed harness config should be written");
        let malformed_error =
            HarnessPolicy::load(&root).expect_err("malformed harness config must fail closed");
        assert!(malformed_error.contains("invalid TOML"));

        fs::remove_dir_all(root).expect("test root should be removed");
    }

    #[test]
    fn member_edition_must_be_2024_and_member_roots_are_manifest_directories() {
        let package = |edition: &str| {
            serde_json::json!({
                "name": "member",
                "edition": edition,
                "manifest_path": "/workspace/crates/member/Cargo.toml",
            })
        };
        assert_eq!(verify_member_edition(&package("2024")), Ok(()));
        let error =
            verify_member_edition(&package("2021")).expect_err("an older edition must fail");
        assert!(
            error.contains("\"member\" uses edition \"2021\""),
            "{error}"
        );
        assert!(error.contains("normal 02"), "{error}");
        assert_eq!(
            member_roots(&[package("2024")]),
            Ok(vec![PathBuf::from("/workspace/crates/member")])
        );
    }
}
