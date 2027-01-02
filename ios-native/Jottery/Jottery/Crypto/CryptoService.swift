import CryptoKit
import CommonCrypto
import Foundation
import os

/// Encrypted data wire format — JSON: {"ciphertext":"<base64>","iv":"<base64>"}
/// Base64 of ciphertext includes the GCM auth tag (last 16 bytes).
struct EncryptedData: Codable, Equatable {
    let ciphertext: String  // base64(ciphertext + tag)
    let iv: String          // base64(12-byte nonce)
}

/// AES-256-GCM encryption service, byte-for-byte compatible with the web and TUI clients.
///
/// Wire format matches `src/lib/services/crypto.ts` and `tui/src/crypto/service.rs`:
/// - Key derivation: PBKDF2-HMAC-SHA256
/// - Cipher: AES-256-GCM (CryptoKit)
/// - Nonce: 12 random bytes
/// - Ciphertext encoding: base64(ciphertext || 16-byte tag)
/// - JSON: `{"ciphertext":"...","iv":"..."}`
enum CryptoService {

    // MARK: - Constants

    static let keyLength = 32         // 256 bits
    static let saltLength = 32        // 256 bits
    static let defaultIterations: UInt32 = 600_000
    static let minIterations: UInt32 = 100_000
    static let wrappingIterations: UInt32 = 1_000_000
    static let wrappingKdfVersion: Int = 1  // PBKDF2
    static let maxHashChainLength = 50

    // MARK: - Key Derivation

    /// Derive a 256-bit AES key from a password using PBKDF2-HMAC-SHA256.
    /// Uses CommonCrypto (`CCKeyDerivationPBKDF`) for compatibility.
    ///
    /// Throws rather than returning a key made of whatever the buffer held: a
    /// failure here would otherwise put a vault under a key anyone could guess,
    /// with nothing to show for it.
    static func deriveKey(password: String, salt: Data, iterations: UInt32) throws -> SymmetricKey {
        guard !salt.isEmpty else { throw CryptoError.keyDerivationFailed }
        return try pbkdf2(password: password, salt: salt, iterations: max(iterations, minIterations))
    }

