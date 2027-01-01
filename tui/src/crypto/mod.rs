//! Cryptography module for Jottery TUI
//! Implements AES-256-GCM encryption with PBKDF2 key derivation
//! Matches web app implementation (src/lib/services/crypto.ts)

mod service;
mod key_manager;
pub mod sealed;

pub use service::{find_common_ancestor, update_hash_chain, CryptoService, DEFAULT_ITERATIONS, MAX_HASH_CHAIN_LENGTH, WRAPPING_ITERATIONS, WRAPPING_KDF_VERSION};
pub use key_manager::*;

// Re-export commonly used types
pub use crate::models::encryption::EncryptedData;

/// PBKDF2-SHA256, the one place where a password becomes a key
fn derived(password: &str, salt: &[u8], iterations: u32) -> zeroize::Zeroizing<[u8; 32]> {
    let derive = || {
        let mut key = zeroize::Zeroizing::new([0; 32]);
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password.as_bytes(), salt, iterations, key.as_mut_slice());
        key
    };
    #[cfg(not(test))]
    return derive();
    // Slow on purpose, and the tests ask for the same again and again
    #[cfg(test)]
    {
        type Known = std::collections::HashMap<(String, Vec<u8>, u32), [u8; 32]>;
        static KNOWN: std::sync::LazyLock<std::sync::Mutex<Known>> = std::sync::LazyLock::new(Default::default);
        let name = (password.to_string(), salt.to_vec(), iterations);
        let known = KNOWN.lock().unwrap().get(&name).copied();
        let key = known.unwrap_or_else(|| *derive());
        KNOWN.lock().unwrap().insert(name, key);
        zeroize::Zeroizing::new(key)
    }
}
