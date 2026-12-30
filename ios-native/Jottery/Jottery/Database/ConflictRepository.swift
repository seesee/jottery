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
    func save(_ conflict: ConflictInfo, key: SymmetricKey) throws {
        let data = try Self.sealed(conflict, key: key)
        try db.dbPool.write { db in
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
    }

    /// The conflict over a note is settled, in the transaction that settles it.
    static func remove(noteId: String, in db: Database) throws {
        try db.execute(sql: "DELETE FROM note_sync_metadata WHERE note_id = ?", arguments: [noteId])
    }

    /// Every stored conflict with its note as it is now, in the order they were
    /// found. One that can't be read is left out, and left where it is.
    func waiting(key: SymmetricKey) throws -> [(conflict: ConflictInfo, note: NoteRecord)] {
        try db.dbPool.read { db in
            let rows = try NoteSyncRecord.filter(Column("conflict_data") != nil).order(Column.rowID).fetchAll(db)
            return try rows.compactMap { row in
                guard let data = row.conflictData, let note = try NoteRecord.fetchOne(db, key: row.noteId) else { return nil }
                do {
                    return (try Self.opened(data, key: key), note)
                } catch {
                    Log.debug("[Sync] The conflict stored for note \(row.noteId) can't be read: \(error)")
                    return nil
                }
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