    /// PBKDF2 with the count exactly as given, for a caller that has already
    /// refused a bad one. Everything else wants `deriveKey`.
    static func pbkdf2(password: String, salt: Data, iterations: UInt32) throws -> SymmetricKey {
        #if DEBUG
        let isQuick = quickPasswords.withLock { $0.contains(password) }
        let iterations = isQuick ? 1 + iterations % 97 : iterations
        #endif
        let passwordData = Array(password.utf8)
        // An array, as an empty `Data` may have no address to pass
        let saltData = Array(salt)

        var derivedKey = Data(count: keyLength)
        let status = derivedKey.withUnsafeMutableBytes { derivedKeyPtr in
            CCKeyDerivationPBKDF(
                CCPBKDFAlgorithm(kCCPBKDF2),
                passwordData,
                passwordData.count,
                saltData,
                saltData.count,
                CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA256),
                iterations,
                derivedKeyPtr.bindMemory(to: UInt8.self).baseAddress!,
                keyLength
            )
        }
        guard status == kCCSuccess else { throw CryptoError.keyDerivationFailed }
        return SymmetricKey(data: derivedKey)
    }

    #if DEBUG
    /// Passwords of tests that make keys by the thousand. A release hasn't got this.
    static let quickPasswords = OSAllocatedUnfairLock(initialState: Set<String>())
    #endif

    // MARK: - Envelope Encryption

    /// Generate a random 256-bit master key. CryptoKit stops the app if the
    /// system can't supply randomness, where `SecRandomCopyBytes` reports it and
    /// leaves the buffer as it was: a key of zeros, if nobody looks.
    static func generateMasterKey() -> Data {
        randomBytes()
    }

    /// 256 random bits.
    private static func randomBytes() -> Data {
        SymmetricKey(size: .bits256).withUnsafeBytes { Data($0) }
    }

    /// Derive a wrapping key from password + userId (used as salt).
    /// Uses 1M iterations for extra strength — only called during migration/onboard, not daily unlock.
    static func deriveWrappingKey(password: String, userId: String) throws -> SymmetricKey {
        let salt = Data(userId.utf8)
        return try deriveKey(password: password, salt: salt, iterations: wrappingIterations)
    }

    /// Wrap (encrypt) a master key with a wrapping/device key using AES-GCM.
    static func wrapMasterKey(_ masterKeyData: Data, with wrappingKey: SymmetricKey) throws -> EncryptedData {
        try encrypt(masterKeyData, key: wrappingKey)
    }

    /// Unwrap (decrypt) a master key from its encrypted form.
    static func unwrapMasterKey(_ wrapped: EncryptedData, with wrappingKey: SymmetricKey) throws -> Data {
        try decrypt(wrapped, key: wrappingKey)
    }

    // MARK: - Encrypt / Decrypt

    /// Encrypt plaintext to the standard wire format.
    static func encryptText(_ plaintext: String, key: SymmetricKey) throws -> EncryptedData {
        let data = Data(plaintext.utf8)
        return try encrypt(data, key: key)
    }

    /// Decrypt the standard wire format back to plaintext.
    static func decryptText(_ encrypted: EncryptedData, key: SymmetricKey) throws -> String {
        let data = try decrypt(encrypted, key: key)
        guard let text = String(data: data, encoding: .utf8) else {
            throw CryptoError.invalidUTF8
        }
        return text
    }

    /// Encrypt raw data.
    static func encrypt(_ data: Data, key: SymmetricKey) throws -> EncryptedData {
        let nonce = AES.GCM.Nonce()
        let sealed = try AES.GCM.seal(data, using: key, nonce: nonce)

        // CryptoKit puts ciphertext and tag in separate properties.
        // Wire format expects ciphertext || tag concatenated then base64-encoded.
        var combined = sealed.ciphertext
        combined.append(sealed.tag)

        return EncryptedData(
            ciphertext: combined.base64EncodedString(),
            iv: Data(nonce).base64EncodedString()
        )
    }

    /// Decrypt raw data.
    static func decrypt(_ encrypted: EncryptedData, key: SymmetricKey) throws -> Data {
        guard let combinedData = Data(base64Encoded: encrypted.ciphertext),
              let nonceData = Data(base64Encoded: encrypted.iv) else {
            throw CryptoError.invalidBase64
        }

        guard combinedData.count >= 16 else {
            throw CryptoError.ciphertextTooShort
        }

        let ciphertext = combinedData.prefix(combinedData.count - 16)
        let tag = combinedData.suffix(16)

        let nonce = try AES.GCM.Nonce(data: nonceData)
        let sealedBox = try AES.GCM.SealedBox(nonce: nonce, ciphertext: ciphertext, tag: tag)
        return try AES.GCM.open(sealedBox, using: key)
    }

    // MARK: - JSON Helpers

    /// Encrypt a Codable value as JSON.
    static func encryptJSON<T: Encodable>(_ value: T, key: SymmetricKey) throws -> EncryptedData {
        let data = try JSONEncoder().encode(value)
        guard let json = String(data: data, encoding: .utf8) else {
            throw CryptoError.encodingFailed
        }
        return try encryptText(json, key: key)
    }

    /// Decrypt JSON back to a Codable value.
    static func decryptJSON<T: Decodable>(_ encrypted: EncryptedData, key: SymmetricKey) throws -> T {
        let json = try decryptText(encrypted, key: key)
        guard let data = json.data(using: .utf8) else {
            throw CryptoError.invalidUTF8
        }
        return try JSONDecoder().decode(T.self, from: data)
    }

    /// Encrypt a string array (e.g. tags) — JSON-stringify then encrypt.
    static func encryptStringArray(_ strings: [String], key: SymmetricKey) throws -> EncryptedData {
        return try encryptJSON(strings, key: key)
    }

    /// Decrypt a string array.
    static func decryptStringArray(_ encrypted: EncryptedData, key: SymmetricKey) throws -> [String] {
        return try decryptJSON(encrypted, key: key)
    }

    // MARK: - Hashing

    /// SHA-256 hash, returned as standard base64.
    static func hash(_ data: String) -> String {
        let digest = SHA256.hash(data: Data(data.utf8))
        return Data(digest).base64EncodedString()
    }

    /// Compute content hash for conflict detection.
    /// A version token for the note's state, compared only with the values
    /// already in a hash chain: nothing recomputes it to check a stored one.
    /// Each client builds its own differently (the web orders its fields
    /// another way, the TUI uses a keyed HMAC), so it never matches another
    /// client's value for the same note, and needn't. Changing what goes in
    /// changes only hashes taken from then on.
    static func computeContentHash(for note: SyncableNoteFields) -> String {
        var attachmentIds = note.attachmentIds
        attachmentIds.sort()

        var jsonParts: [(String, Any)] = [
            ("archived", note.archived),
            ("attachments", attachmentIds),
            ("content", note.content),
            ("locked", note.locked),
            ("pinned", note.pinned),
            ("showPreview", note.showPreview),
            ("syntaxLanguage", note.syntaxLanguage as Any),
            ("tags", note.tags),
            ("wordWrap", note.wordWrap),
        ]
        // The colour is a change too, as on the web. Only a note that has one
        // gets the key, so a note without a colour hashes as it always did.
        if let color = note.color {
            jsonParts.insert(("color", color), at: 2)
        }

        let json = buildDeterministicJSON(jsonParts)
        return hash(json)
    }

    // MARK: - Hash Chain

    /// Update hash chain by prepending new hash and trimming.
    static func updateHashChain(currentHash: String, parentChain: [String] = []) -> [String] {
        var newChain = [currentHash] + parentChain
        if newChain.count > maxHashChainLength {
            newChain = Array(newChain.prefix(maxHashChainLength))
        }
        return newChain
    }

    /// Find common ancestor between two hash chains.
    static func findCommonAncestor(chainA: [String], chainB: [String]) -> String? {
        let chainBSet = Set(chainB)
        for hash in chainA {
            if chainBSet.contains(hash) {
                return hash
            }
        }
        return nil
    }

    // MARK: - Random Generation

    /// Generate random salt (32 bytes).
    static func generateSalt() -> Data {
        randomBytes()
    }

    /// Generate UUID v4 string.
    static func generateUUID() -> String {
        UUID().uuidString.lowercased()
    }

    // MARK: - Wire Format Helpers

    /// Parse encrypted data from the JSON string stored in the database.
    /// Format: `{"ciphertext":"...","iv":"..."}`
    static func parseEncryptedJSON(_ jsonString: String) throws -> EncryptedData {
        guard let data = jsonString.data(using: .utf8) else {
            throw CryptoError.invalidUTF8
        }
        return try JSONDecoder().decode(EncryptedData.self, from: data)
    }

    /// Serialize encrypted data to JSON string for storage.
    static func serializeEncryptedJSON(_ encrypted: EncryptedData) throws -> String {
        let data = try JSONEncoder().encode(encrypted)
        guard let json = String(data: data, encoding: .utf8) else {
            throw CryptoError.encodingFailed
        }
        return json
    }

    /// Encrypt a single tag into the sync wire format.
    ///
    /// The tag is JSON-encoded first (which wraps it in quotes) so the result
    /// matches what the web client produces, then encrypted and serialised.
    static func encryptTagForSync(_ tag: String, key: SymmetricKey) throws -> String {
        let encoded = try JSONEncoder().encode(tag)
        guard let tagJSON = String(data: encoded, encoding: .utf8) else {
            throw CryptoError.encodingFailed
        }
        let encrypted = try encryptText(tagJSON, key: key)
        return try serializeEncryptedJSON(encrypted)
    }
}

