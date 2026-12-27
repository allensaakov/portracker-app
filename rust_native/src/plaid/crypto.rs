use aes_gcm::{
    aead::{Aead, AeadCore, KeyInit, OsRng, Payload},
    Aes256Gcm, Key, Nonce,
};

/// Stored in `plaid_items.key_version`; bump it when rotating `TOKEN_ENC_KEY`.
pub const KEY_VERSION: i16 = 1;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

/// AES-256-GCM for Plaid access tokens. Blob layout: nonce (12 bytes) || ciphertext+tag.
/// The Plaid item id is bound in as associated data, so a ciphertext copied onto another
/// row fails to decrypt.
pub struct TokenCrypto {
    cipher: Aes256Gcm,
}

impl TokenCrypto {
    pub fn new(key: &[u8; 32]) -> Self {
        Self { cipher: Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(key)) }
    }

    pub fn encrypt(&self, plaintext: &str, aad: &[u8]) -> anyhow::Result<Vec<u8>> {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let ciphertext = self
            .cipher
            .encrypt(&nonce, Payload { msg: plaintext.as_bytes(), aad })
            .map_err(|_| anyhow::anyhow!("token encryption failed"))?;
        let mut blob = nonce.to_vec();
        blob.extend_from_slice(&ciphertext);
        Ok(blob)
    }

    pub fn decrypt(&self, blob: &[u8], aad: &[u8]) -> anyhow::Result<String> {
        if blob.len() < NONCE_LEN + TAG_LEN {
            anyhow::bail!("encrypted token is too short");
        }
        let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
        let plaintext = self
            .cipher
            .decrypt(Nonce::from_slice(nonce), Payload { msg: ciphertext, aad })
            .map_err(|_| anyhow::anyhow!("token decryption failed (wrong key or tampered data)"))?;
        Ok(String::from_utf8(plaintext)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crypto(byte: u8) -> TokenCrypto {
        TokenCrypto::new(&[byte; 32])
    }

    #[test]
    fn roundtrip() {
        let c = crypto(1);
        let blob = c.encrypt("access-production-abc", b"item-1").unwrap();
        assert_eq!(c.decrypt(&blob, b"item-1").unwrap(), "access-production-abc");
    }

    #[test]
    fn ciphertext_does_not_contain_the_token_and_nonces_differ() {
        let c = crypto(1);
        let a = c.encrypt("access-production-abc", b"i").unwrap();
        let b = c.encrypt("access-production-abc", b"i").unwrap();
        assert_ne!(a, b);
        assert!(!a.windows(6).any(|w| w == b"access"));
    }

    #[test]
    fn wrong_aad_wrong_key_and_tampering_all_fail() {
        let c = crypto(1);
        let blob = c.encrypt("secret", b"item-1").unwrap();
        assert!(c.decrypt(&blob, b"item-2").is_err());
        assert!(crypto(2).decrypt(&blob, b"item-1").is_err());
        let mut tampered = blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(c.decrypt(&tampered, b"item-1").is_err());
        assert!(c.decrypt(&blob[..10], b"item-1").is_err());
    }
}
