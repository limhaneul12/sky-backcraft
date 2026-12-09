//! Wire-visible identity owned by the binary crate, so that it does not change
//! with whichever crate a piece of code is compiled in.

/// User agent sent on every Upbit public REST request.
pub const UPBIT_PUBLIC_USER_AGENT: &str = concat!("spot-lab/", env!("CARGO_PKG_VERSION"));

/// This binary's build identity, from the values `build.rs` embeds. Passed
/// explicitly to the reporting and replay operations that publish or compare
/// it.
pub const BUILD_IDENTITY: backcraft_reporting::reporting::BuildIdentity =
    backcraft_reporting::reporting::BuildIdentity {
        git_revision: env!("SPOT_LAB_GIT_REVISION"),
        source_sha256: env!("SPOT_LAB_SOURCE_SHA256"),
        lockfile_sha256: env!("SPOT_LAB_LOCK_SHA256"),
        toolchain: env!("SPOT_LAB_TOOLCHAIN"),
    };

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
        assert_eq!(BUILD_IDENTITY.git_revision, env!("SPOT_LAB_GIT_REVISION"));
        assert_eq!(BUILD_IDENTITY.source_sha256, env!("SPOT_LAB_SOURCE_SHA256"));
        assert_eq!(BUILD_IDENTITY.lockfile_sha256, env!("SPOT_LAB_LOCK_SHA256"));
        assert_eq!(BUILD_IDENTITY.toolchain, env!("SPOT_LAB_TOOLCHAIN"));
    }
}