// MARK: - Supporting Types

/// Fields needed for content hash computation.
struct SyncableNoteFields {
    let content: String         // Encrypted content string
    let tags: [String]          // Encrypted tags array
    let attachmentIds: [String]
    let pinned: Bool
    let archived: Bool
    let locked: Bool
    let syntaxLanguage: String?
    let wordWrap: Bool
    let showPreview: Bool
    let color: String?
}

enum CryptoError: LocalizedError {
    case invalidBase64
    case ciphertextTooShort
    case invalidUTF8
    case encodingFailed
    case decryptionFailed
    case keyDerivationFailed

    var errorDescription: String? {
        switch self {
        case .invalidBase64, .ciphertextTooShort, .invalidUTF8: return L.cryptoErrorInvalidData
        case .encodingFailed: return L.cryptoErrorEncodingFailed
        case .keyDerivationFailed: return L.cryptoErrorKeyDerivationFailed
        case .decryptionFailed: return L.cryptoErrorDecryptionFailed
        }
    }
}

// MARK: - Deterministic JSON Builder

/// Build a JSON string with keys in the exact order provided.
/// Matches `JSON.stringify` output for the content hash computation.
private func buildDeterministicJSON(_ pairs: [(String, Any)]) -> String {
    var parts: [String] = []
    for (key, value) in pairs {
        let encodedKey = jsonEncode(key)
        let encodedValue = jsonEncodeValue(value)
        parts.append("\(encodedKey):\(encodedValue)")
    }
    return "{\(parts.joined(separator: ","))}"
}

private func jsonEncode(_ string: String) -> String {
    let escaped = string
        .replacingOccurrences(of: "\\", with: "\\\\")
        .replacingOccurrences(of: "\"", with: "\\\"")
        .replacingOccurrences(of: "\n", with: "\\n")
        .replacingOccurrences(of: "\r", with: "\\r")
        .replacingOccurrences(of: "\t", with: "\\t")
    return "\"\(escaped)\""
}

private func jsonEncodeValue(_ value: Any) -> String {
    switch value {
    case let b as Bool:
        return b ? "true" : "false"
    case let s as String:
        return jsonEncode(s)
    case let arr as [String]:
        let items = arr.map { jsonEncode($0) }.joined(separator: ",")
        return "[\(items)]"
    case is NSNull:
        return "null"
    case let opt as String?:
        if let s = opt {
            return jsonEncode(s)
        }
        return "null"
    default:
        // For optional types that are nil
        if case Optional<Any>.none = value {
            return "null"
        }
        return jsonEncode(String(describing: value))
    }
}
