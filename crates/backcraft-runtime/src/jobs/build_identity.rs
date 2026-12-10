//! The build identity the job runtime writes into run manifests and compares
//! during replay verification.
//!
//! The binary owns it (`build.rs` embeds the values into the binary crate),
//! so the runtime cannot read it from its own crate. The binary installs it
//! once before starting the runtime; a runtime started without it refuses to
//! start rather than write a manifest with an invented identity.

use crate::contracts::LabError;
use backcraft_reporting::reporting::BuildIdentity;
use std::sync::OnceLock;

static INSTALLED: OnceLock<&'static BuildIdentity> = OnceLock::new();

/// Identity used by tests that start the runtime without a binary.
#[cfg(any(test, feature = "test-support"))]
const TEST_BUILD_IDENTITY: BuildIdentity = BuildIdentity {
    git_revision: "unknown",
    source_sha256: "1111111111111111111111111111111111111111111111111111111111111111",
    lockfile_sha256: "2222222222222222222222222222222222222222222222222222222222222222",
    toolchain: "test-toolchain",
};

/// Install the binary's build identity for every job runtime in this process.
///
/// # Errors
/// Refuses a second, different identity.
pub fn install_build_identity(identity: &'static BuildIdentity) -> Result<(), LabError> {
    let installed = INSTALLED.get_or_init(|| identity);
    if *installed == identity {
        Ok(())
    } else {
        Err(LabError::Conflict(
            "a different build identity is already installed".into(),
        ))
    }
}

/// The installed build identity.
///
/// # Errors
/// Fails closed when the binary installed none.
#[cfg_attr(
    any(test, feature = "test-support"),
    expect(
        clippy::unnecessary_wraps,
        reason = "only builds without the test identity can fail"
    )
)]
pub(crate) fn build_identity() -> Result<&'static BuildIdentity, LabError> {
    if let Some(identity) = INSTALLED.get() {
        return Ok(identity);
    }
    #[cfg(any(test, feature = "test-support"))]
    {
        Ok(&TEST_BUILD_IDENTITY)
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        Err(LabError::Internal(
            "the binary did not install its build identity before starting the job runtime".into(),
        ))
    }
}
