//! Wire-visible identity owned by the binary crate, so that it does not change
//! with whichever crate a piece of code is compiled in.

/// User agent sent on every Upbit public REST request.
pub const UPBIT_PUBLIC_USER_AGENT: &str = concat!("spot-lab/", env!("CARGO_PKG_VERSION"));

#[cfg(test)]
mod tests {
    use super::UPBIT_PUBLIC_USER_AGENT;

    #[test]
    fn upbit_public_user_agent_is_pinned() {
        assert_eq!(UPBIT_PUBLIC_USER_AGENT, "spot-lab/0.1.0");
    }
}
