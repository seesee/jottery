import CryptoKit
import Foundation
import GRDB

/// CRUD for saved searches with encrypted name/query fields.
struct SavedSearchRepository: Sendable {

    let db: DatabaseManager

    // MARK: - Model

    struct SavedSearchRecord: Codable, FetchableRecord, PersistableRecord, Identifiable {
        static let databaseTableName = "saved_searches"

        var id: String
        var name: String            // Encrypted JSON
        var query: String           // Encrypted JSON
        var displayOrder: Int
        var createdAt: String
        var modifiedAt: String
        var syncedAt: String?
        var deleted: Bool
        var deletedAt: String?
        var version: Int
        var needsSync: Bool
        // As on a note. `syncHash` is the last token a server accepted.
        var contentHash: String?
        var parentHash: String?
        var hashChain: String?
        var syncHash: String?
        var extra: String?
        /// As on a note.
        var lackedToken: String?

        enum CodingKeys: String, CodingKey {
            case id
            case name
            case query
            case displayOrder = "display_order"
            case createdAt = "created_at"
            case modifiedAt = "modified_at"
            case syncedAt = "synced_at"
            case deleted
            case deletedAt = "deleted_at"
            case version
            case needsSync = "needs_sync"
            case contentHash = "content_hash"
            case parentHash = "parent_hash"
            case hashChain = "hash_chain"
            case syncHash = "sync_hash"
            case extra
            case lackedToken = "lacked_token"
        }
    }

    /// Decrypted saved search for in-memory use.
    struct SavedSearch: Identifiable {
        let id: String
        var name: String
        var query: String
        var displayOrder: Int
        var createdAt: Date
        var modifiedAt: Date
        var syncedAt: Date?
        var deleted: Bool
        var deletedAt: Date?
        var version: Int
    }

    // MARK: - Read

    func listAll(key: SymmetricKey) throws -> [SavedSearch] {
        let records = try db.dbPool.read { db in
            try SavedSearchRecord
                .filter(Column("deleted") == false)
                .order(Column("display_order").asc)
                .fetchAll(db)
        }
        return records.compactMap { decrypt($0, key: key) }
    }

    /// Return records that need syncing (for push).
    func listNeedingSync() throws -> [SavedSearchRecord] {
        try db.dbPool.read { db in
            try SavedSearchRecord
                .filter(Column("needs_sync") == true)
                .fetchAll(db)
        }
    }

    /// Fetch a single raw record by ID.
    func getRaw(id: String) throws -> SavedSearchRecord? {
        try db.dbPool.read { db in
            try SavedSearchRecord.fetchOne(db, key: id)
        }
    }

    // MARK: - Create

    func create(name: String, query: String, key: SymmetricKey) throws -> SavedSearch {
        let id = UUID().uuidString
        let now = Date()
        let nowStr = now.iso8601

        let encName = try CryptoService.encryptText(name, key: key)
        let encQuery = try CryptoService.encryptText(query, key: key)

        // Get next display order
        let maxOrder = try db.dbPool.read { db -> Int in
            try Int.fetchOne(db, sql: "SELECT MAX(display_order) FROM saved_searches") ?? 0
        }

        let record = SavedSearchRecord(
            id: id,
            name: try CryptoService.serializeEncryptedJSON(encName),
            query: try CryptoService.serializeEncryptedJSON(encQuery),
            displayOrder: maxOrder.oneMoreOrMost,
            createdAt: nowStr,
            modifiedAt: nowStr,
            syncedAt: nil,
            deleted: false,
            deletedAt: nil,
            version: 1,
            needsSync: true
        )
        try db.dbPool.write { db in
            try recordNew(record, in: db)
        }

        return SavedSearch(
            id: id,
            name: name,
            query: query,
            displayOrder: maxOrder.oneMoreOrMost,
            createdAt: now,
            modifiedAt: now,
            syncedAt: nil,
            deleted: false,
            deletedAt: nil,
            version: 1
        )
    }

    // MARK: - Update

    func update(id: String, name: String, query: String, key: SymmetricKey) throws {
        let encName = try CryptoService.encryptText(name, key: key)
        let encQuery = try CryptoService.encryptText(query, key: key)
        let nameJSON = try CryptoService.serializeEncryptedJSON(encName)
        let queryJSON = try CryptoService.serializeEncryptedJSON(encQuery)

        try db.dbPool.write { db in
            try recordChange(id: id, key: key, in: db) { search in
                search.name = nameJSON
                search.query = queryJSON
            }
        }
    }

    // MARK: - Delete (soft)

    func delete(id: String, key: SymmetricKey? = nil) throws {
        let now = Date().iso8601
        try db.dbPool.write { db in
            try recordChange(id: id, key: key, at: now, in: db) { search in
                search.deleted = true
                search.deletedAt = now
            }
        }
    }

    // MARK: - Sync Helpers

    /// Mark a saved search as synced after successful push, unless it has changed or been deleted since it was read for that.
    func markSynced(_ sent: SavedSearchRecord, syncedAt: String) throws {
        try db.dbPool.write { db in
            try db.execute(sql: """
                UPDATE saved_searches SET needs_sync = 0, synced_at = ?
                WHERE id = ? AND version = ? AND modified_at = ? AND deleted = ? AND display_order = ? AND name = ? AND query = ?
            """, arguments: [syncedAt, sent.id, sent.version, sent.modifiedAt, sent.deleted, sent.displayOrder, sent.name, sent.query])
        }
    }

    /// Upsert a record from a pull response using last-write-wins on modifiedAt.
    func insertOrReplace(record: SavedSearchRecord) throws {
        try db.dbPool.write { db in
            if let existing = try SavedSearchRecord.fetchOne(db, key: record.id) {
                // LWW: only overwrite if remote is newer
                if Date.isLater(record.modifiedAt, than: existing.modifiedAt) {
                    try record.update(db)
                }
            } else {
                try record.insert(db)
            }
        }
    }

    /// Store a search from a backup, unless the one here is at least as new.
    func restore(_ record: SavedSearchRecord, key: SymmetricKey) throws {
        let isRestored = try db.dbPool.write { db in
            guard try SyncRepository.isJoined(in: db) else { return false }
            try JoinedRestore(key: key, db: db).restore(record)
            return true
        }
        if !isRestored { try insertOrReplace(record: record) }
    }

    // MARK: - Private

    private func decrypt(_ record: SavedSearchRecord, key: SymmetricKey) -> SavedSearch? {
        do {
            let encName = try CryptoService.parseEncryptedJSON(record.name)
            let name = try CryptoService.decryptText(encName, key: key)
            let encQuery = try CryptoService.parseEncryptedJSON(record.query)
            let query = try CryptoService.decryptText(encQuery, key: key)
            return SavedSearch(
                id: record.id,
                name: name,
                query: query,
                displayOrder: record.displayOrder,
                createdAt: Date(iso8601: record.createdAt) ?? Date(),
                modifiedAt: Date(iso8601: record.modifiedAt) ?? Date(),
                syncedAt: record.syncedAt.flatMap { Date(iso8601: $0) },
                deleted: record.deleted,
                deletedAt: record.deletedAt.flatMap { Date(iso8601: $0) },
                version: record.version
            )
        } catch {
            return nil
        }
    }
}
