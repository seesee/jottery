//! OS keychain password storage backend
//!
//! This uses the system keychain for secure password storage:
//! - macOS: Keychain (requires codesigned app for reliable persistence)
//! - Windows: Credential Manager
//! - Linux: Secret Service (via D-Bus)
//!
//! NOTE: On macOS, unsigned apps have issues with keychain access controls.
//! The keychain restricts access to the binary that created the entry, so
//! rebuilding the app can cause access failures. For unsigned apps on macOS,
//! file-based storage is used instead.
//!
//! Releases up to 1.5.0 used keyring 3. The stores here look where it did, so a password it
//! stored is found and updated in place: a generic password for the service and account in
//! the login keychain on macOS, `database-password.jottery-tui` in Credential Manager, and
//! an item with those `service` and `username` attributes in the Secret Service. Asking for
//! other modifiers when building the entry could lose sight of it.

use anyhow::{Context, Result};
use keyring_core::{api::CredentialStoreApi, Entry, Error};

use super::{PasswordStorage, RetrieveResult, StorageBackendType};

/// Service name for keychain entries
const SERVICE_NAME: &str = "jottery-tui";
/// Username/account for keychain entries
const ACCOUNT_NAME: &str = "database-password";

/// The entry for a service in the system's own store.
///
/// On Linux this connects to the Secret Service, so it fails where there is none.
fn system_entry(service: &str) -> keyring_core::Result<Entry> {
    #[cfg(target_os = "macos")]
    let store = apple_native_keyring_store::keychain::Store::new()?;
    #[cfg(windows)]
    let store = windows_native_keyring_store::Store::new()?;
    #[cfg(all(unix, not(target_os = "macos")))]
    let store = zbus_secret_service_keyring_store::Store::new()?;

    store.build(service, ACCOUNT_NAME, None)
}

/// Whether a first password would have somewhere to go.
///
/// A Secret Service can be running with no default collection, as on a server where nobody
/// has signed in to a desktop. The store only finds out when it saves, by which time the
/// user has been told the password goes in the keychain.
fn can_store() -> Result<()> {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use secret_service::{blocking::SecretService, EncryptionType};
        SecretService::connect(EncryptionType::Dh)?.get_default_collection()?;
    }
    Ok(())
}

type OpenEntry = Box<dyn Fn() -> keyring_core::Result<Entry> + Send + Sync>;

/// Keychain-based password storage
///
/// Uses the OS keychain for secure password storage.
pub struct KeychainStorage {
    /// Opens the entry afresh for each use. The Secret Service store keeps one D-Bus
    /// connection for as long as it lives, and the keyring may restart while we run.
    open: OpenEntry,
}

impl KeychainStorage {
    /// Create a new keychain storage backend
    ///
    /// Returns an error if the keychain is not available or not functional on this system.
    pub fn new() -> Result<Self> {
        // On macOS, unsigned apps can't reliably use keychain across app rebuilds
        // due to access control list (ACL) restrictions. Fall back to file storage.
        #[cfg(target_os = "macos")]
        {
            // Check if the app appears to be codesigned
            if !Self::is_likely_codesigned() {
                return Err(anyhow::anyhow!(
                    "Keychain not available for unsigned macOS apps (ACL restrictions). \
                     Codesign the app for keychain support."
                ));
            }
        }

        Self::with_entry(Box::new(|| system_entry(SERVICE_NAME)), can_store)
    }

