import CryptoKit
import Foundation

/// The fields of a sealed body that this client doesn't know, as a note, a version
/// or a saved search stores them: encrypted like its content, as they can hold
/// anything a later version puts there. Nil when there are none.
enum ExtraFields {
    static func seal(_ extra: BodyExtra, key: SymmetricKey) throws -> String? {
        guard !extra.isEmpty else { return nil }
        return try CryptoService.serializeEncryptedJSON(CryptoService.encryptJSON(extra, key: key))
    }

    static func open(_ stored: String?, key: SymmetricKey) throws -> BodyExtra {
        guard let stored else { return [:] }
        return try CryptoService.decryptJSON(CryptoService.parseEncryptedJSON(stored), key: key)
    }
}
