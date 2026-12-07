use std::fmt;

use zeroize::Zeroizing;

use crate::error::HostError;

/// In-memory secret string that is automatically zeroized on drop and never
/// reveals its contents in `Debug` output.
#[derive(Clone)]
pub struct SecretToken(Zeroizing<String>);

impl SecretToken {
    /// Generates a cryptographically secure 64-character lowercase hexadecimal
    /// token (256 bits of OS entropy).
    pub fn generate_hex_64() -> Result<Self, HostError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|err| {
            HostError::Runtime(format!("failed to generate CSPRNG secret token: {err}"))
        })?;
        let mut hex = String::with_capacity(64);
        for byte in bytes {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            hex.push(HEX[(byte >> 4) as usize] as char);
            hex.push(HEX[(byte & 0x0f) as usize] as char);
        }
        Ok(Self(Zeroizing::new(hex)))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretToken([REDACTED])")
    }
}

#[cfg(test)]
mod tests {
    use super::SecretToken;

    #[test]
    fn generates_unique_64_char_hex_tokens_and_redacts_debug() {
        let first = SecretToken::generate_hex_64().expect("token generation should succeed");
        let second =
            SecretToken::generate_hex_64().expect("second token generation should succeed");

        assert_eq!(first.as_str().len(), 64);
        assert_eq!(second.as_str().len(), 64);
        assert!(
            first
                .as_str()
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_ne!(first.as_str(), second.as_str());

        let debug = format!("{first:?}");
        assert_eq!(debug, "SecretToken([REDACTED])");
        assert!(!debug.contains(first.as_str()));
    }
}
