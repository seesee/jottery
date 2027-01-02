import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

/// A device with what version 1 left on it, and an account that was sealed meanwhile.
extension SealedDevice {
    /// That of the account. The vault's own is the same unless a test says otherwise.
    static let password = MadeUp.password

    /// Not joined, and connected to an account whose key opens with `password`.
    static func before(
        on server: FakeSealedServer = FakeSealedServer(), vaultsPassword: String = password
    ) throws -> SealedDevice {
        let device = try SealedDevice(on: server, joined: false)
        try device.isLocked(with: vaultsPassword)
        try device.accountOpens(with: password)
        return device
    }

    /// Another one of the same account, not joined either.
    func anotherBefore() throws -> SealedDevice {
        let device = try SealedDevice(on: server, as: server.account(like: account), joined: false)
        try device.isLocked(with: Self.password)
        return device
    }

    /// The vault opens with `password` from now on.
    func isLocked(with password: String) throws {
        let keyData = Self.key.withUnsafeBytes { Data($0) }
        try EncryptionRepository(db: db).store(
            EnvelopeService.envelopeMetadata(for: keyData, localPassword: password, current: .blank(of: Self.key))
        )
    }

    /// The account's key, as another device wraps it. With as few iterations as are allowed, to save time.
    func wrapped(_ syncKey: Data = ChangeVault.syncKey, with password: String, generation: Int = 1) throws -> String {
        let (salt, iterations) = (CryptoService.generateSalt(), UInt32(100_000))
        let box = try AES.GCM.seal(
            syncKey, using: CryptoService.pbkdf2(password: password, salt: salt, iterations: iterations),
            authenticating: Self.bound(["jottery/2/key", account.userId, String(generation)])
        )
        return """
        {"v":2,"kdf":"pbkdf2-sha256","iterations":\(iterations),"salt":"\(salt.base64EncodedString())",\
        "iv":"\(Data(box.nonce).base64EncodedString())","ciphertext":"\((box.ciphertext + box.tag).base64EncodedString())"}
        """
    }

    private static func bound(_ parts: [String]) -> Data { Data(parts.joined(separator: "\n").utf8) }

    func accountOpens(with password: String) throws {
        let text = try wrapped(with: password)
        server.vault(of: account) { $0.write(text) }
    }

    /// The account got another key, and everything in it is gone but for what is planted after this.
    func accountMoves(to syncKey: Data = ChangeVault.otherSyncKey, opensWith password: String = password, generation: Int = 2) throws {
        let text = try wrapped(syncKey, with: password, generation: generation)
        let keyId = try SyncKeys(syncKey: syncKey).keyId
        server.vault(of: account) { vault in
            (vault.generation, vault.keyId, vault.items) = (generation, keyId, [:])
            vault.write(text)
        }
    }

    // MARK: - From before

    /// Of 22 characters, as those of today. It says what it's of.
    static func hash(_ name: String) -> String { name.padding(toLength: 22, withPad: "-", startingAt: 0) }

    /// A note that version 1's server has as it is, or had before `change`.
    @discardableResult
    func old(
        _ text: String, id: String = UUID().uuidString.lowercased(), chain: [String] = ["one", "zero"],
        _ change: (inout NoteRecord) throws -> Void = { _ in }
    ) throws -> String {
        var note = try record(id, text, chain: chain.map(Self.hash))
        try change(&note)
        try write { try note.insert($0) }
        return id
    }

    /// The text of a note typed over as version 1 did, `hash` with it.
    static func types(_ text: String, hash: String? = "two") -> (inout NoteRecord) throws -> Void {
        { note in
            note.content = try ChangeVault.sealed(text)
            (note.needsSync, note.modifiedAt) = (true, "2026-05-10T10:00:00.000Z")
            guard let hash else { return }
            (note.parentHash, note.contentHash) = (note.contentHash, Self.hash(hash))
            let chain = try note.hashChain.map { try JSONDecoder().decode([String].self, from: Data($0.utf8)) } ?? []
            note.hashChain = try NoteRecord.encoded([Self.hash(hash)] + chain)
        }
    }

    static func bins(at time: String = "2026-05-10T10:00:00.000Z") -> (inout NoteRecord) throws -> Void {
        { note in (note.deleted, note.deletedAt, note.localDeletedAt) = (true, time, time) }
    }

    /// A conflict that version 1 left open, with this on the other side.
    func oldConflict(
        _ id: String, with text: String, hash: String? = "other", at time: String = "2026-05-09T10:00:00.000Z",
        files: [AttachmentRef] = []
    ) throws {
        let note = try #require(try stored(id))
        let conflict = ConflictInfo(
            id: id, localContent: try ChangeVault.opened(note.content), localTags: [], localModifiedAt: note.modifiedAt,
            localAttachments: [], serverContent: text, serverTags: [], serverModifiedAt: time,
            serverEncryptedContent: try ChangeVault.sealed(text), serverEncryptedTags: [], serverVersion: 2, serverAttachments: files,
            serverPinned: false, serverSyntaxLanguage: nil, serverWordWrap: nil, serverShowPreview: nil,
            serverContentHash: hash.map(Self.hash), serverParentHash: nil, serverHashChain: hash.map { [Self.hash($0)] }
        )
        try write { try ConflictRepository.save(conflict, sealed: ConflictRepository.sealed(conflict, key: Self.key), in: $0) }
    }

    /// Everything that is stored, by table, but for `tables`.
    func everything(but tables: Set<String> = []) throws -> [String: [String]] {
        try read { db in
            let names = try String.fetchAll(db, sql: "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
            return try Dictionary(uniqueKeysWithValues: names.filter { !tables.contains($0) }.map { name in
                (name, try Row.fetchAll(db, sql: "SELECT * FROM \"\(name)\" ORDER BY rowid").map { "\($0)" })
            })
        }
    }

    func isComparing() throws -> Bool { try sync.isComparing() }

    /// Joins with the account's password, and has to get to the end.
    @discardableResult
    func joins(
        with password: String? = password, at location: SourceLocation = #_sourceLocation
    ) async throws -> SealedSyncOutcome {
        let answer = await service.join(password: password)
        guard case .joined(let outcome, _) = answer else {
            Issue.record("not joined: \(answer)", sourceLocation: location)
            throw CancellationError()
        }
        #expect(outcome.error == nil, sourceLocation: location)
        #expect(try sync.isJoined() && !isComparing(), sourceLocation: location)
        #expect(try read { try Int.fetchOne($0, sql: "SELECT (SELECT SUM(is_brought) FROM notes)") ?? 0 } == 0, sourceLocation: location)
        return outcome
    }

    /// As the device that moves an account leaves it.
    static func sealed(_ note: NoteRecord, with keys: SyncKeys) throws -> WireItem {
        WireItem(try SealedItems(key: key, keys: keys).outgoing(note).item)
    }

    /// As a note stores them.
    static func named(_ files: [AttachmentRef]) throws -> String { String(decoding: try JSONEncoder().encode(files), as: UTF8.self) }
}
