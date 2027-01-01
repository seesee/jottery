import CryptoKit
import Foundation

// The sealed sync format: keys, items, files, revision ids and the wrapped sync
// key, as docs/superpowers/specs/2026-12-30-sealed-sync-design.md sets it out.
// docs/sealed-item-fixture.json is the contract with the other clients.
//
// Everything here is pure: no storage, network or clock. Much of what it reads is
// chosen by the server, so every failure is a `SealedDataError`, never a trap.
//
// Runs only for accounts of a server with `SEALED_SYNC`
// (docs/superpowers/plans/2026-12-30-sealed-sync-0-roadmap.md).

private let format = "jottery/2"
private let envelopeVersion: UInt8 = 0x02
private let keyBytes = 32

/// No case carries anything, so no message can hold a key, a password or what was sealed.
enum SealedDataError: Error, Equatable {
    case invalidName
    case unreadable
    case unsupportedKey
    case wrongPassword
}

/// The kinds of item that have revision ids.
enum RevisionKind: String, Sendable {
    case note, search
}

/// What an item is sealed as. It opens under the same three and no others.
struct ItemName: Sendable, Equatable {
    let kind, id, rev: String

    /// By bytes, as sealing is: `==` on the strings would call a composed and a
    /// decomposed é the same name.
    static func == (lhs: ItemName, rhs: ItemName) -> Bool {
        lhs.kind.utf8.elementsEqual(rhs.kind.utf8)
            && lhs.id.utf8.elementsEqual(rhs.id.utf8)
            && lhs.rev.utf8.elementsEqual(rhs.rev.utf8)
    }
}

/// The UTF-8 bytes of the parts with a line feed between each. A line feed inside
/// a part would let one set of names pass for another. The bytes are searched,
/// as "\r\n" is a single `Character` that is not equal to "\n".
private func joined(_ parts: [String]) throws -> Data {
    guard !parts.contains(where: { $0.utf8.contains(0x0A) }) else { throw SealedDataError.invalidName }
    return Data(parts.map { Array($0.utf8) }.joined(separator: [0x0A]))
}

private func base64URL(_ data: Data) -> String {
    data.base64EncodedString()
        .replacingOccurrences(of: "+", with: "-")
        .replacingOccurrences(of: "/", with: "_")
        .replacingOccurrences(of: "=", with: "")
}

/// The 16-byte form of key ids, revision ids and tokens.
private func shortId(_ bytes: some Sequence<UInt8>) -> String {
    base64URL(Data(bytes.prefix(16)))
}

/// The keys derived from a sync key. Printing one shows no key bytes, as
/// `SymmetricKey` doesn't expose them.
struct SyncKeys: Sendable {
    let keyId: String
    // Visible so that the fixture can check them
    let sealKey: SymmetricKey
    let revKey: SymmetricKey

    init(syncKey: Data) throws {
        guard syncKey.count == keyBytes else { throw SealedDataError.unsupportedKey }
        let input = SymmetricKey(data: syncKey)
        func derive(_ label: String) -> SymmetricKey {
            // No salt is the empty salt the format asks for
            HKDF<SHA256>.deriveKey(
                inputKeyMaterial: input, info: Data("\(format)/\(label)".utf8), outputByteCount: keyBytes)
        }
        sealKey = derive("seal")
        revKey = derive("rev")
        keyId = derive("id").withUnsafeBytes { shortId($0) }
    }

    private func shortHMAC(_ parts: [String]) throws -> String {
        shortId(HMAC<SHA256>.authenticationCode(for: try joined(parts), using: revKey))
    }

    func revisionId(_ kind: RevisionKind, id: String, token: String) throws -> String {
        try shortHMAC([kind.rawValue, id, token])
    }

    /// The token of an item from before sealed sync that has no hash of its own.
    func legacyToken(kind: String, id: String, date: String) throws -> String {
        try shortHMAC(["legacy", kind, id, date])
    }

    /// Without a `-` or a `_`, which about every second one has. A device that leaves a sealed account keeps its tokens, and
    /// version 1's clients only take standard base64 for a hash: web drops another, and then goes by the dates.
    static func newToken() -> String {
        while true {
            let token = SymmetricKey(size: .bits128).withUnsafeBytes { shortId($0) }
            if !token.contains(where: { $0 == "-" || $0 == "_" }) { return token }
        }
    }

    // MARK: - Items and files

    func sealItem(_ name: ItemName, body: String) throws -> Data {
        try seal(Data(body.utf8), authenticating: itemData(name), nonce: AES.GCM.Nonce())
    }

    /// Only for tests: using a nonce twice under a key gives the text away.
    func sealItem(_ name: ItemName, body: String, nonceForTesting nonce: AES.GCM.Nonce) throws -> Data {
        try seal(Data(body.utf8), authenticating: itemData(name), nonce: nonce)
    }

    /// The text exactly as it was sealed: a byte order mark stays.
    func openItem(_ name: ItemName, _ sealed: Data) throws -> String {
        let body = try open(sealed, authenticating: itemData(name))
        // This keeps a byte order mark, which `String(data:encoding:)` drops, but
        // repairs what isn't UTF-8, so a repaired text is told by its bytes
        let text = String(decoding: body, as: UTF8.self)
        guard text.utf8.elementsEqual(body) else { throw SealedDataError.unreadable }
        return text
    }

    func sealBlob(id: String, _ bytes: Data) throws -> Data {
        try seal(bytes, authenticating: blobData(id), nonce: AES.GCM.Nonce())
    }

    /// Only for tests: using a nonce twice under a key gives the file away.
    func sealBlob(id: String, _ bytes: Data, nonceForTesting nonce: AES.GCM.Nonce) throws -> Data {
        try seal(bytes, authenticating: blobData(id), nonce: nonce)
    }

