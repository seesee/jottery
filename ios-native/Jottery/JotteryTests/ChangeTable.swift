import CryptoKit
import Foundation
import GRDB
import Testing

@testable import Jottery

// Every kind of change to a note or a saved search that the app can make, and what it
// does to an item in a known state. RecordChangeTests.swift runs them on a device that
// hasn't joined a sealed account and on one that has.

/// A vault with one note and two searches in it, stored directly.
struct ChangeVault: Sendable {

    /// What the note was like when the change came.
    enum Start: String, CaseIterable, Sendable {
        /// The server has it as it is.
        case clean
        /// It has an earlier change that the server hasn't.
        case unsent
        /// The server has it, and it's from before there were hashes.
        case unhashed
    }

    static let key = SymmetricKey(data: Data(repeating: 7, count: 32))
    static let noteId = "11111111-1111-4111-8111-111111111111"
    static let otherId = "22222222-2222-4222-8222-222222222222"
    static let fileId = "33333333-3333-4333-8333-333333333333"
    static let searchId = "44444444-4444-4444-8444-444444444444"
    static let otherSearchId = "55555555-5555-4555-8555-555555555555"
    static let modifiedAt = "2026-01-02T00:00:00.000Z"

    let db: DatabaseManager
    let notes: NoteRepository
    let versions: VersionRepository
    let files: AttachmentRepository
    let searches: SavedSearchRepository
    let sync: SyncRepository
    let service: SyncService

    private var key: SymmetricKey { Self.key }

    /// Every item of a joined vault has fields that this client doesn't know.
    static let extra = #"{"from":"later"}"#

    init(_ start: Start, joined: Bool = false) throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("jottery-change-tests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        db = try TestFolder.database(in: dir)
        versions = VersionRepository(db: db)
        notes = NoteRepository(db: db, versionRepo: versions)
        files = AttachmentRepository(db: db)
        searches = SavedSearchRepository(db: db)
        sync = SyncRepository(db: db)
        service = SyncService(
            syncClient: SyncClient(endpoint: "https://sync.example.test", apiKey: "never used"),
            noteRepo: notes, syncRepo: sync, versionRepo: versions, attachmentRepo: files, savedSearchRepo: searches,
            key: Self.key
        )

        let note = try Self.record(start)
        let searches = try [Self.searchId, Self.otherSearchId].enumerated().map { index, id in
            SavedSearchRepository.SavedSearchRecord(
                id: id, name: try Self.sealed("search \(index)"), query: try Self.sealed("#one"), displayOrder: index + 1,
                createdAt: "2026-01-01T00:00:00.000Z", modifiedAt: Self.modifiedAt, syncedAt: "2026-01-03T00:00:00.000Z",
                deleted: false, deletedAt: nil, version: 3, needsSync: start == .unsent
            )
        }
        // Before there is anything to make ready for it: that it does so is for SealedJoinItemsTests
        if joined { try join() }
        try write { db in
            try note.insert(db)
            for search in searches { try search.insert(db) }
        }
        if joined {
            for table in ["notes", "saved_searches"] { try set("extra = ?", [try Self.sealed(Self.extra)], on: table) }
        }
    }

    func join() throws {
        try sync.join(syncKey: Self.syncKey, generation: 1, keyId: SyncKeys(syncKey: Self.syncKey).keyId, keyUpdatedAt: nil, key: key)
    }