    /// Storage in the entry that `open` gives, once it's known to work. `can_store` is
    /// asked when nothing is stored yet.
    fn with_entry(open: OpenEntry, can_store: fn() -> Result<()>) -> Result<Self> {
        let entry = open().context("Failed to create keychain entry")?;

        // Test that we can actually use the keychain
        match entry.get_password() {
            Ok(_) => {} // Password exists, keychain works
            Err(Error::NoEntry) => {
                can_store().context("Keychain has nowhere to store a password")?
            }
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "Keychain access test failed: {}",
                    e
                ));
            }
        }

        Ok(Self { open })
    }

    /// Check if the app is properly codesigned (not ad-hoc) for macOS keychain access
    ///
    /// Ad-hoc signatures (created automatically by the linker) don't provide stable
    /// identity for keychain access control lists. When an app is rebuilt, the ad-hoc
    /// signature changes, causing keychain access failures.
    ///
    /// This function returns true only for:
    /// 1. Apps running from an .app bundle (assumed to be properly signed for distribution)
    /// 2. Apps with a proper Developer ID signature (has TeamIdentifier)
    #[cfg(target_os = "macos")]
    fn is_likely_codesigned() -> bool {
        if let Ok(exe_path) = std::env::current_exe() {
            // If running from an .app bundle, assume properly signed for distribution
            let path_str = exe_path.to_string_lossy();
            if path_str.contains(".app/Contents/MacOS/") {
                return true;
            }

            // Check if the binary has a proper signature (not ad-hoc)
            // A properly signed binary will have a TeamIdentifier
            if let Ok(output) = crate::child::command("codesign")
                .args(["-dvv"])
                .arg(&exe_path)
                .stderr(std::process::Stdio::piped())
                .output()
            {
                let stderr = String::from_utf8_lossy(&output.stderr);
                // Check for adhoc signature (linker-signed binaries)
                if stderr.contains("adhoc") || stderr.contains("Signature=adhoc") {
                    tracing::debug!("Detected ad-hoc signature, keychain not reliable");
                    return false;
                }
                // Check for TeamIdentifier - properly signed apps have this
                if stderr.contains("TeamIdentifier=") && !stderr.contains("TeamIdentifier=not set")
                {
                    return true;
                }
            }
        }
        false
    }
}

impl PasswordStorage for KeychainStorage {
    fn store(&self, password: &str) -> Result<()> {
        (self.open)()
            .and_then(|entry| entry.set_password(password))
            .context("Failed to store password in keychain")?;

        // Read it back through a new entry, as the next run would. A store that doesn't
        // persist says it worked, and the user finds out at the next start.
        let stored = (self.open)()
            .and_then(|entry| entry.get_password())
            .context("The keychain didn't keep the password")?;
        if stored != password {
            anyhow::bail!("The keychain didn't keep the password");
        }

        Ok(())
    }

    fn retrieve(&self) -> RetrieveResult {
        match (self.open)().and_then(|entry| entry.get_password()) {
            Ok(password) => RetrieveResult::Found(password),
            Err(Error::NoEntry) => RetrieveResult::NotFound,
            Err(e) => RetrieveResult::Error(anyhow::anyhow!("Keychain error: {}", e)),
        }
    }

    fn delete(&self) -> Result<()> {
        match (self.open)().and_then(|entry| entry.delete_credential()) {
            Ok(()) => Ok(()),
            Err(Error::NoEntry) => Ok(()), // Already deleted, that's fine
            Err(e) => Err(anyhow::anyhow!("Failed to delete from keychain: {}", e)),
        }
    }

