import CryptoKit
import Foundation
import GRDB

// What a device keeps of a move of its account (docs/sync-protocol.md, "Moving an account"): where it has got to,
// and of every item and file what became of it. It's in `sealed_move`, beside the key that everything is sealed
// under, and both are there from before the first thing is sent until this device has joined with the key.

/// A move that this device has begun, or the commit of one whose end it doesn't know. Only what can be shown.
struct MoveRecord: Equatable, Sendable {
    let purpose: PendingKey.Purpose
    let moveId: String
    let generation: Int
    /// Items and files that the new copy has taken.
    let taken: Int
    /// What couldn't be converted, as far as it has got.
    let cannotConvert: Int
    /// The server was told to switch, and nobody has seen since that it hasn't. Nothing may be said then as if the
    /// account were as before.
    let isCommitSent: Bool
}

/// What became of one item or file of the account.
struct MoveItem: Codable, FetchableRecord, PersistableRecord, Equatable, Sendable {
    static let databaseTableName = "sealed_move_items"
    static let persistenceConflictPolicy = PersistenceConflictPolicy(insert: .replace, update: .replace)
    static let file = "file"

    enum State: String, Codable, Sendable {
        /// Something names it, and it's about to be sent.
        case named
        /// The new copy has it.
        case taken
        /// The server hasn't got it.
        case absent
        case cannotConvert
    }

    enum Reason: String, Codable, Sendable {
        /// It doesn't open, or isn't as it should be.
        case unreadable
        case badId
        case badDate
        /// The server takes it neither by itself nor without its ancestors.
        case tooLarge
        /// The server calls it bad by itself.
        case refused
    }

    let kind: String
    let id: String
    var state = State.named
    var reason: Reason?
    /// Which field is to blame.
    var field: String?
    /// Of an item that was taken.
    var rev: String?
    var size: Int?
    /// Of a version, and of a file the note that names it.
    var noteId: String?
    var gone = false
    /// A hash of it as the server sent it, if it can't be converted. The person's agreement is to that state.
    var entry: String?
    /// The new copy has an earlier state of it.
    var hasEarlier = false
    /// A note that could have another id, and then be taken.
    var canCopy = false
    /// The title and the date, encrypted under the vault's key. See `about(key:)`.
    var about: String?
    /// The note that is a copy of it, the `entry` that was copied, and what the copy was like then.
    var copiedTo: String?
    var copiedFrom: String?
    var copiedAs: String?
    /// The names of the files that the server didn't have for the copy, its history's too, as JSON.
    var lacksFiles: String?

    var key: ItemKey { ItemKey(kind: kind, id: id) }
    var isFile: Bool { kind == Self.file }

    enum CodingKeys: String, CodingKey {
        case kind, id, state, reason, field, rev, size, gone, entry, about
        case noteId = "note_id"
        case hasEarlier = "has_earlier"
        case canCopy = "can_copy"
        case copiedTo = "copied_to"
        case copiedFrom = "copied_from"
        case copiedAs = "copied_as"
        case lacksFiles = "lacks_files"
    }

    var lackedFiles: [String] { lacksFiles.flatMap { try? JSONDecoder().decode([String].self, from: Data($0.utf8)) } ?? [] }

    mutating func lacks(_ files: [String]) throws {
        lacksFiles = files.isEmpty ? nil : String(decoding: try JSONEncoder().encode(files), as: UTF8.self)
    }

    /// For the person to know it by. Each is nil if it can't be read.
    struct About: Codable, Equatable, Sendable {
        var title: String?
        var date: String?
    }

    static func sealed(_ about: About, key: SymmetricKey) throws -> String? {
        guard about != About() else { return nil }
        return try CryptoService.serializeEncryptedJSON(CryptoService.encryptJSON(about, key: key))
    }

    func about(key: SymmetricKey) -> About {
        (try? about.map { try CryptoService.decryptJSON(CryptoService.parseEncryptedJSON($0), key: key) }) ?? About()
    }
}

extension SyncRepository {
    /// Nil if there's none, or only a first key.
    func moveRecord() throws -> MoveRecord? {
        try db.dbPool.read { db in
            guard let row = try Row.fetchOne(db, sql: "SELECT purpose, move_id, generation, commit_sent FROM sealed_move WHERE move_id IS NOT NULL"),
                  let purpose = PendingKey.Purpose(rawValue: row["purpose"]) else { return nil }
            func count(_ state: MoveItem.State) throws -> Int { try MoveItem.filter(Column("state") == state.rawValue).fetchCount(db) }
            return MoveRecord(
                purpose: purpose, moveId: row["move_id"], generation: row["generation"], taken: try count(.taken),
                cannotConvert: try count(.cannotConvert), isCommitSent: row["commit_sent"]
            )
        }
    }

