//! What the binary reports about its own build in `lab_status`.
//!
//! The binary's `build.rs` embeds these values into the binary crate, so the
//! interface cannot read them from its own crate. The binary installs them
//! once at start-up, before any MCP service answers; without them
//! `lab_status` fails closed rather than report an invented identity.

use crate::contracts::LabError;
use backcraft_reporting::reporting::BuildIdentity;
use std::sync::OnceLock;

/// The binary's package name, version, build identity and verification
/// receipt.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerBuild {
    pub package: &'static str,
    pub version: &'static str,
    pub identity: &'static BuildIdentity,
    /// The embedded verification receipt, present only when the binary
    /// validated it against `identity`.
    pub verification_receipt: Option<serde_json::Value>,
}

static INSTALLED: OnceLock<ServerBuild> = OnceLock::new();

/// Build reported by the interface's own tests, which run without a binary.
#[cfg(test)]
const TEST_BUILD_IDENTITY: BuildIdentity = BuildIdentity {
    git_revision: "0000000000000000000000000000000000000000",
    source_sha256: "1111111111111111111111111111111111111111111111111111111111111111",
    lockfile_sha256: "2222222222222222222222222222222222222222222222222222222222222222",
    toolchain: "test-toolchain",
};

/// Install the binary's build for every MCP service in this process.
///
/// # Errors
/// Refuses a second, different build.
pub fn install_server_build(build: ServerBuild) -> Result<(), LabError> {
    match INSTALLED.set(build) {
        Err(build) if INSTALLED.get() != Some(&build) => Err(LabError::Conflict(
            "a different server build is already installed".into(),
        )),
        _ => Ok(()),
    }
}

/// The installed build.
///
/// # Errors
/// Fails closed when the binary installed none.
#[cfg_attr(
    test,
    expect(
        clippy::unnecessary_wraps,
        reason = "only builds without the test build can fail"
    )
)]
pub(crate) fn server_build() -> Result<ServerBuild, LabError> {
    if let Some(build) = INSTALLED.get() {
        return Ok(build.clone());
    }
    #[cfg(test)]
    {
        Ok(ServerBuild {
            package: "backcraft-cli",
            version: "0.1.0",
            identity: &TEST_BUILD_IDENTITY,
            verification_receipt: None,
        })
    }
    #[cfg(not(test))]
    {
        Err(LabError::Internal(
            "the binary did not install its build before serving MCP".into(),
        ))
    }
}
