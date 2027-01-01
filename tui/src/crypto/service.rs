//! Cryptographic service for encryption and key derivation

use aes_gcm::{
    aead::{Aead, Generate, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use anyhow::{Context, Result};
use base64::{engine::general_purpose, Engine as _};
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac_array;
use sha2::{Digest, Sha256};

use crate::models::encryption::EncryptedData;

// Constants matching web app
const KEY_LENGTH: usize = 32; // 256 bits
const NONCE_LENGTH: usize = 12; // 96 bits for GCM
const SALT_LENGTH: usize = 32; // 256 bits
/// Default PBKDF2 iterations for new databases (OWASP 2023 recommendation: 600,000+)
pub const DEFAULT_ITERATIONS: u32 = 600_000;
/// Minimum iterations accepted (for backwards compatibility with existing databases)
const MIN_ITERATIONS: u32 = 100_000;
/// PBKDF2 iterations for envelope wrapping key derivation (onboarding/migration only)
pub const WRAPPING_ITERATIONS: u32 = 1_000_000;
/// KDF version for envelope encryption (1=PBKDF2, 2=Argon2id future)
pub const WRAPPING_KDF_VERSION: u32 = 1;
/// Maximum hash chain length (matching web client)
pub const MAX_HASH_CHAIN_LENGTH: usize = 50;

type NonceType = [u8; NONCE_LENGTH];

/// The cipher's own nonce type.
type GcmNonce = Nonce<<Aes256Gcm as aes_gcm::aead::AeadCore>::NonceSize>;

/// A nonce read back from stored or received data. Its length comes from whoever
/// wrote the ciphertext, so the wrong one is an error, not a panic.
fn nonce_from(bytes: &[u8]) -> Result<GcmNonce> {
    let nonce: NonceType = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("Invalid nonce length: {} (expected {})", bytes.len(), NONCE_LENGTH))?;
    Ok(nonce.into())
}

/// Cryptography service for encryption/decryption operations
pub struct CryptoService;

impl CryptoService {
    /// Create a new crypto service instance
    pub fn new() -> Self {
        Self
    }

    /// Derive a 256-bit AES key from password using PBKDF2
    ///
    /// # Arguments
    /// * `password` - User password
    /// * `salt` - Random salt (32 bytes)
    /// * `iterations` - PBKDF2 iterations (minimum 100,000 for backwards compatibility)
    pub fn derive_key(
        &self,
        password: &str,
        salt: &[u8],
        iterations: u32,
    ) -> Result<[u8; KEY_LENGTH]> {
        if salt.len() < SALT_LENGTH {
            anyhow::bail!("Salt must be at least {} bytes", SALT_LENGTH);
        }

        // Enforce minimum iterations for security, but accept 100k for existing databases
        let iterations = if iterations < MIN_ITERATIONS {
            DEFAULT_ITERATIONS
        } else {
            iterations
        };

        Ok(pbkdf2_hmac_array::<Sha256, KEY_LENGTH>(
            password.as_bytes(),
            salt,
            iterations,
        ))
    }

    /// Encrypt text data
    ///
    /// # Arguments
    /// * `plaintext` - Text to encrypt
    /// * `key` - 256-bit AES key
    pub fn encrypt_text(&self, plaintext: &str, key: &[u8; KEY_LENGTH]) -> Result<EncryptedData> {
        let cipher = Aes256Gcm::new(key.into());
        let nonce = self.generate_nonce();

        let ciphertext = cipher
            .encrypt(&GcmNonce::from(nonce), plaintext.as_bytes())
            .map_err(|_| anyhow::anyhow!("Encryption failed"))?;

        Ok(EncryptedData {
            ciphertext: general_purpose::STANDARD.encode(&ciphertext),
            nonce: general_purpose::STANDARD.encode(nonce),
            tag: String::new(), // GCM includes tag in ciphertext
        })
    }

    /// Decrypt text data
    ///
    /// # Arguments
    /// * `encrypted` - Encrypted data
    /// * `key` - 256-bit AES key
    pub fn decrypt_text(&self, encrypted: &EncryptedData, key: &[u8; KEY_LENGTH]) -> Result<String> {
        let cipher = Aes256Gcm::new(key.into());

        let ciphertext = general_purpose::STANDARD
            .decode(&encrypted.ciphertext)
            .context("Invalid base64 ciphertext")?;

        let nonce_bytes = general_purpose::STANDARD
            .decode(&encrypted.nonce)
            .context("Invalid base64 nonce")?;

        let nonce = nonce_from(&nonce_bytes)?;

        let plaintext = cipher
            .decrypt(&nonce, ciphertext.as_ref())
            .map_err(|_| anyhow::anyhow!("Decryption failed. Invalid key or corrupted data."))?;

        String::from_utf8(plaintext).context("Decrypted data is not valid UTF-8")
    }

    /// Encrypt binary data (for attachments)
    ///
    /// # Arguments
    /// * `data` - Binary data to encrypt
    /// * `key` - 256-bit AES key
    #[allow(dead_code)]
    pub fn encrypt_binary(&self, data: &[u8], key: &[u8; KEY_LENGTH]) -> Result<EncryptedData> {
        let cipher = Aes256Gcm::new(key.into());
        let nonce = self.generate_nonce();

        let ciphertext = cipher
            .encrypt(&GcmNonce::from(nonce), data)
            .map_err(|_| anyhow::anyhow!("Encryption failed"))?;

        Ok(EncryptedData {
            ciphertext: general_purpose::STANDARD.encode(&ciphertext),
            nonce: general_purpose::STANDARD.encode(nonce),
            tag: String::new(),
        })
    }

    /// Decrypt binary data (for attachments)
    ///
    /// # Arguments
    /// * `encrypted` - Encrypted data
    /// * `key` - 256-bit AES key
    pub fn decrypt_binary(&self, encrypted: &EncryptedData, key: &[u8; KEY_LENGTH]) -> Result<Vec<u8>> {
        let cipher = Aes256Gcm::new(key.into());

        let ciphertext = general_purpose::STANDARD
            .decode(&encrypted.ciphertext)
            .context("Invalid base64 ciphertext")?;

        let nonce_bytes = general_purpose::STANDARD
            .decode(&encrypted.nonce)
            .context("Invalid base64 nonce")?;

        let nonce = nonce_from(&nonce_bytes)?;

        let plaintext = cipher
            .decrypt(&nonce, ciphertext.as_ref())
            .map_err(|_| anyhow::anyhow!("Decryption failed. Invalid key or corrupted data."))?;

        Ok(plaintext)
    }

    /// Encrypt binary data, authenticating `aad` along with it
    pub fn encrypt_binary_with_aad(&self, data: &[u8], aad: &[u8], key: &[u8; KEY_LENGTH]) -> Result<EncryptedData> {
        let cipher = Aes256Gcm::new(key.into());
        let nonce = self.generate_nonce();

        let ciphertext = cipher
            .encrypt(&GcmNonce::from(nonce), Payload { msg: data, aad })
            .map_err(|_| anyhow::anyhow!("Encryption failed"))?;

        Ok(EncryptedData {
            ciphertext: general_purpose::STANDARD.encode(&ciphertext),
            nonce: general_purpose::STANDARD.encode(nonce),
            tag: String::new(),
        })
    }

    /// Decrypt binary data that was encrypted with `aad`
    pub fn decrypt_binary_with_aad(&self, encrypted: &EncryptedData, aad: &[u8], key: &[u8; KEY_LENGTH]) -> Result<Vec<u8>> {
        let cipher = Aes256Gcm::new(key.into());

        let ciphertext = general_purpose::STANDARD
            .decode(&encrypted.ciphertext)
            .context("Invalid base64 ciphertext")?;

        let nonce_bytes = general_purpose::STANDARD
            .decode(&encrypted.nonce)
            .context("Invalid base64 nonce")?;

        cipher
            .decrypt(&nonce_from(&nonce_bytes)?, Payload { msg: &ciphertext, aad })
            .map_err(|_| anyhow::anyhow!("Decryption failed. Invalid key or corrupted data."))
    }

    /// Generate random salt for key derivation (32 bytes)
    pub fn generate_salt(&self) -> Vec<u8> {
        // From the operating system's generator, as every random value here is
        <[u8; SALT_LENGTH]>::generate().to_vec()
    }

    /// Generate initialization vector/nonce for encryption (12 bytes)
    fn generate_nonce(&self) -> NonceType {
        NonceType::generate()
    }

    /// Hash data using SHA-256 (for sync conflict detection)
    pub fn hash(&self, data: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(data.as_bytes());
        let result = hasher.finalize();
        general_purpose::STANDARD.encode(result)
    }

    /// The same of bytes, in parts
    pub fn hash_bytes(&self, parts: &[&[u8]]) -> String {
        let mut hasher = Sha256::new();
        parts.iter().for_each(|part| hasher.update(part));
        general_purpose::STANDARD.encode(hasher.finalize())
    }

    /// Compute content hash for a note (for git-like conflict detection).
    ///
    /// Other clients hash a note's ciphertext. Nothing compares a hash with what's in a
    /// note, only with other hashes, so the value just has to change when the note does
    /// and stay opaque. This device holds plaintext, and a plain hash of that would let
    /// the server test guesses at short notes, so this one is keyed.
    pub fn compute_content_hash(&self, note: &crate::models::Note, key: &[u8; KEY_LENGTH]) -> String {
        use serde_json::json;

        // Get sorted attachment IDs for consistent hashing
        let mut attachment_ids: Vec<&str> = note.attachments.iter()
            .map(|a| a.id.as_str())
            .collect();
        attachment_ids.sort();

        // The same fields as the web client's: everything that counts as a change
        let hash_data = json!({
            "content": note.content,
            "tags": note.tags,
            "attachments": attachment_ids,
            "pinned": note.pinned,
            "archived": note.archived,
            "locked": note.locked,
            "syntaxLanguage": note.syntax_name(),
            "wordWrap": note.word_wrap,
            "showPreview": note.show_preview.unwrap_or(false),
            "color": note.color,
        });

        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes a key of any length");
        mac.update(b"jottery.content-hash\0");
        mac.update(hash_data.to_string().as_bytes());
        general_purpose::STANDARD.encode(mac.finalize().into_bytes())
    }

    // === Envelope Encryption Methods ===

    /// Generate a random 256-bit master key
    pub fn generate_master_key(&self) -> [u8; KEY_LENGTH] {
        <[u8; KEY_LENGTH]>::generate()
    }

    /// Derive wrapping key from password + userId (used during onboarding/migration only)
    ///
    /// Uses PBKDF2 with 1M iterations and the userId string as salt.
    /// This is intentionally slow — only runs during onboarding, not daily unlock.
    pub fn derive_wrapping_key(
        &self,
        password: &str,
        user_id: &str,
    ) -> Result<[u8; KEY_LENGTH]> {
        let salt = user_id.as_bytes();
        if salt.len() < KEY_LENGTH {
            anyhow::bail!("userId must be at least {} bytes when used as salt", KEY_LENGTH);
        }
        Ok(pbkdf2_hmac_array::<Sha256, KEY_LENGTH>(
            password.as_bytes(),
            salt,
            WRAPPING_ITERATIONS,
        ))
    }

    /// Wrap (encrypt) master key bytes with a wrapping key using AES-256-GCM
    pub fn wrap_master_key(
        &self,
        wrapping_key: &[u8; KEY_LENGTH],
        master_key_bytes: &[u8],
    ) -> Result<EncryptedData> {
        self.encrypt_binary(master_key_bytes, wrapping_key)
    }

    /// Unwrap (decrypt) master key bytes from a wrapped blob
    pub fn unwrap_master_key(
        &self,
        wrapping_key: &[u8; KEY_LENGTH],
        wrapped: &EncryptedData,
    ) -> Result<[u8; KEY_LENGTH]> {
        let bytes = self.decrypt_binary(wrapped, wrapping_key)?;
        <[u8; KEY_LENGTH]>::try_from(bytes.as_slice()).map_err(|_| {
            anyhow::anyhow!(
                "Unwrapped master key has invalid length: {} (expected {})",
                bytes.len(),
                KEY_LENGTH
            )
        })
    }

    /// Encrypt JSON data (helper)
    pub fn encrypt_json<T: serde::Serialize>(
        &self,
        data: &T,
        key: &[u8; KEY_LENGTH],
    ) -> Result<EncryptedData> {
        let json = serde_json::to_string(data).context("JSON serialization failed")?;
        self.encrypt_text(&json, key)
    }

    /// Decrypt JSON data (helper)
    pub fn decrypt_json<T: serde::de::DeserializeOwned>(
        &self,
        encrypted: &EncryptedData,
        key: &[u8; KEY_LENGTH],
    ) -> Result<T> {
        let json = self.decrypt_text(encrypted, key)?;
        serde_json::from_str(&json).context("JSON deserialization failed")
    }
}

/// Update hash chain by prepending new hash and trimming to MAX_HASH_CHAIN_LENGTH
/// Matches web client implementation
pub fn update_hash_chain(current_hash: &str, parent_chain: Option<&[String]>) -> Vec<String> {
    let mut new_chain = vec![current_hash.to_string()];
    if let Some(chain) = parent_chain {
        new_chain.extend(chain.iter().cloned());
    }
    new_chain.truncate(MAX_HASH_CHAIN_LENGTH);
    new_chain
}

/// Find common ancestor hash between two hash chains
/// Returns the first hash that appears in both chains, or None if no common ancestor
pub fn find_common_ancestor(chain_a: &[String], chain_b: &[String]) -> Option<String> {
    use std::collections::HashSet;
    let chain_b_set: HashSet<&String> = chain_b.iter().collect();
    for hash in chain_a {
        if chain_b_set.contains(hash) {
            return Some(hash.clone());
        }
    }
    None
}

impl Default for CryptoService {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Get test password from environment variable or use default.
    /// Set JOTTERY_TEST_PASSWORD env var to override.
    fn test_password() -> String {
        static PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        PASSWORD
            .get_or_init(|| {
                std::env::var("JOTTERY_TEST_PASSWORD")
                    .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
            })
            .clone()
    }

    #[test]
    fn a_nonce_of_the_wrong_length_is_an_error_not_a_panic() {
        let service = CryptoService::new();
        let key = service.generate_master_key();

        for length in [0usize, 1, 11, 13, 32] {
            let mut text = service.encrypt_text("secret", &key).unwrap();
            text.nonce = general_purpose::STANDARD.encode(vec![0u8; length]);
            assert!(service.decrypt_text(&text, &key).is_err());

            let mut binary = service.encrypt_binary(b"secret", &key).unwrap();
            binary.nonce = general_purpose::STANDARD.encode(vec![0u8; length]);
            assert!(service.decrypt_binary(&binary, &key).is_err());
        }
    }

    // Known answers. Everything below is stored or sent: a vault's key comes from
    // `derive_key`, a note is whatever `decrypt_text` makes of its ciphertext, and other
    // devices compare the hashes. A change of library must leave every one of these as it
    // is. The inputs are fixed on purpose and protect nothing.
    const KNOWN_KEY: [u8; KEY_LENGTH] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
    ];
    const KNOWN_PHRASE: &str = "known-answer input, not a secret";

    #[test]
    fn a_derived_key_is_the_one_it_always_was() {
        let key = CryptoService::new().derive_key(KNOWN_PHRASE, &KNOWN_KEY, 100_000).unwrap();
        assert_eq!(hex::encode(key), "1514759906f2bcbe8431cd3142a614507397948ee30fea2df014ce57a8f769a7");
    }

    #[test]
    fn a_wrapping_key_is_the_one_it_always_was() {
        let key = CryptoService::new()
            .derive_wrapping_key(KNOWN_PHRASE, "550e8400-e29b-41d4-a716-446655440000")
            .unwrap();
        assert_eq!(hex::encode(key), "7e9b0fc5b22b71c3ecfe2b0a3b296dc8e46ee26135521dd6c50dd9988e1521d4");
    }

    #[test]
    fn stored_ciphertext_still_opens() {
        let service = CryptoService::new();
        let text = EncryptedData {
            ciphertext: "BiK4dLGA7jvuIPFIGMVYixRzYahck/XiSIHauqwnF0GUTAfDoy15yA==".to_string(),
            nonce: "AAECAwQFBgcICQoL".to_string(),
            tag: String::new(),
        };
        assert_eq!(service.decrypt_text(&text, &KNOWN_KEY).unwrap(), "A note, café, 日本語");
        assert_eq!(service.decrypt_binary(&text, &KNOWN_KEY).unwrap(), "A note, café, 日本語".as_bytes());

        let with_aad = EncryptedData {
            ciphertext: "JnaieqaNr37jNbfpyJ0dHkclYwEjL+42WmB7jG8tcbU=".to_string(),
            nonce: "AAECAwQFBgcICQoL".to_string(),
            tag: String::new(),
        };
        assert_eq!(
            service.decrypt_binary_with_aad(&with_aad, b"attachment-id", &KNOWN_KEY).unwrap(),
            b"attachment bytes",
        );
        assert!(service.decrypt_binary_with_aad(&with_aad, b"another-id", &KNOWN_KEY).is_err());
    }

    /// What this build encrypts, the same fixed-nonce cipher opens: the two directions agree
    /// on where the tag goes.
    #[test]
    fn new_ciphertext_has_the_stored_shape() {
        let service = CryptoService::new();
        let encrypted = service.encrypt_text("A note, café, 日本語", &KNOWN_KEY).unwrap();
        let ciphertext = general_purpose::STANDARD.decode(&encrypted.ciphertext).unwrap();
        let nonce = general_purpose::STANDARD.decode(&encrypted.nonce).unwrap();

        assert_eq!(nonce.len(), NONCE_LENGTH);
        // The text, then a 16-byte tag
        assert_eq!(ciphertext.len(), "A note, café, 日本語".len() + 16);
        assert!(encrypted.tag.is_empty());
    }

    #[test]
    fn hashes_are_the_ones_they_always_were() {
        let service = CryptoService::new();
        // SHA-256("abc"), from FIPS 180-2
        assert_eq!(service.hash("abc"), "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=");

        let note = crate::models::Note::new("Known content".to_string());
        assert_eq!(service.compute_content_hash(&note, &KNOWN_KEY), "tjCyyphzLF6SWccfKXbjzBmYBfNI9S7/nX3Bu9yX6eg=");
    }

    #[test]
    fn test_key_derivation() {
        let service = CryptoService::new();
        let password = test_password();
        let salt = service.generate_salt();

        let key1 = service.derive_key(&password, &salt, 100_000).unwrap();
        let key2 = service.derive_key(&password, &salt, 100_000).unwrap();

        // Same password and salt should produce same key
        assert_eq!(key1, key2);

        // Different password should produce different key
        let key3 = service.derive_key(&format!("different_{}", password), &salt, 100_000).unwrap();
        assert_ne!(key1, key3);
    }

    #[test]
    fn test_text_encryption_decryption() {
        let service = CryptoService::new();
        let salt = service.generate_salt();
        let key = service.derive_key(&test_password(), &salt, 100_000).unwrap();

        let plaintext = "Hello, World! This is a test message.";
        let encrypted = service.encrypt_text(plaintext, &key).unwrap();
        let decrypted = service.decrypt_text(&encrypted, &key).unwrap();

        assert_eq!(plaintext, decrypted);
    }

    #[test]
    fn test_binary_encryption_decryption() {
        let service = CryptoService::new();
        let salt = service.generate_salt();
        let key = service.derive_key(&test_password(), &salt, 100_000).unwrap();

        let data = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        let encrypted = service.encrypt_binary(&data, &key).unwrap();
        let decrypted = service.decrypt_binary(&encrypted, &key).unwrap();

        assert_eq!(data, decrypted);
    }

    #[test]
    fn test_wrong_key_decryption_fails() {
        let service = CryptoService::new();
        let salt = service.generate_salt();
        // Intentionally different passwords to verify key mismatch detection
        let password = test_password();
        let key1 = service.derive_key(&password, &salt, 100_000).unwrap();
        let key2 = service.derive_key(&format!("wrong_{}", password), &salt, 100_000).unwrap();

        let plaintext = "Secret message";
        let encrypted = service.encrypt_text(plaintext, &key1).unwrap();

        // Should fail with wrong key
        assert!(service.decrypt_text(&encrypted, &key2).is_err());
    }

    #[test]
    fn test_json_encryption_decryption() {
        use serde::{Deserialize, Serialize};

        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct TestData {
            name: String,
            value: i32,
            tags: Vec<String>,
        }

        let service = CryptoService::new();
        let salt = service.generate_salt();
        let key = service.derive_key(&test_password(), &salt, 100_000).unwrap();

        let data = TestData {
            name: "Test".to_string(),
            value: 42,
            tags: vec!["tag1".to_string(), "tag2".to_string()],
        };

        let encrypted = service.encrypt_json(&data, &key).unwrap();
        let decrypted: TestData = service.decrypt_json(&encrypted, &key).unwrap();

        assert_eq!(data, decrypted);
    }

    #[test]
    fn test_hash() {
        let service = CryptoService::new();
        let data = "test data";

        let hash1 = service.hash(data);
        let hash2 = service.hash(data);

        // Same data should produce same hash
        assert_eq!(hash1, hash2);

        // Different data should produce different hash
        let hash3 = service.hash("different data");
        assert_ne!(hash1, hash3);

        // Hash should be base64
        assert!(general_purpose::STANDARD.decode(&hash1).is_ok());
    }

    // ===== Hash Chain Tests =====

    #[test]
    fn test_update_hash_chain_empty_parent() {
        let hash = "abc123";
        let chain = update_hash_chain(hash, None);

        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0], hash);
    }

    #[test]
    fn test_update_hash_chain_with_parent() {
        let current = "new_hash";
        let parent = vec!["parent1".to_string(), "parent2".to_string()];
        let chain = update_hash_chain(current, Some(&parent));

        assert_eq!(chain.len(), 3);
        assert_eq!(chain[0], current);
        assert_eq!(chain[1], "parent1");
        assert_eq!(chain[2], "parent2");
    }

    #[test]
    fn test_update_hash_chain_truncates_at_max_length() {
        // Create a parent chain at max length
        let parent: Vec<String> = (0..MAX_HASH_CHAIN_LENGTH)
            .map(|i| format!("hash_{}", i))
            .collect();

        let current = "new_hash";
        let chain = update_hash_chain(current, Some(&parent));

        // Should still be MAX_HASH_CHAIN_LENGTH (new hash replaces oldest)
        assert_eq!(chain.len(), MAX_HASH_CHAIN_LENGTH);
        assert_eq!(chain[0], current);
        // Last element should be hash_48 (not hash_49 which was truncated)
        assert_eq!(chain[MAX_HASH_CHAIN_LENGTH - 1], "hash_48");
    }

    #[test]
    fn test_update_hash_chain_empty_parent_slice() {
        let current = "new_hash";
        let empty: Vec<String> = vec![];
        let chain = update_hash_chain(current, Some(&empty));

        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0], current);
    }

    #[test]
    fn test_find_common_ancestor_basic() {
        let chain_a = vec!["a1".to_string(), "common".to_string(), "old".to_string()];
        let chain_b = vec!["b1".to_string(), "b2".to_string(), "common".to_string()];

        let ancestor = find_common_ancestor(&chain_a, &chain_b);
        assert_eq!(ancestor, Some("common".to_string()));
    }

    #[test]
    fn test_find_common_ancestor_first_match() {
        // Should return the first match from chain_a's perspective
        let chain_a = vec!["a1".to_string(), "first".to_string(), "second".to_string()];
        let chain_b = vec!["b1".to_string(), "second".to_string(), "first".to_string()];

        let ancestor = find_common_ancestor(&chain_a, &chain_b);
        // "first" appears first in chain_a and is in chain_b
        assert_eq!(ancestor, Some("first".to_string()));
    }

    #[test]
    fn test_find_common_ancestor_no_common() {
        let chain_a = vec!["a1".to_string(), "a2".to_string()];
        let chain_b = vec!["b1".to_string(), "b2".to_string()];

        let ancestor = find_common_ancestor(&chain_a, &chain_b);
        assert_eq!(ancestor, None);
    }

    #[test]
    fn test_find_common_ancestor_identical_chains() {
        let chain = vec!["h1".to_string(), "h2".to_string(), "h3".to_string()];

        let ancestor = find_common_ancestor(&chain, &chain);
        // First element should be the common ancestor
        assert_eq!(ancestor, Some("h1".to_string()));
    }

    #[test]
    fn test_find_common_ancestor_empty_chains() {
        let empty: Vec<String> = vec![];
        let chain = vec!["h1".to_string()];

        assert_eq!(find_common_ancestor(&empty, &chain), None);
        assert_eq!(find_common_ancestor(&chain, &empty), None);
        assert_eq!(find_common_ancestor(&empty, &empty), None);
    }

    #[test]
    fn test_find_common_ancestor_single_element() {
        let chain_a = vec!["common".to_string()];
        let chain_b = vec!["common".to_string()];

        let ancestor = find_common_ancestor(&chain_a, &chain_b);
        assert_eq!(ancestor, Some("common".to_string()));
    }

    // ===== Envelope Encryption Tests =====

    #[test]
    fn test_generate_master_key() {
        let service = CryptoService::new();
        let key1 = service.generate_master_key();
        let key2 = service.generate_master_key();

        // Random keys should be different
        assert_ne!(key1, key2);
        assert_eq!(key1.len(), 32);
    }

    #[test]
    fn test_wrap_unwrap_master_key() {
        let service = CryptoService::new();
        let master_key = service.generate_master_key();
        let salt = service.generate_salt();
        let wrapping_key = service.derive_key(&test_password(), &salt, 100_000).unwrap();

        let wrapped = service.wrap_master_key(&wrapping_key, &master_key).unwrap();
        let unwrapped = service.unwrap_master_key(&wrapping_key, &wrapped).unwrap();

        assert_eq!(master_key, unwrapped);
    }

    #[test]
    fn test_wrap_unwrap_wrong_key_fails() {
        let service = CryptoService::new();
        let master_key = service.generate_master_key();
        let salt = service.generate_salt();
        let wrapping_key = service.derive_key(&test_password(), &salt, 100_000).unwrap();
        let wrong_key = service.derive_key(&format!("wrong_{}", test_password()), &salt, 100_000).unwrap();

        let wrapped = service.wrap_master_key(&wrapping_key, &master_key).unwrap();
        assert!(service.unwrap_master_key(&wrong_key, &wrapped).is_err());
    }

    #[test]
    fn test_derive_wrapping_key_deterministic() {
        let service = CryptoService::new();
        // UUID is 36 chars = 36 bytes >= 32
        let user_id = "550e8400-e29b-41d4-a716-446655440000";
        let password = test_password();

        let key1 = service.derive_wrapping_key(&password, user_id).unwrap();
        let key2 = service.derive_wrapping_key(&password, user_id).unwrap();

        assert_eq!(key1, key2);

        // Different userId should produce different key
        let key3 = service.derive_wrapping_key(&password, "660e8400-e29b-41d4-a716-446655440000").unwrap();
        assert_ne!(key1, key3);
    }

    /// One key for the tests below, generated at runtime as a key should be.
    fn hash_key() -> &'static [u8; KEY_LENGTH] {
        static KEY: std::sync::OnceLock<[u8; KEY_LENGTH]> = std::sync::OnceLock::new();
        KEY.get_or_init(|| CryptoService::new().generate_master_key())
    }

    /// The server sees this hash. A plain hash of the text would let it test guesses.
    #[test]
    fn a_content_hash_depends_on_the_key() {
        use crate::models::Note;

        let service = CryptoService::new();
        let note = Note::new("Short note".to_string());
        let other_key = service.generate_master_key();

        assert_ne!(
            service.compute_content_hash(&note, hash_key()),
            service.compute_content_hash(&note, &other_key),
        );
    }

    #[test]
    fn test_compute_content_hash_deterministic() {
        use crate::models::Note;

        let service = CryptoService::new();
        let note = Note::new("Test content".to_string());

        let hash1 = service.compute_content_hash(&note, hash_key());
        let hash2 = service.compute_content_hash(&note, hash_key());

        // Same note should produce same hash
        assert_eq!(hash1, hash2);

        // Hash should be valid base64
        assert!(general_purpose::STANDARD.decode(&hash1).is_ok());
    }

    #[test]
    fn test_compute_content_hash_differs_by_content() {
        use crate::models::Note;

        let service = CryptoService::new();

        let note1 = Note::new("Content A".to_string());
        let mut note2 = Note::new("Content B".to_string());

        // Use same ID to isolate content difference
        note2.id = note1.id.clone();

        let hash1 = service.compute_content_hash(&note1, hash_key());
        let hash2 = service.compute_content_hash(&note2, hash_key());

        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_compute_content_hash_differs_by_tags() {
        use crate::models::Note;

        let service = CryptoService::new();

        let mut note1 = Note::new("Same content".to_string());
        note1.tags = vec!["tag1".to_string()];

        let mut note2 = Note::new("Same content".to_string());
        note2.id = note1.id.clone();
        note2.tags = vec!["tag2".to_string()];

        let hash1 = service.compute_content_hash(&note1, hash_key());
        let hash2 = service.compute_content_hash(&note2, hash_key());

        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_compute_content_hash_differs_by_pinned() {
        use crate::models::Note;

        let service = CryptoService::new();

        let mut note1 = Note::new("Same content".to_string());
        note1.pinned = false;

        let mut note2 = Note::new("Same content".to_string());
        note2.id = note1.id.clone();
        note2.pinned = true;

        let hash1 = service.compute_content_hash(&note1, hash_key());
        let hash2 = service.compute_content_hash(&note2, hash_key());

        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_compute_content_hash_ignores_timestamps() {
        use crate::models::Note;
        use chrono::Duration;

        let service = CryptoService::new();

        let note1 = Note::new("Same content".to_string());
        let mut note2 = Note::new("Same content".to_string());
        note2.id = note1.id.clone();
        note2.created_at = note1.created_at + Duration::hours(1);
        note2.modified_at = note1.modified_at + Duration::hours(1);

        let hash1 = service.compute_content_hash(&note1, hash_key());
        let hash2 = service.compute_content_hash(&note2, hash_key());

        // Timestamps should not affect hash
        assert_eq!(hash1, hash2);
    }
}
