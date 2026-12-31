import CryptoKit
import Foundation
import GRDB

/// CRUD operations on attachment blobs in the `attachments` table.
///
/// The `uploaded` column says where each blob stands with the server:
/// - 0: not known to be there. It goes with the next push of a note that has it.
///   Every blob in a vault older than the column says 0, so this alone is no
///   reason to send one.
/// - 1: there.
/// - 2: owed. The server has the note but not the blob, which goes by itself.
struct AttachmentRepository: Sendable {

    let db: DatabaseManager

    /// Encrypt a file as a new attachment, storing nothing. The filename in the
    /// reference is encrypted too.
    static func seal(
        _ data: Data, filename: String, mimeType: String, key: SymmetricKey
    ) throws -> (ref: AttachmentRef, blob: Data) {
        let blob = try CryptoService.serializeEncryptedJSON(CryptoService.encrypt(data, key: key))
        // One id for the reference and the blob: the server's attachments_data.id
        // is a foreign key to attachments_meta.id, so they must match.
        let id = CryptoService.generateUUID()
        let ref = AttachmentRef(
            id: id,
            filename: try AttachmentFilename.encrypted(filename, key: key),
            mimeType: mimeType,
            size: data.count,
            data: id
        )
        return (ref, Data(blob.utf8))
    }

    /// Store an attachment blob with metadata from the note's AttachmentRef.
    /// Uses INSERT OR REPLACE so it works for both new and updated blobs.
    ///
    /// The filename stays in the note's ref, encrypted, and never comes here:
    /// the column is plaintext and nothing reads it. `uploaded` says the server
    /// already holds this blob, as it does one that was pulled.
    func storeBlob(id: String, mimeType: String, size: Int, data: Data, uploaded: Bool = false) throws {
        try db.dbPool.write { db in
            try Self.storeBlob(id: id, mimeType: mimeType, size: size, data: data, uploaded: uploaded, in: db)
        }
    }

    /// Store a blob that a server sent. It counts as uploaded only while this device is still in
    /// the account that it came from.
    func storeFetchedBlob(id: String, mimeType: String, size: Int, data: Data, from joining: SealedJoining?) throws {
        try db.dbPool.write { db in
            try Self.storeFetchedBlob(id: id, mimeType: mimeType, size: size, data: data, from: joining, in: db)
        }
    }

    static func storeFetchedBlob(
        id: String, mimeType: String, size: Int, data: Data, from joining: SealedJoining?, in db: Database
    ) throws {
        try storeBlob(
            id: id, mimeType: mimeType, size: size, data: data, uploaded: SyncRepository.joining(in: db) == joining, in: db
        )
    }

    /// Copy a blob under a new id, as one the server hasn't got. Copied inside the
    /// database, so a large file never passes through memory. Returns false, having
    /// done nothing, if this device doesn't hold it.
    static func copyBlob(id: String, to newId: String, in db: Database) throws -> Bool {
        try db.execute(sql: """
            INSERT INTO attachments (id, filename, mime_type, size, data, uploaded)
            SELECT ?, '', mime_type, size, data, 0 FROM attachments WHERE id = ?
        """, arguments: [newId, id])
        return db.changesCount > 0
    }

    /// Those of `files` that no note, version or conflict names. None, if anything can't be read that
    /// may name one.
    static func unnamed(_ files: Set<String>, key: SymmetricKey, in db: Database) throws -> Set<String> {
        guard !files.isEmpty else { return [] }
        var files = files
        for list in try String.fetchAll(db, sql: """
            SELECT attachments FROM notes WHERE attachments != '[]' UNION ALL
            SELECT attachments FROM note_versions WHERE attachments != '[]'
            """) {
            guard let refs = try? JSONDecoder().decode([AttachmentRef].self, from: Data(list.utf8)) else { return [] }
            for ref in refs { files.remove(ref.data) }
        }
        for noteId in try String.fetchAll(db, sql: "SELECT note_id FROM note_sync_metadata WHERE conflict_data IS NOT NULL") {
            guard let conflict = try ConflictRepository.stored(noteId: noteId, key: key, in: db) else { return [] }
            for ref in conflict.serverAttachments + conflict.localAttachments { files.remove(ref.data) }
        }
        return files
    }

    /// Joined, a restore keeps none of the files it stored if nothing it left in place names them: a
    /// sync only removes those that a server is known to have.
    func removeUnnamed(restored files: Set<String>, key: SymmetricKey) throws {
        try db.dbPool.write { db in
            guard try SyncRepository.isJoined(in: db) else { return }
            for id in try Self.unnamed(files, key: key, in: db) {
                try db.execute(sql: "DELETE FROM attachments WHERE id = ?", arguments: [id])
            }
        }
    }

    static func storeBlob(
        id: String, mimeType: String, size: Int, data: Data, uploaded: Bool, in db: Database
    ) throws {
        try db.execute(sql: """
            INSERT OR REPLACE INTO attachments (id, filename, mime_type, size, data, uploaded)
            VALUES (?, '', ?, ?, ?, ?)
        """, arguments: [id, mimeType, size, data, uploaded])
    }

    /// Blank up to `limit` of the plaintext filenames older builds left in this
    /// table, and say how many that was. Changing a row's size rewrites the
    /// attachment data in it, so this is a few rows at a time, never one statement
    /// over the table. Nothing reads the column.
    @discardableResult
    func clearOldFilenames(limit: Int) throws -> Int {
        try db.dbPool.write { db in
            try db.execute(sql: """
                UPDATE attachments SET filename = ''
                WHERE id IN (SELECT id FROM attachments WHERE filename != '' LIMIT ?)
            """, arguments: [limit])
            return db.changesCount
        }
    }

