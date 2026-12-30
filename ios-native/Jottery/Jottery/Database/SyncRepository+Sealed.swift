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

    enum CodingKeys: String, CodingKey {
        case generation
        case keyId = "key_id"
        case cursor
        case lastFullPull = "last_full_pull"
    }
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
        try db.dbPool.read {
            try SealedSyncState.fetchOne($0, sql: "SELECT generation, key_id, cursor, last_full_pull FROM sealed_sync")
        }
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
    /// or generation left is cleared first.
    func join(syncKey: Data, generation: Int, keyId: String, key: SymmetricKey) throws {
        guard try SyncKeys(syncKey: syncKey).keyId == keyId else { throw SealedDataError.unsupportedKey }
        let stored = try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(syncKey, key: key))
        try db.dbPool.write { db in
            try Self.leave(in: db)
            try Self.forgetUploads(in: db)
            try db.execute(
                sql: "INSERT INTO sealed_sync (id, sync_key, generation, key_id) VALUES (1, ?, ?, ?)",
                arguments: [stored, generation, keyId]
            )
        }
    }

    func leave() throws {
        try db.dbPool.write { try Self.leave(in: $0) }
    }

    /// Forget the key and everything that was true of one account on one server,
    /// as part of `db`'s transaction. Notes, versions and searches stay, with
    /// their hashes and chains, and so do conflicts and unsent deletions.
    static func leave(in db: Database) throws {
        // Not for an account that never joined, which goes on as it always has
        if try isJoined(in: db) { try forgetUploads(in: db) }
        try db.execute(sql: """
            DELETE FROM sealed_sync;
            DELETE FROM sealed_unverified;
            DELETE FROM sealed_held_back;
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

    static func setLastFullPull(_ time: String?, in db: Database) throws {
        try db.execute(sql: "UPDATE sealed_sync SET last_full_pull = ?", arguments: [time])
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

    static func recordUnverified(kind: String, id: String, rev: String, reason: String, in db: Database) throws {
        try UnverifiedItem(kind: kind, id: id, rev: rev, reason: reason).save(db)
    }

    static func clearUnverified(kind: String, id: String, in db: Database) throws {
        try db.execute(sql: "DELETE FROM sealed_unverified WHERE kind = ? AND id = ?", arguments: [kind, id])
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
}
