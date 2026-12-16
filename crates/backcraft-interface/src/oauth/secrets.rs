//! Token entropy, constant-time comparison and the in-memory token hash.

use sha2::{Digest, Sha256};
use std::io::Read as _;

pub(super) fn token_sha256_hex(token: &str) -> String {
    crate::contracts::ContentHash::of_bytes(token.as_bytes())
        .as_str()
        .to_owned()
}

pub(super) fn random_token(byte_count: usize) -> Result<String, ()> {
    let mut bytes = vec![0_u8; byte_count];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|_| ())?;
    Ok(backcraft_upbit::upbit::auth::base64url_encode(&bytes))
}

pub(super) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let left_digest = Sha256::digest(left);
    let right_digest = Sha256::digest(right);
    let mut difference = u8::from(left.len() != right.len());
    for (left_byte, right_byte) in left_digest.iter().zip(right_digest.iter()) {
        difference |= std::hint::black_box(*left_byte ^ *right_byte);
    }
    std::hint::black_box(difference) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_comparison_checks_length_and_content() {
        assert!(constant_time_eq(b"owner-code", b"owner-code"));
        assert!(!constant_time_eq(b"owner-code", b"owner-codf"));
        assert!(!constant_time_eq(b"owner-code", b"owner-code-long"));
    }
}