    private static func record(_ start: Start) throws -> NoteRecord {
        var note = NoteRecord.new(
            encryptedContent: try sealed("before"),
            encryptedTags: try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray([], key: key))
        )
        note.id = noteId
        note.createdAt = "2026-01-01T00:00:00.000Z"
        note.modifiedAt = modifiedAt
        note.syncedAt = "2026-01-03T00:00:00.000Z"
        note.version = 3
        note.needsSync = start == .unsent
        if start != .unhashed {
            note.contentHash = "own"
            note.parentHash = "parent"
            note.hashChain = #"["own","parent","older"]"#
            // Out of date on a clean note, as the hash the server has is then its own
            note.syncHash = start == .clean ? "earlier" : "accepted"
        }
        return note
    }

    static func sealed(_ text: String) throws -> String {
        try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(text, key: key))
    }

    static func opened(_ stored: String) throws -> String {
        try CryptoService.decryptText(CryptoService.parseEncryptedJSON(stored), key: key)
    }

    /// Synchronous, so GRDB's blocking `write` is used rather than its async overload.
    func write(_ change: (Database) throws -> Void) throws {
        try db.dbPool.write { try change($0) }
    }

    func set(_ assignments: String, _ arguments: StatementArguments = [], on table: String = "notes") throws {
        try write { try $0.execute(sql: "UPDATE \(table) SET \(assignments)", arguments: arguments) }
    }

    /// Give the note a file, which the server has.
    func addFile() throws {
        let ref = AttachmentRef(
            id: Self.fileId, filename: try AttachmentFilename.encrypted("plan.txt", key: key), mimeType: "text/plain",
            size: 4, data: Self.fileId
        )
        try set("attachments = ?", [String(decoding: try JSONEncoder().encode([ref]), as: UTF8.self)])
        try files.storeBlob(id: ref.data, mimeType: ref.mimeType, size: ref.size, data: Data("blob".utf8), uploaded: true)
    }

    func note(_ id: String = noteId) throws -> DecryptedNote {
        try #require(try notes.get(id: id, key: key))
    }

    func edit(_ change: (inout DecryptedNote) -> Void) throws {
        var note = try note()
        change(&note)
        try notes.update(note, key: key)
    }

    // MARK: - What Is Stored

    /// A row by column, with what can't be known beforehand replaced: a date that wasn't
    /// there at the start by "new", as are hashes and ids, and ciphertext by its text.
    func note(asStored id: String) throws -> [String: String]? {
        guard let row = try db.dbPool.read({
            try Row.fetchOne($0, sql: "SELECT * FROM notes WHERE id = ?", arguments: [id])
        }) else { return nil }
        return try describe(row)
    }

    var otherNoteIds: [String] {
        get throws { try notes.allNoteIds().filter { $0 != Self.noteId } }
    }

    /// Every version, as "key number date reason hash<parent: text".
    func storedVersions() throws -> [String] {
        try db.dbPool.read { try Row.fetchAll($0, sql: "SELECT * FROM note_versions ORDER BY rowid") }.map { row in
            let stored = try describe(row)
            let key: String = row["version_key"]
            let noteId: String = row["note_id"]
            let kind = key.hasPrefix("\(noteId):local:") ? "local"
                : key == "\(noteId):\(row["version"] as Int)" ? "numbered" : SyncValidation.isId(key) ? "uuid" : key
            return "\(kind) \(stored["version"]!) \(stored["created_at"]!) \(stored["reason"]!) "
                + "\(stored["content_hash"]!)<\(stored["parent_hash"]!): \(stored["content"]!)"
        }
    }

    /// Every version with every column.
    func storedVersionRows() throws -> [[String: String]] {
        try db.dbPool.read { try Row.fetchAll($0, sql: "SELECT * FROM note_versions ORDER BY rowid") }.map(describe)
    }

    func storedSearch(_ id: String = searchId) throws -> [String: String]? {
        try db.dbPool.read {
            try Row.fetchOne($0, sql: "SELECT * FROM saved_searches WHERE id = ?", arguments: [id])
        }.map(describe)
    }

    private func describe(_ row: Row) throws -> [String: String] {
        var result: [String: String] = [:]
        for (column, value) in row {
            guard let text = String.fromDatabaseValue(value) ?? Int.fromDatabaseValue(value).map(String.init) else {
                result[column] = "-"
                continue
            }
            switch column {
            case "content", "name", "query", "extra": result[column] = try Self.opened(text)
            case "tags": result[column] = try CryptoService.decryptStringArray(
                CryptoService.parseEncryptedJSON(text), key: key).joined(separator: ",")
            case "attachments":
                let refs = try JSONDecoder().decode([AttachmentRef].self, from: Data(text.utf8))
                result[column] = refs.map {
                    "\(Self.known($0.id)):\(AttachmentFilename.display(stored: $0.filename, key: key))"
                }.joined(separator: ",")
            case "hash_chain":
                result[column] = try JSONDecoder().decode([String].self, from: Data(text.utf8))
                    .map(Self.known).joined(separator: ",")
            case let column where column.hasSuffix("_hash") || column.hasSuffix("_at"): result[column] = Self.known(text)
            default: result[column] = text
            }
        }
        return result
    }

    private static let knownNames: Set<String> = [
        "own", "parent", "older", "earlier", "accepted", "server", "server-parent",
    ]

    private static func known(_ text: String) -> String {
        if knownNames.contains(text) || text.hasPrefix("2026-01-") { return text }
        if text == fileId { return "file" }
        if text == legacyToken || text == legacySearchToken { return "legacy" }
        // 16 random bytes, where a hash of the contents has 64 digits
        return text.utf8.count == 22 ? "token" : "new"
    }

    /// The token that every device makes for the note as `unhashed` has it.
    static let legacyToken = try! SyncKeys(syncKey: syncKey).legacyToken(kind: "note", id: noteId, date: modifiedAt)
    static let legacySearchToken = try! SyncKeys(syncKey: syncKey)
        .legacyToken(kind: "search", id: searchId, date: modifiedAt)
    static let syncKey = Data(repeating: 9, count: 32)
    static let syncKeys = try! SyncKeys(syncKey: syncKey)
    /// Of a later copy of the account.
    static let otherSyncKey = Data(repeating: 5, count: 32)
    static let otherKeyId = try! SyncKeys(syncKey: otherSyncKey).keyId

    // MARK: - A Conflict

    static func conflict(id: String = noteId, content: String = "theirs") throws -> ConflictInfo {
        ConflictInfo(
            id: id,
            localContent: "before", localTags: [], localModifiedAt: modifiedAt, localAttachments: [],
            serverContent: content, serverTags: [], serverModifiedAt: "2026-01-06T00:00:00.000Z",
            serverEncryptedContent: try sealed(content), serverEncryptedTags: [],
            serverVersion: 7, serverAttachments: [], serverPinned: true,
            serverSyntaxLanguage: "plaintext", serverWordWrap: false, serverShowPreview: true,
            serverContentHash: "server", serverParentHash: "server-parent", serverHashChain: ["server", "server-parent"],
            serverArchived: true, serverArchivedAt: "2026-01-05T00:00:00.000Z",
            serverLocked: true, serverLockedAt: "2026-01-04T00:00:00.000Z",
            serverColor: "red", serverDeleted: false
        )
    }
}