    fn backend_type(&self) -> StorageBackendType {
        StorageBackendType::Keychain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::mock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn new_password() -> String {
        uuid::Uuid::new_v4().to_string()
    }

    fn unavailable() -> Error {
        Error::PlatformFailure("no Secret Service".into())
    }

    fn locked() -> Error {
        Error::NoStorageAccess("the keyring is locked".into())
    }

    fn entry_in(store: &mock::Store) -> Entry {
        store.build(SERVICE_NAME, ACCOUNT_NAME, None).unwrap()
    }

    /// Makes the next call on the store's entry fail.
    fn fail_next(store: &mock::Store, error: Error) {
        let entry = entry_in(store);
        entry.as_any().downcast_ref::<mock::Cred>().unwrap().set_error(error);
    }

    fn storage_in(store: &Arc<mock::Store>) -> Result<KeychainStorage> {
        let store = store.clone();
        KeychainStorage::with_entry(Box::new(move || Ok(entry_in(&store))), || Ok(()))
    }

    fn assert_round_trip(storage: &KeychainStorage) {
        assert!(matches!(storage.retrieve(), RetrieveResult::NotFound));

        // The second one replaces the first
        for password in [new_password(), new_password()] {
            storage.store(&password).unwrap();
            match storage.retrieve() {
                RetrieveResult::Found(found) => assert!(found == password),
                _ => panic!("the stored password wasn't found"),
            }
        }

        storage.delete().unwrap();
        assert!(matches!(storage.retrieve(), RetrieveResult::NotFound));
        // Nothing left to delete is fine
        storage.delete().unwrap();
    }

    #[test]
    fn round_trip() {
        let storage = storage_in(&mock::Store::new().unwrap()).unwrap();
        assert_round_trip(&storage);
        assert_eq!(storage.backend_type(), StorageBackendType::Keychain);
        assert!(storage.backend_type().is_secure());
    }

    #[test]
    fn a_password_already_there_is_found() {
        let store = mock::Store::new().unwrap();
        let password = new_password();
        entry_in(&store).set_password(&password).unwrap();

        // With something stored there's no question of where a first one would go
        let opened = store.clone();
        let storage = KeychainStorage::with_entry(
            Box::new(move || Ok(entry_in(&opened))),
            || anyhow::bail!("not asked"),
        )
        .unwrap();
        assert!(matches!(storage.retrieve(), RetrieveResult::Found(found) if found == password));
    }

    #[test]
    fn a_store_that_cannot_be_reached_is_unavailable() {
        assert!(KeychainStorage::with_entry(Box::new(|| Err(unavailable())), || Ok(())).is_err());
    }

    #[test]
    fn a_store_that_cannot_be_read_is_unavailable() {
        for error in [locked(), unavailable(), Error::Ambiguous(Vec::new())] {
            let store = mock::Store::new().unwrap();
            fail_next(&store, error);
            assert!(storage_in(&store).is_err());
        }
    }

    #[test]
    fn a_store_with_nowhere_to_put_a_password_is_unavailable() {
        let store = mock::Store::new().unwrap();
        let storage = KeychainStorage::with_entry(
            Box::new(move || Ok(entry_in(&store))),
            || anyhow::bail!("no default collection"),
        );
        assert!(storage.is_err());
    }

    #[test]
    fn errors_after_the_start_are_reported_and_pass() {
        let store = mock::Store::new().unwrap();
        let storage = storage_in(&store).unwrap();
        let password = new_password();
        storage.store(&password).unwrap();

        fail_next(&store, locked());
        assert!(matches!(storage.retrieve(), RetrieveResult::Error(_)));
        fail_next(&store, locked());
        assert!(storage.store(&new_password()).is_err());
        fail_next(&store, locked());
        assert!(storage.delete().is_err());

        // An error isn't "no password": it's still there once the store answers again
        assert!(matches!(storage.retrieve(), RetrieveResult::Found(found) if found == password));
    }

    #[test]
    fn a_store_that_goes_away_is_an_error_and_can_come_back() {
        let store = mock::Store::new().unwrap();
        let gone = Arc::new(AtomicBool::new(false));
        let (opened, is_gone) = (store.clone(), gone.clone());
        let storage = KeychainStorage::with_entry(
            Box::new(move || {
                if is_gone.load(Ordering::Relaxed) {
                    return Err(unavailable());
                }
                Ok(entry_in(&opened))
            }),
            || Ok(()),
        )
        .unwrap();

        gone.store(true, Ordering::Relaxed);
        assert!(matches!(storage.retrieve(), RetrieveResult::Error(_)));
        assert!(storage.store(&new_password()).is_err());
        assert!(storage.delete().is_err());

        gone.store(false, Ordering::Relaxed);
        assert_round_trip(&storage);
    }

    #[test]
    fn a_store_that_forgets_is_an_error() {
        // A new store each time, as a mock that doesn't persist would look to the next run
        let storage = KeychainStorage::with_entry(
            Box::new(|| Ok(entry_in(&*mock::Store::new()?))),
            || Ok(()),
        )
        .unwrap();
        assert!(storage.store(&new_password()).is_err());
    }

    /// The system's real store, under a service name of its own so that it can't touch a
    /// password Jottery has stored. It needs a keychain, and may ask to unlock it:
    /// cargo test --bin jottery system_store -- --ignored
    #[test]
    #[ignore]
    fn system_store_round_trip() {
        let service = format!("jottery-tui-test-{}", uuid::Uuid::new_v4());
        let storage =
            KeychainStorage::with_entry(Box::new(move || system_entry(&service)), can_store)
                .expect("Keychain should be available");
        assert_round_trip(&storage);
    }
}
