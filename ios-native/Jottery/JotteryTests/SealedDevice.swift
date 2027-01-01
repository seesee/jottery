import CryptoKit
import Foundation
import GRDB
import os
import Testing

@testable import Jottery

/// A clock that stands still until it's set.
final class TestClock: Sendable {
    private let time = OSAllocatedUnfairLock(initialState: Date(iso8601: "2026-06-01T12:00:00.000Z")!)

    var now: Date { time.withLock { $0 } }
    /// For those who live with dates that the app makes, rather than the test.
    func set(_ now: Date) { time.withLock { $0 = now } }
    func pass(days: Double) { time.withLock { $0 += days * 24 * 60 * 60 } }
}

/// A device in a sealed account on a server: a vault of its own, and the sync that the app runs.
/// Another device of the same account is made from it, and that's how the tests have a server
/// hold something: by a sync, unless it's about something that no client would do.
struct SealedDevice: Sendable {
    /// What stands in for the app around a sync, and can be changed while one runs.
    final class Around: Sendable {
        struct State: Sendable {
            var passes: @Sendable (SealedSurroundings.Moment) throws -> Void = { _ in }
            var typing: @Sendable () async -> Void = {}
            var told: [SyncChanges] = []
            /// How long a move has waited, each time. It doesn't take any.
            var waits: [TimeInterval] = []
            var whileWaiting: @Sendable () async -> Void = {}
        }
        let state = OSAllocatedUnfairLock(initialState: State())

        init() { LettingGo.hooks?.atEnd { [state] in state.withLock { $0 = State() } } }
    }

    static let key = ChangeVault.key
    let server: FakeSealedServer
    let account: TestAccount
    let db: DatabaseManager
    let notes: NoteRepository
    let versions: VersionRepository
    let files: AttachmentRepository
    let searches: SavedSearchRepository
    let sync: SyncRepository
    let clock: TestClock
    let around = Around()
    let service: SyncService
    /// To a real server, if there is one, and then `server` has nothing.
    private let live: URLSessionConfiguration?
    var configuration: URLSessionConfiguration { live ?? server.configuration }

    private var key: SymmetricKey { Self.key }
    var items: SealedItems { SealedItems(key: Self.key, keys: ChangeVault.syncKeys) }

    init(
        on server: FakeSealedServer = FakeSealedServer(), as account: TestAccount? = nil, joined: Bool = true,
        live: URLSessionConfiguration? = nil
    ) throws {
        LettingGo.moreOpenFiles
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-sealed-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let db = try TestFolder.database(in: dir)
        let account = account ?? server.account()
        // The service is of one connection, so this comes before it
        try SyncRepository(db: db).beginAccount(userId: account.userId)
        self.init(on: server, as: account, over: db, clock: TestClock(), live: live)
        if joined { try join() }
    }

    private init(
        on server: FakeSealedServer, as account: TestAccount, over db: DatabaseManager, clock: TestClock,
        live: URLSessionConfiguration?
    ) {
        (self.server, self.account, self.db, self.clock, self.live) = (server, account, db, clock, live)
        let configuration = live ?? server.configuration
        versions = VersionRepository(db: db)
        notes = NoteRepository(db: db, versionRepo: versions)
        files = AttachmentRepository(db: db)
        searches = SavedSearchRepository(db: db)
        sync = SyncRepository(db: db)
        let around = around
        service = SyncService(
            syncClient: SyncClient(
                endpoint: account.endpoint, apiKey: account.apiKey, configuration: configuration
            ),
            noteRepo: notes, syncRepo: sync, versionRepo: versions, attachmentRepo: files, savedSearchRepo: searches,
            key: Self.key,
            surroundings: SealedSurroundings(
                configuration: configuration, now: { clock.now },
                wait: { seconds in
                    await around.state.withLock { state in
                        state.waits.append(seconds)
                        return state.whileWaiting
                    }()
                },
                passes: { moment in try around.state.withLock { $0.passes }(moment) },
                saveUnsavedText: { await around.state.withLock { $0.typing }() }
            )
        )
    }

    /// Another device of the account, with nothing on it yet.
    func another() throws -> SealedDevice { try SealedDevice(on: server, as: server.account(like: account)) }

    /// The same device after the app was closed and opened again.
    func reopened() -> SealedDevice { SealedDevice(on: server, as: account, over: db, clock: clock, live: live) }

