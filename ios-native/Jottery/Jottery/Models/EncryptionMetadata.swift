import CryptoKit
import Foundation
import GRDB

/// Encryption setup metadata — stored once in the `encryption_metadata` table.
struct EncryptionMetadata: Codable, FetchableRecord, PersistableRecord {
    static let databaseTableName = "encryption_metadata"

    var id: Int = 1
    var salt: String           // Base64-encoded 32-byte salt
    var iterations: Int
    var createdAt: String      // ISO 8601
    var algorithm: String      // "AES-256-GCM"
    var verification: String?  // Encrypted known plaintext for password verification

    // Envelope encryption fields (post-migration)
    var envelopeVersion: Int?       // 1 = envelope active
    var deviceSalt: String?         // Base64-encoded per-device salt
    var localWrappedMaster: String? // JSON {"ciphertext":"...","iv":"..."}
    var wrappingKdfVersion: Int?    // 1 = PBKDF2

    enum CodingKeys: String, CodingKey {
        case id
        case salt
        case iterations
        case createdAt = "created_at"
        case algorithm
        case verification
        case envelopeVersion = "envelope_version"
        case deviceSalt = "device_salt"
        case localWrappedMaster = "local_wrapped_master"
        case wrappingKdfVersion = "wrapping_kdf_version"
    }

    /// The known plaintext used for password verification.
    static let verificationPlaintext = "jottery-vault-ok"

    /// Salt as raw bytes.
    var saltData: Data? {
        Data(base64Encoded: salt)
    }

    /// Whether the vault had the same password when `other` was read, and the same key: a change of
    /// either makes a new salt.
    func hasSameLock(as other: EncryptionMetadata) -> Bool {
        salt == other.salt && deviceSalt == other.deviceSalt
    }

    /// Whether `key` is the vault's that this is of, by the verification token. Nil if it has none, as some
    /// old vaults don't until their next unlock.
    func isOpened(by key: SymmetricKey) -> Bool? {
        verification.map { Self.isToken($0, of: key) }
    }

    static func isToken(_ json: String, of key: SymmetricKey) -> Bool {
        (try? CryptoService.decryptText(CryptoService.parseEncryptedJSON(json), key: key)) == verificationPlaintext
    }

    /// The stored count as key derivation takes it, or nil if the row is
    /// damaged: a negative number or one past 32 bits would otherwise trap.
    var iterationCount: UInt32? {
        UInt32(exactly: iterations)
    }

    /// Create metadata for a new vault.
    static func new(salt: Data, iterations: UInt32, verification: String) -> EncryptionMetadata {
        EncryptionMetadata(
            salt: salt.base64EncodedString(),
            iterations: Int(iterations),
            createdAt: ISO8601DateFormatter.jottery.string(from: Date()),
            algorithm: "AES-256-GCM",
            verification: verification
        )
    }

    /// Create metadata for a new vault in envelope format, complete in one record.
    static func newEnvelope(deviceSalt: Data, localWrappedMaster: String, verification: String) -> EncryptionMetadata {
        EncryptionMetadata(
            salt: "",
            iterations: 0,
            createdAt: ISO8601DateFormatter.jottery.string(from: Date()),
            algorithm: "AES-256-GCM",
            verification: verification,
            envelopeVersion: 1,
            deviceSalt: deviceSalt.base64EncodedString(),
            localWrappedMaster: localWrappedMaster,
            wrappingKdfVersion: CryptoService.wrappingKdfVersion
        )
    }
}