    /// The blob, unless the server is known to hold it already.
    func getBlobToUpload(id: String) throws -> Data? {
        try db.dbPool.read { db in
            try Data.fetchOne(db, sql: "SELECT data FROM attachments WHERE id = ? AND uploaded != 1", arguments: [id])
        }
    }

    /// Bytes of each listed blob the server doesn't hold yet.
    func uploadSizes(ids: [String]) throws -> [String: Int] {
        guard !ids.isEmpty else { return [:] }
        return try db.dbPool.read { db in
            let placeholders = ids.map { _ in "?" }.joined(separator: ",")
            let rows = try Row.fetchAll(db, sql: """
                SELECT id, LENGTH(data) AS bytes FROM attachments WHERE uploaded != 1 AND id IN (\(placeholders))
            """, arguments: StatementArguments(ids))
            return Dictionary(uniqueKeysWithValues: rows.map { ($0["id"], $0["bytes"]) })
        }
    }

    func markUploaded(ids: [String]) throws {
        try setUploaded(1, ids: ids)
    }

    /// As `markUploaded(ids:)`, unless this device has left that account by now.
    func markUploaded(ids: [String], in joining: SealedJoining?) throws {
        try setUploaded(1, ids: ids, onlyIn: .some(joining))
    }

    /// Note that the server has a note referring to these blobs, but not the
    /// blobs. Ids this device holds no blob for are ignored.
    func markOwed(ids: [String]) throws {
        try setUploaded(2, ids: ids)
    }

    private func setUploaded(_ state: Int, ids: [String], onlyIn joining: SealedJoining?? = nil) throws {
        guard !ids.isEmpty else { return }
        try db.dbPool.write { db in
            if let joining, try SyncRepository.joining(in: db) != joining { return }
            let placeholders = ids.map { _ in "?" }.joined(separator: ",")
            try db.execute(
                sql: "UPDATE attachments SET uploaded = ? WHERE id IN (\(placeholders))",
                arguments: [state] + StatementArguments(ids)
            )
        }
    }

    /// The owed blobs and their stored sizes, oldest first.
    func owedSizes() throws -> [(id: String, bytes: Int)] {
        try db.dbPool.read { db in
            try Row.fetchAll(db, sql: """
                SELECT id, LENGTH(data) AS bytes FROM attachments WHERE uploaded = 2 ORDER BY rowid
            """).map { (id: $0["id"], bytes: $0["bytes"]) }
        }
    }

    /// The attachments of every note that isn't in the recycle bin, then, if
    /// `includingHistory`, those in the history of such a note. A version that today's
    /// sync doesn't send doesn't count: no other device can restore it.
    func liveReferences(includingHistory: Bool = true) throws -> [AttachmentRef] {
        let lists = try db.dbPool.read { db in
            let current = try String.fetchAll(
                db, sql: "SELECT attachments FROM notes WHERE deleted = 0 AND attachments != '[]'"
            )
            guard includingHistory else { return current }
            return try current + String.fetchAll(db, sql: """
                SELECT attachments FROM note_versions
                WHERE attachments != '[]' AND \(NoteVersionRecord.isNumberedSQL)
                    AND note_id IN (SELECT id FROM notes WHERE deleted = 0)
            """)
        }
        return lists.flatMap { (try? JSONDecoder().decode([AttachmentRef].self, from: Data($0.utf8))) ?? [] }
    }

    /// Fetch the raw blob data for an attachment.
    func getBlob(id: String) throws -> Data? {
        try db.dbPool.read { db in
            try Data.fetchOne(db, sql: "SELECT data FROM attachments WHERE id = ?", arguments: [id])
        }
    }

    /// Check whether a blob exists for the given ID.
    func hasBlob(id: String) throws -> Bool {
        try db.dbPool.read { db in
            let count = try Int.fetchOne(db, sql: "SELECT COUNT(*) FROM attachments WHERE id = ?", arguments: [id])
            return (count ?? 0) > 0
        }
    }

    /// Those of these that are stored.
    func heldBlobs(among ids: [String]) throws -> Set<String> {
        // SQLite takes only so many values at once
        let chunks = stride(from: 0, to: ids.count, by: 500).map { ids[$0..<min($0 + 500, ids.count)] }
        return try db.dbPool.read { db in
            try chunks.reduce(into: []) { held, chunk in
                let marks = databaseQuestionMarks(count: chunk.count)
                held.formUnion(try String.fetchAll(
                    db, sql: "SELECT id FROM attachments WHERE id IN (\(marks))", arguments: StatementArguments(chunk)
                ))
            }
        }
    }

    /// List all stored attachment blob IDs.
    func listBlobIds() throws -> [String] {
        try db.dbPool.read { db in
            try String.fetchAll(db, sql: "SELECT id FROM attachments")
        }
    }

    /// Update the raw blob data for an existing attachment (e.g. during password change re-encryption).
    func updateBlobData(id: String, data: Data) throws {
        try db.dbPool.write { db in
            try db.execute(sql: "UPDATE attachments SET data = ? WHERE id = ?", arguments: [data, id])
        }
    }

    /// Delete a blob by ID.
    func deleteBlob(id: String) throws {
        try db.dbPool.write { db in
            try db.execute(sql: "DELETE FROM attachments WHERE id = ?", arguments: [id])
        }
    }
}
