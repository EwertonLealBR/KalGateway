//! Hashing and envelope encryption for KalGateway secrets.
//!
//! Caller keys are stored as SHA-256 hashes. Console passwords are stored as
//! Argon2id hashes. Provider credentials are sealed with AES-256-GCM under a
//! master key that never reaches the database.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use sha2::{Digest, Sha256};

/// Environment variable holding the master key as 32 bytes of hex.
pub const MASTER_KEY_ENV: &str = "KALGATEWAY_MASTER_KEY";

const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
/// Salt bytes behind a console password hash.
const SALT_LEN: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum CryptoError {
    #[error("master key must be {KEY_LEN} bytes of hex in {MASTER_KEY_ENV}")]
    BadKey,
    #[error("randomness is unavailable: {0}")]
    Random(String),
    #[error("encryption failed")]
    Encrypt,
    #[error("decryption failed")]
    Decrypt,
    #[error("sealed value is malformed")]
    Malformed,
    #[error("a password could not be hashed")]
    Password,
}

/// SHA-256 of a caller key as lowercase hex.
pub fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// Hash a console password with Argon2id. The returned string carries the
/// algorithm, its parameters and the salt, so it verifies on its own.
pub fn hash_password(password: &str) -> Result<String, CryptoError> {
    let mut salt = [0u8; SALT_LEN];
    getrandom::fill(&mut salt).map_err(|err| CryptoError::Random(err.to_string()))?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| CryptoError::Password)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| CryptoError::Password)
}

/// True when the password matches the stored hash. A hash that cannot be read
/// is never a match.
pub fn verify_password(password: &str, stored: &str) -> bool {
    match PasswordHash::new(stored) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// A 256-bit master key.
#[derive(Clone)]
pub struct MasterKey {
    key: [u8; KEY_LEN],
}

impl MasterKey {
    pub fn from_env() -> Result<Self, CryptoError> {
        let raw = std::env::var(MASTER_KEY_ENV).map_err(|_| CryptoError::BadKey)?;
        Self::from_hex(&raw)
    }

    pub fn from_hex(raw: &str) -> Result<Self, CryptoError> {
        let bytes = hex::decode(raw.trim()).map_err(|_| CryptoError::BadKey)?;
        let key: [u8; KEY_LEN] = bytes.try_into().map_err(|_| CryptoError::BadKey)?;
        Ok(Self { key })
    }

    /// Seal a secret. The result is base64 of nonce followed by ciphertext.
    pub fn seal(&self, plaintext: &str) -> Result<String, CryptoError> {
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|_| CryptoError::BadKey)?;
        let mut nonce_bytes = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce_bytes).map_err(|err| CryptoError::Random(err.to_string()))?;
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_bytes())
            .map_err(|_| CryptoError::Encrypt)?;

        let mut sealed = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        sealed.extend_from_slice(&nonce_bytes);
        sealed.extend_from_slice(&ciphertext);
        Ok(STANDARD.encode(sealed))
    }

    /// Open a sealed secret produced by seal.
    pub fn open(&self, sealed: &str) -> Result<String, CryptoError> {
        let raw = STANDARD
            .decode(sealed)
            .map_err(|_| CryptoError::Malformed)?;
        if raw.len() <= NONCE_LEN {
            return Err(CryptoError::Malformed);
        }
        let (nonce_bytes, ciphertext) = raw.split_at(NONCE_LEN);
        let cipher = Aes256Gcm::new_from_slice(&self.key).map_err(|_| CryptoError::BadKey)?;
        let plaintext = cipher
            .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
            .map_err(|_| CryptoError::Decrypt)?;
        String::from_utf8(plaintext).map_err(|_| CryptoError::Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::{hash_password, sha256_hex, verify_password, CryptoError, MasterKey};

    const KEY_A: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const KEY_B: &str = "1f1e1d1c1b1a191817161514131211100f0e0d0c0b0a09080706050403020100";

    #[test]
    fn sha256_matches_the_published_vector() {
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sealed_values_round_trip() {
        let key = MasterKey::from_hex(KEY_A).expect("key");
        let sealed = key.seal("sk-provider-secret").expect("seal");
        assert!(!sealed.contains("sk-provider-secret"));
        assert_eq!(key.open(&sealed).expect("open"), "sk-provider-secret");
    }

    #[test]
    fn sealing_is_randomised() {
        let key = MasterKey::from_hex(KEY_A).expect("key");
        let first = key.seal("same").expect("seal");
        let second = key.seal("same").expect("seal");
        assert_ne!(first, second, "each seal uses a fresh nonce");
    }

    #[test]
    fn another_key_cannot_open_a_sealed_value() {
        let sealed = MasterKey::from_hex(KEY_A)
            .expect("key")
            .seal("secret")
            .expect("seal");
        let err = MasterKey::from_hex(KEY_B)
            .expect("key")
            .open(&sealed)
            .expect_err("wrong key");
        assert!(matches!(err, CryptoError::Decrypt));
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let key = MasterKey::from_hex(KEY_A).expect("key");
        let sealed = key.seal("secret").expect("seal");
        let mut raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &sealed)
            .expect("decode");
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        let tampered = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw);
        assert!(key.open(&tampered).is_err());
    }

    #[test]
    fn malformed_keys_are_rejected() {
        assert!(MasterKey::from_hex("not-hex").is_err());
        assert!(MasterKey::from_hex("00").is_err());
    }

    #[test]
    fn a_password_verifies_against_its_own_hash() {
        let hash = hash_password("correct horse battery staple").expect("hash");
        assert!(verify_password("correct horse battery staple", &hash));
        assert!(!verify_password("Correct horse battery staple", &hash));
        assert!(!verify_password("", &hash));
    }

    #[test]
    fn a_hash_hides_the_password_and_is_salted() {
        let first = hash_password("same-password").expect("hash");
        let second = hash_password("same-password").expect("hash");
        assert!(!first.contains("same-password"));
        assert_ne!(first, second, "each hash uses a fresh salt");
        assert!(first.starts_with("$argon2id$"), "{first}");
    }

    #[test]
    fn a_hash_that_is_not_argon2_never_matches() {
        assert!(!verify_password("anything", "not-a-hash"));
        assert!(!verify_password("anything", ""));
    }
}
