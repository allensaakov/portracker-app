use argon2::password_hash::rand_core::{OsRng, RngCore};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use sha2::{Digest, Sha256};

pub const REFRESH_PREFIX: &str = "rt_";
/// API tokens start with this prefix, which is how the extractor tells them apart from JWTs.
pub const API_PREFIX: &str = "pt_";

/// 256 bits of OS randomness, URL-safe, with a recognizable prefix.
pub fn generate(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes))
}

/// Tokens are high-entropy, so a fast hash is appropriate (unlike passwords).
/// Only the hash is stored.
pub fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_unique_and_prefixed() {
        let a = generate(API_PREFIX);
        let b = generate(API_PREFIX);
        assert!(a.starts_with("pt_"));
        assert_ne!(a, b);
        assert!(a.len() > 40);
    }

    #[test]
    fn hash_is_deterministic_and_32_bytes() {
        assert_eq!(hash("x"), hash("x"));
        assert_ne!(hash("x"), hash("y"));
        assert_eq!(hash("x").len(), 32);
    }
}