/// A change to the vault's note.
struct Change: Sendable, CustomTestStringConvertible {

    /// What a device that hasn't joined does about the hash.
    enum Unjoined: Sendable {
        /// An edit: a new one, on the chain.
        case hashed
        /// Nothing, only the date and the mark. Every flag is like this.
        case marked
        /// As `marked`, but the hash the server has is noted.
        case binned
        /// Something of its own, all of it in `fields`.
        case special
    }

    let name: String
    var starts = ChangeVault.Start.allCases
    var unjoined = Unjoined.hashed
    /// What is different about the note afterwards, apart from what every change does.
    var fields: [String: String] = [:]
    /// Likewise on a joined device, where that differs.
    var joinedFields: [String: String]?
    /// The versions it makes, as `storedVersions` has them. `OWN` is where the note was.
    var versions: [String] = []
    var setUp: @Sendable (ChangeVault) async throws -> Void = { _ in }
    let run: @Sendable (ChangeVault) async throws -> Void

    var testDescription: String { name }
}

private let key = ChangeVault.key
private let noteId = ChangeVault.noteId

extension Change {

    /// The note as it was, put into history.
    private static func kept(_ reason: String) -> String { "OWN \(reason)" }

    static let edits: [Change] = [
        Change(name: "text", fields: ["content": "after"]) { try $0.edit { $0.content = "after" } },
        Change(name: "tags", fields: ["tags": "One,two"]) { try $0.edit { $0.tags = ["One", "two"] } },
        Change(name: "colour", fields: ["color": "red"]) { try $0.edit { $0.color = "red" } },
        Change(name: "language", fields: ["syntax_language": "swift"]) { try $0.edit { $0.syntaxLanguage = "swift" } },
        Change(name: "word wrap", fields: ["word_wrap": "0"]) { try $0.edit { $0.wordWrap = false } },
        Change(name: "pinned, by a save", fields: ["pinned": "1"]) { try $0.edit { $0.pinned = true } },
        Change(
            name: "first edit", fields: ["content": "after", "version": "1"], versions: [kept("manual-sync")],
            setUp: { try $0.set("version = 0") }
        ) { try $0.edit { $0.content = "after" } },
        Change(
            name: "text of a note archived and locked elsewhere",
            fields: ["content": "after", "archived_at": "2026-01-05T00:00:00.000Z", "locked_at": "2026-01-04T00:00:00.000Z"],
            joinedFields: ["content": "after"],
            setUp: {
                try $0.set("archived = 1, archived_at = '2026-01-05T00:00:00Z', locked = 1, locked_at = '2026-01-04T00:00:00Z'")
            }
        ) { try $0.edit { $0.content = "after" } },
        Change(
            name: "text of a note in the bin", fields: ["content": "after"],
            setUp: { try $0.set("deleted = 1, deleted_at = '2026-01-05T00:00:00.000Z', local_deleted_at = '2026-01-05T00:00:00.000Z'") }
        ) { try $0.edit { $0.content = "after" } },
        Change(
            name: "an edit that had to wait", starts: [.clean, .unsent], fields: ["content": "waited"],
            versions: [kept("pre-overwrite")]
        ) {
            var edit = NoteEditorFields(note: try $0.note())
            edit.content = "waited"
            #expect(try $0.notes.saveWaitingEdit(
                edit, baseHash: "own", heldAt: "2026-01-04T00:00:00.000Z", historyOnly: false, key: key) == .inNote)
        },
        Change(
            name: "an old version restored",
            fields: [
                "content": "restored", "tags": "old", "syntax_language": "plaintext", "word_wrap": "0", "show_preview": "1",
                "color": "blue", "from_inbox": "0",
            ],
            versions: [kept("pre-restore")],
            setUp: { try $0.set("from_inbox = 1, color = 'red'") }
        ) {
            try $0.notes.restoreVersion(try oldVersion(), noteId: noteId, fetchedBlobs: [:], key: key)
        },
    ]

    static func oldVersion(content: String = "restored", tags: [String] = ["old"]) throws -> NoteVersionRecord {
        NoteVersionRecord(
            versionKey: "\(noteId):1", noteId: noteId, version: 1, createdAt: "2026-01-01T00:00:00.000Z",
            syncedAt: "2026-01-01T00:00:00.000Z", content: try ChangeVault.sealed(content),
            tags: try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(tags, key: key)),
            attachments: "[]", syntaxLanguage: "plaintext", wordWrap: false, showPreview: true, color: "blue",
            reason: "sync", contentHash: "older"
        )
    }

    static let fileChanges: [Change] = [
        Change(name: "a file added", fields: ["attachments": "new:notes.txt"]) {
            let ref = try AppState.storeEncryptedAttachment(
                Data("text".utf8), filename: "notes.txt", mimeType: "text/plain", key: key, in: $0.files)
            try $0.notes.addAttachment(noteId: noteId, ref: ref, key: key)
        },
        Change(name: "a file removed", fields: ["attachments": ""], setUp: { try $0.addFile() }) {
            try $0.notes.removeAttachment(noteId: noteId, attachmentId: ChangeVault.fileId, key: key)
        },
        Change(
            name: "a file replaced", fields: ["attachments": "new:plan.txt"], versions: [kept("pre-replace")],
            setUp: { try $0.addFile() }
        ) {
            _ = try $0.notes.replaceAttachment(
                noteId: noteId, attachmentId: ChangeVault.fileId, data: Data("new".utf8), filename: "plan.txt",
                mimeType: "text/plain", key: key)
        },
        Change(
            name: "text and files together", fields: ["content": "both", "attachments": "file:plan.txt,new:page.png"],
            versions: [kept("pre-replace")], setUp: { try $0.addFile() }
        ) {
            let page = try AttachmentRepository.seal(
                Data("page".utf8), filename: "page.png", mimeType: "image/png", key: key)
            try $0.notes.editTextAndAttachments(noteId: noteId, storing: page, key: key) { ("both", $1 + [page.ref]) }
        },
    ]

    private static let inBin = "deleted = 1, deleted_at = '2026-01-05T00:00:00.000Z', local_deleted_at = '2026-01-05T00:00:00.000Z'"

    static let flags: [Change] = [
        Change(name: "pin", unjoined: .marked, fields: ["pinned": "1"]) { try $0.notes.togglePin(id: noteId, key: key) },
        Change(name: "unpin", unjoined: .marked, fields: ["pinned": "0"], setUp: { try $0.set("pinned = 1") }) {
            try $0.notes.togglePin(id: noteId, key: key)
        },
        Change(name: "lock", unjoined: .marked, fields: ["locked": "1", "locked_at": "new"]) {
            try $0.notes.toggleLock(id: noteId, key: key)
        },
        Change(
            name: "unlock", unjoined: .marked, fields: ["locked": "0", "locked_at": "-"],
            setUp: { try $0.set("locked = 1, locked_at = '2026-01-04T00:00:00.000Z'") }
        ) { try $0.notes.toggleLock(id: noteId, key: key) },
        Change(name: "archive", unjoined: .marked, fields: ["archived": "1", "archived_at": "new"]) {
            let date = try $0.notes.archive(id: noteId, key: key)
            #expect(try $0.notes.getRaw(id: noteId)?.archivedAt == date.iso8601)
        },
        Change(name: "archive many", unjoined: .marked, fields: ["archived": "1", "archived_at": "new"]) {
            try $0.notes.archive(ids: [noteId], key: key)
        },
        Change(
            name: "unarchive", unjoined: .marked, fields: ["archived": "0", "archived_at": "-"],
            setUp: { try $0.set("archived = 1, archived_at = '2026-01-04T00:00:00.000Z'") }
        ) { try $0.notes.unarchive(id: noteId, key: key) },
        Change(
            name: "restore from the bin", unjoined: .marked,
            fields: ["deleted": "0", "deleted_at": "-", "local_deleted_at": "-"], setUp: { try $0.set(inBin) }
        ) { try $0.notes.restore(id: noteId, key: key) },
        Change(
            name: "restore one that another device deleted", starts: [.clean, .unhashed], unjoined: .marked,
            fields: ["deleted": "0", "deleted_at": "-", "local_deleted_at": "-"],
            setUp: { try $0.set("\(inBin), deleted_elsewhere = 1") }
        ) { try $0.notes.restore(id: noteId, key: key) },
    ]

    private static let binned = ["deleted": "1", "deleted_at": "new", "local_deleted_at": "new"]

    static let binnings: [Change] = [
        Change(name: "bin", unjoined: .binned, fields: binned) { try $0.notes.softDelete(id: noteId, key: key) },
        Change(name: "bin many", unjoined: .binned, fields: binned) { try $0.notes.softDelete(ids: [noteId], key: key) },
        Change(name: "bin, by combining", unjoined: .binned, fields: binned) {
            _ = try $0.notes.combine([try $0.note()], mergeTags: false, key: key)
        },
    ]

    /// Those that change nothing in the body of a note, but were always stored.
    static let nonChanges: [Change] = [
        Change(name: "a save of nothing new") { try $0.edit { _ in } },
        Change(
            name: "a save of nothing new, of a note archived and locked elsewhere",
            fields: ["archived_at": "2026-01-05T00:00:00.000Z", "locked_at": "2026-01-04T00:00:00.000Z"],
            setUp: {
                try $0.set("archived = 1, archived_at = '2026-01-05T00:00:00Z', locked = 1, locked_at = '2026-01-04T00:00:00Z'")
            }
        ) { try $0.edit { _ in } },
        Change(name: "a first save of nothing new", fields: ["version": "1"], versions: [kept("manual-sync")],
               setUp: { try $0.set("version = 0") }) { try $0.edit { _ in } },
        Change(
            name: "a waiting edit with nothing new", starts: [.clean, .unsent], versions: [kept("pre-overwrite")]
        ) {
            let same = NoteEditorFields(note: try $0.note())
            #expect(try $0.notes.saveWaitingEdit(
                same, baseHash: "own", heldAt: "2026-01-04T00:00:00.000Z",
                historyOnly: false, key: key) == .inNote)
        },
        Change(
            name: "text and files, left as they were", versions: [kept("pre-replace")], setUp: { try $0.addFile() }
        ) { try $0.notes.editTextAndAttachments(noteId: noteId, key: key) { ($0, $1) } },
        Change(
            name: "archive what is archived", unjoined: .marked, fields: ["archived_at": "new"],
            setUp: { try $0.set("archived = 1, archived_at = '2026-01-04T00:00:00.000Z'") }
        ) { try $0.notes.archive(id: noteId, key: key) },
        Change(name: "unarchive what isn't", unjoined: .marked) { try $0.notes.unarchive(id: noteId, key: key) },
        Change(
            name: "bin what is in the bin", unjoined: .binned, fields: ["deleted_at": "new", "local_deleted_at": "new"],
            setUp: { try $0.set(inBin) }
        ) { try $0.notes.softDelete(id: noteId, key: key) },
        Change(name: "restore what isn't in the bin", unjoined: .marked) { try $0.notes.restore(id: noteId, key: key) },
    ]

    static let previews: [Change] = [
        Change(
            name: "preview", fields: ["show_preview": "1", "from_inbox": "0"], setUp: { try $0.set("from_inbox = 1") }
        ) { try $0.edit { $0.showPreview = true } },
    ]

    static let everyOne = edits + fileChanges + flags + binnings + nonChanges + previews
}

/// A change to the vault's first saved search.
struct SearchChange: Sendable, CustomTestStringConvertible {
    let name: String
    let fields: [String: String]
    let run: @Sendable (ChangeVault) throws -> Void
    var testDescription: String { name }

    static let everyOne: [SearchChange] = [
        SearchChange(name: "edit", fields: ["name": "renamed", "query": "#two"]) {
            try $0.searches.update(id: ChangeVault.searchId, name: "renamed", query: "#two", key: key)
        },
        SearchChange(name: "delete", fields: ["deleted": "1", "deleted_at": "new"]) {
            try $0.searches.delete(id: ChangeVault.searchId, key: key)
        },
        SearchChange(name: "move", fields: ["display_order": "2"]) {
            let searches = try $0.searches.listAll(key: key)
            _ = try $0.searches.reorder(searches.reversed(), key: key)
        },
    ]
}