    func join(generation: Int? = nil) throws {
        try sync.join(
            syncKey: ChangeVault.syncKey, generation: generation ?? account.generation, keyId: ChangeVault.syncKeys.keyId,
            keyUpdatedAt: nil, key: key
        )
    }

    // MARK: - Syncing

    /// As the app does it, but for what it says of it.
    @discardableResult
    func syncing() async throws -> SealedSyncOutcome {
        _ = try? await service.sync()
        return try #require(await service.sealedOutcome)
    }

    /// A sync that has to come to its end.
    @discardableResult
    func synced(at location: SourceLocation = #_sourceLocation) async throws -> SealedSyncOutcome {
        let outcome = try await syncing()
        #expect(outcome.stop == nil, sourceLocation: location)
        #expect(outcome.failure == nil, sourceLocation: location)
        return outcome
    }

    /// The names of the requests that `work` makes.
    func requests(_ work: () async throws -> Void) async rethrows -> [String] {
        let before = server.requests.count
        try await work()
        return server.requests.dropFirst(before).map(\.name)
    }

    /// What `work` pushes, as "kind id".
    func pushed(_ work: () async throws -> Void) async rethrows -> [String] {
        let before = server.requests.count
        try await work()
        return server.requests.dropFirst(before).flatMap { $0.pushed.map(\.name) }
    }

    // MARK: - Changing

    /// Synchronous, so GRDB's blocking calls are used rather than their async overloads.
    func write(_ change: (Database) throws -> Void) throws { try db.dbPool.write { try change($0) } }
    func read<Value>(_ work: (Database) throws -> Value) throws -> Value { try db.dbPool.read { try work($0) } }

    @discardableResult
    func note(_ text: String, tags: [String] = [], files: [AttachmentRef] = []) throws -> String {
        try notes.create(id: UUID().uuidString.lowercased(), content: text, tags: tags, attachments: files, key: key).id
    }

    func edit(_ id: String, _ text: String) throws {
        var note = try #require(try notes.get(id: id, key: key))
        note.content = text
        try notes.update(note, key: key)
    }

    @discardableResult
    func search(_ name: String) throws -> String { try searches.create(name: name, query: "#q", key: key).id }

    /// A file on this device, for a note to name.
    func file(_ text: String) throws -> AttachmentRef {
        try AppState.storeEncryptedAttachment(
            Data(text.utf8), filename: "\(text).txt", mimeType: "text/plain", key: key, in: files
        )
    }

    // MARK: - What other clients may have left on the server

