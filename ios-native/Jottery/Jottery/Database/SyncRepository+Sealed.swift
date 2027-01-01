import CryptoKit
import Foundation
import GRDB

// What a device keeps for sealed sync. It has *joined* once it holds a sync key,
// which nothing outside the tests gives it yet.

/// The device's state, without its key, so that it can be passed around and logged.
struct SealedSyncState: Codable, FetchableRecord, Equatable, Sendable {
    let generation: Int
    let keyId: String
    /// Where the next pull starts. Not `SyncMetadataRecord.pullCursor`, which
    /// belongs to today's sync.
    let cursor: String?
    let lastFullPull: String?
    /// A pull from the beginning is under way, and goes on from `cursor`.
    var isPullingAll = false
    /// How many items pulls have found since the last one from the beginning that can't be verified and
    /// weren't recorded, as there were too many.
    var unrecorded = 0

    enum CodingKeys: String, CodingKey {
        case generation
        case keyId = "key_id"
        case cursor
        case lastFullPull = "last_full_pull"
        case isPullingAll = "is_pulling_all"
        case unrecorded
    }
}

/// One joining, told from every other, one of the same account included: what a sync has begun
/// is only stored while the device is still in it.
struct SealedJoining: Equatable, Sendable {
    let generation: Int
    let keyId: String
    /// The stored sync key, which is encrypted anew at each joining.
    let mark: String
}

/// Something deleted for good. Today's sync removes the row once the server has
/// answered; sealed sync keeps it, sent or not, until the device disconnects.
struct DeletionRecord: Codable, FetchableRecord, PersistableRecord, Equatable, Sendable {
    static let databaseTableName = "note_deletions"

    var kind: String
    var id: String
    var deletedAt: String
    /// The deletion's own token, and its chain as a JSON array. Today's have neither.
    var token: String?
    var chain: String?
    var sent = false
    /// The last token of the item that a server accepted. Once this is sent, the
    /// deletion's own is.
    var acceptedToken: String?

    enum CodingKeys: String, CodingKey {
        case kind
        case id
        case deletedAt = "deleted_at"
        case token
        case chain
        case sent
        case acceptedToken = "accepted_token"
    }
}

/// An item the server has that didn't open, or didn't say what it should.
struct UnverifiedItem: Codable, FetchableRecord, PersistableRecord, Equatable, Sendable {
    static let databaseTableName = "sealed_unverified"

    let kind: String
    let id: String
    let rev: String
    let reason: String
    /// The user has put this device's copy over it, which the server is still to take.
    var isReplaced = false
    /// Of a version, if the server said it.
    var noteId: String?

    enum CodingKeys: String, CodingKey {
        case kind, id, rev, reason
        case isReplaced = "is_replaced"
        case noteId = "note_id"
    }
}

/// An item or file the server refused by itself.
struct HeldBackItem: Codable, FetchableRecord, PersistableRecord, Equatable, Sendable {
    static let databaseTableName = "sealed_held_back"

    let kind: String
    let id: String
    /// What it was refused with: it's tried again when that changes.
    let token: String
    let reason: String
    let heldAt: String

    enum CodingKeys: String, CodingKey {
        case kind
        case id
        case token
        case reason
        case heldAt = "held_at"
    }
}

extension SyncRepository {

    // MARK: - Joining

    /// Also while the vault is locked.
    func isJoined() throws -> Bool {
        try db.dbPool.read { try Self.isJoined(in: $0) }
    }

