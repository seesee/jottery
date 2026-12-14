import Foundation
import Testing

@testable import Jottery

/// iOS keeps Keychain items when an app is deleted, so someone who deleted Jottery
/// to remove their notes left the master key and API key on the phone (R2-105).
@MainActor
struct KeychainLeftoverTests {

    /// A database of its own, with a recording stand-in for the Keychain: other
    /// tests run alongside this one, and the real items are shared between them.
    private func openDatabase(at path: String, into state: AppState) throws -> Bool {
        var forgot = false
        try state.initialise(database: DatabaseManager(path: path), forgetEarlierInstall: { forgot = true })
        return forgot
    }

    private func temporaryPath() throws -> String {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-keychain-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.appendingPathComponent("test.db").path
    }

    @Test func aFreshInstallLetsGoOfWhatAnEarlierOneLeft() throws {
        let forgot = try openDatabase(at: temporaryPath(), into: AppState())

        #expect(forgot)
    }

    @Test func aVaultKeepsItsKeychainItems() async throws {
        let path = try temporaryPath()
        let first = AppState()
        _ = try openDatabase(at: path, into: first)
        try await first.createVault(password: "notes-password-correct-horse")

        let forgot = try openDatabase(at: path, into: AppState())

        #expect(!forgot)
    }

    /// A locked device can't open the database, which is no sign of a fresh install.
    @Test func aDatabaseThatWontOpenForgetsNothing() throws {
        let state = AppState()
        var forgot = false
        let unusable = try temporaryPath() + "/not/a/folder/test.db"

        #expect(throws: (any Error).self) {
            try state.initialise(database: DatabaseManager(path: unusable), forgetEarlierInstall: { forgot = true })
        }

        #expect(!forgot)
    }
}

/// The tests that touch the real Keychain, so they run one at a time.
@Suite(.serialized)
struct KeychainDeleteAllTests {

    /// An item as an earlier version stored it, which today's code no longer does.
    private func addItem(_ value: String, account: String, accessible: CFString) throws {
        KeychainService.delete(account: account)
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: KeychainService.service,
            kSecAttrAccount as String: account,
            kSecValueData as String: Data(value.utf8),
            kSecAttrAccessible as String: accessible,
        ]
        #expect(SecItemAdd(query as CFDictionary, nil) == errSecSuccess)
    }

    @Test func deleteAllTakesEverythingTheAppStored() throws {
        let earlierKey = KeychainService.retrieveAPIKey()
        defer {
            if let earlierKey { try? KeychainService.storeAPIKey(earlierKey) }
        }
        try KeychainService.storeAPIKey("left-by-an-earlier-install")
        // Versions before 1.3.2 kept the client id here too.
        try addItem("left-by-an-earlier-install", account: "sync-client-id", accessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly)

        KeychainService.deleteAll()

        #expect(KeychainService.retrieveAPIKey() == nil)
        #expect(KeychainService.retrieve(account: "sync-client-id") == nil)
    }

    // MARK: - Protection (ios-10, ios-17)

    /// Nothing reads the API key while the phone is locked: sync needs the
    /// vault open. And no item may leave the device in a backup.
    @Test func anItemCanOnlyBeReadWhileTheDeviceIsUnlockedAndNeverLeavesIt() throws {
        let account = "test-\(UUID().uuidString)"
        defer { KeychainService.delete(account: account) }

        try KeychainService.store(data: Data("secret".utf8), account: account)

        #expect(KeychainService.accessibility(account: account) == kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String)
        #expect(KeychainService.retrieve(account: account) == Data("secret".utf8))
    }

    @Test func anItemStoredByAnEarlierVersionIsMovedAndKeepsItsValue() throws {
        let account = "test-\(UUID().uuidString)"
        defer { KeychainService.delete(account: account) }
        try addItem("kept", account: account, accessible: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly)

        KeychainService.tighten(account: account)

        #expect(KeychainService.accessibility(account: account) == kSecAttrAccessibleWhenUnlockedThisDeviceOnly as String)
        #expect(KeychainService.retrieve(account: account) == Data("kept".utf8))
    }

    @Test func tighteningWhatIsNotThereAddsNothing() {
        let account = "test-\(UUID().uuidString)"

        KeychainService.tighten(account: account)

        #expect(KeychainService.accessibility(account: account) == nil)
    }

    /// The access control itself can't be read back, only described. Each
    /// weaker one describes differently, so matching the right one means the
    /// stored master key still needs a passcode, this device, and the faces
    /// enrolled when it was stored.
    @Test func theFaceIDKeyNeedsThisDeviceAPasscodeAndTheEnrolledFaces() throws {
        func describe(_ accessible: CFString, _ flags: SecAccessControlCreateFlags) throws -> String {
            String(describing: try #require(SecAccessControlCreateWithFlags(nil, accessible, flags, nil)))
        }
        let used = String(describing: try #require(KeychainService.biometricAccessControl()))
        let right = try describe(kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly, .biometryCurrentSet)

        #expect(used == right)
        #expect(right != (try describe(kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly, .biometryAny)), "any later face")
        #expect(right != (try describe(kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly, .userPresence)), "the passcode alone")
        #expect(right != (try describe(kSecAttrAccessibleWhenUnlockedThisDeviceOnly, .biometryCurrentSet)), "no passcode")
        #expect(right != (try describe(kSecAttrAccessibleWhenUnlocked, .biometryCurrentSet)), "restored to another device")
    }
}
