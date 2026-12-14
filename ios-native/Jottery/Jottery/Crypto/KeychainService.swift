import Foundation
import Security
import LocalAuthentication

/// Keychain wrapper for storing API keys and biometric-protected encryption keys.
///
/// Two distinct items:
/// 1. **API key** — stored as a generic password, readable while the device is
///    unlocked, no biometric protection.
/// 2. **Biometric key** — master key bytes, protected by `.biometryCurrentSet`.
enum KeychainService {

    // MARK: - Service Identifiers

    static let service = "com.jottery.ios"
    private static let apiKeyAccount = "sync-api-key"
    private static let biometricKeyAccount = "biometric-master-key"
    private static let clientIdAccount = "sync-client-id"

    // MARK: - Everything

    /// Remove every item this app has stored. iOS keeps Keychain items when an
    /// app is deleted, so this is how the next install lets go of them.
    static func deleteAll() {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
        ]
        SecItemDelete(query as CFDictionary)
    }

    // MARK: - API Key

    /// Store the sync API key.
    static func storeAPIKey(_ apiKey: String) throws {
        let data = Data(apiKey.utf8)
        try store(data: data, account: apiKeyAccount)
    }

    /// Retrieve the sync API key.
    static func retrieveAPIKey() -> String? {
        guard let data = retrieve(account: apiKeyAccount) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    /// Delete the sync API key.
    static func deleteAPIKey() {
        delete(account: apiKeyAccount)
    }

    // MARK: - Client ID

    // The client id is no longer kept here: it was written at registration and
    // never read, as the database has its own copy. Items left by versions up
    // to 1.3.1 are still removed on disconnect and wipe.

    /// Delete the sync client ID.
    static func deleteClientId() {
        delete(account: clientIdAccount)
    }

    // MARK: - Biometric Master Key

    /// Store the master key bytes protected by biometrics.
    static func storeBiometricKey(_ keyData: Data) throws {
        // Delete existing item first
        deleteBiometricKey()

        guard let access = biometricAccessControl() else {
            throw KeychainError.accessControlCreationFailed
        }

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: biometricKeyAccount,
            kSecValueData as String: keyData,
            kSecAttrAccessControl as String: access,
        ]

        let status = SecItemAdd(query as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw KeychainError.storeFailed(status)
        }
    }

    /// Who may read the stored master key: this device only, only while it has
    /// a passcode, and only the faces or fingers enrolled when it was stored.
    /// Enrolling another makes the item unreadable, so a new face can't open
    /// the vault.
    static func biometricAccessControl() -> SecAccessControl? {
        SecAccessControlCreateWithFlags(
            kCFAllocatorDefault,
            kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly,
            .biometryCurrentSet,
            nil
        )
    }

    /// Retrieve the biometric-protected master key. Triggers Face ID / Touch ID.
    static func retrieveBiometricKey() async throws -> Data {
        return try await withCheckedThrowingContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                let context = LAContext()
                context.localizedReason = L.unlockBiometricReason

                let query: [String: Any] = [
                    kSecClass as String: kSecClassGenericPassword,
                    kSecAttrService as String: service,
                    kSecAttrAccount as String: biometricKeyAccount,
                    kSecReturnData as String: true,
                    kSecUseAuthenticationContext as String: context,
                ]

                var result: AnyObject?
                let status = SecItemCopyMatching(query as CFDictionary, &result)

                if status == errSecSuccess, let data = result as? Data {
                    continuation.resume(returning: data)
                } else {
                    continuation.resume(throwing: KeychainError.retrieveFailed(status))
                }
            }
        }
    }

    /// Check if a biometric key exists.
    static func hasBiometricKey() -> Bool {
        let context = LAContext()
        context.interactionNotAllowed = true

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: biometricKeyAccount,
            kSecUseAuthenticationContext as String: context,
        ]

        let status = SecItemCopyMatching(query as CFDictionary, nil)
        // errSecInteractionNotAllowed means the item exists but needs biometric
        return status == errSecSuccess || status == errSecInteractionNotAllowed
    }

    /// Delete the biometric key.
    static func deleteBiometricKey() {
        delete(account: biometricKeyAccount)
    }

    // MARK: - Private Helpers

    /// The class every plain item is stored in.
    /// Only while the device is unlocked, and never in a backup or on another
    /// device. Nothing here is needed in the background: sync runs with the
    /// vault open, and the app has no background modes.
    static var itemAccessibility: CFString { kSecAttrAccessibleWhenUnlockedThisDeviceOnly }

    /// Internal, so tests can use an account of their own.
    static func store(data: Data, account: String) throws {
        // Delete existing first
        delete(account: account)

        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecValueData as String: data,
            kSecAttrAccessible as String: itemAccessibility,
        ]

        let status = SecItemAdd(query as CFDictionary, nil)
        guard status == errSecSuccess else {
            throw KeychainError.storeFailed(status)
        }
    }

    /// When an item can be read (`kSecAttrAccessible`), or nil if there is none.
    static func accessibility(account: String) -> String? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnAttributes as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]
        var result: AnyObject?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
              let attributes = result as? [String: Any] else { return nil }
        return attributes[kSecAttrAccessible as String] as? String
    }

    /// Move an item stored by an earlier version to today's class.
    /// The value is untouched.
    static func tighten(account: String) {
        guard let current = accessibility(account: account), current != itemAccessibility as String else { return }
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemUpdate(query as CFDictionary, [kSecAttrAccessible as String: itemAccessibility] as CFDictionary)
    }

    /// Versions up to 1.3.1 stored the API key readable on a locked phone
    /// (after first unlock). Called when sync starts, which is with the device
    /// unlocked, so an existing install moves over without signing in again.
    static func tightenAPIKey() {
        tighten(account: apiKeyAccount)
    }

    static func retrieve(account: String) -> Data? {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne,
        ]

        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess else { return nil }
        return result as? Data
    }

    static func delete(account: String) {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        SecItemDelete(query as CFDictionary)
    }
}

enum KeychainError: LocalizedError {
    case accessControlCreationFailed
    case storeFailed(OSStatus)
    case retrieveFailed(OSStatus)

    var errorDescription: String? {
        switch self {
        case .accessControlCreationFailed:
            return L.keychainErrorAccessControl
        case .storeFailed(let status):
            return L.keychainErrorStore(Int(status))
        case .retrieveFailed(let status):
            return L.keychainErrorRetrieve(Int(status))
        }
    }
}