    /// A note as a server could have it, with these tokens, newest first.
    func record(_ id: String, _ text: String, chain: [String]) throws -> NoteRecord {
        var note = NoteRecord.new(
            encryptedContent: try ChangeVault.sealed(text),
            encryptedTags: try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray([], key: key))
        )
        (note.id, note.createdAt, note.modifiedAt) = (id, "2026-05-01T10:00:00.000Z", "2026-05-02T10:00:00.000Z")
        (note.contentHash, note.parentHash, note.hashChain) = (chain[0], chain.dropFirst().first, try NoteRecord.encoded(chain))
        (note.syncHash, note.needsSync, note.syncedAt) = (chain[0], false, note.modifiedAt)
        return note
    }

    func plant(
        _ id: String, _ text: String, chain: [String], _ change: (inout NoteRecord) throws -> Void = { _ in }
    ) throws {
        var note = try record(id, text, chain: chain)
        try change(&note)
        server.plant(WireItem(try items.outgoing(note).item), in: account)
    }

    func plantDeletion(_ id: String, kind: String = "note", chain: [String]) throws {
        let deletion = DeletionRecord(
            kind: kind, id: id, deletedAt: "2026-05-03T10:00:00.000Z", token: chain[0],
            chain: try NoteRecord.encoded(chain), sent: true, acceptedToken: chain[0]
        )
        server.plant(WireItem(try items.outgoing(deletion).item), in: account)
    }

    func plant(version text: String, key versionKey: String, of noteId: String) throws {
        let note = try record(noteId, text, chain: [SyncKeys.newToken()])
        var version = NoteVersionRecord.from(note, reason: "sync")
        version.versionKey = versionKey
        server.plant(WireItem(try items.outgoing(version).item), in: account)
    }

    // MARK: - Looking

    func stored(_ id: String) throws -> NoteRecord? { try notes.getRaw(id: id) }

    /// All that is stored of a note, to compare.
    func row(_ id: String) throws -> Row? {
        try read { try Row.fetchOne($0, sql: "SELECT * FROM notes WHERE id = ?", arguments: [id]) }
    }

    /// Nil if the note isn't here; one in the bin says so.
    func text(_ id: String) throws -> String? {
        try notes.get(id: id, key: key).map { $0.deleted ? "bin: \($0.content)" : $0.content }
    }

    func storedSearch(_ id: String) throws -> SavedSearchRepository.SavedSearchRecord? { try searches.getRaw(id: id) }
    func searchName(_ id: String) throws -> String? { try storedSearch(id).map { try ChangeVault.opened($0.name) } }

    func history(_ id: String) throws -> [NoteVersionRecord] { try versions.getVersions(noteId: id) }
    func historyTexts(_ id: String) throws -> [String] { try history(id).map { try ChangeVault.opened($0.content) } }

    func deletion(_ id: String, kind: String = "note") throws -> DeletionRecord? {
        try sync.deletions().first { $0.id == id && $0.kind == kind }
    }

    func conflict(_ id: String) throws -> ConflictInfo? {
        try ConflictRepository(db: db).stored(noteId: id, key: key)
    }

    func fileText(_ ref: AttachmentRef) throws -> String? {
        try files.getBlob(id: ref.data).map { blob in
            let sealed = try CryptoService.parseEncryptedJSON(String(decoding: blob, as: UTF8.self))
            return String(decoding: try CryptoService.decrypt(sealed, key: key), as: UTF8.self)
        }
    }

    /// What the server has, opened.
    func onServer(_ kind: String, _ id: String) throws -> SealedBody? {
        try server.held(kind, id, in: account).flatMap { try $0.sealed.open(with: items.keys) }
    }

    func textOnServer(_ id: String) throws -> String? {
        switch try onServer("note", id) {
        case .note(let body): body.deleted ? "bin: \(body.content)" : body.content
        case .deletion: "deleted"
        default: nil
        }
    }
}

// MARK: - With the vault's lock of now

extension EncryptionRepository {
    /// A vault of the tests that has none gets one, which no password opens. `key` is the vault's.
    func lock(of key: SymmetricKey = SealedDevice.key) throws -> EncryptionMetadata {
        if let stored = try get() { return stored }
        let blank = try EncryptionMetadata.blank(of: key)
        try store(blank)
        return blank
    }
}

extension EncryptionMetadata {
    /// Of a vault with this key, which no password opens.
    static func blank(of key: SymmetricKey, salt: String = "") throws -> EncryptionMetadata {
        EncryptionMetadata(
            salt: salt, iterations: 0, createdAt: "2026-01-01T00:00:00.000Z", algorithm: "AES-256-GCM",
            verification: try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(verificationPlaintext, key: key))
        )
    }
}

extension SyncRepository {
    func join(syncKey: Data, generation: Int, keyId: String, keyUpdatedAt: String?, key: SymmetricKey) throws {
        try join(
            syncKey: syncKey, generation: generation, keyId: keyId, keyUpdatedAt: keyUpdatedAt, key: key,
            lock: EncryptionRepository(db: db).lock(of: key)
        )
        // As if it had joined long ago. SealedJoinTests is about the way there
        try db.dbPool.write(Self.endJoining)
    }
}

extension SealedVaultService {
    func putFirstKey(password: String) async throws -> FirstKey {
        try await putFirstKey(password: password, lock: EncryptionRepository(db: db).lock())
    }

    func rewrapSyncKey(password: String, over condition: SealedClient.KeyCondition) async throws -> KeySending {
        try await rewrapSyncKey(password: password, lock: EncryptionRepository(db: db).lock(), over: condition)
    }
}

extension WireItem {
    init(_ item: SealedItem) {
        self.init(
            kind: item.kind, id: item.id, noteId: item.noteId, rev: item.rev, ancestors: item.ancestors, blobs: item.blobs,
            gone: item.gone, data: item.data.base64EncodedString()
        )
    }

    var sealed: SealedItem {
        SealedItem(
            kind: kind, id: id, noteId: noteId, rev: rev, ancestors: ancestors, blobs: blobs, gone: gone,
            data: Data(base64Encoded: data) ?? Data()
        )
    }
}
