import CryptoKit
import Foundation
import GRDB

extension NoteRepository {

    /// Make one note from `notes`, given oldest first, and move them to the bin.
    /// Returns the new note's id.
    ///
    /// One transaction, so it either happens or it doesn't: a failure part way
    /// leaves no half-made note and no original in the bin. The new note gets its
    /// own copy of every attachment, because a note in the bin can be purged and
    /// removing an attachment deletes its file (jottery-kxxx).
    func combine(_ notes: [DecryptedNote], mergeTags: Bool, key: SymmetricKey) throws -> String {
        try db.dbPool.write { db in
            guard try SyncRepository.isJoined(in: db) else { return try combine(notes, mergeTags: mergeTags, key: key, in: db) }
            // As they are now. A sync may have stored something newer since the list was read, and
            // it would go into the bin with nobody having seen it
            let stored = try notes.compactMap { note in
                try NoteRecord.fetchOne(db, key: note.id).flatMap { $0.deleted ? nil : try decrypt($0, key: key) }
            }
            let combinable = Set(NoteCombining.combinable(stored).map(\.id))
            guard combinable.count >= min(notes.count, 2) else { throw NoteCombining.Failure.tooFewNotes }
            return try combine(stored.filter { combinable.contains($0.id) }, mergeTags: mergeTags, key: key, in: db)
        }
    }

    private func combine(_ notes: [DecryptedNote], mergeTags: Bool, key: SymmetricKey, in db: Database) throws -> String {
        // As stored, not as decrypted, so that filenames stay encrypted.
        var originals: [AttachmentRef] = []
        var seen = Set<String>()
        for note in notes {
            let stored = try NoteRecord.fetchOne(db, key: note.id)?.attachments ?? "[]"
            let refs = (try? JSONDecoder().decode([AttachmentRef].self, from: Data(stored.utf8))) ?? []
            originals += refs.filter { seen.insert($0.id).inserted }
        }

        var newIds: [String: String] = [:]
        let copies = originals.map { ref -> AttachmentRef in
            let newId = CryptoService.generateUUID()
            newIds[ref.id] = newId
            var copy = ref.copied(to: newId)
            copy.thumbnailData = ref.thumbnailData
            return copy
        }

        let content = NoteCombining.content(NoteCombining.content(of: notes), followingCopies: newIds)
        let tags = NoteCombining.tags(of: notes, merging: mergeTags)

        let contentJSON = try CryptoService.serializeEncryptedJSON(CryptoService.encryptText(content, key: key))
        let tagsJSON = try CryptoService.serializeEncryptedJSON(CryptoService.encryptStringArray(tags, key: key))
        var record = NoteRecord.new(encryptedContent: contentJSON, encryptedTags: tagsJSON)
        record.attachments = String(decoding: try JSONEncoder().encode(copies), as: UTF8.self)

        for (original, copy) in zip(originals, copies) {
            // Copied inside the database, so a large file never passes through
            // memory. The ciphertext doesn't depend on the attachment's id.
            try db.execute(sql: """
                INSERT INTO attachments (id, filename, mime_type, size, data, uploaded)
                SELECT ?, '', mime_type, size, data, 0 FROM attachments WHERE id = ?
            """, arguments: [copy.id, original.data])
            guard db.changesCount > 0 else { throw NoteCombining.Failure.attachmentNotOnDevice }
        }
        try recordNew(record, key: key, in: db)
        try softDelete(ids: notes.map(\.id), at: Date().iso8601, key: key, in: db)
        return record.id
    }
}
