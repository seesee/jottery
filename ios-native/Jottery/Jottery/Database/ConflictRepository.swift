import CryptoKit
import Foundation
import GRDB

/// Conflicts waiting for the user, kept in `note_sync_metadata` until they're
/// settled. The row belongs to its note, so it goes when the note does.
///
/// A conflict holds both sides as text, so the whole of it is encrypted under the
/// vault's key, as the note is.
struct ConflictRepository: Sendable {

    let db: DatabaseManager

    /// Store `conflict`, replacing what was stored for its note. Does nothing if
    /// the note has gone: only the running app can still settle that one.
    ///
    /// Returns false, having stored nothing, if `isKnown` says it was stored before
    /// and it no longer is: another service has settled it, or its note was sent.
    @discardableResult
    func save(_ conflict: ConflictInfo, isKnown: Bool = false, key: SymmetricKey) throws -> Bool {
        let data = try Self.sealed(conflict, key: key)
        return try db.dbPool.write { db in
            if isKnown {
                let isSettled = try Bool.fetchOne(db, sql: """
                    SELECT EXISTS (SELECT 1 FROM notes WHERE id = ?1)
                        AND NOT EXISTS (SELECT 1 FROM note_sync_metadata WHERE note_id = ?1)
                    """, arguments: [conflict.id])
                if isSettled == true { return false }
            }
            try Self.save(conflict, sealed: data, in: db)
            return true
        }
    }

    /// As part of `db`'s transaction. `data` is what `sealed` gives.
    static func save(_ conflict: ConflictInfo, sealed data: String, in db: Database) throws {
        try db.execute(sql: """
            INSERT INTO note_sync_metadata
                (note_id, synced_at, sync_hash, server_version, last_sync_status, conflict_data)
            SELECT id, ?, ?, ?, 'conflict', ? FROM notes WHERE id = ?
            ON CONFLICT (note_id) DO UPDATE SET
                synced_at = excluded.synced_at, sync_hash = excluded.sync_hash,
                server_version = excluded.server_version, last_sync_status = excluded.last_sync_status,
                conflict_data = excluded.conflict_data
            """, arguments: [
                conflict.serverModifiedAt, conflict.serverContentHash ?? "", conflict.serverVersion, data, conflict.id,
            ])
    }

    /// The conflict stored for a note, nil if there's none or it can't be read.
    func stored(noteId: String, key: SymmetricKey) throws -> ConflictInfo? {
        try db.dbPool.read { try Self.stored(noteId: noteId, key: key, in: $0) }
    }

    static func stored(noteId: String, key: SymmetricKey, in db: Database) throws -> ConflictInfo? {
        let data = try String.fetchOne(db, sql: """
            SELECT conflict_data FROM note_sync_metadata WHERE note_id = ? AND conflict_data IS NOT NULL
            """, arguments: [noteId])
        return data.flatMap { try? opened($0, key: key) }
    }

    /// The same, but one that can't be read is given as far as it's known, with a side that can't be read:
    /// the note waits for the user all the same, who can only keep this side.
    static func shown(noteId: String, key: SymmetricKey, in db: Database) throws -> ConflictInfo? {
        try NoteSyncRecord.fetchOne(db, sql: """
            SELECT * FROM note_sync_metadata WHERE note_id = ? AND conflict_data IS NOT NULL
            """, arguments: [noteId]).map { shown($0, key: key) }
    }

    private static func shown(_ row: NoteSyncRecord, key: SymmetricKey) -> ConflictInfo {
        if let data = row.conflictData, let conflict = try? opened(data, key: key) { return conflict }
        Log.debug("[Sync] The conflict stored for note \(row.noteId) can't be read")
        return ConflictInfo(
            id: row.noteId, localContent: "", localTags: [], localModifiedAt: row.syncedAt, localAttachments: [],
            serverContent: "", serverTags: [], serverModifiedAt: row.syncedAt, serverEncryptedContent: "",
            serverEncryptedTags: [], serverVersion: row.serverVersion, serverAttachments: [], serverPinned: false,
            serverShowPreview: nil, serverContentHash: row.syncHash.nonEmpty, localUnreadable: true, serverUnreadable: true
        )
    }

    /// Whether the note waits for the user, even if the conflict can't be read.
    static func isWaiting(noteId: String, in db: Database) throws -> Bool {
        try Bool.fetchOne(db, sql: """
            SELECT EXISTS (SELECT 1 FROM note_sync_metadata WHERE note_id = ? AND conflict_data IS NOT NULL)
            """, arguments: [noteId]) == true
    }

    /// The conflict over a note is settled, whether or not anyone has it in memory or
    /// could read it. In the transaction that settles it: with the note accepted,
    /// replaced by the server's copy or changed as the user chose.
    static func remove(noteId: String, in db: Database) throws {
        try db.execute(sql: "DELETE FROM note_sync_metadata WHERE note_id = ?", arguments: [noteId])
    }

    /// Every stored conflict with its note as it is now, in the order they were
    /// found, and as `shown` gives it.
    func waiting(key: SymmetricKey) throws -> [(conflict: ConflictInfo, note: NoteRecord)] {
        try db.dbPool.read { db in
            let rows = try NoteSyncRecord.filter(Column("conflict_data") != nil).order(Column.rowID).fetchAll(db)
            return try rows.compactMap { row in
                try NoteRecord.fetchOne(db, key: row.noteId).map { (Self.shown(row, key: key), $0) }
            }
        }
    }

    static func sealed(_ conflict: ConflictInfo, key: SymmetricKey) throws -> String {
        try CryptoService.serializeEncryptedJSON(CryptoService.encryptJSON(conflict, key: key))
    }

    static func opened(_ data: String, key: SymmetricKey) throws -> ConflictInfo {
        try CryptoService.decryptJSON(CryptoService.parseEncryptedJSON(data), key: key)
    }
}