    func openBlob(id: String, _ sealed: Data) throws -> Data {
        try open(sealed, authenticating: blobData(id))
    }

    private func itemData(_ name: ItemName) throws -> Data {
        try joined([format, name.kind, name.id, name.rev])
    }

    private func blobData(_ id: String) throws -> Data {
        try joined([format, "blob", id])
    }

    /// Version ‖ nonce ‖ ciphertext ‖ tag.
    private func seal(_ plaintext: Data, authenticating data: Data, nonce: AES.GCM.Nonce) throws -> Data {
        // Only a text too long for AES-GCM fails here
        guard var envelope = try? AES.GCM.seal(plaintext, using: sealKey, nonce: nonce, authenticating: data).combined
        else { throw SealedDataError.unreadable }
        // In place, as a file can be large
        envelope.insert(envelopeVersion, at: envelope.startIndex)
        return envelope
    }

    private func open(_ sealed: Data, authenticating data: Data) throws -> Data {
        // `first` and `dropFirst`, as a slice's indices don't start at 0. One too
        // short to hold a nonce and a tag is refused by `SealedBox`
        guard sealed.first == envelopeVersion,
              let box = try? AES.GCM.SealedBox(combined: sealed.dropFirst()),
              let plaintext = try? AES.GCM.open(box, using: sealKey, authenticating: data)
        else { throw SealedDataError.unreadable }
        return plaintext
    }
}

/// The sync key as the server holds it: encrypted under the user's password.
enum WrappedSyncKey {
    private static let wrapIterations: UInt32 = 1_000_000
    private static let iterationRange = 100_000.0...10_000_000.0
    private static let ivBytes = 12
    // The web client holds no larger whole number exactly
    private static let maxGeneration = (1 << 53) - 1

    /// The values read from a blob. `v` and `kdf` aren't among them: they are
    /// constants of the one text it is compared with.
    private struct Blob: Decodable {
        // A Double, so that no number is too large to read before the range check
        let iterations: Double
        let salt, iv, ciphertext: String
    }

    static func generate() -> Data {
        CryptoService.generateMasterKey()
    }

    static func wrap(_ syncKey: Data, password: String, userId: String, generation: Int) throws -> String {
        guard syncKey.count == keyBytes else { throw SealedDataError.unsupportedKey }
        let data = try wrapData(userId: userId, generation: generation)
        let salt = CryptoService.generateSalt()
        guard let key = try? CryptoService.pbkdf2(password: password, salt: salt, iterations: wrapIterations),
              let box = try? AES.GCM.seal(syncKey, using: key, authenticating: data)
        else { throw SealedDataError.unsupportedKey }

        return text(
            iterations: wrapIterations, salt: salt, iv: Data(box.nonce), ciphertext: box.ciphertext + box.tag)
    }

    /// The one accepted text of a wrapped key. Written by hand, as the order of
    /// the fields matters; nothing in it needs escaping.
    private static func text(iterations: UInt32, salt: Data, iv: Data, ciphertext: Data) -> String {
        """
        {"v":2,"kdf":"pbkdf2-sha256","iterations":\(iterations),\
        "salt":"\(salt.base64EncodedString())",\
        "iv":"\(iv.base64EncodedString())",\
        "ciphertext":"\(ciphertext.base64EncodedString())"}
        """
    }

    static func unwrap(_ blob: String, password: String, userId: String, generation: Int) throws -> Data {
        try unwrap(blob, userId: userId, generation: generation) { salt, iterations in
            // The password exactly as typed: normalising it would lock out the other clients
            try CryptoService.pbkdf2(password: password, salt: salt, iterations: iterations)
        }
    }

    /// `unwrap` with the derivation handed in, so that a test can see that a blob
    /// is refused before it starts. The server chose the whole blob: a huge
    /// iteration count would otherwise freeze the client. Only tests call this.
    static func unwrap(
        _ blob: String, userId: String, generation: Int,
        derive: (_ salt: Data, _ iterations: UInt32) throws -> SymmetricKey
    ) throws -> Data {
        guard let wrapped = try? JSONDecoder().decode(Blob.self, from: Data(blob.utf8)),
              // In range before it is converted, which traps on what a UInt32 can't hold
              iterationRange.contains(wrapped.iterations),
              let salt = Data(base64Encoded: wrapped.salt),
              let iv = Data(base64Encoded: wrapped.iv),
              let ciphertext = Data(base64Encoded: wrapped.ciphertext)
        else { throw SealedDataError.unsupportedKey }
        let iterations = UInt32(wrapped.iterations)
        // Readers differ on duplicate fields, number spellings and malformed text,
        // so only the one text is taken. Its bytes: `==` on strings would pass
        // another spelling of the same characters
        let expected = text(iterations: iterations, salt: salt, iv: iv, ciphertext: ciphertext)
        guard blob.utf8.elementsEqual(expected.utf8), iv.count == ivBytes
        else { throw SealedDataError.unsupportedKey }
        let data = try wrapData(userId: userId, generation: generation)

        guard let key = try? derive(salt, iterations) else {
            throw SealedDataError.unsupportedKey
        }
        guard let box = try? AES.GCM.SealedBox(combined: iv + ciphertext),
              let syncKey = try? AES.GCM.open(box, using: key, authenticating: data)
        else { throw SealedDataError.wrongPassword }
        guard syncKey.count == keyBytes else { throw SealedDataError.unsupportedKey }
        return syncKey
    }

    private static func wrapData(userId: String, generation: Int) throws -> Data {
        guard (0...maxGeneration).contains(generation) else { throw SealedDataError.invalidName }
        return try joined(["\(format)/key", userId, String(generation)])
    }
}