    /// The move that is stored, without reading its key.
    struct StoredMove: Equatable, Sendable {
        let purpose: PendingKey.Purpose
        /// Tells this record from any other: its key is encrypted anew for each.
        let mark: String
        let keyId, moveId: String
        let generation: Int
        let cursor: String
    }

    static func storedMove(in db: Database) throws -> StoredMove? {
        guard let row = try Row.fetchOne(db, sql: "SELECT * FROM sealed_move WHERE move_id IS NOT NULL"),
              let purpose = PendingKey.Purpose(rawValue: row["purpose"]) else { return nil }
        return StoredMove(
            purpose: purpose, mark: row["pending_key"], keyId: row["key_id"], moveId: row["move_id"], generation: row["generation"],
            cursor: row["cursor"] ?? ""
        )
    }

    /// Hold a new key for a move that the server has started. What an earlier one was for is over. Throws
    /// `VaultLockChanged` if `key` isn't the vault's any more.
    static func startMove(
        _ pending: PendingKey, moveId: String, keyUpdatedAt: String?, key: SymmetricKey, in db: Database
    ) throws -> StoredMove? {
        guard let lock = try EncryptionMetadata.fetchOne(db, key: 1) else { throw VaultLockChanged() }
        try savePendingKey(pending, key: key, lock: lock, in: db)
        try db.execute(sql: "UPDATE sealed_move SET move_id = ?, cursor = '', key_updated_at = ?", arguments: [moveId, keyUpdatedAt])
        return try storedMove(in: db)
    }

    /// Forget a move and its key. Not if there's another by now.
    static func discard(_ move: StoredMove, in db: Database) throws {
        guard try String.fetchOne(db, sql: "SELECT pending_key FROM sealed_move") == move.mark else { return }
        try discardPendingKey(in: db)
    }

    /// Everything below is about this move, so there mustn't be another by now.
    static func requireMove(_ move: StoredMove, in db: Database) throws {
        guard try String.fetchOne(db, sql: "SELECT pending_key FROM sealed_move") == move.mark else { throw SealedSyncStop.left }
    }

    static func moveItem(_ key: ItemKey, in db: Database) throws -> MoveItem? {
        try MoveItem.fetchOne(db, sql: "SELECT * FROM sealed_move_items WHERE kind = ? AND id = ?", arguments: [key.kind, key.id])
    }

    static func moveItems(_ keys: some Sequence<ItemKey>, in db: Database) throws -> [ItemKey: MoveItem] {
        try keys.reduce(into: [:]) { found, key in found[key] = try moveItem(key, in: db) }
    }

    /// What has become of some, and how far that was read. All of it or none.
    static func settle(_ items: some Sequence<MoveItem>, of move: StoredMove, cursor: String? = nil, in db: Database) throws {
        try requireMove(move, in: db)
        for item in items { try item.insert(db) }
        if let cursor { try db.execute(sql: "UPDATE sealed_move SET cursor = ?", arguments: [cursor]) }
    }

    /// `wrapped` is about to be sent as what the new key is given to the account as. One under this vault's own
    /// password is known again from here on, whatever becomes of the answer. Any other is the account's: a change of this
    /// vault's password mustn't go over it. Returns false if the vault's password is another by now, and `wrapped` isn't
    /// what it owes the key.
    static func willCommit(_ text: CommitText, over time: String?, of move: StoredMove, in db: Database) throws -> Bool {
        try requireMove(move, in: db)
        switch text {
        case .ofAccount: break
        case .ofVault(let wrapped, let lock):
            guard try hasLock(lock, in: db), try owedPendingKey(in: db) == nil else { return false }
            try made(wrapped, in: db)
        case .owed(let wrapped):
            guard let owed = try owedPendingKey(in: db), owed.isSame(as: wrapped) else { return false }
            try made(wrapped, in: db)
        }
        try db.execute(sql: "UPDATE sealed_move SET key_updated_at = ?, commit_sent = 1", arguments: [time])
        return true
    }