    static func isJoined(in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: "SELECT EXISTS (SELECT 1 FROM sealed_sync)") ?? false
    }

    /// Nil unless joined.
    func sealedState() throws -> SealedSyncState? {
        try db.dbPool.read { try Self.sealedState(in: $0) }
    }

    static func sealedState(in db: Database) throws -> SealedSyncState? {
        try SealedSyncState.fetchOne(
            db, sql: "SELECT generation, key_id, cursor, last_full_pull, is_pulling_all, unrecorded FROM sealed_sync"
        )
    }

    static func joining(in db: Database) throws -> SealedJoining? {
        try Row.fetchOne(db, sql: "SELECT generation, key_id, sync_key FROM sealed_sync").map {
            SealedJoining(generation: $0["generation"], keyId: $0["key_id"], mark: $0["sync_key"])
        }
    }

    /// The account that this device is in, with its keys. Throws `SealedSyncStop.left` if it's in none.
    func joinedAccount(key: SymmetricKey) throws -> (joining: SealedJoining, keys: SyncKeys) {
        let found = try db.dbPool.read { db in
            try Self.joining(in: db).flatMap { joining in try Self.syncKey(key: key, in: db).map { (joining, $0) } }
        }
        guard let (joining, syncKey) = found else { throw SealedSyncStop.left }
        return (joining, try SyncKeys(syncKey: syncKey))
    }

    /// The sync key, nil unless joined. Throws if `key` isn't the vault's.
    func syncKey(key: SymmetricKey) throws -> Data? {
        try db.dbPool.read { try Self.syncKey(key: key, in: $0) }
    }

    static func syncKey(key: SymmetricKey, in db: Database) throws -> Data? {
        let stored = try String.fetchOne(db, sql: "SELECT sync_key FROM sealed_sync")
        return try stored.map { try CryptoService.decrypt(CryptoService.parseEncryptedJSON($0), key: key) }
    }

    /// Hold `syncKey`, encrypted under the vault's `key`. Whatever an earlier key
    /// or generation left is cleared first, a pending key too: this one is it, or it leads nowhere any
    /// more. `keyUpdatedAt` is the time of the wrapped key that `syncKey` was in: without it, a change of the
    /// password before the first sync goes over whatever the server has. Throws `SyncIsRunning` while a sync
    /// of version 1 is, as what its server answers would be taken for the sealed account's.
    ///
    /// `lock` is the vault's that gave `key`: with another by now, this throws `VaultLockChanged`. If `syncKey`
    /// is the pending key, what the server is owed of it is still owed after this. What it was owed of any
    /// other, that of the account until now too, is dropped. `mark` is for a key that opened with
    /// another password than this vault's: that one stays the server's, and nothing is owed.
    ///
    /// A device that has joined with this key at this generation already stays as it is, with what is owed.
    /// Only if it can't read its copy of the key does it get that again.
    ///
    /// What is here from before is made ready in the same step, and the next sync goes on with it by itself
    /// (SyncRepository+Joining.swift). With `connection`, this throws `SealedSyncStop.left` if that one is over:
    /// `syncKey` is then another account's.
    func join(
        syncKey: Data, generation: Int, keyId: String, keyUpdatedAt: String?, key: SymmetricKey,
        lock: EncryptionMetadata, mark: KeyMark? = nil, on connection: Int? = nil
    ) throws {
        let keys = try SyncKeys(syncKey: syncKey)
        guard keys.keyId == keyId else { throw SealedDataError.unsupportedKey }
        let stored = try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(syncKey, key: key))
        let turns = db.syncTurns
        try db.dbPool.write { db in
            guard !turns.isVersion1Running else { throw SyncIsRunning() }
            guard connection == nil || connection == turns.connection else { throw SealedSyncStop.left }
            try Self.requireLock(lock, of: key, in: db)
            if let joined = try Self.joining(in: db), joined.generation == generation, joined.keyId == keyId {
                guard (try? Self.syncKey(key: key, in: db)) != syncKey else { return }
                return try db.execute(
                    sql: "UPDATE sealed_sync SET sync_key = ?, key_updated_at = ?, key_mark = ?",
                    arguments: [stored, keyUpdatedAt, mark?.rawValue]
                )
            }
            // If it's the pending key, this device knows the wrapped ones that it made of it
            let pending = try Row.fetchOne(
                db, sql: "SELECT generation, made_keys, owed_key, key_updated_at FROM sealed_move WHERE key_id = ?",
                arguments: [keyId]
            )
            // One is wrapped for its generation
            let owed: String? = if mark == nil, let pending, pending["generation"] == generation { pending["owed_key"] } else { nil }
            let over: String? = owed.map { _ in pending?["key_updated_at"] ?? OwedKey.overNoOthers }
            try Self.leave(in: db)
            try Self.forgetUploads(in: db)
            try db.execute(sql: """
                INSERT INTO sealed_sync
                    (id, sync_key, generation, key_id, key_updated_at, made_keys, owed_key, owed_over, key_mark, joining)
                VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, 'pull')
                """, arguments: [
                    stored, generation, keyId, keyUpdatedAt, pending?["made_keys"] as String?, owed, over, mark?.rawValue,
                ])
            try Self.prepareItems(keys: keys, key: key, in: db)
            try Self.hasSeen(generation, isJoined: true, in: db)
        }
    }

    /// Run something that stores what version 1 of the protocol answers. Nothing joins an account until
    /// it has ended. Returns nil, not having run it, if this device has joined one.
    func unlessJoined<Result>(
        isolation: isolated (any Actor)? = #isolation, _ run: () async throws -> Result
    ) async throws -> Result? {
        guard try beginVersion1() else { return nil }
        defer { db.syncTurns.endVersion1() }
        return try await run()
    }

    /// In a write, as joining is one too: only one of the two can come first.
    private func beginVersion1() throws -> Bool {
        let turns = db.syncTurns
        return try db.dbPool.write { db in
            guard try !Self.isJoined(in: db) else { return false }
            turns.beginVersion1()
            return true
        }
    }

    func leave() throws {
        try db.dbPool.write { try Self.leave(in: $0) }
    }

    /// Forget the key and everything that was true of one account on one server,
    /// as part of `db`'s transaction. Notes, versions and searches stay, with
    /// their hashes and chains, and so do conflicts and unsent deletions. So does the highest generation
    /// seen, for the day this device comes back.
    static func leave(in db: Database) throws {
        // Not for an account that never joined, which goes on as it always has
        if try isJoined(in: db) { try forgetUploads(in: db) }
        try db.execute(sql: """
            DELETE FROM sealed_sync;
            DELETE FROM sealed_unverified;
            DELETE FROM sealed_held_back;
            DELETE FROM sealed_lost_uploads;
            DELETE FROM sealed_move;
            DELETE FROM sealed_move_items;
            UPDATE notes SET is_brought = 0 WHERE is_brought != 0;
            UPDATE notes SET lost_token = NULL WHERE lost_token IS NOT NULL;
            UPDATE saved_searches SET is_brought = 0 WHERE is_brought != 0;
            UPDATE note_deletions SET sent = 0 WHERE sent = 1;
            UPDATE note_versions SET sent = 0 WHERE sent = 1;
            """)
    }

    /// Count every file as unsent until the account's own server has it. One wrongly
    /// taken to be there would never be sent.
    private static func forgetUploads(in db: Database) throws {
        try db.execute(sql: "UPDATE attachments SET uploaded = 0 WHERE uploaded != 0")
    }

    static func setSealedCursor(_ cursor: String?, in db: Database) throws {
        try db.execute(sql: "UPDATE sealed_sync SET cursor = ?", arguments: [cursor])
    }

    /// A pull from the beginning has come to its end.
    static func setLastFullPull(_ time: String?, in db: Database) throws {
        try db.execute(sql: "UPDATE sealed_sync SET last_full_pull = ?, is_pulling_all = 0", arguments: [time])
    }

    /// Have the next pull start from the beginning, and count as a full one until it ends.
    /// Everything comes again, so what still doesn't open is found again.
    static func beginFullPull(in db: Database) throws {
        try db.execute(sql: """
            UPDATE sealed_sync SET cursor = NULL, is_pulling_all = 1, unrecorded = 0;
            DELETE FROM sealed_unverified WHERE is_replaced = 0 AND NOT \(isAboutPush);
            """)
    }

    // MARK: - Deletions

    /// Every deletion of any kind, sent or not.
    func deletions() throws -> [DeletionRecord] {
        try db.dbPool.read { try DeletionRecord.order(Column.rowID).fetchAll($0) }
    }

    // MARK: - Items set aside

    func unverifiedItems() throws -> [UnverifiedItem] {
        try db.dbPool.read { try UnverifiedItem.order(Column.rowID).fetchAll($0) }
    }

    /// Version 1's sync has met a copy on the server that can't be read, and kept the one here. Everything of that
    /// goes as the device joins, or disconnects.
    func recordUnreadable(kind: String, id: String) throws {
        _ = try db.dbPool.write { try Self.recordUnverified(kind: kind, id: id, rev: "", reason: "unreadable", in: $0) }
    }

    /// What version 1's sync has set aside is good again: what the server has can be read, or is this device's own, or gone.
    func clearUnreadable(kind: String, ids: [String]) throws {
        let recorded = Set(try unverifiedItems().filter { $0.kind == kind }.map(\.id)).intersection(ids)
        guard !recorded.isEmpty else { return }
        try db.dbPool.write { db in
            for id in recorded { try Self.clearUnverified(kind: kind, id: id, in: db) }
        }
    }

    /// The server chooses how many there are, so there's an end to it.
    static let maxUnverified = 1_000

    /// Returns false if there are too many to keep another.
    @discardableResult
    static func recordUnverified(
        kind: String, id: String, noteId: String? = nil, rev: String, reason: String, in db: Database
    ) throws -> Bool {
        let hasRoom = try Bool.fetchOne(db, sql: """
            SELECT (SELECT COUNT(*) FROM sealed_unverified) < ?
                OR EXISTS (SELECT 1 FROM sealed_unverified WHERE kind = ? AND id = ?)
            """, arguments: [maxUnverified, kind, id]) == true
        guard hasRoom else { return false }
        // The user's choice was about that very copy
        let isReplaced = try replacedRev(kind: kind, id: id, in: db) == rev
        try UnverifiedItem(kind: kind, id: id, rev: rev, reason: reason, isReplaced: isReplaced, noteId: noteId).save(db)
        return true
    }

    /// A pull has found that many for which there was no room.
    static func countUnrecorded(_ count: Int, in db: Database) throws {
        try db.execute(sql: "UPDATE sealed_sync SET unrecorded = unrecorded + ?", arguments: [count])
    }

    /// What went wrong with a push. It stays until nothing of that is unsent, or the server gives an
    /// answer that makes sense: a pull says nothing of it.
    private static let isAboutPush = "reason IN ('noHead', 'contradiction')"

    /// A pull has brought something better than the copy that didn't open.
    static func clearUnopened(kind: String, id: String, in db: Database) throws {
        try db.execute(
            sql: "DELETE FROM sealed_unverified WHERE kind = ? AND id = ? AND NOT \(isAboutPush)", arguments: [kind, id]
        )
    }

    static func clearUnverified(kind: String, id: String, in db: Database) throws {
        try db.execute(sql: "DELETE FROM sealed_unverified WHERE kind = ? AND id = ?", arguments: [kind, id])
    }

    /// The server's versions of a note go with it. What it said of those here is over once none of
    /// them is unsent (`dropSettledRecords`): the note may be kept.
    static func clearUnopenedVersions(of noteId: String, in db: Database) throws {
        try db.execute(
            sql: "DELETE FROM sealed_unverified WHERE kind = 'version' AND note_id = ? AND NOT \(isAboutPush)", arguments: [noteId]
        )
    }

    /// The server's copy that this device's is to go over, though it doesn't open.
    static func replacedRev(kind: String, id: String, in db: Database) throws -> String? {
        try String.fetchOne(
            db, sql: "SELECT rev FROM sealed_unverified WHERE kind = ? AND id = ? AND is_replaced = 1", arguments: [kind, id]
        )
    }

    /// Have the next sync put this device's copy of a note or a search over the server's, which
    /// doesn't open. It goes up as a change, and says that it follows the bad one, or the server
    /// would refuse it. Returns false, having done nothing, if the server's copy isn't known, or
    /// there's none here, or one that waits in a conflict, or this device is still joining.
    func replaceWithOwn(_ item: UnverifiedItem, key: SymmetricKey) throws -> Bool {
        guard !item.rev.isEmpty else { return false }
        return try db.dbPool.write { db in
            // While joining, whether this device's copy is any good for that isn't known yet
            guard try Self.isJoined(in: db), try !Self.isComparing(in: db) else { return false }
            let hasOwn = switch item.kind {
            case NoteRecord.kind:
                try !ConflictRepository.isWaiting(noteId: item.id, in: db)
                    && Self.reviseOwn(NoteRecord.self, id: item.id, key: key, in: db) { $0.onlyBinned = false }
            case SavedSearchRepository.SavedSearchRecord.kind:
                try Self.reviseOwn(SavedSearchRepository.SavedSearchRecord.self, id: item.id, key: key, in: db) { _ in }
            default: false
            }
            guard hasOwn else { return false }
            var replaced = item
            replaced.isReplaced = true
            try replaced.save(db)
            try Self.clearHeldBack(kind: item.kind, id: item.id, in: db)
            return true
        }
    }

    private static func reviseOwn<Record: ChainedRecord & FetchableRecord & PersistableRecord & TableRecord>(
        _ type: Record.Type, id: String, key: SymmetricKey, in db: Database, _ change: (inout Record) -> Void
    ) throws -> Bool {
        guard var own = try Record.fetchOne(db, sql: "SELECT * FROM \(Record.databaseTableName) WHERE id = ?", arguments: [id]) else {
            return false
        }
        let item = try own.chainItem(key: key, in: db)
        try own.revise(to: Chain.extend(item, with: SyncKeys.newToken()), accepted: item.acceptedToken)
        change(&own)
        try own.update(db)
        return true
    }

    func heldBackItems() throws -> [HeldBackItem] {
        try db.dbPool.read { try HeldBackItem.order(Column.rowID).fetchAll($0) }
    }

    static func recordHeldBack(
        kind: String, id: String, token: String, reason: String, heldAt: String, in db: Database
    ) throws {
        try HeldBackItem(kind: kind, id: id, token: token, reason: reason, heldAt: heldAt).save(db)
    }

    static func clearHeldBack(kind: String, id: String, in db: Database) throws {
        try db.execute(sql: "DELETE FROM sealed_held_back WHERE kind = ? AND id = ?", arguments: [kind, id])
    }

    /// An item is in step with the server again.
    static func clearSetAside(kind: String, id: String, in db: Database) throws {
        try clearUnverified(kind: kind, id: id, in: db)
        try clearHeldBack(kind: kind, id: id, in: db)
    }

    static func hasRecords(in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: """
            SELECT EXISTS (SELECT 1 FROM sealed_held_back) OR EXISTS (SELECT 1 FROM sealed_lost_uploads)
                OR EXISTS (SELECT 1 FROM sealed_unverified)
            """) == true
    }

    /// Forget what was set aside for a reason that is gone. An item that waits to be sent waits no
    /// more once nothing of it is unsent, and a file once it's sent, or nothing names it. Nor does a
    /// version whose note is in the bin for another device's deletion, as it only goes up if the
    /// note does. What the server has that doesn't open stays until it has something better, or no
    /// note names that file.
    static func dropSettledRecords(in db: Database) throws {
        guard try hasRecords(in: db) else { return }
        let hasNothingUnsent = """
            (kind = 'note' AND id NOT IN (
                SELECT id FROM notes WHERE \(NoteRepository.isUnsentSQL)
                UNION SELECT id FROM note_deletions WHERE kind = 'note' AND sent = 0))
            OR (kind = 'search' AND id NOT IN (
                SELECT id FROM saved_searches WHERE needs_sync = 1 OR (sync_hash IS NULL AND synced_at IS NULL)
                UNION SELECT id FROM note_deletions WHERE kind = 'search' AND sent = 0))
            OR (kind = 'version' AND id NOT IN (
                SELECT version_key FROM note_versions WHERE sent = 0 AND note_id NOT IN (
                    SELECT id FROM notes WHERE deleted_elsewhere = 1 AND NOT (\(NoteRepository.isUnsentSQL)))))
            """
        // Of what is unverified, that's what the user has replaced, and a push that was refused with
        // no copy to go by
        try db.execute(sql: """
            DELETE FROM sealed_held_back WHERE \(hasNothingUnsent);
            DELETE FROM sealed_unverified WHERE (is_replaced = 1 OR \(isAboutPush)) AND (\(hasNothingUnsent));
            """)

        let ofFiles = Set(try String.fetchAll(db, sql: """
            SELECT id FROM sealed_held_back WHERE kind = 'file' UNION SELECT id FROM sealed_lost_uploads
            """))
        let unopened = Set(try String.fetchAll(db, sql: "SELECT id FROM sealed_unverified WHERE kind = 'file'"))
        guard !ofFiles.isEmpty || !unopened.isEmpty else { return }
        // Where this device keeps each, by id, if anything names it
        var named: [String: String] = [:]
        for list in try String.fetchAll(db, sql: """
            SELECT attachments FROM notes WHERE attachments != '[]' UNION SELECT attachments FROM note_versions WHERE attachments != '[]'
            """) {
            for ref in SyncService.decodeAttachments(list) { named[ref.id] = ref.data }
        }
        let uploaded = Dictionary(uniqueKeysWithValues: try Row.fetchAll(db, sql: "SELECT id, uploaded FROM attachments").map {
            ($0["id"] as String, $0["uploaded"] as Int == 1)
        })
        for id in ofFiles where named[id].flatMap({ uploaded[$0] }) != false {
            try clearHeldBack(kind: HeldBackItem.file, id: id, in: db)
            try clearLostUploads(id: id, in: db)
        }
        for id in unopened where named[id].map({ uploaded[$0] != nil }) ?? true {
            try clearUnverified(kind: HeldBackItem.file, id: id, in: db)
        }
    }

    /// The connection was lost while a file was being sent. Returns how many times in a row.
    static func countLostUpload(id: String, in db: Database) throws -> Int {
        try Int.fetchOne(db, sql: """
            INSERT INTO sealed_lost_uploads (id, times) VALUES (?, 1)
            ON CONFLICT (id) DO UPDATE SET times = times + 1
            RETURNING times
            """, arguments: [id]) ?? 1
    }

    static func clearLostUploads(id: String, in db: Database) throws {
        try db.execute(sql: "DELETE FROM sealed_lost_uploads WHERE id = ?", arguments: [id])
    }
}
