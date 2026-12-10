//! Wire-visible identity owned by the binary crate, so that it does not change
//! with whichever crate a piece of code is compiled in.

/// User agent sent on every Upbit public REST request.
pub const UPBIT_PUBLIC_USER_AGENT: &str = concat!("spot-lab/", env!("CARGO_PKG_VERSION"));

/// This binary's build identity, from the values `build.rs` embeds. Passed
/// explicitly to the reporting and replay operations that publish or compare
/// it.
pub const BUILD_IDENTITY: backcraft_reporting::reporting::BuildIdentity =
    backcraft_reporting::reporting::BuildIdentity {
        git_revision: env!("BACKCRAFT_GIT_REVISION"),
        source_sha256: env!("BACKCRAFT_SOURCE_SHA256"),
        lockfile_sha256: env!("BACKCRAFT_LOCK_SHA256"),
        toolchain: env!("BACKCRAFT_TOOLCHAIN"),
    };

/// The build `lab_status` reports: this package, its build identity and the
/// embedded verification receipt when it validates against that identity.
#[must_use]
pub fn server_build() -> backcraft_interface::ServerBuild {
    backcraft_interface::ServerBuild {
        package: env!("CARGO_PKG_NAME"),
        version: env!("CARGO_PKG_VERSION"),
        identity: &BUILD_IDENTITY,
        verification_receipt: crate::verification::verified_build_receipt()
            .and_then(|receipt| serde_json::to_value(receipt).ok()),
    }
}

/// Build-time git identity embedded by `build.rs`; `None` outside a git
/// checkout.
#[must_use]
pub fn build_git_revision() -> Option<String> {
    let value = BUILD_IDENTITY.git_revision;
    if value == "unknown" {
        None
    } else {
        Some(value.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::{BUILD_IDENTITY, UPBIT_PUBLIC_USER_AGENT};

    #[test]
    fn upbit_public_user_agent_is_pinned() {
        assert_eq!(UPBIT_PUBLIC_USER_AGENT, "spot-lab/0.1.0");
    }

    /// Every build-identity reader goes through `BUILD_IDENTITY`; each field
    /// must stay bound to the `build.rs` variable it was read from directly.
    #[test]
    fn build_identity_fields_come_from_their_build_variables() {
        assert_eq!(BUILD_IDENTITY.git_revision, env!("BACKCRAFT_GIT_REVISION"));
        assert_eq!(
            BUILD_IDENTITY.source_sha256,
            env!("BACKCRAFT_SOURCE_SHA256")
        );
        assert_eq!(
            BUILD_IDENTITY.lockfile_sha256,
            env!("BACKCRAFT_LOCK_SHA256")
        );
        assert_eq!(BUILD_IDENTITY.toolchain, env!("BACKCRAFT_TOOLCHAIN"));
    }
}