    static func isCommitSent(in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: "SELECT commit_sent FROM sealed_move") == true
    }

    /// The server has refused the commit, or the account was seen as it was before.
    static func forgetCommit(in db: Database) throws { try db.execute(sql: "UPDATE sealed_move SET commit_sent = 0") }

    private static func made(_ wrapped: String, in db: Database) throws {
        let made = MadeKeys(stored: try String.fetchOne(db, sql: "SELECT made_keys FROM sealed_move"))
        try db.execute(sql: "UPDATE sealed_move SET made_keys = ?", arguments: [made.adding(wrapped).stored()])
    }
}

/// The new key wrapped with a password, by whose that is. Printing one doesn't show it.
enum CommitText: Sendable, CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {
    /// Another than this vault's, which the person named for the account.
    case ofAccount(String)
    /// The vault's, which opened `lock`.
    case ofVault(String, lock: EncryptionMetadata)
    /// The vault's of now, which was changed since the move began.
    case owed(String)

    var wrapped: String {
        switch self {
        case .ofAccount(let text), .ofVault(let text, _), .owed(let text): text
        }
    }

    var description: String { "CommitText" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: []) }
}

// MARK: - Asking the record

extension MoveItem {
    /// To be given for it before it's left behind. Of a file that can't be fetched there's no more to tell it by than why.
    var agreement: MoveAgreement { MoveAgreement(item: key, entry: entry ?? reason?.rawValue ?? "") }
}

extension SyncRepository {
    /// What the new copy takes, as far as this device knows.
    static func copyBytes(in db: Database) throws -> Int {
        try Int.fetchOne(db, sql: "SELECT coalesce(sum(size), 0) FROM sealed_move_items WHERE state = 'taken'") ?? 0
    }

    /// Whether a sync of version 1 has come to its end since this device was connected.
    static func hasSynced(in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: "SELECT last_sync_at IS NOT NULL FROM sync_metadata WHERE id = 1") == true
    }

    /// The names of the files, or of everything else, in one of these states.
    static func moveNames(files: Bool, in states: [MoveItem.State], _ db: Database) throws -> [ItemKey] {
        try Row.fetchAll(
            db, sql: """
                SELECT kind, id FROM sealed_move_items
                WHERE (kind = 'file') = ? AND state IN (\(states.map { _ in "?" }.joined(separator: ", "))) ORDER BY rowid
                """, arguments: [files] + StatementArguments(states.map(\.rawValue))
        ).map { ItemKey(kind: $0["kind"], id: $0["id"]) }
    }

    /// A row by its number, which is less to remember than its name. It stays as long as nothing is settled.
    static func moveRow(_ key: ItemKey, in db: Database) throws -> (number: Int64, rev: String?)? {
        let statement = try db.cachedStatement(sql: "SELECT rowid, rev FROM sealed_move_items WHERE kind = ? AND id = ?")
        return try Row.fetchOne(statement, arguments: [key.kind, key.id]).map { ($0[0], $0[1]) }
    }

    /// The names of those that were taken and that `isWanted` by their number.
    static func takenRows(_ db: Database, _ isWanted: (Int64) -> Bool) throws -> [ItemKey] {
        var names: [ItemKey] = []
        let rows = try Row.fetchCursor(db, sql: "SELECT rowid, kind, id FROM sealed_move_items WHERE state = 'taken'")
        while let row = try rows.next() {
            if isWanted(row[0]) { names.append(ItemKey(kind: row[1], id: row[2])) }
        }
        return names
    }

    /// The server called something bad, and has taken nothing.
    static func hasOnlyRefused(in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: """
            SELECT EXISTS (SELECT 1 FROM sealed_move_items WHERE reason = 'refused')
                AND NOT EXISTS (SELECT 1 FROM sealed_move_items WHERE state = 'taken')
            """) == true
    }

    /// Everything that couldn't be converted, but for the versions of a deleted note, which go with it.
    static func leftBehind(in db: Database) throws -> [MoveItem] {
        try MoveItem.fetchAll(db, sql: """
            SELECT * FROM sealed_move_items AS item
            WHERE state = 'cannotConvert' AND NOT (kind = 'version' AND EXISTS (
                SELECT 1 FROM sealed_move_items AS note
                WHERE note.kind = 'note' AND note.id = item.note_id AND note.gone = 1 AND note.state = 'taken'))
            ORDER BY rowid
            """)
    }
}
